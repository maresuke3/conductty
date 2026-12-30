//! `conductty <subcommand>` の CLI（一方向依存: `main.rs` -> `cli` -> {`agent_integration`, `theme_picker`, `updater`}）。
//! 起動中の conductty / mux サーバーへ IPC で依頼するか、設定ファイルを書き換える

mod agent_integration;
mod theme_picker;
mod updater;

use std::path::PathBuf;
use std::process::Command;

use term_core::config::{AppConfig, find_theme};
use term_core::layout::PaneId;
use term_core::sanitize::clean_display_text;
use term_mux::{MuxRequest, MuxResponse, SpawnKind, ipc_addr, mux_server_addr, send_request};

fn send_ipc_with_wsl_fallback(
    args: &[String],
    req: &MuxRequest,
    rt: &tokio::runtime::Runtime,
) -> Result<MuxResponse, String> {
    if std::env::var_os("CONDUCTTY_MUX_ADDR").is_some() {
        return rt.block_on(send_request(&mux_server_addr(), req));
    }
    if std::env::var_os("CONDUCTTY_IPC_ADDR").is_some() {
        return rt.block_on(send_request(&ipc_addr(), req));
    }
    if let Ok(resp) = rt.block_on(send_request(&mux_server_addr(), req)) {
        return Ok(resp);
    }
    match rt.block_on(send_request(&ipc_addr(), req)) {
        Ok(resp) => Ok(resp),
        Err(err) if cfg!(target_os = "linux") && std::env::var_os("WSL_DISTRO_NAME").is_some() => {
            // WSL2 上で Windows 版 conductty.exe が動いている場合、PATH 上の Windows 側バイナリへフォワードする
            if let Ok(status) = Command::new("conductty.exe").args(&args[1..]).status() {
                std::process::exit(status.code().unwrap_or(1));
            }
            Err(err)
        }
        Err(err) => Err(err),
    }
}

fn print_cli_help() {
    println!(
        "conductty CLI subcommands:
  panes | pane list                 List all panes
  spaces | space list               List all spaces (workspaces)
  agents | agent list               List detected AI agents and statuses
  capture <pane_id>                 Print visible text of a pane
  send <pane_id> <text>             Send keys/command to a pane
  broadcast <text>                  Broadcast keys/command to all panes
  split [--right | --down]          Split focused pane
  new-tab                           Create a new tab
  new-space [name]                  Create a new space (workspace)
  focus <pane_id>                   Focus a pane
  rename-tab <name>                 Rename the active tab (empty to reset)
  rename-pane <pane_id> <name>      Rename a pane (empty to reset)
  kill-pane <pane_id>               Close a pane
  kill-space <idx_or_name>          Close a space (except Master Space)
  agent-report [--pane <id>] --status <run|ask|wait|done|clear> [--summary <text>] [--agent <name>]
                                    Report AI agent status (defaults to $CONDUCTTY_PANE_ID)
  integration <install|uninstall> <claude|antigravity> [--path <file>]
                                    Add/remove AI agent hooks in ~/.claude/settings.json or ~/.gemini/config/hooks.json
  theme [list]                      Pick a theme with live preview (plain list when piped)
  theme <name>                      Save theme to config and apply it to running conductty
  preview <path>                    Preview a Markdown (.md) or PDF (.pdf) file in the right drawer
  update [--check] [--force]        Update conductty from the latest GitHub release
  version | --version | -V          Print version"
    );
}

fn send_cli_action_ok(
    args: &[String],
    req: &MuxRequest,
    rt: &tokio::runtime::Runtime,
    ok_msg: &str,
) -> i32 {
    match send_ipc_with_wsl_fallback(args, req, rt) {
        Ok(MuxResponse::Ok { .. }) | Ok(MuxResponse::State { .. }) => {
            println!("{ok_msg}");
            0
        }
        Ok(MuxResponse::Error { message }) => {
            eprintln!("error: {}", clean_display_text(&message));
            1
        }
        Ok(other) => {
            eprintln!("unexpected response: {other:?}");
            1
        }
        Err(err) => {
            eprintln!("{err}");
            1
        }
    }
}

