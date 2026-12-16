//! Agent hook/扩展调用的小工具：把 Claude/Grok、Copilot、Codex、Antigravity、Cursor、
//! OpenCode、Kiro、Pi 的结构化事件翻译成 smeltd 的版本化事件，经 `agent_event` 上报。
//! 见 docs/notification-architecture.md。
//!
//! stdin: provider hook JSON（`hook_event_name` 或 Grok 的 `hookEventName`，
//!        以及 `tool_name` / `toolName`、`notification_type` / `message` 等）
//! env:   `SMELT_SESSION_ID`（smeltd 会话 id，spawn_session 时注入）、
//!        `SMELT_SOCK`（Unix 是 smeltd.sock；Windows 是 `\\.\pipe\...`）
//! 出参:  连 `$SMELT_SOCK` 发一行 `{"op":"agent_event","id":"..","event":{...}}`
//!
//! **必须 exit 0，并返回各 provider 要求的无副作用响应**：Antigravity 的 Stop 明确
//! 要求 decision；Kiro 会把 command stdout 加进 agent 上下文，因此必须完全静默；
//! 其它 provider 返回 `{}`。非 0 退出码可能阻塞工具执行——这个工具只负责上报状态，
//! 绝不能意外干扰 agent 的正常运行。任何失败（socket 连不上、JSON 解析不出来、字段
//! 缺失、env 没设置）都静默退出。

use smelt_runtime_client::RuntimeStream;
use std::io::{BufRead, BufReader, Read, Write};
use std::time::Duration;

use smelt_core::agent_event::{AgentEvent, AgentEventKind};
use smelt_runtime_client::protocol::daemon::DaemonOperation;

fn main() {
    // 用户级 hooks 在 Smelt 外也会运行；即使下方因缺少 SMELT_* 环境变量而退出，
    // 仍要给 agent 一个合法、无副作用的 hook 响应。
    let Some((provider, event)) = hook_args(std::env::args().skip(1)) else {
        // 升级前装的旧格式 hook 不带参数：先放行，桌面端启动时会重装成新格式。
        println!("{{}}");
        return;
    };
    if let Some(response) = hook_response(&provider, &event) {
        println!("{response}");
    }
    let _ = run(&provider, &event);
}

/// 装 hook 时写进命令行的 `--provider <agent> --event <注册的事件>`。不用环境变量传：
/// Windows 上 agent 用 cmd 或 PowerShell 跑 hook，`NAME=value 命令` 是 POSIX shell 的写法。
fn hook_args(mut args: impl Iterator<Item = String>) -> Option<(String, String)> {
    let mut provider = None;
    let mut event = None;
    while let Some(flag) = args.next() {
        match flag.as_str() {
            "--provider" => provider = args.next(),
            "--event" => event = args.next(),
            _ => {}
        }
    }
    Some((provider?, event?))
}

fn hook_response(provider: &str, event: &str) -> Option<&'static str> {
    if provider == "antigravity" && event == "Stop" {
        // 官方契约：只有 `continue` 会阻止停止，其它值均放行。显式返回非 continue，
        // 避免 `{}` 被新版 CLI 当成无效 Stop 响应。
        Some(r#"{"decision":"stop"}"#)
    } else if provider == "kiro" {
        // Kiro command hook 会捕获 stdout；空 JSON 对观察型 hook 没有价值，还可能
        // 被 PreToolUse / UserPromptSubmit 当成附加上下文，因此保持完全静默。
        None
    } else {
        Some("{}")
    }
}

fn run(provider: &str, registered_event: &str) -> Option<()> {
    // 没设这两个 env 说明不在 smelt 会话里跑（用户在别的终端直接用 Claude Code），
    // 静默退出——这不是错误，是正常情况。
    let session_id = std::env::var("SMELT_SESSION_ID").ok()?;
    let sock = std::env::var("SMELT_SOCK").ok()?;

    let mut input = String::new();
    std::io::stdin().read_to_string(&mut input).ok()?;
    let hook: serde_json::Value = serde_json::from_str(&input).ok()?;

    let event_name = hook_event_name(&hook, registered_event);
    let event = normalize_hook_event(&hook, provider, &event_name)?;
    // 一条只发一次，并等 daemon 确认 reducer 已提交。provider 的 hooks 是同步
    // 生命周期边沿；本 helper 退出后它才会继续下一步，因此确认把原始事件顺序
    // 延伸到 daemon。超时/断线也绝不重放，避免“结果未知”变成重复事件。
    let send = |event: &AgentEvent| {
        let payload = serde_json::json!({
            "op": DaemonOperation::AgentEvent,
            "id": session_id,
            "event": event,
        });
        let _ = send_once_and_confirm(&sock, &payload);
    };
    // 生命周期事件先发，再去查标题：标题要读文件或别人的库，hook 有超时，被拖住时宁可
    // 丢标题，不丢状态。
    send(&event);
    let title = claude_title_event(&hook, provider, &event_name)
        .or_else(|| antigravity_title_event(&hook, provider, &event_name, None))
        .or_else(|| codex_title_event(&hook, provider, &event_name, None));
    if let Some(title) = title {
        send(&title);
    }
    Some(())
}

/// Windows 上 `SMELT_SOCK` 是管道名，`RuntimeStream::connect` 照原样连。
fn send_once_and_confirm(sock: &str, payload: &serde_json::Value) -> std::io::Result<bool> {
    let stream = RuntimeStream::connect(sock)?;
    stream.set_read_timeout(Some(Duration::from_secs(2)))?;
    confirm_response(stream, payload)
}

fn confirm_response(
    mut stream: impl Read + Write,
    payload: &serde_json::Value,
) -> std::io::Result<bool> {
    writeln!(stream, "{payload}")?;
    let mut response = String::new();
    BufReader::new(stream).read_line(&mut response)?;
    Ok(serde_json::from_str::<serde_json::Value>(&response)
        .ok()
        .and_then(|value| value["ok"].as_bool())
        == Some(true))
}

fn normalize_hook_event_name(event: &str) -> &str {
    match event {
        "session_start" => "SessionStart",
        "session_end" => "SessionEnd",
        "user_prompt_submit" => "UserPromptSubmit",
        "pre_tool_use" => "PreToolUse",
        "post_tool_use" => "PostToolUse",
        "post_tool_use_failure" => "PostToolUseFailure",
        "permission_denied" => "PermissionDenied",
        "stop_failure" => "StopFailure",
        "stop_cancelled" => "StopCancelled",
        "teammate_idle" => "TeammateIdle",
        "subagent_start" => "SubagentStart",
        "subagent_stop" | "subagent_end" => "SubagentStop",
        "pre_compact" => "PreCompact",
        "post_compact" => "PostCompact",
        _ => event,
    }
}

/// 以 hook 自带的事件名为准（Grok 原生 payload 用 hookEventName + snake_case，其它兼容
/// 来源常用 hook_event_name）；不带的（Copilot）用装 hook 时注册的。
fn hook_event_name(hook: &serde_json::Value, registered: &str) -> String {
    let name = hook["hook_event_name"]
        .as_str()
        .or_else(|| hook["hookEventName"].as_str())
        .unwrap_or(registered);
    normalize_hook_event_name(name).to_string()
}

