//! `smelt agent …`：产品智能体定义。

use crate::{OnOff, control, fail, json_id, non_empty_message, print_ok, respond, usage};
use clap::{Args, Subcommand};
use rust_i18n::t;
use smelt_model::agent_definition_store::{AgentDefinitionCreate, AgentDefinitionPatch};
use smelt_model::control_api::{
    AgentDefinitionCreateCall, AgentDefinitionDelete, AgentDefinitionGet, AgentDefinitionIdParams,
    AgentDefinitionList, AgentDefinitionUpdateCall, AgentDefinitionUpdateParams, AgentMemoryList,
    ConversationCreateForAgent, PiConfigGet,
};
use smelt_model::pi_plugin_catalog::PiPluginKind;
use smelt_model::pi_service::PiConfig;
use smelt_runtime_client::protocol::control::EmptyParams;

#[derive(Subcommand, Debug)]
pub(crate) enum AgentCommand {
    /// List saved agent definitions
    List,
    /// Show one agent definition
    Get {
        /// Agent definition id
        id: String,
    },
    /// Create a new agent definition
    Create(AgentCreateArgs),
    /// Update an existing agent definition
    Update(AgentUpdateArgs),
    /// Delete an agent definition
    Delete {
        /// Agent definition id
        id: String,
    },
    /// Show an agent's memory and shared user memory (read-only)
    Memory {
        /// Agent definition id
        id: String,
    },
    /// Start a conversation from an agent definition
    Chat {
        /// Agent definition id
        id: String,
        /// Optional first message to send right after opening the conversation
        #[arg(long, value_parser = non_empty_message)]
        message: Option<String>,
    },
}

#[derive(Args, Debug, Default)]
pub(crate) struct AgentCommonArgs {
    #[arg(long)]
    prompt: Option<String>,
    #[arg(long = "engine")]
    engine_kind_id: Option<String>,
    #[arg(long = "memory", value_enum)]
    memory: Option<OnOff>,
    /// Replace bound Pi skills (pass "" to clear)
    #[arg(long = "skill")]
    skills: Option<Vec<String>>,
    /// Replace bound Pi extensions (pass "" to clear)
    #[arg(long = "extension")]
    extensions: Option<Vec<String>>,
    /// Replace bound MCP servers (pass "" to clear)
    #[arg(long = "mcp")]
    mcp_servers: Option<Vec<String>>,
    /// Replace context folders (pass "" to clear)
    #[arg(long = "folder")]
    folders: Option<Vec<String>>,
    /// Replace context links (pass "" to clear)
    #[arg(long = "link")]
    links: Option<Vec<String>>,
    /// Model as <provider>/<model id>, or `default`
    #[arg(long, value_parser = parse_model)]
    model: Option<(String, String)>,
}

#[derive(Args, Debug)]
pub(crate) struct AgentCreateArgs {
    #[arg(long)]
    id: Option<String>,
    #[arg(long, value_parser = non_empty_name)]
    name: String,
    #[command(flatten)]
    common: AgentCommonArgs,
}

#[derive(Args, Debug)]
pub(crate) struct AgentUpdateArgs {
    /// Agent definition id
    id: String,
    #[arg(long)]
    name: Option<String>,
    #[command(flatten)]
    common: AgentCommonArgs,
}

pub(crate) fn run(command: AgentCommand) -> i32 {
    match command {
        AgentCommand::List => respond(control::<AgentDefinitionList>(EmptyParams::default()).map(
            |result| {
                let agents: Vec<_> = result.agents.into_iter().map(to_json).collect();
                serde_json::json!({ "agents": agents })
            },
        )),
        AgentCommand::Get { id } => respond(
            control::<AgentDefinitionGet>(AgentDefinitionIdParams { id })
                .map(|result| to_json(result.agent)),
        ),
        AgentCommand::Create(args) => respond(create(args)),
        AgentCommand::Update(args) => match update(args) {
            Ok(value) => print_ok(&value),
            Err(UpdateError::Usage(message)) => usage(&message),
            Err(UpdateError::Runtime(message)) => fail(&message),
        },
        AgentCommand::Delete { id } => respond(
            control::<AgentDefinitionDelete>(AgentDefinitionIdParams { id: id.clone() })
                .map(|_| json_id(&id)),
        ),
        // 只读。采纳、删除要用户在桌面上点：运行时拒绝智能体会话里发来的这两种请求。
        AgentCommand::Memory { id } => {
            respond(control::<AgentMemoryList>(AgentDefinitionIdParams { id }))
        }
        AgentCommand::Chat { id, message } => chat(&id, message),
    }
}

