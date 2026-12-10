use std::net::TcpListener;
use std::path::{Path, PathBuf};
use std::process::{Child, Command, Stdio};
use std::time::{Duration, Instant};

use term_mux::{
    AgentInfo, AuthEnvelope, MAX_IPC_RESPONSE_BYTES, MUX_PROTOCOL_VERSION, MuxRequest, MuxResponse,
    SpawnKind, read_bounded_line, read_or_create_ipc_token_at,
};
use tokio::io::{AsyncWriteExt, BufReader};
use tokio::net::TcpStream;

struct E2eHarness {
    child: Child,
    mux_server_child: Option<Child>,
    temp_home: PathBuf,
    ipc_addr: String,
    mux_addr: Option<String>,
    token_path: PathBuf,
    rt: tokio::runtime::Runtime,
}

fn reserve_ephemeral_addr() -> String {
    let listener = TcpListener::bind("127.0.0.1:0").expect("bind ephemeral port");
    let port = listener.local_addr().expect("local addr").port();
    drop(listener);
    format!("127.0.0.1:{port}")
}

fn send_ipc_raw(
    rt: &tokio::runtime::Runtime,
    addr: &str,
    token_path: &Path,
    req: &MuxRequest,
) -> Result<MuxResponse, String> {
    let token = read_or_create_ipc_token_at(token_path)?;
    let env = AuthEnvelope {
        token,
        req: req.clone(),
    };
    let mut line = serde_json::to_string(&env).map_err(|e| e.to_string())?;
    line.push('\n');

    let addr = addr.to_string();
    rt.block_on(async move {
        let stream = TcpStream::connect(&addr)
            .await
            .map_err(|e| format!("connect {addr} failed: {e}"))?;
        let (reader, mut writer) = stream.into_split();
        writer
            .write_all(line.as_bytes())
            .await
            .map_err(|e| format!("write failed: {e}"))?;
        writer
            .flush()
            .await
            .map_err(|e| format!("flush failed: {e}"))?;

        let mut buf_reader = BufReader::new(reader);
        let resp_line = read_bounded_line(&mut buf_reader, MAX_IPC_RESPONSE_BYTES)
            .await?
            .ok_or_else(|| "empty IPC response".to_string())?;
        serde_json::from_str::<MuxResponse>(&resp_line).map_err(|e| e.to_string())
    })
}

impl E2eHarness {
    fn spawn(mux_mode: bool) -> Self {
        let unique = format!(
            "conductty-e2e-{}-{}-{}",
            if mux_mode { "mux" } else { "local" },
            std::process::id(),
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .unwrap_or_default()
                .as_nanos()
        );
        let temp_home = std::env::temp_dir().join(unique);
        let config_dir = temp_home.join(".config").join("conductty");
        std::fs::create_dir_all(&config_dir).expect("create isolated config dir");

        let config_path = config_dir.join("config.conductty");
        std::fs::write(
            &config_path,
            format!(
                "[appearance]\nbackground_opacity = 0.7\n\n[features]\nmultiplexer_mode = {mux_mode}\ncommand_notify_after_secs = 1\ndesktop_notifications = false\nright_drawer = true\nright_drawer_default_open = true\nright_drawer_panes = [\"e2e-mock\"]\nurl_open_target = \"floating\"\nfloating_browser_position = \"center\"\n\n[keybinds]\nfloating_browser = \"ctrl+shift+b\"\n\n[[plugins]]\nid = \"e2e-mock\"\nname = \"E2E Mock\"\ncategory = \"tasks\"\ncommand = \"sh\"\nargs = [\"-c\", \"printf '{{\\\"title\\\":\\\"E2E\\\",\\\"sections\\\":[{{\\\"title\\\":\\\"S\\\",\\\"items\\\":[{{\\\"label\\\":\\\"ok\\\"}}]}}]}}'\"]\nenabled = true\n"
            ),
        )
        .expect("write isolated config");

        let token_path = config_dir.join(".ipc_token");
        let _ = read_or_create_ipc_token_at(&token_path).expect("pre-create isolated ipc token");

        let ipc_addr = reserve_ephemeral_addr();
        let rt = tokio::runtime::Builder::new_current_thread()
            .enable_all()
            .build()
            .expect("build tokio runtime");

        let (mux_addr, mux_server_child) = if mux_mode {
            let m_addr = reserve_ephemeral_addr();
            let app_bin = PathBuf::from(env!("CARGO_BIN_EXE_conductty"));
            let server_name = if cfg!(target_os = "windows") {
                "conductty-server.exe"
            } else {
                "conductty-server"
            };
            let server_bin = app_bin
                .parent()
                .map(|d| d.join(server_name))
                .filter(|p| p.is_file())
                .unwrap_or_else(|| PathBuf::from(server_name));
            let mut srv = Command::new(&server_bin)
                .env("HOME", &temp_home)
                .env("USERPROFILE", &temp_home)
                .env("CONDUCTTY_MUX_ADDR", &m_addr)
                .stdin(Stdio::null())
                .stdout(Stdio::piped())
                .stderr(Stdio::piped())
                .spawn()
                .unwrap_or_else(|e| panic!("spawn {} failed: {e}", server_bin.display()));

            let deadline = Instant::now() + Duration::from_secs(10);
            loop {
                match send_ipc_raw(&rt, &m_addr, &token_path, &MuxRequest::Hello) {
                    Ok(MuxResponse::Hello { protocol }) if protocol == MUX_PROTOCOL_VERSION => {
                        break;
                    }
                    Ok(other) => panic!("unexpected conductty-server Hello: {other:?}"),
                    Err(err) => {
                        if let Some(status) = srv.try_wait().expect("try_wait mux server") {
                            panic!("conductty-server exited prematurely ({status}): {err}");
                        }
                        if Instant::now() >= deadline {
                            panic!("timed out waiting for conductty-server readiness: {err}");
                        }
                        std::thread::sleep(Duration::from_millis(50));
                    }
                }
            }
            (Some(m_addr), Some(srv))
        } else {
            (None, None)
        };

        let mut cmd = Command::new(env!("CARGO_BIN_EXE_conductty"));
        cmd.env("HOME", &temp_home)
            .env("USERPROFILE", &temp_home)
            .env("CONDUCTTY_IPC_ADDR", &ipc_addr);
        if let Some(ref m_addr) = mux_addr {
            cmd.env("CONDUCTTY_MUX_ADDR", m_addr);
        } else {
            cmd.env_remove("CONDUCTTY_MUX_ADDR");
        }
        cmd.env_remove("CONDUCTTY_PANE_ID");
        let child = cmd
            .stdin(Stdio::null())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
            .spawn()
            .expect("spawn conductty binary");

        Self {
            child,
            mux_server_child,
            temp_home,
            ipc_addr,
            mux_addr,
            token_path,
            rt,
        }
    }

    fn send_gui(&mut self, req: &MuxRequest) -> Result<MuxResponse, String> {
        if let Some(status) = self.child.try_wait().map_err(|e| e.to_string())? {
            return Err(format!(
                "conductty exited prematurely with status: {status}"
            ));
        }
        send_ipc_raw(&self.rt, &self.ipc_addr, &self.token_path, req)
    }

