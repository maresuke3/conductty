//! `conductty agent-report` と Claude Code / Antigravity CLI Hook 連携の純粋ロジック（ファイル I/O・IPC は main.rs 側）

use serde_json::{Map, Value, json};
use term_core::agent::{OscAgentState, parse_agent_status_word};
use term_core::layout::PaneId;

/// 自分が登録した Hook を見分ける目印（解除時はこれを含むコマンドだけを消す）
const HOOK_MARKER: &str = "conductty agent-report";
/// Antigravity CLI (`hooks.json`) におけるトップレベルのフック名
const ANTIGRAVITY_HOOK_KEY: &str = "conductty";

/// Antigravity CLI の各 Hook イベント: (イベント名, agent-report --status, stdout に返す JSON)
const ANTIGRAVITY_HOOKS: &[(&str, &str, &str)] = &[
    ("SessionStart", "wait", "{}"),
    ("PreInvocation", "run", "{}"),
    ("Stop", "done", r#"{"decision":"allow"}"#),
];

/// (Hook イベント, matcher, 報告する状態)
/// Notification は `idle_prompt`（応答後しばらく放置）で Ask にならないよう、承認・質問の種類だけに絞る
const CLAUDE_HOOKS: &[(&str, Option<&str>, &str)] = &[
    ("UserPromptSubmit", None, "run"),
    ("PermissionRequest", None, "ask"),
    (
        "Notification",
        Some("permission_prompt|elicitation_dialog"),
        "ask",
    ),
    ("Stop", None, "done"),
];

fn claude_hook_command(status: &str) -> String {
    // conductty のペイン外（CONDUCTTY_PANE_ID なし）では何もしない。stdout は Claude の文脈に混ざらないよう捨てる
    format!(
        "[ -n \"$CONDUCTTY_PANE_ID\" ] && {HOOK_MARKER} --status {status} --agent claude >/dev/null 2>&1 || true"
    )
}

/// `agent-report` の引数（サブコマンド名より後）を、報告先ペインと状態（None は解除）に変換する
pub fn parse_agent_report_args(
    args: &[String],
    env_pane: Option<&str>,
) -> Result<(PaneId, Option<OscAgentState>), String> {
    let mut pane: Option<String> = None;
    let mut status: Option<String> = None;
    let mut summary: Option<String> = None;
    let mut agent: Option<String> = None;
    let mut it = args.iter();
    while let Some(arg) = it.next() {
        let slot = match arg.as_str() {
            "--pane" => &mut pane,
            "--status" => &mut status,
            "--summary" => &mut summary,
            "--agent" => &mut agent,
            other => return Err(format!("unknown argument: {other}")),
        };
        *slot = Some(
            it.next()
                .ok_or_else(|| format!("{arg} requires a value"))?
                .clone(),
        );
    }
    let pane_str = pane
        .or_else(|| env_pane.map(str::to_string))
        .ok_or("--pane is required outside a conductty pane (CONDUCTTY_PANE_ID is not set)")?;
    let pane_id = pane_str
        .trim()
        .parse::<PaneId>()
        .map_err(|_| format!("invalid pane id: {pane_str}"))?;
    let status_str = status.ok_or("--status <run|ask|wait|done|clear> is required")?;
    let parsed = parse_agent_status_word(&status_str)
        .ok_or_else(|| format!("unknown status: {status_str} (use run|ask|wait|done|clear)"))?;
    let non_empty = |s: Option<String>| s.filter(|v| !v.trim().is_empty());
    Ok((
        pane_id,
        parsed.map(|status| OscAgentState {
            status,
            message: non_empty(summary),
            kind_hint: non_empty(agent),
        }),
    ))
}

/// settings の `hooks` から conductty の Hook だけを取り除く（他ツールの Hook と未知のキーはそのまま残す）
pub fn uninstall_claude_hooks(mut settings: Value) -> Result<Value, String> {
    let Some(root) = settings.as_object_mut() else {
        return Err("settings.json is not a JSON object".to_string());
    };
    let Some(hooks) = root.get_mut("hooks") else {
        return Ok(settings);
    };
    let hooks = hooks
        .as_object_mut()
        .ok_or("settings.json `hooks` is not a JSON object")?;
    for (event, _, _) in CLAUDE_HOOKS {
        let Some(groups) = hooks.get_mut(*event).and_then(Value::as_array_mut) else {
            continue;
        };
        let before = groups.len();
        let mut removed_any = false;
        for group in groups.iter_mut() {
            if let Some(list) = group.get_mut("hooks").and_then(Value::as_array_mut) {
                let n = list.len();
                list.retain(|h| {
                    !h.get("command")
                        .and_then(Value::as_str)
                        .is_some_and(|c| c.contains(HOOK_MARKER))
                });
                removed_any |= list.len() != n;
            }
        }
        if removed_any {
            groups.retain(|g| {
                g.get("hooks")
                    .and_then(Value::as_array)
                    .is_none_or(|l| !l.is_empty())
            });
        }
        if groups.is_empty() && before > 0 {
            hooks.remove(*event);
        }
    }
    Ok(settings)
}

/// settings の `hooks` に conductty の Hook を登録する（既存分は一度外してから入れ直すので何度実行しても 1 組だけ）
pub fn install_claude_hooks(settings: Value) -> Result<Value, String> {
    let mut settings = uninstall_claude_hooks(settings)?;
    let root = settings
        .as_object_mut()
        .ok_or("settings.json is not a JSON object")?;
    let hooks = root
        .entry("hooks")
        .or_insert_with(|| Value::Object(Map::new()))
        .as_object_mut()
        .ok_or("settings.json `hooks` is not a JSON object")?;
    for (event, matcher, status) in CLAUDE_HOOKS {
        let mut group = json!({
            "hooks": [{ "type": "command", "command": claude_hook_command(status) }]
        });
        if let Some(m) = matcher {
            group["matcher"] = json!(m);
        }
        hooks
            .entry(*event)
            .or_insert_with(|| json!([]))
            .as_array_mut()
            .ok_or_else(|| format!("settings.json `hooks.{event}` is not an array"))?
            .push(group);
    }
    Ok(settings)
}

fn antigravity_hook_command(status: &str, stdout_json: &str) -> String {
    format!(
        "[ -n \"$CONDUCTTY_PANE_ID\" ] && ({HOOK_MARKER} --status {status} --agent antigravity >/dev/null 2>&1 &) ; printf '{stdout_json}'"
    )
}

/// Antigravity CLI (`hooks.json`) から conductty 用の Hook エントリを取り除く（他ツールの設定はそのまま残す）
pub fn uninstall_antigravity_hooks(mut hooks: Value) -> Result<Value, String> {
    let root = hooks
        .as_object_mut()
        .ok_or("hooks.json is not a JSON object")?;
    root.remove(ANTIGRAVITY_HOOK_KEY);
    Ok(hooks)
}

/// Antigravity CLI (`hooks.json`) に conductty 用の Hook を登録する（既存分は上書きするため冪等）
pub fn install_antigravity_hooks(mut hooks: Value) -> Result<Value, String> {
    let root = hooks
        .as_object_mut()
        .ok_or("hooks.json is not a JSON object")?;
    let mut entry = Map::new();
    for (event, status, stdout_json) in ANTIGRAVITY_HOOKS {
        entry.insert(
            (*event).to_string(),
            json!([{
                "type": "command",
                "command": antigravity_hook_command(status, stdout_json),
                "timeout": 5
            }]),
        );
    }
    root.insert(ANTIGRAVITY_HOOK_KEY.to_string(), Value::Object(entry));
    Ok(hooks)
}

#[cfg(test)]
mod tests {
    use super::*;
    use term_core::agent::AgentStatus;

    fn args(list: &[&str]) -> Vec<String> {
        list.iter().map(|s| s.to_string()).collect()
    }

    #[test]
    fn agent_report_args_use_env_pane_and_parse_status() {
        let (pane, state) = parse_agent_report_args(
            &args(&[
                "--status",
                "ask",
                "--summary",
                "承認待ち",
                "--agent",
                "claude",
            ]),
            Some("7"),
        )
        .unwrap();
        assert_eq!(pane, 7);
        let state = state.unwrap();
        assert_eq!(state.status, AgentStatus::Ask);
        assert_eq!(state.message.as_deref(), Some("承認待ち"));
        assert_eq!(state.kind_hint.as_deref(), Some("claude"));

        // --pane は環境変数より優先、clear は状態の解除
        let (pane, state) =
            parse_agent_report_args(&args(&["--pane", "3", "--status", "clear"]), Some("7"))
                .unwrap();
        assert_eq!((pane, state), (3, None));
    }

    #[test]
    fn agent_report_args_reject_missing_or_invalid_values() {
        assert!(parse_agent_report_args(&args(&["--status", "run"]), None).is_err());
        assert!(parse_agent_report_args(&args(&["--status", "nope"]), Some("1")).is_err());
        assert!(parse_agent_report_args(&args(&["--pane", "x", "--status", "run"]), None).is_err());
        assert!(parse_agent_report_args(&args(&["--status"]), Some("1")).is_err());
        assert!(parse_agent_report_args(&args(&[]), Some("1")).is_err());
        assert!(parse_agent_report_args(&args(&["--bogus", "1"]), Some("1")).is_err());
    }

    fn other_tool_settings() -> Value {
        json!({
            "model": "opus",
            "hooks": {
                "Stop": [
                    { "hooks": [{ "type": "command", "command": "other-tool notify" }] }
                ],
                "PreToolUse": [
                    { "matcher": "Bash", "hooks": [{ "type": "command", "command": "guard.sh" }] }
                ]
            }
        })
    }

    fn conductty_commands(settings: &Value) -> Vec<(String, String)> {
        let mut out = Vec::new();
        for (event, groups) in settings["hooks"].as_object().unwrap() {
            for g in groups.as_array().unwrap() {
                for h in g["hooks"].as_array().unwrap() {
                    let cmd = h["command"].as_str().unwrap();
                    if cmd.contains(HOOK_MARKER) {
                        out.push((event.clone(), cmd.to_string()));
                    }
                }
            }
        }
        out
    }

    #[test]
    fn install_adds_all_events_and_keeps_other_hooks() {
        let installed = install_claude_hooks(other_tool_settings()).unwrap();
        assert_eq!(installed["model"], "opus");
        assert_eq!(
            installed["hooks"]["Stop"][0]["hooks"][0]["command"],
            "other-tool notify"
        );
        assert_eq!(
            installed["hooks"]["PreToolUse"][0]["hooks"][0]["command"],
            "guard.sh"
        );
        let ours = conductty_commands(&installed);
        for (event, status) in [
            ("UserPromptSubmit", "run"),
            ("PermissionRequest", "ask"),
            ("Notification", "ask"),
            ("Stop", "done"),
        ] {
            assert!(
                ours.iter().any(|(e, c)| e == event
                    && c.contains(&format!("--status {status}"))
                    && c.contains("CONDUCTTY_PANE_ID")),
                "{event} missing: {ours:?}"
            );
        }
    }

    #[test]
    fn install_is_idempotent() {
        let once = install_claude_hooks(other_tool_settings()).unwrap();
        let twice = install_claude_hooks(once.clone()).unwrap();
        assert_eq!(once, twice);
        assert_eq!(conductty_commands(&twice).len(), CLAUDE_HOOKS.len());
    }

    #[test]
    fn uninstall_restores_original_settings() {
        let installed = install_claude_hooks(other_tool_settings()).unwrap();
        assert_eq!(
            uninstall_claude_hooks(installed).unwrap(),
            other_tool_settings()
        );

        // 空の設定にインストール → 解除しても他のキーを作らない
        let empty = install_claude_hooks(json!({})).unwrap();
        assert_eq!(
            uninstall_claude_hooks(empty).unwrap(),
            json!({ "hooks": {} })
        );
    }

    #[test]
    fn uninstall_keeps_other_hooks_in_the_same_group() {
        let mixed = json!({
            "hooks": {
                "Stop": [{ "hooks": [
                    { "type": "command", "command": "other-tool notify" },
                    { "type": "command", "command": claude_hook_command("done") }
                ]}]
            }
        });
        assert_eq!(
            uninstall_claude_hooks(mixed).unwrap(),
            json!({ "hooks": { "Stop": [{ "hooks": [
                { "type": "command", "command": "other-tool notify" }
            ]}]}})
        );
    }

    #[test]
    fn install_keeps_user_key_order() {
        let original: Value = serde_json::from_str(r#"{"zeta":1,"alpha":2}"#).unwrap();
        let out = serde_json::to_string(&install_claude_hooks(original).unwrap()).unwrap();
        assert!(out.find("zeta") < out.find("alpha"), "{out}");
    }

    #[test]
    fn malformed_settings_are_rejected_instead_of_overwritten() {
        assert!(install_claude_hooks(json!([])).is_err());
        assert!(install_claude_hooks(json!({ "hooks": "nope" })).is_err());
        assert!(install_claude_hooks(json!({ "hooks": { "Stop": {} } })).is_err());
        assert!(uninstall_claude_hooks(json!({ "hooks": 1 })).is_err());
    }

    fn other_antigravity_hooks() -> Value {
        json!({
            "herdr": {
                "PreInvocation": [
                    {
                        "command": "bash '/home/u/.gemini/config/hooks/herdr-agent-state.sh' session",
                        "timeout": 10,
                        "type": "command"
                    }
                ]
            }
        })
    }

    #[test]
    fn antigravity_install_preserves_other_hooks_and_uses_flat_handlers() {
        let installed = install_antigravity_hooks(other_antigravity_hooks()).unwrap();
        assert_eq!(installed["herdr"], other_antigravity_hooks()["herdr"]);

        let ours = installed["conductty"].as_object().unwrap();
        for (event, status, stdout_json) in [
            ("SessionStart", "wait", "{}"),
            ("PreInvocation", "run", "{}"),
            ("Stop", "done", r#"{"decision":"allow"}"#),
        ] {
            let handlers = ours[event].as_array().unwrap();
            assert_eq!(handlers.len(), 1);
            assert!(handlers[0].get("matcher").is_none());
            assert_eq!(handlers[0]["type"], "command");
            assert_eq!(handlers[0]["timeout"], 5);
            let cmd = handlers[0]["command"].as_str().unwrap();
            assert!(cmd.contains("CONDUCTTY_PANE_ID"), "{cmd}");
            assert!(cmd.contains(&format!("--status {status}")), "{cmd}");
            assert!(cmd.contains("--agent antigravity"), "{cmd}");
            assert!(cmd.contains(stdout_json), "{cmd}");
        }
    }

    #[test]
    fn antigravity_install_is_idempotent_and_uninstall_restores_original() {
        let once = install_antigravity_hooks(other_antigravity_hooks()).unwrap();
        let twice = install_antigravity_hooks(once.clone()).unwrap();
        assert_eq!(once, twice);
        assert_eq!(
            uninstall_antigravity_hooks(twice).unwrap(),
            other_antigravity_hooks()
        );
        assert!(install_antigravity_hooks(json!([])).is_err());
        assert!(uninstall_antigravity_hooks(json!("nope")).is_err());
        // 未登録状態で uninstall しても既存設定がそのまま残る
        assert_eq!(
            uninstall_antigravity_hooks(other_antigravity_hooks()).unwrap(),
            other_antigravity_hooks()
        );
    }
}