fn normalize_hook_event(
    hook: &serde_json::Value,
    provider: &str,
    event: &str,
) -> Option<AgentEvent> {
    let kind_and_message = match event {
        // 会话刚起、hooks 链路第一次有机会发声——不上报的话，Idle 态和「hooks
        // 根本没装/装的是旧配置/socket 连不上」在 UI 上长得一模一样；有这一条，
        // DaemonStates 里出现记录本身就是「链路确认通了」的信号。
        "SessionStart" | "sessionStart" => Some((AgentEventKind::SessionStarted, None)),
        "SessionTitleChanged" | "sessionTitleChanged" => {
            Some((AgentEventKind::SessionTitleChanged, None))
        }
        "UserPromptSubmit" | "userPromptSubmitted" | "userPromptSubmit" | "beforeSubmitPrompt" => {
            Some((AgentEventKind::PromptSubmitted, None))
        }
        // Antigravity 没有 UserPromptSubmit；每轮第一次/后续模型调用都由
        // PreInvocation 打开或维持 Running 状态。子智能体的 PreInvocation 不开主回合，
        // 避免清空主会话的等待态或误把子调用当主请求。
        "PreInvocation" if provider == "antigravity" => {
            if is_antigravity_subagent(hook, provider) {
                Some((AgentEventKind::SubagentStarted, describe_invocation(hook)))
            } else {
                Some((AgentEventKind::PromptSubmitted, describe_invocation(hook)))
            }
        }
        "PostInvocation" if provider == "antigravity" => {
            Some((AgentEventKind::ToolFinished, describe_invocation(hook)))
        }
        "PreToolUse" | "preToolUse" => {
            if let Some(tool) = hook_tool_name(hook) {
                let normalized = tool.to_ascii_lowercase();
                if matches!(
                    normalized.as_str(),
                    "askuser" | "ask_user" | "askuserquestion" | "request_user_input"
                ) {
                    let question = if normalized == "request_user_input" {
                        Some(describe_codex_user_input(hook))
                    } else {
                        describe_tool_call(hook)
                    };
                    return Some(build_agent_event(
                        hook,
                        provider,
                        AgentEventKind::InputRequested,
                        question,
                    ));
                }
            }
            Some((AgentEventKind::ToolStarted, describe_tool_call(hook)))
        }
        "PostToolUse" if provider == "antigravity" => {
            let error = hook["error"]
                .as_str()
                .map(str::trim)
                .filter(|error| !error.is_empty());
            let progress = describe_antigravity_progress(hook);
            if let Some(error) = error {
                let tool = hook_tool_name(hook).unwrap_or("A tool");
                Some((
                    AgentEventKind::ToolFailed,
                    Some(format!("⚠ {tool} failed: {}", truncate_chars(error, 60))),
                ))
            } else {
                Some((AgentEventKind::ToolFinished, progress))
            }
        }
        "PostToolUse" | "postToolUse" => Some((AgentEventKind::ToolFinished, None)),
        // 工具跑挂了：跟 PostToolUse 一样回到 thinking（agent 马上会看着错误决定
        // 下一步），但 question 带上失败标记——不然「刚才那个工具是不是炸了」在
        // UI 上完全看不出来，跟正常跑完长得一样。
        "PostToolUseFailure" | "postToolUseFailure" => {
            let tool = hook_tool_name(hook).unwrap_or("A tool");
            let err = first_present_str(hook, &["error", "error_message", "tool_error", "reason"]);
            let q = match err {
                Some(e) => format!("⚠ {tool} failed: {}", truncate_chars(e, 60)),
                None => format!("⚠ {tool} failed"),
            };
            Some((AgentEventKind::ToolFailed, Some(q)))
        }
        // 独立的权限请求事件（比 Notification 更明确），见官方 hooks 文档。
        "PermissionRequest" | "permissionRequest" if provider != "copilot" => {
            let tool = hook_tool_name(hook).unwrap_or("");
            let q = format!("Wants to run {tool}");
            Some((AgentEventKind::ApprovalRequested, Some(q)))
        }
        // Copilot 在自身权限引擎作出 allow/deny/ask 决定前就发送此事件；只有后续
        // Notification(permission_prompt) 才证明用户真的看到了审批框。
        "PermissionRequest" | "permissionRequest" => None,
        "Notification" | "notification" => {
            // Notification 不都是"等审批"——notification_type 区分子类型，
            // 认不出来的子类型不改 phase（比如 auth_success 这种跟"要不要
            // 批准/输入"无关的通知）。
            let message = hook["message"].as_str().map(String::from);
            match first_present_str(hook, &["notification_type", "notificationType"]) {
                Some("permission_prompt") => Some((AgentEventKind::ApprovalRequested, message)),
                // Claude 的 idle_prompt 是「本轮已完成，等待下一条 prompt」，Grok
                // 也会用同一语义上报“Turn complete”。它不是一个待回答的问题；
                // 真正的交互式提问走 elicitation_dialog 或 AskUser 工具。
                Some(kind) if is_idle_notification(kind) => {
                    Some((AgentEventKind::TurnSucceeded, message))
                }
                Some("elicitation_dialog" | "elicitation_url_dialog") => {
                    Some((AgentEventKind::InputRequested, message))
                }
                // Copilot 后台 agent/shell 结束：不能当成主回合 Stop，否则主会话
                // 还在跑时会被提前画成空闲。
                Some("agent_idle" | "agent_completed") => {
                    Some((AgentEventKind::SubagentStopped, message))
                }
                _ => None,
            }
        }
        // agent 起了个子任务（比如 Task 工具）：这段时间之前完全是黑箱，只显示
        // 笼统的 executing_tool；agent_type 是官方 hooks 字段（"Explore" /
        // "security-reviewer" 这类），带上就知道具体在跑哪个子任务。
        "SubagentStart" | "subagentStart" => {
            let name = first_present_str(hook, &["agent_type", "subagent_type"]);
            let q = match name {
                Some(n) => format!("Subtask: {n}"),
                None => "Running a subtask".to_string(),
            };
            Some((AgentEventKind::SubagentStarted, Some(q)))
        }
        // 子任务做完，主 agent 回去汇总/继续思考。
        "SubagentStop" | "subagentStop" => Some((AgentEventKind::SubagentStopped, None)),
        "Stop" | "stop" if provider == "antigravity" => {
            if is_antigravity_subagent(hook, provider) {
                Some((AgentEventKind::SubagentStopped, None))
            } else {
                normalize_antigravity_stop(hook)
            }
        }
        "Stop" | "stop" if provider == "cursor" => normalize_cursor_stop(hook),
        // Claude 的子智能体默认在后台跑：派出去后主回合马上 Stop，子智能体还要跑上几分钟，
        // 跑完再把主回合叫醒。Stop 带的 `background_tasks` 是此刻还在跑的任务快照，有子任务
        // 就不算完成，等最后一次 Stop 的快照为空。只看快照不配对 SubagentStart/Stop：被
        // TaskStop 停掉的子智能体不发 SubagentStop，配对计数会永远对不上。
        "Stop" | "stop" | "agentStop" | "StopCancelled" | "SessionStop" | "sessionStop" => {
            Some(match running_background_agents(hook) {
                0 => (AgentEventKind::TurnSucceeded, None),
                n => (
                    AgentEventKind::ToolFinished,
                    Some(if n == 1 {
                        "1 subtask still running in the background".to_string()
                    } else {
                        format!("{n} subtasks still running in the background")
                    }),
                ),
            })
        }
        // 队友空闲 ≠ 主回合结束。当成子任务停下，主会话继续思考。
        "TeammateIdle" | "teammateIdle" => Some((AgentEventKind::SubagentStopped, None)),
        // 回合因 API 错误中断，跟正常「说完了等你」（Stop）语义不同，落到
        // failed；question 标出「出错」，detail_line 上能看出差别。
        "StopFailure" => {
            let reason = first_present_str(hook, &["error", "error_type", "reason"]);
            let q = match reason {
                Some(r) => format!("⚠ Interrupted by an error: {r}"),
                None => "⚠ Interrupted by an error".to_string(),
            };
            Some((AgentEventKind::TurnFailed, Some(q)))
        }
        "ErrorOccurred" | "errorOccurred" => {
            let reason = first_present_str(hook, &["message", "error", "reason"]);
            let message = Some(match reason {
                Some(reason) => {
                    format!("⚠ Interrupted by an error: {}", truncate_chars(reason, 60))
                }
                None => "⚠ Interrupted by an error".to_string(),
            });
            if hook["recoverable"].as_bool() == Some(true) {
                Some((AgentEventKind::ToolFailed, message))
            } else {
                Some((AgentEventKind::TurnFailed, message))
            }
        }
        "SessionEnd" | "sessionEnd" => Some((AgentEventKind::SessionEnded, None)),
        _ => None,
    }?;
    Some(build_agent_event(
        hook,
        provider,
        kind_and_message.0,
        kind_and_message.1,
    ))
}

fn build_agent_event(
    hook: &serde_json::Value,
    provider: &str,
    kind: AgentEventKind,
    message: Option<String>,
) -> AgentEvent {
    let mut event = AgentEvent::new(provider, kind);
    match kind {
        AgentEventKind::PromptSubmitted => {
            // 后台子智能体跑完，Claude 用一条 `<task-notification>` prompt 叫醒主回合。它照样
            // 打开回合，但不是用户说的话，不能拿来起名。Antigravity 的 PreInvocation 不带
            // `prompt`，用户最后说的话在 `lastUserInput`。
            let prompt = hook["prompt"]
                .as_str()
                .or_else(|| hook["lastUserInput"].as_str());
            event.conversation_title = prompt
                .filter(|prompt| !prompt.trim_start().starts_with("<task-notification>"))
                .and_then(smelt_core::session_title::prompt_title);
        }
        AgentEventKind::SessionTitleChanged => {
            event.conversation_title =
                first_present_str(hook, &["title", "conversation_title", "session_title"])
                    .map(str::trim)
                    .filter(|title| !title.is_empty())
                    .map(String::from);
        }
        _ => {}
    }
    event.message = message;
    // 子智能体的 id 不是终端里这段对话的，不能拿来换绑定。
    event.conversation_id = if is_antigravity_subagent(hook, provider) {
        None
    } else {
        hook_conversation_id(hook)
    };
    event.tool_name = hook_tool_name(hook).map(String::from);
    event.tool_input_digest = tool_input_digest(hook);
    event.tool_use_id = first_present_str(hook, &["tool_use_id", "toolUseId"])
        .map(String::from)
        .or_else(|| hook["stepIdx"].as_u64().map(|step| step.to_string()));
    event.agent_id = first_present_str(
        hook,
        &[
            "agent_id",
            "agentId",
            "conversation_id",
            "conversationId",
            "session_id",
            "sessionID",
        ],
    )
    .map(String::from);
    event
}

/// provider 自己的对话 id。每条 hook 都带，绑定因此是自愈的：用户在 TUI 里
/// 退出、`/resume` 到别的对话后，下一条事件就会把绑定纠正过来。
///
/// 各家字段名不同，这里只做键名归一，不解析 id 的内部结构（对 smelt 而言它是
/// 不透明字符串，只用于和 provider 自己的历史存档对账）。
fn hook_conversation_id(hook: &serde_json::Value) -> Option<String> {
    first_present_str(
        hook,
        &[
            "session_id",
            "sessionId",
            "sessionID",
            "conversation_id",
            "conversationId",
        ],
    )
    .map(str::trim)
    .filter(|id| !id.is_empty())
    .map(String::from)
}

/// 工具参数。各家放的位置不同：`tool_input`、`toolCall.args`、`toolArgs`（可能是 JSON 字符串）。
fn hook_tool_input(hook: &serde_json::Value) -> serde_json::Value {
    if !hook["tool_input"].is_null() {
        hook["tool_input"].clone()
    } else if let Some(args) = hook
        .pointer("/toolCall/args")
        .filter(|value| !value.is_null())
    {
        args.clone()
    } else if let Some(raw) = hook["toolArgs"].as_str() {
        serde_json::from_str(raw).unwrap_or(serde_json::Value::Null)
    } else {
        hook["toolArgs"].clone()
    }
}

/// 同一次工具调用在 PreToolUse 和 PermissionRequest 里带的参数相同，摘要也相同。
/// 键按字母序序列化（serde_json 默认的有序 map），各家给的键顺序不影响结果。
fn tool_input_digest(hook: &serde_json::Value) -> Option<String> {
    use sha2::Digest;
    let input = hook_tool_input(hook);
    if input.is_null() {
        return None;
    }
    let hash = sha2::Sha256::digest(input.to_string().as_bytes());
    Some(hash[..8].iter().map(|byte| format!("{byte:02x}")).collect())
}

/// PreToolUse 的「当前工具」摘要：尽量带点路径/命令细节。
fn describe_tool_call(hook: &serde_json::Value) -> Option<String> {
    let tool = hook_tool_name(hook)?;
    let input = &hook_tool_input(hook);
    Some(
        if let Some(cmd) = input["command"]
            .as_str()
            .or_else(|| input["CommandLine"].as_str())
        {
            format!("Bash: {}", truncate_chars(cmd, 48))
        } else if let Some(p) = input["file_path"]
            .as_str()
            .or_else(|| input["path"].as_str())
            .or_else(|| input["FilePath"].as_str())
            .or_else(|| input["TargetFile"].as_str())
            .or_else(|| input["DirectoryPath"].as_str())
        {
            let name = p.rsplit('/').next().unwrap_or(p);
            format!("{tool}: {name}")
        } else {
            tool.to_string()
        },
    )
}

/// Codex TUI 的选择器/确认框走 `request_user_input` 本地工具。通知优先展示第一道
/// 问题本身；旧客户端若只带 header，或载荷不完整，也要给出可理解的固定提示。
fn describe_codex_user_input(hook: &serde_json::Value) -> String {
    hook.pointer("/tool_input/questions/0/question")
        .and_then(|value| value.as_str())
        .or_else(|| {
            hook.pointer("/tool_input/questions/0/header")
                .and_then(|value| value.as_str())
        })
        .filter(|text| !text.trim().is_empty())
        .map(|text| truncate_chars(text.trim(), 80))
        .unwrap_or_else(|| "Codex is waiting for your input".to_string())
}

