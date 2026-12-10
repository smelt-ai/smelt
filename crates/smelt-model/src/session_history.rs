//! 历史会话的展示数据（列表概览、对话轮次）和把它转成交接上下文的规则。扫描、解析各家存档在运行时。

use crate::session_handoff::HandoffTurn;
use chrono::{DateTime, Utc};

#[derive(Clone)]
pub struct SessionSummary {
    /// 运行时机器上的原始存档路径，不按桌面所在系统解析。
    pub path: String,
    pub title: String,
    pub agent_title: String,
    pub custom_title: Option<String>,
    /// 续接协议用的 session id，无法从 `path` 反推（各家 agent 取法与路径形态不同），须在读取时就近记录。
    pub resume_id: String,
    pub started_at: Option<DateTime<Utc>>,
    pub last_active_at: Option<DateTime<Utc>>,
    /// 仅统计 user + assistant 消息，不含被跳过的 tool_result 或内部记录。
    pub message_count: usize,
    pub total_tokens: u64,
}

pub struct Turn {
    pub is_user: bool,
    pub timestamp: Option<DateTime<Utc>>,
    pub text: String,
    pub tools: Vec<String>,
    /// 工具入参里的去重文件路径，供会话迁移告知下一个 agent 动过哪些文件。
    /// Codex 工具只有整条 shell 命令，不从命令行猜测，留空。
    pub tool_paths: Vec<String>,
}

impl Turn {
    pub fn message(is_user: bool, timestamp: Option<DateTime<Utc>>, text: String) -> Self {
        Self {
            is_user,
            timestamp,
            text,
            tools: Vec::new(),
            tool_paths: Vec::new(),
        }
    }
}

pub struct SessionDetail {
    pub turns: Vec<Turn>,
    /// 仅写入迁移交接头部交代来源，不用于设置目标 agent 的模型。
    pub model: Option<String>,
}

fn summarize_tool_names(names: &[String]) -> String {
    let mut parts: Vec<String> = Vec::new();
    let mut count = 1usize;
    for (ix, name) in names.iter().enumerate() {
        if names.get(ix + 1) == Some(name) {
            count += 1;
            continue;
        }
        parts.push(if count > 1 {
            format!("{name} ×{count}")
        } else {
            name.clone()
        });
        count = 1;
    }
    parts.join("、")
}

/// 将历史存档转为中立的交接轮次；存档不含逐工具状态和图片，`detail` 恒为 `None`、`images` 恒为 0。
pub fn handoff_turns_from_history(detail: &SessionDetail) -> Vec<HandoffTurn> {
    let mut turns = Vec::new();
    for turn in &detail.turns {
        if turn.is_user {
            if !turn.text.trim().is_empty() {
                turns.push(HandoffTurn::User {
                    text: turn.text.clone(),
                    images: 0,
                });
            }
            continue;
        }
        if !turn.text.trim().is_empty() {
            turns.push(HandoffTurn::Assistant(turn.text.clone()));
        }
        if !turn.tools.is_empty() {
            turns.push(HandoffTurn::Tool {
                title: summarize_tool_names(&turn.tools),
                detail: None,
                paths: turn.tool_paths.clone(),
            });
        }
    }
    turns
}
