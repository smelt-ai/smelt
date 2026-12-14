//! 历史会话的展示数据（列表概览、对话轮次）。扫描、解析各家存档在运行时。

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
}

impl Turn {
    pub fn message(is_user: bool, timestamp: Option<DateTime<Utc>>, text: String) -> Self {
        Self {
            is_user,
            timestamp,
            text,
            tools: Vec::new(),
        }
    }
}

pub struct SessionDetail {
    pub turns: Vec<Turn>,
    /// 原会话用的模型（读得到才有）。只用来交代来源，不用于设置目标 agent 的模型。
    pub model: Option<String>,
}
