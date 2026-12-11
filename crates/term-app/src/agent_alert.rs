//! AI Agent の状態遷移からベル・注意喚起・OS 通知を出すかの判定（`refresh_agent_states` の純粋な中核）。
//! 実際に音を鳴らす・通知を出すのは呼び出し側（App）で、ここは出すべきもの（[`AgentAlertEffects`]）を返すだけ

use std::collections::{HashMap, HashSet};
use std::time::{Duration, Instant};

use term_core::agent::{AgentStatus, PaneAgentState};
use term_core::config::FeaturesConfig;
use term_core::layout::PaneId;

/// OS 通知の対象になるエージェントの状態遷移
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum AgentNotice {
    Ask,
    Done,
}

/// 前回 → 今回の状態から、知らせるべき遷移を返す（Ask に入った / Running・Ask から終わった）
pub fn agent_notice(prev: Option<AgentStatus>, next: AgentStatus) -> Option<AgentNotice> {
    match (prev, next) {
        (Some(AgentStatus::Ask), AgentStatus::Ask) => None,
        (_, AgentStatus::Ask) => Some(AgentNotice::Ask),
        (
            Some(AgentStatus::Running | AgentStatus::Ask),
            AgentStatus::Done | AgentStatus::Waiting,
        ) => Some(AgentNotice::Done),
        _ => None,
    }
}

/// 同じペインの同じ種類の通知は、検出が揺れても AGENT_NOTICE_COOLDOWN の間は出さない
pub const AGENT_NOTICE_COOLDOWN: Duration = Duration::from_secs(30);

pub fn agent_notice_due(last: Option<Instant>, now: Instant) -> bool {
    last.is_none_or(|t| now.duration_since(t) >= AGENT_NOTICE_COOLDOWN)
}

/// ベル音・注意喚起・OS 通知を出す遷移を返す。構造化シグナル（OSC 7501 / agent-report）由来で、
/// 見ていないペインの、クールダウン明けの遷移だけ（プロセス・出力変化からの判定による誤発火と Ask ↔ Running の連続鳴動を防ぐ）
pub fn agent_alert(
    notice: Option<AgentNotice>,
    structured: bool,
    watching: bool,
    last: Option<Instant>,
    now: Instant,
) -> Option<AgentNotice> {
    notice.filter(|_| structured && !watching && agent_notice_due(last, now))
}

pub fn coalesce_agent_notifications(
    msgs: &[(PaneId, String, String)],
) -> Option<(Option<PaneId>, String, String)> {
    match msgs {
        [] => None,
        [(pane_id, title, body)] => Some((Some(*pane_id), title.clone(), body.clone())),
        many => {
            let first_pane = many[0].0;
            let title = format!("{} AI Agents need attention", many.len());
            let body = many
                .iter()
                .map(|(_, t, b)| format!("{t} ({b})"))
                .collect::<Vec<_>>()
                .join("\n");
            Some((Some(first_pane), title, body))
        }
    }
}

/// 隠れている・最小化中は描画（RedrawRequested）が来ないため、PTY 出力のたびにその場で判定する。
/// 描画を待つと背面にいる間の通知が落ちる
pub fn scan_agents_without_redraw(window_occluded: bool, minimized: bool) -> bool {
    window_occluded || minimized
}

/// ペインがユーザーから見えているか。ウィンドウが隠れている（occluded）かは問わない:
/// 隠れていても、見ていないペインの遷移は知らせる
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct PaneView {
    /// ウィンドウにフォーカスがあり、そのペインにフォーカスがある
    pub watching: bool,
    /// ウィンドウにフォーカスがあり、ペインが表示中のタブにある（OS 通知は要らない）
    pub in_view: bool,
}

/// 1 回の走査で知らせる遷移を集める
#[derive(Debug, Default)]
pub struct AgentAlerts {
    fired: Vec<PaneId>,
    notify_msgs: Vec<(PaneId, String, String)>,
}

/// App が実際に起こす副作用
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct AgentAlertEffects {
    /// 端末ベル（タブ等の表示）を立てるペイン
    pub bell_panes: Vec<PaneId>,
    pub bell_sound: bool,
    /// ウィンドウの注意喚起（Dock のバウンス等）
    pub request_attention: bool,
    /// OS 通知 (pane, title, body)
    pub notification: Option<(Option<PaneId>, String, String)>,
}

