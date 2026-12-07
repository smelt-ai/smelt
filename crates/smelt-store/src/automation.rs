//! 自动化：定义、调度状态、Run 和元数据。触发器、动作等嵌套配置仍以 JSON 字节放在对应列。
//!
//! 运行时启动时整域读一次，之后每次改动只写动过的行；行与行之间的约束（主键、外键、
//! 同一会话只挂一个未释放的 Run）交给表结构。

use crate::{
    AutomationChange, AutomationRecord, AutomationRows, AutomationRunRecord, AutomationStateRecord,
    StoreError,
};
use rusqlite::{Connection, OptionalExtension, Row, Transaction, params};

const AUTOMATION_COLUMNS: &str =
    "id, name, enabled, workspace_dir, trigger_json, action_json, sinks_json";

const RUN_COLUMNS: &str = "id, automation_id, source, status, created_at, scheduled_for,
     started_at, delivery_attempt_at, delivery_attempts, finished_at, session_id,
     provider_session_id, output, error, runtime_released_at, context_json, error_code";

pub(crate) fn read_automation_rows(connection: &Connection) -> Result<AutomationRows, StoreError> {
    let states = {
        let mut statement = connection.prepare(
            "SELECT automation_id, next_run_at, last_run_id
                 FROM automation_state ORDER BY automation_id",
        )?;
        statement
            .query_map([], |row| {
                Ok(AutomationStateRecord {
                    automation_id: row.get(0)?,
                    next_run_at: row.get(1)?,
                    last_run_id: row.get(2)?,
                })
            })?
            .collect::<Result<Vec<_>, _>>()?
    };
    let runs = {
        let mut statement = connection.prepare(&format!(
            "SELECT {RUN_COLUMNS} FROM automation_run ORDER BY created_at, id"
        ))?;
        statement
            .query_map([], run_from_row)?
            .collect::<Result<Vec<_>, _>>()?
    };
    Ok(AutomationRows {
        store_id: meta(connection, "store_id")?.unwrap_or_default(),
        revision: meta(connection, "revision")?
            .and_then(|value| value.parse().ok())
            .unwrap_or(0),
        timezone_fingerprint: meta(connection, "timezone_fingerprint")?.unwrap_or_default(),
        automations: read_automations(connection)?,
        states,
        runs,
    })
}

pub(crate) fn read_automations(
    connection: &Connection,
) -> Result<Vec<AutomationRecord>, StoreError> {
    let mut statement = connection.prepare(&format!(
        "SELECT {AUTOMATION_COLUMNS} FROM automation ORDER BY position"
    ))?;
    statement
        .query_map([], |row| {
            Ok(AutomationRecord {
                id: row.get(0)?,
                name: row.get(1)?,
                enabled: row.get::<_, i64>(2)? != 0,
                workspace_dir: row.get(3)?,
                trigger_json: row.get(4)?,
                action_json: row.get(5)?,
                sinks_json: row.get(6)?,
            })
        })?
        .collect::<Result<Vec<_>, _>>()
        .map_err(StoreError::from)
}

pub(crate) fn read_automation_run(
    connection: &Connection,
    run_id: &str,
) -> Result<Option<AutomationRunRecord>, StoreError> {
    connection
        .query_row(
            &format!("SELECT {RUN_COLUMNS} FROM automation_run WHERE id = ?1"),
            [run_id],
            run_from_row,
        )
        .optional()
        .map_err(StoreError::from)
}

fn run_from_row(row: &Row<'_>) -> rusqlite::Result<AutomationRunRecord> {
    Ok(AutomationRunRecord {
        id: row.get(0)?,
        automation_id: row.get(1)?,
        source: row.get(2)?,
        status: row.get(3)?,
        created_at: row.get(4)?,
        scheduled_for: row.get(5)?,
        started_at: row.get(6)?,
        delivery_attempt_at: row.get(7)?,
        delivery_attempts: row.get(8)?,
        finished_at: row.get(9)?,
        session_id: row.get(10)?,
        provider_session_id: row.get(11)?,
        output: row.get(12)?,
        error: row.get(13)?,
        runtime_released_at: row.get(14)?,
        context_json: row.get(15)?,
        error_code: row.get(16)?,
    })
}

