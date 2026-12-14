//! 用测试程序自己当 ACP agent，端到端走完整条 spawn 路径：真子进程、真 stdio、
//! SDK 真实的消息分发。不依赖本机装了什么解释器，CI 每次都跑。
//!
//! 测试带着 [`FAKE_AGENT_ENV`] 再起一份测试程序自己。`ctor` 在 main 之前、libtest 往
//! stdout 打任何东西之前接管这个进程，按剧本在 stdio 上说 JSON-RPC，说完就退出。
//! 不能放进普通测试函数里接管：libtest 会先打一行 `running 1 test`，弄脏 JSON-RPC 通道。

use std::collections::BTreeMap;
use std::io::BufRead as _;

use serde_json::{Value, json};

use super::*;

const FAKE_AGENT_ENV: &str = "SMELT_TEST_FAKE_ACP_AGENT";
const FAKE_IMAGE_ENV: &str = "SMELT_TEST_FAKE_ACP_IMAGE";

/// `session/load` 时先重放两条历史再回响应。
const SCRIPT_REPLAY: &str = "replay";
/// `session/load` 响应后仍异步续推剩余重放（模拟 `agy acp` 1.5.14 行为）。
const SCRIPT_ASYNC_REPLAY: &str = "async-replay";
/// `session/set_config_option` 响应前线序上有正文更新（验证配置确认不会超车）。
const SCRIPT_CONFIG_ORDER: &str = "config-order";
/// `session/prompt` 时连吐几段正文增量，紧接着回收尾响应。
const SCRIPT_STREAM: &str = "stream";
/// 实时 `read_file` 读图但不带 `content`（模拟 `agy acp` 行为）。
const SCRIPT_READ_IMAGE_LIVE: &str = "read-image-live";
/// `session/load` 重放已完成 `read_file` 读图但不带 `content`（模拟 `agy acp` 重放）。
const SCRIPT_READ_IMAGE_REPLAY: &str = "read-image-replay";
/// 实时 `agy acp` 的 `update_steps` 工具调用（含后续 `tool_call_update`）与普通工具混合。
const SCRIPT_UPDATE_STEPS_LIVE: &str = "update-steps-live";
/// `session/load` 重放多条已完成 `update_steps` 与普通工具混合。
const SCRIPT_UPDATE_STEPS_REPLAY: &str = "update-steps-replay";
/// 声明 `compact` 命令的 agent 收到 `/compact` 时静默返回 `usage_update` + `end_turn`。
const SCRIPT_COMPACT_SILENT: &str = "compact-silent";
/// 声明 `compact` 命令的 agent 收到 `/compact <说明>` 后发出正文回复。
const SCRIPT_COMPACT_WITH_REPLY: &str = "compact-with-reply";
/// 未声明 `compact` 命令的 agent 收到 `/compact` 时当作普通消息处理。
const SCRIPT_COMPACT_UNADVERTISED: &str = "compact-unadvertised";

/// 一轮回复拆成多段：一次性吐完整段就测不出「正文必须排在回合结束之前」。
const STREAM_CHUNKS: [&str; 3] = ["你", "好", "，世界"];

#[ctor::ctor(unsafe)]
fn serve_as_fake_agent() {
    let Some(script) = std::env::var_os(FAKE_AGENT_ENV) else {
        return;
    };
    serve(&script.to_string_lossy());
    std::process::exit(0);
}