impl AgentAlerts {
    /// 1 ペインの判定結果を反映する: 見ていないペインの DONE バッジを付け外しし、知らせる遷移なら記録して返す
    #[allow(clippy::too_many_arguments)]
    pub fn observe(
        &mut self,
        pane_id: PaneId,
        prev: Option<AgentStatus>,
        detected: &mut PaneAgentState,
        view: PaneView,
        ws_name: &str,
        unseen_done: &mut HashSet<PaneId>,
        notified_at: &mut HashMap<(PaneId, AgentNotice), Instant>,
        now: Instant,
    ) -> Option<AgentNotice> {
        let notice = agent_notice(prev, detected.status);

        // DONE バッジは構造化シグナル（Hooks / agent-report / OSC 7501）由来の完了だけ。
        // プロセス・出力変化からの Running -> Waiting は「出力が止まった」だけで完了とは限らないので WAIT のまま
        if view.watching || matches!(detected.status, AgentStatus::Running | AgentStatus::Ask) {
            unseen_done.remove(&pane_id);
        } else if detected.structured && notice == Some(AgentNotice::Done) {
            unseen_done.insert(pane_id);
        }
        if unseen_done.contains(&pane_id) {
            detected.status = AgentStatus::Done;
        }

        if view.watching {
            // 見に来たら抑止を解き、次の Ask はすぐ知らせる
            notified_at.retain(|(pid, _), _| *pid != pane_id);
        }
        let last = notice.and_then(|k| notified_at.get(&(pane_id, k)).copied());
        let kind = agent_alert(notice, detected.structured, view.watching, last, now)?;
        notified_at.insert((pane_id, kind), now);
        self.fired.push(pane_id);
        // OS 通知は見えていないペイン（裏のタブ・ワークスペース）か、ウィンドウを見ていないときだけ
        if !view.in_view {
            let title = format!("{} - {kind:?}", detected.kind.label());
            let body = if detected.summary.is_empty() {
                ws_name.to_string()
            } else {
                format!("{ws_name}: {}", detected.summary)
            };
            self.notify_msgs.push((pane_id, title, body));
        }
        Some(kind)
    }

