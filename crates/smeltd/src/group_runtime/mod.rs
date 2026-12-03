//! 本地智能体群组运行时（设计见 `docs/agent-groups.md`）。
//!
//! - 群、成员、消息和每条消息对每个成员的 `@` 存运行时库（`smelt_store` 的 `agent_group*` 表），
//!   这里不另存状态，只在内存里记每个成员有没有一封唤醒在路上（[`IN_FLIGHT`]）。
//! - 唤醒走跨对话发件队列（[`crate::peer_messages::deliver_group_wake`]）。每个成员同一时刻
//!   至多一封：送到了（对方开始处理）再看还有没有排着的 `@`，有就把那之后的消息合成下一封。
//! - 成员只能用 `group_post` 显式发言（MCP、Pi 扩展、`smelt peer group-post`），回合结束不会
//!   自动把回复转进群。
//! - 谁能直接叫醒谁按跨对话消息的权限规则（[`smelt_core::agent_kind::ApprovalPosture`]）判；
//!   用户说话之后智能体之间最多再互相唤醒 [`GROUP_HOP_LIMIT`] 次，次数从库里现数。

mod ops;
mod routing;
#[cfg(test)]
mod tests;

use std::collections::HashMap;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{LazyLock, Mutex, MutexGuard};

use smelt_core::agent_group::{
    Group, GroupMember, GroupMention, GroupMentionStatus, GroupMessage, GroupsSnapshot,
};
use smelt_runtime_client::protocol::control::{ControlError, ControlErrorCode};
use smelt_store::{
    AgentGroupMemberRecord, AgentGroupMessageRecord, AgentGroupRecord, AgentGroupStats, Store,
    StoreError,
};

use crate::{AcpSessions, EventHubHandle, WorkspaceDirectoryReader};

pub(crate) use ops::*;
pub(crate) use routing::{answer_tool, on_wake_settled, resume_on_startup};

/// 在路上的唤醒：成员 id → 这封的投递 id 和它覆盖到的最新群消息序号。
static IN_FLIGHT: LazyLock<Mutex<HashMap<String, InFlight>>> = LazyLock::new(Default::default);
/// `group.changed` 快照的版本，每推一次加一。
static REVISION: AtomicU64 = AtomicU64::new(0);

#[derive(Clone, Debug, PartialEq, Eq)]
struct InFlight {
    id: String,
    up_to_seq: i64,
}

fn in_flight() -> MutexGuard<'static, HashMap<String, InFlight>> {
    IN_FLIGHT
        .lock()
        .unwrap_or_else(|poisoned| poisoned.into_inner())
}

fn now_ms() -> i64 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map_or(0, |d| i64::try_from(d.as_millis()).unwrap_or(i64::MAX))
}

fn store() -> Result<Store, ControlError> {
    // 测试里投递线程也要读写同一份库：全部测试共用一份临时库，各自用不同的群。
    #[cfg(test)]
    return Ok(tests::shared_store());
    #[cfg(not(test))]
    smelt_core::sqlite_state::default_sqlite_store()
        .map_err(|message| ControlError::new(ControlErrorCode::TemporarilyUnavailable, message))
}

fn store_error(error: StoreError) -> ControlError {
    let code = match &error {
        StoreError::AgentGroupNotFound { .. } | StoreError::AgentGroupMemberNotFound { .. } => {
            ControlErrorCode::NotFound
        }
        StoreError::AgentGroupAliasTaken { .. } | StoreError::AgentGroupSessionTaken { .. } => {
            ControlErrorCode::Conflict
        }
        _ => ControlErrorCode::OperationFailed,
    };
    ControlError::new(code, error.to_string())
}

fn invalid(message: impl Into<String>) -> ControlError {
    ControlError::new(ControlErrorCode::InvalidParams, message)
}

fn workspace_directory() -> WorkspaceDirectoryReader {
    crate::SERVER
        .get()
        .map(|server| server.workspace_directory.clone())
        .unwrap_or_else(WorkspaceDirectoryReader::unavailable)
}

fn member_view(record: &AgentGroupMemberRecord) -> GroupMember {
    GroupMember {
        id: record.id.clone(),
        alias: record.alias.clone(),
        session_id: record.session_id.clone(),
        owned: record.owned,
        coordinator: record.coordinator,
        role: record.role.clone(),
        created_at_ms: record.created_at_ms,
    }
}

fn group_view(
    record: AgentGroupRecord,
    members: &[AgentGroupMemberRecord],
    stats: Option<&AgentGroupStats>,
) -> Group {
    Group {
        members: members
            .iter()
            .filter(|member| member.group_id == record.id && member.removed_at_ms.is_none())
            .map(member_view)
            .collect(),
        last_seq: stats.map_or(0, |stats| stats.last_seq),
        last_message_at_ms: stats.and_then(|stats| stats.last_message_at_ms),
        pending_approval_count: stats.map_or(0, |stats| stats.pending_approval_count),
        id: record.id,
        title: record.title,
        description: record.description,
        project_root: record.project_root,
        paused: record.paused,
        created_at_ms: record.created_at_ms,
        updated_at_ms: record.updated_at_ms,
    }
}

