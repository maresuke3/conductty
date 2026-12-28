//! ローカルファイルプレビュー（`.md` / `.pdf`）のパス解決・MIME 判定・カスタムプロトコル配信。
//! （一方向依存: `main.rs` -> `preview`。親モジュールを逆参照しない。）

use std::collections::HashMap;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Mutex};
use std::time::SystemTime;

use term_core::url::parse_file_uri;

/// `wry` カスタムプロトコルのスキーム名（macOS: `conductty-preview://localhost/<token>`、Windows: `http://conductty-preview.localhost/<token>`）
pub const PREVIEW_SCHEME: &str = "conductty-preview";

/// Markdown 本文読み込みサイズの上限（16 MiB）
pub const MAX_MARKDOWN_BYTES: u64 = 16 * 1024 * 1024;
/// PDF / 画像配信サイズの上限（100 MiB）
pub const MAX_BINARY_BYTES: u64 = 100 * 1024 * 1024;

/// Phase 1 でサポートするローカルプレビュー対象種別
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum PreviewFileKind {
    Markdown,
    Pdf,
}

/// 拡張子からプレビュー種別を判定する（Phase 1: `.md` / `.markdown` / `.pdf`）
pub fn classify_preview_file(path: &Path) -> Option<PreviewFileKind> {
    let ext = path.extension()?.to_str()?;
    if ext.eq_ignore_ascii_case("md") || ext.eq_ignore_ascii_case("markdown") {
        Some(PreviewFileKind::Markdown)
    } else if ext.eq_ignore_ascii_case("pdf") {
        Some(PreviewFileKind::Pdf)
    } else {
        None
    }
}

/// 配信可能なローカル画像か判定して MIME を返す（Markdown 内の相対画像用）
pub fn image_mime_for_path(path: &Path) -> Option<&'static str> {
    let ext = path.extension()?.to_str()?.to_ascii_lowercase();
    match ext.as_str() {
        "png" => Some("image/png"),
        "jpg" | "jpeg" => Some("image/jpeg"),
        "gif" => Some("image/gif"),
        "webp" => Some("image/webp"),
        "svg" => Some("image/svg+xml"),
        "ico" => Some("image/x-icon"),
        _ => None,
    }
}

/// プレビュー配信用の MIME 型を返す
pub fn mime_for_path(path: &Path) -> &'static str {
    if matches!(classify_preview_file(path), Some(PreviewFileKind::Pdf)) {
        return "application/pdf";
    }
    if let Some(mime) = image_mime_for_path(path) {
        return mime;
    }
    "application/octet-stream"
}

/// `foo.md:12` / `foo.md:12:4` / `foo.md#L12` のような末尾の位置指定を落とす（Windows のドライブレター `C:\...` は保護する）
pub fn strip_line_suffix(raw: &str) -> &str {
    let s = raw.trim();
    if let Some((base, frag)) = s.rsplit_once('#')
        && !base.is_empty()
        && frag.split('-').all(|part| {
            let digits = part.strip_prefix(['L', 'l']).unwrap_or(part);
            !digits.is_empty() && digits.bytes().all(|b| b.is_ascii_digit())
        })
        && (frag.starts_with('L') || frag.starts_with('l'))
    {
        return base;
    }
    // 末尾の `:digits` を最大 2 回（:line と :col）剥がす
    let mut cur = s;
    for _ in 0..2 {
        let Some((base, tail)) = cur.rsplit_once(':') else {
            break;
        };
        if !tail.is_empty() && tail.bytes().all(|b| b.is_ascii_digit()) && !is_drive_prefix(base) {
            cur = base;
        } else {
            break;
        }
    }
    cur
}

fn is_drive_prefix(s: &str) -> bool {
    let b = s.as_bytes();
    b.len() == 1 && b[0].is_ascii_alphabetic()
}

