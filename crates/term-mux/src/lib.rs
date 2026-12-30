use std::future::Future;
use std::path::{Path, PathBuf};
use std::sync::{Arc, Once};
use std::time::Duration;

use serde::{Deserialize, Serialize};
use term_core::agent::OscAgentState;
use term_core::grid::GridSnapshot;
use term_core::layout::{NavDirection, PaneId, SplitDirection, WorkspaceManager};
use tokio::io::{AsyncBufRead, AsyncBufReadExt, AsyncWriteExt, BufReader};
use tokio::net::{TcpListener, TcpStream};

pub mod session;

pub const DEFAULT_IPC_ADDR: &str = "127.0.0.1:47321";
pub const DEFAULT_MUX_SERVER_ADDR: &str = "127.0.0.1:47322";

/// IPC / mux サーバーが同時に受け付ける接続数の上限
pub const MAX_IPC_CONNECTIONS: usize = 64;
/// 認証前（接続の最初の行）に読む長さの上限。これを超える行は先頭でトークンを示せた場合だけ読み続ける
pub const MAX_PREAUTH_LINE_BYTES: usize = 4096;
/// 接続してから最初の要求行を受け取るまでの猶予
pub const PREAUTH_TIMEOUT: Duration = Duration::from_secs(5);
/// 認証済み接続で次の要求行を待つ時間
pub const IPC_IDLE_TIMEOUT: Duration = Duration::from_secs(30);
const ACCEPT_ERROR_BACKOFF: Duration = Duration::from_millis(50);

/// `host:port` がループバック（127.0.0.0/8, ::1, localhost）を指すか
pub fn is_loopback_addr(addr: &str) -> bool {
    if let Ok(sa) = addr.parse::<std::net::SocketAddr>() {
        return sa.ip().is_loopback();
    }
    addr.rsplit_once(':').is_some_and(|(host, port)| {
        host.eq_ignore_ascii_case("localhost") && port.parse::<u16>().is_ok()
    })
}

/// 環境変数の値を検証する。未設定・空は既定値、非ループバックは既定値を `Err` で返す（呼び出し側で警告する）
fn loopback_addr_or_default(raw: Option<String>, default: &str) -> Result<String, String> {
    match raw.map(|s| s.trim().to_string()).filter(|s| !s.is_empty()) {
        Some(addr) if is_loopback_addr(&addr) => Ok(addr),
        Some(_) => Err(default.to_string()),
        None => Ok(default.to_string()),
    }
}

fn loopback_addr_from_env(var: &str, default: &str, warned: &Once) -> String {
    let raw = std::env::var(var).ok();
    loopback_addr_or_default(raw.clone(), default).unwrap_or_else(|fallback| {
        warned.call_once(|| {
            eprintln!(
                "[conductty] {var}={} is not a loopback address; using {fallback}",
                raw.unwrap_or_default()
            );
        });
        fallback
    })
}

/// GUI IPC サーバーの待ち受け・接続先アドレス（`CONDUCTTY_IPC_ADDR` でテスト用に上書き可能。ループバックのみ）
pub fn ipc_addr() -> String {
    static WARNED: Once = Once::new();
    loopback_addr_from_env("CONDUCTTY_IPC_ADDR", DEFAULT_IPC_ADDR, &WARNED)
}

/// マルチプレクササーバーの待ち受け・接続先アドレス（`CONDUCTTY_MUX_ADDR` でテスト用に上書き可能。ループバックのみ）
pub fn mux_server_addr() -> String {
    static WARNED: Once = Once::new();
    loopback_addr_from_env("CONDUCTTY_MUX_ADDR", DEFAULT_MUX_SERVER_ADDR, &WARNED)
}