enum UpdateError {
    Usage(String),
    Runtime(String),
}

fn create(args: AgentCreateArgs) -> Result<serde_json::Value, String> {
    let input = create_input(args)?;
    check_bindings(&input.plugins, &input.mcp_servers, model_of(&input))?;
    control::<AgentDefinitionCreateCall>(input).map(|result| to_json(result.agent))
}

fn update(args: AgentUpdateArgs) -> Result<serde_json::Value, UpdateError> {
    let id = args.id;
    let name = args.name;
    let common = args.common;
    if name.is_none() && common.is_empty() {
        return Err(UpdateError::Usage(t!("agent.update_empty").into_owned()));
    }
    // 只对这次写了的查有没有；照抄过来的另一类是原先就绑着的，不因为目录里没了就改不动。
    let given: Vec<String> = [
        (PiPluginKind::Skill, &common.skills),
        (PiPluginKind::Extension, &common.extensions),
    ]
    .into_iter()
    .flat_map(|(kind, names)| catalog_ids(kind, names.as_deref().unwrap_or_default()))
    .collect();
    // 只写了一类时，另一类照旧，得先知道现在绑着哪些。
    let patch = patch_input(name, common, || {
        control::<AgentDefinitionGet>(AgentDefinitionIdParams { id: id.clone() })
            .map(|result| result.agent.plugins)
    })
    .map_err(UpdateError::Runtime)?;
    let model = match (&patch.model_provider, &patch.model_id) {
        (Some(provider), Some(model)) if !provider.is_empty() => Some((provider, model)),
        _ => None,
    };
    check_bindings(
        &given,
        patch.mcp_servers.as_deref().unwrap_or_default(),
        model,
    )
    .map_err(UpdateError::Runtime)?;
    control::<AgentDefinitionUpdateCall>(AgentDefinitionUpdateParams { id, patch })
        .map(|result| to_json(result.agent))
        .map_err(UpdateError::Runtime)
}

impl AgentCommonArgs {
    fn is_empty(&self) -> bool {
        self.prompt.is_none()
            && self.engine_kind_id.is_none()
            && self.memory.is_none()
            && self.skills.is_none()
            && self.extensions.is_none()
            && self.mcp_servers.is_none()
            && self.folders.is_none()
            && self.links.is_none()
            && self.model.is_none()
    }
}

/// 智能体定义转 JSON。绑着的 Pi 技能和扩展在定义里是一份 `plugins`（`<类别>:<名字>`），
/// 输出拆成 `skills` 和 `extensions` 两份名字，和 `--skill` / `--extension` 对得上。
fn to_json(value: impl serde::Serialize) -> serde_json::Value {
    let mut value = serde_json::to_value(value).unwrap_or_default();
    if let Some(object) = value.as_object_mut()
        && let Some(serde_json::Value::Array(ids)) = object.remove("plugins")
    {
        let ids: Vec<String> = ids
            .into_iter()
            .filter_map(|id| id.as_str().map(str::to_string))
            .collect();
        for kind in [PiPluginKind::Skill, PiPluginKind::Extension] {
            let prefix = format!("{}:", kind.as_str());
            let names: Vec<&str> = ids
                .iter()
                .filter_map(|id| id.strip_prefix(&prefix))
                .collect();
            object.insert(kind_key(kind).to_string(), names.into());
        }
    }
    value
}

fn kind_key(kind: PiPluginKind) -> &'static str {
    match kind {
        PiPluginKind::Skill => "skills",
        PiPluginKind::Extension => "extensions",
    }
}

fn kind_of(id: &str) -> Option<PiPluginKind> {
    [PiPluginKind::Skill, PiPluginKind::Extension]
        .into_iter()
        .find(|kind| id.starts_with(&format!("{}:", kind.as_str())))
}

/// `--skill` / `--extension` 写的名字转成目录 id；写 `""` 是清空那一类，不留空项。
fn catalog_ids(kind: PiPluginKind, names: &[String]) -> Vec<String> {
    names
        .iter()
        .map(|name| name.trim())
        .filter(|name| !name.is_empty())
        .map(|name| crate::pi::catalog_id(kind, name))
        .collect()
}

