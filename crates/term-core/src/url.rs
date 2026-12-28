use crate::cell::Cell;

/// ホバー中または検出されたリンクの行・列スパンと URL。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct HoveredLink {
    pub row: usize,
    pub start_col: usize,
    pub end_col: usize,
    pub url: String,
}

impl HoveredLink {
    /// 指定された `(row, col)` がこのリンクのスパン内かどうかを返す。
    pub fn contains(&self, row: usize, col: usize) -> bool {
        self.row == row && (self.start_col..=self.end_col).contains(&col)
    }
}

/// 安全な `http://` または `https://` URL かどうかを検証する。
pub fn validate_http_url(url: &str) -> Result<&str, String> {
    let trimmed = url.trim();
    if !(trimmed.starts_with("https://") || trimmed.starts_with("http://")) {
        return Err("URL must use http:// or https://".to_string());
    }
    if trimmed
        .chars()
        .any(|c| c.is_control() || c.is_whitespace() || matches!(c, '"' | '\'' | '<' | '>' | '`'))
    {
        return Err("URL contains invalid characters".to_string());
    }
    let after_scheme = trimmed
        .strip_prefix("https://")
        .or_else(|| trimmed.strip_prefix("http://"))
        .unwrap_or("");
    if after_scheme.is_empty() || after_scheme.starts_with('/') {
        return Err("URL host is empty".to_string());
    }
    Ok(trimmed)
}

/// 安全なローカル `file://` URI（ホストが空または `localhost`）からパス文字列を取り出す。
pub fn parse_file_uri(uri: &str) -> Option<String> {
    let trimmed = uri.trim();
    if trimmed
        .chars()
        .any(|c| c.is_control() || matches!(c, '"' | '\'' | '<' | '>' | '`'))
    {
        return None;
    }
    let after = trimmed.strip_prefix("file://")?;
    let path_part = if let Some(rest) = after.strip_prefix("localhost/") {
        format!("/{rest}")
    } else if after.starts_with('/') {
        after.to_string()
    } else {
        return None;
    };
    let no_query = path_part.split(['?', '#']).next()?;
    let decoded = percent_decode(no_query)?;
    // Windows の `file:///C:/...` を `C:/...` に整える
    let bytes = decoded.as_bytes();
    if bytes.len() >= 3 && bytes[0] == b'/' && bytes[1].is_ascii_alphabetic() && bytes[2] == b':' {
        Some(decoded[1..].to_string())
    } else {
        Some(decoded)
    }
}

fn percent_decode(input: &str) -> Option<String> {
    let bytes = input.as_bytes();
    let mut out = Vec::with_capacity(bytes.len());
    let mut i = 0;
    while i < bytes.len() {
        if bytes[i] == b'%' {
            if i + 2 >= bytes.len() {
                return None;
            }
            let hi = (bytes[i + 1] as char).to_digit(16)?;
            let lo = (bytes[i + 2] as char).to_digit(16)?;
            out.push(((hi << 4) | lo) as u8);
            i += 3;
        } else {
            out.push(bytes[i]);
            i += 1;
        }
    }
    String::from_utf8(out).ok()
}

/// Phase 1 のプレビュー対象拡張子（`.md` / `.markdown` / `.pdf`、末尾の `:line[:col]` / `#L...` を許容）か判定する。
pub fn is_previewable_file_path(raw: &str) -> bool {
    let trimmed = raw.trim();
    if trimmed.is_empty()
        || trimmed.starts_with("http://")
        || trimmed.starts_with("https://")
        || trimmed.chars().any(char::is_control)
    {
        return false;
    }
    let candidate = if trimmed.starts_with("file://") {
        let Some(p) = parse_file_uri(trimmed) else {
            return false;
        };
        p
    } else {
        strip_path_location_suffix(trimmed).to_string()
    };
    let Some(file_name) = candidate.rsplit(['/', '\\']).next() else {
        return false;
    };
    let Some((stem, ext)) = file_name.rsplit_once('.') else {
        return false;
    };
    !stem.is_empty()
        && (ext.eq_ignore_ascii_case("md")
            || ext.eq_ignore_ascii_case("markdown")
            || ext.eq_ignore_ascii_case("pdf"))
}

fn strip_path_location_suffix(s: &str) -> &str {
    let mut cur = s;
    if let Some((base, frag)) = cur.rsplit_once('#')
        && !base.is_empty()
        && (frag.starts_with('L') || frag.starts_with('l'))
        && frag.split('-').all(|part| {
            let digits = part.strip_prefix(['L', 'l']).unwrap_or(part);
            !digits.is_empty() && digits.bytes().all(|b| b.is_ascii_digit())
        })
    {
        cur = base;
    }
    for _ in 0..2 {
        let Some((base, tail)) = cur.rsplit_once(':') else {
            break;
        };
        let is_drive = base.len() == 1 && base.as_bytes()[0].is_ascii_alphabetic();
        if !is_drive && !tail.is_empty() && tail.bytes().all(|b| b.is_ascii_digit()) {
            cur = base;
        } else {
            break;
        }
    }
    cur
}