fn run_theme_cli(args: &[String], rt: &tokio::runtime::Runtime) -> i32 {
    // `conductty theme Tokyo Night Storm` のように引用符なしの複数語も受け付ける
    let name = args[2..].join(" ");
    let canonical = if name.is_empty() || name == "list" {
        use std::io::IsTerminal;
        let current = AppConfig::load().appearance.theme;
        if !(cfg!(unix) && std::io::stdin().is_terminal() && std::io::stdout().is_terminal()) {
            theme_picker::print_list(&current);
            return 0;
        }
        // ライブプレビュー: conductty 未起動なら接続失敗を無視して色見本だけで操作できる
        let preview = |theme: &str| {
            let req = MuxRequest::SetTheme {
                theme: theme.to_string(),
            };
            let _ = rt.block_on(send_request(&ipc_addr(), &req));
        };
        match theme_picker::run(&current, &preview) {
            Ok(Some(selected)) => selected.to_string(),
            result => {
                preview(&current);
                if let Err(err) = result {
                    eprintln!("error: {err}");
                    return 1;
                }
                println!("theme unchanged: {current}");
                return 0;
            }
        }
    } else {
        let Some((canonical, _)) = find_theme(&name) else {
            eprintln!("error: unknown theme: {name}");
            theme_picker::print_list(&AppConfig::load().appearance.theme);
            return 1;
        };
        canonical
    };
    match AppConfig::save_theme_to_config(&canonical) {
        Ok(path) => println!("saved theme \"{canonical}\" to {}", path.display()),
        Err(err) => {
            eprintln!("error: {err}");
            return 1;
        }
    }
    // テーマは GUI 側で描画するため、mux サーバーを経由せず GUI の IPC に直接送る
    let req = MuxRequest::SetTheme { theme: canonical };
    match rt.block_on(send_request(&ipc_addr(), &req)) {
        Ok(MuxResponse::Ok { .. }) => println!("applied to running conductty"),
        Ok(MuxResponse::Error { message }) => {
            eprintln!(
                "warning: running conductty did not apply the theme: {}",
                clean_display_text(&message)
            )
        }
        Ok(other) => eprintln!("warning: unexpected response: {other:?}"),
        Err(_) => println!("conductty is not running; the theme will be used on next launch"),
    }
    0
}

fn run_preview_cli(args: &[String], rt: &tokio::runtime::Runtime) -> i32 {
    let Some(raw) = args.get(2) else {
        eprintln!("usage: conductty preview <path>");
        return 2;
    };
    let path_str = match normalize_preview_arg(raw) {
        Ok(p) => p,
        Err(err) => {
            eprintln!("error: {err}");
            return 1;
        }
    };
    // プレビューは GUI 側で描画するため、mux サーバーを経由せず GUI の IPC に直接送る
    let req = MuxRequest::PreviewFile { path: path_str };
    match rt.block_on(send_request(&ipc_addr(), &req)) {
        Ok(MuxResponse::Ok { .. }) => {
            println!("opened preview");
            0
        }
        Ok(MuxResponse::Error { message }) => {
            eprintln!("error: {}", clean_display_text(&message));
            1
        }
        Ok(other) => {
            eprintln!("unexpected response: {other:?}");
            1
        }
        Err(err) => {
            if cfg!(target_os = "linux")
                && std::env::var_os("WSL_DISTRO_NAME").is_some()
                && let Ok(status) = Command::new("conductty.exe").args(&args[1..]).status()
            {
                return status.code().unwrap_or(1);
            }
            eprintln!("error: {err}");
            1
        }
    }
}

