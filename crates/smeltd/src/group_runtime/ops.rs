//! `group.*` 控制方法：群和成员的增删改、读消息、用户发言、审批。

use smelt_core::agent_group::{
    Group, GroupCreateParams, GroupIdParams, GroupListResult, GroupMember, GroupMemberAddParams,
    GroupMemberParams, GroupMemberSource, GroupMemberUpdateParams, GroupMentionParams,
    GroupMessage, GroupMessagesParams, GroupMessagesResult, GroupPostParams, GroupUpdateParams,
    validate_member_alias,
};
use smelt_core::automation_store::AutomationStore;
use smelt_core::control_api::{SessionCreateKind, SessionCreateParams};
use smelt_runtime_client::protocol::control::{ControlError, ControlErrorCode};
use smelt_store::{
    AgentGroupMemberPatch, AgentGroupMemberRecord, AgentGroupPatch, AgentGroupRecord, Store,
    StoreError,
};

use super::routing::{checked_content, post, wake, wake_awaiting};
use super::{
    group_of, groups, invalid, member_view, message_views, now_ms, publish_changed,
    publish_message_ids, store, store_error,
};
use crate::{AcpSessions, EventHubHandle, Sessions, WorkspaceDirectoryReader};

const TITLE_LIMIT_CHARS: usize = 80;
const MESSAGES_DEFAULT: usize = 50;
const MESSAGES_MAX: usize = 200;

/// 群建、移出、删群时归档群建的会话要用到的东西。
pub(crate) struct SessionHost<'a> {
    pub(crate) sessions: &'a Sessions,
    pub(crate) acp_sessions: &'a AcpSessions,
    pub(crate) workspace_directory: &'a WorkspaceDirectoryReader,
    pub(crate) automations: &'a AutomationStore,
    pub(crate) subscribers: &'a EventHubHandle,
}

fn group_record(store: &Store, group_id: &str) -> Result<AgentGroupRecord, ControlError> {
    store
        .agent_group(group_id)
        .map_err(store_error)?
        .ok_or_else(|| {
            store_error(StoreError::AgentGroupNotFound {
                id: group_id.to_string(),
            })
        })
}

/// 成员要属于这个群、没移出。
fn member_record(
    store: &Store,
    group_id: &str,
    member_id: &str,
) -> Result<AgentGroupMemberRecord, ControlError> {
    store
        .agent_group_member(member_id)
        .map_err(store_error)?
        .filter(|member| member.group_id == group_id && member.removed_at_ms.is_none())
        .ok_or_else(|| {
            store_error(StoreError::AgentGroupMemberNotFound {
                id: member_id.to_string(),
            })
        })
}

fn checked_title(title: &str) -> Result<String, ControlError> {
    let title = title.trim();
    if title.is_empty() {
        return Err(invalid("The group title is empty"));
    }
    if title.chars().count() > TITLE_LIMIT_CHARS {
        return Err(invalid(format!(
            "The group title is too long (max {TITLE_LIMIT_CHARS} characters)"
        )));
    }
    Ok(title.to_string())
}

pub(crate) fn group_list() -> Result<GroupListResult, ControlError> {
    let store = store()?;
    Ok(GroupListResult {
        groups: groups(&store).map_err(store_error)?,
    })
}

pub(crate) fn group_create(
    params: GroupCreateParams,
    subscribers: &EventHubHandle,
) -> Result<Group, ControlError> {
    let store = store()?;
    let now = now_ms();
    let record = AgentGroupRecord {
        id: format!("grp-{}", uuid::Uuid::new_v4().simple()),
        title: checked_title(&params.title)?,
        description: params.description.trim().to_string(),
        project_root: params
            .project_root
            .map(|root| root.trim().to_string())
            .filter(|root| !root.is_empty()),
        paused: false,
        created_at_ms: now,
        updated_at_ms: now,
    };
    store.insert_agent_group(&record).map_err(store_error)?;
    publish_changed(subscribers);
    group_of(&store, &record.id)
}

