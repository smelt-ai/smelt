//! 智能体配置、远程会话、守护会话目录的关系表读写。

use crate::{
    AgentAcpConfigMemoryRecord, AgentAcpEnvRecord, AgentConfig, AgentDefinitionRecord,
    AgentPrefsChange, AgentProfileEnvRecord, AgentProfileRecord, PublishedSessionRecord,
    PublishedSessionSnapshot, StoreError,
};
use rusqlite::{Connection, OptionalExtension, Transaction, params};

/// 各表没有行就是默认值：hook 开、没有环境变量 / 配置记忆 / profile / 定义。
pub(crate) fn read_agent_config(connection: &Connection) -> Result<AgentConfig, StoreError> {
    let hooks_enabled: Option<bool> = connection
        .query_row(
            "SELECT hooks_enabled FROM agent_host_pref WHERE id = 1",
            [],
            |row| row.get(0),
        )
        .optional()?;
    Ok(AgentConfig {
        agent_hooks_enabled: hooks_enabled.unwrap_or(true),
        env: query_env(connection)?,
        config_memory: query_config_memory(connection)?,
        agents: query_agents(connection)?,
        profiles: query_profiles(connection)?,
    })
}

pub(crate) fn apply_agent_prefs_change(
    transaction: &Transaction<'_>,
    change: &AgentPrefsChange,
) -> Result<(), StoreError> {
    if let Some(enabled) = change.hooks_enabled {
        transaction.execute(
            "INSERT INTO agent_host_pref(id, hooks_enabled) VALUES (1, ?1)
             ON CONFLICT(id) DO UPDATE SET hooks_enabled = excluded.hooks_enabled",
            params![enabled],
        )?;
    }
    for (engine_kind_id, name) in &change.delete_env {
        transaction.execute(
            "DELETE FROM agent_acp_env WHERE engine_kind_id = ?1 AND name = ?2",
            params![engine_kind_id, name],
        )?;
    }
    for env in &change.put_env {
        transaction.execute(
            "INSERT INTO agent_acp_env(engine_kind_id, name, value) VALUES (?1, ?2, ?3)
             ON CONFLICT(engine_kind_id, name) DO UPDATE SET value = excluded.value",
            params![env.engine_kind_id, env.name, env.value],
        )?;
    }
    for (engine_kind_id, config_id) in &change.delete_config_memory {
        transaction.execute(
            "DELETE FROM agent_acp_config_memory WHERE engine_kind_id = ?1 AND config_id = ?2",
            params![engine_kind_id, config_id],
        )?;
    }
    for memory in &change.put_config_memory {
        transaction.execute(
            "INSERT INTO agent_acp_config_memory(engine_kind_id, config_id, value_id, position)
             VALUES (?1, ?2, ?3, (SELECT COALESCE(MAX(position), -1) + 1
                                    FROM agent_acp_config_memory WHERE engine_kind_id = ?1))
             ON CONFLICT(engine_kind_id, config_id) DO UPDATE SET value_id = excluded.value_id",
            params![memory.engine_kind_id, memory.config_id, memory.value_id],
        )?;
    }
    for id in &change.delete_profiles {
        transaction.execute("DELETE FROM agent_profile WHERE id = ?1", [id])?;
    }
    for profile in &change.put_profiles {
        transaction.execute(
            "INSERT INTO agent_profile(id, kind_id, label, command, workspace_dir, position)
             VALUES (?1, ?2, ?3, ?4, ?5, (SELECT COALESCE(MAX(position), -1) + 1 FROM agent_profile))
             ON CONFLICT(id) DO UPDATE SET
               kind_id = excluded.kind_id,
               label = excluded.label,
               command = excluded.command,
               workspace_dir = excluded.workspace_dir",
            params![
                profile.id,
                profile.kind_id,
                profile.label,
                profile.command,
                profile.workspace_dir,
            ],
        )?;
        transaction.execute(
            "DELETE FROM agent_profile_env WHERE profile_id = ?1",
            [&profile.id],
        )?;
        for var in &profile.env {
            transaction.execute(
                "INSERT INTO agent_profile_env(profile_id, name, value) VALUES (?1, ?2, ?3)",
                params![profile.id, var.name, var.value],
            )?;
        }
    }
    Ok(())
}

