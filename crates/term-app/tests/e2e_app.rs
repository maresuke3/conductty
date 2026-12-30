#[cfg(target_os = "linux")]
use std::io::Write;
use std::net::TcpListener;
use std::path::{Path, PathBuf};
use std::process::{Child, Command, Stdio};
use std::time::{Duration, Instant};

#[cfg(target_os = "linux")]
use term_core::agent::{AgentKind, detect_agent_from_processes};
#[cfg(target_os = "linux")]
use term_core::proc::ProcessInfo;
#[cfg(target_os = "linux")]
use term_core::proc::wsl::{WSL_PROBE_SCRIPT, merge_wsl_processes, parse_wsl_probe_output};

use term_mux::{
    AgentInfo, AuthEnvelope, MAX_IPC_RESPONSE_BYTES, MUX_PROTOCOL_VERSION, MuxRequest, MuxResponse,
    SpawnKind, read_bounded_line, read_or_create_ipc_token_at,
};
use tokio::io::{AsyncReadExt, AsyncWriteExt, BufReader};
use tokio::net::TcpStream;

fn conductty_bin_path() -> PathBuf {
    #[cfg(target_os = "windows")]
    if let Some(p) = std::env::var_os("CONDUCTTY_E2E_BIN") {
        let path = PathBuf::from(p);
        if path.is_file() {
            return path;
        }
    }
    let raw = PathBuf::from(env!("CARGO_BIN_EXE_conductty"));
    #[cfg(target_os = "windows")]
    {
        if raw.is_file() {
            return raw;
        }
        if let Ok(exe) = std::env::current_exe() {
            for cand in exe.ancestors().skip(1).take(6) {
                let bin = cand.join("conductty.exe");
                if bin.is_file() {
                    return bin;
                }
            }
        }
        if raw.to_string_lossy().starts_with('/')
            && let Ok(out) = Command::new("wsl.exe")
                .args(["--exec", "wslpath", "-w", &raw.to_string_lossy()])
                .stdin(Stdio::null())
                .output()
            && out.status.success()
        {
            let win = String::from_utf8_lossy(&out.stdout).trim().to_string();
            if !win.is_empty() {
                return PathBuf::from(win);
            }
        }
    }
    raw
}

fn apply_wslenv(cmd: &mut Command) {
    #[cfg(target_os = "windows")]
    {
        let mut wslenv = std::env::var("WSLENV").unwrap_or_default();
        for key in [
            "USERPROFILE",
            "CONDUCTTY_IPC_ADDR",
            "CONDUCTTY_MUX_ADDR",
            "CONDUCTTY_PANE_ID",
        ] {
            if !wslenv
                .split(':')
                .any(|item| item.split('/').next() == Some(key))
            {
                if !wslenv.is_empty() {
                    wslenv.push(':');
                }
                wslenv.push_str(key);
            }
        }
        cmd.env("WSLENV", wslenv);
    }
    #[cfg(not(target_os = "windows"))]
    let _ = cmd;
}

#[cfg(target_os = "windows")]
fn wsl_path(win_path: &Path) -> Result<String, String> {
    let raw = win_path.to_string_lossy();
    if raw.starts_with('/') {
        return Ok(raw.into_owned());
    }
    let normalized = if let Some(rest) = raw.strip_prefix(r"\\?\UNC\") {
        format!(r"\\{rest}")
    } else if let Some(rest) = raw.strip_prefix(r"\\?\") {
        rest.to_string()
    } else {
        raw.into_owned()
    };
    let out = Command::new("wsl.exe")
        .args(["--exec", "wslpath", "-u", &normalized])
        .stdin(Stdio::null())
        .output()
        .map_err(|e| format!("wslpath failed: {e}"))?;
    if !out.status.success() {
        return Err(format!(
            "wslpath exited {}: {}",
            out.status,
            String::from_utf8_lossy(&out.stderr)
        ));
    }
    Ok(String::from_utf8_lossy(&out.stdout).trim().to_string())
}

fn apply_isolated_home_env(cmd: &mut Command, home: &Path) {
    let appdata = home.join(".appdata");
    let local_appdata = home.join(".localappdata");
    let _ = std::fs::create_dir_all(&appdata);
    let _ = std::fs::create_dir_all(&local_appdata);
    cmd.env("HOME", home)
        .env("USERPROFILE", home)
        .env("APPDATA", &appdata)
        .env("LOCALAPPDATA", &local_appdata);
}

