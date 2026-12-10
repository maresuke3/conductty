use std::time::Duration;

use serde::{Deserialize, Serialize};

use crate::grid::GridSnapshot;
use crate::proc::ProcessInfo;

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
    /// 状態が構造化シグナル（OSC 7501 / `agent-report`）由来なら true、プロセスツリーと出力の変化からの判定なら false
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
/// ハッシュは出力が変わったか（Running 判定）にだけ使い、文言から種別・状態は推測しない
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

/// 実行ファイル名・スクリプト名・npm パッケージ名 → エージェント種別
fn agent_kind_from_exe(stem: &str) -> Option<AgentKind> {
    Some(match stem {
        "agy" | "antigravity" => AgentKind::Antigravity,
        "claude" | "claude-code" => AgentKind::ClaudeCode,
        "codex" => AgentKind::Codex,
        "gemini" | "gemini-cli" => AgentKind::GeminiCli,
        "opencode" | "opencode-ai" => AgentKind::OpenCode,
        "aider" | "aider-chat" => AgentKind::Aider,
        "copilot" => AgentKind::Copilot,
        _ => return None,
    })
}

/// パスの末尾の名前を小文字にし、実行ファイル・スクリプトの拡張子を外す（`/x/Gemini.js` → `gemini`）
fn exe_stem(path: &str) -> String {
    let base = path
        .rsplit(['/', '\\'])
        .next()
        .unwrap_or(path)
        .to_ascii_lowercase();
    for ext in [".exe", ".js", ".mjs", ".cjs", ".py", ".cmd"] {
        if let Some(stem) = base.strip_suffix(ext) {
            return stem.to_string();
        }
    }
    base
}

/// スクリプトを動かすランタイム。エージェントがこれ経由で動くときは引数のスクリプトで判定し、
/// エージェント配下では MCP サーバー等の常駐ヘルパーとみなす
fn is_runtime(stem: &str) -> bool {
    matches!(
        stem,
        "node" | "nodejs" | "bun" | "deno" | "npx" | "npm" | "pnpm" | "uv" | "uvx"
    ) || stem.starts_with("python")
}

/// ランタイムに渡されたスクリプトのファイル名か、`node_modules/<pkg>`（`@scope/<pkg>`）のパッケージ名で判定する
fn agent_kind_from_script(script: &str) -> Option<AgentKind> {
    let parts: Vec<&str> = script.split(['/', '\\']).collect();
    let package = parts
        .iter()
        .position(|c| *c == "node_modules")
        .and_then(|i| {
            let next = parts.get(i + 1)?;
            if next.starts_with('@') {
                parts.get(i + 2)
            } else {
                Some(next)
            }
        });
    agent_kind_from_exe(&exe_stem(script))
        .or_else(|| package.and_then(|p| agent_kind_from_exe(&p.to_ascii_lowercase())))
}

/// 1 プロセスがどのエージェントか。名前（`comm`）か argv[0] が一致するか、ランタイム経由ならそのスクリプトで判定する。
/// それ以外の引数（`vim claude.md` 等）は見ない
fn classify_process(p: &ProcessInfo) -> Option<AgentKind> {
    let argv0 = p.cmdline.first().map(String::as_str).unwrap_or("");
    let (name, arg0) = (exe_stem(&p.name), exe_stem(argv0));
    if let Some(kind) = agent_kind_from_exe(&name).or_else(|| agent_kind_from_exe(&arg0)) {
        return Some(kind);
    }
    if !is_runtime(&name) && !is_runtime(&arg0) {
        return None;
    }
    let script = p.cmdline.iter().skip(1).find(|a| !a.starts_with('-'))?;
    agent_kind_from_script(script)
}

/// エージェント配下に常駐するヘルパー（MCP サーバー・ランタイム）。ツール実行中の判定から外す
fn is_resident_helper(p: &ProcessInfo) -> bool {
    let mentions_mcp = |s: &str| s.to_ascii_lowercase().contains("mcp");
    is_runtime(&exe_stem(&p.name))
        || p.cmdline.first().is_some_and(|a| is_runtime(&exe_stem(a)))
        || mentions_mcp(&p.name)
        || p.cmdline.iter().any(|a| mentions_mcp(a))
}

