//! 群组运行时的测试：路由规则单测，加上经发件队列投给假的非 Pi 智能体的端到端流程。

use std::sync::{Arc, Mutex, OnceLock};
use std::time::{Duration, Instant};

use smelt_core::acp_conn::ConversationCommand;
use smelt_core::agent_group::{
    GROUP_HOP_LIMIT, GroupCreateParams, GroupMemberAddParams, GroupMemberSource,
    GroupMentionParams, GroupMentionStatus, GroupPostParams, GroupUpdateParams,
};
use smelt_core::agent_kind::{ApprovalPosture, ConversationAgentKind};
use smelt_store::{AgentGroupMemberRecord, Store};

use super::routing::route;
use super::*;
use crate::{AcpSessions, AcpSlot};

pub(super) fn shared_store() -> Store {
    static STORE: OnceLock<Store> = OnceLock::new();
    STORE
        .get_or_init(|| {
            let dir = std::env::temp_dir().join(format!(
                "smelt-group-runtime-{}",
                uuid::Uuid::new_v4().simple()
            ));
            std::fs::create_dir_all(&dir).unwrap();
            Store::open_or_create(dir.join(smelt_store::DATABASE_FILE_NAME)).unwrap()
        })
        .clone()
}

fn new_group(title: &str) -> String {
    group_create(
        GroupCreateParams {
            title: title.into(),
            description: "把接口定下来".into(),
            project_root: None,
        },
        &crate::new_event_hub(),
    )
    .unwrap()
    .id
}

/// 直接写库加成员（不经 `group.member.add`，那条要建会话）。
fn add_member(group_id: &str, alias: &str, session_id: &str, coordinator: bool) -> String {
    let id = format!("gm-{}", uuid::Uuid::new_v4().simple());
    shared_store()
        .insert_agent_group_member(&AgentGroupMemberRecord {
            id: id.clone(),
            group_id: group_id.into(),
            alias: alias.into(),
            session_id: session_id.into(),
            owned: false,
            coordinator,
            role: format!("{alias} 的分工"),
            delivered_seq: 0,
            removed_at_ms: None,
            created_at_ms: now_ms(),
        })
        .unwrap();
    id
}

fn statuses(message: &GroupMessage) -> Vec<(String, GroupMentionStatus)> {
    message
        .mentions
        .iter()
        .map(|mention| (mention.alias.clone(), mention.status))
        .collect()
}

#[test]
fn users_wake_mentions_or_the_coordinator() {
    let store = shared_store();
    let group = new_group("路由");
    add_member(&group, "lead", "acp-r-lead", true);
    add_member(&group, "coder", "acp-r-coder", false);
    let members = store.agent_group_members(&group, false).unwrap();
    let aliases = |mentions: Vec<smelt_store::NewAgentGroupMention>| {
        mentions
            .iter()
            .map(|mention| {
                let member = members.iter().find(|m| m.id == mention.member_id).unwrap();
                (member.alias.clone(), mention.status.clone())
            })
            .collect::<Vec<_>>()
    };
    let full = |_: &str| ApprovalPosture::FullAccess;

    let direct = route(&store, &group, &members, None, "@coder 开工", full).unwrap();
    assert_eq!(aliases(direct), vec![("coder".into(), "queued".into())]);
    let nobody = route(&store, &group, &members, None, "大家好", full).unwrap();
    assert_eq!(aliases(nobody), vec![("lead".into(), "queued".into())]);
    let all = route(&store, &group, &members, None, "@all @coder", full).unwrap();
    assert_eq!(
        aliases(all),
        vec![
            ("lead".into(), "queued".into()),
            ("coder".into(), "queued".into())
        ]
    );
    // 代码块里的、不在群里的别名不算。
    let code = route(&store, &group, &members, None, "`@coder` @ghost", full).unwrap();
    assert_eq!(aliases(code), vec![("lead".into(), "queued".into())]);
}

