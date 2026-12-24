use std::fs::{self, File};
use std::io::{Read, Seek, SeekFrom};
use std::path::{Path, PathBuf};
use std::process::Stdio;
use std::time::{Duration, SystemTime, UNIX_EPOCH};

use serde_json::Value;
use tokio::process::Command;

#[derive(Debug, Clone, PartialEq)]
pub struct AgentUsageQuota {
    pub provider: String,
    pub remaining_percent: f32,
    pub resets_in: Option<String>,
}

#[derive(Debug, Clone, PartialEq)]
pub enum ProviderUsageOutcome {
    Updated(AgentUsageQuota),
    TransientError { rate_limited: bool },
    Unavailable,
}

pub fn merge_agent_usage(
    prev: &[AgentUsageQuota],
    outcomes: &[(&str, ProviderUsageOutcome)],
) -> Vec<AgentUsageQuota> {
    let mut out = Vec::new();
    for (provider, outcome) in outcomes {
        match outcome {
            ProviderUsageOutcome::Updated(q) => out.push(q.clone()),
            ProviderUsageOutcome::TransientError { .. } => {
                if let Some(old) = prev.iter().find(|q| q.provider == *provider) {
                    out.push(old.clone());
                }
            }
            ProviderUsageOutcome::Unavailable => {}
        }
    }
    out
}

pub fn next_usage_fetch_delay(consecutive_errors: u32, rate_limited: bool) -> Duration {
    if consecutive_errors == 0 {
        return Duration::from_secs(60);
    }
    if rate_limited {
        match consecutive_errors {
            1 => Duration::from_secs(180),
            _ => Duration::from_secs(300),
        }
    } else {
        match consecutive_errors {
            1 => Duration::from_secs(120),
            2 => Duration::from_secs(240),
            _ => Duration::from_secs(300),
        }
    }
}

fn home_dir() -> Option<PathBuf> {
    std::env::var_os("HOME").map(PathBuf::from)
}

fn format_duration_secs(secs: i64) -> Option<String> {
    if secs <= 0 {
        return Some("now".to_string());
    }
    let hours = secs / 3600;
    let mins = (secs % 3600) / 60;
    if hours > 0 {
        Some(format!("{hours}h {mins:02}m"))
    } else {
        Some(format!("{mins}m"))
    }
}

fn now_epoch_secs() -> i64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_secs() as i64)
        .unwrap_or(0)
}

pub fn parse_codex_rate_limit_line(line: &str, now_secs: i64) -> Option<AgentUsageQuota> {
    let v: Value = serde_json::from_str(line).ok()?;
    let primary = v
        .pointer("/payload/rate_limits/primary")
        .or_else(|| v.pointer("/rate_limits/primary"))?;
    let used_percent = primary.get("used_percent")?.as_f64()? as f32;
    let resets_at = primary.get("resets_at").and_then(|x| x.as_i64());
    let resets_in = resets_at.and_then(|ts| format_duration_secs(ts - now_secs));
    Some(AgentUsageQuota {
        provider: "Codex".to_string(),
        remaining_percent: (100.0 - used_percent).clamp(0.0, 100.0),
        resets_in,
    })
}

fn find_newest_jsonl(dir: &Path) -> Option<(SystemTime, PathBuf)> {
    let entries = fs::read_dir(dir).ok()?;
    let mut best: Option<(SystemTime, PathBuf)> = None;
    for entry in entries.flatten() {
        let path = entry.path();
        if path.is_dir() {
            if let Some(sub) = find_newest_jsonl(&path)
                && best.as_ref().is_none_or(|b| sub.0 > b.0)
            {
                best = Some(sub);
            }
        } else if path.extension().and_then(|e| e.to_str()) == Some("jsonl")
            && let Ok(meta) = entry.metadata()
            && let Ok(mtime) = meta.modified()
            && best.as_ref().is_none_or(|b| mtime > b.0)
        {
            best = Some((mtime, path));
        }
    }
    best
}

fn collect_codex_5h_usage() -> ProviderUsageOutcome {
    const TAIL_BYTES: u64 = 256 * 1024;
    let Some(home) = home_dir() else {
        return ProviderUsageOutcome::Unavailable;
    };
    let sessions_dir = home.join(".codex").join("sessions");
    let Some((_, newest)) = find_newest_jsonl(&sessions_dir) else {
        return ProviderUsageOutcome::Unavailable;
    };
    let Ok(mut file) = File::open(newest) else {
        return ProviderUsageOutcome::TransientError {
            rate_limited: false,
        };
    };
    let Ok(meta) = file.metadata() else {
        return ProviderUsageOutcome::TransientError {
            rate_limited: false,
        };
    };
    let len = meta.len();
    let start = len.saturating_sub(TAIL_BYTES);
    if file.seek(SeekFrom::Start(start)).is_err() {
        return ProviderUsageOutcome::TransientError {
            rate_limited: false,
        };
    }
    let mut buf = Vec::with_capacity((len - start) as usize);
    if file.read_to_end(&mut buf).is_err() {
        return ProviderUsageOutcome::TransientError {
            rate_limited: false,
        };
    }
    let content = String::from_utf8_lossy(&buf);
    let now_secs = now_epoch_secs();
    for line in content.lines().rev() {
        if let Some(q) = parse_codex_rate_limit_line(line, now_secs) {
            return ProviderUsageOutcome::Updated(q);
        }
    }
    ProviderUsageOutcome::Unavailable
}