fn serve(script: &str) {
    let mut out = std::io::stdout().lock();
    for line in std::io::stdin().lock().lines() {
        let Ok(line) = line else {
            return;
        };
        let Ok(message) = serde_json::from_str::<Value>(&line) else {
            continue;
        };
        // 只回请求；client 发来的通知一律不理。
        let (Some(id), Some(method)) = (
            message.get("id").cloned(),
            message.get("method").and_then(Value::as_str),
        ) else {
            continue;
        };
        let session_id = &message["params"]["sessionId"];
        let result = match method {
            "initialize" => json!({
                "protocolVersion": 1,
                "agentCapabilities": {"loadSession": true},
            }),
            "session/new"
                if matches!(script, SCRIPT_COMPACT_SILENT | SCRIPT_COMPACT_WITH_REPLY) =>
            {
                let sid = json!("fake-session");
                send(
                    &mut out,
                    json!({"jsonrpc": "2.0", "id": id, "result": {"sessionId": sid}}),
                );
                send(
                    &mut out,
                    json!({
                        "jsonrpc": "2.0",
                        "method": "session/update",
                        "params": {
                            "sessionId": sid,
                            "update": {
                                "sessionUpdate": "available_commands_update",
                                "availableCommands": [
                                    {"name": "compact", "description": "Compact context"}
                                ]
                            }
                        }
                    }),
                );
                continue;
            }
            "session/new" => json!({"sessionId": "fake-session"}),
            "session/load" if script == SCRIPT_REPLAY => {
                // ACP 规范要求重放先于响应。
                send(
                    &mut out,
                    update(session_id, "user_message_chunk", "早先的问题"),
                );
                send(
                    &mut out,
                    update(session_id, "agent_message_chunk", "早先的回答"),
                );
                json!({})
            }
            "session/load" if script == SCRIPT_ASYNC_REPLAY => {
                send(
                    &mut out,
                    update(session_id, "user_message_chunk", "早先的问题"),
                );
                send(&mut out, json!({"jsonrpc": "2.0", "id": id, "result": {}}));
                // 模拟 agent 返回 LoadSessionResponse 后继续在后台流式推送剩余历史。
                std::thread::sleep(std::time::Duration::from_millis(10));
                send(
                    &mut out,
                    update(session_id, "agent_message_chunk", "早先的回答前半"),
                );
                std::thread::sleep(std::time::Duration::from_millis(15));
                send(
                    &mut out,
                    update(session_id, "agent_message_chunk", "早先的回答后半"),
                );
                continue;
            }
            "session/set_config_option" if script == SCRIPT_CONFIG_ORDER => {
                send(
                    &mut out,
                    update(session_id, "agent_message_chunk", "配置确认前的正文"),
                );
                json!({
                    "configOptions": [{
                        "id": "mode",
                        "name": "Mode",
                        "type": "select",
                        "currentValue": "auto",
                        "options": [
                            {"value": "default", "name": "Default"},
                            {"value": "auto", "name": "Auto"}
                        ]
                    }]
                })
            }
            "session/load" if script == SCRIPT_READ_IMAGE_REPLAY => {
                let path = std::env::var(FAKE_IMAGE_ENV).unwrap_or_default();
                send(
                    &mut out,
                    read_tool_update(
                        session_id,
                        "tool_call",
                        "call-replay-img",
                        "completed",
                        &path,
                    ),
                );
                json!({})
            }
            "session/load" if script == SCRIPT_UPDATE_STEPS_REPLAY => {
                send(
                    &mut out,
                    update_steps_wire(
                        session_id,
                        "tool_call",
                        "call_replay_step_1",
                        "completed",
                        Some(json!({
                            "steps": [
                                {"status": "in_progress", "title": "Inspect schema"},
                                {"status": "pending", "title": "Patch translator"}
                            ]
                        })),
                    ),
                );
                send(
                    &mut out,
                    read_tool_update(
                        session_id,
                        "tool_call",
                        "call_replay_read",
                        "completed",
                        "src/lib.rs",
                    ),
                );
                send(
                    &mut out,
                    update_steps_wire(
                        session_id,
                        "tool_call",
                        "call_replay_step_2",
                        "completed",
                        Some(json!({
                            "steps": [
                                {"status": "done", "title": "Inspect schema"},
                                {"status": "in_progress", "title": "Patch translator"}
                            ]
                        })),
                    ),
                );
                json!({})
            }
            "session/prompt" if script == SCRIPT_STREAM => {
                // 增量和收尾响应背靠背写出，两条路的先后竞争压到最紧。
                for chunk in STREAM_CHUNKS {
                    send(&mut out, update(session_id, "agent_message_chunk", chunk));
                }
                json!({"stopReason": "end_turn"})
            }
            "session/prompt" if script == SCRIPT_READ_IMAGE_LIVE => {
                let path = std::env::var(FAKE_IMAGE_ENV).unwrap_or_default();
                send(
                    &mut out,
                    read_tool_update(
                        session_id,
                        "tool_call",
                        "call-live-img",
                        "in_progress",
                        &path,
                    ),
                );
                send(
                    &mut out,
                    read_tool_update(
                        session_id,
                        "tool_call_update",
                        "call-live-img",
                        "completed",
                        &path,
                    ),
                );
                json!({"stopReason": "end_turn"})
            }
            "session/prompt" if script == SCRIPT_UPDATE_STEPS_LIVE => {
                send(
                    &mut out,
                    update_steps_wire(
                        session_id,
                        "tool_call",
                        "call_live_step_1",
                        "in_progress",
                        Some(json!({
                            "steps": [
                                {"status": "done", "title": "Step A"},
                                {"status": "in_progress", "title": "Step B"},
                                {"status": "pending", "title": "Step C"}
                            ]
                        })),
                    ),
                );
                send(
                    &mut out,
                    update_steps_wire(
                        session_id,
                        "tool_call_update",
                        "call_live_step_1",
                        "completed",
                        None,
                    ),
                );
                send(
                    &mut out,
                    read_tool_update(
                        session_id,
                        "tool_call",
                        "call_live_read",
                        "completed",
                        "Cargo.toml",
                    ),
                );
                json!({"stopReason": "end_turn"})
            }
            "session/prompt" if script == SCRIPT_COMPACT_SILENT => {
                send(
                    &mut out,
                    json!({
                        "jsonrpc": "2.0",
                        "method": "session/update",
                        "params": {
                            "sessionId": session_id,
                            "update": {
                                "sessionUpdate": "usage_update",
                                "used": 17409,
                                "size": 1048576
                            }
                        }
                    }),
                );
                json!({"stopReason": "end_turn"})
            }
            "session/prompt" if script == SCRIPT_COMPACT_WITH_REPLY => {
                send(
                    &mut out,
                    json!({
                        "jsonrpc": "2.0",
                        "method": "session/update",
                        "params": {
                            "sessionId": session_id,
                            "update": {
                                "sessionUpdate": "usage_update",
                                "used": 15898,
                                "size": 1048576
                            }
                        }
                    }),
                );
                send(&mut out, update(session_id, "agent_message_chunk", "OK"));
                json!({"stopReason": "end_turn"})
            }
            "session/prompt" if script == SCRIPT_COMPACT_UNADVERTISED => {
                send(
                    &mut out,
                    update(session_id, "agent_message_chunk", "普通文本"),
                );
                json!({"stopReason": "end_turn"})
            }
            _ => json!({}),
        };
        send(
            &mut out,
            json!({"jsonrpc": "2.0", "id": id, "result": result}),
        );
    }
}

