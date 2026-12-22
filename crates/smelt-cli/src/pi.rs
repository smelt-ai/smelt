//! `smelt mcp …`、`smelt pi skill|extension …`、`smelt model …`：能力库里 Pi 的 MCP 服务器、
//! 技能和扩展、默认模型。都是运行时那台机器上的全局配置，对所有智能体生效。
//!
//! Pi 的技能和扩展放在 `smelt pi` 下，不叫插件：`smelt plugin` 是 Smelt 自己的界面插件
//! （桌面程序里的命令，见 `smelt` 的 `plugins::cli`）。

use crate::{control, control_within, respond, usage};
use clap::Subcommand;
use clap::builder::PossibleValuesParser;
use rust_i18n::t;
use smelt_model::control_api::{
    PiConfigGet, PiMcpAddPreset, PiMcpInstall, PiMcpRemove, PiMcpSetEnabled, PiModelsSaveDefault,
    PiModelsSetThinkingLevel, PiPluginsImport, PiPluginsRemove,
};
use smelt_model::pi_mcp::{PI_MCP_PRESETS, find_preset};
use smelt_model::pi_model_settings::{PI_THINKING_LEVELS, PiDefaultModelConfig};
use smelt_model::pi_plugin_catalog::PiPluginKind;
use smelt_model::pi_service::{
    ImportPluginParams, McpEnabledParams, McpInstallParams, McpPresetParams, McpServerParams,
    PiConfig, PluginIdParams, SaveDefaultModelParams, ThinkingLevelParams,
};
use smelt_runtime_client::protocol::control::EmptyParams;

#[derive(Subcommand, Debug)]
pub(crate) enum McpCommand {
    /// List configured MCP servers
    List,
    /// List built-in MCP server presets
    Presets,
    /// Add an MCP server from a preset id
    Add {
        /// Preset id (see `smelt mcp presets`)
        id: String,
    },
    /// Install an MCP plugin package (.tar.gz); reinstalling replaces it
    Install {
        /// Path to the package
        path: String,
    },
    /// Enable an MCP server
    Enable {
        /// Server name
        name: String,
    },
    /// Disable an MCP server
    Disable {
        /// Server name
        name: String,
    },
    /// Remove an MCP server
    Remove {
        /// Server name
        name: String,
    },
}

#[derive(Subcommand, Debug)]
pub(crate) enum PiCommand {
    /// Manage Pi skills
    Skill {
        #[command(subcommand)]
        command: PiCatalogCommand,
    },
    /// Manage Pi extensions
    Extension {
        #[command(subcommand)]
        command: PiCatalogCommand,
    },
}

#[derive(Subcommand, Debug)]
pub(crate) enum PiCatalogCommand {
    /// List installed items
    List,
    /// Import from a local directory or file path
    Import {
        /// Local path to import
        path: String,
    },
    /// Remove an installed item by name or id
    Remove {
        /// Item name or catalog id
        name: String,
    },
}

#[derive(Subcommand, Debug)]
pub(crate) enum ModelCommand {
    /// List default model, thinking level, and available models
    List,
    /// Set the default model (<provider>/<model id>)
    Default {
        /// Model specified as <provider>/<model id>
        model: String,
    },
    /// Set the default thinking level
    Thinking {
        /// Thinking level
        #[arg(value_parser = PossibleValuesParser::new(PI_THINKING_LEVELS))]
        level: String,
    },
}

fn config() -> Result<PiConfig, String> {
    control::<PiConfigGet>(EmptyParams::default())
}

pub(crate) fn run_mcp(command: McpCommand) -> i32 {
    match command {
        McpCommand::List => respond(config().and_then(mcp_json)),
        McpCommand::Presets => respond(Ok(presets_json())),
        McpCommand::Add { id } => respond(add_preset(&id)),
        McpCommand::Install { path } => respond(install(&path)),
        McpCommand::Enable { name } => respond(
            control::<PiMcpSetEnabled>(McpEnabledParams {
                name,
                enabled: true,
            })
            .and_then(mcp_json),
        ),
        McpCommand::Disable { name } => respond(
            control::<PiMcpSetEnabled>(McpEnabledParams {
                name,
                enabled: false,
            })
            .and_then(mcp_json),
        ),
        McpCommand::Remove { name } => {
            respond(control::<PiMcpRemove>(McpServerParams { name }).and_then(mcp_json))
        }
    }
}

