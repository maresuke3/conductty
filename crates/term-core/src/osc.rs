//! OSC 7501 (Program Status Protocol) のエージェント状態の型とパーサ（葉モジュール）。
//! grid が OSC を解釈するときと agent が状態を判定するときの両方から使う

use serde::{Deserialize, Serialize};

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

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct OscAgentState {
    pub status: AgentStatus,
    #[serde(default)]
    pub message: Option<String>,
    #[serde(default)]
    pub kind_hint: Option<String>,
}

/// OSC 7501 / `agent-report` のメッセージ・エージェント名の文字数の上限
pub const MAX_AGENT_MESSAGE_CHARS: usize = 512;
const MAX_AGENT_KIND_CHARS: usize = 64;

impl OscAgentState {
    /// 画面や通知に出す文字列が大きくなりすぎないよう切り詰める
    pub fn capped(mut self) -> Self {
        let cut = |s: String, n: usize| s.chars().take(n).collect::<String>();
        self.message = self.message.map(|m| cut(m, MAX_AGENT_MESSAGE_CHARS));
        self.kind_hint = self.kind_hint.map(|k| cut(k, MAX_AGENT_KIND_CHARS));
        self
    }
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

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn capped_truncates_message_and_kind_by_chars() {
        let st = OscAgentState {
            status: AgentStatus::Ask,
            message: Some("あ".repeat(MAX_AGENT_MESSAGE_CHARS + 5)),
            kind_hint: Some("k".repeat(MAX_AGENT_KIND_CHARS + 1)),
        }
        .capped();
        assert_eq!(st.message.unwrap().chars().count(), MAX_AGENT_MESSAGE_CHARS);
        assert_eq!(st.kind_hint.unwrap().len(), MAX_AGENT_KIND_CHARS);
    }

    #[test]
    fn status_words_parse_and_clear() {
        assert_eq!(
            parse_agent_status_word(" Busy "),
            Some(Some(AgentStatus::Running))
        );
        assert_eq!(parse_agent_status_word("clear"), Some(None));
        assert_eq!(parse_agent_status_word("nope"), None);
        let st = parse_osc_7501(&[b"7501", b"status=ask", b"message=ok?"])
            .unwrap()
            .unwrap();
        assert_eq!(
            (st.status, st.message.as_deref()),
            (AgentStatus::Ask, Some("ok?"))
        );
    }
}