fn normalize_preview_arg(raw: &str) -> Result<String, String> {
    let trimmed = raw.trim();
    if trimmed.is_empty() {
        return Err("preview path is empty".to_string());
    }
    if trimmed.starts_with("file://") {
        return Ok(trimmed.to_string());
    }
    let path = PathBuf::from(trimmed);
    let abs = if path.is_absolute() || trimmed.starts_with("~/") || trimmed.starts_with("~\\") {
        path
    } else {
        std::env::current_dir()
            .map_err(|e| format!("failed to resolve current directory: {e}"))?
            .join(path)
    };
    Ok(abs.to_string_lossy().into_owned())
}

pub fn run_cli_subcommand(args: &[String], rt: &tokio::runtime::Runtime) -> Option<i32> {
    let sub = args.get(1)?.as_str();
    let sub2 = args.get(2).map(String::as_str);
    match (sub, sub2) {
        ("help" | "--help" | "-h", _) => {
            print_cli_help();
            Some(0)
        }
        ("version" | "--version" | "-V", _) => {
            updater::print_version();
            Some(0)
        }
        ("update", _) => Some(updater::run(&args[2..])),
        ("theme", _) => Some(run_theme_cli(args, rt)),
        ("preview", _) => Some(run_preview_cli(args, rt)),
        ("panes", _) | ("pane", Some("list")) => {
            match send_ipc_with_wsl_fallback(args, &MuxRequest::ListPanes, rt) {
                Ok(MuxResponse::Panes { panes }) => {
                    for p in panes {
                        let mark = if p.focused { " *" } else { "" };
                        let name_suffix = p
                            .name
                            .as_deref()
                            .map(|n| format!(" ({})", clean_display_text(n)))
                            .unwrap_or_default();
                        println!(
                            "[{}] {} / Tab {}{}{}",
                            p.pane_id,
                            clean_display_text(&p.workspace),
                            p.tab_index,
                            name_suffix,
                            mark
                        );
                    }
                    Some(0)
                }
                Ok(other) => {
                    eprintln!("unexpected response: {other:?}");
                    Some(1)
                }
                Err(err) => {
                    eprintln!("{err}");
                    Some(1)
                }
            }
        }
        ("spaces", _) | ("space", Some("list")) => {
            match send_ipc_with_wsl_fallback(args, &MuxRequest::ListSpaces, rt) {
                Ok(MuxResponse::Spaces { spaces }) => {
                    for s in spaces {
                        let mark = if s.active { " *" } else { "" };
                        println!(
                            "[{}] {} ({} tabs, {} panes){}",
                            s.index,
                            clean_display_text(&s.name),
                            s.tabs,
                            s.panes,
                            mark
                        );
                    }
                    Some(0)
                }
                Ok(other) => {
                    eprintln!("unexpected response: {other:?}");
                    Some(1)
                }
                Err(err) => {
                    eprintln!("{err}");
                    Some(1)
                }
            }
        }
        ("agents", _) | ("agent", Some("list")) => {
            match send_ipc_with_wsl_fallback(args, &MuxRequest::ListAgents, rt) {
                Ok(MuxResponse::Agents { agents }) => {
                    if agents.is_empty() {
                        println!("no active agents detected");
                    } else {
                        for a in agents {
                            println!(
                                "[{}] {} ({}) - {} / Tab {} | {}",
                                a.pane_id,
                                clean_display_text(&a.kind),
                                clean_display_text(&a.status),
                                clean_display_text(&a.workspace),
                                a.tab_index,
                                clean_display_text(&a.summary)
                            );
                        }
                    }
                    Some(0)
                }
                Ok(other) => {
                    eprintln!("unexpected response: {other:?}");
                    Some(1)
                }
                Err(err) => {
                    eprintln!("{err}");
                    Some(1)
                }
            }
        }
        ("capture", _) => {
            let Some(pane_str) = args.get(2) else {
                eprintln!("usage: conductty capture <pane_id>");
                return Some(2);
            };
            let Ok(pane_id) = pane_str.parse::<PaneId>() else {
                eprintln!("invalid pane_id: {pane_str}");
                return Some(2);
            };
            match send_ipc_with_wsl_fallback(args, &MuxRequest::CapturePane { pane_id }, rt) {
                Ok(MuxResponse::Captured { text, .. }) => {
                    let lines: Vec<String> = text.lines().map(clean_display_text).collect();
                    println!("{}", lines.join("\n"));
                    Some(0)
                }
                Ok(MuxResponse::Error { message }) => {
                    eprintln!("error: {}", clean_display_text(&message));
                    Some(1)
                }
                Ok(other) => {
                    eprintln!("unexpected response: {other:?}");
                    Some(1)
                }
                Err(err) => {
                    eprintln!("{err}");
                    Some(1)
                }
            }
        }
        ("split", _) => {
            let kind = match sub2 {
                Some("--down") | Some("-d") | Some("down") => SpawnKind::SplitDown,
                _ => SpawnKind::SplitRight,
            };
            Some(send_cli_action_ok(
                args,
                &MuxRequest::SpawnPane { kind },
                rt,
                "pane split",
            ))
        }
        ("new-tab", _) => Some(send_cli_action_ok(
            args,
            &MuxRequest::SpawnPane {
                kind: SpawnKind::NewTab,
            },
            rt,
            "created new tab",
        )),
        ("new-space" | "new-workspace", _) => {
            let req = MuxRequest::SpawnPane {
                kind: SpawnKind::NewWorkspace,
            };
            match send_ipc_with_wsl_fallback(args, &req, rt) {
                Ok(MuxResponse::State { manager, .. }) => {
                    let new_idx = manager.workspaces.len().saturating_sub(1);
                    if let Some(name) = args.get(2) {
                        let _ = send_ipc_with_wsl_fallback(
                            args,
                            &MuxRequest::RenameWorkspace {
                                idx: new_idx,
                                name: name.clone(),
                            },
                            rt,
                        );
                    }
                    println!("created space [{new_idx}]");
                    Some(0)
                }
                Ok(MuxResponse::Ok { .. }) => {
                    if let Some(name) = args.get(2)
                        && let Ok(MuxResponse::Spaces { spaces }) =
                            send_ipc_with_wsl_fallback(args, &MuxRequest::ListSpaces, rt)
                    {
                        let new_idx = spaces.len().saturating_sub(1);
                        let _ = send_ipc_with_wsl_fallback(
                            args,
                            &MuxRequest::RenameWorkspace {
                                idx: new_idx,
                                name: name.clone(),
                            },
                            rt,
                        );
                    }
                    println!("created new space");
                    Some(0)
                }
                Ok(MuxResponse::Error { message }) => {
                    eprintln!("error: {}", clean_display_text(&message));
                    Some(1)
                }
                Ok(other) => {
                    eprintln!("unexpected response: {other:?}");
                    Some(1)
                }
                Err(err) => {
                    eprintln!("{err}");
                    Some(1)
                }
            }
        }
        ("focus", _) => {
            let Some(pane_str) = args.get(2) else {
                eprintln!("usage: conductty focus <pane_id>");
                return Some(2);
            };
            let Ok(pane_id) = pane_str.parse::<PaneId>() else {
                eprintln!("invalid pane_id: {pane_str}");
                return Some(2);
            };
            Some(send_cli_action_ok(
                args,
                &MuxRequest::FocusPane { pane_id },
                rt,
                &format!("focused pane {pane_id}"),
            ))
        }
        ("rename-tab", _) => {
            let name = args.get(2).cloned().unwrap_or_default();
            match send_ipc_with_wsl_fallback(args, &MuxRequest::ListSpaces, rt) {
                Ok(MuxResponse::Spaces { spaces }) => {
                    let ws_idx = spaces.iter().position(|s| s.active).unwrap_or(0);
                    Some(send_cli_action_ok(
                        args,
                        &MuxRequest::RenameTab {
                            ws_idx,
                            tab_idx: 0,
                            name,
                        },
                        rt,
                        "renamed tab",
                    ))
                }
                Ok(other) => {
                    eprintln!("unexpected response: {other:?}");
                    Some(1)
                }
                Err(err) => {
                    eprintln!("{err}");
                    Some(1)
                }
            }
        }
        ("rename-pane", _) => {
            let Some(pane_str) = args.get(2) else {
                eprintln!("usage: conductty rename-pane <pane_id> <name>");
                return Some(2);
            };
            let Ok(pane_id) = pane_str.parse::<PaneId>() else {
                eprintln!("invalid pane_id: {pane_str}");
                return Some(2);
            };
            let name = args.get(3).cloned().unwrap_or_default();
            Some(send_cli_action_ok(
                args,
                &MuxRequest::RenamePane { pane_id, name },
                rt,
                &format!("renamed pane {pane_id}"),
            ))
        }
        ("kill-pane", _) => {
            let Some(pane_str) = args.get(2) else {
                eprintln!("usage: conductty kill-pane <pane_id>");
                return Some(2);
            };
            let Ok(pane_id) = pane_str.parse::<PaneId>() else {
                eprintln!("invalid pane_id: {pane_str}");
                return Some(2);
            };
            Some(send_cli_action_ok(
                args,
                &MuxRequest::ClosePane { pane_id },
                rt,
                &format!("killed pane {pane_id}"),
            ))
        }
        ("kill-space" | "kill-workspace", _) => {
            let Some(target) = args.get(2) else {
                eprintln!("usage: conductty kill-space <index_or_name>");
                return Some(2);
            };
            let idx = if let Ok(n) = target.parse::<usize>() {
                n
            } else {
                match send_ipc_with_wsl_fallback(args, &MuxRequest::ListSpaces, rt) {
                    Ok(MuxResponse::Spaces { spaces }) => {
                        let Some(found) = spaces
                            .into_iter()
                            .find(|s| s.name.eq_ignore_ascii_case(target))
                        else {
                            eprintln!("space not found: {target}");
                            return Some(1);
                        };
                        found.index
                    }
                    Ok(other) => {
                        eprintln!("unexpected response: {other:?}");
                        return Some(1);
                    }
                    Err(err) => {
                        eprintln!("{err}");
                        return Some(1);
                    }
                }
            };
            Some(send_cli_action_ok(
                args,
                &MuxRequest::CloseWorkspace { idx },
                rt,
                &format!("killed space {idx}"),
            ))
        }
        ("send", _) => {
            let Some(pane_str) = args.get(2) else {
                eprintln!("usage: conductty send <pane_id> <text>");
                return Some(2);
            };
            let Ok(pane_id) = pane_str.parse::<PaneId>() else {
                eprintln!("invalid pane_id: {pane_str}");
                return Some(2);
            };
            let raw_text = args.get(3).map(String::as_str).unwrap_or("");
            let text = raw_text
                .replace("\\r\\n", "\r")
                .replace("\\n", "\r")
                .replace("\\r", "\r")
                .replace('\n', "\r");
            let req = MuxRequest::SendKeys {
                pane_id: Some(pane_id),
                text,
                broadcast: false,
            };
            match send_ipc_with_wsl_fallback(args, &req, rt) {
                Ok(MuxResponse::Ok { delivered_to }) => {
                    println!("sent to {delivered_to} pane(s)");
                    Some(0)
                }
                Ok(MuxResponse::Error { message }) => {
                    eprintln!("error: {}", clean_display_text(&message));
                    Some(1)
                }
                Ok(other) => {
                    eprintln!("unexpected response: {other:?}");
                    Some(1)
                }
                Err(err) => {
                    eprintln!("{err}");
                    Some(1)
                }
            }
        }
        ("broadcast", _) => {
            let raw_text = args.get(2).map(String::as_str).unwrap_or("");
            let text = raw_text
                .replace("\\r\\n", "\r")
                .replace("\\n", "\r")
                .replace("\\r", "\r")
                .replace('\n', "\r");
            let req = MuxRequest::SendKeys {
                pane_id: None,
                text,
                broadcast: true,
            };
            match send_ipc_with_wsl_fallback(args, &req, rt) {
                Ok(MuxResponse::Ok { delivered_to }) => {
                    println!("broadcast to {delivered_to} pane(s)");
                    Some(0)
                }
                Ok(other) => {
                    eprintln!("unexpected response: {other:?}");
                    Some(1)
                }
                Err(err) => {
                    eprintln!("{err}");
                    Some(1)
                }
            }
        }
        ("agent-report", _) => {
            let env_pane = std::env::var("CONDUCTTY_PANE_ID").ok();
            match agent_integration::parse_agent_report_args(&args[2..], env_pane.as_deref()) {
                Ok((pane_id, state)) => Some(send_cli_action_ok(
                    args,
                    &MuxRequest::AgentReport { pane_id, state },
                    rt,
                    "reported",
                )),
                Err(err) => {
                    eprintln!("error: {err}");
                    Some(2)
                }
            }
        }
        ("integration", Some(action @ ("install" | "uninstall"))) => Some(run_integration_cli(
            action == "install",
            args.get(3).map(String::as_str),
            args.get(4..).unwrap_or(&[]),
        )),
        _ => None,
    }
}

