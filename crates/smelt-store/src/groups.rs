//! 本地智能体群组（见 `docs/agent-groups.md`）：群、成员、消息、每条消息对每个成员的 `@`。
//!
//! 消息序号在追加的事务里接着最大的排；成员的投递游标只往前走；同群至多一个协调者由
//! 部分唯一索引兜底，设新协调者时同一事务里卸掉旧的。

use rusqlite::{Connection, OptionalExtension as _, Row, Transaction, params};

use crate::{
    AgentGroupMemberPatch, AgentGroupMemberRecord, AgentGroupMentionRecord,
    AgentGroupMessageRecord, AgentGroupMessagesSince, AgentGroupPatch, AgentGroupRecord,
    AgentGroupStats, AgentGroupWakePlan, AgentGroupsOverview, NewAgentGroupMention,
    NewAgentGroupMessage, StoreError,
};

const GROUP_COLUMNS: &str =
    "id, title, description, project_root, paused, created_at_ms, updated_at_ms";
const MEMBER_COLUMNS: &str = "id, group_id, alias, session_id, owned, coordinator, role, \
     delivered_seq, removed_at_ms, created_at_ms";
const MESSAGE_COLUMNS: &str = "id, group_id, seq, sender_member_id, content, created_at_ms";
const MENTION_COLUMNS: &str = "message_id, member_id, status, reason, updated_at_ms";

/// 算作「智能体互相唤醒了一次」的 `@`：真发出去了，或者在等用户批准。
const HOP_STATUSES: &str = "'queued', 'pending_approval', 'delivered', 'failed'";

fn group(row: &Row<'_>) -> rusqlite::Result<AgentGroupRecord> {
    Ok(AgentGroupRecord {
        id: row.get(0)?,
        title: row.get(1)?,
        description: row.get(2)?,
        project_root: row.get(3)?,
        paused: row.get(4)?,
        created_at_ms: row.get(5)?,
        updated_at_ms: row.get(6)?,
    })
}

fn member(row: &Row<'_>) -> rusqlite::Result<AgentGroupMemberRecord> {
    Ok(AgentGroupMemberRecord {
        id: row.get(0)?,
        group_id: row.get(1)?,
        alias: row.get(2)?,
        session_id: row.get(3)?,
        owned: row.get(4)?,
        coordinator: row.get(5)?,
        role: row.get(6)?,
        delivered_seq: row.get(7)?,
        removed_at_ms: row.get(8)?,
        created_at_ms: row.get(9)?,
    })
}

fn message(row: &Row<'_>) -> rusqlite::Result<AgentGroupMessageRecord> {
    Ok(AgentGroupMessageRecord {
        id: row.get(0)?,
        group_id: row.get(1)?,
        seq: row.get(2)?,
        sender_member_id: row.get(3)?,
        content: row.get(4)?,
        created_at_ms: row.get(5)?,
    })
}

fn mention(row: &Row<'_>) -> rusqlite::Result<AgentGroupMentionRecord> {
    Ok(AgentGroupMentionRecord {
        message_id: row.get(0)?,
        member_id: row.get(1)?,
        status: row.get(2)?,
        reason: row.get(3)?,
        updated_at_ms: row.get(4)?,
    })
}

pub(crate) fn overview(connection: &Connection) -> Result<AgentGroupsOverview, StoreError> {
    let groups = connection
        .prepare(&format!(
            "SELECT {GROUP_COLUMNS} FROM agent_group ORDER BY created_at_ms, id"
        ))?
        .query_map([], group)?
        .collect::<Result<Vec<_>, _>>()?;
    let members = connection
        .prepare(&format!(
            "SELECT {MEMBER_COLUMNS} FROM agent_group_member
             WHERE removed_at_ms IS NULL ORDER BY group_id, created_at_ms, id"
        ))?
        .query_map([], member)?
        .collect::<Result<Vec<_>, _>>()?;
    let stats = connection
        .prepare(
            "SELECT g.id,
                    COALESCE((SELECT MAX(seq) FROM agent_group_message WHERE group_id = g.id), 0),
                    (SELECT created_at_ms FROM agent_group_message
                       WHERE group_id = g.id ORDER BY seq DESC LIMIT 1),
                    (SELECT COUNT(*) FROM agent_group_mention n
                       JOIN agent_group_member m ON m.id = n.member_id
                       WHERE m.group_id = g.id AND n.status = 'pending_approval')
             FROM agent_group g",
        )?
        .query_map([], |row| {
            Ok(AgentGroupStats {
                group_id: row.get(0)?,
                last_seq: row.get(1)?,
                last_message_at_ms: row.get(2)?,
                pending_approval_count: row.get(3)?,
            })
        })?
        .collect::<Result<Vec<_>, _>>()?;
    Ok(AgentGroupsOverview {
        groups,
        members,
        stats,
    })
}