fn send(out: &mut impl std::io::Write, message: Value) {
    let _ = writeln!(out, "{message}");
    let _ = out.flush();
}

fn update(session_id: &Value, kind: &str, text: &str) -> Value {
    json!({
        "jsonrpc": "2.0",
        "method": "session/update",
        "params": {
            "sessionId": session_id,
            "update": {"sessionUpdate": kind, "content": {"type": "text", "text": text}},
        },
    })
}

fn read_tool_update(
    session_id: &Value,
    session_update: &str,
    tool_call_id: &str,
    status: &str,
    path: &str,
) -> Value {
    json!({
        "jsonrpc": "2.0",
        "method": "session/update",
        "params": {
            "sessionId": session_id,
            "update": {
                "sessionUpdate": session_update,
                "toolCallId": tool_call_id,
                "name": "read_file",
                "status": status,
                "kind": "read",
                "title": format!("File {path}"),
                "locations": [{"path": path}],
                "rawInput": {"Path": path},
            },
        },
    })
}

fn update_steps_wire(
    session_id: &Value,
    session_update: &str,
    tool_call_id: &str,
    status: &str,
    raw_input: Option<Value>,
) -> Value {
    let mut update = serde_json::Map::new();
    update.insert("sessionUpdate".into(), json!(session_update));
    update.insert("toolCallId".into(), json!(tool_call_id));
    update.insert("name".into(), json!("update_steps"));
    update.insert("status".into(), json!(status));
    update.insert("kind".into(), json!("other"));
    update.insert("title".into(), json!("Run update_steps"));
    if let Some(input) = raw_input {
        update.insert("args".into(), input.clone());
        update.insert("rawInput".into(), input);
    }
    json!({
        "jsonrpc": "2.0",
        "method": "session/update",
        "params": {
            "sessionId": session_id,
            "update": update,
        },
    })
}

fn launch_fake_agent_with_env(
    script: &str,
    resume_session_id: Option<&str>,
    extra_env: BTreeMap<String, String>,
) -> ConversationHandle {
    let exe = std::env::current_exe().expect("拿不到测试程序路径");
    let mut env = extra_env;
    env.insert(FAKE_AGENT_ENV.to_string(), script.to_string());
    spawn_acp(
        ConversationLaunch {
            launch: ConversationLaunchSpec {
                // 启动命令按空白分词：测试程序路径里不能有空格。
                command: exe.to_string_lossy().into_owned(),
                env,
            },
            ephemeral_env: Default::default(),
            cwd: Some(std::env::temp_dir().to_string_lossy().into_owned()),
            sid: format!("acp-fake-{script}"),
            agent_token: String::new(),
            resume_session_id: resume_session_id.map(SessionId::new),
            fork_session_id: None,
            fork_cut: None,
            peer_handler: None,
            peer_mcp_command: None,
            peer_mcp_connected: None,
            disallowed_tools: Vec::new(),
        },
        None,
    )
}