#[derive(Clone, Copy)]
enum IntegrationTarget {
    Claude,
    Antigravity,
}

impl IntegrationTarget {
    fn parse(raw: &str) -> Option<Self> {
        match raw {
            "claude" => Some(Self::Claude),
            "antigravity" | "agy" => Some(Self::Antigravity),
            _ => None,
        }
    }

    fn label(self) -> &'static str {
        match self {
            Self::Claude => "Claude Code hooks",
            Self::Antigravity => "Antigravity CLI hooks",
        }
    }

    fn default_path(self, home: &std::ffi::OsStr) -> PathBuf {
        let root = PathBuf::from(home);
        match self {
            Self::Claude => root.join(".claude").join("settings.json"),
            Self::Antigravity => root.join(".gemini").join("config").join("hooks.json"),
        }
    }
}

/// `conductty integration <install|uninstall> <claude|antigravity> [--path <file>]`
fn run_integration_cli(install: bool, target: Option<&str>, extra_args: &[String]) -> i32 {
    let usage =
        "usage: conductty integration <install|uninstall> <claude|antigravity> [--path <file>]";
    let Some(target) = target.and_then(IntegrationTarget::parse) else {
        eprintln!("{usage}");
        return 2;
    };
    let mut custom_path: Option<PathBuf> = None;
    let mut it = extra_args.iter();
    while let Some(arg) = it.next() {
        match arg.as_str() {
            "--path" => {
                let Some(val) = it.next() else {
                    eprintln!("error: --path requires a value");
                    return 2;
                };
                custom_path = Some(PathBuf::from(val));
            }
            _ => {
                eprintln!("{usage}");
                return 2;
            }
        }
    }
    let path = if let Some(p) = custom_path {
        p
    } else {
        let home = if cfg!(target_os = "windows") {
            std::env::var_os("USERPROFILE").or_else(|| std::env::var_os("HOME"))
        } else {
            std::env::var_os("HOME").or_else(|| std::env::var_os("USERPROFILE"))
        };
        let Some(home) = home else {
            eprintln!("error: cannot resolve home directory");
            return 1;
        };
        target.default_path(&home)
    };
    // dotfiles 管理で symlink にしている場合もリンク自体を壊さず実体を書き換える
    let path = std::fs::canonicalize(&path).unwrap_or(path);
    let current = match std::fs::read_to_string(&path) {
        Ok(text) if text.trim().is_empty() => serde_json::json!({}),
        Ok(text) => match serde_json::from_str(&text) {
            Ok(v) => v,
            Err(err) => {
                eprintln!(
                    "error: {} is not valid JSON ({err}); left unchanged",
                    path.display()
                );
                return 1;
            }
        },
        Err(err) if err.kind() == std::io::ErrorKind::NotFound => serde_json::json!({}),
        Err(err) => {
            eprintln!("error: failed to read {}: {err}", path.display());
            return 1;
        }
    };
    let updated = match (target, install) {
        (IntegrationTarget::Claude, true) => {
            agent_integration::install_claude_hooks(current.clone())
        }
        (IntegrationTarget::Claude, false) => {
            agent_integration::uninstall_claude_hooks(current.clone())
        }
        (IntegrationTarget::Antigravity, true) => {
            agent_integration::install_antigravity_hooks(current.clone())
        }
        (IntegrationTarget::Antigravity, false) => {
            agent_integration::uninstall_antigravity_hooks(current.clone())
        }
    };
    let updated = match updated {
        Ok(v) => v,
        Err(err) => {
            eprintln!("error: {err} ({}); left unchanged", path.display());
            return 1;
        }
    };
    let verb = if install { "installed" } else { "uninstalled" };
    let label = target.label();
    if updated == current {
        println!("{label} already {verb}: {}", path.display());
        return 0;
    }
    let mut text = match serde_json::to_string_pretty(&updated) {
        Ok(t) => t,
        Err(err) => {
            eprintln!("error: {err}");
            return 1;
        }
    };
    text.push('\n');
    // 書き込み途中で壊れないよう、一時ファイルに書いてから置き換える（元の権限は引き継ぐ）
    let tmp = path.with_extension("json.conductty-tmp");
    let result = path
        .parent()
        .map_or(Ok(()), std::fs::create_dir_all)
        .and_then(|_| write_private_new(&tmp, &text))
        .and_then(|_| match std::fs::metadata(&path) {
            Ok(meta) => std::fs::set_permissions(&tmp, meta.permissions()),
            Err(_) => Ok(()),
        })
        .and_then(|_| std::fs::rename(&tmp, &path));
    if let Err(err) = result {
        let _ = std::fs::remove_file(&tmp);
        eprintln!("error: failed to write {}: {err}", path.display());
        return 1;
    }
    println!("{label} {verb}: {}", path.display());
    0
}