pub(crate) fn get(
    connection: &Connection,
    id: &str,
) -> Result<Option<AgentGroupRecord>, StoreError> {
    connection
        .query_row(
            &format!("SELECT {GROUP_COLUMNS} FROM agent_group WHERE id = ?1"),
            params![id],
            group,
        )
        .optional()
        .map_err(StoreError::from)
}

pub(crate) fn insert(
    transaction: &Transaction<'_>,
    record: &AgentGroupRecord,
) -> Result<(), StoreError> {
    transaction.execute(
        &format!("INSERT INTO agent_group ({GROUP_COLUMNS}) VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7)"),
        params![
            record.id,
            record.title,
            record.description,
            record.project_root,
            record.paused,
            record.created_at_ms,
            record.updated_at_ms,
        ],
    )?;
    Ok(())
}

pub(crate) fn update(
    transaction: &Transaction<'_>,
    id: &str,
    patch: &AgentGroupPatch,
    now_ms: i64,
) -> Result<AgentGroupRecord, StoreError> {
    let changed = transaction.execute(
        "UPDATE agent_group SET
           title = COALESCE(?2, title),
           description = COALESCE(?3, description),
           paused = COALESCE(?4, paused),
           updated_at_ms = ?5
         WHERE id = ?1",
        params![id, patch.title, patch.description, patch.paused, now_ms],
    )?;
    if changed == 0 {
        return Err(StoreError::AgentGroupNotFound { id: id.to_string() });
    }
    get(transaction, id)?.ok_or_else(|| StoreError::AgentGroupNotFound { id: id.to_string() })
}

/// 删群，消息和成员跟着删。回删掉之前还在群里的成员（调用方据此收拾群建的会话）。
pub(crate) fn delete(
    transaction: &Transaction<'_>,
    id: &str,
) -> Result<Vec<AgentGroupMemberRecord>, StoreError> {
    if get(transaction, id)?.is_none() {
        return Err(StoreError::AgentGroupNotFound { id: id.to_string() });
    }
    let members = members_of(transaction, id, false)?;
    // 消息引用发言成员，先删消息（`@` 跟着删），再删群（成员跟着删）。
    transaction.execute(
        "DELETE FROM agent_group_message WHERE group_id = ?1",
        params![id],
    )?;
    transaction.execute("DELETE FROM agent_group WHERE id = ?1", params![id])?;
    Ok(members)
}

pub(crate) fn members_of(
    connection: &Connection,
    group_id: &str,
    include_removed: bool,
) -> Result<Vec<AgentGroupMemberRecord>, StoreError> {
    let filter = if include_removed {
        ""
    } else {
        "AND removed_at_ms IS NULL"
    };
    connection
        .prepare(&format!(
            "SELECT {MEMBER_COLUMNS} FROM agent_group_member
             WHERE group_id = ?1 {filter} ORDER BY created_at_ms, id"
        ))?
        .query_map(params![group_id], member)?
        .collect::<Result<Vec<_>, _>>()
        .map_err(StoreError::from)
}

pub(crate) fn member_by_id(
    connection: &Connection,
    id: &str,
) -> Result<Option<AgentGroupMemberRecord>, StoreError> {
    connection
        .query_row(
            &format!("SELECT {MEMBER_COLUMNS} FROM agent_group_member WHERE id = ?1"),
            params![id],
            member,
        )
        .optional()
        .map_err(StoreError::from)
}