/// 先頭の `~/` をホームディレクトリに展開する
fn expand_home(path_str: &str) -> PathBuf {
    if path_str == "~" || path_str.starts_with("~/") || path_str.starts_with("~\\") {
        let home = std::env::var_os("HOME").or_else(|| std::env::var_os("USERPROFILE"));
        if let Some(home) = home {
            let rest = path_str
                .strip_prefix("~/")
                .or_else(|| path_str.strip_prefix("~\\"))
                .unwrap_or("");
            if rest.is_empty() {
                return PathBuf::from(home);
            }
            return PathBuf::from(home).join(rest);
        }
    }
    PathBuf::from(path_str)
}

/// 入力文字列（`file://` URI / 絶対パス / 相対パス / `~/...` / `:line` 付き）を正規化された実在プレビューファイルに解決する
pub fn resolve_preview_path(
    raw: &str,
    cwd: Option<&Path>,
) -> Result<(PathBuf, PreviewFileKind), String> {
    let trimmed = raw.trim();
    if trimmed.is_empty() {
        return Err("preview path is empty".to_string());
    }
    if trimmed.chars().any(char::is_control) {
        return Err("preview path contains control characters".to_string());
    }
    let decoded = if trimmed.starts_with("file://") {
        parse_file_uri(trimmed).ok_or_else(|| format!("invalid file URI: {trimmed}"))?
    } else {
        strip_line_suffix(trimmed).to_string()
    };
    let expanded = expand_home(&decoded);
    let candidate = if expanded.is_absolute() {
        expanded
    } else if let Some(base) = cwd {
        base.join(expanded)
    } else if let Ok(cur) = std::env::current_dir() {
        cur.join(expanded)
    } else {
        expanded
    };
    let canonical = std::fs::canonicalize(&candidate)
        .map_err(|e| format!("cannot access {}: {e}", candidate.display()))?;
    if !canonical.is_file() {
        return Err(format!("not a file: {}", canonical.display()));
    }
    let kind = classify_preview_file(&canonical)
        .ok_or_else(|| format!("unsupported preview file type: {}", canonical.display()))?;
    Ok((canonical, kind))
}

/// Markdown 内の相対画像パスを安全に正規化する（外部 URL・データ URI・非画像拡張子は `None`）
pub fn resolve_relative_image(src: &str, base_dir: &Path) -> Option<PathBuf> {
    let trimmed = src.trim();
    if trimmed.is_empty()
        || trimmed.contains(':')
        || trimmed.starts_with("//")
        || trimmed.chars().any(char::is_control)
    {
        return None;
    }
    let no_query = trimmed.split(['?', '#']).next()?;
    let rel = Path::new(no_query);
    if rel.is_absolute() {
        return None;
    }
    let canonical = std::fs::canonicalize(base_dir.join(rel)).ok()?;
    if !canonical.is_file() {
        return None;
    }
    image_mime_for_path(&canonical)?;
    Some(canonical)
}

/// カスタムプロトコル URL を生成する（macOS/Linux と Windows WebView2 の URL 形式差を吸収）
pub fn preview_protocol_url(token: &str) -> String {
    if cfg!(target_os = "windows") {
        format!("http://{PREVIEW_SCHEME}.localhost/{token}")
    } else {
        format!("{PREVIEW_SCHEME}://localhost/{token}")
    }
}

/// `allow_navigation` 用: このアプリ自身のプレビュー用カスタムプロトコル URL か
#[cfg(test)]
pub fn is_preview_protocol_url(url: &str) -> bool {
    url.starts_with(&format!("{PREVIEW_SCHEME}://localhost/"))
        || url.starts_with(&format!("http://{PREVIEW_SCHEME}.localhost/"))
        || url.starts_with(&format!("https://{PREVIEW_SCHEME}.localhost/"))
}

/// カスタムプロトコル URL からトークン部分を取り出す（パス区切りや不正文字は拒否）
pub fn extract_preview_token(uri: &str) -> Option<&str> {
    let without_query = uri.split(['?', '#']).next()?;
    let rest = without_query
        .strip_prefix(&format!("{PREVIEW_SCHEME}://localhost/"))
        .or_else(|| without_query.strip_prefix(&format!("http://{PREVIEW_SCHEME}.localhost/")))
        .or_else(|| without_query.strip_prefix(&format!("https://{PREVIEW_SCHEME}.localhost/")))?;
    let token = rest.split('/').next()?;
    if token.is_empty()
        || !token
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || b == b'-')
    {
        return None;
    }
    Some(token)
}