/// 改后绑着的技能和扩展。两类各自整份替换：写了哪类换哪类，没写的那类从 `current` 照抄；
/// 都没写是 `None`（不动），这时不去读 `current`。
fn merged_bindings(
    skills: Option<&[String]>,
    extensions: Option<&[String]>,
    current: impl FnOnce() -> Result<Vec<String>, String>,
) -> Result<Option<Vec<String>>, String> {
    let given = [
        (PiPluginKind::Skill, skills),
        (PiPluginKind::Extension, extensions),
    ];
    if given.iter().all(|(_, names)| names.is_none()) {
        return Ok(None);
    }
    let current = if given.iter().all(|(_, names)| names.is_some()) {
        Vec::new()
    } else {
        current()?
    };
    let mut ids = Vec::new();
    for (kind, names) in given {
        match names {
            Some(names) => ids.extend(catalog_ids(kind, names)),
            None => ids.extend(
                current
                    .iter()
                    .filter(|id| kind_of(id) == Some(kind))
                    .cloned(),
            ),
        }
    }
    Ok(Some(ids))
}

fn model_of(input: &AgentDefinitionCreate) -> Option<(&String, &String)> {
    input.model_provider.as_ref().zip(input.model_id.as_ref())
}

/// 绑定的技能和扩展、MCP 服务器、模型必须是运行时那台机器上有的。写错的 id 运行时照存，
/// 对话里就悄悄少了这项能力，所以在这里先对一遍。都没写时不去问运行时。
fn check_bindings(
    plugins: &[String],
    mcp_servers: &[String],
    model: Option<(&String, &String)>,
) -> Result<(), String> {
    let wanted = |list: &[String]| list.iter().any(|item| !item.trim().is_empty());
    if !wanted(plugins) && !wanted(mcp_servers) && model.is_none() {
        return Ok(());
    }
    let config = control::<PiConfigGet>(EmptyParams::default())?;
    check_bindings_against(&config, plugins, mcp_servers, model)
}

fn check_bindings_against(
    config: &PiConfig,
    plugins: &[String],
    mcp_servers: &[String],
    model: Option<(&String, &String)>,
) -> Result<(), String> {
    for plugin in plugins
        .iter()
        .map(|id| id.trim())
        .filter(|id| !id.is_empty())
    {
        if !config.plugins.iter().any(|known| known.id == plugin) {
            return Err(match plugin.split_once(':') {
                Some(("extension", name)) => t!("agent.no_such_extension", name = name),
                Some((_, name)) => t!("agent.no_such_skill", name = name),
                None => t!("agent.no_such_skill", name = plugin),
            }
            .into_owned());
        }
    }
    if mcp_servers.iter().any(|name| !name.trim().is_empty()) {
        let servers = config
            .mcp_servers
            .as_ref()
            .map_err(|error| t!("mcp_config_unreadable", error = error).into_owned())?;
        for name in mcp_servers
            .iter()
            .map(|name| name.trim())
            .filter(|name| !name.is_empty())
        {
            if !servers.iter().any(|server| server.name == name) {
                return Err(t!("agent.no_such_mcp_server", name = name).into_owned());
            }
        }
    }
    if let Some((provider, model)) = model
        && !crate::pi::has_model(config, provider, model)
    {
        return Err(t!("no_such_model", provider = provider, model = model).into_owned());
    }
    Ok(())
}

fn chat(id: &str, message: Option<String>) -> i32 {
    let created =
        match control::<ConversationCreateForAgent>(AgentDefinitionIdParams { id: id.to_string() })
        {
            Ok(created) => created,
            Err(error) => return fail(&error),
        };
    if let Some(text) = message {
        let input = smelt_model::conversation::ConversationInput::new(text, Vec::new());
        if let Err(error) = smelt_client::session_ops::submit_conversation_input(
            &crate::runtime(),
            &created.session_id,
            &input,
            &[],
        ) {
            return fail(&t!(
                "agent.first_message_failed",
                session_id = created.session_id,
                error = error
            ));
        }
    }
    print_ok(&created)
}

fn create_input(args: AgentCreateArgs) -> Result<AgentDefinitionCreate, String> {
    let common = args.common;
    // `--model default` 就是不写。
    let (model_provider, model_id) = match common.model {
        Some((provider, model)) if !provider.is_empty() => (Some(provider), Some(model)),
        _ => (None, None),
    };
    Ok(AgentDefinitionCreate {
        id: args.id,
        name: args.name,
        prompt: common.prompt.unwrap_or_default(),
        engine_kind_id: common.engine_kind_id,
        plugins: merged_bindings(
            common.skills.as_deref(),
            common.extensions.as_deref(),
            || Ok(Vec::new()),
        )?
        .unwrap_or_default(),
        mcp_servers: common.mcp_servers.unwrap_or_default(),
        context_folders: common.folders.unwrap_or_default(),
        context_links: common.links.unwrap_or_default(),
        model_provider,
        model_id,
        memory_enabled: common.memory.map(bool::from),
    })
}