/// 1行分のセルアクセス関数から、指定 `(row, col)` にあるリンク（OSC 8 優先 + プレーンテキスト URL / プレビュー対象ファイルパス）を返す。
pub fn link_at_in_row<'a, F>(
    cols: usize,
    row: usize,
    col: usize,
    cell_at: F,
    links: &[String],
) -> Option<HoveredLink>
where
    F: Fn(usize) -> Option<&'a Cell>,
{
    if col >= cols {
        return None;
    }

    // OSC 8 リンクがあるセルでは OSC 8 を優先する
    if let Some(link_id) = cell_at(col).and_then(|c| c.link) {
        let uri = links.get(link_id as usize)?;
        let safe_url = if let Ok(http) = validate_http_url(uri) {
            http.to_string()
        } else if is_previewable_file_path(uri) {
            uri.trim().to_string()
        } else {
            return None;
        };
        let mut start_col = col;
        while start_col > 0 && cell_at(start_col - 1).and_then(|c| c.link) == Some(link_id) {
            start_col -= 1;
        }
        let mut end_col = col;
        while end_col + 1 < cols && cell_at(end_col + 1).and_then(|c| c.link) == Some(link_id) {
            end_col += 1;
        }
        return Some(HoveredLink {
            row,
            start_col,
            end_col,
            url: safe_url,
        });
    }

    // プレーンテキスト URL を左から走査して col を含むスパンを探す
    let mut row_chars: Vec<(usize, char)> = Vec::with_capacity(cols);
    for c in 0..cols {
        if let Some(cell) = cell_at(c)
            && cell.ch != '\0'
        {
            row_chars.push((c, cell.ch));
        }
    }

    let mut i = 0;
    while i < row_chars.len() {
        let scheme_len = if starts_with_ascii(&row_chars[i..], "https://") {
            8
        } else if starts_with_ascii(&row_chars[i..], "http://") {
            7
        } else {
            i += 1;
            continue;
        };

        if i > 0 && row_chars[i - 1].1.is_ascii_alphanumeric() {
            i += 1;
            continue;
        }

        let mut j = i + scheme_len;
        while j < row_chars.len() && is_url_body_char(row_chars[j].1) {
            j += 1;
        }

        let trimmed_len = trim_url_end(&row_chars[i..j]);
        if trimmed_len > scheme_len {
            let candidate: String = row_chars[i..i + trimmed_len]
                .iter()
                .map(|(_, ch)| *ch)
                .collect();
            if validate_http_url(&candidate).is_ok() {
                let start_col = row_chars[i].0;
                let end_col = row_chars[i + trimmed_len - 1].0;
                if (start_col..=end_col).contains(&col) {
                    return Some(HoveredLink {
                        row,
                        start_col,
                        end_col,
                        url: candidate,
                    });
                }
                i += trimmed_len;
                continue;
            }
        }

        i += 1;
    }

    // プレーンテキストのプレビュー対象ファイルパス（.md / .markdown / .pdf）も検出する
    let mut k = 0;
    while k < row_chars.len() {
        while k < row_chars.len() && is_path_delimiter(row_chars[k].1) {
            k += 1;
        }
        let start = k;
        while k < row_chars.len() && !is_path_delimiter(row_chars[k].1) {
            k += 1;
        }
        if start == k {
            continue;
        }
        let trimmed_len = trim_url_end(&row_chars[start..k]);
        if trimmed_len == 0 {
            continue;
        }
        let candidate: String = row_chars[start..start + trimmed_len]
            .iter()
            .map(|(_, ch)| *ch)
            .collect();
        if is_previewable_file_path(&candidate) {
            let start_col = row_chars[start].0;
            let end_col = row_chars[start + trimmed_len - 1].0;
            if (start_col..=end_col).contains(&col) {
                return Some(HoveredLink {
                    row,
                    start_col,
                    end_col,
                    url: candidate,
                });
            }
        }
    }

    None
}

fn is_path_delimiter(c: char) -> bool {
    c.is_control()
        || c.is_whitespace()
        || matches!(
            c,
            '<' | '>' | '"' | '\'' | '`' | '(' | ')' | '[' | ']' | '{' | '}' | '|' | ',' | ';'
        )
}

fn starts_with_ascii(slice: &[(usize, char)], prefix: &str) -> bool {
    slice.len() >= prefix.len()
        && slice
            .iter()
            .zip(prefix.chars())
            .all(|((_, ch), p)| *ch == p)
}