/// 这段对话在这个群里的身份（没移出的）。
pub(crate) fn member_by_session(
    connection: &Connection,
    group_id: &str,
    session_id: &str,
) -> Result<Option<AgentGroupMemberRecord>, StoreError> {
    connection
        .query_row(
            &format!(
                "SELECT {MEMBER_COLUMNS} FROM agent_group_member
                 WHERE group_id = ?1 AND session_id = ?2 AND removed_at_ms IS NULL"
            ),
            params![group_id, session_id],
            member,
        )
        .optional()
        .map_err(StoreError::from)
}

fn ensure_alias_free(
    transaction: &Transaction<'_>,
    group_id: &str,
    alias: &str,
    except_member: Option<&str>,
) -> Result<(), StoreError> {
    let taken: bool = transaction.query_row(
        "SELECT EXISTS (SELECT 1 FROM agent_group_member
           WHERE group_id = ?1 AND alias = ?2 AND removed_at_ms IS NULL
             AND id IS NOT ?3)",
        params![group_id, alias, except_member],
        |row| row.get(0),
    )?;
    if taken {
        return Err(StoreError::AgentGroupAliasTaken {
            alias: alias.to_string(),
        });
    }
    Ok(())
}

fn clear_coordinator(transaction: &Transaction<'_>, group_id: &str) -> Result<(), StoreError> {
    transaction.execute(
        "UPDATE agent_group_member SET coordinator = 0 WHERE group_id = ?1 AND coordinator = 1",
        params![group_id],
    )?;
    Ok(())
}

fn last_seq(connection: &Connection, group_id: &str) -> Result<i64, StoreError> {
    connection
        .query_row(
            "SELECT COALESCE(MAX(seq), 0) FROM agent_group_message WHERE group_id = ?1",
            params![group_id],
            |row| row.get(0),
        )
        .map_err(StoreError::from)
}

/// 给这个成员的下一封唤醒该从哪列到哪。没有排队的 `@` 时回 `None`。
///
/// 从投递游标和最早一条排队 `@` 的前一条里取小的那个开始：刚批准的旧消息在游标之前，
/// 也要带上。
pub(crate) fn wake_plan(
    connection: &Connection,
    member_id: &str,
) -> Result<Option<AgentGroupWakePlan>, StoreError> {
    let Some(current) = member_by_id(connection, member_id)? else {
        return Ok(None);
    };
    let (earliest_queued, delivered): (Option<i64>, i64) = connection.query_row(
        "SELECT
           (SELECT MIN(m.seq) FROM agent_group_mention n
              JOIN agent_group_message m ON m.id = n.message_id
              WHERE n.member_id = ?1 AND n.status = 'queued'),
           (SELECT COUNT(*) FROM agent_group_mention
              WHERE member_id = ?1 AND status = 'delivered')",
        params![member_id],
        |row| Ok((row.get(0)?, row.get(1)?)),
    )?;
    let Some(earliest_queued) = earliest_queued else {
        return Ok(None);
    };
    Ok(Some(AgentGroupWakePlan {
        after_seq: current.delivered_seq.min(earliest_queued - 1),
        up_to_seq: last_seq(connection, &current.group_id)?,
        delivered_mentions: u64::try_from(delivered).unwrap_or(0),
    }))
}

/// 加成员。投递游标从现在最新的一条开始：进群前的消息不补发。`delivered_seq`、
/// `removed_at_ms` 以库里算的为准。
pub(crate) fn insert_member(
    transaction: &Transaction<'_>,
    record: &AgentGroupMemberRecord,
) -> Result<AgentGroupMemberRecord, StoreError> {
    if get(transaction, &record.group_id)?.is_none() {
        return Err(StoreError::AgentGroupNotFound {
            id: record.group_id.clone(),
        });
    }
    ensure_alias_free(transaction, &record.group_id, &record.alias, None)?;
    if member_by_session(transaction, &record.group_id, &record.session_id)?.is_some() {
        return Err(StoreError::AgentGroupSessionTaken {
            session_id: record.session_id.clone(),
        });
    }
    if record.coordinator {
        clear_coordinator(transaction, &record.group_id)?;
    }
    let inserted = AgentGroupMemberRecord {
        delivered_seq: last_seq(transaction, &record.group_id)?,
        removed_at_ms: None,
        ..record.clone()
    };
    transaction.execute(
        &format!(
            "INSERT INTO agent_group_member ({MEMBER_COLUMNS})
             VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, NULL, ?9)"
        ),
        params![
            inserted.id,
            inserted.group_id,
            inserted.alias,
            inserted.session_id,
            inserted.owned,
            inserted.coordinator,
            inserted.role,
            inserted.delivered_seq,
            inserted.created_at_ms,
        ],
    )?;
    touch_group(transaction, &inserted.group_id, inserted.created_at_ms)?;
    Ok(inserted)
}