fn launch_fake_agent(script: &str, resume_session_id: Option<&str>) -> ConversationHandle {
    launch_fake_agent_with_env(script, resume_session_id, BTreeMap::new())
}

fn event_name(event: &ConversationEvent) -> &'static str {
    match event {
        ConversationEvent::HistoryReplayStarted => "Started",
        ConversationEvent::HistoryReplayFinished => "Finished",
        ConversationEvent::UserChunk(_) => "User",
        ConversationEvent::AgentChunk { .. } => "Agent",
        ConversationEvent::Ready { .. } => "Ready",
        ConversationEvent::TurnEnded(_) => "TurnEnded",
        ConversationEvent::TurnFailed(_) => "TurnFailed",
        ConversationEvent::Fatal(_) => "Fatal",
        ConversationEvent::RestoreFailed(_) => "RestoreFailed",
        _ => "other",
    }
}

/// 收事件直到 `done` 命中或超时。`other` 不记，记下的是关心的事件名和正文增量。
fn collect_until(
    handle: &ConversationHandle,
    mut done: impl FnMut(&ConversationEvent) -> bool,
) -> (Vec<&'static str>, String) {
    let deadline = std::time::Instant::now() + std::time::Duration::from_secs(20);
    let mut seen = Vec::new();
    let mut agent_text = String::new();
    while std::time::Instant::now() < deadline {
        let next = smol::block_on(async {
            smol::future::race(async { handle.event_rx.recv().await.ok() }, async {
                smol::Timer::after(std::time::Duration::from_millis(200)).await;
                None
            })
            .await
        });
        let Some(event) = next else { continue };
        if let ConversationEvent::AgentChunk { text, .. } = &event {
            agent_text.push_str(text);
        }
        let name = event_name(&event);
        if name != "other" {
            seen.push(name);
        }
        if done(&event) {
            break;
        }
    }
    (seen, agent_text)
}

fn connection_settled(event: &ConversationEvent) -> bool {
    matches!(
        event,
        ConversationEvent::Ready { .. }
            | ConversationEvent::Fatal(_)
            | ConversationEvent::RestoreFailed(_)
    )
}

/// `session/load` 的端到端顺序。SDK 2.1 把响应前的重放放进会话自己的队列，要等
/// 驱动读出来才进事件通道；只看单测里的归约器测不出「收尾信号抢在重放正文前面」。
#[test]
fn replay_is_delivered_before_history_replay_finished() {
    let handle = launch_fake_agent(SCRIPT_REPLAY, Some("session-from-disk"));
    let (seen, _) = collect_until(&handle, connection_settled);
    let _ = handle.cmd_tx.send_blocking(ConversationCommand::Shutdown);

    let position = |name: &str| seen.iter().position(|seen| *seen == name);
    let finished = position("Finished").unwrap_or_else(|| panic!("没有收尾信号：{seen:?}"));
    let agent = position("Agent").unwrap_or_else(|| panic!("重放正文没送达：{seen:?}"));
    let user = position("User").unwrap_or_else(|| panic!("重放的用户消息没送达：{seen:?}"));
    assert!(
        position("Started").is_some_and(|started| started < user),
        "{seen:?}"
    );
    assert!(
        user < finished && agent < finished,
        "重放正文必须先于 HistoryReplayFinished，否则草稿以空正文提交、历史被当成实时消息：{seen:?}"
    );
}

/// prompt 的完成响应由我们自己的回调经 cmd 通道送回循环，流式更新走 SDK 的
/// update 队列——两条不同的路。回合结束若抢在正文前面到 UI，正文就会落在
/// 「已结束」的回合后面，或者干脆在回合结束后才到、被收尾截掉。
#[test]
fn streamed_text_arrives_before_the_turn_ends() {
    let handle = launch_fake_agent(SCRIPT_STREAM, None);
    let (seen, _) = collect_until(&handle, connection_settled);
    assert!(seen.contains(&"Ready"), "握手没成功：{seen:?}");

    handle
        .cmd_tx
        .send_blocking(ConversationCommand::Prompt {
            text: "你好".to_string(),
            images: Vec::new(),
        })
        .expect("发 prompt");
    let (seen, agent_text) = collect_until(&handle, |event| {
        event.ends_turn() || matches!(event, ConversationEvent::Fatal(_))
    });
    let _ = handle.cmd_tx.send_blocking(ConversationCommand::Shutdown);

    assert_eq!(
        seen.last(),
        Some(&"TurnEnded"),
        "这一轮应当成功收场：{seen:?}"
    );
    // 收到回合结束就停：晚到的增量不会被收进来，拼出来的正文就不完整。
    assert_eq!(
        agent_text,
        STREAM_CHUNKS.concat(),
        "正文必须全部排在回合结束之前：{seen:?}"
    );
}