/// 単一 `Range: bytes=start-end` ヘッダーを `(start, end_inclusive)` に解釈する
pub fn parse_single_byte_range(header: &str, total: usize) -> Option<(usize, usize)> {
    if total == 0 {
        return None;
    }
    let spec = header.trim().strip_prefix("bytes=")?;
    if spec.contains(',') {
        return None;
    }
    let (start_s, end_s) = spec.split_once('-')?;
    if start_s.is_empty() {
        let suffix = end_s.parse::<usize>().ok()?;
        if suffix == 0 {
            return None;
        }
        let len = suffix.min(total);
        return Some((total - len, total - 1));
    }
    let start = start_s.parse::<usize>().ok()?;
    if start >= total {
        return None;
    }
    let end = if end_s.is_empty() {
        total - 1
    } else {
        end_s.parse::<usize>().ok()?.min(total - 1)
    };
    if end < start {
        return None;
    }
    Some((start, end))
}

#[derive(Debug, Default)]
struct RegistryInner {
    by_token: HashMap<String, PathBuf>,
    by_path: HashMap<PathBuf, String>,
}

/// トークン経由でのみ許可済みローカルファイルを配信するレジストリ（パストラバーサル防止）
#[derive(Clone, Default)]
pub struct PreviewRegistry {
    inner: Arc<Mutex<RegistryInner>>,
    next_id: Arc<AtomicU64>,
}

impl PreviewRegistry {
    pub fn new() -> Self {
        Self::default()
    }

    /// ファイルを登録してカスタムプロトコル URL を返す（同一ファイルは既存トークンを再利用）
    pub fn register(&self, canonical_path: PathBuf) -> String {
        let token = {
            let mut inner = self.inner.lock().unwrap_or_else(|e| e.into_inner());
            if let Some(existing) = inner.by_path.get(&canonical_path) {
                existing.clone()
            } else {
                let id = self.next_id.fetch_add(1, Ordering::Relaxed) + 1;
                let token = format!("f{id}");
                inner.by_token.insert(token.clone(), canonical_path.clone());
                inner.by_path.insert(canonical_path, token.clone());
                token
            }
        };
        preview_protocol_url(&token)
    }

    /// トークンに対応する許可済みファイルを読み込む（上限サイズ超過時は None）
    pub fn lookup_bytes(&self, token: &str) -> Option<(&'static str, Vec<u8>)> {
        let path = {
            let inner = self.inner.lock().unwrap_or_else(|e| e.into_inner());
            inner.by_token.get(token)?.clone()
        };
        let meta = std::fs::metadata(&path).ok()?;
        if !meta.is_file() || meta.len() > MAX_BINARY_BYTES {
            return None;
        }
        let mime = mime_for_path(&path);
        let bytes = std::fs::read(&path).ok()?;
        Some((mime, bytes))
    }

    /// テスト用: 登録件数
    #[cfg(test)]
    pub fn len(&self) -> usize {
        self.inner
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .by_token
            .len()
    }
}

/// カスタムプロトコルの HTTP レスポンスを構築する（PDF 向けに `Accept-Ranges` / `206` 対応）
pub fn build_preview_response(
    registry: &PreviewRegistry,
    uri: &str,
    range_header: Option<&str>,
) -> (u16, &'static str, Vec<(String, String)>, Vec<u8>) {
    let Some(token) = extract_preview_token(uri) else {
        return (404, "text/plain", vec![], b"Not Found".to_vec());
    };
    let Some((mime, bytes)) = registry.lookup_bytes(token) else {
        return (404, "text/plain", vec![], b"Not Found".to_vec());
    };
    let total = bytes.len();
    let mut headers = vec![
        ("Cache-Control".to_string(), "no-store".to_string()),
        ("Accept-Ranges".to_string(), "bytes".to_string()),
        ("X-Content-Type-Options".to_string(), "nosniff".to_string()),
    ];
    if let Some(range_val) = range_header {
        if let Some((start, end)) = parse_single_byte_range(range_val, total) {
            headers.push((
                "Content-Range".to_string(),
                format!("bytes {start}-{end}/{total}"),
            ));
            headers.push(("Content-Length".to_string(), (end - start + 1).to_string()));
            return (206, mime, headers, bytes[start..=end].to_vec());
        }
        headers.push(("Content-Range".to_string(), format!("bytes */{total}")));
        return (416, "text/plain", headers, Vec::new());
    }
    headers.push(("Content-Length".to_string(), total.to_string()));
    (200, mime, headers, bytes)
}