fn mcp_json(config: PiConfig) -> Result<serde_json::Value, String> {
    let servers = config
        .mcp_servers
        .map_err(|error| t!("mcp_config_unreadable", error = error).into_owned())?;
    Ok(serde_json::json!({ "servers": servers }))
}

fn presets_json() -> serde_json::Value {
    let presets: Vec<_> = PI_MCP_PRESETS
        .iter()
        .map(|preset| {
            serde_json::json!({
                "id": preset.id,
                "name": preset.name(),
                "summary": preset.summary(),
                "needs_sign_in": preset.transport.needs_sign_in(),
                "extension_url": preset.extension_url,
            })
        })
        .collect();
    serde_json::json!({ "presets": presets })
}

/// 要登录的服务器加上以后还连不上，得让用户去设置里点「登录」（要开浏览器授权），
/// 命令行不代办。
fn add_preset(id: &str) -> Result<serde_json::Value, String> {
    let preset = find_preset(id).ok_or_else(|| t!("mcp.no_such_preset", id = id).into_owned())?;
    let mut result =
        control::<PiMcpAddPreset>(McpPresetParams { id: id.to_string() }).and_then(mcp_json)?;
    if preset.transport.needs_sign_in() {
        result["next"] = t!("mcp.next_sign_in").into_owned().into();
    } else if let Some(url) = preset.extension_url {
        result["next"] = t!("mcp.next_extension", url = url).into_owned().into();
    }
    Ok(result)
}

/// 运行时要解开整个包再写配置：REA 的包解开有两百多 MB，默认的 10 秒不够。
const INSTALL_TIMEOUT: std::time::Duration = std::time::Duration::from_secs(5 * 60);

/// 运行时在本机，相对路径按当前目录补全，同 [`import_params`]。
fn install(path: &str) -> Result<serde_json::Value, String> {
    let archive = std::path::absolute(path)
        .map_err(|error| t!("pi.invalid_path", path = path, error = error).into_owned())?;
    control_within::<PiMcpInstall>(
        McpInstallParams {
            archive: archive.to_string_lossy().into_owned(),
        },
        INSTALL_TIMEOUT,
    )
    .and_then(mcp_json)
}

/// `smelt pi skill|extension …`：Pi 的技能（带 SKILL.md 的目录）和扩展（注册工具、命令的
/// TypeScript 模块）。两类分开管，各自只列、只删自己那类。
pub(crate) fn run(command: PiCommand) -> i32 {
    let (kind, subcommand) = match command {
        PiCommand::Skill { command } => (PiPluginKind::Skill, command),
        PiCommand::Extension { command } => (PiPluginKind::Extension, command),
    };
    match subcommand {
        PiCatalogCommand::List => respond(config().map(|config| catalog_json(config, kind))),
        PiCatalogCommand::Import { path } => match import_params(kind, &path) {
            Ok(params) => {
                respond(control::<PiPluginsImport>(params).map(|config| catalog_json(config, kind)))
            }
            Err(message) => usage(&message),
        },
        PiCatalogCommand::Remove { name } => respond(
            control::<PiPluginsRemove>(PluginIdParams {
                id: catalog_id(kind, &name),
            })
            .map(|config| catalog_json(config, kind)),
        ),
    }
}

/// 目录里的 id 是 `<类别>:<名字>`；命令行写名字或整个 id 都行。
pub(crate) fn catalog_id(kind: PiPluginKind, name: &str) -> String {
    let prefix = format!("{}:", kind.as_str());
    if name.starts_with(&prefix) {
        name.to_string()
    } else {
        format!("{prefix}{name}")
    }
}

/// 只列这一类。智能体的 `--skill` / `--extension` 写 `name` 或 `id` 都行。
fn catalog_json(config: PiConfig, kind: PiPluginKind) -> serde_json::Value {
    let items: Vec<_> = config
        .plugins
        .into_iter()
        .filter(|item| item.kind == kind)
        .map(|item| {
            serde_json::json!({
                "id": item.id,
                "name": item.name,
                "description": item.description,
                "origin": item.origin,
                "builtin": item.builtin,
                "broken": item.broken,
            })
        })
        .collect();
    let key = match kind {
        PiPluginKind::Skill => "skills",
        PiPluginKind::Extension => "extensions",
    };
    serde_json::json!({ key: items })
}