fn hook_tool_name(hook: &serde_json::Value) -> Option<&str> {
    first_present_str(hook, &["tool_name", "toolName"]).or_else(|| {
        hook.pointer("/toolCall/name")
            .and_then(|value| value.as_str())
    })
}

fn describe_invocation(hook: &serde_json::Value) -> Option<String> {
    hook["invocationNum"]
        .as_u64()
        .map(|number| format!("Model call {}", number + 1))
}

fn describe_antigravity_progress(hook: &serde_json::Value) -> Option<String> {
    let detail = describe_tool_call(hook)?;
    Some(match hook["stepIdx"].as_u64() {
        Some(step) => format!("Step {} · {detail}", step + 1),
        None => detail,
    })
}

/// agy 1.5 的 `terminationReason` 里表示这一轮没做完的几种。其余（`NO_TOOL_CALL` 正常说完、
/// `TERMINAL_STEP_TYPE` 等）都是正常收尾。
const ANTIGRAVITY_FAILED_TERMINATIONS: &[&str] = &[
    "ERROR",
    "MAX_INVOCATIONS",
    "MAX_FORCED_INVOCATIONS",
    "MAX_TOKEN_BUDGET_EXCEEDED",
    "USER_CANCELED",
];

/// 主会话的 Stop。`fullyIdle: false` 是还有后台子智能体或命令在跑：agy 等它们跑完会再调一次
/// 主会话，那次 Stop 才是收尾。
fn normalize_antigravity_stop(
    hook: &serde_json::Value,
) -> Option<(AgentEventKind, Option<String>)> {
    let error = hook["error"]
        .as_str()
        .map(str::trim)
        .filter(|error| !error.is_empty());
    let failed_reason = hook["terminationReason"]
        .as_str()
        .filter(|reason| ANTIGRAVITY_FAILED_TERMINATIONS.contains(reason));
    if let Some(detail) = error.or(failed_reason) {
        return Some((
            AgentEventKind::TurnFailed,
            Some(format!(
                "⚠ Antigravity stopped: {}",
                truncate_chars(detail, 60)
            )),
        ));
    }
    if hook["fullyIdle"].as_bool() == Some(false) {
        return Some((
            AgentEventKind::ToolFinished,
            Some("Background tasks are still running".to_string()),
        ));
    }
    Some((AgentEventKind::TurnSucceeded, None))
}

/// Antigravity 的子智能体是一段独立的会话，hook 带的是它自己的 `conversationId`；
/// `rootConversationId` 指向主会话（主会话两者相同）。照原样上报，守护会当成用户在终端里
/// 换了一段对话；它的 Stop 也不是主回合收尾。
fn is_antigravity_subagent(hook: &serde_json::Value, provider: &str) -> bool {
    provider == "antigravity"
        && hook["rootConversationId"]
            .as_str()
            .filter(|root| !root.is_empty())
            .is_some_and(|root| hook["conversationId"].as_str() != Some(root))
}

/// Claude Stop / SubagentStop 的 `background_tasks` 里还在跑的子智能体和 workflow 个数。
/// 后台 shell、monitor 不算：开发服务器、`tail -f` 会一直挂着，算上会话就永远不完成；
/// teammate 空闲时也一直报 running。没有这个字段（旧版本、其它 provider）就是 0。
/// Grok 的 Stop 带的是同样内容的 `backgroundTasks`。
fn running_background_agents(hook: &serde_json::Value) -> usize {
    let tasks = hook["background_tasks"]
        .as_array()
        .or_else(|| hook["backgroundTasks"].as_array());
    tasks.map_or(0, |tasks| {
        tasks
            .iter()
            .filter(|task| matches!(task["type"].as_str(), Some("subagent" | "workflow")))
            .filter(|task| task["status"].as_str() == Some("running"))
            .count()
    })
}

/// Claude 的会话名，跟在 SessionStart / UserPromptSubmit / Stop 的生命周期事件后面发。
///
/// `/rename`、`--name` 起的名优先：SessionStart、UserPromptSubmit 的 `session_title`
/// 直接带着，Stop 不带，从转录里读。其次是 Claude 自己生成的标题，只有转录里有。
fn claude_title_event(hook: &serde_json::Value, provider: &str, event: &str) -> Option<AgentEvent> {
    if provider != "claude" {
        return None;
    }
    if !matches!(event, "SessionStart" | "UserPromptSubmit" | "Stop") {
        return None;
    }
    let title = hook["session_title"]
        .as_str()
        .map(str::trim)
        .filter(|title| !title.is_empty())
        .map(String::from)
        .or_else(|| transcript_title(std::path::Path::new(hook["transcript_path"].as_str()?)))?;
    let mut event = build_agent_event(hook, provider, AgentEventKind::SessionTitleChanged, None);
    event.conversation_title = Some(title);
    Some(event)
}

/// Antigravity 不发标题变更事件；生成的摘要标题和 `/rename` 都存在它的会话索引库里。
/// agy 第一轮前后才生成标题，所以每轮开头（PreInvocation）和结束（Stop）都查一次。
/// `root` 只给测试指定数据目录；正常运行时跟 agy 一样认 `GEMINI_HOME`。
fn antigravity_title_event(
    hook: &serde_json::Value,
    provider: &str,
    event: &str,
    root: Option<&str>,
) -> Option<AgentEvent> {
    if provider != "antigravity" || is_antigravity_subagent(hook, provider) {
        return None;
    }
    if !matches!(event, "PreInvocation" | "Stop" | "stop") {
        return None;
    }
    let conversation_id = hook_conversation_id(hook)?;
    let title = smelt_core::antigravity_history::conversation_title(root, &conversation_id)?;
    let mut event = build_agent_event(hook, provider, AgentEventKind::SessionTitleChanged, None);
    event.conversation_title = Some(title);
    Some(event)
}

/// Codex 的 hook 不带标题；它自动生成的名字和 `/rename` 都存在自己的状态库里，见
/// `session_history::codex_thread_title`。名字在首条消息之后异步生成，所以会话开始
/// （续接时已有名字）、每轮开头和结束都查一次。`codex_home` 只给测试指定目录；正常运行时
/// 跟 Codex 一样认 `CODEX_HOME`。
fn codex_title_event(
    hook: &serde_json::Value,
    provider: &str,
    event: &str,
    codex_home: Option<&str>,
) -> Option<AgentEvent> {
    if provider != "codex" {
        return None;
    }
    if !matches!(event, "SessionStart" | "UserPromptSubmit" | "Stop") {
        return None;
    }
    let thread_id = hook_conversation_id(hook)?;
    let title = smelt_core::session_history::codex_thread_title(codex_home, &thread_id)?;
    let mut event = build_agent_event(hook, provider, AgentEventKind::SessionTitleChanged, None);
    event.conversation_title = Some(title);
    Some(event)
}

/// 转录末尾读这么多就够：Claude 改写转录尾部时会把 `custom-title`、`ai-title` 重新追加。
const TRANSCRIPT_TITLE_TAIL_BYTES: u64 = 256 * 1024;

/// 从转录末尾往前找最新的 `custom-title`（`/rename` 起的名）和 `ai-title`（Claude 生成的
/// 标题），前者优先。Claude 自己也是这么读的。这两种记录不在公开文档里，认不出就当没有，
/// 会话名留在首条 prompt。
fn transcript_title(path: &std::path::Path) -> Option<String> {
    use std::io::{Seek, SeekFrom};

    let mut file = std::fs::File::open(path).ok()?;
    let len = file.metadata().ok()?.len();
    file.seek(SeekFrom::Start(
        len.saturating_sub(TRANSCRIPT_TITLE_TAIL_BYTES),
    ))
    .ok()?;
    let mut bytes = Vec::new();
    file.read_to_end(&mut bytes).ok()?;
    // 从中间截断的第一行解析不出来，下面会跳过。
    let text = String::from_utf8_lossy(&bytes);
    let mut custom = None;
    let mut generated = None;
    for line in text.lines().rev() {
        if custom.is_none() && line.contains(r#""type":"custom-title""#) {
            custom = transcript_title_record(line, "custom-title", "customTitle");
        } else if generated.is_none() && line.contains(r#""type":"ai-title""#) {
            generated = transcript_title_record(line, "ai-title", "aiTitle");
        }
        if custom.is_some() && generated.is_some() {
            break;
        }
    }
    custom.flatten().or(generated.flatten())
}

/// 这一行确实是 `kind` 记录时返回它带的名字，空名字是 `Some(None)`（名字被清掉了，不再往前找）。
/// 工具输出里碰巧带着同样子串的行不是这种记录。
fn transcript_title_record(line: &str, kind: &str, field: &str) -> Option<Option<String>> {
    let row: serde_json::Value = serde_json::from_str(line).ok()?;
    (row["type"].as_str() == Some(kind)).then(|| {
        row[field]
            .as_str()
            .map(str::trim)
            .filter(|title| !title.is_empty())
            .map(String::from)
    })
}

fn normalize_cursor_stop(hook: &serde_json::Value) -> Option<(AgentEventKind, Option<String>)> {
    if hook["status"].as_str() != Some("error") {
        return Some((AgentEventKind::TurnSucceeded, None));
    }

    let detail = first_present_str(hook, &["error", "error_message", "message", "reason"])
        .map(|detail| format!("⚠ Cursor turn failed: {}", truncate_chars(detail, 60)))
        .unwrap_or_else(|| "⚠ Cursor turn failed".to_string());
    Some((AgentEventKind::TurnFailed, Some(detail)))
}

/// 按**字符**截断，不能按字节切：`&s[..n]` 是字节切片，第 n 字节一旦落在中文/
/// emoji 的多字节编码中间就会 panic（byte index is not a char boundary）。
fn truncate_chars(s: &str, max_chars: usize) -> String {
    match s.char_indices().nth(max_chars) {
        Some((end, _)) => format!("{}…", &s[..end]),
        None => s.to_string(),
    }
}

/// 依次尝试几个可能的字段名，返回第一个存在的字符串——官方文档没有给出
/// `PostToolUseFailure`/`StopFailure` 的精确错误字段名，宽容读取：拿不到具体
/// 错误文案就退化成通用提示，但「失败」这个事实本身来自 hook_event_name 自己，
/// 不依赖猜中字段名，不会因为猜错而整条不上报。
fn first_present_str<'a>(hook: &'a serde_json::Value, keys: &[&str]) -> Option<&'a str> {
    keys.iter().find_map(|k| hook[*k].as_str())
}