    /// 機能操作リクエストを、local モード時は GUI IPC へ、mux モード時は conductty-server へ送信する
    fn send_action(&mut self, req: &MuxRequest) -> Result<MuxResponse, String> {
        if let Some(status) = self.child.try_wait().map_err(|e| e.to_string())? {
            return Err(format!(
                "conductty exited prematurely with status: {status}"
            ));
        }
        let target = self
            .mux_addr
            .as_deref()
            .unwrap_or(&self.ipc_addr)
            .to_string();
        send_ipc_raw(&self.rt, &target, &self.token_path, req)
    }

    fn restart_gui_only(&mut self) -> Result<(), String> {
        let _ = self.child.kill();
        let _ = self.child.wait();
        let new_ipc = reserve_ephemeral_addr();
        let mut cmd = Command::new(env!("CARGO_BIN_EXE_conductty"));
        cmd.env("HOME", &self.temp_home)
            .env("USERPROFILE", &self.temp_home)
            .env("CONDUCTTY_IPC_ADDR", &new_ipc);
        if let Some(ref m_addr) = self.mux_addr {
            cmd.env("CONDUCTTY_MUX_ADDR", m_addr);
        } else {
            cmd.env_remove("CONDUCTTY_MUX_ADDR");
        }
        cmd.env_remove("CONDUCTTY_PANE_ID");
        self.child = cmd
            .stdin(Stdio::null())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
            .spawn()
            .map_err(|e| format!("respawn conductty failed: {e}"))?;
        self.ipc_addr = new_ipc;
        self.try_wait_ready(Duration::from_secs(15))
    }

    fn try_wait_ready(&mut self, timeout: Duration) -> Result<(), String> {
        let deadline = Instant::now() + timeout;
        loop {
            match self.send_gui(&MuxRequest::Ping) {
                Ok(MuxResponse::Pong) => return Ok(()),
                Ok(other) => return Err(format!("unexpected Ping response: {other:?}")),
                Err(err) => {
                    if let Some(status) = self.child.try_wait().map_err(|e| e.to_string())? {
                        return Err(format!(
                            "conductty crashed during startup ({status}): {err}"
                        ));
                    }
                    if Instant::now() >= deadline {
                        return Err(format!(
                            "timed out waiting for conductty IPC readiness: {err}"
                        ));
                    }
                    std::thread::sleep(Duration::from_millis(100));
                }
            }
        }
    }
}

impl Drop for E2eHarness {
    fn drop(&mut self) {
        let _ = self.child.kill();
        let _ = self.child.wait();
        if let Some(mut srv) = self.mux_server_child.take() {
            let _ = srv.kill();
            let _ = srv.wait();
        }
        remove_dir_best_effort(&self.temp_home);
    }
}

fn remove_dir_best_effort(path: &Path) {
    let _ = std::fs::remove_dir_all(path);
}

fn expect_ok_or_state(resp: MuxResponse, ctx: &str) -> Result<(), String> {
    match resp {
        MuxResponse::Ok { .. } | MuxResponse::State { .. } => Ok(()),
        other => Err(format!("unexpected {ctx} response: {other:?}")),
    }
}

/// ダミーのエージェント（`bash` へのシンボリックリンク）を作る。argv[0] が `<dir>/<name>` になり、
/// conductty のプロセスツリー検出からは本物の `agy` / `claude` と同じに見える
#[cfg(unix)]
fn fake_agent_bin(home: &Path, name: &str) -> Result<String, String> {
    let dir = home.join("fake-agents");
    std::fs::create_dir_all(&dir).map_err(|e| format!("create {}: {e}", dir.display()))?;
    let path = dir.join(name);
    let _ = std::fs::remove_file(&path);
    std::os::unix::fs::symlink("/bin/bash", &path)
        .map_err(|e| format!("symlink {}: {e}", path.display()))?;
    Ok(path.display().to_string())
}

#[cfg(not(unix))]
fn fake_agent_bin(_home: &Path, _name: &str) -> Result<String, String> {
    Err("fake agent binaries need unix symlinks".to_string())
}

fn pane_agent(app: &mut E2eHarness, pane: u64) -> Result<Option<AgentInfo>, String> {
    match app.send_action(&MuxRequest::ListAgents)? {
        MuxResponse::Agents { agents } => Ok(agents.into_iter().find(|a| a.pane_id == pane)),
        other => Err(format!("unexpected ListAgents response: {other:?}")),
    }
}

/// ペインのエージェント状態が `done` を満たすまで待つ（`done` の Err は即失敗）
fn wait_pane_agent(
    app: &mut E2eHarness,
    pane: u64,
    timeout: Duration,
    done: impl Fn(Option<&AgentInfo>) -> Result<bool, String>,
    what: &str,
) -> Result<(), String> {
    let deadline = Instant::now() + timeout;
    loop {
        let agent = pane_agent(app, pane)?;
        if done(agent.as_ref())? {
            return Ok(());
        }
        if Instant::now() >= deadline {
            return Err(format!(
                "timed out waiting for {what} on pane {pane}: {agent:?}"
            ));
        }
        std::thread::sleep(Duration::from_millis(150));
    }
}

/// `duration` の間ずっとペインのエージェント状態が `ok` を満たすこと
fn hold_pane_agent(
    app: &mut E2eHarness,
    pane: u64,
    duration: Duration,
    ok: impl Fn(Option<&AgentInfo>) -> bool,
    what: &str,
) -> Result<(), String> {
    let until = Instant::now() + duration;
    while Instant::now() < until {
        let agent = pane_agent(app, pane)?;
        if !ok(agent.as_ref()) {
            return Err(format!("{what} (pane {pane}): {agent:?}"));
        }
        std::thread::sleep(Duration::from_millis(200));
    }
    Ok(())
}