pub(crate) fn group_update(
    params: GroupUpdateParams,
    acp_sessions: &AcpSessions,
    subscribers: &EventHubHandle,
) -> Result<Group, ControlError> {
    let store = store()?;
    let patch = AgentGroupPatch {
        title: params.title.as_deref().map(checked_title).transpose()?,
        description: params
            .description
            .map(|description| description.trim().to_string()),
        paused: params.paused,
    };
    let record = store
        .update_agent_group(&params.group_id, &patch, now_ms())
        .map_err(store_error)?;
    publish_changed(subscribers);
    if params.paused == Some(false)
        && let Err(error) = wake_awaiting(&store, Some(&record.id), acp_sessions, subscribers)
    {
        crate::dlog(&format!("[group] 恢复群 {} 的唤醒失败：{error}", record.id));
    }
    group_of(&store, &record.id)
}

/// 删群。群建的会话归档（不删，历史留着），挂进来的不动。
pub(crate) fn group_delete(
    params: GroupIdParams,
    host: &SessionHost<'_>,
) -> Result<(), ControlError> {
    let store = store()?;
    let members = store
        .delete_agent_group(&params.group_id)
        .map_err(store_error)?;
    publish_changed(host.subscribers);
    for member in members.iter().filter(|member| member.owned) {
        archive_session(&member.session_id, host);
    }
    Ok(())
}

pub(crate) fn group_member_add(
    params: GroupMemberAddParams,
    host: &SessionHost<'_>,
) -> Result<GroupMember, ControlError> {
    let store = store()?;
    let group = group_record(&store, &params.group_id)?;
    let alias = validate_member_alias(&params.alias).map_err(invalid)?;
    // 先查别名：撞了就不必白建一段对话。
    if store
        .agent_group_members(&group.id, false)
        .map_err(store_error)?
        .iter()
        .any(|member| member.alias == alias)
    {
        return Err(store_error(StoreError::AgentGroupAliasTaken { alias }));
    }
    let member_id = format!("gm-{}", uuid::Uuid::new_v4().simple());
    let (session_id, owned) = match params.source {
        GroupMemberSource::Existing { session_id } => {
            let session_id = session_id.trim().to_string();
            if !conversation_exists(&session_id, host) {
                return Err(ControlError::new(
                    ControlErrorCode::NotFound,
                    format!("No such conversation: {session_id}"),
                ));
            }
            (session_id, false)
        }
        GroupMemberSource::New {
            agent_option_id,
            cwd,
        } => {
            let created = crate::session_control::create_session(
                SessionCreateParams {
                    project_root: if cwd.is_some() {
                        String::new()
                    } else {
                        group.project_root.clone().unwrap_or_default()
                    },
                    cwd,
                    title: Some(format!("{} · @{alias}", group.title)),
                    agent_option_id: Some(agent_option_id),
                    kind: Some(SessionCreateKind::Acp),
                    // 一个成员一段对话：重试落到同一段，删了再加同名成员不撞。
                    request_id: Some(member_id.clone()),
                    ..Default::default()
                },
                host.sessions,
                host.acp_sessions,
                host.workspace_directory,
                host.subscribers,
            )?;
            (created.session_id, true)
        }
    };
    let inserted = store.insert_agent_group_member(&AgentGroupMemberRecord {
        id: member_id,
        group_id: group.id.clone(),
        alias,
        session_id: session_id.clone(),
        owned,
        coordinator: params.coordinator,
        role: params.role.trim().to_string(),
        delivered_seq: 0,
        removed_at_ms: None,
        created_at_ms: now_ms(),
    });
    let member = match inserted {
        Ok(member) => member,
        Err(error) => {
            if owned {
                archive_session(&session_id, host);
            }
            return Err(store_error(error));
        }
    };
    publish_changed(host.subscribers);
    Ok(member_view(&member))
}

fn conversation_exists(session_id: &str, host: &SessionHost<'_>) -> bool {
    host.acp_sessions.get(session_id).is_some()
        || host.workspace_directory.read().is_ok_and(|directory| {
            directory.conversations.iter().any(|conversation| {
                conversation.archived_at.is_none()
                    && conversation
                        .acp
                        .as_ref()
                        .is_some_and(|acp| acp.sid == session_id)
            })
        })
}

pub(crate) fn group_member_update(
    params: GroupMemberUpdateParams,
    subscribers: &EventHubHandle,
) -> Result<GroupMember, ControlError> {
    let store = store()?;
    member_record(&store, &params.group_id, &params.member_id)?;
    let patch = AgentGroupMemberPatch {
        alias: params
            .alias
            .as_deref()
            .map(validate_member_alias)
            .transpose()
            .map_err(invalid)?,
        role: params.role.map(|role| role.trim().to_string()),
        coordinator: params.coordinator,
    };
    let member = store
        .update_agent_group_member(&params.member_id, &patch, now_ms())
        .map_err(store_error)?;
    publish_changed(subscribers);
    Ok(member_view(&member))
}