/// `current` 读这个智能体现在绑着的技能和扩展，只写了其中一类时才调。
fn patch_input(
    name: Option<String>,
    common: AgentCommonArgs,
    current: impl FnOnce() -> Result<Vec<String>, String>,
) -> Result<AgentDefinitionPatch, String> {
    let (model_provider, model_id) = common.model.unzip();
    let patch = AgentDefinitionPatch {
        name,
        prompt: common.prompt,
        engine_kind_id: common.engine_kind_id,
        plugins: merged_bindings(
            common.skills.as_deref(),
            common.extensions.as_deref(),
            current,
        )?,
        mcp_servers: common.mcp_servers,
        context_folders: common.folders,
        context_links: common.links,
        model_provider,
        model_id,
        memory_enabled: common.memory.map(bool::from),
    };
    if patch == AgentDefinitionPatch::default() {
        return Err(t!("agent.update_empty").into_owned());
    }
    Ok(patch)
}

fn non_empty_name(value: &str) -> Result<String, String> {
    if value.is_empty() {
        return Err(t!("agent.create_usage").into_owned());
    }
    Ok(value.to_string())
}

/// `provider/模型id`；模型 id 里可以再有 `/`（OpenRouter 之类），只按第一个切。
fn parse_model(value: &str) -> Result<(String, String), String> {
    let value = value.trim();
    if value == "default" {
        return Ok((String::new(), String::new()));
    }
    match value.split_once('/') {
        Some((provider, model)) if !provider.trim().is_empty() && !model.trim().is_empty() => {
            Ok((provider.trim().to_string(), model.trim().to_string()))
        }
        _ => Err(t!("agent.model_format").into_owned()),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::test_parse;

    fn parse_create(list: &[&str]) -> Result<AgentDefinitionCreate, String> {
        let mut argv = vec!["smelt", "agent", "create"];
        argv.extend_from_slice(list);
        match test_parse(&argv)? {
            crate::Command::Agent {
                command: AgentCommand::Create(args),
            } => create_input(args),
            other => panic!("unexpected command: {other:?}"),
        }
    }

    fn parse_patch(
        list: &[&str],
        current: impl FnOnce() -> Result<Vec<String>, String>,
    ) -> Result<AgentDefinitionPatch, String> {
        let mut argv = vec!["smelt", "agent", "update", "agent-1"];
        argv.extend_from_slice(list);
        match test_parse(&argv)? {
            crate::Command::Agent {
                command: AgentCommand::Update(args),
            } => patch_input(args.name, args.common, current),
            other => panic!("unexpected command: {other:?}"),
        }
    }

    #[test]
    fn memory_flag_turns_agent_memory_on_or_off() {
        assert_eq!(
            parse_patch(&["--memory", "off"], no_current)
                .unwrap()
                .memory_enabled,
            Some(false)
        );
        assert_eq!(
            parse_create(&["--name", "写作", "--memory", "on"])
                .unwrap()
                .memory_enabled,
            Some(true)
        );
        assert_eq!(
            parse_create(&["--name=写作"]).unwrap().memory_enabled,
            None,
            "不写就用默认（开）"
        );
        assert!(parse_patch(&["--memory", "maybe"], no_current).is_err());
    }

    /// 两类都写了或都没写时用不到现在绑着的。
    fn no_current() -> Result<Vec<String>, String> {
        panic!("不该去读现在绑着的技能和扩展")
    }

    #[test]
    fn writing_one_kind_keeps_the_other() {
        let current = || Ok(vec!["skill:old".to_string(), "extension:keep".to_string()]);
        assert_eq!(
            parse_patch(&["--skill", "new"], current)
                .unwrap()
                .plugins
                .unwrap(),
            ["skill:new", "extension:keep"]
        );
        assert_eq!(
            parse_patch(&["--extension", ""], current)
                .unwrap()
                .plugins
                .unwrap(),
            ["skill:old"]
        );
        assert_eq!(
            parse_patch(&["--prompt", "x"], no_current).unwrap().plugins,
            None
        );
    }

    #[test]
    fn output_splits_bindings_into_skills_and_extensions() {
        let json = to_json(serde_json::json!({
            "id": "a",
            "plugins": ["skill:writer", "extension:git", "skill:review"],
        }));
        assert_eq!(json["skills"], serde_json::json!(["writer", "review"]));
        assert_eq!(json["extensions"], serde_json::json!(["git"]));
        assert!(json.get("plugins").is_none());
    }

    #[test]
    fn create_requires_a_name() {
        assert!(parse_create(&[]).is_err());
        assert!(parse_create(&["--name", ""]).is_err());
        let created = parse_create(&["--name", "写作", "--skill", "a"]).unwrap();
        assert_eq!(created.name, "写作");
        assert_eq!(created.plugins, ["skill:a"]);
    }

    #[test]
    fn update_rejects_id_flag_and_treats_repeated_list_flags_as_a_replace() {
        assert!(parse_patch(&["--id", "other"], no_current).is_err());
        assert!(parse_patch(&[], no_current).is_err());
        let patch = parse_patch(
            &[
                "--skill",
                "a",
                "--skill=skill:b",
                "--extension",
                "e",
                "--mcp",
                "figma",
            ],
            no_current,
        )
        .unwrap();
        assert_eq!(
            patch.plugins.as_deref(),
            Some(
                [
                    String::from("skill:a"),
                    String::from("skill:b"),
                    String::from("extension:e")
                ]
                .as_slice()
            )
        );
        assert_eq!(
            patch.mcp_servers.as_deref(),
            Some([String::from("figma")].as_slice())
        );
        assert_eq!(patch.context_folders, None, "没写的列表不动");

        let cleared = parse_patch(&["--mcp", ""], no_current).unwrap();
        assert_eq!(
            cleared.mcp_servers.as_deref(),
            Some([String::new()].as_slice()),
            "写空就是清空，运行时会去掉空项"
        );
    }

    #[test]
    fn model_flag_picks_a_model_or_follows_the_default() {
        let patch = parse_patch(&["--model", "openrouter/anthropic/claude"], no_current).unwrap();
        assert_eq!(patch.model_provider.as_deref(), Some("openrouter"));
        assert_eq!(patch.model_id.as_deref(), Some("anthropic/claude"));

        let reset = parse_patch(&["--model=default"], no_current).unwrap();
        assert_eq!(reset.model_provider.as_deref(), Some(""));
        assert_eq!(reset.model_id.as_deref(), Some(""));

        let created = parse_create(&["--name", "a", "--model", "default"]).unwrap();
        assert_eq!(created.model_provider, None);

        assert!(parse_patch(&["--model", "claude"], no_current).is_err());
        assert!(parse_patch(&["--model", "/claude"], no_current).is_err());
    }

    #[test]
    fn bindings_must_exist_on_the_runtime() {
        let config = PiConfig {
            model_settings: Err(String::new()),
            mcp_servers: Ok(vec![smelt_model::pi_mcp::PiMcpServer {
                name: "figma".into(),
                transport: smelt_model::pi_mcp::PiMcpTransport::Unknown,
                enabled: true,
                description: None,
                signed_in: false,
                plugin: None,
            }]),
            plugins: Vec::new(),
            model_choice_groups: vec![smelt_model::pi_model_settings::PiModelChoiceGroup {
                provider: "anthropic".into(),
                provider_name: "Anthropic".into(),
                models: vec![smelt_model::pi_model_settings::PiModelChoice {
                    provider: "anthropic".into(),
                    provider_name: "Anthropic".into(),
                    id: "claude-opus-5-5".into(),
                    name: "Opus".into(),
                }],
            }],
            auto_provider_ids: Vec::new(),
            paths: Default::default(),
        };
        let provider = String::from("anthropic");
        let model = String::from("claude-opus-5-5");
        let missing = String::from("nope");
        assert!(check_bindings_against(&config, &[], &["figma".into()], None).is_ok());
        assert!(check_bindings_against(&config, &[], &["rea".into()], None).is_err());
        assert!(check_bindings_against(&config, &["skill:a".into()], &[], None).is_err());
        assert!(check_bindings_against(&config, &[], &[], Some((&provider, &model))).is_ok());
        assert!(check_bindings_against(&config, &[], &[], Some((&provider, &missing))).is_err());
        assert!(check_bindings_against(&config, &[], &["".into()], None).is_ok());
    }

    #[test]
    fn chat_takes_an_optional_first_message() {
        let chat_msg = |list: &[&str]| -> Result<Option<String>, String> {
            let mut argv = vec!["smelt", "agent", "chat", "a1"];
            argv.extend_from_slice(list);
            match test_parse(&argv)? {
                crate::Command::Agent {
                    command: AgentCommand::Chat { message, .. },
                } => Ok(message),
                other => panic!("unexpected command: {other:?}"),
            }
        };
        assert_eq!(chat_msg(&[]).unwrap(), None);
        assert_eq!(
            chat_msg(&["--message", "开始吧"]).unwrap(),
            Some("开始吧".into())
        );
        assert_eq!(
            chat_msg(&["--message=开始吧"]).unwrap(),
            Some("开始吧".into())
        );
        assert!(chat_msg(&["--message", " "]).is_err());
        assert!(chat_msg(&["--title", "x"]).is_err());
    }
}