/// 运行时在本机，相对路径按当前目录补全（运行时的工作目录不是这里）。
fn import_params(kind: PiPluginKind, source: &str) -> Result<ImportPluginParams, String> {
    let source = std::path::absolute(source)
        .map_err(|error| t!("pi.invalid_path", path = source, error = error).into_owned())?;
    Ok(ImportPluginParams {
        kind,
        source: source.to_string_lossy().into_owned(),
    })
}

pub(crate) fn run_model(command: ModelCommand) -> i32 {
    match command {
        ModelCommand::List => respond(config().and_then(models_json)),
        ModelCommand::Default { model } => respond(set_default(&model)),
        ModelCommand::Thinking { level } => respond(
            control::<PiModelsSetThinkingLevel>(ThinkingLevelParams { level })
                .and_then(models_json),
        ),
    }
}

/// 只给默认模型和可选模型，不带 provider 配置（里面可能有地址和凭据状态）。
fn models_json(config: PiConfig) -> Result<serde_json::Value, String> {
    let settings = config
        .model_settings
        .map_err(|error| t!("model.settings_unreadable", error = error).into_owned())?;
    Ok(serde_json::json!({
        "default": settings.default_model,
        "thinking_level": settings.thinking_level,
        "models": config.model_choice_groups,
    }))
}

pub(crate) fn has_model(config: &PiConfig, provider: &str, model: &str) -> bool {
    config.model_choice_groups.iter().any(|group| {
        group
            .models
            .iter()
            .any(|choice| choice.provider == provider && choice.id == model)
    })
}

/// 和设置里从菜单挑模型一样：不动地址、不换 key；推理强度沿用现在的。
fn set_default(value: &str) -> Result<serde_json::Value, String> {
    let (provider, model) = value
        .split_once('/')
        .filter(|(provider, model)| !provider.is_empty() && !model.is_empty())
        .ok_or_else(|| t!("model.format").into_owned())?;
    let current = config()?;
    if !has_model(&current, provider, model) {
        return Err(t!("no_such_model", provider = provider, model = model).into_owned());
    }
    // 推理强度是另一项设置，空着不动它。
    control::<PiModelsSaveDefault>(SaveDefaultModelParams {
        config: PiDefaultModelConfig {
            provider: provider.to_string(),
            model: model.to_string(),
            base_url: String::new(),
            thinking_level: String::new(),
        },
        api_key: None,
        reset_base_url: false,
    })
    .and_then(models_json)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::test_parse;

    #[test]
    fn import_resolves_relative_paths_here() {
        let params = import_params(PiPluginKind::Skill, "skills/writer").unwrap();
        assert_eq!(params.kind, PiPluginKind::Skill);
        assert!(std::path::Path::new(&params.source).is_absolute());
        assert!(params.source.ends_with("writer"));
        assert!(test_parse(&["smelt", "pi", "skill", "import"]).is_err());
        assert!(test_parse(&["smelt", "pi", "extension", "import", "a", "b"]).is_err());
    }

    #[test]
    fn remove_takes_a_name_or_the_whole_id() {
        assert_eq!(catalog_id(PiPluginKind::Skill, "writer"), "skill:writer");
        assert_eq!(
            catalog_id(PiPluginKind::Skill, "skill:writer"),
            "skill:writer"
        );
        assert_eq!(
            catalog_id(PiPluginKind::Extension, "skill:x"),
            "extension:skill:x"
        );
    }

    #[test]
    fn every_preset_can_be_found_by_id() {
        let presets = presets_json();
        for preset in presets["presets"].as_array().unwrap() {
            assert!(find_preset(preset["id"].as_str().unwrap()).is_some());
        }
    }

    #[test]
    fn model_thinking_validates_against_pi_levels() {
        for level in PI_THINKING_LEVELS {
            assert!(test_parse(&["smelt", "model", "thinking", level]).is_ok());
        }
        assert!(test_parse(&["smelt", "model", "thinking", "turbo"]).is_err());
    }
}
