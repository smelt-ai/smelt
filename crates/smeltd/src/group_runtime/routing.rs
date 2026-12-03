//! 发言、`@` 路由、唤醒和结算，以及智能体用的 `group_post` / `group_read`。

use smelt_core::acp_session::{PeerDelivery, PeerMessageKind};
use smelt_core::agent_group::{
    GROUP_HOP_LIMIT, GroupMentionStatus, GroupMessage, PENDING_REASON_PERMISSION,
    SKIP_REASON_HOP_LIMIT, WakeMessage, WakeRosterEntry, extract_mentions, format_group_wake,
    group_source_id, group_wake_id,
};
use smelt_core::agent_kind::ApprovalPosture;
use smelt_runtime_client::protocol::control::{ControlError, ControlErrorCode};
use smelt_store::{
    AgentGroupMemberRecord, AgentGroupRecord, NewAgentGroupMention, NewAgentGroupMessage, Store,
    StoreError,
};

use super::{
    InFlight, agent_labels, in_flight, invalid, message_views, now_ms, publish_changed,
    publish_message_ids, publish_messages, store, store_error,
};
use crate::{AcpSessions, EventHubHandle};

/// 一条群消息最多这么多字，和跨对话消息一样。
pub(super) const CONTENT_LIMIT_CHARS: usize = 32 * 1024;
/// 一封唤醒最多列这么多条新消息，更早的让成员自己读。
const WAKE_MESSAGES: usize = 30;
const READ_DEFAULT: usize = 20;
const READ_MAX: usize = 50;

pub(super) fn checked_content(content: &str) -> Result<String, ControlError> {
    let content = content.trim();
    if content.is_empty() {
        return Err(invalid("The message is empty"));
    }
    if content.chars().count() > CONTENT_LIMIT_CHARS {
        return Err(invalid(format!(
            "The message is too long (max {CONTENT_LIMIT_CHARS} characters)"
        )));
    }
    Ok(content.to_string())
}

/// 这条消息叫醒谁、每个 `@` 怎么处理。
///
/// - `@all` 是除发言人外的全部成员；用户没 `@` 任何人时交给协调者（有的话）。
/// - 用户的 `@` 都排队。
/// - 智能体的 `@`：用户上次说话之后已经互相唤醒 [`GROUP_HOP_LIMIT`] 次就跳过；发言人要逐次
///   审批、对方权限更高或还不知道时等用户批准；其余排队。
pub(super) fn route(
    store: &Store,
    group_id: &str,
    members: &[AgentGroupMemberRecord],
    sender: Option<&AgentGroupMemberRecord>,
    content: &str,
    posture_of: impl Fn(&str) -> ApprovalPosture,
) -> Result<Vec<NewAgentGroupMention>, StoreError> {
    let candidates: Vec<&AgentGroupMemberRecord> = members
        .iter()
        .filter(|member| {
            member.removed_at_ms.is_none() && sender.is_none_or(|sender| sender.id != member.id)
        })
        .collect();
    let mut targets: Vec<&AgentGroupMemberRecord> = Vec::new();
    for token in extract_mentions(content) {
        let matched: Vec<&AgentGroupMemberRecord> = if token == "all" {
            candidates.clone()
        } else {
            candidates
                .iter()
                .copied()
                .filter(|member| member.alias == token)
                .collect()
        };
        for member in matched {
            if !targets.iter().any(|target| target.id == member.id) {
                targets.push(member);
            }
        }
    }
    let Some(sender) = sender else {
        if targets.is_empty()
            && let Some(coordinator) = candidates.iter().find(|member| member.coordinator)
        {
            targets.push(coordinator);
        }
        return Ok(targets
            .into_iter()
            .map(|member| mention(member, GroupMentionStatus::Queued, None))
            .collect());
    };
    if targets.is_empty() {
        return Ok(Vec::new());
    }
    let sender_posture = posture_of(&sender.session_id);
    let mut hops = store.agent_group_hops_since_user(group_id)?;
    Ok(targets
        .into_iter()
        .map(|member| {
            if hops >= GROUP_HOP_LIMIT {
                return mention(
                    member,
                    GroupMentionStatus::Skipped,
                    Some(SKIP_REASON_HOP_LIMIT),
                );
            }
            hops += 1;
            if sender_posture.allows_message_to(posture_of(&member.session_id)) {
                mention(member, GroupMentionStatus::Queued, None)
            } else {
                mention(
                    member,
                    GroupMentionStatus::PendingApproval,
                    Some(PENDING_REASON_PERMISSION),
                )
            }
        })
        .collect())
}