/// IPC の accept ループ。accept 失敗では止まらず、同時接続数を `max_conns` に制限する
/// （上限超過の接続は即座に閉じる）。permit は接続を処理するタスクが終わるまで保持する
pub async fn serve_ipc_connections<F, Fut>(
    listener: TcpListener,
    max_conns: usize,
    log_tag: &str,
    mut handle: F,
) where
    F: FnMut(TcpStream) -> Fut,
    Fut: Future<Output = ()> + Send + 'static,
{
    let limit = Arc::new(tokio::sync::Semaphore::new(max_conns));
    loop {
        let stream = match listener.accept().await {
            Ok((stream, _)) => stream,
            Err(e) => {
                eprintln!("{log_tag} IPC accept failed: {e}");
                tokio::time::sleep(ACCEPT_ERROR_BACKOFF).await;
                continue;
            }
        };
        let Ok(permit) = Arc::clone(&limit).try_acquire_owned() else {
            continue;
        };
        let conn = handle(stream);
        tokio::spawn(async move {
            let _permit = permit;
            conn.await;
        });
    }
}
/// conductty-server とアプリでやり取りするデータの版。GridSnapshot などの形を変えたら上げる
/// 3: セルの色を番号・既定色のまま送るようにした
/// 4: PollUpdates / Delta による差分ロングポーリングを追加
/// 5: GridSnapshot にシェルの PID を追加（プロセスツリーによるエージェント検出）
/// 6: GridSnapshot に行ごとの自動折り返し (row_wrapped) を追加（選択コピーで改行を入れない）
pub const MUX_PROTOCOL_VERSION: u32 = 6;
pub const MAX_IPC_REQUEST_BYTES: usize = 1024 * 1024;
pub const MAX_IPC_RESPONSE_BYTES: usize = 32 * 1024 * 1024;

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct AuthEnvelope {
    pub token: String,
    #[serde(flatten)]
    pub req: MuxRequest,
}

pub fn constant_time_eq(a: &str, b: &str) -> bool {
    constant_time_eq_bytes(a.as_bytes(), b.as_bytes())
}

fn constant_time_eq_bytes(ab: &[u8], bb: &[u8]) -> bool {
    if ab.len() != bb.len() {
        return false;
    }
    let mut diff = 0u8;
    for (&x, &y) in ab.iter().zip(bb.iter()) {
        diff |= x ^ y;
    }
    diff == 0
}

fn ipc_token_path() -> Option<PathBuf> {
    #[cfg(target_os = "windows")]
    let home = std::env::var_os("USERPROFILE")
        .or_else(|| std::env::var_os("HOME"))
        .map(PathBuf::from);
    #[cfg(not(target_os = "windows"))]
    let home = std::env::var_os("HOME")
        .or_else(|| std::env::var_os("USERPROFILE"))
        .map(PathBuf::from);
    home.map(|h| h.join(".config").join("conductty").join(".ipc_token"))
}

fn generate_random_token() -> Result<String, String> {
    let mut bytes = [0u8; 32];
    getrandom::fill(&mut bytes).map_err(|e| format!("failed to generate random IPC token: {e}"))?;
    Ok(bytes.iter().map(|b| format!("{b:02x}")).collect())
}

fn read_verified_token_file(path: &Path) -> Result<Option<String>, String> {
    let meta = match std::fs::symlink_metadata(path) {
        Ok(m) => m,
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Ok(None),
        Err(e) => return Err(format!("failed to stat IPC token: {e}")),
    };
    if meta.file_type().is_symlink() || !meta.is_file() {
        return Err(format!(
            "IPC token path is not a regular file: {}",
            path.display()
        ));
    }
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        // 他ユーザーに読まれた可能性のあるトークンは使い回さず、消して 0600 で作り直させる
        if meta.permissions().mode() & 0o077 != 0 {
            match std::fs::remove_file(path) {
                Ok(()) => return Ok(None),
                Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Ok(None),
                Err(e) => return Err(format!("failed to remove insecure IPC token: {e}")),
            }
        }
    }
    let content =
        std::fs::read_to_string(path).map_err(|e| format!("failed to read IPC token: {e}"))?;
    let trimmed = content.trim();
    if trimmed.len() >= 32 {
        Ok(Some(trimmed.to_string()))
    } else {
        Ok(None)
    }
}

pub fn read_or_create_ipc_token() -> Result<String, String> {
    let path =
        ipc_token_path().ok_or_else(|| "cannot resolve home dir for IPC token".to_string())?;
    read_or_create_ipc_token_at(&path)
}

pub fn read_or_create_ipc_token_at(path: &Path) -> Result<String, String> {
    if let Some(tok) = read_verified_token_file(path)? {
        return Ok(tok);
    }
    if let Some(parent) = path.parent() {
        std::fs::create_dir_all(parent).map_err(|e| format!("failed to create token dir: {e}"))?;
    }
    let token = generate_random_token()?;

    let create_res = {
        let mut opts = std::fs::OpenOptions::new();
        opts.create_new(true).write(true);
        #[cfg(unix)]
        {
            use std::os::unix::fs::OpenOptionsExt;
            opts.mode(0o600);
        }
        opts.open(path)
    };

    match create_res {
        Ok(mut f) => {
            use std::io::Write;
            f.write_all(token.as_bytes())
                .map_err(|e| format!("failed to write IPC token: {e}"))?;
            f.sync_all()
                .map_err(|e| format!("failed to sync IPC token: {e}"))?;
            Ok(token)
        }
        Err(e) if e.kind() == std::io::ErrorKind::AlreadyExists => {
            // 別プロセスが同時作成中の可能性に備えて短時間リトライして読み直す
            for _ in 0..10 {
                if let Some(tok) = read_verified_token_file(path)? {
                    return Ok(tok);
                }
                std::thread::sleep(std::time::Duration::from_millis(10));
            }
            Err(format!(
                "IPC token file exists but remained empty: {}",
                path.display()
            ))
        }
        Err(e) => Err(format!("failed to create IPC token: {e}")),
    }
}