fn now_epoch_ms() -> i64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_millis() as i64)
        .unwrap_or(0)
}

#[derive(Debug, Clone, PartialEq, Eq)]
struct ClaudeCredential {
    access_token: String,
    expires_at_ms: Option<i64>,
}

fn parse_claude_credential(raw: &str) -> Option<ClaudeCredential> {
    let v: Value = serde_json::from_str(raw.trim()).ok()?;
    let oauth = v.get("claudeAiOauth")?;
    let access_token = oauth
        .get("accessToken")
        .and_then(|x| x.as_str())
        .filter(|s| !s.is_empty())?
        .to_string();
    let expires_at_ms = oauth.get("expiresAt").and_then(|x| x.as_i64());
    Some(ClaudeCredential {
        access_token,
        expires_at_ms,
    })
}

/// 未期限切れ（有効期限が新しい順）→ 有効期限不明 → 期限切れ（新しい順）の順に並べ、重複トークンを除く
fn pick_claude_credentials(mut candidates: Vec<ClaudeCredential>, now_ms: i64) -> Vec<String> {
    candidates.sort_by_key(|c| match c.expires_at_ms {
        Some(exp) if exp > now_ms => (0, std::cmp::Reverse(exp)),
        None => (1, std::cmp::Reverse(0)),
        Some(exp) => (2, std::cmp::Reverse(exp)),
    });
    let mut out = Vec::with_capacity(candidates.len());
    for cred in candidates {
        if !out.contains(&cred.access_token) {
            out.push(cred.access_token);
        }
    }
    out
}

async fn read_claude_access_tokens() -> Vec<String> {
    let mut candidates = Vec::new();
    if let Some(home) = home_dir() {
        let cred_path = home.join(".claude").join(".credentials.json");
        if let Ok(raw) = fs::read_to_string(cred_path)
            && let Some(cred) = parse_claude_credential(&raw)
        {
            candidates.push(cred);
        }
    }
    if cfg!(target_os = "macos")
        && let Ok(out) = Command::new("security")
            .args([
                "find-generic-password",
                "-s",
                "Claude Code-credentials",
                "-w",
            ])
            .output()
            .await
        && out.status.success()
    {
        let raw = String::from_utf8_lossy(&out.stdout);
        if let Some(cred) = parse_claude_credential(&raw) {
            candidates.push(cred);
        }
    }
    pick_claude_credentials(candidates, now_epoch_ms())
}

pub fn parse_claude_usage_json(raw: &str) -> Option<AgentUsageQuota> {
    let v: Value = serde_json::from_str(raw).ok()?;
    let five_hour = v.get("five_hour")?;
    let utilization = five_hour.get("utilization")?.as_f64()? as f32;
    let resets_at = five_hour
        .get("resets_at")
        .and_then(|x| x.as_str())
        .map(|s| s.chars().take(16).collect::<String>());
    Some(AgentUsageQuota {
        provider: "Claude".to_string(),
        remaining_percent: (100.0 - utilization).clamp(0.0, 100.0),
        resets_in: resets_at,
    })
}

pub fn parse_claude_curl_output(stdout: &str) -> ProviderUsageOutcome {
    let trimmed = stdout.trim_end_matches(['\r', '\n']);
    let (body, code_str) = match trimmed.rsplit_once('\n') {
        Some((b, c)) => (b, c),
        None => ("", trimmed),
    };
    let Ok(status) = code_str.trim().parse::<u16>() else {
        return ProviderUsageOutcome::TransientError {
            rate_limited: false,
        };
    };
    match status {
        200..=299 => match parse_claude_usage_json(body.trim()) {
            Some(q) => ProviderUsageOutcome::Updated(q),
            None => ProviderUsageOutcome::TransientError {
                rate_limited: false,
            },
        },
        429 => ProviderUsageOutcome::TransientError { rate_limited: true },
        401 | 403 => ProviderUsageOutcome::Unavailable,
        _ => ProviderUsageOutcome::TransientError {
            rate_limited: false,
        },
    }
}

