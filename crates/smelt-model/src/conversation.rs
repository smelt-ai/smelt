//! 会话输入的宿主级路由契约。
//!
//! 普通会话的用户输入直接进 ACP；daemon 自动化绑定保留审批/问答 action，
//! 但拒绝普通 composer 输入。

use crate::acp_chat::AcpImage;

/// 不设兜底值：它决定能不能往对话里发普通输入，还参与记忆、对端的身份判断。认不出的类型不能被
/// 悄悄读成 `Direct`，宁可整条读不出来，所以加类型要升协议版本；加字段不用。
#[derive(
    Clone, Debug, Default, PartialEq, Eq, serde::Serialize, serde::Deserialize, schemars::JsonSchema,
)]
#[serde(tag = "type", rename_all = "snake_case")]
pub enum ConversationBinding {
    #[default]
    Direct,
    /// A daemon-owned automation Run. Approval and elicitation actions still use the ACP action
    /// channel, but ordinary composer prompts must not enter this single-turn execution slot.
    Automation { run_id: String },
}

/// 客户端发给运行时，保持严格：旧运行时要是忽略新字段，用户的输入会悄悄丢掉一部分（比如附件），
/// 严格解码时它会明确拒绝。
#[derive(
    Clone, Debug, PartialEq, Eq, serde::Serialize, serde::Deserialize, schemars::JsonSchema,
)]
#[serde(deny_unknown_fields)]
pub struct ConversationInput {
    /// 一次用户提交跨 daemon 边界保持不变的身份。旧客户端缺失时 daemon 会补齐。
    #[serde(default)]
    pub submission_id: String,
    pub text: String,
    #[serde(default)]
    pub images: Vec<AcpImage>,
}

impl ConversationInput {
    pub fn new(text: String, images: Vec<AcpImage>) -> Self {
        Self {
            submission_id: uuid::Uuid::new_v4().simple().to_string(),
            text,
            images,
        }
    }

    pub fn ensure_submission_id(&mut self) {
        if self.submission_id.trim().is_empty() {
            self.submission_id = uuid::Uuid::new_v4().simple().to_string();
        }
    }
}

/// daemon 拥有的会话输入状态镜像。`ConversationSnapshot` 里外层使用 `Option`：缺失表示
/// 对端版本尚不支持该状态，不能据此把客户端已有的待发预设清空。
#[derive(
    Clone, Debug, Default, PartialEq, Eq, serde::Serialize, serde::Deserialize, schemars::JsonSchema,
)]
pub struct ConversationStateSnapshot {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub provider: Option<crate::workspace_directory::WorkspaceAcp>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub binding: Option<ConversationBinding>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub pending_agent_preset: Option<String>,
}

/// 智能体预设只装饰第一次交互输入，不单独制造一轮。空白预设按未配置处理；
/// 图片首包没有正文时，预设本身会成为这一轮的文本部分。
pub fn merge_agent_preset(preset: Option<&str>, input: &str) -> String {
    let Some(preset) = preset.map(str::trim).filter(|preset| !preset.is_empty()) else {
        return input.to_string();
    };
    if input.trim().is_empty() {
        preset.to_string()
    } else {
        format!("{preset}\n\n{input}")
    }
}

#[derive(
    Clone, Copy, Debug, PartialEq, Eq, serde::Serialize, serde::Deserialize, schemars::JsonSchema,
)]
#[serde(rename_all = "snake_case")]
pub enum ConversationSubmitErrorKind {
    /// 请求被明确拒绝，远端没有接受本次提交。
    Rejected,
    /// 已越过可能产生副作用的边界，但结果无法证明；直接重试可能重复。比这个客户端新的
    /// 运行时报的认不出的类别也读成它：不能当成明确拒绝去重试。
    #[serde(other)]
    Unknown,
}

#[derive(
    Clone, Debug, PartialEq, Eq, serde::Serialize, serde::Deserialize, schemars::JsonSchema,
)]
pub struct ConversationSubmitError {
    pub kind: ConversationSubmitErrorKind,
    pub message: String,
}

impl ConversationSubmitError {
    pub fn rejected(message: impl Into<String>) -> Self {
        Self {
            kind: ConversationSubmitErrorKind::Rejected,
            message: message.into(),
        }
    }

    pub fn unknown(message: impl Into<String>) -> Self {
        Self {
            kind: ConversationSubmitErrorKind::Unknown,
            message: message.into(),
        }
    }
}

impl std::fmt::Display for ConversationSubmitError {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        formatter.write_str(&self.message)
    }
}

impl std::error::Error for ConversationSubmitError {}

#[cfg(test)]
mod tests {
    use super::{
        ConversationBinding, ConversationInput, ConversationStateSnapshot, ConversationSubmitError,
        ConversationSubmitErrorKind, merge_agent_preset,
    };

    #[test]
    fn agent_preset_and_first_input_share_one_prompt() {
        assert_eq!(
            merge_agent_preset(Some("你是严谨的代码审查者"), "检查这次改动"),
            "你是严谨的代码审查者\n\n检查这次改动"
        );
        assert_eq!(
            merge_agent_preset(Some("  \n"), "检查这次改动"),
            "检查这次改动"
        );
        assert_eq!(merge_agent_preset(Some("分析图片"), ""), "分析图片");
    }

    #[test]
    fn legacy_conversation_state_does_not_invent_a_direct_binding() {
        let state: ConversationStateSnapshot = serde_json::from_value(serde_json::json!({
            "pending_agent_preset": "review"
        }))
        .unwrap();

        assert!(state.binding.is_none());
    }

    /// 请求不宽容：旧运行时不能悄悄丢掉新客户端发的字段。
    #[test]
    fn input_rejects_unknown_fields() {
        let error = serde_json::from_value::<ConversationInput>(serde_json::json!({
            "submission_id": "s1",
            "text": "hi",
            "some_future_field": true
        }))
        .unwrap_err();
        assert!(error.to_string().contains("unknown field"), "{error}");
    }

    /// 运行时回的这几样宽容读取：多出来的字段忽略，认不出的失败类别按「结果不明」。
    #[test]
    fn newer_runtime_fields_are_ignored() {
        let error: ConversationSubmitError = serde_json::from_value(serde_json::json!({
            "kind": "some_future_kind",
            "message": "x",
            "some_future_field": 1
        }))
        .unwrap();
        assert_eq!(error.kind, ConversationSubmitErrorKind::Unknown);
        let state: ConversationStateSnapshot = serde_json::from_value(serde_json::json!({
            "pending_agent_preset": "review",
            "some_future_field": 1
        }))
        .unwrap();
        assert_eq!(state.pending_agent_preset.as_deref(), Some("review"));
    }

    #[test]
    fn unknown_binding_types_are_rejected_but_new_fields_are_ignored() {
        assert_eq!(
            serde_json::from_value::<ConversationBinding>(serde_json::json!({
                "type": "automation",
                "run_id": "run-1",
                "extra": 1
            }))
            .unwrap(),
            ConversationBinding::Automation {
                run_id: "run-1".into()
            }
        );
        assert!(
            serde_json::from_value::<ConversationBinding>(serde_json::json!({"type": "plugin"}))
                .is_err()
        );
    }
}