    pub fn effects(&self, features: &FeaturesConfig, window_focused: bool) -> AgentAlertEffects {
        let fired = !self.fired.is_empty();
        AgentAlertEffects {
            bell_panes: if features.bell {
                self.fired.clone()
            } else {
                Vec::new()
            },
            bell_sound: fired && features.bell_sound,
            request_attention: fired && !window_focused && features.bell,
            notification: if features.desktop_notifications && features.agent_desktop_notifications
            {
                coalesce_agent_notifications(&self.notify_msgs)
            } else {
                None
            },
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use term_core::agent::{OscAgentState, detect_pane_agent, snapshot_visible_lines};
    use term_core::grid::TerminalGrid;
    use term_core::proc::ProcessInfo;

    const SHELL_PID: u32 = 100;
    const PANE: PaneId = 7;

    /// App の 1 ペインぶんの走査（refresh_agent_states_inner）を、実 TerminalGrid → detect_pane_agent →
    /// AgentAlerts → AgentAlertEffects の順に通す。OS 通知・音は鳴らさず効果（記録）だけを返す
    struct AgentScanHarness {
        grid: TerminalGrid,
        procs: Vec<ProcessInfo>,
        prev: Option<PaneAgentState>,
        window_focused: bool,
        window_occluded: bool,
        /// このペインがアクティブタブのフォーカスペインか
        pane_focused: bool,
        unseen_done: HashSet<PaneId>,
        notified_at: HashMap<(PaneId, AgentNotice), Instant>,
        features: FeaturesConfig,
        now_ms: u64,
        /// scan_agents_without_redraw の結果、走査が走った回数
        scans: usize,
    }

    impl AgentScanHarness {
        fn new() -> Self {
            let mut grid = TerminalGrid::new(40, 6);
            grid.shell_pid = Some(SHELL_PID);
            let features = FeaturesConfig {
                bell: true,
                bell_sound: true,
                desktop_notifications: true,
                agent_desktop_notifications: true,
                ..FeaturesConfig::default()
            };
            Self {
                grid,
                procs: vec![proc_info(SHELL_PID, 1, "zsh")],
                prev: None,
                // 背面に隠れて、フォーカスも外れている
                window_focused: false,
                window_occluded: true,
                pane_focused: true,
                unseen_done: HashSet::new(),
                notified_at: HashMap::new(),
                features,
                now_ms: 0,
                scans: 0,
            }
        }

        /// PTY 出力を受けたときの経路: 隠れている間は描画を待たずにその場で走査する。
        /// 見えているなら RedrawRequested 側で走査されるので、ここでは同じ走査を呼ぶ
        fn pty_output(&mut self, bytes: &[u8]) -> AgentAlertEffects {
            self.grid.feed_bytes(bytes);
            self.now_ms += 100;
            if scan_agents_without_redraw(self.window_occluded, false) {
                self.scans += 1;
            }
            self.scan()
        }

        /// `conductty agent-report`（IPC）経由の報告
        fn agent_report(&mut self, status: AgentStatus, message: &str) -> AgentAlertEffects {
            self.grid.set_agent_status(Some(OscAgentState {
                status,
                message: Some(message.to_string()),
                kind_hint: Some("claude".to_string()),
            }));
            self.now_ms += 100;
            self.scan()
        }

        fn scan(&mut self) -> AgentAlertEffects {
            let snap = self.grid.snapshot();
            let (lines, hash) = snapshot_visible_lines(&snap);
            let Some(mut detected) = detect_pane_agent(
                &self.procs,
                snap.shell_pid,
                snap.agent_status.as_ref(),
                hash,
                lines.last().map(String::as_str),
                self.now_ms,
                self.prev.as_ref(),
            ) else {
                self.prev = None;
                return AgentAlertEffects::default();
            };
            let view = PaneView {
                watching: self.window_focused && self.pane_focused,
                in_view: self.window_focused,
            };
            let mut alerts = AgentAlerts::default();
            alerts.observe(
                PANE,
                self.prev.as_ref().map(|p| p.status),
                &mut detected,
                view,
                "work",
                &mut self.unseen_done,
                &mut self.notified_at,
                Instant::now(),
            );
            self.prev = Some(detected);
            alerts.effects(&self.features, self.window_focused)
        }

        fn status(&self) -> Option<(AgentStatus, bool)> {
            self.prev.as_ref().map(|p| (p.status, p.structured))
        }
    }

    fn proc_info(pid: u32, ppid: u32, name: &str) -> ProcessInfo {
        ProcessInfo {
            pid,
            ppid,
            name: name.to_string(),
            cmdline: vec![name.to_string()],
        }
    }

    fn assert_fired(fx: &AgentAlertEffects, kind: &str) {
        assert_eq!(fx.bell_panes, vec![PANE], "{fx:?}");
        assert!(fx.bell_sound, "{fx:?}");
        assert!(fx.request_attention, "{fx:?}");
        let (pane, title, _) = fx.notification.clone().expect("OS notification");
        assert_eq!(pane, Some(PANE));
        assert!(title.ends_with(kind), "{title}");
    }

    #[test]
    fn occluded_window_fires_alerts_for_osc_7501_running_to_ask_and_done() {
        let mut h = AgentScanHarness::new();
        let fx = h.pty_output(b"\x1b]7501;working;kind=claude\x07");
        assert_eq!(h.status(), Some((AgentStatus::Running, true)));
        assert_eq!(fx, AgentAlertEffects::default(), "Running では鳴らさない");

        let fx = h.pty_output(b"\x1b]7501;blocked;kind=claude;message=Allow edit?\x07");
        assert_eq!(h.status(), Some((AgentStatus::Ask, true)));
        assert_fired(&fx, "Ask");
        let (_, title, body) = fx.notification.unwrap();
        assert_eq!(title, "Claude Code - Ask");
        assert_eq!(body, "work: Allow edit?");

        h.pty_output(b"\x1b]7501;working;kind=claude\x07");
        let fx = h.pty_output(b"\x1b]7501;done;kind=claude\x07");
        assert_fired(&fx, "Done");
        assert_eq!(
            h.status(),
            Some((AgentStatus::Done, true)),
            "見ていないペインには DONE バッジ"
        );
        assert!(h.scans > 0, "隠れている間は描画を待たずに走査する");
    }

    #[test]
    fn occluded_window_fires_alerts_for_agent_report() {
        let mut h = AgentScanHarness::new();
        h.agent_report(AgentStatus::Running, "editing");
        assert_fired(&h.agent_report(AgentStatus::Ask, "approve?"), "Ask");
        // 同じ種類はクールダウン中は繰り返さない（Ask ↔ Running の揺れで鳴り続けない）
        h.agent_report(AgentStatus::Running, "editing");
        assert_eq!(
            h.agent_report(AgentStatus::Ask, "approve?"),
            AgentAlertEffects::default()
        );
        assert_fired(&h.agent_report(AgentStatus::Done, "finished"), "Done");
    }

    #[test]
    fn occluded_but_focused_on_other_tab_still_notifies_unwatched_pane() {
        let mut h = AgentScanHarness::new();
        h.window_focused = true;
        h.pane_focused = false;
        h.agent_report(AgentStatus::Running, "editing");
        let fx = h.agent_report(AgentStatus::Ask, "approve?");
        assert_eq!(fx.bell_panes, vec![PANE]);
        assert!(fx.bell_sound);
        // ウィンドウにフォーカスがあるので注意喚起・OS 通知は出さない（表示中のタブ）
        assert!(!fx.request_attention);
        assert_eq!(fx.notification, None);
    }

    #[test]
    fn process_and_output_only_transitions_never_fire() {
        let mut h = AgentScanHarness::new();
        // OSC なし・claude プロセスのみ: 出力変化で Running、止まって Waiting（structured == false）
        h.procs.push(proc_info(200, SHELL_PID, "claude"));
        let fx = h.pty_output(b"thinking...\r\n");
        assert_eq!(h.status(), Some((AgentStatus::Running, false)));
        assert_eq!(fx, AgentAlertEffects::default());

        h.now_ms += term_core::agent::AGENT_RUNNING_GRACE.as_millis() as u64 + 1;
        let fx = h.scan();
        assert_eq!(
            h.status(),
            Some((AgentStatus::Waiting, false)),
            "非構造化の Running -> Waiting は DONE に書き換えない"
        );
        assert!(h.unseen_done.is_empty(), "DONE バッジも付けない");
        assert_eq!(fx, AgentAlertEffects::default(), "音・通知は出さない");

        // 次の走査でも WAIT のまま（後から DONE に化けない）
        h.now_ms += 1000;
        h.scan();
        assert_eq!(h.status(), Some((AgentStatus::Waiting, false)));
        assert!(h.unseen_done.is_empty());
    }

    #[test]
    fn unstructured_done_transition_from_ask_or_running_is_never_badged() {
        let view = PaneView {
            watching: false,
            in_view: false,
        };
        for prev in [AgentStatus::Running, AgentStatus::Ask] {
            let mut alerts = AgentAlerts::default();
            let mut unseen = HashSet::new();
            let mut notified = HashMap::new();
            let mut st = PaneAgentState {
                kind: term_core::agent::AgentKind::ClaudeCode,
                status: AgentStatus::Waiting,
                summary: String::new(),
                last_hash: 0,
                last_changed_ms: 0,
                structured: false,
            };
            let fired = alerts.observe(
                PANE,
                Some(prev),
                &mut st,
                view,
                "ws",
                &mut unseen,
                &mut notified,
                Instant::now(),
            );
            assert_eq!(fired, None, "{prev:?}");
            assert_eq!(st.status, AgentStatus::Waiting, "{prev:?}");
            assert!(unseen.is_empty(), "{prev:?}");
        }
    }

    #[test]
    fn structured_done_on_unwatched_pane_is_badged_until_watched() {
        let mut h = AgentScanHarness::new();
        h.agent_report(AgentStatus::Running, "editing");
        h.agent_report(AgentStatus::Done, "finished");
        assert_eq!(h.status(), Some((AgentStatus::Done, true)));
        assert!(h.unseen_done.contains(&PANE));

        // 見に来たら WAIT に戻る
        h.window_focused = true;
        h.agent_report(AgentStatus::Done, "finished");
        assert_eq!(h.status(), Some((AgentStatus::Waiting, true)));
        assert!(h.unseen_done.is_empty());
    }

    #[test]
    fn watched_pane_never_fires_even_when_occluded() {
        let mut h = AgentScanHarness::new();
        h.window_focused = true;
        h.pane_focused = true;
        h.pty_output(b"\x1b]7501;working;kind=claude\x07");
        assert_eq!(
            h.pty_output(b"\x1b]7501;blocked;kind=claude\x07"),
            AgentAlertEffects::default()
        );
        h.pty_output(b"\x1b]7501;working;kind=claude\x07");
        assert_eq!(
            h.pty_output(b"\x1b]7501;done;kind=claude\x07"),
            AgentAlertEffects::default()
        );
        assert_eq!(
            h.status(),
            Some((AgentStatus::Waiting, true)),
            "見ていれば WAIT"
        );
    }

    #[test]
    fn disabled_features_suppress_each_effect() {
        let mut h = AgentScanHarness::new();
        h.features.bell = false;
        h.features.bell_sound = false;
        h.features.agent_desktop_notifications = false;
        h.agent_report(AgentStatus::Running, "editing");
        assert_eq!(
            h.agent_report(AgentStatus::Ask, "approve?"),
            AgentAlertEffects::default()
        );
    }

    #[test]
    fn coalesces_multiple_panes_into_one_notification() {
        let mut alerts = AgentAlerts::default();
        let mut unseen = HashSet::new();
        let mut notified = HashMap::new();
        let view = PaneView {
            watching: false,
            in_view: false,
        };
        for pane in [1, 2] {
            let mut st = PaneAgentState {
                kind: term_core::agent::AgentKind::Codex,
                status: AgentStatus::Ask,
                summary: String::new(),
                last_hash: 0,
                last_changed_ms: 0,
                structured: true,
            };
            alerts.observe(
                pane,
                Some(AgentStatus::Running),
                &mut st,
                view,
                "ws",
                &mut unseen,
                &mut notified,
                Instant::now(),
            );
        }
        let features = AgentScanHarness::new().features;
        let fx = alerts.effects(&features, false);
        assert_eq!(fx.bell_panes.len(), 2);
        let (pane, title, _) = fx.notification.expect("notification");
        assert_eq!(pane, Some(1));
        assert_eq!(title, "2 AI Agents need attention");
    }
}