fn collect_events_until(
    handle: &ConversationHandle,
    mut done: impl FnMut(&ConversationEvent) -> bool,
) -> Vec<ConversationEvent> {
    let deadline = std::time::Instant::now() + std::time::Duration::from_secs(20);
    let mut events = Vec::new();
    while std::time::Instant::now() < deadline {
        let next = smol::block_on(async {
            smol::future::race(async { handle.event_rx.recv().await.ok() }, async {
                smol::Timer::after(std::time::Duration::from_millis(200)).await;
                None
            })
            .await
        });
        let Some(event) = next else { continue };
        let finished = done(&event);
        events.push(event);
        if finished {
            break;
        }
    }
    events
}

const TINY_PNG: &[u8] = &[
    0x89, b'P', b'N', b'G', 0x0D, 0x0A, 0x1A, 0x0A, 0x00, 0x00, 0x00, 0x0D, b'I', b'H', b'D', b'R',
    0x00, 0x00, 0x00, 0x01, 0x00, 0x00, 0x00, 0x01, 0x08, 0x06, 0x00, 0x00, 0x00, 0x1F, 0x15, 0xC4,
    0x89, 0x00, 0x00, 0x00, 0x0A, b'I', b'D', b'A', b'T', 0x78, 0x9C, 0x63, 0x00, 0x01, 0x00, 0x00,
    0x05, 0x00, 0x01, 0x0D, 0x0A, 0x2D, 0xB4, 0x00, 0x00, 0x00, 0x00, b'I', b'E', b'N', b'D', 0xAE,
    0x42, 0x60, 0x82,
];

#[test]
fn live_image_read_without_content_is_hydrated_from_disk() {
    use base64::Engine as _;

    let dir = tempfile::tempdir().expect("创建临时目录");
    let img_path = dir.path().join("sim_play_check3.png");
    std::fs::write(&img_path, TINY_PNG).expect("写入测试图片");

    let handle = launch_fake_agent_with_env(
        SCRIPT_READ_IMAGE_LIVE,
        None,
        BTreeMap::from([(
            FAKE_IMAGE_ENV.to_string(),
            img_path.to_string_lossy().into_owned(),
        )]),
    );
    let mut state = crate::acp_session::AcpSessionState::default();
    for event in collect_events_until(&handle, connection_settled) {
        let _ = crate::acp_session::apply_event(&mut state, event);
    }
    handle
        .cmd_tx
        .send_blocking(ConversationCommand::Prompt {
            text: "看图".to_string(),
            images: Vec::new(),
        })
        .expect("发 prompt");
    for event in collect_events_until(&handle, |event| {
        event.ends_turn() || matches!(event, ConversationEvent::Fatal(_))
    }) {
        let _ = crate::acp_session::apply_event(&mut state, event);
    }
    let _ = handle.cmd_tx.send_blocking(ConversationCommand::Shutdown);

    let expected_b64 = base64::engine::general_purpose::STANDARD.encode(TINY_PNG);
    let has_image = state.entries().iter().any(|entry| {
        matches!(
            entry,
            crate::acp_chat::AcpEntry::ToolCall {
                kind: crate::acp_chat::ToolKind::Read,
                status: crate::acp_chat::ToolCallStatus::Completed,
                output,
                ..
            } if output.iter().any(|part| matches!(
                part,
                crate::acp_chat::ToolOutputPart::Image(img)
                    if img.mime == "image/png" && img.data_b64 == expected_b64
            ))
        )
    });
    assert!(
        has_image,
        "无 content 的实时图片 read 应按磁盘路径回填 ToolOutputPart::Image：{:?}",
        state.entries()
    );
}