/// 先删后写：删 Run 和自动化（级联带走状态、Run、对话存档），再按「自动化 → Run → 状态」
/// 的引用顺序写，外键在每条语句上就能对上。新自动化排在最后，已有的保持原位。
pub(crate) fn apply_automation_change(
    transaction: &Transaction<'_>,
    change: &AutomationChange,
) -> Result<(), StoreError> {
    for run_id in &change.delete_runs {
        transaction.execute("DELETE FROM automation_run WHERE id = ?1", [run_id])?;
    }
    for automation_id in &change.delete_automations {
        transaction.execute("DELETE FROM automation WHERE id = ?1", [automation_id])?;
    }
    for automation_id in &change.delete_states {
        transaction.execute(
            "DELETE FROM automation_state WHERE automation_id = ?1",
            [automation_id],
        )?;
    }
    for automation in &change.put_automations {
        transaction.execute(
            "INSERT INTO automation(
                   id, name, enabled, workspace_dir, position, trigger_json, action_json, sinks_json
                 ) VALUES (
                   ?1, ?2, ?3, ?4, (SELECT COALESCE(MAX(position), -1) + 1 FROM automation),
                   ?5, ?6, ?7
                 )
                 ON CONFLICT(id) DO UPDATE SET
                   name = excluded.name,
                   enabled = excluded.enabled,
                   workspace_dir = excluded.workspace_dir,
                   trigger_json = excluded.trigger_json,
                   action_json = excluded.action_json,
                   sinks_json = excluded.sinks_json",
            params![
                automation.id,
                automation.name,
                automation.enabled,
                automation.workspace_dir.as_deref(),
                &automation.trigger_json,
                &automation.action_json,
                &automation.sinks_json,
            ],
        )?;
    }
    for run in &change.put_runs {
        transaction.execute(
            &format!(
                "INSERT INTO automation_run({RUN_COLUMNS})
                 VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10, ?11, ?12, ?13, ?14, ?15, ?16,
                   ?17)
                 ON CONFLICT(id) DO UPDATE SET
                   automation_id = excluded.automation_id,
                   source = excluded.source,
                   status = excluded.status,
                   created_at = excluded.created_at,
                   scheduled_for = excluded.scheduled_for,
                   started_at = excluded.started_at,
                   delivery_attempt_at = excluded.delivery_attempt_at,
                   delivery_attempts = excluded.delivery_attempts,
                   finished_at = excluded.finished_at,
                   session_id = excluded.session_id,
                   provider_session_id = excluded.provider_session_id,
                   output = excluded.output,
                   error = excluded.error,
                   runtime_released_at = excluded.runtime_released_at,
                   context_json = excluded.context_json,
                   error_code = excluded.error_code"
            ),
            params![
                run.id,
                run.automation_id,
                run.source,
                run.status,
                run.created_at,
                run.scheduled_for,
                run.started_at,
                run.delivery_attempt_at,
                run.delivery_attempts,
                run.finished_at,
                run.session_id.as_deref(),
                run.provider_session_id.as_deref(),
                run.output.as_deref(),
                run.error.as_deref(),
                run.runtime_released_at,
                &run.context_json,
                run.error_code.as_deref(),
            ],
        )?;
    }
    for state in &change.put_states {
        transaction.execute(
            "INSERT INTO automation_state(automation_id, next_run_at, last_run_id)
                 VALUES (?1, ?2, ?3)
                 ON CONFLICT(automation_id) DO UPDATE SET
                   next_run_at = excluded.next_run_at,
                   last_run_id = excluded.last_run_id",
            params![
                state.automation_id,
                state.next_run_at,
                state.last_run_id.as_deref(),
            ],
        )?;
    }
    if let Some(store_id) = &change.store_id {
        put_meta(transaction, "store_id", store_id)?;
    }
    if let Some(revision) = change.revision {
        put_meta(transaction, "revision", &revision.to_string())?;
    }
    if let Some(fingerprint) = &change.timezone_fingerprint {
        put_meta(transaction, "timezone_fingerprint", fingerprint)?;
    }
    Ok(())
}