async fn collect_claude_5h_usage_with_token(token: &str) -> ProviderUsageOutcome {
    use tokio::io::AsyncWriteExt;
    let Ok(mut child) = Command::new("curl")
        .args([
            "-sS",
            "--max-time",
            "5",
            "-w",
            "\n%{http_code}",
            "-K",
            "-",
            "https://api.anthropic.com/api/oauth/usage",
        ])
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::null())
        .spawn()
    else {
        return ProviderUsageOutcome::TransientError {
            rate_limited: false,
        };
    };
    if let Some(mut stdin) = child.stdin.take() {
        let safe_tok = token.replace(['\r', '\n', '"'], "");
        let cfg = format!(
            "header = \"Authorization: Bearer {safe_tok}\"\nheader = \"anthropic-beta: oauth-2025-04-20\"\n"
        );
        let _ = stdin.write_all(cfg.as_bytes()).await;
    }
    let Ok(out) = child.wait_with_output().await else {
        return ProviderUsageOutcome::TransientError {
            rate_limited: false,
        };
    };
    if !out.status.success() {
        return ProviderUsageOutcome::TransientError {
            rate_limited: false,
        };
    }
    let stdout = String::from_utf8_lossy(&out.stdout);
    parse_claude_curl_output(&stdout)
}

async fn collect_claude_5h_usage() -> ProviderUsageOutcome {
    let tokens = read_claude_access_tokens().await;
    if tokens.is_empty() {
        return ProviderUsageOutcome::Unavailable;
    }
    let mut last = ProviderUsageOutcome::Unavailable;
    for token in tokens {
        let outcome = collect_claude_5h_usage_with_token(&token).await;
        match outcome {
            ProviderUsageOutcome::Updated(_) => return outcome,
            ProviderUsageOutcome::Unavailable
            | ProviderUsageOutcome::TransientError { rate_limited: true } => {
                last = outcome;
            }
            ProviderUsageOutcome::TransientError {
                rate_limited: false,
            } => {
                return outcome;
            }
        }
    }
    last
}