fn mention(
    member: &AgentGroupMemberRecord,
    status: GroupMentionStatus,
    reason: Option<&str>,
) -> NewAgentGroupMention {
    NewAgentGroupMention {
        member_id: member.id.clone(),
        status: status.as_str().to_string(),
        reason: reason.map(str::to_string),
    }
}

/// 追加一条消息、按 `@` 排队，推给订阅方，再给排上队的成员投唤醒。同 id 已经在（重试）
/// 就原样交回那条，不再推、不再投。
pub(super) fn post(
    store: &Store,
    group: &AgentGroupRecord,
    sender: Option<&AgentGroupMemberRecord>,
    id: String,
    content: String,
    acp_sessions: &AcpSessions,
    subscribers: &EventHubHandle,
) -> Result<GroupMessage, ControlError> {
    let members = store
        .agent_group_members(&group.id, false)
        .map_err(store_error)?;
    let mentions = route(store, &group.id, &members, sender, &content, |session| {
        crate::peer_messages::session_posture(session, acp_sessions)
    })
    .map_err(store_error)?;
    let (record, _, inserted) = store
        .append_agent_group_message(
            &NewAgentGroupMessage {
                id,
                group_id: group.id.clone(),
                sender_member_id: sender.map(|sender| sender.id.clone()),
                content,
                created_at_ms: now_ms(),
            },
            &mentions,
        )
        .map_err(store_error)?;
    let message = message_views(store, &group.id, vec![record])
        .map_err(store_error)?
        .remove(0);
    if inserted {
        publish_messages(subscribers, std::slice::from_ref(&message));
        publish_changed(subscribers);
        for mention in &message.mentions {
            if mention.status == GroupMentionStatus::Queued
                && let Some(member) = members.iter().find(|m| m.id == mention.member_id)
            {
                wake(store, group, member, acp_sessions, subscribers);
            }
        }
    }
    Ok(message)
}

/// 给这个成员投一封唤醒：群没暂停、手上没有在路上的、有排着的 `@` 才投。
pub(super) fn wake(
    store: &Store,
    group: &AgentGroupRecord,
    member: &AgentGroupMemberRecord,
    acp_sessions: &AcpSessions,
    subscribers: &EventHubHandle,
) {
    if group.paused || member.removed_at_ms.is_some() {
        return;
    }
    let delivery = {
        let mut flying = in_flight();
        if flying.contains_key(&member.id) {
            return;
        }
        let delivery = match wake_delivery(store, group, member, acp_sessions) {
            Ok(Some(delivery)) => delivery,
            Ok(None) => return,
            Err(error) => {
                crate::dlog(&format!("[group] 给 @{} 备唤醒失败：{error}", member.alias));
                return;
            }
        };
        flying.insert(member.id.clone(), delivery.0.clone());
        delivery.1
    };
    // 发件队列可能就地结算（拉不起对方），回调要拿 `IN_FLIGHT`，锁已经放了。
    crate::peer_messages::deliver_group_wake(
        &member.session_id,
        &format!("@{}", member.alias),
        delivery,
        acp_sessions,
        subscribers,
    );
}

