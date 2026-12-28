#![cfg_attr(target_os = "windows", windows_subsystem = "windows")]

use std::collections::HashMap;
use std::sync::{Arc, Mutex};
use std::thread;

use term_core::agent::{PaneAgentState, detect_pane_agent, snapshot_visible_lines};
use term_core::config::{AppConfig, ResolvedTheme, find_theme};
use term_core::grid::{GridSnapshot, TerminalGrid};
use term_core::layout::{PaneId, WorkspaceManager};
use term_core::pty::PtySession;
use term_mux::{
    AgentInfo, MAX_IPC_CONNECTIONS, MUX_PROTOCOL_VERSION, MuxRequest, MuxResponse, PaneInfo,
    SpaceInfo, SpawnKind, mux_server_addr, parse_authenticated_request, read_ipc_request_line,
    read_or_create_ipc_token, serve_ipc_connections, session::is_session_healthy,
    split_dir_for_spawn,
};
use tokio::io::{AsyncWriteExt, BufReader};
use tokio::net::TcpListener;

struct ServerPane {
    pty: PtySession,
    grid: Arc<Mutex<TerminalGrid>>,
}

struct ServerState {
    config: AppConfig,
    /// grid が OSC の色の問い合わせに答えるためのテーマ（描画はアプリ側）
    theme: ResolvedTheme,
    manager: WorkspaceManager,
    panes: HashMap<PaneId, ServerPane>,
    agent_states: HashMap<PaneId, PaneAgentState>,
    started_at: std::time::Instant,
    next_pane_id: PaneId,
    layout_seq: u64,
    notify: Arc<tokio::sync::Notify>,
}

impl ServerState {
    fn new(config: AppConfig) -> Self {
        let mut state = Self {
            theme: config.resolve_theme(),
            config,
            manager: WorkspaceManager::new(1),
            panes: HashMap::new(),
            agent_states: HashMap::new(),
            started_at: std::time::Instant::now(),
            next_pane_id: 1,
            layout_seq: 1,
            notify: Arc::new(tokio::sync::Notify::new()),
        };
        if let Some(first_id) = state.spawn_pane() {
            state.manager = WorkspaceManager::new(first_id);
        }
        state
    }

    fn spawn_pane(&mut self) -> Option<PaneId> {
        self.spawn_pane_sized(120, 36)
    }

    fn spawn_pane_sized(&mut self, cols: usize, rows: usize) -> Option<PaneId> {
        let id = self.next_pane_id;
        self.next_pane_id += 1;
        let cols = cols.clamp(10, 1000);
        let rows = rows.clamp(4, 1000);

        // Ghostty と同じく、フォーカス中のペインのカレントディレクトリ (OSC 7) で新しいペインを開く
        let cwd = self
            .panes
            .get(&self.manager.active_tab().focused_pane)
            .and_then(|p| p.grid.lock().ok()?.cwd.clone());
        let mut pty = match PtySession::spawn(
            cols as u16,
            rows as u16,
            &self.config.shell.windows_default_prog,
            cwd.as_deref().map(std::path::Path::new),
            self.config.shell.shell_integration,
            // `conductty agent-report` が報告先のペインと、このサーバーへの接続先を知るため
            &[
                ("CONDUCTTY_PANE_ID", id.to_string()),
                ("CONDUCTTY_MUX_ADDR", mux_server_addr()),
            ],
        ) {
            Ok(p) => p,
            Err(err) => {
                eprintln!("[conductty-server] PtySession::spawn failed: {err}");
                return None;
            }
        };
        let (_, dummy_rx) = std::sync::mpsc::channel();
        let rx = std::mem::replace(&mut pty.output_rx, dummy_rx);
        let mut grid = TerminalGrid::new(cols, rows);
        grid.set_theme(&self.theme);
        grid.shell_pid = pty.pid();
        let grid = Arc::new(Mutex::new(grid));
        let grid_clone = Arc::clone(&grid);
        let notify = Arc::clone(&self.notify);

        thread::spawn(move || {
            while let Ok(bytes) = rx.recv() {
                if let Ok(mut g) = grid_clone.lock() {
                    g.feed_bytes(&bytes);
                }
                notify.notify_waiters();
            }
        });

        self.panes.insert(id, ServerPane { pty, grid });
        Some(id)
    }