pub(crate) fn insert_agent_definition(
    transaction: &Transaction<'_>,
    agent: &AgentDefinitionRecord,
) -> Result<(), StoreError> {
    transaction.execute(
        "INSERT INTO agent_definition(
               id, name, description, engine_kind_id, prompt, plugins_json,
               mcp_servers_json, context_folders_json, context_links_json,
               model_provider, model_id, memory_enabled, position
             ) VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10, ?11, ?12,
                       (SELECT COALESCE(MAX(position), -1) + 1 FROM agent_definition))",
        params![
            agent.id,
            agent.name,
            agent.description,
            agent.engine_kind_id,
            agent.prompt,
            &agent.plugins_json,
            &agent.mcp_servers_json,
            &agent.context_folders_json,
            &agent.context_links_json,
            agent.model_provider,
            agent.model_id,
            agent.memory_enabled,
        ],
    )?;
    Ok(())
}

pub(crate) fn update_agent_definition(
    transaction: &Transaction<'_>,
    agent: &AgentDefinitionRecord,
) -> Result<bool, StoreError> {
    let changed = transaction.execute(
        "UPDATE agent_definition
             SET name = ?1,
                 description = ?2,
                 engine_kind_id = ?3,
                 prompt = ?4,
                 plugins_json = ?5,
                 mcp_servers_json = ?6,
                 context_folders_json = ?7,
                 context_links_json = ?8,
                 model_provider = ?9,
                 model_id = ?10,
                 memory_enabled = ?11
           WHERE id = ?12",
        params![
            agent.name,
            agent.description,
            agent.engine_kind_id,
            agent.prompt,
            &agent.plugins_json,
            &agent.mcp_servers_json,
            &agent.context_folders_json,
            &agent.context_links_json,
            agent.model_provider,
            agent.model_id,
            agent.memory_enabled,
            agent.id,
        ],
    )?;
    Ok(changed > 0)
}

pub(crate) fn delete_agent_definition(
    transaction: &Transaction<'_>,
    id: &str,
) -> Result<bool, StoreError> {
    let changed = transaction.execute("DELETE FROM agent_definition WHERE id = ?1", [id])?;
    Ok(changed > 0)
}

pub(crate) fn read_published_session_snapshot(
    connection: &Connection,
) -> Result<Option<PublishedSessionSnapshot>, StoreError> {
    let mut statement = connection.prepare(
        "SELECT id, cwd, launch, provider, conversation_id, title, phase, phase_since,
                    updated_at, structured_events, turn_events, agent_event_version, tokens_used,
                    branch, dirty_files_json, cli_exited
             FROM published_session ORDER BY id",
    )?;
    let rows = statement.query_map([], |row| {
        Ok(PublishedSessionRecord {
            id: row.get(0)?,
            cwd: row.get(1)?,
            launch: row.get(2)?,
            provider: row.get(3)?,
            conversation_id: row.get(4)?,
            title: row.get(5)?,
            phase: row.get(6)?,
            phase_since: row.get(7)?,
            updated_at: row.get(8)?,
            structured_events: row.get::<_, i64>(9)? != 0,
            turn_events: row.get::<_, i64>(10)? != 0,
            agent_event_version: row.get(11)?,
            tokens_used: row.get(12)?,
            branch: row.get(13)?,
            dirty_files_json: row.get(14)?,
            cli_exited: row.get::<_, i64>(15)? != 0,
        })
    })?;
    let sessions = rows.collect::<Result<Vec<_>, _>>()?;
    if sessions.is_empty() {
        return Ok(None);
    }
    Ok(Some(PublishedSessionSnapshot {
        version: 1,
        sessions,
    }))
}

pub(crate) fn write_published_session_snapshot(
    transaction: &Transaction<'_>,
    snapshot: &PublishedSessionSnapshot,
) -> Result<(), StoreError> {
    transaction.execute("DELETE FROM published_session", [])?;
    for session in &snapshot.sessions {
        transaction.execute(
            "INSERT INTO published_session(
                   id, cwd, launch, provider, conversation_id, title, phase, phase_since,
                   updated_at, structured_events, turn_events, agent_event_version, tokens_used,
                   branch, dirty_files_json, cli_exited
                 ) VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10, ?11, ?12, ?13, ?14, ?15, ?16)",
            params![
                session.id,
                session.cwd.as_deref(),
                session.launch.as_deref(),
                session.provider.as_deref(),
                session.conversation_id.as_deref(),
                session.title.as_deref(),
                session.phase,
                session.phase_since,
                session.updated_at,
                i64::from(session.structured_events),
                i64::from(session.turn_events),
                session.agent_event_version,
                session.tokens_used,
                session.branch.as_deref(),
                &session.dirty_files_json,
                i64::from(session.cli_exited),
            ],
        )?;
    }
    Ok(())
}