#[test]
fn replayed_image_read_without_content_is_hydrated_from_disk() {
    use base64::Engine as _;

    let dir = tempfile::tempdir().expect("创建临时目录");
    let img_path = dir.path().join("sim_play_live.png");
    std::fs::write(&img_path, TINY_PNG).expect("写入测试图片");

    let handle = launch_fake_agent_with_env(
        SCRIPT_READ_IMAGE_REPLAY,
        Some("session-from-disk"),
        BTreeMap::from([(
            FAKE_IMAGE_ENV.to_string(),
            img_path.to_string_lossy().into_owned(),
        )]),
    );
    let mut state = crate::acp_session::AcpSessionState::default();
    for event in collect_events_until(&handle, connection_settled) {
        let _ = crate::acp_session::apply_event(&mut state, event);
    }
    let _ = handle.cmd_tx.send_blocking(ConversationCommand::Shutdown);

    let expected_b64 = base64::engine::general_purpose::STANDARD.encode(TINY_PNG);
    let has_image = state.entries().iter().any(|entry| {
        matches!(
            entry,
            crate::acp_chat::AcpEntry::ToolCall {
                kind: crate::acp_chat::ToolKind::Read,
                status: crate::acp_chat::ToolCallStatus::Completed,
                output,
                ..
            } if output.iter().any(|part| matches!(
                part,
                crate::acp_chat::ToolOutputPart::Image(img)
                    if img.mime == "image/png" && img.data_b64 == expected_b64
            ))
        )
    });
    assert!(
        has_image,
        "无 content 的历史重放图片 read 应按磁盘路径回填 ToolOutputPart::Image：{:?}",
        state.entries()
    );
}

/// `agy acp` 1.5.14 等 agent 会在 `LoadSessionResponse` 返回后继续推送剩余历史更新。
/// 连接层必须等这批异步重放流安静后再发 `HistoryReplayFinished` 和 `Ready`，
/// 否则守护会提前开启动闸并把新用户消息插到旧回合中间。
#[test]
fn post_load_async_replay_finishes_before_history_replay_finished() {
    let handle = launch_fake_agent(SCRIPT_ASYNC_REPLAY, Some("session-from-disk"));
    let events = collect_events_until(&handle, connection_settled);
    let _ = handle.cmd_tx.send_blocking(ConversationCommand::Shutdown);

    let mut state = crate::acp_session::AcpSessionState::default();
    let mut seen = Vec::new();
    for event in events {
        let name = event_name(&event);
        if name != "other" {
            seen.push(name);
        }
        let _ = crate::acp_session::apply_event(&mut state, event);
    }

    let position = |name: &str| seen.iter().position(|entry| *entry == name);
    let finished = position("Finished").unwrap_or_else(|| panic!("没有收尾信号：{seen:?}"));
    let ready = position("Ready").unwrap_or_else(|| panic!("没有 Ready：{seen:?}"));
    let last_agent = seen
        .iter()
        .rposition(|entry| *entry == "Agent")
        .unwrap_or_else(|| panic!("响应后的重放正文没送达：{seen:?}"));
    assert!(
        last_agent < finished && finished < ready,
        "响应后异步到达的重放正文也必须全部先于 HistoryReplayFinished 和 Ready：{seen:?}"
    );
    assert_eq!(
        state.entries().len(),
        2,
        "重放完成后应完整包含旧问旧答：{:?}",
        state.entries()
    );
    assert!(
        matches!(
            &state.entries()[1],
            crate::acp_chat::AcpEntry::Assistant { text, thought: false }
                if text == "早先的回答前半早先的回答后半"
        ),
        "响应后的两段历史正文应完整合进旧回答：{:?}",
        state.entries()
    );
}

/// `session/set_config_option` 响应回来时，线序上更早到达的 `session/update` 必须先于
/// `ConfigOptions` 进事件通道，否则守护看到配置确认后开闸发新消息，会把迟到正文挤到新消息后面。
#[test]
fn updates_arriving_before_set_config_response_precede_config_options() {
    let handle = launch_fake_agent(SCRIPT_CONFIG_ORDER, None);
    let (seen, _) = collect_until(&handle, connection_settled);
    assert!(seen.contains(&"Ready"), "握手没成功：{seen:?}");

    handle
        .cmd_tx
        .send_blocking(ConversationCommand::SetConfigOption {
            config_id: "mode".to_string(),
            value: ConfigValue::Select("auto".to_string()),
        })
        .expect("发 SetConfigOption");
    let events = collect_events_until(&handle, |event| {
        matches!(
            event,
            ConversationEvent::ConfigOptions(_) | ConversationEvent::Fatal(_)
        )
    });
    let _ = handle.cmd_tx.send_blocking(ConversationCommand::Shutdown);

    let agent_pos = events.iter().position(|event| {
        matches!(
            event,
            ConversationEvent::AgentChunk { text, thought: false, .. }
                if text == "配置确认前的正文"
        )
    });
    let config_pos = events
        .iter()
        .position(|event| matches!(event, ConversationEvent::ConfigOptions(_)));
    assert!(
        matches!((agent_pos, config_pos), (Some(a), Some(c)) if a < c),
        "配置响应前到达的更新必须先于 ConfigOptions 送达：agent={agent_pos:?} config={config_pos:?}"
    );
}