/// 改行か EOF まで `buf` に追記する。`buf` の合計が `max_bytes` を超える場合は上限ぶんだけ追記してエラーを返す
async fn read_line_into<R: AsyncBufRead + Unpin>(
    reader: &mut R,
    buf: &mut Vec<u8>,
    max_bytes: usize,
) -> Result<(), String> {
    loop {
        let avail = reader
            .fill_buf()
            .await
            .map_err(|e| format!("IPC 受信失敗: {e}"))?;
        if avail.is_empty() {
            return Ok(());
        }
        let (take, done) = match avail.iter().position(|&b| b == b'\n') {
            Some(pos) => (pos + 1, true),
            None => (avail.len(), false),
        };
        let room = max_bytes.saturating_sub(buf.len());
        if take > room {
            buf.extend_from_slice(&avail[..room]);
            reader.consume(room);
            return Err(format!("IPC line exceeds max {max_bytes} bytes"));
        }
        buf.extend_from_slice(&avail[..take]);
        reader.consume(take);
        if done {
            return Ok(());
        }
    }
}

fn line_from_bytes(buf: Vec<u8>) -> Result<Option<String>, String> {
    if buf.is_empty() {
        return Ok(None);
    }
    String::from_utf8(buf)
        .map(Some)
        .map_err(|e| format!("IPC UTF-8 error: {e}"))
}

pub async fn read_bounded_line<R: AsyncBufRead + Unpin>(
    reader: &mut R,
    max_bytes: usize,
) -> Result<Option<String>, String> {
    let mut buf = Vec::new();
    read_line_into(reader, &mut buf, max_bytes).await?;
    line_from_bytes(buf)
}

/// 認証前の最初の行を読む。`MAX_PREAUTH_LINE_BYTES` を超える行は、先頭が正しいトークン
/// （`{"token":"<token>"`、本クレートのクライアントは常にこの形で送る）のときだけ `MAX_IPC_REQUEST_BYTES` まで読み続ける
pub async fn read_preauth_line<R: AsyncBufRead + Unpin>(
    reader: &mut R,
    expected_token: &str,
) -> Result<Option<String>, String> {
    let mut buf = Vec::new();
    if let Err(e) = read_line_into(reader, &mut buf, MAX_PREAUTH_LINE_BYTES).await {
        let prefix = format!("{{\"token\":\"{expected_token}\"");
        let authed = buf
            .get(..prefix.len())
            .is_some_and(|p| constant_time_eq_bytes(p, prefix.as_bytes()));
        if !authed {
            return Err(e);
        }
        read_line_into(reader, &mut buf, MAX_IPC_REQUEST_BYTES).await?;
    }
    line_from_bytes(buf)
}

/// サーバー側で接続ごとの次の要求行を読む。最初の行（未認証）は `PREAUTH_TIMEOUT` と長さ上限付き、
/// 以降は `IPC_IDLE_TIMEOUT`。タイムアウトは `Ok(None)`（黙って切断）として返す
pub async fn read_ipc_request_line<R: AsyncBufRead + Unpin>(
    reader: &mut R,
    expected_token: &str,
    first: bool,
) -> Result<Option<String>, String> {
    let res = if first {
        tokio::time::timeout(PREAUTH_TIMEOUT, read_preauth_line(reader, expected_token)).await
    } else {
        tokio::time::timeout(
            IPC_IDLE_TIMEOUT,
            read_bounded_line(reader, MAX_IPC_REQUEST_BYTES),
        )
        .await
    };
    res.unwrap_or(Ok(None))
}