/// プロセスツリーで見つかったエージェント
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct AgentProcess {
    pub kind: AgentKind,
    pub pid: u32,
    /// ツール実行等の子プロセス（常駐ヘルパー・同種のラッパーを除く）が動いている
    pub busy: bool,
}

/// シェル PID（`root`）配下で一番浅いエージェントのプロセスを探す（純粋関数）。
/// `agy` が内部で `claude -p` を動かすような入れ子では、外側（ユーザーが起動した方）を採る
pub fn detect_agent_from_processes(procs: &[ProcessInfo], root: u32) -> Option<AgentProcess> {
    let children = |pid: u32| procs.iter().filter(move |p| p.ppid == pid && p.pid != pid);
    let mut level: Vec<&ProcessInfo> = procs.iter().filter(|p| p.pid == root).collect();
    let mut seen = std::collections::HashSet::new();
    while !level.is_empty() {
        if let Some((p, kind)) = level
            .iter()
            .find_map(|p| classify_process(p).map(|k| (*p, k)))
        {
            return Some(AgentProcess {
                kind,
                pid: p.pid,
                busy: has_active_child(procs, p.pid, kind),
            });
        }
        level = level
            .iter()
            .filter(|p| seen.insert(p.pid))
            .flat_map(|p| children(p.pid))
            .collect();
    }
    None
}

/// エージェント配下でツール実行等の子プロセスが動いているか。
/// 同種のエージェント（node ラッパー → ネイティブ本体、再起動した自分）は中をたどり、常駐ヘルパーは配下ごと無視する
fn has_active_child(procs: &[ProcessInfo], agent_pid: u32, kind: AgentKind) -> bool {
    let mut stack = vec![agent_pid];
    let mut seen = std::collections::HashSet::new();
    while let Some(pid) = stack.pop() {
        if !seen.insert(pid) {
            continue;
        }
        for child in procs.iter().filter(|p| p.ppid == pid && p.pid != pid) {
            if classify_process(child) == Some(kind) {
                stack.push(child.pid);
            } else if !is_resident_helper(child) {
                return true;
            }
        }
    }
    false
}