#[test]
fn agy_live_update_steps_becomes_plan_and_regular_tools_pass_through() {
    use smelt_model::acp_session::PlanEntryStatusView;

    let handle = launch_fake_agent(SCRIPT_UPDATE_STEPS_LIVE, None);
    let mut state = crate::acp_session::AcpSessionState::default();
    for event in collect_events_until(&handle, connection_settled) {
        let _ = crate::acp_session::apply_event(&mut state, event);
    }
    handle
        .cmd_tx
        .send_blocking(ConversationCommand::Prompt {
            text: "执行步骤".to_string(),
            images: Vec::new(),
        })
        .expect("发 prompt");
    let turn_events = collect_events_until(&handle, |event| {
        event.ends_turn() || matches!(event, ConversationEvent::Fatal(_))
    });
    let _ = handle.cmd_tx.send_blocking(ConversationCommand::Shutdown);

    let event_tags: Vec<&str> = turn_events
        .iter()
        .map(|event| match event {
            ConversationEvent::Plan(_) => "Plan",
            ConversationEvent::ToolCall(_) => "ToolCall",
            ConversationEvent::ToolCallUpdate(_) => "ToolCallUpdate",
            other => event_name(other),
        })
        .collect();
    assert!(
        turn_events
            .iter()
            .any(|event| matches!(event, ConversationEvent::Plan(_))),
        "实时 update_steps 必须产出 ConversationEvent::Plan：{event_tags:?}"
    );
    assert!(
        !turn_events.iter().any(|event| matches!(
            event,
            ConversationEvent::ToolCall(tc) if tc.title == "Run update_steps"
        ) || matches!(
            event,
            ConversationEvent::ToolCallUpdate(u) if u.tool_call_id.to_string() == "call_live_step_1"
        )),
        "update_steps 的工具调用与后续更新不应透传成普通 ToolCall：{event_tags:?}"
    );
    for event in turn_events {
        let _ = crate::acp_session::apply_event(&mut state, event);
    }

    let plan = state.plan.as_ref().expect("会话状态里应有 plan");
    let summary: Vec<(&str, PlanEntryStatusView)> = plan
        .entries
        .iter()
        .map(|entry| (entry.content.as_str(), entry.status))
        .collect();
    assert_eq!(
        summary,
        vec![
            ("Step A", PlanEntryStatusView::Completed),
            ("Step B", PlanEntryStatusView::InProgress),
            ("Step C", PlanEntryStatusView::Pending),
        ]
    );
    assert!(
        state.entries().iter().any(|entry| matches!(
            entry,
            crate::acp_chat::AcpEntry::ToolCall {
                kind: crate::acp_chat::ToolKind::Read,
                title,
                ..
            } if title == "File Cargo.toml"
        )),
        "普通工具调用必须正常保留：{:?}",
        state.entries()
    );
    assert!(
        !state.entries().iter().any(|entry| matches!(
            entry,
            crate::acp_chat::AcpEntry::ToolCall { title, .. }
                if title == "Run update_steps" || title.is_empty()
        )),
        "正文中不应出现 update_steps 或空标题残影：{:?}",
        state.entries()
    );
}

#[test]
fn agy_replayed_update_steps_restores_latest_plan_without_tool_cards() {
    use smelt_model::acp_session::PlanEntryStatusView;

    let handle = launch_fake_agent(SCRIPT_UPDATE_STEPS_REPLAY, Some("session-from-disk"));
    let mut state = crate::acp_session::AcpSessionState::default();
    let replay_events = collect_events_until(&handle, connection_settled);
    let _ = handle.cmd_tx.send_blocking(ConversationCommand::Shutdown);

    assert!(
        !replay_events.iter().any(|event| matches!(
            event,
            ConversationEvent::ToolCall(tc) if tc.title == "Run update_steps"
        )),
        "重放的 update_steps 不应透传成 ToolCall"
    );
    for event in replay_events {
        let _ = crate::acp_session::apply_event(&mut state, event);
    }

    let plan = state.plan.as_ref().expect("重放后应恢复最新 plan");
    let summary: Vec<(&str, PlanEntryStatusView)> = plan
        .entries
        .iter()
        .map(|entry| (entry.content.as_str(), entry.status))
        .collect();
    assert_eq!(
        summary,
        vec![
            ("Inspect schema", PlanEntryStatusView::Completed),
            ("Patch translator", PlanEntryStatusView::InProgress),
        ]
    );
    assert!(
        state.entries().iter().any(|entry| matches!(
            entry,
            crate::acp_chat::AcpEntry::ToolCall {
                kind: crate::acp_chat::ToolKind::Read,
                title,
                ..
            } if title == "File src/lib.rs"
        )),
        "重放的普通工具调用应保留：{:?}",
        state.entries()
    );
    assert!(
        !state.entries().iter().any(|entry| matches!(
            entry,
            crate::acp_chat::AcpEntry::ToolCall { title, .. }
                if title == "Run update_steps"
        )),
        "重放正文中不应出现 Run update_steps 工具卡片：{:?}",
        state.entries()
    );
}

