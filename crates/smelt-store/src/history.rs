//! 历史会话的元数据：用户改过的标题，以及「这条历史会话由哪个智能体创建」。

use crate::{HistoryTitleRecord, StoreError};
use rusqlite::{Connection, OptionalExtension, params};
use std::collections::BTreeMap;

/// 一段 provider 对话的名字。
pub(crate) fn read_history_title(
    connection: &Connection,
    agent: &str,
    profile_id: &str,
    resume_id: &str,
) -> Result<Option<String>, StoreError> {
    connection
        .query_row(
            "SELECT custom_title FROM history_title
             WHERE agent = ?1 AND profile_id = ?2 AND resume_id = ?3",
            params![agent, profile_id, resume_id],
            |row| row.get(0),
        )
        .optional()
        .map_err(StoreError::from)
}

/// 某引擎、某 profile 下全部对话的名字：`resume_id` → 名字。
pub(crate) fn read_history_titles(
    connection: &Connection,
    agent: &str,
    profile_id: &str,
) -> Result<BTreeMap<String, String>, StoreError> {
    let mut statement = connection.prepare(
        "SELECT resume_id, custom_title FROM history_title
         WHERE agent = ?1 AND profile_id = ?2",
    )?;
    let rows = statement.query_map(params![agent, profile_id], |row| {
        Ok((row.get::<_, String>(0)?, row.get::<_, String>(1)?))
    })?;
    rows.collect::<Result<BTreeMap<_, _>, _>>()
        .map_err(StoreError::from)
}

/// 所有引擎、所有 profile 的对话名字。
pub(crate) fn read_all_history_titles(
    connection: &Connection,
) -> Result<Vec<HistoryTitleRecord>, StoreError> {
    let mut statement = connection.prepare(
        "SELECT agent, profile_id, resume_id, custom_title, updated_at_ms
             FROM history_title ORDER BY agent, profile_id, resume_id",
    )?;
    let rows = statement.query_map([], |row| {
        Ok(HistoryTitleRecord {
            agent: row.get(0)?,
            profile_id: row.get(1)?,
            resume_id: row.get(2)?,
            custom_title: row.get(3)?,
            updated_at_ms: row.get(4)?,
        })
    })?;
    rows.collect::<Result<Vec<_>, _>>()
        .map_err(StoreError::from)
}

pub(crate) fn read_history_agent_binding(
    connection: &Connection,
    agent: &str,
    profile_id: &str,
    resume_id: &str,
) -> Result<Option<String>, StoreError> {
    connection
        .query_row(
            "SELECT agent_definition_id FROM history_agent_binding
             WHERE agent = ?1 AND profile_id = ?2 AND resume_id = ?3",
            params![agent, profile_id, resume_id],
            |row| row.get(0),
        )
        .optional()
        .map_err(StoreError::from)
}

pub(crate) fn read_history_agent_bindings(
    connection: &Connection,
    agent: &str,
    profile_id: &str,
) -> Result<BTreeMap<String, String>, StoreError> {
    let mut statement = connection.prepare(
        "SELECT resume_id, agent_definition_id FROM history_agent_binding
         WHERE agent = ?1 AND profile_id = ?2",
    )?;
    let rows = statement.query_map(params![agent, profile_id], |row| {
        Ok((row.get::<_, String>(0)?, row.get::<_, String>(1)?))
    })?;
    rows.collect::<Result<BTreeMap<_, _>, _>>()
        .map_err(StoreError::from)
}