fn query_env(connection: &Connection) -> Result<Vec<AgentAcpEnvRecord>, StoreError> {
    let mut statement = connection.prepare(
        "SELECT engine_kind_id, name, value
             FROM agent_acp_env ORDER BY engine_kind_id, name",
    )?;
    let rows = statement.query_map([], |row| {
        Ok(AgentAcpEnvRecord {
            engine_kind_id: row.get(0)?,
            name: row.get(1)?,
            value: row.get(2)?,
        })
    })?;
    rows.collect::<Result<Vec<_>, _>>()
        .map_err(StoreError::from)
}

fn query_config_memory(
    connection: &Connection,
) -> Result<Vec<AgentAcpConfigMemoryRecord>, StoreError> {
    let mut statement = connection.prepare(
        "SELECT engine_kind_id, config_id, value_id FROM agent_acp_config_memory
             ORDER BY engine_kind_id, position",
    )?;
    let rows = statement.query_map([], |row| {
        Ok(AgentAcpConfigMemoryRecord {
            engine_kind_id: row.get(0)?,
            config_id: row.get(1)?,
            value_id: row.get(2)?,
        })
    })?;
    rows.collect::<Result<Vec<_>, _>>()
        .map_err(StoreError::from)
}

const AGENT_DEFINITION_COLUMNS: &str =
    "id, name, description, engine_kind_id, prompt, plugins_json, mcp_servers_json,
     context_folders_json, context_links_json, model_provider, model_id, memory_enabled";

fn agent_definition_from_row(row: &rusqlite::Row<'_>) -> rusqlite::Result<AgentDefinitionRecord> {
    Ok(AgentDefinitionRecord {
        id: row.get(0)?,
        name: row.get(1)?,
        description: row.get(2)?,
        engine_kind_id: row.get(3)?,
        prompt: row.get(4)?,
        plugins_json: row.get(5)?,
        mcp_servers_json: row.get(6)?,
        context_folders_json: row.get(7)?,
        context_links_json: row.get(8)?,
        model_provider: row.get(9)?,
        model_id: row.get(10)?,
        memory_enabled: row.get(11)?,
    })
}

fn query_agents(connection: &Connection) -> Result<Vec<AgentDefinitionRecord>, StoreError> {
    let mut statement = connection.prepare(&format!(
        "SELECT {AGENT_DEFINITION_COLUMNS} FROM agent_definition ORDER BY position"
    ))?;
    let rows = statement.query_map([], agent_definition_from_row)?;
    rows.collect::<Result<Vec<_>, _>>()
        .map_err(StoreError::from)
}

pub(crate) fn query_agent_definition(
    connection: &Connection,
    id: &str,
) -> Result<Option<AgentDefinitionRecord>, StoreError> {
    connection
        .query_row(
            &format!("SELECT {AGENT_DEFINITION_COLUMNS} FROM agent_definition WHERE id = ?1"),
            [id],
            agent_definition_from_row,
        )
        .optional()
        .map_err(StoreError::from)
}

fn query_profiles(connection: &Connection) -> Result<Vec<AgentProfileRecord>, StoreError> {
    let mut statement = connection.prepare(
        "SELECT id, kind_id, label, command, workspace_dir FROM agent_profile ORDER BY position",
    )?;
    let rows = statement.query_map([], |row| {
        Ok(AgentProfileRecord {
            id: row.get(0)?,
            kind_id: row.get(1)?,
            label: row.get(2)?,
            command: row.get(3)?,
            workspace_dir: row.get(4)?,
            env: Vec::new(),
        })
    })?;
    let mut profiles = rows.collect::<Result<Vec<_>, _>>()?;
    let mut statement = connection
        .prepare("SELECT name, value FROM agent_profile_env WHERE profile_id = ?1 ORDER BY name")?;
    for profile in &mut profiles {
        profile.env = statement
            .query_map([&profile.id], |row| {
                Ok(AgentProfileEnvRecord {
                    name: row.get(0)?,
                    value: row.get(1)?,
                })
            })?
            .collect::<Result<Vec<_>, _>>()?;
    }
    Ok(profiles)
}
