//! 运行时那份智能体宿主配置：各家 CLI 的环境变量、配置记忆、自定义 Agent
//! （profile）、hook 与跨会话消息开关、智能体定义。`agent.host.*` 控制方法背后的实现。
//!
//! 这些都跟着运行时那台机器走（CLI 装在哪、profile 目录在哪），所以由运行时持有；
//! 客户端只缓存一份，修改以「这次改了什么」提交，这里只写改了的那几行。
//! 通知开关属于客户端，不在这里。

pub use smelt_model::agent_host::*;

use std::collections::BTreeMap;

use crate::agent_kind::{AcpProfile, ConversationAgentKind};

fn from_config(config: smelt_store::AgentConfig) -> AgentHostSettings {
    let agents = crate::agent_definition_store::agent_definitions_from_config(&config);
    let mut env: BTreeMap<String, BTreeMap<String, String>> = BTreeMap::new();
    for record in config.env {
        env.entry(record.engine_kind_id)
            .or_default()
            .insert(record.name, record.value);
    }
    let mut config_memory: BTreeMap<String, Vec<(String, String)>> = BTreeMap::new();
    for record in config.config_memory {
        // 库里可能还留着改规则前记下的 Pi 模型 / 推理档位，不读出来。
        if ConversationAgentKind::from_id(&record.engine_kind_id)
            .is_some_and(|agent| !agent.remembers_config(&record.config_id))
        {
            continue;
        }
        config_memory
            .entry(record.engine_kind_id)
            .or_default()
            .push((record.config_id, record.value_id));
    }
    AgentHostSettings {
        hooks_enabled: config.agent_hooks_enabled,
        commands: Default::default(),
        env,
        config_memory,
        profiles: config
            .profiles
            .into_iter()
            .map(profile_from_record)
            .collect(),
        agents,
        default_conversation_agent: None,
        agent_spaces_root: None,
    }
}

/// 这次修改改了哪些偏好行。只比 `before` / `after`：库里别处同期改的行不在里面，
/// 也就不会被盖掉。智能体定义另走字段级合并，不在这里。
fn prefs_change(
    before: &AgentHostSettings,
    after: &AgentHostSettings,
) -> smelt_store::AgentPrefsChange {
    fn env_rows(settings: &AgentHostSettings) -> Vec<((String, String), String)> {
        settings
            .env
            .iter()
            .flat_map(|(engine, vars)| {
                vars.iter()
                    .map(|(name, value)| ((engine.clone(), name.clone()), value.clone()))
            })
            .collect()
    }
    fn memory_rows(settings: &AgentHostSettings) -> Vec<((String, String), String)> {
        settings
            .config_memory
            .iter()
            .flat_map(|(engine, pairs)| {
                pairs
                    .iter()
                    .map(|(config, value)| ((engine.clone(), config.clone()), value.clone()))
            })
            .collect()
    }
    fn profile_rows(settings: &AgentHostSettings) -> Vec<(String, AcpProfile)> {
        settings
            .profiles
            .iter()
            .map(|profile| (profile.id.clone(), profile.clone()))
            .collect()
    }
    let (put_env, delete_env) = changed_rows(&env_rows(before), &env_rows(after));
    let (put_memory, delete_config_memory) =
        changed_rows(&memory_rows(before), &memory_rows(after));
    let (put_profiles, delete_profiles) = changed_rows(&profile_rows(before), &profile_rows(after));
    smelt_store::AgentPrefsChange {
        hooks_enabled: (before.hooks_enabled != after.hooks_enabled).then_some(after.hooks_enabled),
        put_env: put_env
            .into_iter()
            .map(
                |((engine_kind_id, name), value)| smelt_store::AgentAcpEnvRecord {
                    engine_kind_id,
                    name,
                    value,
                },
            )
            .collect(),
        delete_env,
        put_config_memory: put_memory
            .into_iter()
            .map(|((engine_kind_id, config_id), value_id)| {
                smelt_store::AgentAcpConfigMemoryRecord {
                    engine_kind_id,
                    config_id,
                    value_id,
                }
            })
            .collect(),
        delete_config_memory,
        put_profiles: put_profiles
            .into_iter()
            .map(|(_, profile)| profile_record(profile))
            .collect(),
        delete_profiles,
    }
}

/// 两份清单之间改了的行，按 `after` 的顺序：新增或改了值的要写，`after` 里没了的要删。
fn changed_rows<K: Clone + PartialEq, V: Clone + PartialEq>(
    before: &[(K, V)],
    after: &[(K, V)],
) -> (Vec<(K, V)>, Vec<K>) {
    let find = |rows: &[(K, V)], key: &K| {
        rows.iter()
            .find(|(candidate, _)| candidate == key)
            .map(|(_, value)| value.clone())
    };
    let put = after
        .iter()
        .filter(|(key, value)| find(before, key).as_ref() != Some(value))
        .cloned()
        .collect();
    let delete = before
        .iter()
        .filter(|(key, _)| find(after, key).is_none())
        .map(|(key, _)| key.clone())
        .collect();
    (put, delete)
}