#[test]
fn members_wake_by_mention_only_within_permission_and_hop_limit() {
    let store = shared_store();
    let group = new_group("权限");
    add_member(&group, "lead", "acp-p-lead", true);
    add_member(&group, "coder", "acp-p-coder", false);
    let members = store.agent_group_members(&group, false).unwrap();
    let lead = members.iter().find(|m| m.alias == "lead").unwrap();
    let posture = |session: &str| {
        if session == "acp-p-lead" {
            ApprovalPosture::RequiresApproval
        } else {
            ApprovalPosture::FullAccess
        }
    };
    // 智能体没 @ 谁不叫醒协调者，@ 自己不算。
    assert!(
        route(
            &store,
            &group,
            &members,
            Some(lead),
            "做完了 @lead",
            posture
        )
        .unwrap()
        .is_empty()
    );
    // 逐次审批的成员叫醒全权限的：等用户批准。
    let escalation = route(&store, &group, &members, Some(lead), "@coder 写", posture).unwrap();
    assert_eq!(escalation[0].status, "pending_approval");

    // 用户说话之后智能体互相唤醒到上限就跳过，用户再说话重新数。
    let coder = members.iter().find(|m| m.alias == "coder").unwrap();
    for round in 0..GROUP_HOP_LIMIT {
        let (sender, target) = if round % 2 == 0 {
            (coder, "@lead")
        } else {
            (lead, "@coder")
        };
        let mentions = route(&store, &group, &members, Some(sender), target, |_| {
            ApprovalPosture::FullAccess
        })
        .unwrap();
        assert_eq!(mentions[0].status, "queued", "round {round}");
        store
            .append_agent_group_message(
                &smelt_store::NewAgentGroupMessage {
                    id: format!("{group}-hop-{round}"),
                    group_id: group.clone(),
                    sender_member_id: Some(sender.id.clone()),
                    content: target.into(),
                    created_at_ms: now_ms(),
                },
                &mentions,
            )
            .unwrap();
    }
    let over = route(&store, &group, &members, Some(coder), "@lead", |_| {
        ApprovalPosture::FullAccess
    })
    .unwrap();
    assert_eq!(over[0].status, "skipped");
    assert_eq!(over[0].reason.as_deref(), Some("hop_limit"));
    store
        .append_agent_group_message(
            &smelt_store::NewAgentGroupMessage {
                id: format!("{group}-user"),
                group_id: group.clone(),
                sender_member_id: None,
                content: "继续".into(),
                created_at_ms: now_ms(),
            },
            &[],
        )
        .unwrap();
    let reset = route(&store, &group, &members, Some(coder), "@lead", |_| {
        ApprovalPosture::FullAccess
    })
    .unwrap();
    assert_eq!(reset[0].status, "queued");
}

/// 一个假的非 Pi 智能体：空闲时收到的 Prompt 从返回的通道里取。
fn live_agent(
    acp_sessions: &AcpSessions,
    id: &str,
    mode: &str,
) -> (
    Arc<AcpSlot<crate::acp_host::AcpSession>>,
    smol::channel::Receiver<ConversationCommand>,
) {
    let slot = acp_sessions.reserve_with(id, || {
        crate::acp_host::make_acp_session(id, Some("/work".into()), None, None)
    });
    *slot.0.value.launch_spec.lock() = Some(ConversationAgentKind::Codex.default_launch());
    slot.0.value.reduced.lock().config_options = vec![smelt_core::acp_conn::SessionConfigState {
        config_id: "mode".into(),
        name: "Mode".into(),
        description: None,
        current_name: mode.into(),
        options: vec![(mode.into(), mode.into())],
        is_thought_level: false,
        boolean: None,
        smelt: None,
    }];
    slot.0.value.reduced.lock().phase = smelt_core::daemon_state::DaemonPhase::Idle;
    slot.0
        .value
        .peer_mcp_connected
        .store(true, std::sync::atomic::Ordering::SeqCst);
    let (cmd_tx, cmd_rx) = smol::channel::unbounded();
    let (_event_tx, event_rx) = smol::channel::unbounded();
    *slot.0.value.handle.lock() = Some(smelt_core::acp_conn::ConversationHandle {
        cmd_tx,
        event_rx,
        stdio: Arc::new(Mutex::new(None)),
        in_flight_rpc: Arc::new(std::sync::atomic::AtomicUsize::new(0)),
        shutdown_requested: Arc::new(std::sync::atomic::AtomicBool::new(false)),
        supports_mid_turn_input: false,
        supports_compaction: false,
        supports_native_queue: false,
        supports_rewind: false,
    });
    (slot.0, cmd_rx)
}

