use std::time::Duration;

use serde::{Deserialize, Serialize};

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

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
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
    /// 状態が構造化シグナル（OSC 7501 / `agent-report`）由来なら true、画面テキストからの推測なら false
    pub structured: bool,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct OscAgentState {
    pub status: AgentStatus,
    #[serde(default)]
    pub message: Option<String>,
    #[serde(default)]
    pub kind_hint: Option<String>,
}

pub fn parse_osc_7501(params: &[&[u8]]) -> Option<Option<OscAgentState>> {
    let args: Vec<String> = params
        .get(1..)?
        .iter()
        .map(|p| String::from_utf8_lossy(p).trim().to_string())
        .filter(|s| !s.is_empty())
        .collect();
    if args.is_empty() {
        return Some(None);
    }

    let mut status_str: Option<&str> = None;
    let mut message: Option<String> = None;
    let mut kind_hint: Option<String> = None;

    for arg in &args {
        if let Some((k, v)) = arg.split_once('=') {
            let key = k.trim().to_ascii_lowercase();
            let val = v.trim();
            match key.as_str() {
                "status" | "state" => status_str = Some(val),
                "message" | "summary" | "detail" if !val.is_empty() => {
                    message = Some(val.to_string());
                }
                "agent" | "kind" if !val.is_empty() => {
                    kind_hint = Some(val.to_string());
                }
                _ => {}
            }
        } else if status_str.is_none() {
            status_str = Some(arg.as_str());
        } else if message.is_none() {
            message = Some(arg.clone());
        }
    }

    Some(
        parse_agent_status_word(status_str?)?.map(|status| OscAgentState {
            status,
            message,
            kind_hint,
        }),
    )
}

/// OSC 7501 / `conductty agent-report` の状態語を解釈する。`Some(None)` は状態の解除、`None` は未知の語
pub fn parse_agent_status_word(raw: &str) -> Option<Option<AgentStatus>> {
    let status = match raw.trim().to_ascii_lowercase().as_str() {
        "run" | "working" | "running" | "progress" | "busy" => AgentStatus::Running,
        "blocked" | "ask" | "approval" | "permission" | "input" => AgentStatus::Ask,
        "wait" | "idle" | "waiting" | "ready" => AgentStatus::Waiting,
        "done" | "completed" | "finished" => AgentStatus::Done,
        "clear" | "none" | "off" | "exit" => return Some(None),
        _ => return None,
    };
    Some(Some(status))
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
    let has_braille_or_circle = text.chars().any(|c| {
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
    });
    if has_braille_or_circle {
        return true;
    }
    let trimmed = text.trim_start();
    let is_sparkle = trimmed
        .chars()
        .next()
        .is_some_and(|c| matches!(c, '✻' | '✽' | '✶' | '✳' | '✢' | '✦' | '✧'))
        && trimmed.chars().nth(1) == Some(' ');
    // Claude Code は完了サマリーにも `✻ Brewed for 12s` 等を残すため、進行中（… / ...）だけスピナー扱いする
    is_sparkle && (trimmed.ends_with('…') || trimmed.ends_with("..."))
}

fn is_horizontal_rule(line: &str) -> bool {
    let t = line.trim();
    t.chars().count() >= 4 && t.chars().all(|c| matches!(c, '─' | '━' | '-' | '═'))
}

fn is_numbered_choice(s: &str) -> bool {
    let t = s.trim_start();
    let digits_len = t.bytes().take_while(|b| b.is_ascii_digit()).count();
    if digits_len == 0 {
        return false;
    }
    t[digits_len..]
        .strip_prefix(['.', ')'])
        .is_some_and(|rest| rest.is_empty() || rest.starts_with(char::is_whitespace))
}

fn is_numbered_ask_choice(raw: &str, lower: &str) -> bool {
    let stripped = raw.trim().trim_start_matches(['│', '┃', ' ']);
    if stripped
        .strip_prefix(['❯', '›'])
        .is_some_and(|rest| rest.starts_with(char::is_whitespace) && is_numbered_choice(rest))
    {
        return true;
    }
    let l_stripped = lower.trim().trim_start_matches(['│', '┃', '●', '•', ' ']);
    let digits_len = l_stripped
        .bytes()
        .take_while(|b| b.is_ascii_digit())
        .count();
    if digits_len == 0 {
        return false;
    }
    let Some(after_punct) = l_stripped[digits_len..].strip_prefix(['.', ')']) else {
        return false;
    };
    let rest = after_punct.trim_start();
    if rest.is_empty() {
        return false;
    }
    [
        "yes", "allow", "approve", "proceed", "confirm", "accept", "deny", "reject", "cancel",
        "skip", "always", "once",
    ]
    .iter()
    .any(|kw| rest.starts_with(kw))
        || rest == "no"
        || rest.starts_with("no,")
        || rest.starts_with("no ")
}