#[cfg(target_os = "windows")]
fn wsl_temp_tag(home: &Path) -> &str {
    home.file_name()
        .and_then(|s| s.to_str())
        .unwrap_or("conductty-e2e")
}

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
        let resp_line = tokio::time::timeout(
            Duration::from_secs(30),
            read_bounded_line(&mut buf_reader, MAX_IPC_RESPONSE_BYTES),
        )
        .await
        .map_err(|_| format!("IPC response timed out ({addr}) for {req:?}"))??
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
        let plugin_block = if cfg!(target_os = "windows") {
            r#"command = "wsl.exe"
args = ["--exec", "sh", "-c", "printf '{\"title\":\"E2E\",\"sections\":[{\"title\":\"S\",\"items\":[{\"label\":\"ok\"}]}]}'"]"#
        } else {
            r#"command = "sh"
args = ["-c", "printf '{\"title\":\"E2E\",\"sections\":[{\"title\":\"S\",\"items\":[{\"label\":\"ok\"}]}]}'"]"#
        };
        let shell_block = if cfg!(target_os = "windows") {
            "\n[shell]\nwindows_default_prog = [\"wsl.exe\", \"--cd\", \"~\"]\n"
        } else {
            ""
        };
        std::fs::write(
            &config_path,
            format!(
                "[appearance]\nfont_size = 11.0\nbackground_opacity = 0.7\n\n[features]\nmultiplexer_mode = {mux_mode}\ncommand_notify_after_secs = 1\ndesktop_notifications = false\nright_drawer = true\nright_drawer_default_open = true\nright_drawer_panes = [\"e2e-mock\"]\nurl_open_target = \"floating\"\nfloating_browser_position = \"center\"\n{shell_block}\n[keybinds]\nfloating_browser = \"ctrl+shift+b\"\n\n[[plugins]]\nid = \"e2e-mock\"\nname = \"E2E Mock\"\ncategory = \"tasks\"\n{plugin_block}\nenabled = true\n"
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

        let app_bin = conductty_bin_path();
        let (mux_addr, mux_server_child) = if mux_mode {
            let m_addr = reserve_ephemeral_addr();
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
            let mut srv_cmd = Command::new(&server_bin);
            apply_isolated_home_env(&mut srv_cmd, &temp_home);
            srv_cmd
                .env("CONDUCTTY_MUX_ADDR", &m_addr)
                .stdin(Stdio::null())
                .stdout(Stdio::piped())
                .stderr(Stdio::piped());
            apply_wslenv(&mut srv_cmd);
            let mut srv = srv_cmd
                .spawn()
                .unwrap_or_else(|e| panic!("spawn {} failed: {e}", server_bin.display()));

            let deadline = Instant::now() + Duration::from_secs(10);
            loop {
                match send_ipc_raw(&rt, &m_addr, &token_path, &MuxRequest::Hello) {
                    Ok(MuxResponse::Hello { protocol, .. }) if protocol == MUX_PROTOCOL_VERSION => {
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

        let mut cmd = Command::new(&app_bin);
        apply_isolated_home_env(&mut cmd, &temp_home);
        cmd.env("CONDUCTTY_IPC_ADDR", &ipc_addr)
            .env("CONDUCTTY_NO_FOCUS", "1");
        if let Some(ref m_addr) = mux_addr {
            cmd.env("CONDUCTTY_MUX_ADDR", m_addr);
        } else {
            cmd.env_remove("CONDUCTTY_MUX_ADDR");
        }
        cmd.env_remove("CONDUCTTY_PANE_ID");
        apply_wslenv(&mut cmd);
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
        let mut cmd = Command::new(conductty_bin_path());
        apply_isolated_home_env(&mut cmd, &self.temp_home);
        cmd.env("CONDUCTTY_IPC_ADDR", &new_ipc)
            .env("CONDUCTTY_NO_FOCUS", "1");
        if let Some(ref m_addr) = self.mux_addr {
            cmd.env("CONDUCTTY_MUX_ADDR", m_addr);
        } else {
            cmd.env_remove("CONDUCTTY_MUX_ADDR");
        }
        cmd.env_remove("CONDUCTTY_PANE_ID");
        apply_wslenv(&mut cmd);
        self.child = cmd
            .stdin(Stdio::null())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
            .spawn()
            .map_err(|e| format!("respawn conductty failed: {e}"))?;
        self.ipc_addr = new_ipc;
        self.try_wait_ready(Duration::from_secs(30))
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
        #[cfg(target_os = "windows")]
        {
            let tag = wsl_temp_tag(&self.temp_home);
            let _ = Command::new("wsl.exe")
                .args(["--exec", "rm", "-rf", &format!("/tmp/{tag}")])
                .stdin(Stdio::null())
                .output();
        }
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

#[cfg(target_os = "windows")]
fn fake_agent_bin(home: &Path, name: &str) -> Result<String, String> {
    let tag = wsl_temp_tag(home);
    let path = format!("/tmp/{tag}/fake-agents/{name}");
    let out = Command::new("wsl.exe")
        .args([
            "--exec",
            "sh",
            "-c",
            &format!("mkdir -p /tmp/{tag}/fake-agents && ln -sf /bin/bash '{path}'"),
        ])
        .stdin(Stdio::null())
        .output()
        .map_err(|e| format!("create WSL fake agent {name} failed: {e}"))?;
    if !out.status.success() {
        return Err(format!(
            "create WSL fake agent exited {}: {}",
            out.status,
            String::from_utf8_lossy(&out.stderr)
        ));
    }
    Ok(path)
}

#[cfg(not(any(unix, target_os = "windows")))]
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
    let case1 = app.try_wait_ready(Duration::from_secs(30));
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

    // Case 11.5: 静止したエージェントは WAIT（Ask らしい文言でも ASK にしない）& 非視聴・非構造化 RUN->WAIT 遷移（DONE にしない）
    println!(
        "[e2e:{mode_label}] [11.5/15] verifying idle agent WAIT stability across focus changes and unstructured child-process RUN -> WAIT (never DONE)..."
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
        // 非構造化（プロセス・出力のみ）なのでフォーカスの有無にかかわらず DONE にはならない
        wait_pane_agent(
            app,
            initial_pane,
            Duration::from_secs(10),
            status_is(&["wait"]),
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
            |a| a.is_some_and(|a| a.status.eq_ignore_ascii_case("wait")),
            "idle agent must stay WAIT while unfocused",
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

        // 2. 見ていないペインで、出力の無い子プロセス (sleep) が動く間は RUN、終わって静止したら WAIT（構造化シグナル無しなので DONE にしない）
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

        // 構造化シグナル（Hooks / agent-report / OSC 7501）が無いので、見ていなくても DONE にせず WAIT
        wait_pane_agent(
            app,
            initial_pane,
            Duration::from_secs(10),
            |a| {
                Ok(a.is_some_and(|a| {
                    a.status.eq_ignore_ascii_case("wait") && a.summary.contains("finished")
                }))
            },
            "unwatched unstructured agent WAIT after child exit",
        )?;
        hold_pane_agent(
            app,
            initial_pane,
            Duration::from_millis(1500),
            |a| a.is_some_and(|a| a.status.eq_ignore_ascii_case("wait")),
            "unstructured agent must not turn DONE while unwatched",
        )?;
        let r_focus = app.send_action(&MuxRequest::FocusPane {
            pane_id: initial_pane,
        })?;
        expect_ok_or_state(r_focus, "FocusPane(initial_pane) after child exit")?;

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
        "静止エージェントの WAIT 維持 & 非構造化の子プロセス実行中 RUN -> WAIT 遷移（DONE にしない）",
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
        let conductty_bin = conductty_bin_path();
        #[cfg(target_os = "windows")]
        let bin = wsl_path(&conductty_bin)?;
        #[cfg(not(target_os = "windows"))]
        let bin = conductty_bin.to_string_lossy().to_string();
        let script = format!(
            "sh -c 'printf \"\\033[2J\\033[Hhook-driven agent session\\n\"; \"{bin}\" agent-report --status run --summary hook-run; sleep 2; \"{bin}\" agent-report --status ask --summary 承認待ち; sleep 3; \"{bin}\" agent-report --status done; sleep 8'\r"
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
        // ASK 中に人間が Enter を送ると、Hook なしでも即座に RUN へ戻る
        let r_enter = app.send_action(&MuxRequest::SendKeys {
            pane_id: Some(initial_pane),
            text: "\r".to_string(),
            broadcast: false,
        })?;
        expect_ok_or_state(r_enter, "SendKeys Enter during ASK")?;
        wait_agent_status(
            app,
            initial_pane,
            &["run"],
            &["ask"],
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
                &["ask"],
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
        let r_clear = app.send_action(&MuxRequest::AgentReport {
            pane_id: initial_pane,
            state: None,
        })?;
        expect_ok_or_state(r_clear, "clear AgentReport after Case 11.7")?;
        wait_pane_agent(
            app,
            initial_pane,
            Duration::from_secs(5),
            |a| Ok(a.is_none()),
            "agent removal after Case 11.7 clear",
        )?;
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
        let conductty_bin = conductty_bin_path();
        for subargs in [
            &["panes"][..],
            &["spaces"][..],
            &["theme", "list"][..],
            &["--version"][..],
            &["--help"][..],
        ] {
            let mut cmd = Command::new(&conductty_bin);
            apply_isolated_home_env(&mut cmd, &app.temp_home);
            cmd.args(subargs).env("CONDUCTTY_IPC_ADDR", &app.ipc_addr);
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

    // Case 13.5: Antigravity CLI Hook 連携 (`conductty integration install/uninstall antigravity` + 実 Hook 実行)
    println!(
        "[e2e:{mode_label}] [13.5] verifying Antigravity CLI hook integration (install/exec/report/uninstall)..."
    );
    let case_agy_hooks = (|| -> Result<(), String> {
        let conductty_bin = conductty_bin_path();
        let temp_home = app.temp_home.clone();
        let ipc_addr = app.ipc_addr.clone();
        let mux_addr = app.mux_addr.clone();
        #[cfg(target_os = "windows")]
        let wsl_hook_bin_dir = {
            let tag = wsl_temp_tag(&temp_home);
            let wsl_bin = wsl_path(&conductty_bin)?;
            let dir = format!("/tmp/{tag}/bin");
            let setup = Command::new("wsl.exe")
                .args([
                    "--exec",
                    "sh",
                    "-c",
                    &format!(
                        "mkdir -p '{dir}' && printf '#!/bin/sh\\nexec \"%s\" \"$@\"\\n' '{wsl_bin}' > '{dir}/conductty' && chmod +x '{dir}/conductty'"
                    ),
                ])
                .stdin(Stdio::null())
                .output()
                .map_err(|e| format!("setup WSL conductty wrapper failed: {e}"))?;
            if !setup.status.success() {
                return Err(format!(
                    "setup WSL conductty wrapper exited {}: {}",
                    setup.status,
                    String::from_utf8_lossy(&setup.stderr)
                ));
            }
            dir
        };
        let hooks_path = temp_home.join("custom-agy-hooks.json");
        let original_hooks = serde_json::json!({
            "herdr": {
                "PreInvocation": [
                    {
                        "type": "command",
                        "command": "echo keep",
                        "timeout": 10
                    }
                ]
            }
        });
        std::fs::write(
            &hooks_path,
            serde_json::to_string_pretty(&original_hooks).map_err(|e| e.to_string())?,
        )
        .map_err(|e| format!("write {}: {e}", hooks_path.display()))?;

        let run_cli = |subargs: &[&str]| -> Result<(), String> {
            let mut cmd = Command::new(&conductty_bin);
            apply_isolated_home_env(&mut cmd, &temp_home);
            let out = cmd
                .args(subargs)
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
            Ok(())
        };

        let hooks_path_str = hooks_path.to_string_lossy().to_string();
        run_cli(&[
            "integration",
            "install",
            "antigravity",
            "--path",
            &hooks_path_str,
        ])?;
        let installed_text = std::fs::read_to_string(&hooks_path)
            .map_err(|e| format!("read {}: {e}", hooks_path.display()))?;
        let installed: serde_json::Value =
            serde_json::from_str(&installed_text).map_err(|e| e.to_string())?;
        if installed["herdr"] != original_hooks["herdr"] {
            return Err(format!(
                "existing herdr hook was modified: {}",
                installed["herdr"]
            ));
        }

        let pre_cmd = installed["conductty"]["PreInvocation"][0]["command"]
            .as_str()
            .ok_or_else(|| "missing PreInvocation command".to_string())?;
        let stop_cmd = installed["conductty"]["Stop"][0]["command"]
            .as_str()
            .ok_or_else(|| "missing Stop command".to_string())?;

        // 1) CONDUCTTY_PANE_ID なしでも valid JSON を stdout に返して exit 0 する（他環境を壊さない）
        let run_hook_cmd = |shell_cmd: &str,
                            with_pane: bool|
         -> Result<serde_json::Value, String> {
            #[cfg(target_os = "windows")]
            let mut cmd = {
                let mut c = Command::new("wsl.exe");
                c.args([
                    "--exec",
                    "sh",
                    "-c",
                    r#"PATH="$1:$PATH" sh -c "$2"; rc=$?; sleep 0.5; exit $rc"#,
                    "hook-runner",
                    &wsl_hook_bin_dir,
                    shell_cmd,
                ])
                .stdin(Stdio::null());
                c
            };
            #[cfg(not(target_os = "windows"))]
            let mut cmd = {
                let bin_dir = conductty_bin
                    .parent()
                    .ok_or_else(|| "missing conductty bin parent dir".to_string())?;
                let mut c = Command::new("sh");
                c.args(["-c", shell_cmd]);
                let base_path = std::env::var_os("PATH").unwrap_or_default();
                let joined_path = std::env::join_paths(
                    std::iter::once(bin_dir.to_path_buf()).chain(std::env::split_paths(&base_path)),
                )
                .map_err(|e| format!("join PATH failed: {e}"))?;
                c.env("PATH", joined_path);
                c
            };
            apply_isolated_home_env(&mut cmd, &temp_home);
            cmd.env("CONDUCTTY_IPC_ADDR", &ipc_addr);
            if let Some(ref m_addr) = mux_addr {
                cmd.env("CONDUCTTY_MUX_ADDR", m_addr);
            } else {
                cmd.env_remove("CONDUCTTY_MUX_ADDR");
            }
            if with_pane {
                cmd.env("CONDUCTTY_PANE_ID", initial_pane.to_string());
            } else {
                cmd.env_remove("CONDUCTTY_PANE_ID");
            }
            apply_wslenv(&mut cmd);
            let out = cmd
                .output()
                .map_err(|e| format!("sh -c hook failed: {e}"))?;
            if !out.status.success() {
                return Err(format!(
                    "hook exited {}: stderr={}",
                    out.status,
                    String::from_utf8_lossy(&out.stderr)
                ));
            }
            let stdout = String::from_utf8_lossy(&out.stdout);
            serde_json::from_str(stdout.trim())
                .map_err(|e| format!("hook stdout is not valid JSON ({e}): stdout={stdout:?}"))
        };

        let pre_no_pane = run_hook_cmd(pre_cmd, false)?;
        if pre_no_pane != serde_json::json!({}) {
            return Err(format!("unexpected PreInvocation stdout: {pre_no_pane}"));
        }
        let stop_no_pane = run_hook_cmd(stop_cmd, false)?;
        if stop_no_pane != serde_json::json!({ "decision": "allow" }) {
            return Err(format!("unexpected Stop stdout: {stop_no_pane}"));
        }

        // 2) CONDUCTTY_PANE_ID ありで PreInvocation (run) -> Stop (done/wait) がライブの ListAgents に反映される
        let pre_out = run_hook_cmd(pre_cmd, true)?;
        if pre_out != serde_json::json!({}) {
            return Err(format!(
                "unexpected PreInvocation stdout (with pane): {pre_out}"
            ));
        }
        wait_pane_agent(
            app,
            initial_pane,
            Duration::from_secs(10),
            |a| {
                Ok(a.is_some_and(|a| {
                    a.kind == "Antigravity" && a.status.eq_ignore_ascii_case("run")
                }))
            },
            "Antigravity RUN from PreInvocation hook",
        )?;

        let stop_out = run_hook_cmd(stop_cmd, true)?;
        if stop_out != serde_json::json!({ "decision": "allow" }) {
            return Err(format!("unexpected Stop stdout (with pane): {stop_out}"));
        }
        wait_pane_agent(
            app,
            initial_pane,
            Duration::from_secs(10),
            |a| {
                Ok(a.is_some_and(|a| {
                    a.kind == "Antigravity"
                        && (a.status.eq_ignore_ascii_case("done")
                            || a.status.eq_ignore_ascii_case("wait"))
                }))
            },
            "Antigravity DONE/WAIT from Stop hook",
        )?;

        // 後続テストのため状態をクリア
        let r_clear = app.send_action(&MuxRequest::AgentReport {
            pane_id: initial_pane,
            state: None,
        })?;
        expect_ok_or_state(r_clear, "clear AgentReport after Case 13.5")?;
        wait_pane_agent(
            app,
            initial_pane,
            Duration::from_secs(5),
            |a| Ok(a.is_none()),
            "agent removal after Case 13.5 clear",
        )?;

        // 3) uninstall で元通り herdr のみに戻る
        run_cli(&[
            "integration",
            "uninstall",
            "antigravity",
            "--path",
            &hooks_path_str,
        ])?;
        let after_uninstall: serde_json::Value = serde_json::from_str(
            &std::fs::read_to_string(&hooks_path)
                .map_err(|e| format!("read {}: {e}", hooks_path.display()))?,
        )
        .map_err(|e| e.to_string())?;
        if after_uninstall != original_hooks {
            return Err(format!(
                "uninstall did not restore original hooks: {after_uninstall}"
            ));
        }

        // 4) --path 省略時の `agy` エイリアスが temp_home/.gemini/config/hooks.json を読み書きすること
        run_cli(&["integration", "install", "agy"])?;
        let default_hooks = temp_home.join(".gemini/config/hooks.json");
        let default_json: serde_json::Value = serde_json::from_str(
            &std::fs::read_to_string(&default_hooks)
                .map_err(|e| format!("read {}: {e}", default_hooks.display()))?,
        )
        .map_err(|e| e.to_string())?;
        if default_json.get("conductty").is_none() {
            return Err(format!(
                "missing conductty key in {}",
                default_hooks.display()
            ));
        }
        run_cli(&["integration", "uninstall", "agy"])?;
        let after_default: serde_json::Value = serde_json::from_str(
            &std::fs::read_to_string(&default_hooks)
                .map_err(|e| format!("read {}: {e}", default_hooks.display()))?,
        )
        .map_err(|e| e.to_string())?;
        if after_default != serde_json::json!({}) {
            return Err(format!(
                "default hooks uninstall left keys: {after_default}"
            ));
        }
        Ok(())
    })();
    results.push((
        "Antigravity Hook 連携 (install/exec/report/uninstall)",
        case_agy_hooks,
    ));

    // Case 13.6: WSL プローブスクリプト (WSL_PROBE_SCRIPT) の実ペイン一気通貫検証
    #[cfg(target_os = "linux")]
    {
        println!(
            "[e2e:{mode_label}] [13.6] verifying WSL_PROBE_SCRIPT end-to-end against live pane..."
        );
        let case_wsl_probe = (|| -> Result<(), String> {
            let agy = fake_agent_bin(&app.temp_home, "agy")?;
            let r = app.send_action(&MuxRequest::SendKeys {
                pane_id: Some(initial_pane),
                text: format!("'{agy}' -c 'sleep 30; :'\r"),
                broadcast: false,
            })?;
            expect_ok_or_state(r, "SendKeys fake agy for WSL_PROBE_SCRIPT")?;

            let probe_once = || -> Result<Vec<term_core::proc::wsl::WslProcessInfo>, String> {
                let mut child = Command::new("/usr/bin/python3")
                    .args(["-u", "-c", WSL_PROBE_SCRIPT])
                    .stdin(Stdio::piped())
                    .stdout(Stdio::piped())
                    .stderr(Stdio::piped())
                    .spawn()
                    .map_err(|e| format!("spawn WSL_PROBE_SCRIPT failed: {e}"))?;
                if let Some(mut stdin) = child.stdin.take() {
                    stdin
                        .write_all(b"scan\n")
                        .map_err(|e| format!("write scan failed: {e}"))?;
                }
                let out = child
                    .wait_with_output()
                    .map_err(|e| format!("wait WSL_PROBE_SCRIPT failed: {e}"))?;
                if !out.status.success() {
                    return Err(format!(
                        "WSL_PROBE_SCRIPT exited {}: {}",
                        out.status,
                        String::from_utf8_lossy(&out.stderr)
                    ));
                }
                Ok(parse_wsl_probe_output(&String::from_utf8_lossy(
                    &out.stdout,
                )))
            };

            let win_wsl_pid = 999_999u32;
            let deadline = Instant::now() + Duration::from_secs(10);
            loop {
                let wsl_procs = probe_once()?;
                let mut procs = vec![ProcessInfo {
                    pid: win_wsl_pid,
                    ppid: 1,
                    name: "wsl.exe".to_string(),
                    cmdline: Vec::new(),
                }];
                merge_wsl_processes(&mut procs, &[(initial_pane, win_wsl_pid)], &wsl_procs, None);
                if let Some(agent) = detect_agent_from_processes(&procs, win_wsl_pid)
                    && agent.kind == AgentKind::Antigravity
                {
                    break;
                }
                if Instant::now() >= deadline {
                    return Err("timed out waiting for WSL_PROBE_SCRIPT to detect agy".to_string());
                }
                std::thread::sleep(Duration::from_millis(150));
            }

            let r = app.send_action(&MuxRequest::SendKeys {
                pane_id: Some(initial_pane),
                text: "\x03".to_string(),
                broadcast: false,
            })?;
            expect_ok_or_state(r, "Ctrl+C fake agy after WSL_PROBE_SCRIPT")?;

            let deadline = Instant::now() + Duration::from_secs(10);
            loop {
                let wsl_procs = probe_once()?;
                let mut procs = vec![ProcessInfo {
                    pid: win_wsl_pid,
                    ppid: 1,
                    name: "wsl.exe".to_string(),
                    cmdline: Vec::new(),
                }];
                merge_wsl_processes(&mut procs, &[(initial_pane, win_wsl_pid)], &wsl_procs, None);
                if detect_agent_from_processes(&procs, win_wsl_pid).is_none() {
                    break;
                }
                if Instant::now() >= deadline {
                    return Err("timed out waiting for WSL_PROBE_SCRIPT to clear agy".to_string());
                }
                std::thread::sleep(Duration::from_millis(150));
            }
            wait_pane_agent(
                app,
                initial_pane,
                Duration::from_secs(5),
                |a| Ok(a.is_none()),
                "live agent removal after Case 13.6",
            )?;
            Ok(())
        })();
        results.push((
            "WSL プローブスクリプト (WSL_PROBE_SCRIPT) 実ペイン検出",
            case_wsl_probe,
        ));
    }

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
                    if text.lines().any(|l| l.trim() == "OSC8LINK")
                        && text
                            .lines()
                            .any(|l| l.trim() == "https://plain.example.com/b.") =>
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

    // セキュリティ境界: 認証前の巨大な行はすぐ切られ、長すぎる OSC は捨てても表示が続く
    println!("[e2e:{mode_label}] verifying pre-auth line limit and oversized OSC handling...");
    let case_sec = (|| -> Result<(), String> {
        let addrs: Vec<String> = std::iter::once(app.ipc_addr.clone())
            .chain(app.mux_addr.clone())
            .collect();
        for addr in addrs {
            app.rt.block_on(async {
                let mut stream = TcpStream::connect(&addr)
                    .await
                    .map_err(|e| format!("connect {addr} failed: {e}"))?;
                // 相手が途中で切るので書き込みの失敗は気にしない
                let _ = stream.write_all(&vec![b'x'; 64 * 1024]).await;
                let mut buf = [0u8; 256];
                // 認証前のタイムアウト (5 秒) より前に、長さの上限で切られる
                match tokio::time::timeout(Duration::from_secs(2), async {
                    loop {
                        match stream.read(&mut buf).await {
                            Ok(0) | Err(_) => return,
                            Ok(_) => {}
                        }
                    }
                })
                .await
                {
                    Ok(()) => Ok(()),
                    Err(_) => Err(format!("{addr} kept an oversized pre-auth line open")),
                }
            })?;
        }
        match app.send_action(&MuxRequest::ListPanes)? {
            MuxResponse::Panes { .. } => {}
            other => return Err(format!("unexpected ListPanes after junk: {other:?}")),
        }

        let r = app.send_action(&MuxRequest::SendKeys {
            pane_id: Some(initial_pane),
            text: "printf '\\033]2;%020000d\\007OSCLIMITOK\\n' 0\r".to_string(),
            broadcast: false,
        })?;
        expect_ok_or_state(r, "SendKeys oversized OSC printf")?;
        let deadline = Instant::now() + Duration::from_secs(5);
        loop {
            match app.send_action(&MuxRequest::CapturePane {
                pane_id: initial_pane,
            })? {
                MuxResponse::Captured { text, .. }
                    if text.lines().any(|l| l.trim() == "OSCLIMITOK") =>
                {
                    return Ok(());
                }
                MuxResponse::Captured { text, .. } if Instant::now() >= deadline => {
                    return Err(format!("output after oversized OSC not shown:\n{text}"));
                }
                _ if Instant::now() >= deadline => {
                    return Err("timed out waiting for output after oversized OSC".to_string());
                }
                _ => std::thread::sleep(Duration::from_millis(80)),
            }
        }
    })();
    results.push(("認証前の行の上限 & 長すぎる OSC の破棄", case_sec));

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
#[ignore = "launches real conductty-server; run via `make e2e`"]
fn e2e_mux_server_hello_reports_health_and_shutdown_exits() {
    let mut app = E2eHarness::spawn(true);
    // アプリが先にアタッチを終えてから止める（未アタッチだとアプリが server を起動し直す）
    app.try_wait_ready(Duration::from_secs(30))
        .expect("conductty did not become ready");
    let m_addr = app.mux_addr.clone().expect("mux addr");
    match send_ipc_raw(&app.rt, &m_addr, &app.token_path, &MuxRequest::Hello) {
        Ok(MuxResponse::Hello {
            protocol,
            app_version,
            session_healthy,
            pane_count,
        }) => {
            assert_eq!(protocol, MUX_PROTOCOL_VERSION);
            assert_eq!(app_version.as_deref(), Some(env!("CARGO_PKG_VERSION")));
            assert_eq!(session_healthy, Some(true));
            assert!(
                pane_count.is_some_and(|n| n >= 1),
                "pane_count: {pane_count:?}"
            );
        }
        other => panic!("unexpected Hello: {other:?}"),
    }

    match send_ipc_raw(&app.rt, &m_addr, &app.token_path, &MuxRequest::Shutdown) {
        Ok(MuxResponse::Ok { delivered_to: 1 }) => {}
        other => panic!("unexpected Shutdown response: {other:?}"),
    }
    let srv = app.mux_server_child.as_mut().expect("mux server child");
    let deadline = Instant::now() + Duration::from_secs(5);
    loop {
        if let Some(status) = srv.try_wait().expect("try_wait mux server") {
            assert!(status.success(), "conductty-server exit status: {status}");
            break;
        }
        assert!(
            Instant::now() < deadline,
            "conductty-server did not exit after Shutdown"
        );
        std::thread::sleep(Duration::from_millis(50));
    }
    assert!(
        send_ipc_raw(&app.rt, &m_addr, &app.token_path, &MuxRequest::Ping).is_err(),
        "port must be released after Shutdown"
    );
}

#[test]
#[ignore = "launches real conductty GUI window; run via `make e2e`"]
fn e2e_preview_file_ipc_accepts_md_pdf_and_rejects_html() {
    let mut app = E2eHarness::spawn(false);
    app.try_wait_ready(Duration::from_secs(30))
        .expect("conductty did not become ready");

    let md = app.temp_home.join("note.md");
    let pdf = app.temp_home.join("report.pdf");
    let html = app.temp_home.join("page.html");
    std::fs::write(&md, "# Preview\n\n- [x] ok\n").unwrap();
    std::fs::write(&pdf, b"%PDF-1.4\n%%EOF\n").unwrap();
    std::fs::write(&html, "<h1>nope</h1>").unwrap();

    match send_ipc_raw(
        &app.rt,
        &app.ipc_addr,
        &app.token_path,
        &MuxRequest::PreviewFile {
            path: md.to_string_lossy().into_owned(),
        },
    ) {
        Ok(MuxResponse::Ok { delivered_to: 1 }) => {}
        other => panic!("unexpected markdown preview response: {other:?}"),
    }

    match send_ipc_raw(
        &app.rt,
        &app.ipc_addr,
        &app.token_path,
        &MuxRequest::PreviewFile {
            path: pdf.to_string_lossy().into_owned(),
        },
    ) {
        Ok(MuxResponse::Ok { delivered_to: 1 }) => {}
        other => panic!("unexpected pdf preview response: {other:?}"),
    }

    match send_ipc_raw(
        &app.rt,
        &app.ipc_addr,
        &app.token_path,
        &MuxRequest::PreviewFile {
            path: html.to_string_lossy().into_owned(),
        },
    ) {
        Ok(MuxResponse::Error { message }) => {
            assert!(
                message.contains("unsupported"),
                "unexpected error message: {message}"
            );
        }
        other => panic!("expected error for html in phase 1, got: {other:?}"),
    }

    let status = Command::new(conductty_bin_path())
        .args(["preview", &md.to_string_lossy()])
        .env("HOME", &app.temp_home)
        .env("USERPROFILE", &app.temp_home)
        .env("CONDUCTTY_IPC_ADDR", &app.ipc_addr)
        .status()
        .expect("run conductty preview cli");
    assert!(status.success(), "conductty preview failed: {status}");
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