fn touch_group(
    transaction: &Transaction<'_>,
    group_id: &str,
    now_ms: i64,
) -> Result<(), StoreError> {
    transaction.execute(
        "UPDATE agent_group SET updated_at_ms = MAX(updated_at_ms, ?2) WHERE id = ?1",
        params![group_id, now_ms],
    )?;
    Ok(())
}

fn active_member(
    transaction: &Transaction<'_>,
    member_id: &str,
) -> Result<AgentGroupMemberRecord, StoreError> {
    member_by_id(transaction, member_id)?
        .filter(|record| record.removed_at_ms.is_none())
        .ok_or_else(|| StoreError::AgentGroupMemberNotFound {
            id: member_id.to_string(),
        })
}

pub(crate) fn update_member(
    transaction: &Transaction<'_>,
    member_id: &str,
    patch: &AgentGroupMemberPatch,
    now_ms: i64,
) -> Result<AgentGroupMemberRecord, StoreError> {
    let current = active_member(transaction, member_id)?;
    if let Some(alias) = patch.alias.as_deref() {
        ensure_alias_free(transaction, &current.group_id, alias, Some(member_id))?;
    }
    if patch.coordinator == Some(true) {
        clear_coordinator(transaction, &current.group_id)?;
    }
    transaction.execute(
        "UPDATE agent_group_member SET
           alias = COALESCE(?2, alias),
           role = COALESCE(?3, role),
           coordinator = COALESCE(?4, coordinator)
         WHERE id = ?1",
        params![member_id, patch.alias, patch.role, patch.coordinator],
    )?;
    touch_group(transaction, &current.group_id, now_ms)?;
    active_member(transaction, member_id)
}

/// 移出成员：留着这一行（历史消息还认得它），卸掉协调者，还没投出去的 `@` 记为跳过。
pub(crate) fn remove_member(
    transaction: &Transaction<'_>,
    member_id: &str,
    now_ms: i64,
) -> Result<AgentGroupMemberRecord, StoreError> {
    let current = active_member(transaction, member_id)?;
    transaction.execute(
        "UPDATE agent_group_member SET removed_at_ms = ?2, coordinator = 0 WHERE id = ?1",
        params![member_id, now_ms],
    )?;
    transaction.execute(
        "UPDATE agent_group_mention SET status = 'skipped', reason = 'member_removed',
           updated_at_ms = ?2
         WHERE member_id = ?1 AND status IN ('queued', 'pending_approval')",
        params![member_id, now_ms],
    )?;
    touch_group(transaction, &current.group_id, now_ms)?;
    Ok(AgentGroupMemberRecord {
        removed_at_ms: Some(now_ms),
        coordinator: false,
        ..current
    })
}