fn is_idle_notification(kind: &str) -> bool {
    matches!(
        kind.trim().to_ascii_lowercase().replace(' ', "_").as_str(),
        "idle_prompt" | "idleprompt" | "idle" | "turn_complete" | "turncomplete"
    )
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    /// 测试 payload 都带事件名，注册时的事件名用不上。
    fn normalize_hook_event_for_provider(
        hook: &serde_json::Value,
        provider: &str,
    ) -> Option<AgentEvent> {
        normalize_hook_event(hook, provider, &hook_event_name(hook, ""))
    }

    /// hook 事件 → (kind, message)：断言用的形状适配。
    fn map_hook_event(hook: &serde_json::Value) -> Option<(AgentEventKind, Option<String>)> {
        map_hook_event_for_provider(hook, "claude")
    }

    fn map_hook_event_for_provider(
        hook: &serde_json::Value,
        provider: &str,
    ) -> Option<(AgentEventKind, Option<String>)> {
        let event = normalize_hook_event_for_provider(hook, provider)?;
        Some((event.kind, event.message))
    }

    /// Copilot 的真实 hook 载荷：`sessionStart` 与 `userPromptSubmitted` 都带
    /// `sessionId`。对话身份必须能从任意一条事件里拿到——绑定靠每条事件自愈，
    /// 不依赖某一次会话开始的握手，用户在 TUI 里 `/resume` 到别的对话也能纠正。
    #[test]
    fn copilot_hooks_carry_the_conversation_id_on_every_event() {
        let started = json!({
            "hook_event_name": "SessionStart",
            "sessionId": "ffd68b82-46e6-4701-acfc-99dece7b9116",
            "cwd": "/work/smelt",
            "source": "new",
            "initialPrompt": "say ok",
        });
        assert_eq!(
            normalize_hook_event_for_provider(&started, "copilot")
                .unwrap()
                .conversation_id
                .as_deref(),
            Some("ffd68b82-46e6-4701-acfc-99dece7b9116")
        );

        let prompt = json!({
            "hook_event_name": "UserPromptSubmit",
            "sessionId": "0a23b00a-e06a-49b9-a5f4-f5e942687a00",
            "prompt": "继续",
        });
        assert_eq!(
            normalize_hook_event_for_provider(&prompt, "copilot")
                .unwrap()
                .conversation_id
                .as_deref(),
            Some("0a23b00a-e06a-49b9-a5f4-f5e942687a00")
        );
    }

    /// Claude 系用 snake_case；认不出 id 的 provider 保持 None，退化成纯终端
    /// 标题语义，绝不能瞎猜一个 id 出来（那会把改名写到别的对话上）。
    #[test]
    fn conversation_id_normalizes_key_names_and_stays_absent_when_unknown() {
        let claude = json!({ "hook_event_name": "PostToolUse", "session_id": "claude-1" });
        assert_eq!(
            normalize_hook_event_for_provider(&claude, "claude")
                .unwrap()
                .conversation_id
                .as_deref(),
            Some("claude-1")
        );

        let blank = json!({ "hook_event_name": "PostToolUse", "session_id": "   " });
        assert_eq!(
            normalize_hook_event_for_provider(&blank, "claude")
                .unwrap()
                .conversation_id,
            None
        );

        let missing = json!({ "hook_event_name": "PostToolUse" });
        assert_eq!(
            normalize_hook_event_for_provider(&missing, "codex")
                .unwrap()
                .conversation_id,
            None
        );
    }

    #[test]
    fn user_prompt_submit_maps_to_thinking() {
        let hook = json!({ "hook_event_name": "UserPromptSubmit" });
        assert_eq!(
            map_hook_event(&hook),
            Some((AgentEventKind::PromptSubmitted, None))
        );
    }

    #[test]
    fn codex_user_prompt_submit_carries_a_conversation_title() {
        let hook = json!({
            "hook_event_name": "UserPromptSubmit",
            "prompt": "  修复 Codex 标题\n并保留用户 rename  "
        });
        let event = normalize_hook_event_for_provider(&hook, "codex").unwrap();
        assert_eq!(
            event.conversation_title.as_deref(),
            Some("修复 Codex 标题 并保留用户 rename")
        );
        assert_eq!(event.message, None, "prompt 标题不应冒充 pending question");
    }

    #[test]
    fn claude_task_notification_opens_the_turn_without_naming_it() {
        let hook = json!({
            "hook_event_name": "UserPromptSubmit",
            "prompt": "<task-notification>\n<task-id>ac060de633f5fa7ff</task-id>\n<status>completed</status>"
        });
        let event = normalize_hook_event_for_provider(&hook, "claude").unwrap();
        assert_eq!(event.kind, AgentEventKind::PromptSubmitted);
        assert_eq!(event.conversation_title, None);
    }

    #[test]
    fn pi_extension_events_use_the_existing_structured_lifecycle() {
        let prompt = normalize_hook_event_for_provider(
            &json!({
                "hook_event_name": "UserPromptSubmit",
                "prompt": "修复 Pi 侧栏状态"
            }),
            "pi",
        )
        .unwrap();
        assert_eq!(prompt.provider, "pi");
        assert_eq!(prompt.kind, AgentEventKind::PromptSubmitted);
        assert_eq!(
            prompt.conversation_title.as_deref(),
            Some("修复 Pi 侧栏状态")
        );
        let tool = normalize_hook_event_for_provider(
            &json!({
                "hook_event_name": "PreToolUse",
                "tool_name": "bash",
                "tool_use_id": "pi-tool-1",
                "tool_input": { "command": "cargo test" }
            }),
            "pi",
        )
        .unwrap();
        assert_eq!(tool.kind, AgentEventKind::ToolStarted);
        assert_eq!(tool.tool_use_id.as_deref(), Some("pi-tool-1"));
        assert_eq!(tool.message.as_deref(), Some("Bash: cargo test"));
        let settled =
            normalize_hook_event_for_provider(&json!({ "hook_event_name": "Stop" }), "pi").unwrap();
        assert_eq!(settled.kind, AgentEventKind::TurnSucceeded);
        let failed = normalize_hook_event_for_provider(
            &json!({
                "hook_event_name": "StopFailure",
                "error_type": "length"
            }),
            "pi",
        )
        .unwrap();
        assert_eq!(failed.kind, AgentEventKind::TurnFailed);
    }

    #[test]
    fn explicit_session_title_becomes_a_phase_neutral_title_event() {
        let event = normalize_hook_event_for_provider(
            &json!({
                "hook_event_name": "SessionTitleChanged",
                "title": "  修复 OpenCode 分屏标题  "
            }),
            "opencode",
        )
        .expect("OpenCode 标题事件必须可归一化");

        assert_eq!(event.kind, AgentEventKind::SessionTitleChanged);
        assert_eq!(
            event.conversation_title.as_deref(),
            Some("修复 OpenCode 分屏标题")
        );
    }

    #[test]
    fn pre_tool_use_carries_tool_name_as_question() {
        let hook = json!({ "hook_event_name": "PreToolUse", "tool_name": "Bash" });
        assert_eq!(
            map_hook_event(&hook),
            Some((AgentEventKind::ToolStarted, Some("Bash".to_string())))
        );
    }

    /// 命令摘要按**字符**截断，不能按字节切：`&cmd[..48]` 遇到第 48 字节落在多字节
    /// 字符中间会直接 panic（"byte index is not a char boundary"），把整个 hook 打挂
    /// ——中文命令一跑就中招，实际见过。
    #[test]
    fn long_cjk_command_does_not_panic_on_char_boundary() {
        // 第 48 字节落在「图」的三字节编码中间
        let cmd = "echo \"=== 卷内容（应见中文软链 + 卷图标）===\"; ls -la /tmp/x; echo done";
        assert!(
            !cmd.is_char_boundary(48),
            "用例前提：第 48 字节须落在字符中间"
        );
        assert!(cmd.chars().count() > 48, "用例前提：字符数须超过截断阈值");

        let hook = json!({
            "hook_event_name": "PreToolUse",
            "tool_name": "Bash",
            "tool_input": { "command": cmd },
        });
        let (kind, q) = map_hook_event(&hook).unwrap();
        assert_eq!(kind, AgentEventKind::ToolStarted);
        let q = q.expect("应带命令摘要");
        assert!(q.starts_with("Bash: echo"), "摘要应保留命令开头：{q}");
        assert!(q.ends_with('…'), "超长应截断并加省略号：{q}");
        assert_eq!(
            q.chars().count(),
            "Bash: ".chars().count() + 48 + 1,
            "截断按字符算：前缀 + 48 字符 + 省略号"
        );
    }

    /// 阈值按字符算而非字节：中文命令字节数很容易翻三倍越过阈值，但字符数并不多。
    /// 旧的 `cmd.len() > 48`（字节）会把这种并不长的命令误判成超长、砍掉尾巴。
    #[test]
    fn cjk_command_within_char_limit_is_not_truncated() {
        let cmd = "echo \"=== 卷内容（应见中文软链 + 卷图标）===\"; ls -la /tmp/x";
        assert!(cmd.len() > 48, "用例前提：字节数须超阈值");
        assert!(cmd.chars().count() <= 48, "用例前提：字符数须未超阈值");

        let hook = json!({
            "hook_event_name": "PreToolUse",
            "tool_name": "Bash",
            "tool_input": { "command": cmd },
        });
        let (_, q) = map_hook_event(&hook).unwrap();
        assert_eq!(
            q.expect("应带命令摘要"),
            format!("Bash: {cmd}"),
            "字符数没超阈值就不该截断"
        );
    }

    /// Claude 的审批不带 tool_use_id。同一次调用的 PreToolUse 和 PermissionRequest 摘要相同，
    /// 守护进程才认得出审批的是并行的哪一个。
    #[test]
    fn a_permission_request_carries_the_input_digest_of_its_tool_call() {
        let hook = |event: &str, url: &str| {
            normalize_hook_event_for_provider(
                &json!({
                    "hook_event_name": event,
                    "session_id": "s",
                    "tool_name": "WebFetch",
                    "tool_input": { "url": url, "prompt": "看看" },
                }),
                "claude",
            )
            .unwrap()
        };
        let started = hook("PreToolUse", "https://a.example");
        let asked = hook("PermissionRequest", "https://a.example");
        let other = hook("PreToolUse", "https://b.example");
        assert!(started.tool_input_digest.is_some());
        assert_eq!(started.tool_input_digest, asked.tool_input_digest);
        assert_ne!(started.tool_input_digest, other.tool_input_digest);

        let notification = normalize_hook_event_for_provider(
            &json!({
                "hook_event_name": "Notification",
                "session_id": "s",
                "notification_type": "permission_prompt",
                "message": "Claude needs your permission",
            }),
            "claude",
        )
        .unwrap();
        assert_eq!(notification.tool_input_digest, None);
    }

    #[test]
    fn permission_request_builds_a_question_from_tool_name() {
        let hook = json!({ "hook_event_name": "PermissionRequest", "tool_name": "Bash" });
        let (kind, q) = map_hook_event(&hook).unwrap();
        assert_eq!(kind, AgentEventKind::ApprovalRequested);
        assert_eq!(q.as_deref(), Some("Wants to run Bash"));
    }

    #[test]
    fn copilot_permission_request_is_not_yet_user_visible() {
        let hook = json!({ "hook_event_name": "PermissionRequest", "tool_name": "Bash" });
        assert_eq!(map_hook_event_for_provider(&hook, "copilot"), None);
    }

    #[test]
    fn codex_permission_request_is_user_visible() {
        let hook = json!({ "hook_event_name": "PermissionRequest", "tool_name": "Bash" });
        assert_eq!(
            map_hook_event_for_provider(&hook, "codex"),
            Some((
                AgentEventKind::ApprovalRequested,
                Some("Wants to run Bash".to_string())
            ))
        );
    }

    #[test]
    fn ask_user_tool_waits_for_input() {
        let hook = json!({ "hook_event_name": "PreToolUse", "tool_name": "ask_user" });
        assert_eq!(
            map_hook_event_for_provider(&hook, "copilot"),
            Some((AgentEventKind::InputRequested, Some("ask_user".to_string())))
        );
    }

    #[test]
    fn codex_request_user_input_waits_with_question_summary() {
        let hook = json!({
            "hook_event_name": "PreToolUse",
            "tool_name": "request_user_input",
            "tool_input": {
                "questions": [{
                    "header": "选择水果",
                    "question": "你想选哪一种水果？"
                }]
            }
        });
        assert_eq!(
            map_hook_event_for_provider(&hook, "codex"),
            Some((
                AgentEventKind::InputRequested,
                Some("你想选哪一种水果？".to_string())
            ))
        );
        let event = normalize_hook_event_for_provider(&hook, "codex").unwrap();
        assert_eq!(event.version, 1);
        assert_eq!(event.kind, AgentEventKind::InputRequested);
        assert_eq!(event.tool_name.as_deref(), Some("request_user_input"));
    }

    #[test]
    fn codex_request_user_input_summary_falls_back_cleanly() {
        let header_only = json!({
            "hook_event_name": "PreToolUse",
            "tool_name": "request_user_input",
            "tool_input": { "questions": [{ "header": "确认操作" }] }
        });
        assert_eq!(
            map_hook_event_for_provider(&header_only, "codex"),
            Some((AgentEventKind::InputRequested, Some("确认操作".to_string())))
        );

        let missing = json!({
            "hook_event_name": "PreToolUse",
            "tool_name": "request_user_input",
            "tool_input": {}
        });
        assert_eq!(
            map_hook_event_for_provider(&missing, "codex"),
            Some((
                AgentEventKind::InputRequested,
                Some("Codex is waiting for your input".to_string())
            ))
        );
    }

    #[test]
    fn codex_request_user_input_post_tool_use_resumes_thinking() {
        let hook = json!({
            "hook_event_name": "PostToolUse",
            "tool_name": "request_user_input"
        });
        assert_eq!(
            map_hook_event_for_provider(&hook, "codex"),
            Some((AgentEventKind::ToolFinished, None))
        );
    }

    #[test]
    fn copilot_native_ask_user_payload_waits_for_input() {
        let hook = json!({
            "hook_event_name": "preToolUse",
            "toolName": "ask_user",
            "toolArgs": "{\"question\":\"选择通知场景\"}"
        });
        assert_eq!(
            map_hook_event_for_provider(&hook, "copilot"),
            Some((AgentEventKind::InputRequested, Some("ask_user".to_string())))
        );
    }

    #[test]
    fn copilot_native_tool_payload_builds_summary() {
        let hook = json!({
            "toolName": "bash",
            "toolArgs": "{\"command\":\"git status\"}"
        });
        assert_eq!(
            describe_tool_call(&hook).as_deref(),
            Some("Bash: git status")
        );
    }

    #[test]
    fn copilot_native_notification_type_waits_for_input() {
        let hook = json!({
            "hook_event_name": "notification",
            "notificationType": "elicitation_dialog",
            "message": "请选择"
        });
        assert_eq!(
            map_hook_event_for_provider(&hook, "copilot"),
            Some((AgentEventKind::InputRequested, Some("请选择".to_string())))
        );
    }

    #[test]
    fn claude_elicitation_url_dialog_maps_to_waiting_for_user() {
        let hook = json!({
            "hook_event_name": "Notification",
            "notification_type": "elicitation_url_dialog",
            "message": "请在浏览器中完成授权"
        });
        assert_eq!(
            map_hook_event(&hook),
            Some((
                AgentEventKind::InputRequested,
                Some("请在浏览器中完成授权".to_string())
            ))
        );
    }

    #[test]
    fn notification_permission_prompt_maps_to_awaiting_approval() {
        let hook = json!({
            "hook_event_name": "Notification",
            "notification_type": "permission_prompt",
            "message": "需要批准执行 rm 命令",
        });
        assert_eq!(
            map_hook_event(&hook),
            Some((
                AgentEventKind::ApprovalRequested,
                Some("需要批准执行 rm 命令".to_string())
            ))
        );
    }

    #[test]
    fn notification_idle_prompt_maps_to_turn_succeeded() {
        let hook = json!({
            "hook_event_name": "Notification",
            "notification_type": "idle_prompt",
            "message": "Turn complete",
        });
        assert_eq!(
            map_hook_event(&hook),
            Some((
                AgentEventKind::TurnSucceeded,
                Some("Turn complete".to_string())
            ))
        );
        assert_eq!(
            map_hook_event_for_provider(&hook, "grok"),
            Some((
                AgentEventKind::TurnSucceeded,
                Some("Turn complete".to_string())
            ))
        );
    }

    #[test]
    fn grok_native_hook_payload_uses_its_camel_case_snake_case_event_name() {
        let prompt = normalize_hook_event_for_provider(
            &json!({
                "hookEventName": "user_prompt_submit",
                "sessionId": "grok-session",
            }),
            "grok",
        )
        .unwrap();
        assert_eq!(prompt.kind, AgentEventKind::PromptSubmitted);

        let tool = normalize_hook_event_for_provider(
            &json!({
                "hookEventName": "pre_tool_use",
                "toolName": "run_terminal_command",
                "toolInput": { "command": "cargo test" },
            }),
            "grok",
        )
        .unwrap();
        assert_eq!(tool.kind, AgentEventKind::ToolStarted);
        assert_eq!(tool.tool_name.as_deref(), Some("run_terminal_command"));

        let stop =
            normalize_hook_event_for_provider(&json!({ "hookEventName": "stop" }), "grok").unwrap();
        assert_eq!(stop.kind, AgentEventKind::TurnSucceeded);
    }

    #[test]
    fn grok_stop_cancelled_ends_the_turn_but_teammate_idle_does_not() {
        let cancelled = normalize_hook_event_for_provider(
            &json!({ "hookEventName": "stop_cancelled" }),
            "grok",
        )
        .unwrap();
        assert_eq!(cancelled.kind, AgentEventKind::TurnSucceeded);

        let teammate = normalize_hook_event_for_provider(
            &json!({ "hook_event_name": "TeammateIdle" }),
            "claude",
        )
        .unwrap();
        assert_eq!(
            teammate.kind,
            AgentEventKind::SubagentStopped,
            "TeammateIdle 是队友停下，不能把主回合标成结束"
        );
    }

    #[test]
    fn grok_idle_notification_aliases_end_the_turn() {
        for hook in [
            json!({
                "hookEventName": "notification",
                "notificationType": "turn_complete",
                "message": "Turn complete",
            }),
            json!({
                "hookEventName": "notification",
                "notification_type": "idle",
            }),
        ] {
            let event = normalize_hook_event_for_provider(&hook, "grok").unwrap();
            assert_eq!(event.kind, AgentEventKind::TurnSucceeded, "{hook}");
        }
    }

    #[test]
    fn kiro_camel_case_prompt_submit_opens_a_turn() {
        let event = normalize_hook_event_for_provider(
            &json!({ "hook_event_name": "userPromptSubmit" }),
            "kiro",
        )
        .unwrap();
        assert_eq!(event.kind, AgentEventKind::PromptSubmitted);
    }

    #[test]
    fn codex_session_stop_ends_the_turn() {
        let event = normalize_hook_event_for_provider(
            &json!({ "hook_event_name": "SessionStop" }),
            "codex",
        )
        .unwrap();
        assert_eq!(event.kind, AgentEventKind::TurnSucceeded);
    }

    #[test]
    fn copilot_background_agent_idle_does_not_end_the_main_turn() {
        let event = normalize_hook_event_for_provider(
            &json!({
                "hook_event_name": "notification",
                "notification_type": "agent_idle",
            }),
            "copilot",
        )
        .unwrap();
        assert_eq!(event.kind, AgentEventKind::SubagentStopped);
    }

    #[test]
    fn copilot_elicitation_dialog_maps_to_waiting_for_user() {
        let hook = json!({
            "hook_event_name": "Notification",
            "notification_type": "elicitation_dialog",
            "message": "请选择部署环境",
        });
        assert_eq!(
            map_hook_event_for_provider(&hook, "copilot"),
            Some((
                AgentEventKind::InputRequested,
                Some("请选择部署环境".to_string())
            ))
        );
    }

    /// 认不出的 notification_type（比如 auth_success）不该反过来乱猜 phase。
    #[test]
    fn notification_unknown_subtype_is_ignored() {
        let hook = json!({
            "hook_event_name": "Notification",
            "notification_type": "auth_success",
            "message": "已登录",
        });
        assert_eq!(map_hook_event(&hook), None);
    }

    #[test]
    fn stop_maps_to_succeeded() {
        let hook = json!({ "hook_event_name": "Stop" });
        assert_eq!(
            map_hook_event(&hook),
            Some((AgentEventKind::TurnSucceeded, None))
        );
    }

    #[test]
    fn antigravity_stop_response_never_forces_another_loop() {
        assert_eq!(
            hook_response("antigravity", "Stop"),
            Some(r#"{"decision":"stop"}"#)
        );
        assert_eq!(hook_response("antigravity", "PostToolUse"), Some("{}"));
        assert_eq!(hook_response("claude", "Stop"), Some("{}"));
    }

    #[test]
    fn kiro_hook_response_is_silent() {
        assert_eq!(hook_response("kiro", "PreToolUse"), None);
        assert_eq!(hook_response("kiro", "Stop"), None);
    }

    #[test]
    fn cursor_prompt_and_stop_aliases_map_to_turn_edges() {
        assert_eq!(
            map_hook_event_for_provider(
                &json!({ "hook_event_name": "beforeSubmitPrompt" }),
                "cursor"
            ),
            Some((AgentEventKind::PromptSubmitted, None))
        );
        assert_eq!(
            map_hook_event_for_provider(&json!({ "hook_event_name": "stop" }), "cursor"),
            Some((AgentEventKind::TurnSucceeded, None))
        );
    }

    #[test]
    fn cursor_stop_status_only_marks_error_as_failed() {
        let hook = json!({
            "hook_event_name": "stop",
            "status": "error"
        });
        let event = normalize_hook_event_for_provider(&hook, "cursor").unwrap();
        assert_eq!(event.kind, AgentEventKind::TurnFailed);
        for status in ["completed", "aborted"] {
            let event = normalize_hook_event_for_provider(
                &json!({ "hook_event_name": "stop", "status": status }),
                "cursor",
            )
            .unwrap();
            assert_eq!(event.kind, AgentEventKind::TurnSucceeded, "status={status}");
        }

        let pascal_error = normalize_hook_event_for_provider(
            &json!({
                "hook_event_name": "Stop",
                "status": "error",
                "error": "model timeout"
            }),
            "cursor",
        )
        .unwrap();
        assert_eq!(pascal_error.kind, AgentEventKind::TurnFailed);
    }

    #[test]
    fn kiro_v3_runtime_events_use_pascal_case() {
        let started = normalize_hook_event_for_provider(
            &json!({ "hook_event_name": "SessionStart" }),
            "kiro",
        )
        .unwrap();
        assert_eq!(started.kind, AgentEventKind::SessionStarted);
        assert_eq!(
            map_hook_event_for_provider(&json!({ "hook_event_name": "UserPromptSubmit" }), "kiro"),
            Some((AgentEventKind::PromptSubmitted, None))
        );
        assert_eq!(
            map_hook_event_for_provider(&json!({ "hook_event_name": "agentSpawn" }), "kiro"),
            None
        );
        // 配置文件 trigger 是 PascalCase；CLI stdin 仍可能发 camelCase。
        assert_eq!(
            map_hook_event_for_provider(&json!({ "hook_event_name": "userPromptSubmit" }), "kiro"),
            Some((AgentEventKind::PromptSubmitted, None))
        );
    }

    #[test]
    fn cursor_ids_and_subagent_type_are_preserved() {
        let hook = json!({
            "hook_event_name": "subagentStart",
            "conversation_id": "cursor-conversation",
            "subagent_type": "explore"
        });
        let event = normalize_hook_event_for_provider(&hook, "cursor").unwrap();
        assert_eq!(event.kind, AgentEventKind::SubagentStarted);
        assert_eq!(event.agent_id.as_deref(), Some("cursor-conversation"));
        assert_eq!(event.message.as_deref(), Some("Subtask: explore"));
    }

    #[test]
    fn hook_args_need_provider_and_event() {
        let args = |list: &[&str]| hook_args(list.iter().map(|arg| arg.to_string()));
        assert_eq!(
            args(&["--provider", "antigravity", "--event", "Stop"]),
            Some(("antigravity".into(), "Stop".into()))
        );
        assert_eq!(args(&["--provider", "codex"]), None);
        assert_eq!(args(&[]), None);
    }

    /// Copilot 的 payload 不带事件名，只能用注册时写进命令行的。
    #[test]
    fn registered_event_covers_payloads_without_an_event_name() {
        let hook = json!({ "sessionId": "s1" });
        assert_eq!(hook_event_name(&hook, "sessionStart"), "sessionStart");
        let grok = json!({ "hookEventName": "session_start" });
        assert_eq!(hook_event_name(&grok, "SessionStart"), "SessionStart");
    }

    #[test]
    fn antigravity_invocation_opens_a_new_running_turn() {
        let hook = json!({
            "hook_event_name": "PreInvocation",
            "invocationNum": 0,
            "conversationId": "conversation-1",
            "rootConversationId": "conversation-1",
            "lastUserInput": "  修复 agy 标题\n和状态  "
        });
        let event = normalize_hook_event_for_provider(&hook, "antigravity").unwrap();
        assert_eq!(event.kind, AgentEventKind::PromptSubmitted);
        assert_eq!(event.message.as_deref(), Some("Model call 1"));
        assert_eq!(event.agent_id.as_deref(), Some("conversation-1"));
        assert_eq!(event.conversation_id.as_deref(), Some("conversation-1"));
        assert_eq!(
            event.conversation_title.as_deref(),
            Some("修复 agy 标题 和状态")
        );

        let subagent = json!({
            "hook_event_name": "PreInvocation",
            "invocationNum": 0,
            "conversationId": "child-1",
            "rootConversationId": "conversation-1",
            "lastUserInput": ""
        });
        let subagent_event = normalize_hook_event_for_provider(&subagent, "antigravity").unwrap();
        assert_eq!(subagent_event.kind, AgentEventKind::SubagentStarted);
        assert_eq!(subagent_event.conversation_id, None);
        assert_eq!(subagent_event.conversation_title, None);
    }

    #[test]
    fn antigravity_post_tool_reports_nested_tool_and_step() {
        let hook = json!({
            "hook_event_name": "PostToolUse",
            "toolCall": {
                "name": "run_command",
                "args": { "CommandLine": "cargo test" }
            },
            "stepIdx": 4,
            "error": "",
            "conversationId": "conversation-2"
        });
        let event = normalize_hook_event_for_provider(&hook, "antigravity").unwrap();
        assert_eq!(event.kind, AgentEventKind::ToolFinished);
        assert_eq!(event.tool_name.as_deref(), Some("run_command"));
        assert_eq!(event.tool_use_id.as_deref(), Some("4"));
        assert_eq!(event.agent_id.as_deref(), Some("conversation-2"));
        assert_eq!(event.message.as_deref(), Some("Step 5 · Bash: cargo test"));
    }

    #[test]
    fn antigravity_post_tool_error_remains_non_terminal_progress() {
        let hook = json!({
            "hook_event_name": "PostToolUse",
            "toolCall": { "name": "run_command", "args": {} },
            "stepIdx": 2,
            "error": "exit status 1"
        });
        assert_eq!(
            map_hook_event_for_provider(&hook, "antigravity"),
            Some((
                AgentEventKind::ToolFailed,
                Some("⚠ run_command failed: exit status 1".to_string())
            ))
        );
    }

    #[test]
    fn antigravity_stop_distinguishes_idle_background_and_failure() {
        let stop = |fields: serde_json::Value| {
            let mut hook = json!({
                "hookEventName": "Stop",
                "conversationId": "main",
                "rootConversationId": "main",
                "fullyIdle": true,
                "terminationReason": "NO_TOOL_CALL",
                "error": ""
            });
            for (key, value) in fields.as_object().unwrap() {
                hook[key] = value.clone();
            }
            map_hook_event_for_provider(&hook, "antigravity")
        };
        assert_eq!(stop(json!({})), Some((AgentEventKind::TurnSucceeded, None)));
        assert_eq!(
            stop(json!({ "fullyIdle": false })),
            Some((
                AgentEventKind::ToolFinished,
                Some("Background tasks are still running".to_string())
            ))
        );
        assert_eq!(
            stop(json!({ "terminationReason": "ERROR", "error": "rate limited" })),
            Some((
                AgentEventKind::TurnFailed,
                Some("⚠ Antigravity stopped: rate limited".to_string())
            ))
        );
        for reason in [
            "ERROR",
            "MAX_INVOCATIONS",
            "MAX_FORCED_INVOCATIONS",
            "MAX_TOKEN_BUDGET_EXCEEDED",
            "USER_CANCELED",
        ] {
            assert_eq!(
                stop(json!({ "terminationReason": reason, "fullyIdle": false })),
                Some((
                    AgentEventKind::TurnFailed,
                    Some(format!("⚠ Antigravity stopped: {reason}"))
                )),
            );
        }
        assert_eq!(
            stop(json!({ "terminationReason": "TERMINAL_STEP_TYPE" })),
            Some((AgentEventKind::TurnSucceeded, None))
        );
    }

    /// agy 1.5.28 实抓的 hook 序列（只留用到的字段）。前台子智能体的 Stop 夹在主会话第 3 次
    /// 模型调用中间；后台子智能体跑完后 agy 再调一次主会话。两种都只有主会话最后那次 Stop 收尾。
    #[test]
    fn antigravity_subagent_stops_never_end_the_main_turn() {
        const FOREGROUND: &str = r#"
{"hookEventName":"SessionStart","conversationId":"main","rootConversationId":"main","lastUserInput":"Delegate to a subagent"}
{"hookEventName":"PreInvocation","conversationId":"main","rootConversationId":"main","lastUserInput":"Delegate to a subagent","invocationNum":0}
{"hookEventName":"SessionStart","conversationId":"sub","rootConversationId":"main","lastUserInput":""}
{"hookEventName":"PostToolUse","conversationId":"main","rootConversationId":"main","lastUserInput":"Delegate to a subagent","error":""}
{"hookEventName":"PreInvocation","conversationId":"sub","rootConversationId":"main","lastUserInput":"","invocationNum":0}
{"hookEventName":"PostInvocation","conversationId":"main","rootConversationId":"main","lastUserInput":"Delegate to a subagent","invocationNum":0}
{"hookEventName":"PreInvocation","conversationId":"main","rootConversationId":"main","lastUserInput":"Delegate to a subagent","invocationNum":1}
{"hookEventName":"PostToolUse","conversationId":"sub","rootConversationId":"main","lastUserInput":"","error":""}
{"hookEventName":"PostInvocation","conversationId":"sub","rootConversationId":"main","lastUserInput":"","invocationNum":0}
{"hookEventName":"PreInvocation","conversationId":"sub","rootConversationId":"main","lastUserInput":"","invocationNum":1}
{"hookEventName":"PostInvocation","conversationId":"main","rootConversationId":"main","lastUserInput":"Delegate to a subagent","invocationNum":1}
{"hookEventName":"PreInvocation","conversationId":"main","rootConversationId":"main","lastUserInput":"Delegate to a subagent","invocationNum":2}
{"hookEventName":"PostInvocation","conversationId":"sub","rootConversationId":"main","lastUserInput":"","invocationNum":1}
{"hookEventName":"Stop","conversationId":"sub","rootConversationId":"main","lastUserInput":"","fullyIdle":true,"terminationReason":"NO_TOOL_CALL","error":""}
{"hookEventName":"PostInvocation","conversationId":"main","rootConversationId":"main","lastUserInput":"Delegate to a subagent","invocationNum":2}
{"hookEventName":"Stop","conversationId":"main","rootConversationId":"main","lastUserInput":"Delegate to a subagent","fullyIdle":true,"terminationReason":"NO_TOOL_CALL","error":""}
"#;
        const BACKGROUND: &str = r#"
{"hookEventName":"SessionStart","conversationId":"main","rootConversationId":"main","lastUserInput":"Delegate to a subagent"}
{"hookEventName":"PreInvocation","conversationId":"main","rootConversationId":"main","lastUserInput":"Delegate to a subagent","invocationNum":0}
{"hookEventName":"PostToolUse","conversationId":"main","rootConversationId":"main","lastUserInput":"Delegate to a subagent","error":""}
{"hookEventName":"SessionStart","conversationId":"sub","rootConversationId":"main","lastUserInput":""}
{"hookEventName":"PostInvocation","conversationId":"main","rootConversationId":"main","lastUserInput":"Delegate to a subagent","invocationNum":0}
{"hookEventName":"PreInvocation","conversationId":"sub","rootConversationId":"main","lastUserInput":"","invocationNum":0}
{"hookEventName":"PreInvocation","conversationId":"main","rootConversationId":"main","lastUserInput":"Delegate to a subagent","invocationNum":1}
{"hookEventName":"PostInvocation","conversationId":"main","rootConversationId":"main","lastUserInput":"Delegate to a subagent","invocationNum":1}
{"hookEventName":"Stop","conversationId":"main","rootConversationId":"main","lastUserInput":"Delegate to a subagent","fullyIdle":false,"terminationReason":"NO_TOOL_CALL","error":""}
{"hookEventName":"PostInvocation","conversationId":"sub","rootConversationId":"main","lastUserInput":"","invocationNum":0}
{"hookEventName":"Stop","conversationId":"sub","rootConversationId":"main","lastUserInput":"","fullyIdle":true,"terminationReason":"NO_TOOL_CALL","error":""}
{"hookEventName":"PreInvocation","conversationId":"main","rootConversationId":"main","lastUserInput":"Delegate to a subagent","invocationNum":0}
{"hookEventName":"PostInvocation","conversationId":"main","rootConversationId":"main","lastUserInput":"Delegate to a subagent","invocationNum":0}
{"hookEventName":"Stop","conversationId":"main","rootConversationId":"main","lastUserInput":"Delegate to a subagent","fullyIdle":true,"terminationReason":"NO_TOOL_CALL","error":""}
"#;
        for (name, sequence) in [("foreground", FOREGROUND), ("background", BACKGROUND)] {
            let events: Vec<AgentEvent> = sequence
                .lines()
                .filter(|line| !line.is_empty())
                .map(|line| serde_json::from_str(line).unwrap())
                .filter_map(|hook| normalize_hook_event_for_provider(&hook, "antigravity"))
                .collect();
            let finished: Vec<usize> = events
                .iter()
                .enumerate()
                .filter(|(_, event)| {
                    event.kind.occupancy()
                        == smelt_core::agent_event::Occupancy::Finish { failed: false }
                })
                .map(|(index, _)| index)
                .collect();
            assert_eq!(finished, vec![events.len() - 1], "{name}");
            assert!(
                events
                    .iter()
                    .all(|event| event.conversation_id.as_deref() != Some("sub")),
                "{name}"
            );
        }
    }

    /// 实测顺序：派出后台子智能体 → 主回合 Stop（子智能体都还在跑）→ 几分钟后子智能体结束、
    /// 主回合被叫醒 → 再 Stop。只有最后一次 Stop 的快照里没有子任务，才算完成。
    #[test]
    fn claude_stop_with_running_subagents_is_not_finished() {
        let stop = |tasks: serde_json::Value| {
            map_hook_event(&json!({ "hook_event_name": "Stop", "background_tasks": tasks }))
        };
        assert_eq!(
            stop(json!([
                { "id": "a1", "type": "subagent", "status": "running", "agent_type": "Explore" },
                { "id": "a2", "type": "subagent", "status": "running", "agent_type": "Explore" },
                { "id": "w1", "type": "workflow", "status": "running", "name": "review" },
            ])),
            Some((
                AgentEventKind::ToolFinished,
                Some("3 subtasks still running in the background".to_string())
            ))
        );
        assert_eq!(
            stop(json!([])),
            Some((AgentEventKind::TurnSucceeded, None)),
            "子任务都结束了，这次 Stop 才是完成"
        );
        assert_eq!(
            stop(json!([
                { "id": "b1", "type": "shell", "status": "running", "command": "npm run dev" },
                { "id": "m1", "type": "monitor", "status": "running" },
                { "id": "t1", "type": "teammate", "status": "running" },
                { "id": "a1", "type": "subagent", "status": "completed" },
            ])),
            Some((AgentEventKind::TurnSucceeded, None)),
            "后台 shell、monitor、空闲 teammate 会一直挂着，不能拦住完成"
        );
        assert_eq!(
            map_hook_event(&json!({ "hook_event_name": "Stop" })),
            Some((AgentEventKind::TurnSucceeded, None)),
            "不带快照的旧版本照旧"
        );
        assert_eq!(
            map_hook_event_for_provider(
                &json!({
                    "hookEventName": "stop",
                    "backgroundTasks": [
                        { "id": "t1", "type": "subagent", "status": "running", "agentType": "explore" }
                    ]
                }),
                "grok"
            ),
            Some((
                AgentEventKind::ToolFinished,
                Some("1 subtask still running in the background".to_string())
            )),
            "Grok 的快照字段是驼峰"
        );
    }

    fn transcript(name: &str, lines: &[&str]) -> std::path::PathBuf {
        let path = std::env::temp_dir().join(format!(
            "smelt-notify-title-{}-{name}.jsonl",
            std::process::id()
        ));
        std::fs::write(&path, lines.join("\n")).unwrap();
        path
    }

    #[test]
    fn transcript_title_prefers_the_latest_rename_then_the_generated_title() {
        // 别的记录里嵌着同样子串（比如工具结果里的结构化对象）不是标题记录。
        let noise = r#"{"type":"user","toolUseResult":{"type":"ai-title","aiTitle":"误认的标题"}}"#;
        let generated = [
            r#"{"type":"ai-title","aiTitle":"旧的生成标题","sessionId":"s"}"#,
            r#"{"type":"user","message":{"content":"继续"}}"#,
            r#"{"type":"ai-title","aiTitle":"会话标题和状态逻辑","sessionId":"s"}"#,
            noise,
        ];
        let path = transcript("generated", &generated);
        assert_eq!(
            transcript_title(&path).as_deref(),
            Some("会话标题和状态逻辑")
        );

        let renamed: Vec<&str> = generated
            .iter()
            .copied()
            .chain([
                r#"{"type":"custom-title","customTitle":"我起的名","sessionId":"s"}"#,
                r#"{"type":"ai-title","aiTitle":"更新的生成标题","sessionId":"s"}"#,
            ])
            .collect();
        let path = transcript("renamed", &renamed);
        assert_eq!(transcript_title(&path).as_deref(), Some("我起的名"));

        let cleared: Vec<&str> = renamed
            .iter()
            .copied()
            .chain([r#"{"type":"custom-title","customTitle":"","sessionId":"s"}"#])
            .collect();
        let path = transcript("cleared", &cleared);
        assert_eq!(
            transcript_title(&path).as_deref(),
            Some("更新的生成标题"),
            "名字被清掉后回到生成标题，不翻出更早的名字"
        );

        let path = transcript(
            "untitled",
            &[r#"{"type":"user","message":{"content":"hi"}}"#],
        );
        assert_eq!(transcript_title(&path), None);
        assert_eq!(
            transcript_title(std::path::Path::new("/nonexistent/smelt.jsonl")),
            None
        );
    }

    #[test]
    fn claude_title_event_follows_session_start_prompt_and_stop() {
        let path = transcript(
            "event",
            &[r#"{"type":"ai-title","aiTitle":"压缩逻辑与显示","sessionId":"s"}"#],
        );
        let transcript_path = path.to_str().unwrap();
        for name in ["SessionStart", "UserPromptSubmit", "Stop"] {
            let hook = json!({
                "hook_event_name": name,
                "session_id": "s",
                "transcript_path": transcript_path,
            });
            let event =
                claude_title_event(&hook, "claude", &hook_event_name(&hook, "")).expect(name);
            assert_eq!(event.kind, AgentEventKind::SessionTitleChanged);
            assert_eq!(event.conversation_id.as_deref(), Some("s"));
            assert_eq!(
                event.conversation_title.as_deref(),
                Some("压缩逻辑与显示"),
                "{name}"
            );
        }

        let renamed = json!({
            "hook_event_name": "UserPromptSubmit",
            "session_title": " 我起的名 ",
            "transcript_path": transcript_path,
        });
        assert_eq!(
            claude_title_event(&renamed, "claude", &hook_event_name(&renamed, ""))
                .and_then(|event| event.conversation_title)
                .as_deref(),
            Some("我起的名")
        );

        let tool = json!({ "hook_event_name": "PreToolUse", "transcript_path": transcript_path });
        assert_eq!(
            claude_title_event(&tool, "claude", &hook_event_name(&tool, "")),
            None,
            "工具事件不读转录"
        );
        let codex = json!({ "hook_event_name": "Stop", "transcript_path": transcript_path });
        assert_eq!(
            claude_title_event(&codex, "codex", &hook_event_name(&codex, "")),
            None,
            "转录格式只认 Claude 的"
        );
    }

    #[test]
    fn codex_title_event_reads_the_thread_name_on_start_prompt_and_stop() {
        let home = std::env::temp_dir().join(format!("smelt-notify-codex-{}", std::process::id()));
        std::fs::create_dir_all(&home).unwrap();
        let conn = rusqlite::Connection::open(home.join("state_5.sqlite")).unwrap();
        conn.execute_batch(
            "create table if not exists threads (id text primary key, title text not null \
             default '', name text, archived integer not null default 0);
             insert or replace into threads (id, title, name) values ('t1', '帮我看下', '修复侧栏标题');",
        )
        .unwrap();
        drop(conn);
        let dir = home.to_str();
        for name in ["SessionStart", "UserPromptSubmit", "Stop"] {
            let hook = json!({ "hook_event_name": name, "session_id": "t1" });
            let event =
                codex_title_event(&hook, "codex", &hook_event_name(&hook, ""), dir).expect(name);
            assert_eq!(event.kind, AgentEventKind::SessionTitleChanged);
            assert_eq!(event.conversation_id.as_deref(), Some("t1"));
            assert_eq!(event.conversation_title.as_deref(), Some("修复侧栏标题"));
        }
        let tool = json!({ "hook_event_name": "PostToolUse", "session_id": "t1" });
        assert_eq!(
            codex_title_event(&tool, "codex", &hook_event_name(&tool, ""), dir),
            None
        );
        let other = json!({ "hook_event_name": "Stop", "session_id": "t1" });
        assert_eq!(
            codex_title_event(&other, "claude", &hook_event_name(&other, ""), dir),
            None
        );
        let unknown = json!({ "hook_event_name": "Stop", "session_id": "t2" });
        assert_eq!(
            codex_title_event(&unknown, "codex", &hook_event_name(&unknown, ""), dir),
            None
        );
        let _ = std::fs::remove_dir_all(&home);
    }

    #[test]
    fn antigravity_title_event_reads_the_summary_title_on_invocation_and_stop() {
        let root = std::env::temp_dir().join(format!("smelt-notify-agy-{}", std::process::id()));
        std::fs::create_dir_all(&root).unwrap();
        let conn = rusqlite::Connection::open(root.join("conversation_summaries.db")).unwrap();
        conn.execute_batch(
            "create table if not exists conversation_summaries \
             (conversation_id text primary key, title text not null default '');
             insert or replace into conversation_summaries values ('c1', 'Scheduled Post');",
        )
        .unwrap();
        drop(conn);
        let dir = root.to_str();
        for name in ["PreInvocation", "Stop"] {
            let hook =
                json!({ "hook_event_name": name, "conversationId": "c1", "lastUserInput": "hi" });
            let event =
                antigravity_title_event(&hook, "antigravity", &hook_event_name(&hook, ""), dir)
                    .expect(name);
            assert_eq!(event.kind, AgentEventKind::SessionTitleChanged);
            assert_eq!(event.conversation_id.as_deref(), Some("c1"));
            assert_eq!(event.conversation_title.as_deref(), Some("Scheduled Post"));
        }
        let tool = json!({ "hook_event_name": "PostToolUse", "conversationId": "c1" });
        assert_eq!(
            antigravity_title_event(&tool, "antigravity", &hook_event_name(&tool, ""), dir),
            None
        );
        let other = json!({ "hook_event_name": "Stop", "conversationId": "c1" });
        assert_eq!(
            antigravity_title_event(&other, "claude", &hook_event_name(&other, ""), dir),
            None
        );
        let unknown =
            json!({ "hook_event_name": "Stop", "conversationId": "c2", "lastUserInput": "hi" });
        assert_eq!(
            antigravity_title_event(&unknown, "antigravity", &hook_event_name(&unknown, ""), dir),
            None
        );
        let _ = std::fs::remove_dir_all(&root);
    }

    /// 子智能体的 hook 带它自己的 id；照原样上报，守护会以为换了对话、把名字清掉。
    /// 字段取自 agy 实抓的 hook（主会话和子智能体各一条）。
    #[test]
    fn antigravity_subagent_hooks_do_not_rebind_the_conversation() {
        let main = json!({
            "hookEventName": "PreInvocation", "invocationNum": 0, "initialNumSteps": 1,
            "conversationId": "main", "rootConversationId": "main",
            "lastUserInput": "Start two research subagents"
        });
        let child = json!({
            "hookEventName": "PreInvocation", "invocationNum": 0, "initialNumSteps": 0,
            "conversationId": "child", "rootConversationId": "main", "lastUserInput": ""
        });
        let child_stop = json!({
            "hookEventName": "Stop", "fullyIdle": true, "terminationReason": "NO_TOOL_CALL",
            "conversationId": "child", "rootConversationId": "main"
        });
        let main = normalize_hook_event_for_provider(&main, "antigravity").unwrap();
        assert_eq!(main.conversation_id.as_deref(), Some("main"));
        let child_event = normalize_hook_event_for_provider(&child, "antigravity").unwrap();
        assert_eq!(child_event.kind, AgentEventKind::SubagentStarted);
        assert_eq!(child_event.conversation_id, None);
        assert_eq!(
            antigravity_title_event(&child, "antigravity", &hook_event_name(&child, ""), None),
            None
        );
        let child_stop_event =
            normalize_hook_event_for_provider(&child_stop, "antigravity").unwrap();
        assert_eq!(
            child_stop_event.kind,
            AgentEventKind::SubagentStopped,
            "子智能体 Stop 不能把主会话标成回合结束"
        );
        assert_eq!(child_stop_event.conversation_id, None);
        assert_eq!(
            antigravity_title_event(
                &child_stop,
                "antigravity",
                &hook_event_name(&child_stop, ""),
                None
            ),
            None
        );
        // 只认 Antigravity：别家的 hook 不带这一项也照常绑定。
        let claude = json!({ "hook_event_name": "Stop", "session_id": "s" });
        assert_eq!(
            normalize_hook_event_for_provider(&claude, "claude")
                .unwrap()
                .conversation_id
                .as_deref(),
            Some("s")
        );
    }

    #[test]
    fn copilot_config_event_aliases_map_to_the_same_phases() {
        assert_eq!(
            map_hook_event_for_provider(
                &json!({ "hook_event_name": "userPromptSubmitted" }),
                "copilot"
            ),
            Some((AgentEventKind::PromptSubmitted, None))
        );
        assert_eq!(
            map_hook_event_for_provider(&json!({ "hook_event_name": "agentStop" }), "copilot"),
            Some((AgentEventKind::TurnSucceeded, None))
        );
        assert_eq!(
            map_hook_event_for_provider(&json!({ "hook_event_name": "sessionEnd" }), "copilot"),
            Some((AgentEventKind::SessionEnded, None))
        );
    }

    #[test]
    fn session_end_maps_to_dead() {
        let hook = json!({ "hook_event_name": "SessionEnd" });
        assert_eq!(
            map_hook_event(&hook),
            Some((AgentEventKind::SessionEnded, None))
        );
    }

    #[test]
    fn unknown_event_name_is_ignored() {
        let hook = json!({ "hook_event_name": "SomethingWeirdFromAFutureVersion" });
        assert_eq!(map_hook_event(&hook), None);
    }

    #[test]
    fn missing_hook_event_name_is_ignored() {
        assert_eq!(map_hook_event(&json!({})), None);
    }

    #[test]
    fn session_start_is_phase_neutral_metadata() {
        let event = normalize_hook_event_for_provider(
            &json!({ "hook_event_name": "SessionStart" }),
            "claude",
        )
        .unwrap();
        assert_eq!(event.kind, AgentEventKind::SessionStarted);
        assert_eq!(
            event.kind.occupancy(),
            smelt_core::agent_event::Occupancy::Metadata
        );
    }

    #[test]
    fn subagent_start_carries_agent_type() {
        let hook = json!({ "hook_event_name": "SubagentStart", "agent_type": "Explore" });
        assert_eq!(
            map_hook_event(&hook),
            Some((
                AgentEventKind::SubagentStarted,
                Some("Subtask: Explore".to_string())
            ))
        );
    }

    #[test]
    fn copilot_camel_case_subagent_start_is_supported() {
        let hook = json!({ "hook_event_name": "subagentStart", "agent_type": "Explore" });
        assert_eq!(
            map_hook_event_for_provider(&hook, "copilot"),
            Some((
                AgentEventKind::SubagentStarted,
                Some("Subtask: Explore".to_string())
            ))
        );
    }

    #[test]
    fn copilot_error_event_is_distinct_from_success() {
        let hook = json!({ "hook_event_name": "ErrorOccurred", "message": "rate limited" });
        assert_eq!(
            map_hook_event_for_provider(&hook, "copilot"),
            Some((
                AgentEventKind::TurnFailed,
                Some("⚠ Interrupted by an error: rate limited".to_string())
            ))
        );
    }

    #[test]
    fn copilot_recoverable_error_keeps_the_turn_working() {
        let hook = json!({
            "hook_event_name": "errorOccurred",
            "message": "temporary network error",
            "recoverable": true
        });
        let event = normalize_hook_event_for_provider(&hook, "copilot").unwrap();
        assert_eq!(event.kind, AgentEventKind::ToolFailed);
        assert!(
            event
                .message
                .as_deref()
                .unwrap()
                .contains("temporary network error")
        );
    }

    #[test]
    fn subagent_start_without_agent_type_falls_back() {
        let hook = json!({ "hook_event_name": "SubagentStart" });
        assert_eq!(
            map_hook_event(&hook),
            Some((
                AgentEventKind::SubagentStarted,
                Some("Running a subtask".to_string())
            ))
        );
    }

    #[test]
    fn subagent_stop_maps_to_thinking() {
        let hook = json!({ "hook_event_name": "SubagentStop" });
        assert_eq!(
            map_hook_event(&hook),
            Some((AgentEventKind::SubagentStopped, None))
        );
    }

    #[test]
    fn post_tool_use_failure_carries_error_when_present() {
        let hook = json!({
            "hook_event_name": "PostToolUseFailure",
            "tool_name": "Bash",
            "error": "command not found",
        });
        let (kind, q) = map_hook_event(&hook).unwrap();
        assert_eq!(kind, AgentEventKind::ToolFailed);
        assert_eq!(q.as_deref(), Some("⚠ Bash failed: command not found"));
    }

    /// 官方字段名没有精确文档，宽容读取：这里故意不给 `error`，只给
    /// `tool_error`，验证 first_present_str 会往下试。
    #[test]
    fn post_tool_use_failure_falls_back_to_alternate_field_name() {
        let hook = json!({
            "hook_event_name": "PostToolUseFailure",
            "tool_name": "Write",
            "tool_error": "permission denied",
        });
        let (_, q) = map_hook_event(&hook).unwrap();
        assert_eq!(q.as_deref(), Some("⚠ Write failed: permission denied"));
    }

    /// 一个错误字段都拿不到也不能整条不上报——「失败」这个事实来自
    /// hook_event_name 本身，不依赖猜中字段名。
    #[test]
    fn post_tool_use_failure_without_any_known_field_still_reports() {
        let hook = json!({ "hook_event_name": "PostToolUseFailure", "tool_name": "Bash" });
        let (kind, q) = map_hook_event(&hook).unwrap();
        assert_eq!(kind, AgentEventKind::ToolFailed);
        assert_eq!(q.as_deref(), Some("⚠ Bash failed"));
    }

    #[test]
    fn stop_failure_differs_from_plain_stop() {
        let hook = json!({ "hook_event_name": "StopFailure", "error_type": "rate_limit" });
        let (kind, q) = map_hook_event(&hook).unwrap();
        assert_eq!(kind, AgentEventKind::TurnFailed);
        assert_eq!(q.as_deref(), Some("⚠ Interrupted by an error: rate_limit"));
        // 失败与正常 Stop 必须是不同 phase，不能只靠文案区分。
        assert_ne!(
            map_hook_event(&hook),
            map_hook_event(&json!({ "hook_event_name": "Stop" }))
        );
    }

    #[test]
    fn stop_failure_without_reason_still_flags_error() {
        let hook = json!({ "hook_event_name": "StopFailure" });
        let (_, q) = map_hook_event(&hook).unwrap();
        assert_eq!(q.as_deref(), Some("⚠ Interrupted by an error"));
    }
}