fn wake_delivery(
    store: &Store,
    group: &AgentGroupRecord,
    member: &AgentGroupMemberRecord,
    acp_sessions: &AcpSessions,
) -> Result<Option<(InFlight, PeerDelivery)>, StoreError> {
    let Some(plan) = store.agent_group_wake_plan(&member.id)? else {
        return Ok(None);
    };
    let since = store.agent_group_messages_since(&group.id, plan.after_seq, WAKE_MESSAGES)?;
    let Some(up_to_seq) = since.messages.last().map(|message| message.seq) else {
        return Ok(None);
    };
    let members = store.agent_group_members(&group.id, true)?;
    let alias_of = |id: &str| {
        members
            .iter()
            .find(|candidate| candidate.id == id)
            .map(|candidate| candidate.alias.clone())
    };
    let active: Vec<AgentGroupMemberRecord> = members
        .iter()
        .filter(|candidate| candidate.removed_at_ms.is_none())
        .cloned()
        .collect();
    let labels = agent_labels(&active, acp_sessions);
    let roster: Vec<WakeRosterEntry> = active
        .iter()
        .map(|candidate| WakeRosterEntry {
            alias: candidate.alias.clone(),
            agent_label: labels.get(&candidate.id).cloned().unwrap_or_default(),
            role: candidate.role.clone(),
            coordinator: candidate.coordinator,
            is_self: candidate.id == member.id,
        })
        .collect();
    let messages: Vec<WakeMessage> = since
        .messages
        .iter()
        .map(|message| WakeMessage {
            seq: message.seq,
            sender_alias: message.sender_member_id.as_deref().and_then(alias_of),
            content: message.content.clone(),
        })
        .collect();
    let id = group_wake_id(&member.id, plan.delivered_mentions);
    let text = format_group_wake(
        &group.title,
        &group.description,
        &roster,
        &messages,
        since.omitted,
    );
    Ok(Some((
        InFlight {
            id: id.clone(),
            up_to_seq,
        },
        PeerDelivery {
            id,
            source_session_id: group_source_id(&group.id),
            source_title: group.title.clone(),
            kind: PeerMessageKind::Message,
            hops: 0,
            reply_to: None,
            text,
        },
    )))
}

/// 发件队列结算了一封群唤醒：送到了（对方开始处理）或投不进去。记进库、推给订阅方，
/// 还有排着的 `@` 就接着投下一封。
pub(crate) fn on_wake_settled(
    id: &str,
    result: Result<(), String>,
    acp_sessions: &AcpSessions,
    subscribers: &EventHubHandle,
) {
    let settled = {
        let mut flying = in_flight();
        let member_id = flying
            .iter()
            .find(|(_, wake)| wake.id == id)
            .map(|(member_id, _)| member_id.clone());
        member_id.and_then(|member_id| flying.remove(&member_id).map(|wake| (member_id, wake)))
    };
    let Some((member_id, wake_state)) = settled else {
        return;
    };
    let Ok(store) = store() else {
        return;
    };
    if let Err(error) = settle(
        &store,
        &member_id,
        &wake_state,
        result.err().as_deref(),
        acp_sessions,
        subscribers,
    ) {
        crate::dlog(&format!("[group] 结算唤醒 {id} 失败：{error}"));
    }
}

fn settle(
    store: &Store,
    member_id: &str,
    wake_state: &InFlight,
    failure: Option<&str>,
    acp_sessions: &AcpSessions,
    subscribers: &EventHubHandle,
) -> Result<(), StoreError> {
    let changed =
        store.settle_agent_group_wake(member_id, wake_state.up_to_seq, failure, now_ms())?;
    let Some(member) = store.agent_group_member(member_id)? else {
        return Ok(());
    };
    if !changed.is_empty() {
        publish_message_ids(store, &member.group_id, &changed, subscribers);
        publish_changed(subscribers);
    }
    if let Some(group) = store.agent_group(&member.group_id)? {
        wake(store, &group, &member, acp_sessions, subscribers);
    }
    Ok(())
}

/// 给有排着的 `@` 的成员投唤醒：守护起来时（全部群）和群恢复时（这一个群）。
pub(super) fn wake_awaiting(
    store: &Store,
    group_id: Option<&str>,
    acp_sessions: &AcpSessions,
    subscribers: &EventHubHandle,
) -> Result<(), StoreError> {
    for member in store.agent_group_members_awaiting_wake()? {
        if group_id.is_some_and(|group_id| group_id != member.group_id) {
            continue;
        }
        if let Some(group) = store.agent_group(&member.group_id)? {
            wake(store, &group, &member, acp_sessions, subscribers);
        }
    }
    Ok(())
}

/// 守护起来时把上次停机前排着的 `@` 接着投出去。
pub(crate) fn resume_on_startup(acp_sessions: &AcpSessions, subscribers: &EventHubHandle) {
    let result = store().map_err(|error| error.message).and_then(|store| {
        wake_awaiting(&store, None, acp_sessions, subscribers).map_err(|e| e.to_string())
    });
    if let Err(error) = result {
        crate::dlog(&format!("[group] 恢复排着的唤醒失败：{error}"));
    }
}