    fn cleanup_exited_panes(&mut self) {
        let mut exited = Vec::new();
        for (&id, pane) in &self.panes {
            if pane.pty.exit_rx.try_recv().is_ok() {
                exited.push(id);
            }
        }
        for id in exited {
            self.panes.remove(&id);
            self.agent_states.remove(&id);
            if !self.manager.close_pane(id)
                && let Some(new_id) = self.spawn_pane()
            {
                self.manager = WorkspaceManager::new(new_id);
            }
            self.layout_seq += 1;
            self.notify.notify_waiters();
        }
    }

    fn has_delta(&self, client_layout_seq: u64, pane_gens: &[(PaneId, u64)]) -> bool {
        if self.layout_seq != client_layout_seq {
            return true;
        }
        if self.panes.len() != pane_gens.len() {
            return true;
        }
        for (&id, pane) in &self.panes {
            let client_gen = pane_gens
                .iter()
                .find(|(pid, _)| *pid == id)
                .map(|(_, g)| *g);
            let Ok(g) = pane.grid.lock() else {
                continue;
            };
            if client_gen != Some(g.generation) {
                return true;
            }
        }
        false
    }

    fn collect_delta(
        &mut self,
        client_layout_seq: u64,
        pane_gens: &[(PaneId, u64)],
    ) -> MuxResponse {
        self.cleanup_exited_panes();
        let manager = if self.layout_seq != client_layout_seq {
            Some(self.manager.clone())
        } else {
            None
        };
        let mut snapshots = Vec::new();
        for (&id, pane) in &mut self.panes {
            let client_gen = pane_gens
                .iter()
                .find(|(pid, _)| *pid == id)
                .map(|(_, g)| *g);
            if let Ok(mut g) = pane.grid.lock() {
                let replies = g.take_replies();
                for reply in replies {
                    let _ = pane.pty.write_bytes(&reply);
                }
                if client_gen != Some(g.generation) {
                    snapshots.push((id, g.snapshot()));
                    // OSC 52 の大きな文字列を、この後の差分に載せ続けない（アプリは通し番号で 1 度だけ使う）
                    g.clipboard_write = None;
                }
            }
        }
        MuxResponse::Delta {
            layout_seq: self.layout_seq,
            manager,
            snapshots,
        }
    }

    fn collect_snapshots(&mut self) -> Vec<(PaneId, GridSnapshot)> {
        self.cleanup_exited_panes();
        let mut list = Vec::with_capacity(self.panes.len());
        for (&id, pane) in &mut self.panes {
            if let Ok(mut g) = pane.grid.lock() {
                let replies = g.take_replies();
                for reply in replies {
                    let _ = pane.pty.write_bytes(&reply);
                }
                list.push((id, g.snapshot()));
            }
        }
        list
    }