/// v43：飞书 / Webhook 通知目标早已从模型删除，还留着的从 `sinks_json` 里去掉。
pub(crate) fn drop_retired_sinks(transaction: &Transaction<'_>) -> Result<(), StoreError> {
    let rows = {
        let mut statement = transaction.prepare("SELECT id, sinks_json FROM automation")?;
        statement
            .query_map([], |row| {
                Ok((row.get::<_, String>(0)?, row.get::<_, Vec<u8>>(1)?))
            })?
            .collect::<Result<Vec<_>, _>>()?
    };
    for (id, raw) in rows {
        let Ok(mut sinks) = serde_json::from_slice::<Vec<serde_json::Value>>(&raw) else {
            continue;
        };
        let before = sinks.len();
        sinks.retain(|sink| {
            !matches!(
                sink.get("type").and_then(serde_json::Value::as_str),
                Some("feishu" | "webhook")
            )
        });
        if sinks.len() != before {
            transaction.execute(
                "UPDATE automation SET sinks_json = ?2 WHERE id = ?1",
                params![
                    id,
                    serde_json::to_vec(&sinks).expect("JSON values serialize")
                ],
            )?;
        }
    }
    Ok(())
}

pub(crate) fn rebuild_automation_run_transcript_fk(
    transaction: &Transaction<'_>,
) -> Result<(), StoreError> {
    let sql: Option<String> = transaction
        .query_row(
            "SELECT sql FROM sqlite_schema
             WHERE type = 'table' AND name = 'automation_run_transcript'",
            [],
            |row| row.get(0),
        )
        .optional()?;
    let Some(sql) = sql else {
        return Ok(());
    };
    if sql.to_ascii_lowercase().contains("references") {
        return Ok(());
    }
    transaction
        .execute_batch(
            "CREATE TABLE automation_run_transcript_new (
               run_id TEXT PRIMARY KEY,
               entries_json BLOB NOT NULL,
               updated_at_ms INTEGER NOT NULL
             ) WITHOUT ROWID;
             INSERT INTO automation_run_transcript_new(run_id, entries_json, updated_at_ms)
             SELECT run_id, entries_json, updated_at_ms FROM automation_run_transcript
             WHERE run_id IN (SELECT id FROM automation_run);
             DROP TABLE automation_run_transcript;
             CREATE TABLE automation_run_transcript (
               run_id TEXT PRIMARY KEY REFERENCES automation_run(id) ON DELETE CASCADE,
               entries_json BLOB NOT NULL,
               updated_at_ms INTEGER NOT NULL
             ) WITHOUT ROWID;
             INSERT INTO automation_run_transcript(run_id, entries_json, updated_at_ms)
             SELECT run_id, entries_json, updated_at_ms FROM automation_run_transcript_new;
             DROP TABLE automation_run_transcript_new;",
        )
        .map_err(StoreError::from)
}

fn put_meta(transaction: &Transaction<'_>, key: &str, value: &str) -> Result<(), StoreError> {
    transaction.execute(
        "INSERT INTO automation_meta(key, value) VALUES (?1, ?2)
             ON CONFLICT(key) DO UPDATE SET value = excluded.value",
        params![key, value],
    )?;
    Ok(())
}

fn meta(connection: &Connection, key: &str) -> Result<Option<String>, StoreError> {
    connection
        .query_row(
            "SELECT value FROM automation_meta WHERE key = ?1",
            [key],
            |row| row.get(0),
        )
        .optional()
        .map_err(StoreError::from)
}