/// 中身が他ユーザーに見えないよう 0600 で新規作成する（権限はこのあと元ファイルに合わせる）
fn write_private_new(path: &std::path::Path, text: &str) -> std::io::Result<()> {
    let _ = std::fs::remove_file(path);
    let mut opts = std::fs::OpenOptions::new();
    opts.write(true).create_new(true);
    #[cfg(unix)]
    std::os::unix::fs::OpenOptionsExt::mode(&mut opts, 0o600);
    std::io::Write::write_all(&mut opts.open(path)?, text.as_bytes())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn normalize_preview_arg_handles_relative_tilde_and_file_uri() {
        assert_eq!(
            normalize_preview_arg("file:///tmp/a.md").unwrap(),
            "file:///tmp/a.md"
        );
        assert_eq!(normalize_preview_arg("~/doc.pdf").unwrap(), "~/doc.pdf");
        let rel = normalize_preview_arg("README.md").unwrap();
        assert!(PathBuf::from(&rel).is_absolute());
        assert!(rel.ends_with("README.md"));
        assert!(normalize_preview_arg("   ").is_err());
    }

    #[test]
    fn write_private_new_replaces_stale_file_with_owner_only_mode() {
        let dir = std::env::temp_dir().join(format!("conductty-private-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        let tmp = dir.join("settings.json.conductty-tmp");
        std::fs::write(&tmp, "stale").unwrap();
        write_private_new(&tmp, "{}\n").unwrap();
        assert_eq!(std::fs::read_to_string(&tmp).unwrap(), "{}\n");
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            let mode = std::fs::metadata(&tmp).unwrap().permissions().mode();
            assert_eq!(mode & 0o777, 0o600);
        }
        std::fs::remove_dir_all(&dir).unwrap();
    }
}
