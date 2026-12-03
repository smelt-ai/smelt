//! Smelt-owned metadata for durable ACP history identity.
//!
//! Agent transcripts remain the authority for conversation content and their generated title.
//! This store overlays user-owned metadata that must survive closing the active workspace
//! projection：自定义标题，以及「这条历史属于哪个产品智能体」。都在主库 `smelt.sqlite3`，
//! 每次只查要的那几行。

use crate::agent_kind::HistorySourceKind;
use std::collections::HashMap;
use std::path::{Path, PathBuf};

fn store_path() -> Option<PathBuf> {
    if let Some(dir) = std::env::var_os("SMELT_SESSION_METADATA_DIR") {
        return Some(PathBuf::from(dir).join(smelt_store::DATABASE_FILE_NAME));
    }
    smelt_paths::smelt_home().map(|home| home.join(smelt_store::DATABASE_FILE_NAME))
}

fn store() -> Result<smelt_store::Store, String> {
    let path = store_path().ok_or_else(|| "can't find the home directory".to_string())?;
    crate::sqlite_state::open_sqlite_store(&path)
}

fn custom_title_on(
    store: &smelt_store::Store,
    agent: HistorySourceKind,
    profile_id: Option<&str>,
    resume_id: &str,
) -> Result<Option<String>, String> {
    Ok(store.history_title(agent.id(), profile_id.unwrap_or(""), resume_id)?)
}

fn custom_titles_on(
    store: &smelt_store::Store,
    agent: HistorySourceKind,
    profile_id: Option<&str>,
) -> Result<HashMap<String, String>, String> {
    Ok(store
        .history_titles(agent.id(), profile_id.unwrap_or(""))?
        .into_iter()
        .collect())
}

fn all_custom_titles_on(
    store: &smelt_store::Store,
) -> Result<HashMap<(String, Option<String>, String), String>, String> {
    Ok(store
        .all_history_titles()?
        .into_iter()
        .map(|entry| {
            let profile_id = (!entry.profile_id.is_empty()).then_some(entry.profile_id);
            (
                (entry.agent, profile_id, entry.resume_id),
                entry.custom_title,
            )
        })
        .collect())
}

fn set_custom_title_on(
    store: &smelt_store::Store,
    agent: HistorySourceKind,
    profile_id: Option<&str>,
    resume_id: &str,
    custom_title: Option<&str>,
) -> Result<(), String> {
    // 和工作区目录同一个事务推进版本号：侧栏里这段对话的名字按它现算。
    store.set_workspace_history_title(agent.id(), profile_id, resume_id, custom_title)?;
    Ok(())
}

fn agent_definition_id_on(
    store: &smelt_store::Store,
    agent: HistorySourceKind,
    profile_id: Option<&str>,
    resume_id: &str,
) -> Result<Option<String>, String> {
    let resume_id = resume_id.trim();
    if resume_id.is_empty() {
        return Ok(None);
    }
    Ok(store
        .history_agent_binding(agent.id(), profile_id.unwrap_or(""), resume_id)?
        .map(|id| id.trim().to_string())
        .filter(|id| !id.is_empty()))
}

fn agent_definition_ids_on(
    store: &smelt_store::Store,
    agent: HistorySourceKind,
    profile_id: Option<&str>,
) -> Result<HashMap<String, String>, String> {
    Ok(store
        .history_agent_bindings(agent.id(), profile_id.unwrap_or(""))?
        .into_iter()
        .filter(|(_, id)| !id.trim().is_empty())
        .collect())
}

/// Return the Smelt user title for one agent history session, if the user assigned one.
pub fn custom_title(
    agent: HistorySourceKind,
    profile_id: Option<&str>,
    resume_id: &str,
) -> Option<String> {
    custom_title_on(&store().ok()?, agent, profile_id, resume_id)
        .ok()
        .flatten()
}

/// All Smelt user titles for one agent/profile history namespace.
pub fn custom_titles(
    agent: HistorySourceKind,
    profile_id: Option<&str>,
) -> HashMap<String, String> {
    store()
        .and_then(|store| custom_titles_on(&store, agent, profile_id))
        .unwrap_or_default()
}

/// All Smelt user titles across every agent/profile namespace.
///
/// 侧栏要按「当前对话」显示名字，而一个窗口里同时可能挂着多家 provider 的终端；
/// 按 (agent, profile) 逐个读会把一次渲染放大成多次存储访问，这里一次读完由
/// 调用方缓存。
pub fn all_custom_titles() -> HashMap<(String, Option<String>, String), String> {
    store()
        .and_then(|store| all_custom_titles_on(&store))
        .unwrap_or_default()
}

/// Set or clear the Smelt user title for one agent history session.
pub fn set_custom_title(
    agent: HistorySourceKind,
    profile_id: Option<&str>,
    resume_id: &str,
    custom_title: Option<&str>,
) -> Result<(), String> {
    set_custom_title_on(&store()?, agent, profile_id, resume_id, custom_title)
}

/// 查这条历史会话是否绑过产品智能体。
pub fn agent_definition_id(
    agent: HistorySourceKind,
    profile_id: Option<&str>,
    resume_id: &str,
) -> Option<String> {
    agent_definition_id_on(&store().ok()?, agent, profile_id, resume_id)
        .ok()
        .flatten()
}