fn run_e2e_suite(
    app: &mut E2eHarness,
    mode_label: &str,
) -> Vec<(&'static str, Result<(), String>)> {
    let mut results: Vec<(&'static str, Result<(), String>)> = Vec::new();

    // Case 1: アプリ起動 & IPC 応答確認
    println!(
        "[e2e:{mode_label}] [1/9] waiting for conductty GUI & IPC readiness ({})...",
        app.ipc_addr
    );
    let case1 = app.try_wait_ready(Duration::from_secs(15));
    let ready = case1.is_ok();
    results.push(("アプリ起動 & IPC 応答確認", case1));
    if !ready {
        return results;
    }

    // Case 2: 初期ワークスペース / ペイン状態確認
    println!("[e2e:{mode_label}] [2/9] checking initial workspace/tab/pane state...");
    let mut initial_pane_opt = None;
    let case2 = match app.send_action(&MuxRequest::ListPanes) {
        Ok(MuxResponse::Panes { panes }) => {
            if panes.len() != 1 {
                Err(format!("expected 1 initial pane, got {}", panes.len()))
            } else if !panes[0].focused {
                Err("initial pane is not focused".to_string())
            } else {
                initial_pane_opt = Some(panes[0].pane_id);
                Ok(())
            }
        }
        Ok(other) => Err(format!("unexpected ListPanes response: {other:?}")),
        Err(e) => Err(e),
    };
    results.push(("初期ワークスペース / ペイン状態確認", case2));
    let Some(initial_pane) = initial_pane_opt else {
        return results;
    };

    // Case 3: シェル実行 & 画面バッファ出力確認（ASCII + 日本語マルチバイト）
    let marker = "__CONDUCTTY_E2E_OK__";
    let jp_marker = "日本語表示確認";
    println!(
        "[e2e:{mode_label}] [3/9] sending `echo {marker} {jp_marker}` to pane {initial_pane} and capturing output..."
    );
    let case3 = (|| -> Result<(), String> {
        let resp = app.send_action(&MuxRequest::SendKeys {
            pane_id: Some(initial_pane),
            text: format!("echo {marker} {jp_marker}\r"),
            broadcast: false,
        })?;
        expect_ok_or_state(resp, "SendKeys")?;

        let deadline = Instant::now() + Duration::from_secs(10);
        loop {
            match app.send_action(&MuxRequest::CapturePane {
                pane_id: initial_pane,
            })? {
                MuxResponse::Captured { text, .. } => {
                    let compact = text.replace(' ', "");
                    if text.contains(marker) && compact.contains(jp_marker) {
                        return Ok(());
                    }
                    if Instant::now() >= deadline {
                        return Err(format!(
                            "timed out waiting for `{marker} {jp_marker}` in:\n{text}"
                        ));
                    }
                }
                other => return Err(format!("unexpected CapturePane response: {other:?}")),
            }
            std::thread::sleep(Duration::from_millis(100));
        }
    })();
    results.push(("シェル実行 & 画面バッファ出力確認 (ASCII/日本語)", case3));

    // Case 4: ペイン左右・上下分割
    println!("[e2e:{mode_label}] [4/9] splitting pane right and down...");
    let mut split_right_pane = None;
    let mut split_down_pane = None;
    let case4 = (|| -> Result<(), String> {
        let r1 = app.send_action(&MuxRequest::SpawnPane {
            kind: SpawnKind::SplitRight,
        })?;
        expect_ok_or_state(r1, "SplitRight")?;
        match app.send_action(&MuxRequest::ListPanes)? {
            MuxResponse::Panes { panes } => {
                if panes.len() != 2 {
                    return Err(format!(
                        "expected 2 panes after SplitRight, got {}",
                        panes.len()
                    ));
                }
                split_right_pane = panes
                    .iter()
                    .find(|p| p.pane_id != initial_pane)
                    .map(|p| p.pane_id);
            }
            other => return Err(format!("unexpected ListPanes response: {other:?}")),
        }

        let r2 = app.send_action(&MuxRequest::SpawnPane {
            kind: SpawnKind::SplitDown,
        })?;
        expect_ok_or_state(r2, "SplitDown")?;
        match app.send_action(&MuxRequest::ListPanes)? {
            MuxResponse::Panes { panes } => {
                if panes.len() != 3 {
                    return Err(format!(
                        "expected 3 panes after SplitDown, got {}",
                        panes.len()
                    ));
                }
                split_down_pane = panes
                    .iter()
                    .find(|p| p.pane_id != initial_pane && Some(p.pane_id) != split_right_pane)
                    .map(|p| p.pane_id);
                if split_right_pane.is_none() || split_down_pane.is_none() {
                    return Err("failed to resolve split pane IDs".to_string());
                }
                Ok(())
            }
            other => Err(format!("unexpected ListPanes response: {other:?}")),
        }
    })();
    results.push(("ペイン左右・上下分割", case4));

    // Case 5: ペインフォーカス切替 & リネーム
    println!("[e2e:{mode_label}] [5/12] testing FocusPane & RenamePane...");
    let case5 = (|| -> Result<(), String> {
        let target = split_right_pane.unwrap_or(initial_pane);
        let r1 = app.send_action(&MuxRequest::FocusPane { pane_id: target })?;
        expect_ok_or_state(r1, "FocusPane")?;
        let r2 = app.send_action(&MuxRequest::RenamePane {
            pane_id: target,
            name: "e2e-pane".to_string(),
        })?;
        expect_ok_or_state(r2, "RenamePane")?;
        match app.send_action(&MuxRequest::ListPanes)? {
            MuxResponse::Panes { panes } => {
                let found = panes
                    .iter()
                    .find(|p| p.pane_id == target)
                    .ok_or_else(|| format!("pane {target} missing"))?;
                if !found.focused {
                    return Err(format!("pane {target} was not focused"));
                }
                if found.name.as_deref() != Some("e2e-pane") {
                    return Err(format!("pane name mismatch: {:?}", found.name));
                }
                Ok(())
            }
            other => Err(format!("unexpected ListPanes response: {other:?}")),
        }
    })();
    results.push(("ペインフォーカス切替 & リネーム", case5));

    // Case 5.5 (6): ズーム中のペイン移動 (ToggleZoom + FocusPane + 入力確認)
    println!("[e2e:{mode_label}] [6/12] testing pane jump while zoomed...");
    let case_zoom = (|| -> Result<(), String> {
        let target = split_down_pane.unwrap_or(initial_pane);
        let z1 = app.send_action(&MuxRequest::ToggleZoom)?;
        expect_ok_or_state(z1, "ToggleZoom(on)")?;
        let f = app.send_action(&MuxRequest::FocusPane { pane_id: target })?;
        expect_ok_or_state(f, "FocusPane(while zoomed)")?;

        match app.send_action(&MuxRequest::ListPanes)? {
            MuxResponse::Panes { panes } => {
                let found = panes
                    .iter()
                    .find(|p| p.pane_id == target)
                    .ok_or_else(|| format!("pane {target} missing"))?;
                if !found.focused {
                    return Err(format!("pane {target} was not focused while zoomed"));
                }
            }
            other => return Err(format!("unexpected ListPanes response: {other:?}")),
        }

        let zoom_marker = "__ZOOM_JUMP_OK__";
        let s = app.send_action(&MuxRequest::SendKeys {
            pane_id: None,
            text: format!("echo {zoom_marker}\r"),
            broadcast: false,
        })?;
        expect_ok_or_state(s, "SendKeys while zoomed")?;

        let deadline = Instant::now() + Duration::from_secs(10);
        loop {
            match app.send_action(&MuxRequest::CapturePane { pane_id: target })? {
                MuxResponse::Captured { text, .. } => {
                    if text.contains(zoom_marker) {
                        break;
                    }
                    if Instant::now() >= deadline {
                        return Err(format!(
                            "timed out waiting for `{zoom_marker}` on pane {target} while zoomed"
                        ));
                    }
                }
                other => return Err(format!("unexpected CapturePane response: {other:?}")),
            }
            std::thread::sleep(Duration::from_millis(100));
        }

        let z2 = app.send_action(&MuxRequest::ToggleZoom)?;
        expect_ok_or_state(z2, "ToggleZoom(off)")?;
        Ok(())
    })();
    results.push(("ズーム中のペイン移動 (ToggleZoom + FocusPane)", case_zoom));

    // Case 6: 新規タブ作成 & タブリネーム
    println!("[e2e:{mode_label}] [6/9] creating new tab and renaming it...");
    let mut tab_pane_opt = None;
    let case6 = (|| -> Result<(), String> {
        let r1 = app.send_action(&MuxRequest::SpawnPane {
            kind: SpawnKind::NewTab,
        })?;
        expect_ok_or_state(r1, "NewTab")?;
        let r2 = app.send_action(&MuxRequest::RenameTab {
            ws_idx: 0,
            tab_idx: 1,
            name: "e2e-tab".to_string(),
        })?;
        expect_ok_or_state(r2, "RenameTab")?;
        match app.send_action(&MuxRequest::ListPanes)? {
            MuxResponse::Panes { panes } => {
                if panes.len() != 4 {
                    return Err(format!(
                        "expected 4 panes after NewTab, got {}",
                        panes.len()
                    ));
                }
                tab_pane_opt = panes
                    .iter()
                    .find(|p| {
                        p.pane_id != initial_pane
                            && Some(p.pane_id) != split_right_pane
                            && Some(p.pane_id) != split_down_pane
                    })
                    .map(|p| p.pane_id);
            }
            other => return Err(format!("unexpected ListPanes response: {other:?}")),
        }
        match app.send_action(&MuxRequest::ListSpaces)? {
            MuxResponse::Spaces { spaces } => {
                if spaces.len() != 1 || spaces[0].tabs != 2 || spaces[0].panes != 4 {
                    return Err(format!("unexpected spaces state after NewTab: {spaces:?}"));
                }
                Ok(())
            }
            other => Err(format!("unexpected ListSpaces response: {other:?}")),
        }
    })();
    results.push(("新規タブ作成 & タブリネーム", case6));

    // Case 7: ワークスペース作成・保護・終了
    println!(
        "[e2e:{mode_label}] [7/9] testing NewWorkspace, RenameWorkspace, Master Space protection & CloseWorkspace..."
    );
    let case7 = (|| -> Result<(), String> {
        let r1 = app.send_action(&MuxRequest::SpawnPane {
            kind: SpawnKind::NewWorkspace,
        })?;
        expect_ok_or_state(r1, "NewWorkspace")?;
        let r2 = app.send_action(&MuxRequest::RenameWorkspace {
            idx: 1,
            name: "E2E Space".to_string(),
        })?;
        expect_ok_or_state(r2, "RenameWorkspace")?;
        match app.send_action(&MuxRequest::ListSpaces)? {
            MuxResponse::Spaces { spaces } => {
                if spaces.len() != 2 || spaces[1].name != "E2E Space" {
                    return Err(format!(
                        "unexpected workspaces after create/rename: {spaces:?}"
                    ));
                }
            }
            other => return Err(format!("unexpected ListSpaces response: {other:?}")),
        }
        match app.send_action(&MuxRequest::CloseWorkspace { idx: 0 })? {
            MuxResponse::Error { .. } => {}
            other => return Err(format!("Master Space should be protected, got: {other:?}")),
        }
        let r3 = app.send_action(&MuxRequest::CloseWorkspace { idx: 1 })?;
        expect_ok_or_state(r3, "CloseWorkspace")?;
        match app.send_action(&MuxRequest::ListSpaces)? {
            MuxResponse::Spaces { spaces } => {
                if spaces.len() != 1 {
                    return Err(format!(
                        "expected 1 workspace after CloseWorkspace, got {}",
                        spaces.len()
                    ));
                }
                Ok(())
            }
            other => Err(format!("unexpected ListSpaces response: {other:?}")),
        }
    })();
    results.push(("ワークスペース作成・保護・終了", case7));

    // Case 8: テーマ切替 & 不正テーマエラー処理
    println!(
        "[e2e:{mode_label}] [8/9] switching theme to Mesugaki and checking invalid theme error..."
    );
    let case8 = (|| -> Result<(), String> {
        let r1 = app.send_gui(&MuxRequest::SetTheme {
            theme: "Mesugaki".to_string(),
        })?;
        expect_ok_or_state(r1, "SetTheme(Mesugaki)")?;
        match app.send_gui(&MuxRequest::SetTheme {
            theme: "__nonexistent_e2e_theme__".to_string(),
        })? {
            MuxResponse::Error { .. } => Ok(()),
            other => Err(format!("expected Error for unknown theme, got: {other:?}")),
        }
    })();
    results.push(("テーマ切替 & 不正テーマエラー処理", case8));

    // Case 9: 長時間コマンド完了通知経路 (OSC 133;C -> D)
    println!(
        "[e2e:{mode_label}] [9/11] verifying long command completion notification path (OSC 133;C/D)..."
    );
    let case9 = (|| -> Result<(), String> {
        let done_marker = "__CMD_NOTIFY_E2E_DONE__";
        let r = app.send_action(&MuxRequest::SendKeys {
            pane_id: Some(initial_pane),
            text: format!(
                "printf '\\033]133;C\\007'; sleep 1.1; printf '\\033]133;D;1\\007\\n'; echo {done_marker}\r"
            ),
            broadcast: false,
        })?;
        expect_ok_or_state(r, "SendKeys OSC 133")?;

        let deadline = Instant::now() + Duration::from_secs(10);
        loop {
            match app.send_action(&MuxRequest::CapturePane {
                pane_id: initial_pane,
            })? {
                MuxResponse::Captured { text, .. } => {
                    if text.contains(done_marker) {
                        return Ok(());
                    }
                    if Instant::now() >= deadline {
                        return Err(format!("timed out waiting for `{done_marker}` in:\n{text}"));
                    }
                }
                other => return Err(format!("unexpected CapturePane response: {other:?}")),
            }
            std::thread::sleep(Duration::from_millis(100));
        }
    })();
    results.push(("長時間コマンド完了通知経路 (OSC 133;C/D)", case9));

    // Case 11: AI Agent 検出（プロセスツリー・構造化シグナル）& タブ間フォーカス切替
    println!(
        "[e2e:{mode_label}] [11/15] verifying process-based AI Agent detection (ListAgents) & cross-tab FocusPane..."
    );
    let case11 = (|| -> Result<(), String> {
        let agy = fake_agent_bin(&app.temp_home, "agy")?;

        // 1. 画面にエージェントらしい文言を出すだけ（エージェントのプロセス無し）では検出しない
        let r = app.send_action(&MuxRequest::SendKeys {
            pane_id: Some(initial_pane),
            text:
                "printf 'Claude Code v1.0\\nshift+tab to cycle\\nAllow once? [y/n]\\n'; sleep 1.5\r"
                    .to_string(),
            broadcast: false,
        })?;
        expect_ok_or_state(r, "SendKeys agent-like text")?;
        hold_pane_agent(
            app,
            initial_pane,
            Duration::from_millis(1200),
            |a| a.is_none(),
            "screen text alone must not be detected as an agent",
        )?;

        // 2. agy のプロセスが動けば、画面に Claude の文言があっても Antigravity。子プロセス (sleep) 実行中は RUN
        let r = app.send_action(&MuxRequest::SendKeys {
            pane_id: Some(initial_pane),
            text: format!(
                "'{agy}' -c 'printf \"Claude Code v1.0\\nshift+tab to cycle\\n\"; sleep 30; :'\r"
            ),
            broadcast: false,
        })?;
        expect_ok_or_state(r, "SendKeys fake agy")?;
        wait_pane_agent(
            app,
            initial_pane,
            Duration::from_secs(10),
            |a| {
                if a.is_some_and(|a| a.kind == "Claude Code") {
                    return Err("agy process was misdetected as Claude Code".to_string());
                }
                Ok(a.is_some_and(|a| {
                    a.kind == "Antigravity" && a.status.eq_ignore_ascii_case("run")
                }))
            },
            "Antigravity RUN",
        )?;

        // 3. プロセスが終了したら、画面に文字が残っていても一覧から消える
        let r = app.send_action(&MuxRequest::SendKeys {
            pane_id: Some(initial_pane),
            text: "\x03".to_string(),
            broadcast: false,
        })?;
        expect_ok_or_state(r, "Ctrl+C fake agy")?;
        wait_pane_agent(
            app,
            initial_pane,
            Duration::from_secs(10),
            |a| Ok(a.is_none()),
            "agent removal after process exit",
        )?;

        // 4. OSC 7501 (構造化シグナル) はプロセスが無くても採用され、clear で消える
        let r_osc = app.send_action(&MuxRequest::SendKeys {
            pane_id: Some(initial_pane),
            text: "printf '\\033]7501;working;planning\\007'; sleep 0.6\r".to_string(),
            broadcast: false,
        })?;
        expect_ok_or_state(r_osc, "SendKeys OSC 7501 working")?;
        wait_pane_agent(
            app,
            initial_pane,
            Duration::from_secs(10),
            |a| {
                Ok(a.is_some_and(|a| {
                    a.status.eq_ignore_ascii_case("run") && a.summary.contains("planning")
                }))
            },
            "OSC 7501 RUN",
        )?;
        let r_clear = app.send_action(&MuxRequest::SendKeys {
            pane_id: Some(initial_pane),
            text: "printf '\\033]7501;clear\\007'\r".to_string(),
            broadcast: false,
        })?;
        expect_ok_or_state(r_clear, "SendKeys OSC 7501 clear")?;
        wait_pane_agent(
            app,
            initial_pane,
            Duration::from_secs(10),
            |a| Ok(a.is_none()),
            "agent removal after OSC 7501 clear",
        )?;

        if let Some(tab_pid) = tab_pane_opt {
            let r1 = app.send_action(&MuxRequest::FocusPane { pane_id: tab_pid })?;
            expect_ok_or_state(r1, "FocusPane(tab_pane)")?;
        }
        let r2 = app.send_action(&MuxRequest::FocusPane {
            pane_id: initial_pane,
        })?;
        expect_ok_or_state(r2, "FocusPane(initial_pane)")?;
        match app.send_action(&MuxRequest::ListPanes)? {
            MuxResponse::Panes { panes } => {
                let focused = panes
                    .iter()
                    .find(|p| p.pane_id == initial_pane)
                    .ok_or_else(|| "initial pane missing".to_string())?;
                if !focused.focused {
                    return Err("initial pane was not refocused after tab switch".to_string());
                }
                Ok(())
            }
            other => Err(format!("unexpected ListPanes response: {other:?}")),
        }
    })();
    results.push((
        "AI Agent 検出 (プロセスツリー/OSC 7501) & タブ間フォーカス切替",
        case11,
    ));

    // Case 11.5: 静止したエージェントは WAIT（Ask らしい文言でも ASK にしない）& 非視聴 RUN->DONE->WAIT 遷移
    println!(
        "[e2e:{mode_label}] [11.5/15] verifying idle agent WAIT stability across focus changes and child-process RUN -> DONE -> WAIT..."
    );
    let case11_focus = (|| -> Result<(), String> {
        let claude = fake_agent_bin(&app.temp_home, "claude")?;
        let status_is = |expected: &'static [&'static str]| {
            move |a: Option<&term_mux::AgentInfo>| {
                Ok(a.is_some_and(|a| expected.iter().any(|s| a.status.eq_ignore_ascii_case(s))))
            }
        };

        // 1. 子プロセス無しで入力待ちのエージェントは、Ask らしい文言を出していても WAIT（Hook が無ければ推測しない）
        let r_wait = app.send_action(&MuxRequest::SendKeys {
            pane_id: Some(initial_pane),
            text: format!(
                "'{claude}' -c 'printf \"\\033[2J\\033[HClaude Code v1.0\\nDo you want to edit src/main.rs?\\n❯ 1. Yes\\n  2. No\\n? for shortcuts\\n\"; read x'\r"
            ),
            broadcast: false,
        })?;
        expect_ok_or_state(r_wait, "SendKeys idle fake claude")?;
        // バックグラウンド実行時は OS ウィンドウ非フォーカスの場合があるため WAIT/DONE いずれも許容
        wait_pane_agent(
            app,
            initial_pane,
            Duration::from_secs(10),
            status_is(&["wait", "done"]),
            "idle agent WAIT",
        )?;

        // 別ペイン・別タブ・別ワークスペースへ順番にフォーカスを移しても WAIT のまま
        if let Some(sp) = split_right_pane {
            let r = app.send_action(&MuxRequest::FocusPane { pane_id: sp })?;
            expect_ok_or_state(r, "FocusPane(split_right_pane)")?;
        }
        if let Some(tp) = tab_pane_opt {
            let r = app.send_action(&MuxRequest::FocusPane { pane_id: tp })?;
            expect_ok_or_state(r, "FocusPane(tab_pane)")?;
        }
        let r_ws = app.send_action(&MuxRequest::SpawnPane {
            kind: SpawnKind::NewWorkspace,
        })?;
        expect_ok_or_state(r_ws, "NewWorkspace for agent stability check")?;
        // 2.5秒 (AGENT_RUNNING_GRACE) 以上経過しても RUN / ASK に誤遷移しないこと
        let held = hold_pane_agent(
            app,
            initial_pane,
            Duration::from_millis(2900),
            |a| {
                a.is_some_and(|a| {
                    a.status.eq_ignore_ascii_case("wait") || a.status.eq_ignore_ascii_case("done")
                })
            },
            "idle agent must stay WAIT/DONE while unfocused",
        );
        let r_close_ws = app.send_action(&MuxRequest::CloseWorkspace { idx: 1 })?;
        held?;
        expect_ok_or_state(r_close_ws, "CloseWorkspace after stability check")?;

        let r_ctrl_c = app.send_action(&MuxRequest::SendKeys {
            pane_id: Some(initial_pane),
            text: "\x03".to_string(),
            broadcast: false,
        })?;
        expect_ok_or_state(r_ctrl_c, "Ctrl+C idle fake claude")?;
        wait_pane_agent(
            app,
            initial_pane,
            Duration::from_secs(10),
            |a| Ok(a.is_none()),
            "agent removal after Ctrl+C",
        )?;

        // 2. 見ていないペインで、出力の無い子プロセス (sleep) が動く間は RUN、終わって静止したら DONE、見たら WAIT
        if let Some(tp) = tab_pane_opt {
            let r = app.send_action(&MuxRequest::FocusPane { pane_id: tp })?;
            expect_ok_or_state(r, "FocusPane(tab_pane) before RUN")?;
        }
        let r_run = app.send_action(&MuxRequest::SendKeys {
            pane_id: Some(initial_pane),
            text: format!(
                "'{claude}' -c 'printf \"working on task\\n\"; sleep 5; :; printf \"finished\\n\"; read x'\r"
            ),
            broadcast: false,
        })?;
        expect_ok_or_state(r_run, "SendKeys busy fake claude while unfocused")?;
        wait_pane_agent(
            app,
            initial_pane,
            Duration::from_secs(10),
            status_is(&["run"]),
            "busy agent RUN",
        )?;
        // 出力が止まって AGENT_RUNNING_GRACE を過ぎても、子プロセスがいる間は RUN のまま
        hold_pane_agent(
            app,
            initial_pane,
            Duration::from_millis(3500),
            |a| a.is_some_and(|a| a.status.eq_ignore_ascii_case("run")),
            "agent with running child process must stay RUN",
        )?;

        if app.mux_addr.is_none() {
            wait_pane_agent(
                app,
                initial_pane,
                Duration::from_secs(10),
                status_is(&["done"]),
                "unwatched DONE",
            )?;
            let r_focus = app.send_action(&MuxRequest::FocusPane {
                pane_id: initial_pane,
            })?;
            expect_ok_or_state(r_focus, "FocusPane(initial_pane) to clear DONE")?;
            // バックグラウンド実行時は OS ウィンドウ非フォーカスの場合があるため WAIT/DONE いずれも許容
            wait_pane_agent(
                app,
                initial_pane,
                Duration::from_secs(5),
                status_is(&["wait", "done"]),
                "WAIT/DONE after refocus",
            )?;
        } else {
            wait_pane_agent(
                app,
                initial_pane,
                Duration::from_secs(10),
                status_is(&["wait", "done"]),
                "WAIT/DONE after child exit",
            )?;
            let r_focus = app.send_action(&MuxRequest::FocusPane {
                pane_id: initial_pane,
            })?;
            expect_ok_or_state(r_focus, "FocusPane(initial_pane) in mux")?;
        }

        let r_ctrl_c3 = app.send_action(&MuxRequest::SendKeys {
            pane_id: Some(initial_pane),
            text: "\x03".to_string(),
            broadcast: false,
        })?;
        expect_ok_or_state(r_ctrl_c3, "Ctrl+C cleanup")?;
        wait_pane_agent(
            app,
            initial_pane,
            Duration::from_secs(10),
            |a| Ok(a.is_none()),
            "agent removal after cleanup",
        )?;
        Ok(())
    })();
    results.push((
        "静止エージェントの WAIT 維持 & 子プロセス実行中 RUN -> DONE -> WAIT 遷移",
        case11_focus,
    ));

    // 指定ペインの AI Agent 状態が expected のいずれかになるまで待つ。forbidden に入ったら失敗
    let wait_agent_status = |app: &mut E2eHarness,
                             pane: u64,
                             expected: &[&str],
                             forbidden: &[&str],
                             timeout: Duration|
     -> Result<(), String> {
        let deadline = Instant::now() + timeout;
        loop {
            match app.send_action(&MuxRequest::ListAgents)? {
                MuxResponse::Agents { agents } => {
                    if let Some(found) = agents.iter().find(|a| a.pane_id == pane) {
                        let is = |list: &[&str]| {
                            list.iter().any(|s| found.status.eq_ignore_ascii_case(s))
                        };
                        if is(expected) {
                            return Ok(());
                        }
                        if is(forbidden) {
                            return Err(format!(
                                "pane {pane} went to {} while waiting for {expected:?}",
                                found.status
                            ));
                        }
                    }
                    if Instant::now() >= deadline {
                        return Err(format!(
                            "timed out waiting for {expected:?} on pane {pane}: {agents:?}"
                        ));
                    }
                }
                other => return Err(format!("unexpected ListAgents response: {other:?}")),
            }
            std::thread::sleep(Duration::from_millis(150));
        }
    };

    // Case 11.7: `conductty agent-report`（IPC 直接通知・CONDUCTTY_PANE_ID 経由）で RUN -> ASK -> DONE -> WAIT
    println!(
        "[e2e:{mode_label}] [11.7/15] verifying agent-report IPC (CONDUCTTY_PANE_ID) RUN -> ASK -> DONE -> WAIT..."
    );
    let case_report = (|| -> Result<(), String> {
        if let Some(tp) = tab_pane_opt {
            let r = app.send_action(&MuxRequest::FocusPane { pane_id: tp })?;
            expect_ok_or_state(r, "FocusPane(tab_pane) before agent-report")?;
        }
        // --pane を付けずに実行し、ペインに渡された CONDUCTTY_PANE_ID と IPC 接続先が使われることを確かめる
        let bin = env!("CARGO_BIN_EXE_conductty");
        let script = format!(
            "sh -c 'printf \"\\033[2J\\033[Hhook-driven agent session\\n\"; \"{bin}\" agent-report --status run --summary hook-run; sleep 2; \"{bin}\" agent-report --status ask --summary 承認待ち; sleep 2; \"{bin}\" agent-report --status done; sleep 8'\r"
        );
        let r = app.send_action(&MuxRequest::SendKeys {
            pane_id: Some(initial_pane),
            text: script,
            broadcast: false,
        })?;
        expect_ok_or_state(r, "SendKeys agent-report script")?;
        wait_agent_status(app, initial_pane, &["run"], &[], Duration::from_secs(10))?;
        wait_agent_status(
            app,
            initial_pane,
            &["ask"],
            &["wait", "done"],
            Duration::from_secs(5),
        )?;
        if app.mux_addr.is_none() {
            // 見ていないペインで報告された done は DONE になり、見に行くと WAIT へ戻る
            wait_agent_status(
                app,
                initial_pane,
                &["done"],
                &["wait"],
                Duration::from_secs(5),
            )?;
            let r = app.send_action(&MuxRequest::FocusPane {
                pane_id: initial_pane,
            })?;
            expect_ok_or_state(r, "FocusPane(initial_pane) after agent-report done")?;
            // バックグラウンド実行時は OS ウィンドウ非フォーカスの場合があるため WAIT/DONE いずれも許容
            wait_agent_status(
                app,
                initial_pane,
                &["wait", "done"],
                &[],
                Duration::from_secs(5),
            )?;
        } else {
            wait_agent_status(
                app,
                initial_pane,
                &["wait", "done"],
                &["run"],
                Duration::from_secs(5),
            )?;
            let r = app.send_action(&MuxRequest::FocusPane {
                pane_id: initial_pane,
            })?;
            expect_ok_or_state(r, "FocusPane(initial_pane) in mux after agent-report")?;
        }
        let r = app.send_action(&MuxRequest::SendKeys {
            pane_id: Some(initial_pane),
            text: "\x03".to_string(),
            broadcast: false,
        })?;
        expect_ok_or_state(r, "Ctrl+C agent-report script")?;
        std::thread::sleep(Duration::from_millis(300));
        Ok(())
    })();
    results.push((
        "agent-report IPC 直接通知 (RUN -> ASK -> DONE -> WAIT)",
        case_report,
    ));

    // Case 12: Kitty インライン画像プロトコル送信 & 生存確認
    println!("[e2e:{mode_label}] [12/15] verifying Kitty inline image sequence handling...");
    let case12 = (|| -> Result<(), String> {
        let img_marker = "__KITTY_IMG_OK__";
        let r = app.send_action(&MuxRequest::SendKeys {
            pane_id: Some(initial_pane),
            text: format!(
                "printf '\\033_Ga=T,f=32,s=1,v=1;AAAAAQ==\\033\\\\\\n'; echo {img_marker}\r"
            ),
            broadcast: false,
        })?;
        expect_ok_or_state(r, "SendKeys Kitty image")?;

        let deadline = Instant::now() + Duration::from_secs(10);
        loop {
            match app.send_action(&MuxRequest::CapturePane {
                pane_id: initial_pane,
            })? {
                MuxResponse::Captured { text, .. } => {
                    if text.contains(img_marker) {
                        return Ok(());
                    }
                    if Instant::now() >= deadline {
                        return Err(format!("timed out waiting for `{img_marker}`"));
                    }
                }
                other => return Err(format!("unexpected CapturePane response: {other:?}")),
            }
            std::thread::sleep(Duration::from_millis(100));
        }
    })();
    results.push(("Kitty インライン画像プロトコル描画", case12));

    // Case 13: CLI サブコマンド連携 (panes / spaces / theme list / --version / update --help)
    println!("[e2e:{mode_label}] [13/14] verifying CLI subcommands against live IPC...");
    let case13 = (|| -> Result<(), String> {
        for subargs in [
            &["panes"][..],
            &["spaces"][..],
            &["theme", "list"][..],
            &["--version"][..],
            &["--help"][..],
        ] {
            let mut cmd = Command::new(env!("CARGO_BIN_EXE_conductty"));
            cmd.args(subargs)
                .env("HOME", &app.temp_home)
                .env("USERPROFILE", &app.temp_home)
                .env("CONDUCTTY_IPC_ADDR", &app.ipc_addr);
            if let Some(ref m_addr) = app.mux_addr {
                cmd.env("CONDUCTTY_MUX_ADDR", m_addr);
            } else {
                cmd.env_remove("CONDUCTTY_MUX_ADDR");
            }
            cmd.env_remove("CONDUCTTY_PANE_ID");
            let out = cmd
                .output()
                .map_err(|e| format!("cli {:?} failed: {e}", subargs))?;
            if !out.status.success() {
                return Err(format!(
                    "cli {:?} exited {}: {}",
                    subargs,
                    out.status,
                    String::from_utf8_lossy(&out.stderr)
                ));
            }
            if out.stdout.is_empty() {
                return Err(format!("cli {:?} produced empty stdout", subargs));
            }
        }
        Ok(())
    })();
    results.push(("CLI サブコマンド連携 (panes/spaces/theme)", case13));

    if app.mux_addr.is_some() {
        // Mux 専用 Case A: ペイン間・他タブ間ブロードキャスト通信
        println!(
            "[e2e:{mode_label}] [mux-only 1/2] testing cross-tab/pane broadcast (SendKeys broadcast=true)..."
        );
        let case_bcast = (|| -> Result<(), String> {
            let bcast_marker = "__MUX_BCAST_OK__";
            let r = app.send_action(&MuxRequest::SendKeys {
                pane_id: None,
                text: format!("echo {bcast_marker}\r"),
                broadcast: true,
            })?;
            expect_ok_or_state(r, "SendKeys broadcast")?;

            let mut targets = vec![initial_pane];
            if let Some(tp) = tab_pane_opt {
                targets.push(tp);
            }
            let deadline = Instant::now() + Duration::from_secs(10);
            for pid in targets {
                loop {
                    match app.send_action(&MuxRequest::CapturePane { pane_id: pid })? {
                        MuxResponse::Captured { text, .. } => {
                            if text.contains(bcast_marker) {
                                break;
                            }
                            if Instant::now() >= deadline {
                                return Err(format!(
                                    "pane {pid} did not receive broadcast `{bcast_marker}`"
                                ));
                            }
                        }
                        other => return Err(format!("unexpected CapturePane response: {other:?}")),
                    }
                    std::thread::sleep(Duration::from_millis(100));
                }
            }
            Ok(())
        })();
        results.push(("ペイン・他タブ間ブロードキャスト通信 (mux)", case_bcast));

        // Mux 専用 Case B: GUI 切断 -> 再アタッチ時のセッション永続化
        println!(
            "[e2e:{mode_label}] [mux-only 2/2] testing GUI disconnect & re-attach session persistence..."
        );
        let case_persist = (|| -> Result<(), String> {
            let persist_marker = "__MUX_PERSIST_ALIVE__";
            let r = app.send_action(&MuxRequest::SendKeys {
                pane_id: Some(initial_pane),
                text: format!("export E2E_MUX_ENV={persist_marker}\r"),
                broadcast: false,
            })?;
            expect_ok_or_state(r, "SendKeys export")?;
            std::thread::sleep(Duration::from_millis(200));

            app.restart_gui_only()?;

            let r2 = app.send_action(&MuxRequest::SendKeys {
                pane_id: Some(initial_pane),
                text: "echo $E2E_MUX_ENV\r".to_string(),
                broadcast: false,
            })?;
            expect_ok_or_state(r2, "SendKeys echo after reattach")?;

            let deadline = Instant::now() + Duration::from_secs(10);
            loop {
                match app.send_action(&MuxRequest::CapturePane {
                    pane_id: initial_pane,
                })? {
                    MuxResponse::Captured { text, .. } => {
                        if text.lines().any(|l| l.trim() == persist_marker) {
                            return Ok(());
                        }
                        if Instant::now() >= deadline {
                            return Err(format!(
                                "persisted env `{persist_marker}` missing after GUI re-attach:\n{text}"
                            ));
                        }
                    }
                    other => return Err(format!("unexpected CapturePane response: {other:?}")),
                }
                std::thread::sleep(Duration::from_millis(100));
            }
        })();
        results.push((
            "GUI 切断・再アタッチ後のセッション永続化 (mux)",
            case_persist,
        ));

        // Mux 専用 Case C: サーバー側リサイズ / スクロール / プロンプトジャンプ同期
        println!(
            "[e2e:{mode_label}] [mux-only 3/3] testing server-side ResizePane / ScrollPane / JumpToPrompt / ResetScroll..."
        );
        let case_srv_ops = (|| -> Result<(), String> {
            for req in [
                MuxRequest::ResizePane {
                    pane_id: initial_pane,
                    cols: 80,
                    rows: 24,
                },
                MuxRequest::ScrollPane {
                    pane_id: initial_pane,
                    delta: 2,
                },
                MuxRequest::JumpToPrompt {
                    pane_id: initial_pane,
                    delta: -1,
                },
                MuxRequest::ResetScroll {
                    pane_id: initial_pane,
                },
            ] {
                let r = app.send_action(&req)?;
                expect_ok_or_state(r, "mux server op")?;
            }
            Ok(())
        })();
        results.push((
            "サーバー側リサイズ・スクロール・プロンプト移動 (mux)",
            case_srv_ops,
        ));
    }

    // URL 検出（OSC 8 + プレーンテキスト URL）の確認
    println!("[e2e:{mode_label}] verifying OSC 8 & plain-text URL output and detection...");
    let case_url = (|| -> Result<(), String> {
        let r_focus = app.send_action(&MuxRequest::FocusPane {
            pane_id: initial_pane,
        })?;
        expect_ok_or_state(r_focus, "FocusPane initial_pane for URL test")?;
        let r = app.send_action(&MuxRequest::SendKeys {
            pane_id: Some(initial_pane),
            text: "printf '\\n\\033]8;;https://osc8.example.com/a\\007OSC8LINK\\033]8;;\\007\\nhttps://plain.example.com/b.\\n'\r".to_string(),
            broadcast: false,
        })?;
        expect_ok_or_state(r, "SendKeys URL printf")?;

        let deadline = Instant::now() + Duration::from_secs(5);
        loop {
            match app.send_action(&MuxRequest::CapturePane {
                pane_id: initial_pane,
            })? {
                MuxResponse::Captured { text, .. }
                    if text.contains("OSC8LINK")
                        && text.contains("https://plain.example.com/b.") =>
                {
                    break;
                }
                MuxResponse::Captured { text, .. } if Instant::now() >= deadline => {
                    return Err(format!("timed out waiting for URL output in pane:\n{text}"));
                }
                _ if Instant::now() >= deadline => {
                    return Err("timed out waiting for URL output in pane".to_string());
                }
                _ => std::thread::sleep(Duration::from_millis(80)),
            }
        }

        if app.mux_addr.is_some() {
            match app.send_action(&MuxRequest::PollSnapshots)? {
                MuxResponse::State { snapshots, .. } => {
                    let (_, snap) = snapshots
                        .iter()
                        .find(|(pid, _)| *pid == initial_pane)
                        .ok_or_else(|| "initial_pane snapshot not found".to_string())?;
                    let mut found_osc8 = false;
                    let mut found_plain = false;
                    for row in 0..snap.rows {
                        for col in 0..snap.cols {
                            if let Some(link) = snap.link_at(col, row) {
                                if link.url == "https://osc8.example.com/a" {
                                    found_osc8 = true;
                                } else if link.url == "https://plain.example.com/b" {
                                    found_plain = true;
                                }
                            }
                        }
                    }
                    if !found_osc8 || !found_plain {
                        return Err(format!(
                            "URL detection in mux snapshot failed: osc8={found_osc8}, plain={found_plain}"
                        ));
                    }
                }
                other => return Err(format!("unexpected PollSnapshots response: {other:?}")),
            }
        }

        Ok(())
    })();
    results.push(("OSC 8 ＋ プレーンテキスト URL 検出", case_url));

    // Case 14: タブ / ペイン終了 & 右ドロワープラグイン稼働後のプロセス生存確認
    println!(
        "[e2e:{mode_label}] [14/14] closing extra panes via `exit` & ClosePane, then verifying process health..."
    );
    let case11 = (|| -> Result<(), String> {
        if let Some(pid) = tab_pane_opt {
            let r = app.send_action(&MuxRequest::SendKeys {
                pane_id: Some(pid),
                text: "exit\r".to_string(),
                broadcast: false,
            })?;
            expect_ok_or_state(r, "SendKeys exit")?;
        }
        for pid in [split_down_pane, split_right_pane].into_iter().flatten() {
            let r = app.send_action(&MuxRequest::ClosePane { pane_id: pid })?;
            expect_ok_or_state(r, &format!("ClosePane({pid})"))?;
        }
        let deadline = Instant::now() + Duration::from_secs(10);
        loop {
            match app.send_action(&MuxRequest::ListSpaces)? {
                MuxResponse::Spaces { spaces } => {
                    if spaces.len() == 1 && spaces[0].tabs == 1 && spaces[0].panes == 1 {
                        break;
                    }
                    if Instant::now() >= deadline {
                        return Err(format!("timed out waiting for teardown: {spaces:?}"));
                    }
                }
                other => return Err(format!("unexpected ListSpaces response: {other:?}")),
            }
            std::thread::sleep(Duration::from_millis(100));
        }
        std::thread::sleep(Duration::from_millis(300));
        match app.child.try_wait() {
            Ok(None) => Ok(()),
            Ok(Some(status)) => Err(format!("conductty exited unexpectedly: {status}")),
            Err(e) => Err(format!("try_wait failed: {e}")),
        }
    })();
    results.push(("タブ / ペイン終了 & 右ドロワー稼働確認", case11));

    results
}