fn profile_record(profile: AcpProfile) -> smelt_store::AgentProfileRecord {
    smelt_store::AgentProfileRecord {
        id: profile.id,
        kind_id: profile.kind_id,
        label: profile.label,
        command: profile.command,
        workspace_dir: profile.workspace_dir,
        env: profile
            .env
            .into_iter()
            .map(|(name, value)| smelt_store::AgentProfileEnvRecord { name, value })
            .collect(),
    }
}

pub(crate) fn profile_from_record(profile: smelt_store::AgentProfileRecord) -> AcpProfile {
    AcpProfile {
        id: profile.id,
        kind_id: profile.kind_id,
        label: profile.label,
        command: profile.command,
        env: profile
            .env
            .into_iter()
            .map(|var| (var.name, var.value))
            .collect(),
        workspace_dir: profile.workspace_dir,
    }
}

fn store() -> Result<smelt_store::Store, String> {
    crate::sqlite_state::default_sqlite_store()
}

/// 读取整份配置。
pub fn load() -> Result<AgentHostSettings, String> {
    load_on(&store()?)
}

fn load_on(store: &smelt_store::Store) -> Result<AgentHostSettings, String> {
    let mut settings = from_config(store.agent_config().map_err(|e| e.to_string())?);
    settings.default_conversation_agent = crate::default_conversation::load_on(store);
    settings.agent_spaces_root = smelt_model::agent_paths::agent_spaces_root()
        .and_then(|root| root.to_str().map(str::to_owned));
    Ok(settings)
}

/// 只写客户端这次真正改了的行，返回写完后的整份配置：别的客户端、CLI、Control API
/// 同期的修改不会被这次覆盖。
pub fn apply_edit(edit: &AgentHostEdit) -> Result<AgentHostSettings, String> {
    apply_edit_on(&store()?, edit)
}