fn wait_until(what: &str, mut done: impl FnMut() -> bool) {
    let deadline = Instant::now() + Duration::from_secs(5);
    while !done() {
        assert!(Instant::now() < deadline, "timed out waiting for {what}");
        std::thread::sleep(Duration::from_millis(10));
    }
}

/// 等它收到下一个 Prompt，再像运行时那样拿它的来信收件箱对一遍账（测试里没有 `SERVER`，
/// 投递驱动不会自己去对）。
fn next_prompt(
    agent: &crate::acp_host::AcpSession,
    rx: &smol::channel::Receiver<ConversationCommand>,
    acp: &AcpSessions,
    hub: &EventHubHandle,
) -> String {
    let mut text = None;
    wait_until("a prompt", || match rx.try_recv() {
        Ok(ConversationCommand::Prompt { text: sent, .. }) => {
            text = Some(sent);
            true
        }
        _ => false,
    });
    let id = agent.state.lock().id.clone();
    let generation = agent
        .connection_generation
        .load(std::sync::atomic::Ordering::SeqCst);
    let inbox = agent.reduced.lock().peer_inbox.clone();
    crate::peer_messages::observe_inbox(&id, generation, &inbox, acp, hub);
    text.unwrap()
}

fn mention_status(group: &str, seq: i64, alias: &str) -> GroupMentionStatus {
    let messages = shared_store()
        .agent_group_messages(group, None, 100)
        .unwrap();
    let record = messages.into_iter().find(|m| m.seq == seq).unwrap();
    let view = message_views(&shared_store(), group, vec![record])
        .unwrap()
        .remove(0);
    view.mentions
        .into_iter()
        .find(|mention| mention.alias == alias)
        .unwrap()
        .status
}

fn user_post(group: &str, content: &str, acp: &AcpSessions, hub: &EventHubHandle) -> GroupMessage {
    group_post(
        GroupPostParams {
            group_id: group.into(),
            content: content.into(),
        },
        acp,
        hub,
    )
    .unwrap()
}