fn print_e2e_report(title: &str, results: &[(&'static str, Result<(), String>)]) -> usize {
    const GREEN_OK: &str = "\x1b[32mOK\x1b[0m";
    const RED_NG: &str = "\x1b[31mNG\x1b[0m";

    let mut ok_count = 0usize;
    let mut ng_count = 0usize;

    println!();
    println!("================ {title} ================");
    for (name, res) in results {
        match res {
            Ok(()) => {
                ok_count += 1;
                println!("  {name} : {GREEN_OK}");
            }
            Err(err) => {
                ng_count += 1;
                println!("  {name} : {RED_NG} ({err})");
            }
        }
    }
    println!("--------------------------------------------------------");
    println!(
        "  合計: {} 件 / {}: {} / {}: {}",
        results.len(),
        GREEN_OK,
        ok_count,
        RED_NG,
        ng_count
    );
    println!("========================================================");
    println!();

    ng_count
}

#[test]
#[ignore = "launches real conductty GUI window; run via `make e2e`"]
fn e2e_launch_shell_split_tab_theme_and_teardown() {
    let mut app_local = E2eHarness::spawn(false);
    let local_results = run_e2e_suite(&mut app_local, "local");
    drop(app_local);

    let mut app_mux = E2eHarness::spawn(true);
    let mux_results = run_e2e_suite(&mut app_mux, "mux");
    drop(app_mux);

    let ng_local = print_e2e_report(
        "E2E テスト結果レポート (multiplexer_mode = OFF)",
        &local_results,
    );
    let ng_mux = print_e2e_report(
        "E2E テスト結果レポート (multiplexer_mode = ON)",
        &mux_results,
    );
    let total_ng = ng_local + ng_mux;
    assert_eq!(total_ng, 0, "{total_ng} E2E test case(s) failed");
}