fn is_url_body_char(c: char) -> bool {
    c.is_ascii()
        && !c.is_ascii_control()
        && !c.is_ascii_whitespace()
        && !matches!(c, '<' | '>' | '"' | '\'' | '`')
}

fn trim_url_end(slice: &[(usize, char)]) -> usize {
    let mut len = slice.len();
    while len > 0 {
        let last = slice[len - 1].1;
        match last {
            '.' | ',' | ';' | ':' | '!' | '?' => len -= 1,
            ')' => {
                if has_excess_closing(&slice[..len], '(', ')') {
                    len -= 1;
                } else {
                    break;
                }
            }
            ']' => {
                if has_excess_closing(&slice[..len], '[', ']') {
                    len -= 1;
                } else {
                    break;
                }
            }
            '}' => {
                if has_excess_closing(&slice[..len], '{', '}') {
                    len -= 1;
                } else {
                    break;
                }
            }
            _ => break,
        }
    }
    len
}

fn has_excess_closing(slice: &[(usize, char)], open: char, close: char) -> bool {
    let mut opens = 0usize;
    let mut closes = 0usize;
    for (_, ch) in slice {
        if *ch == open {
            opens += 1;
        } else if *ch == close {
            closes += 1;
        }
    }
    closes > opens
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::grid::TerminalGrid;

    #[test]
    fn validate_http_url_accepts_safe_urls_and_rejects_unsafe() {
        assert!(validate_http_url("https://github.com/a/b").is_ok());
        assert!(validate_http_url("http://localhost:8080/x").is_ok());
        assert!(validate_http_url("javascript:alert(1)").is_err());
        assert!(validate_http_url("file:///etc/passwd").is_err());
        assert!(validate_http_url("https://example.com/a\"&calc").is_err());
        assert!(validate_http_url("https://example.com/\nfoo").is_err());
        assert!(validate_http_url("https://").is_err());
        assert!(validate_http_url("https:///path").is_err());
    }

    #[test]
    fn detects_plain_text_http_and_https_urls_with_exact_span() {
        let mut grid = TerminalGrid::new(60, 4);
        grid.feed_bytes(b"Visit https://example.com/docs?a=1#top now\r\n");
        grid.feed_bytes(b"Also http://localhost:3000/api works\r\n");

        let snap = grid.snapshot();
        // "Visit " = 6 chars (cols 0..=5), URL = cols 6..=37
        let link1 = snap.link_at(10, 0).expect("detect https url");
        assert_eq!(
            link1,
            HoveredLink {
                row: 0,
                start_col: 6,
                end_col: 37,
                url: "https://example.com/docs?a=1#top".to_string(),
            }
        );
        assert!(link1.contains(0, 6));
        assert!(link1.contains(0, 37));
        assert!(!link1.contains(0, 5));
        assert!(!link1.contains(0, 38));
        assert!(!link1.contains(1, 10));

        assert!(snap.link_at(0, 0).is_none());
        assert!(snap.link_at(39, 0).is_none());

        // "Also " = 5 chars (cols 0..=4), URL = cols 5..=29
        let link2 = grid.link_at(5, 1).expect("detect http url on grid");
        assert_eq!(link2.url, "http://localhost:3000/api");
        assert_eq!(link2.start_col, 5);
        assert_eq!(link2.end_col, 29);
    }

    #[test]
    fn detects_multiple_urls_on_same_line() {
        let mut grid = TerminalGrid::new(80, 2);
        grid.feed_bytes(b"A: https://first.example.com, B: https://second.example.org/x;");

        let snap = grid.snapshot();
        let first = snap.link_at(5, 0).expect("first url");
        assert_eq!(first.url, "https://first.example.com");
        assert_eq!((first.start_col, first.end_col), (3, 27));

        let second = snap.link_at(35, 0).expect("second url");
        assert_eq!(second.url, "https://second.example.org/x");
        assert_eq!((second.start_col, second.end_col), (33, 60));

        assert!(snap.link_at(28, 0).is_none()); // ','
        assert!(snap.link_at(61, 0).is_none()); // ';'
    }

    #[test]
    fn trims_trailing_punctuation_and_preserves_balanced_brackets() {
        let mut grid = TerminalGrid::new(100, 5);
        grid.feed_bytes(b"(https://example.com/a).\r\n");
        grid.feed_bytes(b"https://en.wikipedia.org/wiki/Rust_(programming_language).\r\n");
        grid.feed_bytes(b"[https://example.com/path[1]]:\r\n");
        grid.feed_bytes(b"'https://example.com/quoted' \"https://example.com/dbl\" <https://example.com/ang>\r\n");

        let snap = grid.snapshot();
        assert_eq!(
            snap.link_at(5, 0).map(|l| l.url),
            Some("https://example.com/a".to_string())
        );
        assert!(snap.link_at(0, 0).is_none()); // '('
        assert!(snap.link_at(22, 0).is_none()); // ')'

        let wiki = snap.link_at(10, 1).expect("wiki url with balanced parens");
        assert_eq!(
            wiki.url,
            "https://en.wikipedia.org/wiki/Rust_(programming_language)"
        );
        assert_eq!(wiki.end_col, 56);

        let bracketed = snap.link_at(5, 2).expect("bracketed url");
        assert_eq!(bracketed.url, "https://example.com/path[1]");

        assert_eq!(
            snap.link_at(5, 3).map(|l| l.url),
            Some("https://example.com/quoted".to_string())
        );
        assert_eq!(
            snap.link_at(35, 3).map(|l| l.url),
            Some("https://example.com/dbl".to_string())
        );
        assert_eq!(
            snap.link_at(60, 3).map(|l| l.url),
            Some("https://example.com/ang".to_string())
        );
    }

    #[test]
    fn osc8_takes_priority_and_rejects_unsafe_schemes() {
        let mut grid = TerminalGrid::new(80, 3);
        grid.feed_bytes(
            b"\x1b]8;;https://osc8.example.com\x07https://text.example.com\x1b]8;;\x07\r\n",
        );
        grid.feed_bytes(b"\x1b]8;;javascript:alert(1)\x07click\x1b]8;;\x07\r\n");
        grid.feed_bytes(b"https://.");

        let snap = grid.snapshot();
        let osc = snap.link_at(2, 0).expect("osc8 link");
        assert_eq!(osc.url, "https://osc8.example.com");
        assert_eq!((osc.start_col, osc.end_col), (0, 23));

        assert!(snap.link_at(2, 1).is_none());
        assert!(snap.link_at(2, 2).is_none());
    }

    #[test]
    fn handles_wide_chars_before_and_after_url() {
        let mut grid = TerminalGrid::new(60, 1);
        grid.feed_bytes("参照: https://example.com/ok。".as_bytes());

        let snap = grid.snapshot();
        // "参照: " -> '参'(0..1), '照'(2..3), ':'(4), ' '(5) => url starts at col 6
        let link = snap.link_at(10, 0).expect("url after wide chars");
        assert_eq!(link.url, "https://example.com/ok");
        assert_eq!(link.start_col, 6);
        assert_eq!(link.end_col, 27);
    }

    #[test]
    fn parses_file_uris_and_detects_previewable_paths() {
        assert_eq!(
            parse_file_uri("file:///tmp/hello%20world.md"),
            Some("/tmp/hello world.md".to_string())
        );
        assert_eq!(
            parse_file_uri("file://localhost/Users/me/spec.pdf"),
            Some("/Users/me/spec.pdf".to_string())
        );
        assert_eq!(
            parse_file_uri("file:///C:/docs/a.md"),
            Some("C:/docs/a.md".to_string())
        );
        assert_eq!(parse_file_uri("file://evil.example/a.md"), None);

        assert!(is_previewable_file_path("README.md"));
        assert!(is_previewable_file_path("./docs/guide.markdown:12:4"));
        assert!(is_previewable_file_path("/tmp/report.PDF#L3"));
        assert!(is_previewable_file_path("file:///tmp/doc.pdf"));
        assert!(!is_previewable_file_path(".md"));
        assert!(!is_previewable_file_path("index.html"));
        assert!(!is_previewable_file_path("https://example.com/a.md"));
    }

    #[test]
    fn detects_plain_text_and_osc8_previewable_file_paths() {
        let mut grid = TerminalGrid::new(90, 3);
        grid.feed_bytes(b"See ./docs/guide.md:12 and report.pdf.\r\n");
        grid.feed_bytes(b"\x1b]8;;file:///tmp/spec.pdf\x07Open Spec\x1b]8;;\x07\r\n");
        grid.feed_bytes(b"Ignore index.html and .md");

        let snap = grid.snapshot();
        let md = snap.link_at(8, 0).expect("detect md path");
        assert_eq!(md.url, "./docs/guide.md:12");
        assert_eq!((md.start_col, md.end_col), (4, 21));

        let pdf = snap.link_at(29, 0).expect("detect pdf path");
        assert_eq!(pdf.url, "report.pdf");
        assert_eq!((pdf.start_col, pdf.end_col), (27, 36));

        let osc = snap.link_at(2, 1).expect("detect osc8 file uri");
        assert_eq!(osc.url, "file:///tmp/spec.pdf");
        assert_eq!((osc.start_col, osc.end_col), (0, 8));

        assert!(snap.link_at(10, 2).is_none());
        assert!(snap.link_at(23, 2).is_none());
    }
}