/// 構造化シグナルの `agent=` / `--agent` の値 → 種別（`claude`, `Claude Code`, `agy` など）
fn agent_kind_from_hint(hint: &str) -> Option<AgentKind> {
    let lower = hint.trim().to_ascii_lowercase();
    agent_kind_from_exe(&lower).or_else(|| {
        [
            ("antigravity", AgentKind::Antigravity),
            ("claude", AgentKind::ClaudeCode),
            ("codex", AgentKind::Codex),
            ("gemini", AgentKind::GeminiCli),
            ("opencode", AgentKind::OpenCode),
            ("aider", AgentKind::Aider),
            ("copilot", AgentKind::Copilot),
        ]
        .into_iter()
        .find_map(|(key, kind)| lower.contains(key).then_some(kind))
    })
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

/// ペインで稼働中の AI Agent の種別と状態を、プロセスツリーと構造化シグナルから判定する。
///
/// - 種別: プロセスツリーで見つかったエージェント → 構造化シグナルの `kind_hint` → `Unknown`
///   （Hook を持つ `claude -p` を内部で動かす `agy` 等で、外側の種別を優先するためプロセスが先）
/// - 状態: 構造化シグナル（Hook / `agent-report` / OSC 7501）があればそれ。無ければ子プロセスが動いている
///   か、出力が `AGENT_RUNNING_GRACE` 以内に変わっていれば Running、それ以外は Waiting
/// - エージェントのプロセスも構造化シグナルも無ければ `None`（シェルに戻った・終了した）
///
/// `summary_fallback`（画面の最終行等）は一覧の表示文にだけ使い、判定には使わない
pub fn detect_pane_agent(
    procs: &[ProcessInfo],
    shell_pid: Option<u32>,
    osc_status: Option<&OscAgentState>,
    text_hash: u64,
    summary_fallback: Option<&str>,
    now_ms: u64,
    prev: Option<&PaneAgentState>,
) -> Option<PaneAgentState> {
    let agent = shell_pid.and_then(|pid| detect_agent_from_processes(procs, pid));
    let kind = agent.map(|a| a.kind).or_else(|| {
        let osc = osc_status?;
        Some(
            osc.kind_hint
                .as_deref()
                .and_then(agent_kind_from_hint)
                .unwrap_or(AgentKind::Unknown),
        )
    })?;

    let last_changed_ms = match prev {
        Some(p) if p.kind == kind && p.last_hash == text_hash => p.last_changed_ms,
        _ => now_ms,
    };
    let summary = |preferred: Option<&str>| {
        preferred
            .filter(|m| !m.trim().is_empty())
            .or(summary_fallback)
            .map(|s| truncate_summary(s, 44))
            .unwrap_or_default()
    };

    if let Some(osc) = osc_status {
        return Some(PaneAgentState {
            kind,
            // 報告された done は「終わって入力待ち」。DONE 表示は見ていないペインだけに付け、見たら WAIT に戻す（アプリ側）
            status: match osc.status {
                AgentStatus::Done => AgentStatus::Waiting,
                s => s,
            },
            summary: summary(osc.message.as_deref()),
            last_hash: text_hash,
            last_changed_ms,
            structured: true,
        });
    }

    let busy = agent.is_some_and(|a| a.busy);
    let recently_changed =
        now_ms.saturating_sub(last_changed_ms) < AGENT_RUNNING_GRACE.as_millis() as u64;
    Some(PaneAgentState {
        kind,
        status: if busy || recently_changed {
            AgentStatus::Running
        } else {
            AgentStatus::Waiting
        },
        summary: summary(None),
        last_hash: text_hash,
        last_changed_ms,
        structured: false,
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    const SHELL: u32 = 100;

    fn p(pid: u32, ppid: u32, name: &str, cmdline: &[&str]) -> ProcessInfo {
        ProcessInfo {
            pid,
            ppid,
            name: name.to_string(),
            cmdline: cmdline.iter().map(|s| s.to_string()).collect(),
        }
    }

    /// 端末 → zsh(100) → 与えたプロセス群
    fn tree(rest: &[ProcessInfo]) -> Vec<ProcessInfo> {
        let mut v = vec![
            p(1, 0, "launchd", &["/sbin/launchd"]),
            p(SHELL, 1, "zsh", &["-zsh"]),
            // 別ペインのエージェントは拾わない
            p(900, 1, "zsh", &["-zsh"]),
            p(901, 900, "codex", &["codex"]),
        ];
        v.extend_from_slice(rest);
        v
    }

    fn kind_of(rest: &[ProcessInfo]) -> Option<AgentKind> {
        detect_agent_from_processes(&tree(rest), SHELL).map(|a| a.kind)
    }

    fn detect(
        procs: &[ProcessInfo],
        osc: Option<&OscAgentState>,
        hash: u64,
        last_line: &str,
        now_ms: u64,
        prev: Option<&PaneAgentState>,
    ) -> Option<PaneAgentState> {
        detect_pane_agent(procs, Some(SHELL), osc, hash, Some(last_line), now_ms, prev)
    }

    #[test]
    fn detects_each_agent_from_process_name_or_runtime_script() {
        let cases: Vec<(Vec<ProcessInfo>, AgentKind)> = vec![
            (vec![p(200, SHELL, "agy", &["agy"])], AgentKind::Antigravity),
            (
                vec![p(
                    200,
                    SHELL,
                    "antigravity",
                    &["/Users/me/.local/share/mise/installs/antigravity-cli/latest/antigravity"],
                )],
                AgentKind::Antigravity,
            ),
            (
                vec![p(200, SHELL, "claude", &["claude"])],
                AgentKind::ClaudeCode,
            ),
            // ネイティブ版は実行ファイルが版番号の名前でも argv[0] は claude
            (
                vec![p(200, SHELL, "2.1.322", &["claude", "--resume"])],
                AgentKind::ClaudeCode,
            ),
            (
                vec![p(200, SHELL, "node", &["node", "/opt/homebrew/bin/claude"])],
                AgentKind::ClaudeCode,
            ),
            (
                vec![p(
                    200,
                    SHELL,
                    "node",
                    &[
                        "node",
                        "--no-warnings",
                        "/usr/lib/node_modules/@anthropic-ai/claude-code/cli.js",
                    ],
                )],
                AgentKind::ClaudeCode,
            ),
            (vec![p(200, SHELL, "codex", &["codex"])], AgentKind::Codex),
            (
                vec![p(
                    200,
                    SHELL,
                    "node",
                    &["node", "/usr/lib/node_modules/@openai/codex/bin/codex.js"],
                )],
                AgentKind::Codex,
            ),
            (
                vec![p(200, SHELL, "node", &["node", "/opt/homebrew/bin/gemini"])],
                AgentKind::GeminiCli,
            ),
            (
                vec![p(
                    200,
                    SHELL,
                    "node",
                    &[
                        "node",
                        "/n/lib/node_modules/@google/gemini-cli/bundle/gemini.js",
                    ],
                )],
                AgentKind::GeminiCli,
            ),
            (
                vec![p(200, SHELL, "opencode", &["opencode"])],
                AgentKind::OpenCode,
            ),
            (
                vec![p(200, SHELL, "python3.12", &["python3", "-m", "aider"])],
                AgentKind::Aider,
            ),
            (
                vec![p(200, SHELL, "copilot", &["copilot"])],
                AgentKind::Copilot,
            ),
            (
                vec![p(200, SHELL, "claude.exe", &[])],
                AgentKind::ClaudeCode,
            ),
        ];
        for (rest, expected) in cases {
            assert_eq!(kind_of(&rest), Some(expected), "{rest:?}");
        }
    }

    #[test]
    fn plain_shell_commands_mentioning_agent_names_are_not_agents() {
        for rest in [
            vec![],
            vec![p(200, SHELL, "vim", &["vim", "claude.md"])],
            vec![p(200, SHELL, "cat", &["cat", "/work/codex/gemini.txt"])],
            vec![p(200, SHELL, "node", &["node", "/work/claude/server.js"])],
            vec![p(
                200,
                SHELL,
                "git",
                &["git", "commit", "-m", "antigravity"],
            )],
        ] {
            assert_eq!(kind_of(&rest), None, "{rest:?}");
        }
    }

    #[test]
    fn outermost_agent_wins_when_antigravity_runs_claude_internally() {
        let procs = tree(&[
            p(200, SHELL, "agy", &["agy"]),
            p(
                300,
                200,
                "claude",
                &["claude", "-p", "--permission-mode", "acceptEdits"],
            ),
        ]);
        let agent = detect_agent_from_processes(&procs, SHELL).unwrap();
        assert_eq!(agent.kind, AgentKind::Antigravity);
        assert_eq!(agent.pid, 200);
        // 中で別のエージェントが動いている = agy は作業中
        assert!(agent.busy);

        // 中の claude の Hook が `--agent claude` で報告してきても、ペインの種別は agy のまま
        let hook = OscAgentState {
            status: AgentStatus::Running,
            message: None,
            kind_hint: Some("claude".to_string()),
        };
        let state = detect(&procs, Some(&hook), 1, "Claude Code v2", 1000, None).unwrap();
        assert_eq!(state.kind, AgentKind::Antigravity);
        assert_eq!(state.status, AgentStatus::Running);
        assert!(state.structured);
    }

    #[test]
    fn screen_text_never_changes_detected_kind() {
        let procs = tree(&[p(200, SHELL, "agy", &["agy"])]);
        for line in [
            "shift+tab to cycle",
            "Claude Code v1.0",
            "OpenAI Codex",
            "100% context left · tab to queue",
            "Gemini CLI",
        ] {
            let state = detect(&procs, None, 2, line, 1000, None).unwrap();
            assert_eq!(state.kind, AgentKind::Antigravity, "{line}");
        }
        // エージェントのプロセスが無ければ、画面にエージェントらしい文言があっても検出しない
        let shell_only = tree(&[]);
        for line in ["shift+tab to cycle", "Claude Code v1.0", "⠋ Thinking..."] {
            assert_eq!(
                detect(&shell_only, None, 3, line, 1000, None),
                None,
                "{line}"
            );
        }
    }

    #[test]
    fn agent_disappears_when_process_exits_even_if_screen_keeps_old_text() {
        let running = tree(&[p(200, SHELL, "claude", &["claude"])]);
        let state = detect(&running, None, 10, "✻ Brewing…", 1000, None).unwrap();
        assert_eq!(state.kind, AgentKind::ClaudeCode);

        // /quit 後: zsh だけが残る。画面には Claude の文字が残っていても消える
        let exited = tree(&[]);
        assert_eq!(
            detect(&exited, None, 10, "Claude Code v1.0", 5000, Some(&state)),
            None
        );
        // PID が分からないペイン（古い server 等）も、構造化シグナルが無ければ出さない
        assert_eq!(
            detect_pane_agent(&running, None, None, 10, None, 1000, None),
            None
        );
    }

    #[test]
    fn exec_replaced_shell_is_itself_detected() {
        let procs = vec![p(SHELL, 1, "claude", &["claude"])];
        assert_eq!(
            detect_agent_from_processes(&procs, SHELL).map(|a| a.kind),
            Some(AgentKind::ClaudeCode)
        );
    }

    #[test]
    fn child_tool_process_under_agent_means_running_even_without_output() {
        for tool in [
            vec![p(300, 200, "cargo", &["cargo", "test"])],
            vec![p(300, 200, "git", &["git", "status"])],
            vec![
                p(
                    300,
                    200,
                    "zsh",
                    &["/bin/zsh", "-c", "-l", "eval 'cargo build'"],
                ),
                p(301, 300, "cargo", &["cargo", "build"]),
            ],
        ] {
            let mut rest = vec![p(200, SHELL, "claude", &["claude"])];
            rest.extend(tool.clone());
            let procs = tree(&rest);
            let first = detect(&procs, None, 20, "x", 1000, None).unwrap();
            // 出力が止まって AGENT_RUNNING_GRACE を過ぎても、子プロセスがいる間は Running
            let later = detect(&procs, None, 20, "x", 60_000, Some(&first)).unwrap();
            assert_eq!(later.status, AgentStatus::Running, "{tool:?}");
            assert!(!later.structured);
        }
    }

    #[test]
    fn resident_helpers_and_same_kind_wrappers_do_not_count_as_busy() {
        let procs = tree(&[
            // node ラッパー → ネイティブ本体
            p(200, SHELL, "node", &["node", "/opt/homebrew/bin/codex"]),
            p(201, 200, "codex", &["/opt/homebrew/lib/codex/codex"]),
            // MCP サーバー群（配下の子も含めて常駐）
            p(210, 201, "node", &["npm exec @playwright/mcp@latest"]),
            p(211, 210, "chrome-devtools-mcp", &["chrome-devtools-mcp"]),
            p(
                212,
                201,
                "python3.12",
                &["/x/bin/python", "/x/bin/serena", "start-mcp-server"],
            ),
            p(213, 201, "node", &["node", "/work/tools/server.js"]),
        ]);
        let agent = detect_agent_from_processes(&procs, SHELL).unwrap();
        assert_eq!(agent.kind, AgentKind::Codex);
        assert_eq!(agent.pid, 200);
        assert!(!agent.busy);
    }

    #[test]
    fn output_change_keeps_running_within_grace_then_waits() {
        let procs = tree(&[p(200, SHELL, "gemini", &["gemini"])]);
        let started = detect(&procs, None, 30, "a", 1000, None).unwrap();
        assert_eq!(started.status, AgentStatus::Running);

        let within = detect(&procs, None, 30, "a", 3000, Some(&started)).unwrap();
        assert_eq!(within.status, AgentStatus::Running);

        let idle = detect(&procs, None, 30, "a", 4000, Some(&within)).unwrap();
        assert_eq!(idle.status, AgentStatus::Waiting);
        assert!(!idle.structured);
        // 静止したままなら Waiting を維持（Ask には推測しない）
        let still = detect(&procs, None, 30, "a", 60_000, Some(&idle)).unwrap();
        assert_eq!(still.status, AgentStatus::Waiting);

        // 出力が変わったら再び Running
        let changed = detect(&procs, None, 31, "b", 61_000, Some(&still)).unwrap();
        assert_eq!(changed.status, AgentStatus::Running);
    }

    #[test]
    fn structured_signal_overrides_process_state_and_sets_structured_flag() {
        let busy = tree(&[
            p(200, SHELL, "claude", &["claude"]),
            p(300, 200, "cargo", &["cargo", "test"]),
        ]);
        for status in [
            AgentStatus::Running,
            AgentStatus::Ask,
            AgentStatus::Waiting,
            AgentStatus::Done,
        ] {
            let osc = OscAgentState {
                status,
                message: Some("今日の予定を立てています".to_string()),
                kind_hint: None,
            };
            let state = detect(&busy, Some(&osc), 40, "last", 1000, None).unwrap();
            assert!(state.structured, "{status:?}");
            assert_eq!(state.kind, AgentKind::ClaudeCode);
            assert_eq!(state.summary, "今日の予定を立てています");
            // 報告された done は「終わって入力待ち」として Waiting で返す（DONE 表示はアプリ側）
            let expected = if status == AgentStatus::Done {
                AgentStatus::Waiting
            } else {
                status
            };
            assert_eq!(state.status, expected);

            // 報告が解除されたらプロセス判定に戻り structured も外れる
            let fallback = detect(&busy, None, 40, "last", 1500, Some(&state)).unwrap();
            assert!(!fallback.structured);
            assert_eq!(fallback.status, AgentStatus::Running);
            assert_eq!(fallback.summary, "last");
        }
    }

    #[test]
    fn structured_signal_without_agent_process_uses_kind_hint_or_unknown() {
        let shell_only = tree(&[]);
        let hinted = OscAgentState {
            status: AgentStatus::Ask,
            message: None,
            kind_hint: Some("Claude Code".to_string()),
        };
        let state = detect(&shell_only, Some(&hinted), 50, "ssh host", 1000, None).unwrap();
        assert_eq!(state.kind, AgentKind::ClaudeCode);
        assert_eq!(state.status, AgentStatus::Ask);
        assert_eq!(state.summary, "ssh host");

        let bare = OscAgentState {
            status: AgentStatus::Running,
            message: None,
            kind_hint: None,
        };
        let state = detect(&shell_only, Some(&bare), 51, "", 1000, None).unwrap();
        assert_eq!(state.kind, AgentKind::Unknown);
        assert_eq!(state.kind.label(), "AI Agent");
    }

    #[test]
    fn agent_kind_hints_from_hooks_and_osc() {
        for (hint, expected) in [
            ("claude", Some(AgentKind::ClaudeCode)),
            ("Claude Code", Some(AgentKind::ClaudeCode)),
            ("agy", Some(AgentKind::Antigravity)),
            ("OpenAI Codex", Some(AgentKind::Codex)),
            ("gemini-cli", Some(AgentKind::GeminiCli)),
            ("my-bot", None),
        ] {
            assert_eq!(agent_kind_from_hint(hint), expected, "{hint}");
        }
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
}