    fn handle_request(&mut self, req: MuxRequest) -> MuxResponse {
        self.cleanup_exited_panes();
        let mutates_layout = matches!(
            req,
            MuxRequest::SpawnPane { .. }
                | MuxRequest::SwitchWorkspace { .. }
                | MuxRequest::SwitchTab { .. }
                | MuxRequest::FocusPane { .. }
                | MuxRequest::RenameWorkspace { .. }
                | MuxRequest::RenameTab { .. }
                | MuxRequest::RenamePane { .. }
                | MuxRequest::CloseWorkspace { .. }
                | MuxRequest::CloseTab { .. }
                | MuxRequest::ClosePane { .. }
                | MuxRequest::ResizeSplit { .. }
                | MuxRequest::ToggleZoom
        );
        let is_mutating = !matches!(
            req,
            MuxRequest::Ping
                | MuxRequest::Hello
                | MuxRequest::Shutdown
                | MuxRequest::ListPanes
                | MuxRequest::ListSpaces
                | MuxRequest::ListAgents
                | MuxRequest::CapturePane { .. }
                | MuxRequest::Attach
                | MuxRequest::PollSnapshots
                | MuxRequest::PollUpdates { .. }
        );
        let resp = match req {
            MuxRequest::Ping => MuxResponse::Pong,
            MuxRequest::Hello => MuxResponse::Hello {
                protocol: MUX_PROTOCOL_VERSION,
                app_version: Some(env!("CARGO_PKG_VERSION").to_string()),
                session_healthy: Some(is_session_healthy()),
                pane_count: Some(self.panes.len()),
            },
            // 実際の終了は接続ループが応答を書き終えてから行う
            MuxRequest::Shutdown => MuxResponse::Ok { delivered_to: 1 },
            MuxRequest::ListPanes => {
                let focused = self.manager.active_tab().focused_pane;
                let mut panes = Vec::new();
                for ws in &self.manager.workspaces {
                    for (t_idx, tab) in ws.tabs.iter().enumerate() {
                        for pid in tab.all_panes() {
                            panes.push(PaneInfo {
                                pane_id: pid,
                                workspace: ws.name.clone(),
                                tab_index: t_idx + 1,
                                focused: pid == focused,
                                name: self.manager.pane_name(pid).map(str::to_string),
                            });
                        }
                    }
                }
                MuxResponse::Panes { panes }
            }
            MuxRequest::ListSpaces => {
                let active_ws = self.manager.active_workspace;
                let spaces = self
                    .manager
                    .workspaces
                    .iter()
                    .enumerate()
                    .map(|(index, ws)| SpaceInfo {
                        index,
                        name: ws.name.clone(),
                        tabs: ws.tabs.len(),
                        panes: ws.pane_count(),
                        active: index == active_ws,
                    })
                    .collect();
                MuxResponse::Spaces { spaces }
            }
            MuxRequest::ListAgents => {
                let now_ms = self.started_at.elapsed().as_millis() as u64;
                let mut next_states = HashMap::new();
                let mut agents = Vec::new();
                // 全ペイン共通で 1 回だけプロセスツリーを取る
                let pane_roots: Vec<(PaneId, u32)> = self
                    .panes
                    .iter()
                    .filter_map(|(&id, p)| p.pty.pid().map(|pid| (id, pid)))
                    .collect();
                let inst = mux_server_addr();
                let procs =
                    term_core::proc::scan_pane_descendants(&pane_roots, Some(inst.as_str()));
                for ws in &self.manager.workspaces {
                    for (t_idx, tab) in ws.tabs.iter().enumerate() {
                        for pid in tab.all_panes() {
                            let Some(pane) = self.panes.get(&pid) else {
                                continue;
                            };
                            let Ok(g) = pane.grid.lock() else {
                                continue;
                            };
                            let snap = g.snapshot();
                            let (lines, hash) = snapshot_visible_lines(&snap);
                            let prev = self.agent_states.get(&pid);
                            if let Some(st) = detect_pane_agent(
                                &procs,
                                snap.shell_pid,
                                snap.agent_status.as_ref(),
                                hash,
                                lines.last().map(String::as_str),
                                now_ms,
                                prev,
                            ) {
                                agents.push(AgentInfo {
                                    pane_id: pid,
                                    workspace: ws.name.clone(),
                                    tab_index: t_idx + 1,
                                    kind: st.kind.label().to_string(),
                                    status: st.status.badge().to_string(),
                                    summary: st.summary.clone(),
                                });
                                next_states.insert(pid, st);
                            }
                        }
                    }
                }
                self.agent_states = next_states;
                MuxResponse::Agents { agents }
            }
            MuxRequest::CapturePane { pane_id } => {
                if let Some(pane) = self.panes.get(&pane_id)
                    && let Ok(g) = pane.grid.lock()
                {
                    let (lines, _) = snapshot_visible_lines(&g.snapshot());
                    return MuxResponse::Captured {
                        pane_id,
                        text: lines.join("\n"),
                    };
                }
                MuxResponse::Error {
                    message: format!("pane {pane_id} not found"),
                }
            }
            MuxRequest::SendKeys {
                pane_id,
                text,
                broadcast,
            } => {
                let mut delivered = 0;
                if broadcast {
                    for pane in self.panes.values_mut() {
                        if pane.pty.write_bytes(text.as_bytes()).is_ok() {
                            delivered += 1;
                            if let Ok(mut g) = pane.grid.lock() {
                                g.on_pty_input(text.as_bytes());
                            }
                        }
                    }
                } else {
                    let target = pane_id.unwrap_or_else(|| self.manager.active_tab().focused_pane);
                    if let Some(pane) = self.panes.get_mut(&target) {
                        if pane.pty.write_bytes(text.as_bytes()).is_ok() {
                            delivered = 1;
                            if let Ok(mut g) = pane.grid.lock() {
                                g.on_pty_input(text.as_bytes());
                            }
                        }
                    } else {
                        return MuxResponse::Error {
                            message: format!("pane {target} not found"),
                        };
                    }
                }
                MuxResponse::Ok {
                    delivered_to: delivered,
                }
            }
            MuxRequest::Attach | MuxRequest::PollSnapshots => MuxResponse::State {
                manager: self.manager.clone(),
                snapshots: self.collect_snapshots(),
            },
            MuxRequest::PollUpdates {
                layout_seq,
                pane_gens,
            } => self.collect_delta(layout_seq, &pane_gens),
            MuxRequest::WriteBytes { pane_id, bytes } => {
                if let Some(pane) = self.panes.get_mut(&pane_id) {
                    if let Ok(mut g) = pane.grid.lock() {
                        g.on_pty_input(&bytes);
                    }
                    let _ = pane.pty.write_bytes(&bytes);
                    MuxResponse::Ok { delivered_to: 1 }
                } else {
                    MuxResponse::Error {
                        message: format!("pane {pane_id} not found"),
                    }
                }
            }
            MuxRequest::ResizePane {
                pane_id,
                cols,
                rows,
            } => {
                let cols = cols.clamp(1, 1000);
                let rows = rows.clamp(1, 1000);
                if let Some(pane) = self.panes.get_mut(&pane_id) {
                    if let Ok(mut g) = pane.grid.lock() {
                        g.resize(cols, rows);
                    }
                    let _ = pane.pty.resize(cols as u16, rows as u16);
                }
                MuxResponse::State {
                    manager: self.manager.clone(),
                    snapshots: self.collect_snapshots(),
                }
            }
            MuxRequest::ScrollPane { pane_id, delta } => {
                if let Some(pane) = self.panes.get(&pane_id) {
                    if let Ok(mut g) = pane.grid.lock() {
                        // unsigned_abs: isize::MIN の符号反転でオーバーフローさせない
                        if delta > 0 {
                            g.scroll_up(delta.unsigned_abs());
                        } else if delta < 0 {
                            g.scroll_down(delta.unsigned_abs());
                        }
                    }
                    MuxResponse::State {
                        manager: self.manager.clone(),
                        snapshots: self.collect_snapshots(),
                    }
                } else {
                    MuxResponse::Error {
                        message: format!("pane {pane_id} not found"),
                    }
                }
            }
            MuxRequest::JumpToPrompt { pane_id, delta } => {
                if let Some(pane) = self.panes.get(&pane_id) {
                    if let Ok(mut g) = pane.grid.lock() {
                        g.jump_to_prompt(delta);
                    }
                    MuxResponse::State {
                        manager: self.manager.clone(),
                        snapshots: self.collect_snapshots(),
                    }
                } else {
                    MuxResponse::Error {
                        message: format!("pane {pane_id} not found"),
                    }
                }
            }
            MuxRequest::ResetScroll { pane_id } => {
                if let Some(pane) = self.panes.get(&pane_id) {
                    if let Ok(mut g) = pane.grid.lock() {
                        g.reset_scroll();
                    }
                    MuxResponse::Ok { delivered_to: 1 }
                } else {
                    MuxResponse::Error {
                        message: format!("pane {pane_id} not found"),
                    }
                }
            }
            MuxRequest::SpawnPane { kind } => {
                let focused_id = self.manager.active_tab().focused_pane;
                let (base_cols, base_rows) = self
                    .panes
                    .get(&focused_id)
                    .and_then(|p| p.grid.lock().ok().map(|g| (g.cols, g.rows)))
                    .unwrap_or((120, 36));
                let (new_cols, new_rows) = match kind {
                    SpawnKind::SplitRight => ((base_cols / 2).max(10), base_rows),
                    SpawnKind::SplitDown => (base_cols, (base_rows / 2).max(4)),
                    SpawnKind::NewTab | SpawnKind::NewWorkspace => (base_cols, base_rows),
                };
                if let Some(new_id) = self.spawn_pane_sized(new_cols, new_rows) {
                    match kind {
                        SpawnKind::SplitRight | SpawnKind::SplitDown => {
                            if let Some(dir) = split_dir_for_spawn(kind) {
                                self.manager.active_tab_mut().split_focused(new_id, dir);
                                if let Some(old_pane) = self.panes.get_mut(&focused_id) {
                                    if let Ok(mut g) = old_pane.grid.lock() {
                                        g.resize(new_cols, new_rows);
                                    }
                                    let _ = old_pane.pty.resize(new_cols as u16, new_rows as u16);
                                }
                            }
                        }
                        SpawnKind::NewTab => {
                            self.manager.add_tab(new_id);
                        }
                        SpawnKind::NewWorkspace => {
                            let num = self.manager.workspaces.len();
                            self.manager.add_workspace(format!("Dev {num}"), new_id);
                        }
                    }
                }
                MuxResponse::State {
                    manager: self.manager.clone(),
                    snapshots: self.collect_snapshots(),
                }
            }
            MuxRequest::SwitchWorkspace { idx } => {
                self.manager.switch_workspace(idx);
                MuxResponse::State {
                    manager: self.manager.clone(),
                    snapshots: self.collect_snapshots(),
                }
            }
            MuxRequest::SwitchTab { idx } => {
                self.manager.switch_tab(idx);
                MuxResponse::State {
                    manager: self.manager.clone(),
                    snapshots: self.collect_snapshots(),
                }
            }
            MuxRequest::FocusPane { pane_id } => {
                if !self.panes.contains_key(&pane_id) {
                    return MuxResponse::Error {
                        message: format!("pane {pane_id} not found"),
                    };
                }
                for (ws_idx, ws) in self.manager.workspaces.iter().enumerate() {
                    for (tab_idx, tab) in ws.tabs.iter().enumerate() {
                        if tab.all_panes().contains(&pane_id) {
                            self.manager.switch_workspace(ws_idx);
                            self.manager.switch_tab(tab_idx);
                            self.manager.active_tab_mut().focused_pane = pane_id;
                            return MuxResponse::State {
                                manager: self.manager.clone(),
                                snapshots: self.collect_snapshots(),
                            };
                        }
                    }
                }
                self.manager.active_tab_mut().focused_pane = pane_id;
                MuxResponse::State {
                    manager: self.manager.clone(),
                    snapshots: self.collect_snapshots(),
                }
            }
            MuxRequest::RenameWorkspace { idx, name } => {
                self.manager.rename_workspace(idx, name);
                MuxResponse::State {
                    manager: self.manager.clone(),
                    snapshots: self.collect_snapshots(),
                }
            }
            MuxRequest::RenameTab {
                ws_idx,
                tab_idx,
                name,
            } => {
                self.manager.rename_tab(ws_idx, tab_idx, name);
                MuxResponse::State {
                    manager: self.manager.clone(),
                    snapshots: self.collect_snapshots(),
                }
            }
            MuxRequest::RenamePane { pane_id, name } => {
                self.manager.rename_pane(pane_id, name);
                MuxResponse::State {
                    manager: self.manager.clone(),
                    snapshots: self.collect_snapshots(),
                }
            }
            MuxRequest::CloseWorkspace { idx } => {
                if idx == 0 {
                    return MuxResponse::Error {
                        message: "cannot close Master Space".to_string(),
                    };
                }
                let closed = self.manager.close_workspace(idx);
                for pid in closed {
                    self.panes.remove(&pid);
                    self.agent_states.remove(&pid);
                }
                MuxResponse::State {
                    manager: self.manager.clone(),
                    snapshots: self.collect_snapshots(),
                }
            }
            MuxRequest::CloseTab { idx } => {
                if self.manager.active_workspace().tabs.len() <= 1
                    && self.manager.workspaces.len() <= 1
                {
                    return MuxResponse::Error {
                        message: "cannot close last tab".to_string(),
                    };
                }
                let (closed, keep_running) = self.manager.close_tab(idx);
                if !keep_running {
                    return MuxResponse::Error {
                        message: "cannot close last tab".to_string(),
                    };
                }
                for pid in closed {
                    self.panes.remove(&pid);
                    self.agent_states.remove(&pid);
                }
                MuxResponse::State {
                    manager: self.manager.clone(),
                    snapshots: self.collect_snapshots(),
                }
            }
            MuxRequest::ClosePane { pane_id } => {
                if !self.panes.contains_key(&pane_id) {
                    return MuxResponse::Error {
                        message: format!("pane {pane_id} not found"),
                    };
                }
                if self.panes.len() <= 1 {
                    return MuxResponse::Error {
                        message: "cannot close the last pane".to_string(),
                    };
                }
                self.panes.remove(&pane_id);
                self.agent_states.remove(&pane_id);
                self.manager.close_pane(pane_id);
                MuxResponse::State {
                    manager: self.manager.clone(),
                    snapshots: self.collect_snapshots(),
                }
            }
            MuxRequest::ResizeSplit { dir } => {
                self.manager.active_tab_mut().resize_focused(dir, 0.05);
                MuxResponse::State {
                    manager: self.manager.clone(),
                    snapshots: self.collect_snapshots(),
                }
            }
            MuxRequest::ToggleZoom => {
                self.manager.active_tab_mut().toggle_zoom();
                MuxResponse::State {
                    manager: self.manager.clone(),
                    snapshots: self.collect_snapshots(),
                }
            }
            MuxRequest::AgentReport { pane_id, state } => {
                let Some(pane) = self.panes.get(&pane_id) else {
                    return MuxResponse::Error {
                        message: format!("pane {pane_id} not found"),
                    };
                };
                if let Ok(mut g) = pane.grid.lock() {
                    g.set_agent_status(state);
                }
                MuxResponse::Ok { delivered_to: 1 }
            }
            MuxRequest::SetTheme { theme } => {
                let Some((name, _)) = find_theme(&theme) else {
                    return MuxResponse::Error {
                        message: format!("unknown theme: {theme}"),
                    };
                };
                // アプリと同じく [theme] の上書きも効かせるため、設定を読み直してから決める
                self.config = AppConfig::load();
                self.config.appearance.theme = name;
                self.theme = self.config.resolve_theme();
                for pane in self.panes.values() {
                    if let Ok(mut g) = pane.grid.lock() {
                        g.set_theme(&self.theme);
                    }
                }
                MuxResponse::Ok {
                    delivered_to: self.panes.len(),
                }
            }
            MuxRequest::PreviewFile { .. } => MuxResponse::Error {
                message: "file preview is handled by the conductty GUI".to_string(),
            },
        };
        if mutates_layout {
            self.layout_seq += 1;
        }
        if is_mutating {
            self.notify.notify_waiters();
        }
        resp
    }
}