pub async fn collect_5h_usage() -> Vec<(&'static str, ProviderUsageOutcome)> {
    let (claude, codex) = tokio::join!(
        collect_claude_5h_usage(),
        tokio::task::spawn_blocking(collect_codex_5h_usage)
    );
    let codex_outcome = match codex {
        Ok(outcome) => outcome,
        Err(_) => ProviderUsageOutcome::TransientError {
            rate_limited: false,
        },
    };
    vec![("Claude", claude), ("Codex", codex_outcome)]
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_codex_rate_limit_primary_window() {
        let line = r#"{"type":"event_msg","payload":{"type":"token_count","rate_limits":{"primary":{"used_percent":27.5,"window_minutes":300,"resets_at":1700003600}}}}"#;
        let q = parse_codex_rate_limit_line(line, 1700000000).unwrap();
        assert_eq!(q.provider, "Codex");
        assert!((q.remaining_percent - 72.5).abs() < 1e-4);
        assert_eq!(q.resets_in.as_deref(), Some("1h 00m"));
    }

    #[test]
    fn parses_claude_five_hour_usage() {
        let json = r#"{"five_hour":{"utilization":34.0,"resets_at":"2026-12-01T16:30:00Z"}}"#;
        let q = parse_claude_usage_json(json).unwrap();
        assert_eq!(q.provider, "Claude");
        assert!((q.remaining_percent - 66.0).abs() < 1e-4);
        assert_eq!(q.resets_in.as_deref(), Some("2026-12-01T16:30"));
    }

    #[test]
    fn merge_agent_usage_retains_on_transient_error_updates_and_drops_unavailable() {
        let prev = vec![
            AgentUsageQuota {
                provider: "Claude".to_string(),
                remaining_percent: 66.0,
                resets_in: Some("2026-12-01T16:30".to_string()),
            },
            AgentUsageQuota {
                provider: "Codex".to_string(),
                remaining_percent: 72.5,
                resets_in: Some("1h 00m".to_string()),
            },
        ];

        let updated_codex = AgentUsageQuota {
            provider: "Codex".to_string(),
            remaining_percent: 70.0,
            resets_in: Some("55m".to_string()),
        };

        // TransientError retains previous Claude, Updated replaces Codex
        let merged = merge_agent_usage(
            &prev,
            &[
                (
                    "Claude",
                    ProviderUsageOutcome::TransientError { rate_limited: true },
                ),
                (
                    "Codex",
                    ProviderUsageOutcome::Updated(updated_codex.clone()),
                ),
            ],
        );
        assert_eq!(merged.len(), 2);
        assert_eq!(merged[0], prev[0]);
        assert_eq!(merged[1], updated_codex);

        // Unavailable drops provider from display list
        let merged_unavail = merge_agent_usage(
            &prev,
            &[
                ("Claude", ProviderUsageOutcome::Unavailable),
                (
                    "Codex",
                    ProviderUsageOutcome::TransientError {
                        rate_limited: false,
                    },
                ),
            ],
        );
        assert_eq!(merged_unavail, vec![prev[1].clone()]);
    }

    #[test]
    fn parse_claude_curl_output_handles_200_429_500_and_invalid_json() {
        let ok_stdout =
            "{\"five_hour\":{\"utilization\":25.0,\"resets_at\":\"2026-12-01T16:30:00Z\"}}\n200\n";
        match parse_claude_curl_output(ok_stdout) {
            ProviderUsageOutcome::Updated(q) => {
                assert_eq!(q.provider, "Claude");
                assert!((q.remaining_percent - 75.0).abs() < 1e-4);
            }
            other => panic!("expected Updated, got {other:?}"),
        }

        let rate_limited_stdout = "{\"error\":\"rate_limit\"}\n429\n";
        assert_eq!(
            parse_claude_curl_output(rate_limited_stdout),
            ProviderUsageOutcome::TransientError { rate_limited: true }
        );

        let err_500_stdout = "Internal Server Error\n500\n";
        assert_eq!(
            parse_claude_curl_output(err_500_stdout),
            ProviderUsageOutcome::TransientError {
                rate_limited: false
            }
        );

        let invalid_json_stdout = "not json\n200\n";
        assert_eq!(
            parse_claude_curl_output(invalid_json_stdout),
            ProviderUsageOutcome::TransientError {
                rate_limited: false
            }
        );

        let auth_err_stdout = "{\"error\":\"unauthorized\"}\n401\n";
        assert_eq!(
            parse_claude_curl_output(auth_err_stdout),
            ProviderUsageOutcome::Unavailable
        );
    }

    #[test]
    fn next_usage_fetch_delay_applies_backoff_and_cap() {
        assert_eq!(
            next_usage_fetch_delay(0, false),
            std::time::Duration::from_secs(60)
        );
        assert_eq!(
            next_usage_fetch_delay(1, false),
            std::time::Duration::from_secs(120)
        );
        assert_eq!(
            next_usage_fetch_delay(2, false),
            std::time::Duration::from_secs(240)
        );
        assert_eq!(
            next_usage_fetch_delay(3, false),
            std::time::Duration::from_secs(300)
        );
        assert_eq!(
            next_usage_fetch_delay(10, false),
            std::time::Duration::from_secs(300)
        );

        assert_eq!(
            next_usage_fetch_delay(1, true),
            std::time::Duration::from_secs(180)
        );
        assert_eq!(
            next_usage_fetch_delay(2, true),
            std::time::Duration::from_secs(300)
        );
        assert_eq!(
            next_usage_fetch_delay(5, true),
            std::time::Duration::from_secs(300)
        );
    }

    #[test]
    fn parse_claude_credential_extracts_token_and_expires_at() {
        let raw = r#"{"claudeAiOauth":{"accessToken":"tok-abc","expiresAt":1798102316572}}"#;
        let cred = parse_claude_credential(raw).unwrap();
        assert_eq!(cred.access_token, "tok-abc");
        assert_eq!(cred.expires_at_ms, Some(1798102316572));

        let no_exp = r#"{"claudeAiOauth":{"accessToken":"tok-xyz"}}"#;
        let cred = parse_claude_credential(no_exp).unwrap();
        assert_eq!(cred.access_token, "tok-xyz");
        assert_eq!(cred.expires_at_ms, None);

        let empty_tok = r#"{"claudeAiOauth":{"accessToken":"","expiresAt":100}}"#;
        assert!(parse_claude_credential(empty_tok).is_none());
        assert!(parse_claude_credential("not json").is_none());
    }

    #[test]
    fn pick_claude_credentials_prefers_unexpired_newest_and_deduplicates() {
        let now_ms = 1_000_000;
        let candidates = vec![
            ClaudeCredential {
                access_token: "expired-old".to_string(),
                expires_at_ms: Some(now_ms - 5_000),
            },
            ClaudeCredential {
                access_token: "valid-older".to_string(),
                expires_at_ms: Some(now_ms + 1_000),
            },
            ClaudeCredential {
                access_token: "valid-newest".to_string(),
                expires_at_ms: Some(now_ms + 10_000),
            },
            ClaudeCredential {
                access_token: "valid-newest".to_string(),
                expires_at_ms: Some(now_ms + 2_000),
            },
            ClaudeCredential {
                access_token: "unknown-exp".to_string(),
                expires_at_ms: None,
            },
        ];

        assert_eq!(
            pick_claude_credentials(candidates, now_ms),
            vec!["valid-newest", "valid-older", "unknown-exp", "expired-old"]
        );
    }
}