/// 追加一条消息和它的 `@`。同一个 id 已经在（智能体重试同一次调用）就原样交回那一条，
/// 第三项为 `false`。
pub(crate) fn append_message(
    transaction: &Transaction<'_>,
    new: &NewAgentGroupMessage,
    mentions: &[NewAgentGroupMention],
) -> Result<(AgentGroupMessageRecord, Vec<AgentGroupMentionRecord>, bool), StoreError> {
    if let Some(existing) = message_by_id(transaction, &new.id)? {
        let mentions = mentions_of(transaction, std::slice::from_ref(&existing.id))?;
        return Ok((existing, mentions, false));
    }
    if get(transaction, &new.group_id)?.is_none() {
        return Err(StoreError::AgentGroupNotFound {
            id: new.group_id.clone(),
        });
    }
    let record = AgentGroupMessageRecord {
        id: new.id.clone(),
        group_id: new.group_id.clone(),
        seq: last_seq(transaction, &new.group_id)? + 1,
        sender_member_id: new.sender_member_id.clone(),
        content: new.content.clone(),
        created_at_ms: new.created_at_ms,
    };
    transaction.execute(
        &format!(
            "INSERT INTO agent_group_message ({MESSAGE_COLUMNS}) VALUES (?1, ?2, ?3, ?4, ?5, ?6)"
        ),
        params![
            record.id,
            record.group_id,
            record.seq,
            record.sender_member_id,
            record.content,
            record.created_at_ms,
        ],
    )?;
    let mut inserted = Vec::with_capacity(mentions.len());
    for item in mentions {
        let row = AgentGroupMentionRecord {
            message_id: record.id.clone(),
            member_id: item.member_id.clone(),
            status: item.status.clone(),
            reason: item.reason.clone(),
            updated_at_ms: record.created_at_ms,
        };
        transaction.execute(
            &format!(
                "INSERT INTO agent_group_mention ({MENTION_COLUMNS}) VALUES (?1, ?2, ?3, ?4, ?5)"
            ),
            params![
                row.message_id,
                row.member_id,
                row.status,
                row.reason,
                row.updated_at_ms
            ],
        )?;
        inserted.push(row);
    }
    touch_group(transaction, &record.group_id, record.created_at_ms)?;
    Ok((record, inserted, true))
}

pub(crate) fn message_by_id(
    connection: &Connection,
    id: &str,
) -> Result<Option<AgentGroupMessageRecord>, StoreError> {
    connection
        .query_row(
            &format!("SELECT {MESSAGE_COLUMNS} FROM agent_group_message WHERE id = ?1"),
            params![id],
            message,
        )
        .optional()
        .map_err(StoreError::from)
}

/// 最近的 `limit` 条，或 `before_seq` 之前的 `limit` 条；按序号从小到大。
pub(crate) fn messages(
    connection: &Connection,
    group_id: &str,
    before_seq: Option<i64>,
    limit: usize,
) -> Result<Vec<AgentGroupMessageRecord>, StoreError> {
    let mut rows = connection
        .prepare(&format!(
            "SELECT {MESSAGE_COLUMNS} FROM agent_group_message
             WHERE group_id = ?1 AND seq < ?2 ORDER BY seq DESC LIMIT ?3"
        ))?
        .query_map(
            params![group_id, before_seq.unwrap_or(i64::MAX), limit as i64],
            message,
        )?
        .collect::<Result<Vec<_>, _>>()?;
    rows.reverse();
    Ok(rows)
}

/// `after_seq` 之后的最近 `limit` 条，加上更早没列出的条数。
pub(crate) fn messages_since(
    connection: &Connection,
    group_id: &str,
    after_seq: i64,
    limit: usize,
) -> Result<AgentGroupMessagesSince, StoreError> {
    let total: i64 = connection.query_row(
        "SELECT COUNT(*) FROM agent_group_message WHERE group_id = ?1 AND seq > ?2",
        params![group_id, after_seq],
        |row| row.get(0),
    )?;
    let mut rows = connection
        .prepare(&format!(
            "SELECT {MESSAGE_COLUMNS} FROM agent_group_message
             WHERE group_id = ?1 AND seq > ?2 ORDER BY seq DESC LIMIT ?3"
        ))?
        .query_map(params![group_id, after_seq, limit as i64], message)?
        .collect::<Result<Vec<_>, _>>()?;
    rows.reverse();
    let omitted = usize::try_from(total)
        .unwrap_or(0)
        .saturating_sub(rows.len());
    Ok(AgentGroupMessagesSince {
        messages: rows,
        omitted,
    })
}

pub(crate) fn mentions_of(
    connection: &Connection,
    message_ids: &[String],
) -> Result<Vec<AgentGroupMentionRecord>, StoreError> {
    if message_ids.is_empty() {
        return Ok(Vec::new());
    }
    let placeholders = vec!["?"; message_ids.len()].join(", ");
    connection
        .prepare(&format!(
            "SELECT {MENTION_COLUMNS} FROM agent_group_mention
             WHERE message_id IN ({placeholders}) ORDER BY message_id, member_id"
        ))?
        .query_map(rusqlite::params_from_iter(message_ids), mention)?
        .collect::<Result<Vec<_>, _>>()
        .map_err(StoreError::from)
}

