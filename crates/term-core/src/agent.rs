use std::time::Duration;

use crate::grid::GridSnapshot;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum AgentKind {
    Antigravity,
    ClaudeCode,
    Codex,
    GeminiCli,
    Aider,
    Copilot,
    OpenCode,
    Unknown,
}

impl AgentKind {
    pub fn label(self) -> &'static str {
        match self {
            Self::Antigravity => "Antigravity",
            Self::ClaudeCode => "Claude Code",
            Self::Codex => "Codex",
            Self::GeminiCli => "Gemini CLI",
            Self::Aider => "Aider",
            Self::Copilot => "Copilot",
            Self::OpenCode => "OpenCode",
            Self::Unknown => "AI Agent",
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum AgentStatus {
    Ask,
    Running,
    Waiting,
    Done,
}

impl AgentStatus {
    pub fn badge(self) -> &'static str {
        match self {
            Self::Ask => "ASK",
            Self::Running => "RUN",
            Self::Waiting => "WAIT",
            Self::Done => "DONE",
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PaneAgentState {
    pub kind: AgentKind,
    pub status: AgentStatus,
    pub summary: String,
    pub last_hash: u64,
    pub last_changed_ms: u64,
}

pub const AGENT_RUNNING_GRACE: Duration = Duration::from_millis(2500);

/// `GridSnapshot` から空行を除いたトリム済み行一覧と FNV-1a 64bit ハッシュを取り出す。
pub fn snapshot_visible_lines(snap: &GridSnapshot) -> (Vec<String>, u64) {
    let mut lines = Vec::new();
    let mut hash: u64 = 0xcbf29ce484222325;
    for row in 0..snap.rows {
        let start = row * snap.cols;
        let end = (start + snap.cols).min(snap.cells.len());
        if start >= end {
            continue;
        }
        let mut s = String::with_capacity(snap.cols);
        for cell in &snap.cells[start..end] {
            if let Some(g) = snap.cell_grapheme(cell) {
                s.push_str(g);
            } else {
                let ch = if cell.ch == '\0' { ' ' } else { cell.ch };
                s.push(ch);
            }
        }
        let trimmed = s.trim_end();
        if !trimmed.is_empty() {
            for b in trimmed.as_bytes() {
                hash ^= u64::from(*b);
                hash = hash.wrapping_mul(0x100000001b3);
            }
            hash ^= 0x0a;
            hash = hash.wrapping_mul(0x100000001b3);
            lines.push(trimmed.trim_start().to_string());
        }
    }
    (lines, hash)
}

fn detect_explicit_agent_kind(lines: &[String]) -> Option<AgentKind> {
    let joined = lines.join("\n").to_lowercase();
    if joined.contains("antigravity") {
        return Some(AgentKind::Antigravity);
    }
    if joined.contains("openai codex")
        || joined.contains("codex>")
        || joined.contains("codex cli")
        || joined.contains("codex v")
        || joined.contains("codex (")
    {
        return Some(AgentKind::Codex);
    }
    if joined.contains("gemini cli")
        || joined.contains("gemini>")
        || joined.contains("type your message or @path/to/file")
    {
        return Some(AgentKind::GeminiCli);
    }
    if joined.contains("opencode>") || joined.contains("opencode cli") {
        return Some(AgentKind::OpenCode);
    }
    if joined.contains("aider>") || joined.contains("aider v") {
        return Some(AgentKind::Aider);
    }
    if joined.contains("github copilot") || joined.contains("copilot>") {
        return Some(AgentKind::Copilot);
    }
    if joined.contains("claude code") {
        return Some(AgentKind::ClaudeCode);
    }
    None
}

fn detect_ui_hint_agent_kind(lines: &[String]) -> Option<AgentKind> {
    let joined = lines.join("\n").to_lowercase();
    if joined.contains("context left")
        || joined.contains("tab to queue")
        || joined.contains("reasoning effort")
    {
        return Some(AgentKind::Codex);
    }
    if joined.contains("bypass permissions")
        || joined.contains("accept edits on")
        || joined.contains("plan mode on")
        || joined.contains("shift+tab to cycle")
    {
        return Some(AgentKind::ClaudeCode);
    }
    None
}

fn detect_agent_kind_from_title(title: &str) -> Option<AgentKind> {
    let lower = title.trim().to_lowercase();
    if lower.is_empty() {
        return None;
    }
    let first_cmd = lower
        .split_whitespace()
        .next()
        .and_then(|tok| tok.rsplit(['/', '\\']).next())
        .unwrap_or("");

    if first_cmd == "agy" || first_cmd == "antigravity" || lower.contains("antigravity") {
        return Some(AgentKind::Antigravity);
    }
    if first_cmd == "codex" || lower.contains("openai codex") {
        return Some(AgentKind::Codex);
    }
    if first_cmd == "gemini" || lower.contains("gemini cli") {
        return Some(AgentKind::GeminiCli);
    }
    if first_cmd == "opencode" || lower.contains("opencode cli") {
        return Some(AgentKind::OpenCode);
    }
    if first_cmd == "aider" {
        return Some(AgentKind::Aider);
    }
    if first_cmd == "copilot" || lower.contains("github copilot") {
        return Some(AgentKind::Copilot);
    }
    if first_cmd == "claude" || first_cmd == "claude-code" || lower.contains("claude code") {
        return Some(AgentKind::ClaudeCode);
    }
    None
}

fn detect_fallback_agent_kind(lines: &[String]) -> Option<AgentKind> {
    let joined = lines.join("\n").to_lowercase();
    if joined.contains("allow for this session")
        || joined.contains("? for shortcuts")
        || joined.contains("esc to interrupt")
        || joined.contains("ctrl+c to interrupt")
        || joined.contains("ctrl+c to cancel")
        || joined.contains("shift+tab to cycle")
    {
        return Some(AgentKind::Unknown);
    }
    None
}

fn contains_spinner(text: &str) -> bool {
    text.chars().any(|c| {
        matches!(
            c,
            '⠋' | '⠙'
                | '⠹'
                | '⠸'
                | '⠼'
                | '⠴'
                | '⠦'
                | '⠧'
                | '⠇'
                | '⠏'
                | '⣾'
                | '⣽'
                | '⣻'
                | '⢿'
                | '⡿'
                | '⣟'
                | '⣯'
                | '⣷'
                | '◐'
                | '◓'
                | '◑'
                | '◒'
        )
    })
}

fn is_ask_line(lower: &str) -> bool {
    lower.contains("[y/n]")
        || lower.contains("(y/n)")
        || lower.contains("[y/n/a]")
        || lower.contains("allow once")
        || lower.contains("allow for this session")
        || lower.contains("allow this tool")
        || lower.contains("do you want to proceed")
        || lower.contains("press enter to continue")
        || lower.contains("enter to confirm")
        || lower.contains("enter to select")
        || lower.contains("space to select")
        || lower.contains("esc to cancel")
        || lower.contains("select an option")
        || lower.contains("waiting for your")
        || lower.contains("yes, allow")
        || lower.contains("yes, proceed")
        || lower.contains("yes, and don't ask")
        || lower.contains("type your own")
        || lower.contains("confirmation required")
}

fn is_running_line(raw: &str, lower: &str) -> bool {
    contains_spinner(raw)
        || lower.contains("esc to interrupt")
        || lower.contains("ctrl+c to cancel")
        || lower.contains("ctrl+c to interrupt")
        || lower.contains("thinking...")
        || lower.contains("thinking…")
        || lower.contains("working...")
        || lower.contains("working…")
}

fn is_done_line(lower: &str) -> bool {
    lower.contains("task completed")
        || lower.contains("completed successfully")
        || lower.contains("all done")
}

fn contains_tui_box_char(line: &str) -> bool {
    line.chars().any(|c| {
        matches!(
            c,
            '│' | '┃' | '─' | '━' | '╭' | '╮' | '╰' | '╯' | '┌' | '┐' | '└' | '┘'
        )
    })
}

fn is_shell_prompt(line: &str) -> bool {
    let t = line.trim();
    if t.is_empty() || is_agent_prompt(t) || contains_tui_box_char(t) {
        return false;
    }
    // `50%` や `100%` などのパーセンテージ表記を zsh プロンプトの `%` と誤認しない
    if let Some(before) = t.strip_suffix('%') {
        if before.chars().last().is_some_and(|c| c.is_ascii_digit()) {
            return false;
        }
        return before.is_empty() || before.ends_with(' ');
    }
    if let Some(before) = t.strip_suffix('$') {
        return before.is_empty() || before.ends_with(' ') || before.ends_with(':');
    }
    if let Some(before) = t.strip_suffix('#') {
        return before.is_empty() || before.ends_with(' ');
    }
    // Starship 等のプロンプト (`~/work $`, `at 10:08:11 AM ❯`, `user@host ❯ cmd`)
    if let Some(idx) = t.find(" ❯") {
        let prefix = &t[..idx];
        return !prefix.is_empty() && (t.ends_with('❯') || t[idx..].starts_with(" ❯ "));
    }
    false
}

fn is_agent_prompt(line: &str) -> bool {
    let t = line.trim();
    let stripped = t.trim_start_matches(['│', '┃', ' ']);
    stripped == ">"
        || stripped == "❯"
        || stripped == "›"
        || stripped.starts_with("> ")
        || stripped.starts_with("❯ ")
        || stripped.starts_with("› ")
        || stripped.starts_with("codex>")
        || stripped.starts_with("aider>")
        || stripped.starts_with("gemini>")
}

fn truncate_summary(s: &str, max_chars: usize) -> String {
    let trimmed = s.trim();
    if trimmed.chars().count() <= max_chars {
        return trimmed.to_string();
    }
    let mut out: String = trimmed.chars().take(max_chars.saturating_sub(1)).collect();
    out.push('…');
    out
}

fn has_active_agent_ui(lines: &[String]) -> bool {
    let tail_start = lines.len().saturating_sub(12);
    lines[tail_start..].iter().any(|line| {
        let lower = line.to_lowercase();
        is_ask_line(&lower)
            || is_running_line(line, &lower)
            || is_agent_prompt(line)
            || lower.contains("? for shortcuts")
            || lower.contains("shift+tab to cycle")
            || lower.contains("tab to queue")
            || lower.contains("context left")
            || lower.contains("accept edits on")
            || lower.contains("bypass permissions")
            || lower.contains("plan mode on")
    })
}

/// ペインの表示行から、現在稼働中の AI Agent 種別とステータス（Ask / Running / Waiting / Done）を判定する。
/// Agent が起動していない、または `/quit` 等でシェルプロンプトへ戻った場合は `None` を返す。
pub fn detect_pane_agent(
    lines: &[String],
    title: Option<&str>,
    text_hash: u64,
    now_ms: u64,
    prev: Option<&PaneAgentState>,
) -> Option<PaneAgentState> {
    if lines.is_empty() {
        return None;
    }

    // 末尾がシェルプロンプトに戻っている（または直近で /quit / /exit 実行済み）なら停止扱いとして非表示にする。
    // ただし直前までエージェントが稼働中で、末尾周辺にまだ TUI 要素が残っている場合は誤判定を防ぐ。
    let tail_start = lines.len().saturating_sub(6);
    let tail = &lines[tail_start..];
    if let Some(last) = tail.last() {
        let lower_last = last.to_lowercase();
        let explicit_exit = tail
            .iter()
            .rev()
            .take(3)
            .any(|l| matches!(l.trim(), "/quit" | "/exit"))
            || lower_last.contains("goodbye");
        let returned_to_shell = is_shell_prompt(last)
            && !has_active_agent_ui(tail)
            && !tail.iter().any(|l| contains_tui_box_char(l));
        if explicit_exit || returned_to_shell {
            return None;
        }
    }

    // 最後のシェルプロンプト行より後の範囲だけを見て過去の出力による誤検知を防ぐ。
    // すでにエージェント稼働中 (prev.is_some()) の場合は、出力内の `$` 等で途中分断されないよう全体を維持する。
    let active_start = if prev.is_some() {
        0
    } else {
        lines
            .iter()
            .rposition(|l| is_shell_prompt(l))
            .map(|i| i + 1)
            .unwrap_or(0)
    };
    let active_lines = &lines[active_start..];
    if active_lines.is_empty() {
        return None;
    }

    let active_ui = has_active_agent_ui(active_lines);
    let kind = detect_explicit_agent_kind(active_lines)
        .or_else(|| {
            if active_ui {
                title.and_then(detect_agent_kind_from_title)
            } else {
                None
            }
        })
        .or_else(|| prev.map(|p| p.kind))
        .or_else(|| detect_ui_hint_agent_kind(active_lines))
        .or_else(|| detect_fallback_agent_kind(active_lines))?;

    let last_changed_ms = match prev {
        Some(p) if p.kind == kind && p.last_hash == text_hash => p.last_changed_ms,
        _ => now_ms,
    };

    let active_tail_start = active_lines.len().saturating_sub(12);
    let active_tail = &active_lines[active_tail_start..];

    let mut status = None;
    let mut summary_line: Option<&str> = None;

    // 下から順に走査し、より新しい（下にある）Running と Ask のうち先に見つかった方を優先する
    // （過去の確認プロンプトが上に残っていても、下でタスク実行中なら Running にする）
    for line in active_tail.iter().rev() {
        let lower = line.to_lowercase();
        if is_running_line(line, &lower) {
            status = Some(AgentStatus::Running);
            summary_line = Some(line.as_str());
            break;
        }
        if !is_agent_prompt(line) && is_ask_line(&lower) {
            status = Some(AgentStatus::Ask);
            summary_line = Some(line.as_str());
            break;
        }
    }

    if status.is_none()
        && let Some(last) = active_tail.last()
    {
        let lower = last.to_lowercase();
        if is_done_line(&lower) {
            status = Some(AgentStatus::Done);
        } else if is_agent_prompt(last) {
            status = Some(AgentStatus::Waiting);
        }
    }

    if status.is_none() {
        let recently_active = prev.is_some_and(|p| {
            p.kind == kind
                && (text_hash != p.last_hash
                    || now_ms.saturating_sub(last_changed_ms)
                        < AGENT_RUNNING_GRACE.as_millis() as u64)
        });
        status = Some(if recently_active {
            AgentStatus::Running
        } else {
            AgentStatus::Waiting
        });
    }

    let summary = summary_line
        .or_else(|| active_tail.last().map(String::as_str))
        .map(|s| truncate_summary(s, 44))
        .unwrap_or_default();

    Some(PaneAgentState {
        kind,
        status: status.unwrap_or(AgentStatus::Waiting),
        summary,
        last_hash: text_hash,
        last_changed_ms,
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn plain_shell_mentioning_agent_words_is_ignored() {
        let lines = vec![
            "~/work/claude-demo $ ls".to_string(),
            "gemini.md  codex.txt".to_string(),
            "~/work/claude-demo $".to_string(),
        ];
        assert_eq!(detect_pane_agent(&lines, None, 10, 1000, None), None);
    }

    #[test]
    fn detects_claude_ask_status_with_priority() {
        let lines = vec![
            "Claude Code v1.0".to_string(),
            "Allow once? [y/n]".to_string(),
        ];
        let state = detect_pane_agent(&lines, None, 100, 1000, None).unwrap();
        assert_eq!(state.kind, AgentKind::ClaudeCode);
        assert_eq!(state.status, AgentStatus::Ask);
        assert_eq!(state.summary, "Allow once? [y/n]");
    }

    #[test]
    fn removes_agent_when_stopped_and_returned_to_shell() {
        let running_lines = vec![
            "OpenAI Codex".to_string(),
            "⠋ Thinking about layout...".to_string(),
        ];
        let running = detect_pane_agent(&running_lines, None, 200, 1000, None).unwrap();
        assert_eq!(running.kind, AgentKind::Codex);
        assert_eq!(running.status, AgentStatus::Running);

        // /quit 等でシェルプロンプトへ戻ったら None になりリストから消える
        let exited_lines = vec![
            "OpenAI Codex".to_string(),
            "/quit".to_string(),
            "~/work $".to_string(),
        ];
        assert_eq!(
            detect_pane_agent(&exited_lines, None, 201, 5000, Some(&running)),
            None
        );
    }

    #[test]
    fn detects_gemini_waiting_prompt() {
        let lines = vec!["Gemini CLI".to_string(), "> ".to_string()];
        let state = detect_pane_agent(&lines, None, 300, 1000, None).unwrap();
        assert_eq!(state.kind, AgentKind::GeminiCli);
        assert_eq!(state.status, AgentStatus::Waiting);
    }

    #[test]
    fn tui_percent_and_box_prompt_do_not_drop_active_agent() {
        let lines = vec![
            "Claude Code v1.0".to_string(),
            "│ ❯ fix the bug".to_string(),
            "? for shortcuts   context 45%".to_string(),
        ];
        let state = detect_pane_agent(&lines, None, 400, 1000, None).unwrap();
        assert_eq!(state.kind, AgentKind::ClaudeCode);
        assert_eq!(state.status, AgentStatus::Waiting);
    }

    #[test]
    fn detects_antigravity_even_with_shared_shortcuts_footer() {
        let lines = vec![
            "Antigravity CLI".to_string(),
            "⠋ Thinking...".to_string(),
            "? for shortcuts".to_string(),
        ];
        let state = detect_pane_agent(&lines, None, 500, 1000, None).unwrap();
        assert_eq!(state.kind, AgentKind::Antigravity);
        assert_eq!(state.status, AgentStatus::Running);
    }

    #[test]
    fn detects_antigravity_from_title_when_banner_scrolled_out() {
        let lines = vec![
            "Updated src/main.rs".to_string(),
            "⠋ Thinking...".to_string(),
            "? for shortcuts".to_string(),
        ];
        let state = detect_pane_agent(&lines, Some("agy"), 550, 1000, None).unwrap();
        assert_eq!(state.kind, AgentKind::Antigravity);
        assert_eq!(state.status, AgentStatus::Running);
    }

    #[test]
    fn shared_footer_without_explicit_kind_or_title_uses_unknown_instead_of_claude() {
        let lines = vec![
            "⠋ Thinking...".to_string(),
            "? for shortcuts".to_string(),
        ];
        let state = detect_pane_agent(&lines, None, 560, 1000, None).unwrap();
        assert_eq!(state.kind, AgentKind::Unknown);
        assert_eq!(state.kind.label(), "AI Agent");
        assert_eq!(state.status, AgentStatus::Running);
    }

    #[test]
    fn plain_shell_with_claude_directory_title_is_not_detected_as_agent() {
        let lines = vec!["ls -la".to_string(), "README.md".to_string()];
        assert_eq!(
            detect_pane_agent(&lines, Some("~/work/claude-demo"), 570, 1000, None),
            None
        );
    }

    #[test]
    fn detects_codex_tui_and_preserves_kind_when_banner_scrolls() {
        let lines = vec![
            "╭─ codex (gpt-5)".to_string(),
            "100% context left · tab to queue".to_string(),
        ];
        let initial = detect_pane_agent(&lines, None, 600, 1000, None).unwrap();
        assert_eq!(initial.kind, AgentKind::Codex);

        // バナーがスクロールアウトしても、UI フッターがアクティブなら Codex のまま維持する
        let scrolled = vec![
            "Updated src/main.rs".to_string(),
            "› ".to_string(),
            "esc to interrupt".to_string(),
        ];
        let continued = detect_pane_agent(&scrolled, None, 601, 2000, Some(&initial)).unwrap();
        assert_eq!(continued.kind, AgentKind::Codex);
        assert_eq!(continued.status, AgentStatus::Running);
    }

    #[test]
    fn keeps_active_agent_across_ask_and_scrolled_output_until_shell_exit() {
        let initial = detect_pane_agent(
            &["Claude Code v1.0".to_string(), "⠋ Thinking...".to_string()],
            None,
            700,
            1000,
            None,
        )
        .unwrap();

        // バナーがスクロールアウトし、Ask の選択肢や出力だけでもリストから消えないこと
        let ask_lines = vec![
            "Run command: ls -la".to_string(),
            "Enter to confirm · Esc to cancel".to_string(),
            "1. Yes".to_string(),
            "2. No".to_string(),
        ];
        let ask = detect_pane_agent(&ask_lines, None, 701, 2000, Some(&initial)).unwrap();
        assert_eq!(ask.kind, AgentKind::ClaudeCode);
        assert_eq!(ask.status, AgentStatus::Ask);

        // 大量出力中に一時的にスピナー等が見えなくても稼働中として維持されること
        let output_lines = vec![
            "Compiling crate v0.1.0".to_string(),
            "Finished dev target".to_string(),
        ];
        let running = detect_pane_agent(&output_lines, None, 702, 2500, Some(&ask)).unwrap();
        assert_eq!(running.kind, AgentKind::ClaudeCode);
        assert_eq!(running.status, AgentStatus::Running);
    }

    #[test]
    fn detects_claude_and_codex_from_modern_tui_prompts_without_banner() {
        let claude_lines = vec![
            "Updated src/main.rs".to_string(),
            "❯ ".to_string(),
            "shift+tab to cycle".to_string(),
        ];
        let claude = detect_pane_agent(&claude_lines, None, 800, 1000, None).unwrap();
        assert_eq!(claude.kind, AgentKind::ClaudeCode);
        assert_eq!(claude.status, AgentStatus::Waiting);

        let codex_lines = vec![
            "Done.".to_string(),
            "› ".to_string(),
        ];
        let codex = detect_pane_agent(&codex_lines, Some("codex"), 801, 1000, None).unwrap();
        assert_eq!(codex.kind, AgentKind::Codex);
        assert_eq!(codex.status, AgentStatus::Waiting);
    }

    #[test]
    fn running_below_older_ask_prompt_prefers_running() {
        let lines = vec![
            "Claude Code v1.0".to_string(),
            "Allow once? [y/n]".to_string(),
            "Yes".to_string(),
            "Thinking…".to_string(),
            "────────".to_string(),
            "❯ ".to_string(),
            "shift+tab to cycle".to_string(),
            "? for shortcuts".to_string(),
        ];
        let state = detect_pane_agent(&lines, None, 900, 1000, None).unwrap();
        assert_eq!(state.kind, AgentKind::ClaudeCode);
        assert_eq!(state.status, AgentStatus::Running);
    }

    #[test]
    fn antigravity_with_shared_ui_hints_is_not_overridden_by_codex() {
        let lines = vec![
            "Thinking…".to_string(),
            "100% context left · tab to queue".to_string(),
        ];
        let from_title = detect_pane_agent(&lines, Some("agy"), 901, 1000, None).unwrap();
        assert_eq!(from_title.kind, AgentKind::Antigravity);

        let continued = detect_pane_agent(&lines, None, 902, 1500, Some(&from_title)).unwrap();
        assert_eq!(continued.kind, AgentKind::Antigravity);
    }
}