/// 智能体用的 `group_post` / `group_read`。来源是绑定或进程树认定的会话，参数里不带。
/// 回答由 [`crate::peer_tools::present`] 补上给模型的文字。
pub(crate) fn answer_tool(
    op: &str,
    session_id: &str,
    body: &serde_json::Value,
    acp_sessions: &AcpSessions,
    subscribers: &EventHubHandle,
) -> serde_json::Value {
    let result = store().and_then(|store| {
        let group_id = text_field(body, "group_id").ok_or_else(|| invalid("missing group_id"))?;
        let group = store
            .agent_group(&group_id)
            .map_err(store_error)?
            .ok_or_else(|| not_member(&group_id))?;
        let me = store
            .agent_group_member_by_session(&group.id, session_id)
            .map_err(store_error)?
            .ok_or_else(|| not_member(&group_id))?;
        match op {
            crate::peer_tools::GROUP_POST => {
                tool_post(&store, &group, &me, body, acp_sessions, subscribers)
            }
            _ => tool_read(&store, &group, &me, body, acp_sessions),
        }
    });
    let reply = result.unwrap_or_else(
        |error| serde_json::json!({"ok": false, "reason": "invalid", "error": error.message}),
    );
    crate::peer_tools::present(op, body, reply)
}

fn not_member(group_id: &str) -> ControlError {
    ControlError::new(
        ControlErrorCode::PermissionDenied,
        format!("You aren't a member of group {group_id}"),
    )
}

fn tool_post(
    store: &Store,
    group: &AgentGroupRecord,
    me: &AgentGroupMemberRecord,
    body: &serde_json::Value,
    acp_sessions: &AcpSessions,
    subscribers: &EventHubHandle,
) -> Result<serde_json::Value, ControlError> {
    let call = text_field(body, "toolCallId").ok_or_else(|| invalid("missing toolCallId"))?;
    let content = checked_content(&text_field(body, "text").unwrap_or_default())?;
    // 同一次调用重放落到同一条消息。
    let id = format!(
        "gmsg-{}",
        &crate::peer_messages::derived_hex(&[&group.id, &me.session_id, &call])[..24]
    );
    let message = post(
        store,
        group,
        Some(me),
        id,
        content,
        acp_sessions,
        subscribers,
    )?;
    Ok(serde_json::json!({
        "ok": true,
        "groupId": group.id,
        "seq": message.seq,
        "mentions": message.mentions.iter().map(|mention| serde_json::json!({
            "alias": mention.alias,
            "status": mention.status.as_str(),
        })).collect::<Vec<_>>(),
    }))
}

fn tool_read(
    store: &Store,
    group: &AgentGroupRecord,
    me: &AgentGroupMemberRecord,
    body: &serde_json::Value,
    acp_sessions: &AcpSessions,
) -> Result<serde_json::Value, ControlError> {
    let limit = body
        .get("limit")
        .and_then(serde_json::Value::as_u64)
        .map_or(READ_DEFAULT, |limit| (limit as usize).clamp(1, READ_MAX));
    let before_seq = body.get("before_seq").and_then(serde_json::Value::as_i64);
    let mut records = store
        .agent_group_messages(&group.id, before_seq, limit + 1)
        .map_err(store_error)?;
    let has_more = records.len() > limit;
    if has_more {
        records.remove(0);
    }
    let messages = message_views(store, &group.id, records).map_err(store_error)?;
    let members = store
        .agent_group_members(&group.id, false)
        .map_err(store_error)?;
    let labels = agent_labels(&members, acp_sessions);
    Ok(serde_json::json!({
        "ok": true,
        "groupId": group.id,
        "title": group.title,
        "description": group.description,
        "hasMore": has_more,
        "members": members.iter().map(|member| serde_json::json!({
            "alias": member.alias,
            "agentLabel": labels.get(&member.id),
            "role": member.role,
            "coordinator": member.coordinator,
            "self": member.id == me.id,
        })).collect::<Vec<_>>(),
        "messages": messages.iter().map(|message| serde_json::json!({
            "seq": message.seq,
            "from": message.sender_alias.as_deref().map_or_else(|| "user".to_string(), |alias| format!("@{alias}")),
            "content": message.content,
        })).collect::<Vec<_>>(),
    }))
}

fn text_field(body: &serde_json::Value, key: &str) -> Option<String> {
    body.get(key)
        .and_then(serde_json::Value::as_str)
        .map(str::trim)
        .filter(|text| !text.is_empty())
        .map(str::to_string)
}