pub fn parse_authenticated_request(line: &str, expected_token: &str) -> Result<MuxRequest, String> {
    let env: AuthEnvelope =
        serde_json::from_str(line).map_err(|e| format!("invalid request: {e}"))?;
    if !constant_time_eq(&env.token, expected_token) {
        return Err("unauthorized IPC request".to_string());
    }
    Ok(env.req)
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct PaneInfo {
    pub pane_id: PaneId,
    pub workspace: String,
    pub tab_index: usize,
    pub focused: bool,
    #[serde(default)]
    pub name: Option<String>,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct SpaceInfo {
    pub index: usize,
    pub name: String,
    pub tabs: usize,
    pub panes: usize,
    pub active: bool,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct AgentInfo {
    pub pane_id: PaneId,
    pub workspace: String,
    pub tab_index: usize,
    pub kind: String,
    pub status: String,
    pub summary: String,
}

#[derive(Debug, Clone, Copy, Serialize, Deserialize, PartialEq, Eq)]
pub enum SpawnKind {
    SplitRight,
    SplitDown,
    NewTab,
    NewWorkspace,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(tag = "type", rename_all = "snake_case")]
pub enum MuxRequest {
    Ping,
    /// server の版を問い合わせる。版 1 の server はこの要求を知らずエラーを返す
    Hello,
    ListPanes,
    ListSpaces,
    ListAgents,
    CapturePane {
        pane_id: PaneId,
    },
    SendKeys {
        pane_id: Option<PaneId>,
        text: String,
        broadcast: bool,
    },
    Attach,
    PollSnapshots,
    PollUpdates {
        layout_seq: u64,
        pane_gens: Vec<(PaneId, u64)>,
    },
    WriteBytes {
        pane_id: PaneId,
        bytes: Vec<u8>,
    },
    ResizePane {
        pane_id: PaneId,
        cols: usize,
        rows: usize,
    },
    ScrollPane {
        pane_id: PaneId,
        delta: isize,
    },
    JumpToPrompt {
        pane_id: PaneId,
        delta: isize,
    },
    ResetScroll {
        pane_id: PaneId,
    },
    SpawnPane {
        kind: SpawnKind,
    },
    SwitchWorkspace {
        idx: usize,
    },
    SwitchTab {
        idx: usize,
    },
    FocusPane {
        pane_id: PaneId,
    },
    RenameWorkspace {
        idx: usize,
        name: String,
    },
    RenameTab {
        ws_idx: usize,
        tab_idx: usize,
        name: String,
    },
    RenamePane {
        pane_id: PaneId,
        name: String,
    },
    CloseWorkspace {
        idx: usize,
    },
    CloseTab {
        idx: usize,
    },
    ClosePane {
        pane_id: PaneId,
    },
    ResizeSplit {
        dir: NavDirection,
    },
    ToggleZoom,
    SetTheme {
        theme: String,
    },
    /// Right Drawer でローカルファイル（Phase 1: `.md` / `.pdf`）をプレビューする
    PreviewFile {
        path: String,
    },
    /// Hook / 外部スクリプトからのエージェント状態の直接報告（None で解除）。画面解析より優先される
    AgentReport {
        pane_id: PaneId,
        state: Option<OscAgentState>,
    },
    /// conductty-server を終了させる（応答を返してからプロセスを終える）。旧 server は知らずエラーを返す
    Shutdown,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(tag = "type", rename_all = "snake_case")]
pub enum MuxResponse {
    Pong,
    Hello {
        protocol: u32,
        /// 以下は旧 server が返さないため省略可能（None）
        #[serde(default)]
        app_version: Option<String>,
        #[serde(default)]
        session_healthy: Option<bool>,
        #[serde(default)]
        pane_count: Option<usize>,
    },
    Panes {
        panes: Vec<PaneInfo>,
    },
    Spaces {
        spaces: Vec<SpaceInfo>,
    },
    Agents {
        agents: Vec<AgentInfo>,
    },
    Captured {
        pane_id: PaneId,
        text: String,
    },
    Ok {
        delivered_to: usize,
    },
    State {
        manager: WorkspaceManager,
        snapshots: Vec<(PaneId, GridSnapshot)>,
    },
    Delta {
        layout_seq: u64,
        manager: Option<WorkspaceManager>,
        snapshots: Vec<(PaneId, GridSnapshot)>,
    },
    Error {
        message: String,
    },
}

/// CLI / GUI から稼働中の conductty / conductty-server へ JSON-lines リクエストを送信する。
pub async fn send_request(addr: &str, req: &MuxRequest) -> Result<MuxResponse, String> {
    let token = read_or_create_ipc_token()?;
    let stream = TcpStream::connect(addr)
        .await
        .map_err(|e| format!("IPC 接続失敗 ({addr}): {e}"))?;
    let (reader, mut writer) = stream.into_split();

    let env = AuthEnvelope {
        token,
        req: req.clone(),
    };
    let mut line = serde_json::to_string(&env).map_err(|e| e.to_string())?;
    line.push('\n');
    writer
        .write_all(line.as_bytes())
        .await
        .map_err(|e| format!("IPC 送信失敗: {e}"))?;

    let mut buf_reader = BufReader::new(reader);
    let resp_line = read_bounded_line(&mut buf_reader, MAX_IPC_RESPONSE_BYTES)
        .await?
        .unwrap_or_default();

    serde_json::from_str(resp_line.trim()).map_err(|e| format!("IPC 応答パース失敗: {e}"))
}

/// 古い conductty-server をそのまま使ってよいかの判定結果
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ServerHelloVerdict {
    Ok,
    /// 画面データの形が違うためつなげない
    ProtocolMismatch {
        server: u32,
    },
    /// つなげるが作り直したほうがよい。`can_auto_restart` はペインが 0 で作業を失う恐れがないとき
    Stale {
        reason: StaleReason,
        can_auto_restart: bool,
    },
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum StaleReason {
    SessionExpired,
    VersionMismatch { server: Option<String> },
}

impl StaleReason {
    pub fn warning(&self, app_version: &str) -> String {
        match self {
            Self::SessionExpired => "macOS セッションが失効した古い conductty-server に接続しています（DNS 解決等が失敗する場合があります）。".to_string(),
            Self::VersionMismatch { server } => format!(
                "古い conductty-server (v{}) に接続しています（アプリ: v{app_version}）。",
                server.as_deref().unwrap_or("不明")
            ),
        }
    }
}

pub fn evaluate_server_hello(
    protocol: u32,
    app_version: Option<&str>,
    session_healthy: Option<bool>,
    pane_count: Option<usize>,
    current_app_version: &str,
) -> ServerHelloVerdict {
    if protocol != MUX_PROTOCOL_VERSION {
        return ServerHelloVerdict::ProtocolMismatch { server: protocol };
    }
    let reason = if session_healthy == Some(false) {
        StaleReason::SessionExpired
    } else if app_version != Some(current_app_version) {
        StaleReason::VersionMismatch {
            server: app_version.map(str::to_string),
        }
    } else {
        return ServerHelloVerdict::Ok;
    };
    ServerHelloVerdict::Stale {
        reason,
        can_auto_restart: pane_count == Some(0),
    }
}

pub fn split_dir_for_spawn(kind: SpawnKind) -> Option<SplitDirection> {
    match kind {
        SpawnKind::SplitRight => Some(SplitDirection::Horizontal),
        SpawnKind::SplitDown => Some(SplitDirection::Vertical),
        _ => None,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn roundtrips_mux_protocol_json() {
        let req = MuxRequest::SendKeys {
            pane_id: Some(2),
            text: "ls -la\n".to_string(),
            broadcast: false,
        };
        let json = serde_json::to_string(&req).unwrap();
        let decoded: MuxRequest = serde_json::from_str(&json).unwrap();
        match decoded {
            MuxRequest::SendKeys {
                pane_id,
                text,
                broadcast,
            } => {
                assert_eq!(pane_id, Some(2));
                assert_eq!(text, "ls -la\n");
                assert!(!broadcast);
            }
            _ => panic!("unexpected variant"),
        }

        let resp = MuxResponse::State {
            manager: WorkspaceManager::new(1),
            snapshots: vec![(1, term_core::grid::TerminalGrid::new(4, 2).snapshot())],
        };
        let resp_json = serde_json::to_string(&resp).unwrap();
        let decoded_resp: MuxResponse = serde_json::from_str(&resp_json).unwrap();
        match decoded_resp {
            MuxResponse::State { snapshots, .. } => {
                assert_eq!(snapshots.len(), 1);
                assert_eq!(snapshots[0].0, 1);
            }
            _ => panic!("unexpected response variant"),
        }
    }

    #[test]
    fn grid_snapshot_with_osc_colors_round_trips_through_json() {
        let mut grid = term_core::grid::TerminalGrid::new(4, 1);
        grid.feed_bytes(b"\x1b]4;200;#00ffff\x07\x1b]11;#0a0a0f\x07\x1b[38;5;200mA");
        let snap = grid.snapshot();
        let json = serde_json::to_string(&snap).unwrap();
        let decoded: GridSnapshot = serde_json::from_str(&json).unwrap();
        assert_eq!(decoded.color_overrides, snap.color_overrides);
        assert_eq!(decoded.cells, snap.cells);
    }

    #[test]
    fn grid_snapshot_soft_wrap_round_trips_through_json() {
        let mut grid = term_core::grid::TerminalGrid::new(5, 3);
        grid.feed_bytes(b"abcdefg");
        let json = serde_json::to_string(&grid.snapshot()).unwrap();
        let decoded: GridSnapshot = serde_json::from_str(&json).unwrap();
        assert_eq!(decoded.row_wrapped, vec![true, false, false]);
        assert_eq!(decoded.extract_text((0, 0), (1, 1)), "abcdefg");
    }

    #[test]
    fn cell_json_omits_default_fields() {
        use term_core::grid::Cell;
        assert_eq!(
            serde_json::to_string(&Cell::default()).unwrap(),
            r#"{"ch":" "}"#
        );
        let bold: Cell = serde_json::from_str(r#"{"ch":"a","bold":true}"#).unwrap();
        assert_eq!(
            bold,
            Cell {
                ch: 'a',
                bold: true,
                ..Cell::default()
            }
        );
    }

    #[test]
    fn auth_envelope_rejects_unauthenticated_and_http_smuggling() {
        let req = MuxRequest::Ping;
        let env = AuthEnvelope {
            token: "secret-token-123".to_string(),
            req,
        };
        let json = serde_json::to_string(&env).unwrap();
        assert!(matches!(
            parse_authenticated_request(&json, "secret-token-123"),
            Ok(MuxRequest::Ping)
        ));

        // 誤ったトークンやトークン無しリクエストを拒否する
        assert!(parse_authenticated_request(&json, "wrong-token").is_err());
        let unauth_json = serde_json::to_string(&MuxRequest::Ping).unwrap();
        assert!(parse_authenticated_request(&unauth_json, "secret-token-123").is_err());

        // HTTP ヘッダ行など非 JSON 行を拒否する
        assert!(parse_authenticated_request("POST / HTTP/1.1", "secret-token-123").is_err());
    }

    #[test]
    fn state_response_with_pane_names_round_trips_through_tagged_json() {
        let mut manager = WorkspaceManager::new(1);
        manager.rename_tab(0, 0, "API".to_string());
        manager.rename_pane(1, "サーバーログ".to_string());
        let resp = MuxResponse::State {
            manager,
            snapshots: Vec::new(),
        };
        let json = serde_json::to_string(&resp).unwrap();
        let decoded: MuxResponse = serde_json::from_str(&json).unwrap();
        match decoded {
            MuxResponse::State { manager, .. } => {
                assert_eq!(manager.workspaces[0].tabs[0].name.as_deref(), Some("API"));
                assert_eq!(manager.pane_name(1), Some("サーバーログ"));
            }
            other => panic!("unexpected: {other:?}"),
        }
    }

    #[tokio::test]
    async fn read_bounded_line_rejects_oversized_input() {
        let oversized = vec![b'a'; 128];
        let mut reader = BufReader::new(std::io::Cursor::new(oversized));
        let err = read_bounded_line(&mut reader, 64).await.unwrap_err();
        assert!(err.contains("exceeds max"));

        let valid = b"{\"type\":\"ping\"}\n".to_vec();
        let mut reader2 = BufReader::new(std::io::Cursor::new(valid));
        let line = read_bounded_line(&mut reader2, 64).await.unwrap().unwrap();
        assert_eq!(line.trim(), "{\"type\":\"ping\"}");
    }

    #[test]
    fn hello_from_old_server_deserializes_with_defaults() {
        let resp: MuxResponse = serde_json::from_str(r#"{"type":"hello","protocol":6}"#).unwrap();
        match resp {
            MuxResponse::Hello {
                protocol,
                app_version,
                session_healthy,
                pane_count,
            } => {
                assert_eq!(protocol, 6);
                assert_eq!(app_version, None);
                assert_eq!(session_healthy, None);
                assert_eq!(pane_count, None);
            }
            other => panic!("unexpected: {other:?}"),
        }
        let line = serde_json::to_string(&MuxRequest::Shutdown).unwrap();
        assert_eq!(line, r#"{"type":"shutdown"}"#);
        assert!(matches!(
            serde_json::from_str(&line).unwrap(),
            MuxRequest::Shutdown
        ));
    }

    #[test]
    fn evaluate_server_hello_classifies_servers() {
        let v = MUX_PROTOCOL_VERSION;
        let ok = evaluate_server_hello(v, Some("1.0.0"), Some(true), Some(3), "1.0.0");
        assert_eq!(ok, ServerHelloVerdict::Ok);

        assert_eq!(
            evaluate_server_hello(v - 1, Some("1.0.0"), Some(false), Some(0), "1.0.0"),
            ServerHelloVerdict::ProtocolMismatch { server: v - 1 }
        );

        // 失効はバージョン不一致より優先して報告する
        assert_eq!(
            evaluate_server_hello(v, Some("0.9.0"), Some(false), Some(2), "1.0.0"),
            ServerHelloVerdict::Stale {
                reason: StaleReason::SessionExpired,
                can_auto_restart: false,
            }
        );
        assert_eq!(
            evaluate_server_hello(v, Some("0.9.0"), Some(true), Some(0), "1.0.0"),
            ServerHelloVerdict::Stale {
                reason: StaleReason::VersionMismatch {
                    server: Some("0.9.0".to_string())
                },
                can_auto_restart: true,
            }
        );
        // 旧サーバー（新フィールドなし）はペイン数不明なので自動再起動しない
        assert_eq!(
            evaluate_server_hello(v, None, None, None, "1.0.0"),
            ServerHelloVerdict::Stale {
                reason: StaleReason::VersionMismatch { server: None },
                can_auto_restart: false,
            }
        );
        // 健全性が不明 (None) でもバージョンが合っていれば問題なし
        assert_eq!(
            evaluate_server_hello(v, Some("1.0.0"), None, Some(1), "1.0.0"),
            ServerHelloVerdict::Ok
        );
    }

    #[test]
    fn stale_reason_warning_text() {
        assert!(
            StaleReason::SessionExpired
                .warning("1.0.0")
                .contains("macOS セッションが失効")
        );
        assert_eq!(
            StaleReason::VersionMismatch {
                server: Some("0.9.0".into())
            }
            .warning("1.0.0"),
            "古い conductty-server (v0.9.0) に接続しています（アプリ: v1.0.0）。"
        );
        assert!(
            StaleReason::VersionMismatch { server: None }
                .warning("1.0.0")
                .contains("(v不明)")
        );
    }

    #[test]
    fn roundtrips_scroll_requests_json() {
        for req in [
            MuxRequest::ScrollPane {
                pane_id: 7,
                delta: -3,
            },
            MuxRequest::JumpToPrompt {
                pane_id: 7,
                delta: -1,
            },
            MuxRequest::ResetScroll { pane_id: 7 },
        ] {
            let line = serde_json::to_string(&req).unwrap();
            let decoded: MuxRequest = serde_json::from_str(&line).unwrap();
            assert_eq!(serde_json::to_string(&decoded).unwrap(), line);
        }
    }

    #[test]
    fn roundtrips_agent_report_request_json() {
        use term_core::agent::AgentStatus;
        for state in [
            Some(OscAgentState {
                status: AgentStatus::Ask,
                message: Some("承認待ち".to_string()),
                kind_hint: Some("claude".to_string()),
            }),
            None,
        ] {
            let req = MuxRequest::AgentReport { pane_id: 3, state };
            let line = serde_json::to_string(&req).unwrap();
            let decoded: MuxRequest = serde_json::from_str(&line).unwrap();
            assert_eq!(serde_json::to_string(&decoded).unwrap(), line);
        }
    }

    #[test]
    fn ipc_token_creation_is_exclusive_and_reused() {
        let dir = std::env::temp_dir().join("conductty_test_ipc_token");
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        let token_path = dir.join(".ipc_token");

        let t1 = read_or_create_ipc_token_at(&token_path).unwrap();
        assert_eq!(t1.len(), 64);
        let t2 = read_or_create_ipc_token_at(&token_path).unwrap();
        assert_eq!(t1, t2);

        #[cfg(unix)]
        {
            let link_path = dir.join(".symlink_token");
            std::os::unix::fs::symlink(&token_path, &link_path).unwrap();
            assert!(read_or_create_ipc_token_at(&link_path).is_err());
        }

        let _ = std::fs::remove_dir_all(&dir);
    }

    #[cfg(unix)]
    #[test]
    fn ipc_token_with_loose_permissions_is_regenerated_as_0600() {
        use std::os::unix::fs::PermissionsExt;
        let dir = std::env::temp_dir().join(format!(
            "conductty_test_ipc_token_loose_{}",
            std::process::id()
        ));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        let token_path = dir.join(".ipc_token");
        let leaked = "a".repeat(64);
        std::fs::write(&token_path, &leaked).unwrap();
        std::fs::set_permissions(&token_path, std::fs::Permissions::from_mode(0o644)).unwrap();

        let fresh = read_or_create_ipc_token_at(&token_path).unwrap();
        assert_ne!(fresh, leaked, "loose-permission token must not be reused");
        assert_eq!(fresh.len(), 64);
        let mode = std::fs::metadata(&token_path).unwrap().permissions().mode() & 0o777;
        assert_eq!(mode, 0o600);
        assert_eq!(read_or_create_ipc_token_at(&token_path).unwrap(), fresh);

        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn loopback_addr_validation() {
        for ok in [
            "127.0.0.1:47321",
            "127.1.2.3:1",
            "[::1]:47322",
            "localhost:47321",
            "LOCALHOST:80",
        ] {
            assert!(is_loopback_addr(ok), "{ok} should be accepted");
        }
        for ng in [
            "0.0.0.0:47321",
            "[::]:47321",
            "192.168.1.10:47321",
            "10.0.0.1:47321",
            "8.8.8.8:53",
            "example.com:47321",
            "localhost.evil.com:47321",
            "127.0.0.1",
            "localhost",
            "localhost:99999",
            "::1:47321",
            "garbage",
            "",
        ] {
            assert!(!is_loopback_addr(ng), "{ng} should be rejected");
        }
    }

    #[test]
    fn loopback_addr_or_default_falls_back_on_non_loopback() {
        assert_eq!(
            loopback_addr_or_default(Some("127.0.0.1:5000".into()), DEFAULT_IPC_ADDR),
            Ok("127.0.0.1:5000".to_string())
        );
        assert_eq!(
            loopback_addr_or_default(Some("  ".into()), DEFAULT_IPC_ADDR),
            Ok(DEFAULT_IPC_ADDR.to_string())
        );
        assert_eq!(
            loopback_addr_or_default(None, DEFAULT_IPC_ADDR),
            Ok(DEFAULT_IPC_ADDR.to_string())
        );
        assert_eq!(
            loopback_addr_or_default(Some("0.0.0.0:5000".into()), DEFAULT_IPC_ADDR),
            Err(DEFAULT_IPC_ADDR.to_string())
        );
    }

    fn envelope_line(token: &str, req: MuxRequest) -> String {
        let mut line = serde_json::to_string(&AuthEnvelope {
            token: token.to_string(),
            req,
        })
        .unwrap();
        line.push('\n');
        line
    }

    #[tokio::test]
    async fn preauth_line_is_capped_unless_token_prefix_matches() {
        let token = "t".repeat(64);
        // 短い要求はそのまま通す
        let small = envelope_line(&token, MuxRequest::Ping);
        let mut r = BufReader::new(std::io::Cursor::new(small.clone().into_bytes()));
        assert_eq!(
            read_preauth_line(&mut r, &token).await.unwrap().as_deref(),
            Some(small.as_str())
        );

        // 上限超えの未認証行は拒否する
        let junk = format!("{}\n", "x".repeat(MAX_PREAUTH_LINE_BYTES * 4));
        let mut r = BufReader::new(std::io::Cursor::new(junk.into_bytes()));
        assert!(read_preauth_line(&mut r, &token).await.is_err());

        // 誤ったトークンの長い行も拒否する
        let big_text = "あ".repeat(MAX_PREAUTH_LINE_BYTES);
        let wrong = envelope_line(
            &"w".repeat(64),
            MuxRequest::SendKeys {
                pane_id: None,
                text: big_text.clone(),
                broadcast: false,
            },
        );
        let mut r = BufReader::new(std::io::Cursor::new(wrong.into_bytes()));
        assert!(read_preauth_line(&mut r, &token).await.is_err());

        // 正しいトークンで始まる長い要求（大きな貼り付け等）は最後まで読む
        let big = envelope_line(
            &token,
            MuxRequest::SendKeys {
                pane_id: None,
                text: big_text,
                broadcast: false,
            },
        );
        let mut r = BufReader::new(std::io::Cursor::new(big.clone().into_bytes()));
        assert_eq!(
            read_preauth_line(&mut r, &token).await.unwrap().as_deref(),
            Some(big.as_str())
        );

        // 接続直後の EOF は None
        let mut r = BufReader::new(std::io::Cursor::new(Vec::new()));
        assert_eq!(read_preauth_line(&mut r, &token).await.unwrap(), None);
    }

    #[tokio::test]
    async fn serve_ipc_connections_drops_connections_over_limit() {
        use tokio::io::AsyncReadExt;
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();
        tokio::spawn(serve_ipc_connections(
            listener,
            1,
            "[test]",
            |mut stream| {
                async move {
                    // 接続を保持し続けて permit を占有する
                    let _ = stream.write_all(b"hi\n").await;
                    tokio::time::sleep(std::time::Duration::from_secs(30)).await;
                }
            },
        ));

        let mut first = TcpStream::connect(addr).await.unwrap();
        let mut buf = [0u8; 3];
        first.read_exact(&mut buf).await.unwrap();
        assert_eq!(&buf, b"hi\n");

        let mut second = TcpStream::connect(addr).await.unwrap();
        let mut rest = Vec::new();
        let n = tokio::time::timeout(
            std::time::Duration::from_secs(5),
            second.read_to_end(&mut rest),
        )
        .await
        .expect("over-limit connection must be closed promptly")
        .unwrap_or(0);
        assert_eq!(n, 0, "over-limit connection must not be served");
    }
}
