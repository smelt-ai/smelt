//! 客户端向运行时发的会话、自动化、菜单操作（守护协议的短请求）。调用方指定是哪个运行时。

use std::time::Duration;

/// 短请求的读写时限。
const REQUEST_TIMEOUT: Duration = Duration::from_secs(5);

use serde_json::json;
use smelt_model::session_control::*;
use smelt_runtime_client::RuntimeClient;
use smelt_runtime_client::protocol::daemon::DaemonOperation;


pub fn submit_automation_command(
    runtime: &RuntimeClient,
    command: &smelt_model::automation::AutomationCommand,
) -> Result<
    (
        smelt_model::automation::AutomationCommandResult,
        smelt_model::automation::AutomationFile,
    ),
    String,
> {
    let response = runtime.request_ok(
        &serde_json::json!({
            "op": DaemonOperation::AutomationCommand,
            "command": command,
        }),
        REQUEST_TIMEOUT,
    )?;
    let result = response
        .get("result")
        .cloned()
        .ok_or_else(|| "smeltd returned no automation command result".to_string())
        .and_then(|value| serde_json::from_value(value).map_err(|error| error.to_string()))?;
    let snapshot = response
        .get("automations")
        .cloned()
        .ok_or_else(|| "smeltd returned no automation snapshot".to_string())
        .and_then(|value| serde_json::from_value(value).map_err(|error| error.to_string()))?;
    Ok((result, snapshot))
}

/// 运行时手上的整份自动化：定义、状态和最近的运行记录。webhook 令牌原样带着，给人或智能体看
/// 之前先过 [`smelt_model::automation::redact_automation_credentials`]。
pub fn automations_snapshot(
    runtime: &RuntimeClient,
) -> Result<smelt_model::automation::AutomationFile, String> {
    let response = runtime.request_ok(
        &json!({ "op": DaemonOperation::AutomationsSnapshot }),
        REQUEST_TIMEOUT,
    )?;
    response
        .get("automations")
        .cloned()
        .ok_or_else(|| "smeltd returned no automation snapshot".to_string())
        .and_then(|value| serde_json::from_value(value).map_err(|error| error.to_string()))
}

/// 重命名一场产品对话。目录、已保存的工作区标题和正在跑的 agent 会话名一起改。
pub fn rename_agent_conversation(
    runtime: &RuntimeClient,
    session_id: &str,
    title: &str,
) -> Result<AgentConversationSummary, String> {
    let session_id = session_id.trim();
    let title = title.trim();
    if session_id.is_empty() {
        return Err("The conversation id can't be empty".into());
    }
    if title.is_empty() {
        return Err("The conversation title can't be empty".into());
    }
    let response = runtime.request_ok(
        &serde_json::json!({
            "op": DaemonOperation::ConversationRename,
            "id": session_id,
            "title": title,
        }),
        REQUEST_TIMEOUT,
    )?;
    serde_json::from_value(
        response
            .get("conversation")
            .cloned()
            .ok_or_else(|| "smeltd didn't return the renamed conversation".to_string())?,
    )
    .map_err(|error| error.to_string())
}

/// 提交一次交互式会话输入。路由由 smeltd 保存的 ConversationBinding 决定；
/// 调用方不能在失败后自行改走 ACP，否则远端请求结果不确定时会重复执行。
///
/// `config_values` 是用户刚点、agent 还没回包确认的会话配置（尤其是模型）。
/// 必须和正文走同一条 `acp_submit_input`：切模型走 acp_open action 流、发消息
/// 走这条短 RPC，两条通道没有顺序，空闲时一切就发会让 prompt 先开回合，
/// 模型切换被排到下一轮，看起来像没生效。
pub fn submit_conversation_input(
    runtime: &RuntimeClient,
    id: &str,
    input: &smelt_model::conversation::ConversationInput,
    config_values: &[(String, String)],
) -> Result<(), smelt_model::conversation::ConversationSubmitError> {
    // 超时后结果不明，调用方会恢复草稿并提示可能重复，但不会自动重发。
    let mut request = serde_json::json!({
        "op": DaemonOperation::AcpSubmitInput,
        "id": id,
        "input": input,
    });
    if !config_values.is_empty() {
        request["config_values"] = serde_json::to_value(config_values)
            .expect("config_values 是 String 对，序列化不会失败");
    }
    let response = runtime
        .request(&request, Duration::from_secs(35))
        .map_err(|error| {
            smelt_model::conversation::ConversationSubmitError::unknown(error.to_string())
        })?;
    parse_conversation_submit_response(response)
}