fn is_ask_line(lower: &str) -> bool {
    lower.contains("[y/n]")
        || lower.contains("(y/n)")
        || lower.contains("[y/n/a]")
        || lower.contains("(yes/no)")
        || lower.contains("[yes/no]")
        || lower.contains("allow once")
        || lower.contains("allow for this session")
        || lower.contains("allow this tool")
        || lower.contains("allow execution")
        || lower.contains("do you want to ")
        || lower.contains("would you like to ")
        || lower.contains("press enter to continue")
        || lower.contains("enter to confirm")
        || lower.contains("enter to select")
        || lower.contains("space to select")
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
        || lower.contains("esc to stop")
        || lower.contains("ctrl+c to cancel")
        || lower.contains("ctrl+c to interrupt")
        || lower.contains("ctrl+c to stop")
        || lower.contains("thinking...")
        || lower.contains("thinking…")
        || lower.contains("working...")
        || lower.contains("working…")
        || lower.contains("generating...")
        || lower.contains("generating…")
        || lower.contains("planning...")
        || lower.contains("planning…")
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
    let boxed = t.starts_with('│') || t.starts_with('┃');
    let stripped = t.trim_start_matches(['│', '┃', ' ']);
    if stripped == ">" {
        return true;
    }
    if boxed
        && stripped.strip_prefix('>').is_some_and(|rest| {
            (rest.is_empty() || rest.starts_with(char::is_whitespace)) && !is_numbered_choice(rest)
        })
    {
        return true;
    }
    stripped.strip_prefix(['❯', '›']).is_some_and(|rest| {
        (rest.is_empty() || rest.starts_with(char::is_whitespace)) && !is_numbered_choice(rest)
    }) || stripped.starts_with("codex>")
        || stripped.starts_with("aider>")
        || stripped.starts_with("gemini>")
}

/// 枠なし `> 入力テキスト`。通常出力の Markdown 引用・diff と区別できないため、枠線で区切られた入力欄でだけ使う
fn is_unboxed_gt_input(line: &str) -> bool {
    line.trim()
        .strip_prefix('>')
        .is_some_and(|rest| rest.starts_with(char::is_whitespace) && !is_numbered_choice(rest))
}