#[tokio::main]
async fn main() {
    let config = AppConfig::load();
    let ipc_token = Arc::new(read_or_create_ipc_token().expect("failed to init IPC token"));
    let state = Arc::new(Mutex::new(ServerState::new(config)));
    let mux_addr = mux_server_addr();
    let listener = TcpListener::bind(&mux_addr)
        .await
        .expect("failed to bind conductty-server");

    eprintln!("[conductty-server] listening on {mux_addr}");

    serve_ipc_connections(listener, MAX_IPC_CONNECTIONS, "[conductty-server]", |stream| {
        let state = Arc::clone(&state);
        let ipc_token = Arc::clone(&ipc_token);
        async move {
            let (reader, mut writer) = stream.into_split();
            let mut buf_reader = BufReader::new(reader);
            let mut first = true;
            let mut shutdown = false;
            loop {
                let read_res = read_ipc_request_line(&mut buf_reader, &ipc_token, first).await;
                first = false;
                let line = match read_res {
                    Ok(Some(line)) => line,
                    Ok(None) => break,
                    Err(e) => {
                        if let Ok(mut json) =
                            serde_json::to_string(&MuxResponse::Error { message: e })
                        {
                            json.push('\n');
                            let _ = writer.write_all(json.as_bytes()).await;
                        }
                        break;
                    }
                };
                let (resp, should_close) = match parse_authenticated_request(&line, &ipc_token) {
                    Ok(MuxRequest::PollUpdates {
                        layout_seq,
                        pane_gens,
                    }) => {
                        let notify = state
                            .lock()
                            .map(|g| Arc::clone(&g.notify))
                            .unwrap_or_else(|_| Arc::new(tokio::sync::Notify::new()));
                        let notified = notify.notified();
                        tokio::pin!(notified);
                        let should_wait = if let Ok(mut guard) = state.lock() {
                            guard.cleanup_exited_panes();
                            // ロックを解放する前に waiter を登録し、直後の notify_waiters() を取りこぼさない
                            notified.as_mut().enable();
                            !guard.has_delta(layout_seq, &pane_gens)
                        } else {
                            false
                        };
                        if should_wait {
                            tokio::select! {
                                _ = &mut notified => {}
                                _ = tokio::time::sleep(std::time::Duration::from_millis(500)) => {}
                            }
                        }
                        let r = if let Ok(mut guard) = state.lock() {
                            guard.collect_delta(layout_seq, &pane_gens)
                        } else {
                            MuxResponse::Error {
                                message: "server state poisoned".to_string(),
                            }
                        };
                        (r, false)
                    }
                    Ok(req) => {
                        shutdown = matches!(req, MuxRequest::Shutdown);
                        let r = if let Ok(mut guard) = state.lock() {
                            guard.handle_request(req)
                        } else {
                            MuxResponse::Error {
                                message: "server state poisoned".to_string(),
                            }
                        };
                        (r, false)
                    }
                    Err(e) => (MuxResponse::Error { message: e }, true),
                };
                if let Ok(mut json) = serde_json::to_string(&resp) {
                    json.push('\n');
                    if writer.write_all(json.as_bytes()).await.is_err() {
                        break;
                    }
                }
                if shutdown {
                    let _ = writer.flush().await;
                    eprintln!("[conductty-server] shutdown requested; exiting");
                    std::process::exit(0);
                }
                if should_close {
                    break;
                }
            }
        }
    })
    .await;
}