/// 一次读出某引擎/某 profile 下全部历史会话的智能体绑定，供历史列表贴标签。
pub fn agent_definition_ids(
    agent: HistorySourceKind,
    profile_id: Option<&str>,
) -> HashMap<String, String> {
    store()
        .and_then(|store| agent_definition_ids_on(&store, agent, profile_id))
        .unwrap_or_default()
}

/// 历史续接要用的智能体 id：space 目录优先，否则查 `resume_id` 绑定。
pub fn resume_agent_definition_id(
    cwd: &Path,
    agent: HistorySourceKind,
    profile_id: Option<&str>,
    resume_id: &str,
) -> Option<String> {
    crate::agent_definition_store::agent_definition_id_for_space(cwd)
        .or_else(|| agent_definition_id(agent, profile_id, resume_id))
}

#[cfg(test)]
mod tests {
    use super::*;
    /// 测试沿用 ACP 种类书写，这里取它们对应的历史来源身份。
    use crate::agent_kind::ConversationAgentKind as Acp;

    fn temp_store() -> (tempfile::TempDir, smelt_store::Store) {
        let dir = tempfile::tempdir().unwrap();
        let store =
            smelt_store::Store::open_or_create(dir.path().join(smelt_store::DATABASE_FILE_NAME))
                .unwrap();
        (dir, store)
    }

    #[test]
    fn titles_are_scoped_by_agent_profile_and_resume_id() {
        let (_dir, store) = temp_store();
        let codex = HistorySourceKind::from(Acp::Codex);
        set_custom_title_on(&store, codex, Some("work"), "session-1", Some("人工名称")).unwrap();

        assert_eq!(
            custom_title_on(&store, codex, Some("work"), "session-1")
                .unwrap()
                .as_deref(),
            Some("人工名称")
        );
        assert_eq!(
            custom_title_on(&store, codex, None, "session-1").unwrap(),
            None
        );
        assert_eq!(
            custom_title_on(
                &store,
                HistorySourceKind::from(Acp::Claude),
                Some("work"),
                "session-1"
            )
            .unwrap(),
            None
        );
        assert_eq!(
            custom_titles_on(&store, codex, Some("work"))
                .unwrap()
                .get("session-1")
                .map(String::as_str),
            Some("人工名称")
        );
    }

    #[test]
    fn clearing_a_title_removes_the_overlay() {
        let (_dir, store) = temp_store();
        let claude = HistorySourceKind::from(Acp::Claude);
        set_custom_title_on(&store, claude, None, "session-1", Some("旧名称")).unwrap();
        set_custom_title_on(&store, claude, None, "session-1", None).unwrap();

        assert_eq!(
            custom_title_on(&store, claude, None, "session-1").unwrap(),
            None
        );
    }

    #[test]
    fn bulk_read_returns_every_namespace() {
        let (_dir, store) = temp_store();
        assert!(all_custom_titles_on(&store).unwrap().is_empty());

        let codex = HistorySourceKind::from(Acp::Codex);
        let claude = HistorySourceKind::from(Acp::Claude);
        set_custom_title_on(&store, codex, Some("work"), "s1", Some("甲")).unwrap();
        set_custom_title_on(&store, claude, None, "s1", Some("乙")).unwrap();

        let all = all_custom_titles_on(&store).unwrap();
        assert_eq!(all.len(), 2, "同一个 resume id 在不同 agent 下必须各自成键");
        assert_eq!(
            all.get(&(
                codex.id().to_string(),
                Some("work".to_string()),
                "s1".to_string()
            ))
            .map(String::as_str),
            Some("甲")
        );
        assert_eq!(
            all.get(&(claude.id().to_string(), None, "s1".to_string()))
                .map(String::as_str),
            Some("乙")
        );
    }

    /// 绑定由工作区目录写对话细节时推出来（见 smelt-store）；这里只读。
    fn seed_binding(dir: &Path, agent: &str, profile_id: &str, resume_id: &str, id: &str) {
        rusqlite::Connection::open(dir.join(smelt_store::DATABASE_FILE_NAME))
            .unwrap()
            .execute(
                "INSERT INTO history_agent_binding(agent, profile_id, resume_id, agent_definition_id)
                 VALUES (?1, ?2, ?3, ?4)",
                [agent, profile_id, resume_id, id],
            )
            .unwrap();
    }

    #[test]
    fn agent_bindings_are_scoped_by_agent_profile_and_resume_id() {
        let (dir, store) = temp_store();
        let pi = HistorySourceKind::from(Acp::Pi);
        seed_binding(dir.path(), pi.id(), "", "session-1", "writer");
        seed_binding(dir.path(), pi.id(), "work", "session-1", "quant");

        assert_eq!(
            agent_definition_id_on(&store, pi, None, "session-1").unwrap(),
            Some("writer".to_string())
        );
        assert_eq!(
            agent_definition_id_on(&store, pi, Some("work"), "session-1").unwrap(),
            Some("quant".to_string())
        );
        assert_eq!(
            agent_definition_id_on(
                &store,
                HistorySourceKind::from(Acp::Claude),
                None,
                "session-1"
            )
            .unwrap(),
            None
        );
        assert_eq!(
            agent_definition_id_on(&store, pi, None, "  ").unwrap(),
            None,
            "空 id 不查"
        );
        assert_eq!(
            agent_definition_ids_on(&store, pi, None)
                .unwrap()
                .get("session-1"),
            Some(&"writer".to_string())
        );
        assert_eq!(
            agent_definition_ids_on(&store, pi, Some("work"))
                .unwrap()
                .get("session-1"),
            Some(&"quant".to_string())
        );
    }
}