/// ファイルの更新時刻が変わっていれば自動リロードすべきか判定する
pub fn should_auto_reload_mtime(last: Option<SystemTime>, current: Option<SystemTime>) -> bool {
    matches!((last, current), (Some(prev), Some(now)) if now != prev)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn temp_dir(name: &str) -> PathBuf {
        let dir =
            std::env::temp_dir().join(format!("conductty-preview-{name}-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        dir
    }

    #[test]
    fn classifies_md_and_pdf_case_insensitively() {
        assert_eq!(
            classify_preview_file(Path::new("README.md")),
            Some(PreviewFileKind::Markdown)
        );
        assert_eq!(
            classify_preview_file(Path::new("docs/guide.MARKDOWN")),
            Some(PreviewFileKind::Markdown)
        );
        assert_eq!(
            classify_preview_file(Path::new("report.PDF")),
            Some(PreviewFileKind::Pdf)
        );
        // Phase 2 までは .html は対象外
        assert_eq!(classify_preview_file(Path::new("index.html")), None);
        assert_eq!(classify_preview_file(Path::new("main.rs")), None);
    }

    #[test]
    fn strips_line_and_fragment_suffixes() {
        assert_eq!(strip_line_suffix("docs/a.md:42"), "docs/a.md");
        assert_eq!(strip_line_suffix("docs/a.md:42:7"), "docs/a.md");
        assert_eq!(strip_line_suffix("docs/a.md#L12"), "docs/a.md");
        assert_eq!(strip_line_suffix("docs/a.md#L12-L20"), "docs/a.md");
        assert_eq!(strip_line_suffix("C:\\docs\\a.md"), "C:\\docs\\a.md");
        assert_eq!(strip_line_suffix("C:\\docs\\a.md:10"), "C:\\docs\\a.md");
    }

    #[test]
    fn resolves_relative_and_file_uri_paths() {
        let dir = temp_dir("resolve");
        let md = dir.join("note.md");
        let pdf = dir.join("spec.pdf");
        let html = dir.join("index.html");
        std::fs::write(&md, "# Hi").unwrap();
        std::fs::write(&pdf, b"%PDF-1.4").unwrap();
        std::fs::write(&html, "<h1>hi</h1>").unwrap();

        let (got_md, kind_md) = resolve_preview_path("note.md:3", Some(&dir)).unwrap();
        assert_eq!(kind_md, PreviewFileKind::Markdown);
        assert_eq!(got_md, std::fs::canonicalize(&md).unwrap());

        let canonical_pdf = std::fs::canonicalize(&pdf).unwrap();
        let pdf_str = canonical_pdf.to_string_lossy();
        let stripped = pdf_str.strip_prefix(r"\\?\").unwrap_or(&pdf_str);
        let slash_path = stripped.replace('\\', "/");
        let file_uri = if slash_path.starts_with('/') {
            format!("file://{slash_path}")
        } else {
            format!("file:///{slash_path}")
        };
        let (got_pdf, kind_pdf) = resolve_preview_path(&file_uri, None).unwrap();
        assert_eq!(kind_pdf, PreviewFileKind::Pdf);
        assert_eq!(got_pdf, canonical_pdf);

        assert!(resolve_preview_path("index.html", Some(&dir)).is_err());
        assert!(resolve_preview_path("missing.md", Some(&dir)).is_err());

        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn resolves_relative_images_and_rejects_external_or_non_image() {
        let dir = temp_dir("images");
        let img = dir.join("arch.png");
        let txt = dir.join("secret.txt");
        std::fs::write(&img, b"\x89PNG").unwrap();
        std::fs::write(&txt, b"secret").unwrap();

        assert_eq!(
            resolve_relative_image("./arch.png?v=1", &dir),
            Some(std::fs::canonicalize(&img).unwrap())
        );
        assert_eq!(
            resolve_relative_image("https://example.com/a.png", &dir),
            None
        );
        assert_eq!(
            resolve_relative_image("data:image/png;base64,abc", &dir),
            None
        );
        assert_eq!(resolve_relative_image("secret.txt", &dir), None);
        assert_eq!(resolve_relative_image("/etc/passwd", &dir), None);

        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn registry_serves_registered_pdf_and_supports_byte_ranges() {
        let dir = temp_dir("registry");
        let pdf = dir.join("doc.pdf");
        std::fs::write(&pdf, b"0123456789").unwrap();
        let canonical = std::fs::canonicalize(&pdf).unwrap();

        let reg = PreviewRegistry::new();
        let url1 = reg.register(canonical.clone());
        let url2 = reg.register(canonical);
        assert_eq!(url1, url2);
        assert_eq!(reg.len(), 1);
        assert!(is_preview_protocol_url(&url1));

        let (status, mime, headers, body) = build_preview_response(&reg, &url1, None);
        assert_eq!(status, 200);
        assert_eq!(mime, "application/pdf");
        assert_eq!(body, b"0123456789");
        assert!(
            headers
                .iter()
                .any(|(k, v)| k == "Accept-Ranges" && v == "bytes")
        );

        let (status, mime, headers, body) = build_preview_response(&reg, &url1, Some("bytes=2-5"));
        assert_eq!(status, 206);
        assert_eq!(mime, "application/pdf");
        assert_eq!(body, b"2345");
        assert!(
            headers
                .iter()
                .any(|(k, v)| k == "Content-Range" && v == "bytes 2-5/10")
        );

        let (status, _, _, body) = build_preview_response(&reg, &url1, Some("bytes=-3"));
        assert_eq!(status, 206);
        assert_eq!(body, b"789");

        let (status, _, _, _) = build_preview_response(&reg, &url1, Some("bytes=99-100"));
        assert_eq!(status, 416);

        let bad_url = preview_protocol_url("unknown");
        let (status, _, _, _) = build_preview_response(&reg, &bad_url, None);
        assert_eq!(status, 404);

        let traversal = format!("{PREVIEW_SCHEME}://localhost/../../etc/passwd");
        let (status, _, _, _) = build_preview_response(&reg, &traversal, None);
        assert_eq!(status, 404);

        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn parse_single_byte_range_handles_edge_cases() {
        assert_eq!(parse_single_byte_range("bytes=0-0", 10), Some((0, 0)));
        assert_eq!(parse_single_byte_range("bytes=5-", 10), Some((5, 9)));
        assert_eq!(parse_single_byte_range("bytes=5-999", 10), Some((5, 9)));
        assert_eq!(parse_single_byte_range("bytes=-50", 10), Some((0, 9)));
        assert_eq!(parse_single_byte_range("bytes=-0", 10), None);
        assert_eq!(parse_single_byte_range("bytes=5-3", 10), None);
        assert_eq!(parse_single_byte_range("bytes=0-1, 2-3", 10), None);
        assert_eq!(parse_single_byte_range("bytes=0-1", 0), None);
    }

    #[test]
    fn should_auto_reload_mtime_triggers_only_on_change() {
        let t1 = SystemTime::UNIX_EPOCH + std::time::Duration::from_secs(10);
        let t2 = SystemTime::UNIX_EPOCH + std::time::Duration::from_secs(11);
        assert!(should_auto_reload_mtime(Some(t1), Some(t2)));
        assert!(!should_auto_reload_mtime(Some(t1), Some(t1)));
        assert!(!should_auto_reload_mtime(None, Some(t1)));
        assert!(!should_auto_reload_mtime(Some(t1), None));
    }
}