/// 移出成员。群建的会话归档，挂进来的不动。
pub(crate) fn group_member_remove(
    params: GroupMemberParams,
    host: &SessionHost<'_>,
) -> Result<(), ControlError> {
    let store = store()?;
    member_record(&store, &params.group_id, &params.member_id)?;
    let member = store
        .remove_agent_group_member(&params.member_id, now_ms())
        .map_err(store_error)?;
    publish_changed(host.subscribers);
    if member.owned {
        archive_session(&member.session_id, host);
    }
    Ok(())
}

/// 归档群建的会话。归档不了（已经删了、归档过）只记日志：成员已经不在群里了。
fn archive_session(session_id: &str, host: &SessionHost<'_>) {
    let conversation_id = host.workspace_directory.read().ok().and_then(|directory| {
        directory
            .conversations
            .iter()
            .find(|conversation| {
                conversation.archived_at.is_none()
                    && conversation
                        .acp
                        .as_ref()
                        .is_some_and(|acp| acp.sid == session_id)
            })
            .map(|conversation| conversation.id.clone())
    });
    let Some(conversation_id) = conversation_id else {
        return;
    };
    let result = crate::workspace_directory::default_store().and_then(|store| {
        crate::workspace_directory::archive_conversation(
            &store,
            &conversation_id,
            true,
            host.sessions,
            host.acp_sessions,
            host.automations,
            host.subscribers,
        )
    });
    if let Err(error) = result {
        crate::dlog(&format!(
            "[group] 归档群建的会话 {session_id} 失败：{}",
            error.message
        ));
    }
}

pub(crate) fn group_messages(
    params: GroupMessagesParams,
) -> Result<GroupMessagesResult, ControlError> {
    let store = store()?;
    group_record(&store, &params.group_id)?;
    let limit = params.limit.map_or(MESSAGES_DEFAULT, |limit| {
        (limit as usize).clamp(1, MESSAGES_MAX)
    });
    let mut records = store
        .agent_group_messages(&params.group_id, params.before_seq, limit + 1)
        .map_err(store_error)?;
    let has_more = records.len() > limit;
    if has_more {
        records.remove(0);
    }
    Ok(GroupMessagesResult {
        messages: message_views(&store, &params.group_id, records).map_err(store_error)?,
        has_more,
    })
}

/// 用户在群里发言。
pub(crate) fn group_post(
    params: GroupPostParams,
    acp_sessions: &AcpSessions,
    subscribers: &EventHubHandle,
) -> Result<GroupMessage, ControlError> {
    let store = store()?;
    let group = group_record(&store, &params.group_id)?;
    let content = checked_content(&params.content)?;
    let id = format!("gmsg-{}", uuid::Uuid::new_v4().simple());
    post(&store, &group, None, id, content, acp_sessions, subscribers)
}

/// 批准或拒绝一次等审批的唤醒。已经不在等审批（别处处理过）时原样回这条消息。
pub(crate) fn group_mention_decide(
    params: GroupMentionParams,
    approve: bool,
    acp_sessions: &AcpSessions,
    subscribers: &EventHubHandle,
) -> Result<GroupMessage, ControlError> {
    let store = store()?;
    let group = group_record(&store, &params.group_id)?;
    let message = store
        .agent_group_message(&params.message_id)
        .map_err(store_error)?
        .filter(|message| message.group_id == group.id)
        .ok_or_else(|| {
            ControlError::new(
                ControlErrorCode::NotFound,
                format!("No such group message: {}", params.message_id),
            )
        })?;
    let changed = store
        .decide_agent_group_mention(&message.id, &params.member_id, approve, now_ms())
        .map_err(store_error)?;
    if changed {
        publish_message_ids(
            &store,
            &group.id,
            std::slice::from_ref(&message.id),
            subscribers,
        );
        publish_changed(subscribers);
        if approve
            && let Some(member) = store
                .agent_group_member(&params.member_id)
                .map_err(store_error)?
        {
            wake(&store, &group, &member, acp_sessions, subscribers);
        }
    }
    Ok(message_views(&store, &group.id, vec![message])
        .map_err(store_error)?
        .remove(0))
}