fn apply_edit_on(
    store: &smelt_store::Store,
    edit: &AgentHostEdit,
) -> Result<AgentHostSettings, String> {
    let (before, after) = (&edit.before, &edit.after);
    store
        .apply_agent_prefs_change(&prefs_change(before, after))
        .map_err(|e| e.to_string())?;
    crate::agent_definition_store::sync_agent_definitions_on(store, &before.agents, &after.agents)
        .map_err(|e| e.to_string())?;
    if before.default_conversation_agent != after.default_conversation_agent {
        crate::default_conversation::store_on(store, after.default_conversation_agent.as_deref())?;
    }
    load_on(store)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn temp_store() -> (tempfile::TempDir, smelt_store::Store) {
        let dir = tempfile::tempdir().unwrap();
        let store =
            smelt_store::Store::open_or_create(dir.path().join(smelt_store::DATABASE_FILE_NAME))
                .unwrap();
        (dir, store)
    }

    /// 按客户端手里的那份（可能已经旧了）改一处并提交。
    fn edit(
        store: &smelt_store::Store,
        before: &AgentHostSettings,
        change: impl FnOnce(&mut AgentHostSettings),
    ) -> AgentHostSettings {
        let mut after = before.clone();
        change(&mut after);
        apply_edit_on(
            store,
            &AgentHostEdit {
                before: before.clone(),
                after,
            },
        )
        .unwrap()
    }

    fn profile(id: &str, label: &str) -> AcpProfile {
        AcpProfile {
            id: id.into(),
            kind_id: "claude".into(),
            label: label.into(),
            command: String::new(),
            env: BTreeMap::from([("K".into(), format!("{id}-env"))]),
            workspace_dir: format!("~/.claude-{id}"),
        }
    }

    /// 别的客户端改了 A，我拿着改之前的那份改了 B：两处都在，谁也没覆盖谁。
    #[test]
    fn edits_only_write_the_rows_this_client_changed() {
        let (_dir, store) = temp_store();
        let stale = load_on(&store).unwrap();
        edit(&store, &stale, |theirs| {
            theirs.hooks_enabled = false;
            theirs.env.insert(
                "codex".into(),
                BTreeMap::from([("T".into(), "theirs".into())]),
            );
        });

        let merged = edit(&store, &stale, |mine| {
            mine.env.insert(
                "claude".into(),
                BTreeMap::from([("M".into(), "mine".into())]),
            );
        });

        assert_eq!(merged.env["codex"]["T"], "theirs");
        assert_eq!(merged.env["claude"]["M"], "mine");
        assert!(!merged.hooks_enabled, "没改的开关保留别人的值");
        assert_eq!(load_on(&store).unwrap(), merged);
    }

    /// 同一家的环境变量按变量各自成行：两边各改一个，不会整家互相覆盖。
    #[test]
    fn env_vars_of_one_agent_merge_per_variable() {
        let (_dir, store) = temp_store();
        let seeded = edit(&store, &load_on(&store).unwrap(), |settings| {
            settings.env.insert(
                "claude".into(),
                BTreeMap::from([("A".into(), "1".into()), ("B".into(), "1".into())]),
            );
        });
        edit(&store, &seeded, |theirs| {
            theirs
                .env
                .get_mut("claude")
                .unwrap()
                .insert("A".into(), "theirs".into());
        });
        let merged = edit(&store, &seeded, |mine| {
            mine.env.get_mut("claude").unwrap().remove("B");
        });

        assert_eq!(
            merged.env["claude"],
            BTreeMap::from([("A".into(), "theirs".into())])
        );
    }

    #[test]
    fn removing_the_last_var_removes_the_agent_entry() {
        let (_dir, store) = temp_store();
        let seeded = edit(&store, &load_on(&store).unwrap(), |settings| {
            settings
                .env
                .insert("claude".into(), BTreeMap::from([("A".into(), "1".into())]));
        });
        let merged = edit(&store, &seeded, |settings| {
            settings.env.remove("claude");
        });

        assert!(!merged.env.contains_key("claude"));
    }

    /// 改名就地替换，删掉的移除，别人加的保留，新加的追加；profile 自己的环境变量跟着走。
    #[test]
    fn profiles_merge_by_id() {
        let (_dir, store) = temp_store();
        let seeded = edit(&store, &load_on(&store).unwrap(), |settings| {
            settings.profiles = vec![profile("a", "A"), profile("b", "B")];
        });
        edit(&store, &seeded, |theirs| {
            theirs.profiles.push(profile("c", "theirs"))
        });

        let merged = edit(&store, &seeded, |mine| {
            mine.profiles = vec![profile("a", "A renamed"), profile("d", "D")];
        });

        assert_eq!(
            merged.profiles,
            vec![
                profile("a", "A renamed"),
                profile("c", "theirs"),
                profile("d", "D")
            ]
        );
    }

    /// 改了的配置记忆留在原位，新记的排在后面：恢复时按这个顺序逐项设置。
    #[test]
    fn config_memory_keeps_its_order() {
        let (_dir, store) = temp_store();
        let pair = |config: &str, value: &str| (config.to_string(), value.to_string());
        let seeded = edit(&store, &load_on(&store).unwrap(), |settings| {
            settings.config_memory.insert(
                "codex".into(),
                vec![pair("model", "gpt-5.6"), pair("reasoning_effort", "high")],
            );
        });
        let merged = edit(&store, &seeded, |settings| {
            settings.config_memory.insert(
                "codex".into(),
                vec![
                    pair("model", "gpt-5.7"),
                    pair("reasoning_effort", "high"),
                    pair("mode", "auto"),
                ],
            );
        });

        assert_eq!(
            merged.config_memory["codex"],
            vec![
                pair("model", "gpt-5.7"),
                pair("reasoning_effort", "high"),
                pair("mode", "auto")
            ]
        );
    }

    /// 库里留着改规则前记下的 Pi 模型 / 推理档位：读出来就没有，否则新 Pi 对话还会先按
    /// `settings.json` 起、再被改成这条旧选择。
    #[test]
    fn stale_pi_model_memory_is_not_loaded() {
        let (_dir, store) = temp_store();
        let memory =
            |agent: &str, config: &str, value: &str| smelt_store::AgentAcpConfigMemoryRecord {
                engine_kind_id: agent.into(),
                config_id: config.into(),
                value_id: value.into(),
            };
        store
            .apply_agent_prefs_change(&smelt_store::AgentPrefsChange {
                put_config_memory: vec![
                    memory(
                        "pi",
                        "model",
                        "commandcode/deepseek/deepseek-v4.1-flash-fast",
                    ),
                    memory("pi", "thought_level", "max"),
                    memory("pi", "mode", "bypassPermissions"),
                    memory("codex", "model", "gpt-5.6"),
                ],
                ..Default::default()
            })
            .unwrap();

        let loaded = load_on(&store).unwrap();
        assert_eq!(
            loaded.config_memory["pi"],
            vec![("mode".to_string(), "bypassPermissions".to_string())]
        );
        assert_eq!(
            loaded.config_memory["codex"],
            vec![("model".to_string(), "gpt-5.6".to_string())]
        );
    }
}