/// 成员忙时只有一封唤醒在路上，后来的 `@` 等它送到再合成下一封。
#[test]
fn a_busy_member_gets_one_wake_at_a_time_covering_everything_since() {
    let acp = crate::acp_host::new_test_acp_sessions();
    let hub = crate::new_event_hub();
    let group = new_group("合并唤醒");
    let coder_session = format!("acp-{}", uuid::Uuid::new_v4().simple());
    let (coder_slot, rx) = live_agent(&acp, &coder_session, "agent-full-access");
    let coder = &coder_slot.value;
    let coder_id = add_member(&group, "coder", &coder_session, false);

    user_post(&group, "@coder 先写 schema", &acp, &hub);
    let first = next_prompt(coder, &rx, &acp, &hub);
    assert!(
        first.contains(&format!("id=\"pm-grp-{coder_id}-0\"")),
        "{first}"
    );
    assert!(first.contains("<message seq=\"1\" from=\"user\">\n@coder 先写 schema"));
    assert!(first.contains("group_post（group_id"), "{first}");
    wait_until("first wake settled", || {
        mention_status(&group, 1, "coder") == GroupMentionStatus::Delivered
    });

    // 它在忙：第二封进它的队列，第三条 @ 不再另投。
    coder
        .prompt_in_flight
        .store(true, std::sync::atomic::Ordering::SeqCst);
    coder.reduced.lock().phase = smelt_core::daemon_state::DaemonPhase::Thinking;
    user_post(&group, "@coder 再加个索引", &acp, &hub);
    wait_until("second wake queued", || {
        coder.pending_prompts.lock().len() == 1
    });
    user_post(&group, "@coder 顺便写测试", &acp, &hub);
    std::thread::sleep(Duration::from_millis(100));
    assert_eq!(coder.pending_prompts.lock().len(), 1);
    assert_eq!(
        mention_status(&group, 3, "coder"),
        GroupMentionStatus::Queued
    );

    // 回合结束放闸：第二封送到，覆盖到 #2；#3 合成第三封排进队列。
    coder
        .prompt_in_flight
        .store(false, std::sync::atomic::Ordering::SeqCst);
    coder.reduced.lock().phase = smelt_core::daemon_state::DaemonPhase::Idle;
    {
        let _guard = coder.turn_completion.lock();
        crate::acp_host::flush_pending_acp_prompt_locked(coder, &hub);
    }
    let second = next_prompt(coder, &rx, &acp, &hub);
    assert!(
        second.contains(&format!("id=\"pm-grp-{coder_id}-1\"")),
        "{second}"
    );
    assert!(second.contains("<message seq=\"2\""), "{second}");
    assert!(
        !second.contains("<message seq=\"1\""),
        "送过的不再列：{second}"
    );
    assert_eq!(
        mention_status(&group, 2, "coder"),
        GroupMentionStatus::Delivered
    );
    wait_until("third wake queued", || {
        coder.pending_prompts.lock().len() == 1
    });
    assert_eq!(
        shared_store()
            .agent_group_member(&coder_id)
            .unwrap()
            .unwrap()
            .delivered_seq,
        2
    );
}

/// 逐次审批的成员叫醒全权限的成员：用户批准后才投，拒绝的不投。智能体经工具发言，
/// 同一次调用重放只记一条；不是成员的会话发不了。
#[test]
fn escalations_wait_for_the_user_and_tool_posts_are_idempotent() {
    let acp = crate::acp_host::new_test_acp_sessions();
    let hub = crate::new_event_hub();
    let group = new_group("审批");
    let lead_session = format!("acp-{}", uuid::Uuid::new_v4().simple());
    let coder_session = format!("acp-{}", uuid::Uuid::new_v4().simple());
    let (_lead, _lead_rx) = live_agent(&acp, &lead_session, "read-only");
    let (coder, coder_rx) = live_agent(&acp, &coder_session, "agent-full-access");
    add_member(&group, "lead", &lead_session, true);
    let coder_id = add_member(&group, "coder", &coder_session, false);

    let body =
        serde_json::json!({"group_id": group, "text": "@coder 实现它", "toolCallId": "call-1"});
    let reply = answer_tool(
        crate::peer_tools::GROUP_POST,
        &lead_session,
        &body,
        &acp,
        &hub,
    );
    assert_eq!(reply["ok"], true, "{reply}");
    assert_eq!(reply["mentions"][0]["status"], "pending_approval");
    assert!(reply["text"].as_str().unwrap().contains("要等用户批准"));
    let again = answer_tool(
        crate::peer_tools::GROUP_POST,
        &lead_session,
        &body,
        &acp,
        &hub,
    );
    assert_eq!(again["seq"], reply["seq"], "同一次调用重放落到同一条");
    assert_eq!(
        shared_store()
            .agent_group_messages(&group, None, 10)
            .unwrap()
            .len(),
        1
    );
    std::thread::sleep(Duration::from_millis(100));
    assert!(coder_rx.try_recv().is_err(), "批准之前不投");

    let outsider = answer_tool(
        crate::peer_tools::GROUP_POST,
        "acp-stranger",
        &body,
        &acp,
        &hub,
    );
    assert_eq!(outsider["ok"], false);

    let message = shared_store()
        .agent_group_messages(&group, None, 1)
        .unwrap()
        .remove(0);
    let approved = group_mention_decide(
        GroupMentionParams {
            group_id: group.clone(),
            message_id: message.id.clone(),
            member_id: coder_id.clone(),
        },
        true,
        &acp,
        &hub,
    )
    .unwrap();
    assert_ne!(
        statuses(&approved)[0].1,
        GroupMentionStatus::PendingApproval
    );
    let prompt = next_prompt(&coder.value, &coder_rx, &acp, &hub);
    assert!(prompt.contains("from=\"@lead\""), "{prompt}");
    wait_until("approved wake settled", || {
        mention_status(&group, 1, "coder") == GroupMentionStatus::Delivered
    });

    let read = answer_tool(
        crate::peer_tools::GROUP_READ,
        &coder_session,
        &serde_json::json!({"group_id": group}),
        &acp,
        &hub,
    );
    assert_eq!(read["ok"], true, "{read}");
    assert!(
        read["text"].as_str().unwrap().contains("- @coder"),
        "{read}"
    );
    assert!(
        read["text"].as_str().unwrap().contains("#1 @lead："),
        "{read}"
    );
}