/// 用户消息之后，智能体发言里已经算数的 `@` 有几个。
pub(crate) fn hops_since_user(connection: &Connection, group_id: &str) -> Result<u32, StoreError> {
    connection
        .query_row(
            &format!(
                "SELECT COUNT(*) FROM agent_group_mention n
                 JOIN agent_group_message m ON m.id = n.message_id
                 WHERE m.group_id = ?1 AND m.sender_member_id IS NOT NULL
                   AND n.status IN ({HOP_STATUSES})
                   AND m.seq > COALESCE((SELECT MAX(seq) FROM agent_group_message
                                          WHERE group_id = ?1 AND sender_member_id IS NULL), 0)"
            ),
            params![group_id],
            |row| row.get(0),
        )
        .map_err(StoreError::from)
}

/// 批准（转 `queued`）或拒绝（转 `rejected`）一次等审批的唤醒。不在等审批就什么都不改，回 `false`。
pub(crate) fn decide_mention(
    transaction: &Transaction<'_>,
    message_id: &str,
    member_id: &str,
    approve: bool,
    now_ms: i64,
) -> Result<bool, StoreError> {
    let (status, reason) = if approve {
        ("queued", None)
    } else {
        ("rejected", Some("rejected_by_user"))
    };
    let changed = transaction.execute(
        "UPDATE agent_group_mention SET status = ?3, reason = ?4, updated_at_ms = ?5
         WHERE message_id = ?1 AND member_id = ?2 AND status = 'pending_approval'",
        params![message_id, member_id, status, reason, now_ms],
    )?;
    Ok(changed > 0)
}

/// 一封唤醒结算了：它覆盖到的（序号不超过 `up_to_seq`）还在排队的 `@` 记为送达或失败。
/// 送达时游标推到 `up_to_seq`。回状态变了的消息 id。
pub(crate) fn settle_wake(
    transaction: &Transaction<'_>,
    member_id: &str,
    up_to_seq: i64,
    failure: Option<&str>,
    now_ms: i64,
) -> Result<Vec<String>, StoreError> {
    let Some(current) = member_by_id(transaction, member_id)? else {
        return Ok(Vec::new());
    };
    let (status, reason) = match failure {
        None => ("delivered", None),
        Some(reason) => ("failed", Some(reason)),
    };
    let mut statement = transaction.prepare(
        "UPDATE agent_group_mention SET status = ?3, reason = ?4, updated_at_ms = ?5
         WHERE member_id = ?1 AND status = 'queued'
           AND message_id IN (SELECT id FROM agent_group_message
                              WHERE group_id = ?6 AND seq <= ?2)
         RETURNING message_id",
    )?;
    let changed = statement
        .query_map(
            params![
                member_id,
                up_to_seq,
                status,
                reason,
                now_ms,
                current.group_id
            ],
            |row| row.get::<_, String>(0),
        )?
        .collect::<Result<Vec<_>, _>>()?;
    if failure.is_none() {
        transaction.execute(
            "UPDATE agent_group_member SET delivered_seq = MAX(delivered_seq, ?2) WHERE id = ?1",
            params![member_id, up_to_seq],
        )?;
    }
    Ok(changed)
}

/// 有排队的 `@`、该收一封唤醒的成员：没移出，所在的群没暂停。
pub(crate) fn members_awaiting_wake(
    connection: &Connection,
) -> Result<Vec<AgentGroupMemberRecord>, StoreError> {
    connection
        .prepare(&format!(
            "SELECT {MEMBER_COLUMNS} FROM agent_group_member m
             WHERE m.removed_at_ms IS NULL
               AND EXISTS (SELECT 1 FROM agent_group g WHERE g.id = m.group_id AND g.paused = 0)
               AND EXISTS (SELECT 1 FROM agent_group_mention n
                           WHERE n.member_id = m.id AND n.status = 'queued')
             ORDER BY m.group_id, m.created_at_ms, m.id"
        ))?
        .query_map([], member)?
        .collect::<Result<Vec<_>, _>>()
        .map_err(StoreError::from)
}