#[test]
fn agy_slash_compact_emits_compaction_running_then_clears_on_silent_end_turn() {
    let handle = launch_fake_agent(SCRIPT_COMPACT_SILENT, None);
    let mut state = crate::acp_session::AcpSessionState::default();
    for event in collect_events_until(&handle, |event| {
        matches!(
            event,
            ConversationEvent::AvailableCommands(_)
                | ConversationEvent::Fatal(_)
                | ConversationEvent::RestoreFailed(_)
        )
    }) {
        let _ = crate::acp_session::apply_event(&mut state, event);
    }

    handle
        .cmd_tx
        .send_blocking(ConversationCommand::Prompt {
            text: "/compact".to_string(),
            images: Vec::new(),
        })
        .expect("发 /compact");
    let turn_events = collect_events_until(&handle, |event| {
        event.ends_turn() || matches!(event, ConversationEvent::Fatal(_))
    });
    let _ = handle.cmd_tx.send_blocking(ConversationCommand::Shutdown);

    let tags: Vec<&str> = turn_events
        .iter()
        .map(|event| match event {
            ConversationEvent::Compaction { running: true, .. } => "CompactionStart",
            ConversationEvent::Compaction { running: false, .. } => "CompactionEnd",
            ConversationEvent::Usage { .. } => "Usage",
            other => event_name(other),
        })
        .collect();
    assert_eq!(
        tags,
        vec!["CompactionStart", "Usage", "CompactionEnd", "TurnEnded"]
    );

    let mut compacting_seen = false;
    for event in turn_events {
        let _ = crate::acp_session::apply_event(&mut state, event);
        if state.compacting {
            compacting_seen = true;
        }
    }
    assert!(compacting_seen, "压缩过程应置位 state.compacting");
    assert!(
        !state.compacting,
        "静默 TurnEnded 后必须清掉 state.compacting"
    );
    assert_eq!(state.usage, Some((17409, 1048576)));
}

#[test]
fn agy_slash_compact_clears_compacting_when_assistant_output_arrives() {
    let handle = launch_fake_agent(SCRIPT_COMPACT_WITH_REPLY, None);
    let _ = collect_events_until(&handle, |event| {
        matches!(
            event,
            ConversationEvent::AvailableCommands(_)
                | ConversationEvent::Fatal(_)
                | ConversationEvent::RestoreFailed(_)
        )
    });

    handle
        .cmd_tx
        .send_blocking(ConversationCommand::Prompt {
            text: "/compact keep summary".to_string(),
            images: Vec::new(),
        })
        .expect("发 /compact 带参数");
    let turn_events = collect_events_until(&handle, |event| {
        event.ends_turn() || matches!(event, ConversationEvent::Fatal(_))
    });
    let _ = handle.cmd_tx.send_blocking(ConversationCommand::Shutdown);

    let tags: Vec<&str> = turn_events
        .iter()
        .map(|event| match event {
            ConversationEvent::Compaction { running: true, .. } => "CompactionStart",
            ConversationEvent::Compaction { running: false, .. } => "CompactionEnd",
            ConversationEvent::Usage { .. } => "Usage",
            other => event_name(other),
        })
        .collect();
    assert_eq!(
        tags,
        vec![
            "CompactionStart",
            "Usage",
            "CompactionEnd",
            "Agent",
            "TurnEnded"
        ]
    );
}

#[test]
fn unadvertised_slash_compact_does_not_emit_compaction_events() {
    let handle = launch_fake_agent(SCRIPT_COMPACT_UNADVERTISED, None);
    let _ = collect_events_until(&handle, connection_settled);

    handle
        .cmd_tx
        .send_blocking(ConversationCommand::Prompt {
            text: "/compact".to_string(),
            images: Vec::new(),
        })
        .expect("发未声明的 /compact");
    let turn_events = collect_events_until(&handle, |event| {
        event.ends_turn() || matches!(event, ConversationEvent::Fatal(_))
    });
    let _ = handle.cmd_tx.send_blocking(ConversationCommand::Shutdown);

    assert!(
        !turn_events
            .iter()
            .any(|event| matches!(event, ConversationEvent::Compaction { .. })),
        "未在 available_commands 声明 compact 时不应发 Compaction 事件"
    );
}