fn find_prompt_or_done(lines: &[String], input_area: bool) -> Option<AgentStatus> {
    for line in lines.iter().rev() {
        let lower = line.to_lowercase();
        if is_done_line(&lower) {
            return Some(AgentStatus::Done);
        }
        if is_agent_prompt(line) || (input_area && is_unboxed_gt_input(line)) {
            return Some(AgentStatus::Waiting);
        }
    }
    None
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
    let tail_start = lines.len().saturating_sub(30);
    lines[tail_start..].iter().any(|line| {
        let lower = line.to_lowercase();
        is_ask_line(&lower)
            || is_numbered_ask_choice(line, &lower)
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
    detect_pane_agent_with_osc(lines, title, text_hash, now_ms, prev, None)
}

/// ペインの表示行と OSC 7501 通知から、現在稼働中の AI Agent 種別とステータスを判定する。
pub fn detect_pane_agent_with_osc(
    lines: &[String],
    title: Option<&str>,
    text_hash: u64,
    now_ms: u64,
    prev: Option<&PaneAgentState>,
    osc_status: Option<&OscAgentState>,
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
    let kind = osc_status
        .and_then(|o| o.kind_hint.as_deref())
        .and_then(detect_agent_kind_from_title)
        .or_else(|| detect_explicit_agent_kind(active_lines))
        .or_else(|| {
            if active_ui || osc_status.is_some() {
                title.and_then(detect_agent_kind_from_title)
            } else {
                None
            }
        })
        .or_else(|| prev.map(|p| p.kind))
        .or_else(|| detect_ui_hint_agent_kind(active_lines))
        .or_else(|| detect_fallback_agent_kind(active_lines))
        .or_else(|| osc_status.map(|_| AgentKind::Unknown))?;

    let last_changed_ms = match prev {
        Some(p) if p.kind == kind && p.last_hash == text_hash => p.last_changed_ms,
        _ => now_ms,
    };

    let active_tail_start = active_lines.len().saturating_sub(30);
    let active_tail = &active_lines[active_tail_start..];

    if let Some(osc) = osc_status {
        let summary = osc
            .message
            .as_deref()
            .filter(|m| !m.trim().is_empty())
            .or_else(|| active_tail.last().map(String::as_str))
            .map(|s| truncate_summary(s, 44))
            .unwrap_or_default();
        return Some(PaneAgentState {
            kind,
            // 報告された done は「終わって入力待ち」。DONE 表示は見ていないペインだけに付け、見たら WAIT に戻す（アプリ側）
            status: match osc.status {
                AgentStatus::Done => AgentStatus::Waiting,
                s => s,
            },
            summary,
            last_hash: text_hash,
            last_changed_ms,
            structured: true,
        });
    }

    let mut status = None;
    let mut summary_line: Option<&str> = None;

    // 末尾の入力プロンプトボックス（Waiting / Done）が存在する場合は、その上枠より前の会話履歴から Ask を誤検知しない。
    // 下枠線やフッター（`? for shortcuts` 等）付きの Ask ダイアログでは通常プロンプトが見つからないため、active_tail 全体から Ask を検出する。
    let last_rule_idx = active_tail.iter().rposition(|l| is_horizontal_rule(l));
    let below_last_rule = match last_rule_idx {
        Some(r) => &active_tail[r + 1..],
        None => active_tail,
    };
    let mut prompt_or_done = find_prompt_or_done(below_last_rule, last_rule_idx.is_some());
    let mut prompt_region_start = last_rule_idx.map_or(0, |r| r + 1);

    if prompt_or_done.is_none()
        && let Some(r_tail) = last_rule_idx
    {
        let last_rule_in_active = active_tail_start + r_tail;
        if let Some(prev_rule_in_active) = active_lines[..last_rule_in_active]
            .iter()
            .rposition(|l| is_horizontal_rule(l))
        {
            let between = find_prompt_or_done(
                &active_lines[prev_rule_in_active + 1..last_rule_in_active],
                true,
            );
            if between.is_some() {
                prompt_or_done = between;
                prompt_region_start = prev_rule_in_active.saturating_sub(active_tail_start) + 1;
            }
        }
    }

    let ask_search_start = if prompt_or_done.is_some() {
        prompt_region_start
    } else {
        0
    };
    let mut last_running: Option<(usize, &str)> = None;
    let mut last_ask: Option<(usize, &str)> = None;
    let mut last_weak_ask: Option<(usize, &str)> = None;
    for (idx, line) in active_tail.iter().enumerate().rev() {
        let lower = line.to_lowercase();
        if last_running.is_none() && is_running_line(line, &lower) {
            last_running = Some((idx, line.as_str()));
        }
        if idx >= ask_search_start && !is_agent_prompt(line) {
            if last_ask.is_none() && (is_ask_line(&lower) || is_numbered_ask_choice(line, &lower)) {
                last_ask = Some((idx, line.as_str()));
            } else if last_weak_ask.is_none() && lower.contains("esc to cancel") {
                last_weak_ask = Some((idx, line.as_str()));
            }
        }
        if last_running.is_some() && last_ask.is_some() {
            break;
        }
    }
    if last_ask.is_none() && last_running.is_none() && prompt_or_done.is_none() {
        last_ask = last_weak_ask;
    }

    match (last_running, last_ask) {
        (Some((r_idx, r_line)), Some((a_idx, a_line))) => {
            if r_idx >= a_idx {
                status = Some(AgentStatus::Running);
                summary_line = Some(r_line);
            } else {
                status = Some(AgentStatus::Ask);
                summary_line = Some(a_line);
            }
        }
        (Some((_, r_line)), None) => {
            status = Some(AgentStatus::Running);
            summary_line = Some(r_line);
        }
        (None, Some((_, a_line))) => {
            status = Some(AgentStatus::Ask);
            summary_line = Some(a_line);
        }
        (None, None) => {}
    }

    if status.is_none() {
        status = prompt_or_done;
    }

    if status.is_none() {
        // 実行中表示もプロンプトもない: 画面が動いている間だけ Running。動いていた Agent が止まったまま
        // 通常プロンプトに戻らないなら、文言に関係なく人の介入（承認・回答）待ちとして Ask にする。
        // Ask からは実行中表示か構造化シグナルでしか Running に戻さない（点滅・経過時間・入力での Ask ↔ Running ループ防止）
        let grace_ms = AGENT_RUNNING_GRACE.as_millis() as u64;
        let recently_changed = now_ms.saturating_sub(last_changed_ms) < grace_ms;
        status = Some(match prev.filter(|p| p.kind == kind) {
            Some(p) if p.status == AgentStatus::Running && recently_changed => AgentStatus::Running,
            Some(p) if matches!(p.status, AgentStatus::Running | AgentStatus::Ask) => {
                AgentStatus::Ask
            }
            _ => AgentStatus::Waiting,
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
        structured: false,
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
        let lines = vec!["⠋ Thinking...".to_string(), "? for shortcuts".to_string()];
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

        // 出力だけでは Ask から戻らない（明示的な実行中表示が要る）が、リストからも消えないこと
        let output_lines = vec![
            "Compiling crate v0.1.0".to_string(),
            "Finished dev target".to_string(),
        ];
        let still_ask = detect_pane_agent(&output_lines, None, 702, 2500, Some(&ask)).unwrap();
        assert_eq!(still_ask.kind, AgentKind::ClaudeCode);
        assert_eq!(still_ask.status, AgentStatus::Ask);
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

        let codex_lines = vec!["Done.".to_string(), "› ".to_string()];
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

    #[test]
    fn running_with_esc_to_cancel_footer_prefers_running() {
        let lines = vec![
            "Claude Code v1.0".to_string(),
            "✻ 今日の予定を立てています…".to_string(),
            "────────".to_string(),
            "❯ ".to_string(),
            "esc to cancel · ? for shortcuts".to_string(),
        ];
        let state = detect_pane_agent(&lines, None, 903, 1000, None).unwrap();
        assert_eq!(state.kind, AgentKind::ClaudeCode);
        assert_eq!(state.status, AgentStatus::Running);
    }

    #[test]
    fn ask_keywords_above_horizontal_rule_do_not_trigger_ask_while_waiting() {
        let lines = vec![
            "Claude Code v1.0".to_string(),
            "Select an option [y/n]".to_string(),
            "────────".to_string(),
            "❯ ".to_string(),
            "? for shortcuts".to_string(),
        ];
        let state = detect_pane_agent(&lines, None, 904, 1000, None).unwrap();
        assert_eq!(state.kind, AgentKind::ClaudeCode);
        assert_eq!(state.status, AgentStatus::Waiting);
    }

    #[test]
    fn osc_7501_overrides_screen_heuristics() {
        let lines = vec![
            "Claude Code v1.0".to_string(),
            "Allow once? [y/n]".to_string(),
        ];
        let osc = OscAgentState {
            status: AgentStatus::Running,
            message: Some("今日の予定を立てています".to_string()),
            kind_hint: None,
        };
        let state = detect_pane_agent_with_osc(&lines, None, 905, 1000, None, Some(&osc)).unwrap();
        assert_eq!(state.kind, AgentKind::ClaudeCode);
        assert_eq!(state.status, AgentStatus::Running);
        assert_eq!(state.summary, "今日の予定を立てています");
    }

    #[test]
    fn claude_completed_summary_with_sparkle_transitions_from_running_to_waiting() {
        let running_lines = vec![
            "Claude Code v1.0".to_string(),
            "✻ 今日の予定を立てています…".to_string(),
            "────────".to_string(),
            "❯ ".to_string(),
            "esc to cancel · ? for shortcuts".to_string(),
        ];
        let running = detect_pane_agent(&running_lines, None, 906, 1000, None).unwrap();
        assert_eq!(running.status, AgentStatus::Running);

        let done_lines = vec![
            "Claude Code v1.0".to_string(),
            "✻ Brewed for 12s".to_string(),
            "────────".to_string(),
            "❯ ".to_string(),
            "? for shortcuts".to_string(),
        ];
        let waiting = detect_pane_agent(&done_lines, None, 907, 2000, Some(&running)).unwrap();
        assert_eq!(waiting.kind, AgentKind::ClaudeCode);
        assert_eq!(waiting.status, AgentStatus::Waiting);
    }

    #[test]
    fn waiting_prompt_between_horizontal_rules_stays_waiting_while_typing() {
        let initial_lines = vec![
            "Claude Code v1.0".to_string(),
            "✻ Brewed for 12s".to_string(),
            "────────".to_string(),
            "❯ ".to_string(),
            "────────".to_string(),
            "? for shortcuts".to_string(),
        ];
        let initial = detect_pane_agent(&initial_lines, None, 1000, 1000, None).unwrap();
        assert_eq!(initial.kind, AgentKind::ClaudeCode);
        assert_eq!(initial.status, AgentStatus::Waiting);

        let typing_lines = vec![
            "Claude Code v1.0".to_string(),
            "✻ Brewed for 12s".to_string(),
            "────────".to_string(),
            "❯ fix".to_string(),
            "────────".to_string(),
            "? for shortcuts".to_string(),
        ];
        let typing = detect_pane_agent(&typing_lines, None, 1001, 1200, Some(&initial)).unwrap();
        assert_eq!(typing.status, AgentStatus::Waiting);

        let more_typing_lines = vec![
            "Claude Code v1.0".to_string(),
            "✻ Brewed for 12s".to_string(),
            "────────".to_string(),
            "❯ fix the bug".to_string(),
            "────────".to_string(),
            "? for shortcuts".to_string(),
        ];
        let more_typing =
            detect_pane_agent(&more_typing_lines, None, 1002, 1500, Some(&typing)).unwrap();
        assert_eq!(more_typing.status, AgentStatus::Waiting);
    }

    #[test]
    fn waiting_agent_does_not_become_running_on_hash_change_without_running_signal() {
        let initial_lines = vec![
            "Claude Code v1.0".to_string(),
            "────────".to_string(),
            "❯ ".to_string(),
            "────────".to_string(),
            "? for shortcuts".to_string(),
        ];
        let initial = detect_pane_agent(&initial_lines, None, 1100, 1000, None).unwrap();
        assert_eq!(initial.status, AgentStatus::Waiting);

        // 例えばフォーカス喪失や複数行入力でプロンプト行が見えなくなりハッシュが変わっても、
        // 実行シグナルがなければ Waiting のまま維持する
        let redrawn_lines = vec![
            "Claude Code v1.0".to_string(),
            "────────".to_string(),
            "wrapped input line".to_string(),
            "────────".to_string(),
            "? for shortcuts (dimmed)".to_string(),
        ];
        let redrawn = detect_pane_agent(&redrawn_lines, None, 1101, 1200, Some(&initial)).unwrap();
        assert_eq!(redrawn.status, AgentStatus::Waiting);
    }

    #[test]
    fn prompt_between_horizontal_rules_ignores_history_above_top_rule() {
        let lines = vec![
            "Claude Code v1.0".to_string(),
            "Select an option [y/n]".to_string(),
            "> old markdown quote".to_string(),
            "────────".to_string(),
            "❯ hello".to_string(),
            "────────".to_string(),
            "? for shortcuts".to_string(),
        ];
        let state = detect_pane_agent(&lines, None, 1200, 1000, None).unwrap();
        assert_eq!(state.kind, AgentKind::ClaudeCode);
        assert_eq!(state.status, AgentStatus::Waiting);
    }

    #[test]
    fn running_agent_without_spinner_becomes_ask_not_done_after_grace() {
        let initial_lines = vec!["Claude Code v1.0".to_string(), "⠋ Thinking...".to_string()];
        let initial = detect_pane_agent(&initial_lines, None, 1300, 1000, None).unwrap();
        assert_eq!(initial.status, AgentStatus::Running);

        let stalled_lines = vec![
            "Claude Code v1.0".to_string(),
            "Running cargo build...".to_string(),
        ];
        let stalled = detect_pane_agent(&stalled_lines, None, 1301, 1100, Some(&initial)).unwrap();
        assert_eq!(stalled.status, AgentStatus::Running);

        // グレース内は画面が止まっていても Running
        let within_grace =
            detect_pane_agent(&stalled_lines, None, 1301, 3000, Some(&stalled)).unwrap();
        assert_eq!(within_grace.status, AgentStatus::Running);

        // スピナーが消えて 3 秒止まり、通常プロンプトにも戻らないなら Done ではなく Ask（介入待ち）
        let after_grace =
            detect_pane_agent(&stalled_lines, None, 1301, 4100, Some(&within_grace)).unwrap();
        assert_eq!(after_grace.status, AgentStatus::Ask);
        assert_eq!(after_grace.kind, AgentKind::ClaudeCode);
    }

    #[test]
    fn unknown_approval_ui_without_keywords_becomes_ask_after_output_stops() {
        let running = detect_pane_agent(
            &["Antigravity CLI".to_string(), "⠋ Working...".to_string()],
            None,
            1310,
            1000,
            None,
        )
        .unwrap();
        assert_eq!(running.status, AgentStatus::Running);

        for dialog in [
            vec![
                "Antigravity CLI".to_string(),
                "needs approval for bash".to_string(),
                "  ▸ rm -rf build".to_string(),
            ],
            vec![
                "Antigravity CLI".to_string(),
                "bash の実行には承認が必要です".to_string(),
                "  ▸ 許可する".to_string(),
                "    拒否する".to_string(),
            ],
        ] {
            let shown = detect_pane_agent(&dialog, None, 1311, 1200, Some(&running)).unwrap();
            assert_eq!(shown.status, AgentStatus::Running, "{dialog:?}");
            let stopped = detect_pane_agent(&dialog, None, 1311, 4000, Some(&shown)).unwrap();
            assert_eq!(stopped.status, AgentStatus::Ask, "{dialog:?}");
            assert_eq!(stopped.kind, AgentKind::Antigravity);
            // 静止したままなら Ask を維持する
            let still = detect_pane_agent(&dialog, None, 1311, 9000, Some(&stopped)).unwrap();
            assert_eq!(still.status, AgentStatus::Ask);
        }
    }

    #[test]
    fn generic_ask_resumes_running_only_on_running_signal_and_waits_on_prompt() {
        let ask = PaneAgentState {
            kind: AgentKind::Antigravity,
            status: AgentStatus::Ask,
            summary: String::new(),
            last_hash: 1320,
            last_changed_ms: 1000,
            structured: false,
        };
        // カーソル点滅・経過時間・入力文字などでハッシュが変わっただけでは Ask を維持する（Ask ↔ Running のバタつき防止）
        for changed in [
            vec![
                "Antigravity CLI".to_string(),
                "Compiling crate v0.1.0".to_string(),
            ],
            vec![
                "Antigravity CLI".to_string(),
                "bash の実行には承認が必要です (12s)".to_string(),
                "  ▸ 許可する".to_string(),
            ],
        ] {
            let still = detect_pane_agent(&changed, None, 1321, 5000, Some(&ask)).unwrap();
            assert_eq!(still.status, AgentStatus::Ask, "{changed:?}");
            // 時間が経って再判定しても Ask のまま
            let later = detect_pane_agent(&changed, None, 1322, 9000, Some(&still)).unwrap();
            assert_eq!(later.status, AgentStatus::Ask, "{changed:?}");
        }

        // 明示的な実行中表示（スピナー）が出たら Running へ戻る
        let resumed = vec!["Antigravity CLI".to_string(), "⠋ Working...".to_string()];
        let running = detect_pane_agent(&resumed, None, 1323, 5000, Some(&ask)).unwrap();
        assert_eq!(running.status, AgentStatus::Running);

        // 構造化シグナル（OSC 7501 / agent-report の run）でも Running へ戻る
        let run = OscAgentState {
            status: AgentStatus::Running,
            message: None,
            kind_hint: None,
        };
        let changed = vec!["Antigravity CLI".to_string(), "output".to_string()];
        let reported =
            detect_pane_agent_with_osc(&changed, None, 1324, 5000, Some(&ask), Some(&run)).unwrap();
        assert_eq!(reported.status, AgentStatus::Running);

        // 通常入力プロンプトに戻ったら Waiting
        let prompt = vec!["Antigravity CLI".to_string(), "> ".to_string()];
        let waiting = detect_pane_agent(&prompt, None, 1322, 6000, Some(&ask)).unwrap();
        assert_eq!(waiting.status, AgentStatus::Waiting);
    }

    #[test]
    fn idle_waiting_agent_does_not_become_ask_when_screen_is_static() {
        let lines = vec!["Claude Code v1.0".to_string(), "some output".to_string()];
        let waiting = PaneAgentState {
            kind: AgentKind::ClaudeCode,
            status: AgentStatus::Waiting,
            summary: String::new(),
            last_hash: 1330,
            last_changed_ms: 1000,
            structured: false,
        };
        let later = detect_pane_agent(&lines, None, 1330, 60_000, Some(&waiting)).unwrap();
        assert_eq!(later.status, AgentStatus::Waiting);
    }

    #[test]
    fn reported_done_is_exposed_as_waiting_so_shell_can_mark_unseen_done() {
        let lines = vec!["hook-driven agent".to_string()];
        let done = OscAgentState {
            status: AgentStatus::Done,
            message: None,
            kind_hint: Some("claude".to_string()),
        };
        let state =
            detect_pane_agent_with_osc(&lines, None, 1340, 1000, None, Some(&done)).unwrap();
        assert_eq!(state.kind, AgentKind::ClaudeCode);
        assert_eq!(state.status, AgentStatus::Waiting);
    }

    #[test]
    fn parses_agent_status_words_for_osc_and_ipc_reports() {
        for (word, expected) in [
            ("run", Some(Some(AgentStatus::Running))),
            ("working", Some(Some(AgentStatus::Running))),
            ("ASK", Some(Some(AgentStatus::Ask))),
            ("blocked", Some(Some(AgentStatus::Ask))),
            ("wait", Some(Some(AgentStatus::Waiting))),
            ("idle", Some(Some(AgentStatus::Waiting))),
            ("done", Some(Some(AgentStatus::Done))),
            ("clear", Some(None)),
            ("bogus", None),
        ] {
            assert_eq!(parse_agent_status_word(word), expected, "{word}");
        }
        assert_eq!(
            parse_osc_7501(&[b"7501", b"run"]),
            Some(Some(OscAgentState {
                status: AgentStatus::Running,
                message: None,
                kind_hint: None,
            }))
        );
    }

    #[test]
    fn markdown_blockquote_or_diff_gt_in_output_does_not_end_running_state() {
        let initial_lines = vec!["Claude Code v1.0".to_string(), "⠋ Thinking...".to_string()];
        let initial = detect_pane_agent(&initial_lines, None, 1400, 1000, None).unwrap();
        assert_eq!(initial.status, AgentStatus::Running);

        let quote_lines = vec![
            "Claude Code v1.0".to_string(),
            "Here is the diff:".to_string(),
            "> Note: markdown quote".to_string(),
        ];
        let continued = detect_pane_agent(&quote_lines, None, 1401, 1500, Some(&initial)).unwrap();
        assert_eq!(continued.status, AgentStatus::Running);
    }

    #[test]
    fn unboxed_gt_input_in_bottom_input_area_is_waiting() {
        let running = detect_pane_agent(
            &["Antigravity CLI".to_string(), "⠋ Working...".to_string()],
            None,
            1410,
            1000,
            None,
        )
        .unwrap();
        let ask = PaneAgentState {
            status: AgentStatus::Ask,
            ..running.clone()
        };
        // 枠線に挟まれた入力欄 / 最後の枠線の下の入力欄で、枠なし `> 入力テキスト` を打っている
        for lines in [
            vec![
                "Antigravity CLI".to_string(),
                "Updated src/main.rs".to_string(),
                "────────".to_string(),
                "> hello".to_string(),
                "────────".to_string(),
                "? for shortcuts".to_string(),
            ],
            vec![
                "Antigravity CLI".to_string(),
                "Updated src/main.rs".to_string(),
                "────────".to_string(),
                "> 今日の予定を立てて".to_string(),
            ],
        ] {
            for prev in [&running, &ask] {
                let state = detect_pane_agent(&lines, None, 1411, 1200, Some(prev)).unwrap();
                assert_eq!(
                    state.status,
                    AgentStatus::Waiting,
                    "{lines:?} from {prev:?}"
                );
            }
        }

        // 枠線で区切られた入力欄の外（通常出力中）の `> Note:` は入力欄扱いしない
        let quote_above_rule = vec![
            "Antigravity CLI".to_string(),
            "> Note: markdown quote".to_string(),
            "⠋ Working...".to_string(),
            "────────".to_string(),
            "? for shortcuts".to_string(),
        ];
        let state = detect_pane_agent(&quote_above_rule, None, 1412, 1200, Some(&running)).unwrap();
        assert_eq!(state.status, AgentStatus::Running);
    }

    #[test]
    fn structured_flag_is_set_only_for_osc_or_agent_report_status() {
        let lines = vec![
            "Claude Code v1.0".to_string(),
            "Allow once? [y/n]".to_string(),
        ];
        let guessed = detect_pane_agent(&lines, None, 1420, 1000, None).unwrap();
        assert_eq!(guessed.status, AgentStatus::Ask);
        assert!(!guessed.structured);

        for status in [
            AgentStatus::Running,
            AgentStatus::Ask,
            AgentStatus::Waiting,
            AgentStatus::Done,
        ] {
            let osc = OscAgentState {
                status,
                message: None,
                kind_hint: None,
            };
            let reported =
                detect_pane_agent_with_osc(&lines, None, 1421, 1000, Some(&guessed), Some(&osc))
                    .unwrap();
            assert!(reported.structured, "{status:?}");

            // 報告が解除され画面推測に戻ったら structured も外れる
            let fallback = detect_pane_agent(&lines, None, 1422, 1500, Some(&reported)).unwrap();
            assert!(!fallback.structured, "{status:?}");
        }

        // 画面推測だけの遷移（Running → 静止 → Ask, Running → プロンプト → Waiting）も structured ではない
        let running = detect_pane_agent(
            &["Claude Code v1.0".to_string(), "⠋ Thinking...".to_string()],
            None,
            1430,
            1000,
            None,
        )
        .unwrap();
        assert!(!running.structured);
        let stalled = vec!["Claude Code v1.0".to_string(), "output".to_string()];
        let s1 = detect_pane_agent(&stalled, None, 1431, 1100, Some(&running)).unwrap();
        let stalled_ask = detect_pane_agent(&stalled, None, 1431, 9000, Some(&s1)).unwrap();
        assert_eq!(stalled_ask.status, AgentStatus::Ask);
        assert!(!stalled_ask.structured);
        let prompt = vec![
            "Claude Code v1.0".to_string(),
            "────────".to_string(),
            "❯ ".to_string(),
        ];
        let waiting = detect_pane_agent(&prompt, None, 1432, 9500, Some(&running)).unwrap();
        assert_eq!(waiting.status, AgentStatus::Waiting);
        assert!(!waiting.structured);
    }

    #[test]
    fn ask_dialog_with_bottom_rule_and_footer_is_detected_over_spinner() {
        let lines = vec![
            "Claude Code v1.0".to_string(),
            "✻ Editing src/main.rs…".to_string(),
            "────────".to_string(),
            "Do you want to edit src/main.rs?".to_string(),
            "❯ 1. Yes".to_string(),
            "  2. Yes, allow all edits during this session".to_string(),
            "  3. No".to_string(),
            "────────".to_string(),
            "Esc to cancel · ? for shortcuts".to_string(),
        ];
        let state = detect_pane_agent(&lines, None, 1500, 1000, None).unwrap();
        assert_eq!(state.kind, AgentKind::ClaudeCode);
        assert_eq!(state.status, AgentStatus::Ask);
    }

    #[test]
    fn ask_dialog_with_long_diff_and_choices_within_30_lines_is_detected() {
        let mut lines = vec![
            "Claude Code v1.0".to_string(),
            "✻ Planning changes…".to_string(),
            "────────".to_string(),
            "Do you want to make this edit to crates/term-app/src/main.rs?".to_string(),
        ];
        for i in 1..=18 {
            lines.push(format!("+    let line_{i} = {i};"));
        }
        lines.extend([
            "❯ 1. Yes".to_string(),
            "  2. Yes, allow all edits during this session".to_string(),
            "  3. No".to_string(),
            "────────".to_string(),
            "Esc to cancel · ? for shortcuts".to_string(),
        ]);
        let state = detect_pane_agent(&lines, None, 1600, 1000, None).unwrap();
        assert_eq!(state.kind, AgentKind::ClaudeCode);
        assert_eq!(state.status, AgentStatus::Ask);
    }

    #[test]
    fn ask_dialog_stays_ask_when_arrow_keys_move_selection() {
        let choice1 = vec![
            "Claude Code v1.0".to_string(),
            "────────".to_string(),
            "Do you want to edit src/main.rs?".to_string(),
            "❯ 1. Yes".to_string(),
            "  2. Yes, allow all edits during this session".to_string(),
            "  3. No, and tell Claude what to do differently".to_string(),
            "────────".to_string(),
            "Esc to cancel · ? for shortcuts".to_string(),
        ];
        let s1 = detect_pane_agent(&choice1, None, 1700, 1000, None).unwrap();
        assert_eq!(s1.status, AgentStatus::Ask);

        let choice2 = vec![
            "Claude Code v1.0".to_string(),
            "────────".to_string(),
            "Do you want to edit src/main.rs?".to_string(),
            "  1. Yes".to_string(),
            "❯ 2. Yes, allow all edits during this session".to_string(),
            "  3. No, and tell Claude what to do differently".to_string(),
            "────────".to_string(),
            "Esc to cancel · ? for shortcuts".to_string(),
        ];
        let s2 = detect_pane_agent(&choice2, None, 1701, 1200, Some(&s1)).unwrap();
        assert_eq!(s2.status, AgentStatus::Ask);

        let choice3 = vec![
            "Claude Code v1.0".to_string(),
            "────────".to_string(),
            "Do you want to edit src/main.rs?".to_string(),
            "  1. Yes".to_string(),
            "  2. Yes, allow all edits during this session".to_string(),
            "❯ 3. No, and tell Claude what to do differently".to_string(),
            "────────".to_string(),
            "Esc to cancel · ? for shortcuts".to_string(),
        ];
        let s3 = detect_pane_agent(&choice3, None, 1702, 1400, Some(&s2)).unwrap();
        assert_eq!(s3.status, AgentStatus::Ask);
    }

    #[test]
    fn ask_patterns_cover_codex_and_gemini_prompts() {
        let codex_lines = vec![
            "OpenAI Codex".to_string(),
            "Would you like to run the following command?".to_string(),
            "› 1. Yes, proceed (y)".to_string(),
            "  2. No".to_string(),
        ];
        let codex = detect_pane_agent(&codex_lines, None, 1800, 1000, None).unwrap();
        assert_eq!(codex.kind, AgentKind::Codex);
        assert_eq!(codex.status, AgentStatus::Ask);

        let gemini_lines = vec![
            "Gemini CLI".to_string(),
            "Allow execution of shell tool? (yes/no)".to_string(),
        ];
        let gemini = detect_pane_agent(&gemini_lines, None, 1801, 1000, None).unwrap();
        assert_eq!(gemini.kind, AgentKind::GeminiCli);
        assert_eq!(gemini.status, AgentStatus::Ask);
    }
}