fn groups(store: &Store) -> Result<Vec<Group>, StoreError> {
    let overview = store.agent_groups_overview()?;
    Ok(overview
        .groups
        .into_iter()
        .map(|record| {
            let stats = overview
                .stats
                .iter()
                .find(|stats| stats.group_id == record.id);
            group_view(record, &overview.members, stats)
        })
        .collect())
}

/// 一个群现在的样子（改完之后回给调用方）。
fn group_of(store: &Store, group_id: &str) -> Result<Group, ControlError> {
    groups(store)
        .map_err(store_error)?
        .into_iter()
        .find(|group| group.id == group_id)
        .ok_or_else(|| {
            store_error(StoreError::AgentGroupNotFound {
                id: group_id.to_string(),
            })
        })
}

/// `group.changed` 的快照。读不到库就是空的：订阅方照样能拿到一份。
pub(crate) fn snapshot() -> GroupsSnapshot {
    let groups = store()
        .map_err(|error| error.message)
        .and_then(|store| groups(&store).map_err(|error| error.to_string()))
        .unwrap_or_else(|error| {
            crate::dlog(&format!("[group] 读群组失败：{error}"));
            Vec::new()
        });
    GroupsSnapshot {
        revision: REVISION.fetch_add(1, Ordering::SeqCst) + 1,
        groups,
    }
}

fn publish_changed(subscribers: &EventHubHandle) {
    if let Err(error) = subscribers.publish_groups_changed() {
        crate::dlog(&format!("[group] 推送 group.changed 失败：{error}"));
    }
}

fn publish_messages(subscribers: &EventHubHandle, messages: &[GroupMessage]) {
    for message in messages {
        if let Err(error) = subscribers.publish_group_message_changed(message) {
            crate::dlog(&format!("[group] 推送群消息 {} 失败：{error}", message.id));
        }
    }
}

/// 把库里的消息补上发言人和 `@` 的别名、`@` 的去向。别名按成员现在的（移出的也认得）。
fn message_views(
    store: &Store,
    group_id: &str,
    records: Vec<AgentGroupMessageRecord>,
) -> Result<Vec<GroupMessage>, StoreError> {
    if records.is_empty() {
        return Ok(Vec::new());
    }
    let members = store.agent_group_members(group_id, true)?;
    let alias_of = |id: &str| {
        members
            .iter()
            .find(|member| member.id == id)
            .map(|member| member.alias.clone())
    };
    let ids: Vec<String> = records.iter().map(|record| record.id.clone()).collect();
    let mut mentions = store.agent_group_mentions(&ids)?;
    // 按成员加入的先后排，和成员表一致。
    mentions.sort_by_key(|mention| {
        members
            .iter()
            .position(|member| member.id == mention.member_id)
            .unwrap_or(usize::MAX)
    });
    Ok(records
        .into_iter()
        .map(|record| GroupMessage {
            sender_alias: record.sender_member_id.as_deref().and_then(alias_of),
            mentions: mentions
                .iter()
                .filter(|mention| mention.message_id == record.id)
                .map(|mention| GroupMention {
                    member_id: mention.member_id.clone(),
                    alias: alias_of(&mention.member_id).unwrap_or_default(),
                    status: GroupMentionStatus::parse(&mention.status).unwrap_or_default(),
                    reason: mention.reason.clone(),
                })
                .collect(),
            id: record.id,
            group_id: record.group_id,
            seq: record.seq,
            sender_member_id: record.sender_member_id,
            content: record.content,
            created_at_ms: record.created_at_ms,
        })
        .collect())
}

/// 这几条消息的 `@` 变了：按消息推一遍，再推群组快照（等审批的数会变）。
fn publish_message_ids(
    store: &Store,
    group_id: &str,
    ids: &[String],
    subscribers: &EventHubHandle,
) {
    let records: Vec<AgentGroupMessageRecord> = ids
        .iter()
        .filter_map(|id| store.agent_group_message(id).ok().flatten())
        .collect();
    match message_views(store, group_id, records) {
        Ok(messages) => publish_messages(subscribers, &messages),
        Err(error) => crate::dlog(&format!("[group] 读群消息失败：{error}")),
    }
}

/// 各成员是哪家智能体，写进唤醒和 `group_read` 的成员表。
fn agent_labels(
    members: &[AgentGroupMemberRecord],
    acp_sessions: &AcpSessions,
) -> HashMap<String, String> {
    let directory = workspace_directory().read().ok();
    let options = smelt_core::new_session::stored_conversation_options();
    members
        .iter()
        .map(|member| {
            (
                member.id.clone(),
                crate::peer_messages::agent_label(
                    &member.session_id,
                    acp_sessions,
                    directory.as_ref(),
                    &options,
                ),
            )
        })
        .collect()
}
