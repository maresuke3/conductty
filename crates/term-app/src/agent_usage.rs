use std::fs::{self, File};
use std::io::{Read, Seek, SeekFrom};
use std::path::{Path, PathBuf};
use std::process::Stdio;
use std::time::{SystemTime, UNIX_EPOCH};

use serde_json::Value;
use tokio::process::Command;

#[derive(Debug, Clone, PartialEq)]
pub struct AgentUsageQuota {
    pub provider: String,
    pub remaining_percent: f32,
    pub resets_in: Option<String>,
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

fn collect_codex_5h_usage() -> Option<AgentUsageQuota> {
    const TAIL_BYTES: u64 = 256 * 1024;
    let sessions_dir = home_dir()?.join(".codex").join("sessions");
    let (_, newest) = find_newest_jsonl(&sessions_dir)?;
    let mut file = File::open(newest).ok()?;
    let len = file.metadata().ok()?.len();
    let start = len.saturating_sub(TAIL_BYTES);
    file.seek(SeekFrom::Start(start)).ok()?;
    let mut buf = Vec::with_capacity((len - start) as usize);
    file.read_to_end(&mut buf).ok()?;
    let content = String::from_utf8_lossy(&buf);
    let now_secs = now_epoch_secs();
    for line in content.lines().rev() {
        if let Some(q) = parse_codex_rate_limit_line(line, now_secs) {
            return Some(q);
        }
    }
    None
}

async fn read_claude_access_token() -> Option<String> {
    if let Some(home) = home_dir() {
        let cred_path = home.join(".claude").join(".credentials.json");
        if let Ok(raw) = fs::read_to_string(cred_path)
            && let Ok(v) = serde_json::from_str::<Value>(&raw)
            && let Some(tok) = v
                .pointer("/claudeAiOauth/accessToken")
                .and_then(|x| x.as_str())
                .filter(|s| !s.is_empty())
        {
            return Some(tok.to_string());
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
        if let Ok(v) = serde_json::from_str::<Value>(raw.trim())
            && let Some(tok) = v
                .pointer("/claudeAiOauth/accessToken")
                .and_then(|x| x.as_str())
                .filter(|s| !s.is_empty())
        {
            return Some(tok.to_string());
        }
    }
    None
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

async fn collect_claude_5h_usage() -> Option<AgentUsageQuota> {
    use tokio::io::AsyncWriteExt;
    let token = read_claude_access_token().await?;
    let mut child = Command::new("curl")
        .args([
            "-sS",
            "--max-time",
            "5",
            "-K",
            "-",
            "https://api.anthropic.com/api/oauth/usage",
        ])
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::null())
        .spawn()
        .ok()?;
    if let Some(mut stdin) = child.stdin.take() {
        let safe_tok = token.replace(['\r', '\n', '"'], "");
        let cfg = format!(
            "header = \"Authorization: Bearer {safe_tok}\"\nheader = \"anthropic-beta: oauth-2025-04-20\"\n"
        );
        let _ = stdin.write_all(cfg.as_bytes()).await;
    }
    let out = child.wait_with_output().await.ok()?;
    if !out.status.success() {
        return None;
    }
    let body = String::from_utf8_lossy(&out.stdout);
    parse_claude_usage_json(body.trim())
}

pub async fn collect_5h_usage() -> Vec<AgentUsageQuota> {
    let (claude, codex) = tokio::join!(
        collect_claude_5h_usage(),
        tokio::task::spawn_blocking(collect_codex_5h_usage)
    );
    let mut out = Vec::new();
    if let Some(c) = claude {
        out.push(c);
    }
    if let Ok(Some(cx)) = codex {
        out.push(cx);
    }
    out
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
}