/// 暂停的群不投，`@` 留在排队里；恢复后接着投。
#[test]
fn paused_groups_hold_mentions_until_resumed() {
    let acp = crate::acp_host::new_test_acp_sessions();
    let hub = crate::new_event_hub();
    let group = new_group("暂停");
    let coder_session = format!("acp-{}", uuid::Uuid::new_v4().simple());
    let (coder, rx) = live_agent(&acp, &coder_session, "agent-full-access");
    add_member(&group, "coder", &coder_session, false);
    let pause = |paused| GroupUpdateParams {
        group_id: group.clone(),
        paused: Some(paused),
        ..Default::default()
    };

    assert!(group_update(pause(true), &acp, &hub).unwrap().paused);
    user_post(&group, "@coder 等等再做", &acp, &hub);
    std::thread::sleep(Duration::from_millis(100));
    assert!(rx.try_recv().is_err());
    assert_eq!(
        mention_status(&group, 1, "coder"),
        GroupMentionStatus::Queued
    );

    assert!(!group_update(pause(false), &acp, &hub).unwrap().paused);
    assert!(next_prompt(&coder.value, &rx, &acp, &hub).contains("等等再做"));
}

#[test]
fn members_can_be_added_from_existing_conversations_only() {
    let acp = crate::acp_host::new_test_acp_sessions();
    let hub = crate::new_event_hub();
    let group = new_group("成员");
    let session = format!("acp-{}", uuid::Uuid::new_v4().simple());
    let _agent = live_agent(&acp, &session, "agent-full-access");
    let sessions = crate::new_sessions();
    let automations = crate::new_automation_store();
    let directory = crate::WorkspaceDirectoryReader::unavailable();
    let host = SessionHost {
        sessions: &sessions,
        acp_sessions: &acp,
        workspace_directory: &directory,
        automations: &automations,
        subscribers: &hub,
    };
    let add = |alias: &str, session_id: &str| {
        group_member_add(
            GroupMemberAddParams {
                group_id: group.clone(),
                alias: alias.into(),
                role: String::new(),
                coordinator: true,
                source: GroupMemberSource::Existing {
                    session_id: session_id.into(),
                },
            },
            &host,
        )
    };
    let member = add("@Reviewer", &session).unwrap();
    assert_eq!(member.alias, "reviewer");
    assert!(!member.owned);
    assert!(member.coordinator);
    assert_eq!(
        add("reviewer", "acp-x").unwrap_err().code,
        ControlErrorCode::Conflict
    );
    assert_eq!(
        add("other", &session).unwrap_err().code,
        ControlErrorCode::Conflict
    );
    assert_eq!(
        add("ghost", "acp-missing").unwrap_err().code,
        ControlErrorCode::NotFound
    );
    assert_eq!(
        add("all", &session).unwrap_err().code,
        ControlErrorCode::InvalidParams
    );
}
