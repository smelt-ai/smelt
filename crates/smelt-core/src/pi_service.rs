//! Pi 的配置业务（`pi.*`）：默认模型、自定义 provider、MCP 服务器、插件。
//!
//! Pi 的配置文件在运行时那台机器上（`~/.pi/agent/…`），读写、问端点、跑登录子进程都
//! 由运行时执行。客户端拿 [`PiConfig`] 快照显示，修改走这里的方法，每个修改返回新的
//! 快照。已保存的凭据只留在运行时：客户端只知道配没配，问端点时由运行时自己补上。

pub use smelt_model::pi_service::*;

use std::path::PathBuf;

use crate::pi_model_settings::PiCustomModel;

fn config_file_path(file: PiConfigFile) -> PathBuf {
    {
        match file {
            PiConfigFile::Settings => crate::pi_model_settings::pi_settings_path(),
            PiConfigFile::Models => crate::pi_model_settings::pi_models_path(),
            PiConfigFile::Credentials => crate::pi_model_settings::pi_auth_path(),
            PiConfigFile::Mcp => crate::pi_mcp::pi_mcp_path(),
        }
    }
}

pub fn config() -> PiConfig {
    let text = |path: PathBuf| path.to_string_lossy().into_owned();
    PiConfig {
        model_settings: crate::pi_model_settings::load_pi_model_settings(),
        mcp_servers: crate::pi_mcp::load_pi_mcp_servers(),
        plugins: crate::pi_plugin_catalog::selectable_plugins(),
        model_choice_groups: crate::pi_model_settings::list_pi_model_choice_groups(),
        auto_provider_ids: crate::pi_auto_models::load().auto_providers(),
        paths: PiConfigPaths {
            settings: text(config_file_path(PiConfigFile::Settings)),
            models: text(config_file_path(PiConfigFile::Models)),
            auth: text(config_file_path(PiConfigFile::Credentials)),
            mcp: text(config_file_path(PiConfigFile::Mcp)),
        },
    }
}

/// 新会话的推理强度。Pi 把它当全局设置读，和选没选默认模型无关。
pub fn set_thinking_level(params: ThinkingLevelParams) -> Result<(), String> {
    crate::pi_model_settings::save_pi_thinking_level(&params.level)
}

/// 不再指定默认模型，交回 Pi 自己挑。
pub fn clear_default_model() -> Result<(), String> {
    crate::pi_model_settings::clear_pi_default_model()
}

pub fn save_default_model(params: SaveDefaultModelParams) -> Result<(), String> {
    if !params.config.base_url.is_empty() {
        crate::pi_model_settings::validate_api_base_url(&params.config.base_url)?;
    }
    crate::pi_model_settings::save_pi_default_model(&params.config, params.api_key.as_deref())?;
    if params.reset_base_url && params.config.base_url.is_empty() {
        crate::pi_model_settings::clear_pi_provider_base_url(&params.config.provider)?;
    }
    Ok(())
}

/// 问端点它提供哪些模型（一次 `GET /models`）。
pub fn discover_models(params: DiscoverModelsParams) -> Result<DiscoverModelsResult, String> {
    let request = discovery_request(params);
    crate::pi_model_discovery::models_endpoint(&request.base_url)?;
    Ok(DiscoverModelsResult {
        models: crate::pi_model_discovery::discover_models(&request)?,
    })
}

fn discovery_request(
    params: DiscoverModelsParams,
) -> crate::pi_model_discovery::ModelDiscoveryRequest {
    let mut api_key = params.api_key;
    if api_key.is_empty()
        && let Some(provider_id) = params
            .saved_provider_id
            .as_deref()
            .map(str::trim)
            .filter(|id| !id.is_empty())
        && let Some(key) = crate::pi_model_settings::read_pi_provider_api_key_at(
            &crate::pi_model_settings::pi_agent_dir(),
            provider_id,
        )
    {
        api_key = key;
    }
    crate::pi_model_discovery::ModelDiscoveryRequest {
        base_url: params.base_url,
        api: params.api,
        api_key,
    }
}

/// 保存自定义 provider，连同「自动」标记一起改：改名要把标记带过去，否则用户会得到
/// 一个以为自动、其实再也不刷新的 provider。
pub fn save_custom_provider(params: SaveCustomProviderParams) -> Result<bool, String> {
    let SaveCustomProviderParams {
        previous_id,
        mut provider,
        api_key,
        set_default,
    } = params;
    crate::pi_model_settings::validate_custom_provider_id(&provider.id)?;
    crate::pi_model_settings::validate_api_base_url(&provider.base_url)?;
    let auto = provider.models.is_empty();
    if auto {
        // Pi 从 models.json 解析模型，写一份空列表等于这个 provider 一个模型都选不了。
        let discovered = discover_models(DiscoverModelsParams {
            base_url: provider.base_url.clone(),
            api: provider.api.clone(),
            api_key: api_key.clone().unwrap_or_default(),
            saved_provider_id: previous_id.clone(),
        })
        .map_err(|error| {
            format!(
                "{error}\nCouldn't fetch the models automatically; enter at least one model by hand"
            )
        })?
        .models;
        if discovered.is_empty() {
            return Err("The endpoint reported no models; enter at least one model by hand".into());
        }
        provider.models = discovered
            .into_iter()
            .map(|model| PiCustomModel {
                name: model.label().to_string(),
                id: model.id,
                context_window: model.context_window,
                max_tokens: model.max_tokens,
            })
            .collect();
    }
    crate::pi_model_settings::save_pi_custom_provider_replacing(
        previous_id.as_deref(),
        &provider,
        api_key.as_deref(),
        set_default,
    )?;
    crate::pi_auto_models::update(|store| {
        if let Some(previous) = &previous_id
            && previous != &provider.id
        {
            store.set_auto(previous, false);
        }
        store.set_auto(&provider.id, auto);
    });
    Ok(auto)
}

pub fn remove_custom_provider(params: ProviderIdParams) -> Result<(), String> {
    crate::pi_model_settings::remove_pi_custom_provider(&params.provider_id)?;
    crate::pi_auto_models::update(|store| store.set_auto(&params.provider_id, false));
    Ok(())
}

/// 确保配置文件存在（不存在就建一个空对象，只给本人读写：`auth.json` 之外，用户手改
/// `models.json`、`mcp.json` 时也常直接写令牌），返回路径，供用户用编辑器手改。
pub fn ensure_config_file(
    params: EnsureConfigFileParams,
) -> Result<EnsureConfigFileResult, String> {
    use std::io::Write as _;

    let path = config_file_path(params.file);
    if !path.exists() {
        if let Some(parent) = path.parent() {
            std::fs::create_dir_all(parent)
                .map_err(|error| format!("couldn't create the Pi config directory: {error}"))?;
        }
        let mut options = std::fs::OpenOptions::new();
        options.write(true).create_new(true);
        #[cfg(unix)]
        {
            use std::os::unix::fs::OpenOptionsExt as _;
            options.mode(0o600);
        }
        match options.open(&path) {
            Ok(mut file) => {
                file.write_all(b"{\n}\n")
                    .map_err(|error| format!("couldn't create the Pi config file: {error}"))?;
            }
            Err(error) if error.kind() == std::io::ErrorKind::AlreadyExists => {}
            Err(error) => return Err(format!("couldn't create the Pi config file: {error}")),
        }
    }
    Ok(EnsureConfigFileResult {
        path: path.to_string_lossy().into_owned(),
    })
}

pub fn set_mcp_enabled(params: McpEnabledParams) -> Result<(), String> {
    crate::pi_mcp::set_pi_mcp_server_enabled(&params.name, params.enabled)
}

/// 先清掉这台机器上各智能体对这台服务器的勾选，再删装它的 MCP 插件，最后从 `mcp.json` 删掉它。
///
/// 顺序不能反：先删服务器的话，后面哪步失败，服务器都已经不在列表里，用户没处再删一次，
/// 残留的勾选会在以后添加同名服务器时自动生效，插件目录也没人认领。服务器留到最后删，
/// 中途失败时它还在列表里，再删一次就把剩下的做完（前两步都可重入）。
/// 这三步要在装/删 MCP 插件的同一把锁里做完：中间放进一次同名服务器的安装，
/// 装好的条目会被最后一步删掉，留下一个没有服务器条目的插件目录。
pub fn remove_mcp_server(params: McpServerParams) -> Result<(), String> {
    let name = params.name;
    remove_mcp_server_with(
        &crate::mcp_plugins::root()?,
        &crate::pi_model_settings::pi_agent_dir(),
        &name,
        || {
            crate::agent_definition_store::forget_mcp_server(&name).map_err(|error| {
                format!(
                    "Couldn't clear the agents' selections, so the server wasn't deleted: {error}"
                )
            })
        },
    )
}

pub(crate) fn remove_mcp_server_with(
    root: &std::path::Path,
    agent_dir: &std::path::Path,
    name: &str,
    forget_selections: impl FnOnce() -> Result<(), String>,
) -> Result<(), String> {
    crate::mcp_plugins::serialize(|| {
        forget_selections()?;
        crate::mcp_plugins::remove_server_plugin_locked(root, name)?;
        #[cfg(test)]
        after_plugin_removed_hook();
        crate::pi_mcp::remove_pi_mcp_server_at(agent_dir, name)
    })
}

/// 测试用：删掉插件目录之后、删 `mcp.json` 条目前停一下，好在中间插进一次并发的安装。
#[cfg(test)]
static AFTER_PLUGIN_REMOVED_HOOK: std::sync::Mutex<Option<Box<dyn FnOnce() + Send>>> =
    std::sync::Mutex::new(None);

#[cfg(test)]
fn after_plugin_removed_hook() {
    let hook = AFTER_PLUGIN_REMOVED_HOOK
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner)
        .take();
    if let Some(hook) = hook {
        hook();
    }
}

#[cfg(test)]
pub(crate) fn set_after_plugin_removed_hook(hook: Option<Box<dyn FnOnce() + Send>>) {
    *AFTER_PLUGIN_REMOVED_HOOK
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner) = hook;
}

pub fn install_mcp_plugin(params: McpInstallParams) -> Result<(), String> {
    crate::mcp_plugins::install(&params.manifest).map(|_| ())
}

/// 先清掉这台机器上各智能体对这个插件的勾选，再删 `~/.pi` 下的插件实体。顺序的道理同
/// [`remove_mcp_server`]。
pub fn remove_plugin(params: PluginIdParams) -> Result<(), String> {
    let plugin = crate::pi_plugin_catalog::discover_plugins()
        .into_iter()
        .find(|plugin| plugin.id == params.id)
        .ok_or_else(|| format!("The plugin doesn't exist: {}", params.id))?;
    crate::agent_definition_store::forget_plugin(&plugin.id).map_err(|error| {
        format!("Couldn't clear the agents' selections, so the plugin wasn't deleted: {error}")
    })?;
    crate::pi_plugin_catalog::remove_plugin(&plugin)
}

/// 同名几份里以 `path` 那份为准（见 [`crate::pi_plugin_catalog::adopt_skill`]）。id 不变，
/// 智能体的勾选不用动。
pub fn adopt_plugin(params: AdoptPluginParams) -> Result<(), String> {
    let plugin = crate::pi_plugin_catalog::discover_plugins()
        .into_iter()
        .find(|plugin| {
            plugin.id == params.id && plugin.kind == crate::pi_plugin_catalog::PiPluginKind::Skill
        })
        .ok_or_else(|| format!("The skill doesn't exist: {}", params.id))?;
    crate::pi_plugin_catalog::adopt_skill(&plugin, std::path::Path::new(&params.path))
}

pub fn import_plugin(params: ImportPluginParams) -> Result<(), String> {
    crate::pi_plugin_catalog::import_plugin(params.kind, std::path::Path::new(&params.source))
        .map(|_| ())
}

/// 照端点刷新所有「自动」provider 的模型目录。桌面启动时请运行时做一次；每个
/// provider 一次网络往返，单个失败不影响其余，也不改动它的目录。
/// 返回有没有写过配置（刷新了目录或清掉了标记）；全都没问到就是没写。
pub fn refresh_auto_models() -> bool {
    let mut wrote = false;
    for outcome in crate::pi_auto_models::refresh_auto_model_catalogs() {
        match outcome {
            crate::pi_auto_models::AutoRefreshOutcome::Refreshed { provider, models } => {
                wrote = true;
                eprintln!("[pi] {provider} 的模型目录已刷新：{models} 个模型");
            }
            crate::pi_auto_models::AutoRefreshOutcome::Kept { provider, reason } => {
                eprintln!("[pi] {provider} 的模型目录保持不变：{reason}");
            }
            crate::pi_auto_models::AutoRefreshOutcome::Forgotten { provider } => {
                wrote = true;
                eprintln!("[pi] {provider} 已不在配置中，不再自动刷新其模型目录");
            }
        }
    }
    wrote
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::pi_mcp::PiMcpServer;
    use crate::pi_model_settings::PiCustomProvider;
    use crate::pi_plugin_catalog::{PiPlugin, PiPluginKind};

    /// 快照里各块各自带错误：一块读不出，其余照常显示，传到客户端也还是这个样子。
    #[test]
    fn config_snapshot_round_trips_with_partial_errors() {
        let config = PiConfig {
            model_settings: Err("解析 settings.json 失败".into()),
            mcp_servers: Ok(vec![PiMcpServer {
                name: "docs".into(),
                transport: crate::pi_mcp::PiMcpTransport::Http {
                    url: "https://example.com/mcp".into(),
                },
                enabled: true,
                description: None,
                signed_in: false,
                plugin: None,
            }]),
            plugins: vec![PiPlugin {
                id: "skill:review".into(),
                kind: PiPluginKind::Skill,
                name: "review".into(),
                description: String::new(),
                path: PathBuf::from("/home/me/.pi/agent/skills/review"),
                origin: "~/.pi/agent/skills".into(),
                broken: None,
                builtin: false,
                legacy_location: false,
                duplicates: Vec::new(),
            }],
            model_choice_groups: Vec::new(),
            auto_provider_ids: vec!["gateway".into()],
            paths: PiConfigPaths::default(),
        };
        let wire = serde_json::to_value(&config).unwrap();
        assert_eq!(wire["plugins"][0]["kind"], "skill");
        assert_eq!(wire["mcp_servers"]["Ok"][0]["transport"]["type"], "http");
        let decoded: PiConfig = serde_json::from_value(wire).unwrap();
        assert_eq!(decoded, config);
    }

    #[test]
    fn invalid_provider_id_is_rejected_before_touching_the_endpoint() {
        let error = save_custom_provider(SaveCustomProviderParams {
            provider: PiCustomProvider {
                id: "has space".into(),
                base_url: "http://127.0.0.1:9/v1".into(),
                ..PiCustomProvider::default()
            },
            ..SaveCustomProviderParams::default()
        })
        .unwrap_err();
        assert!(
            !error.contains("Couldn't fetch the models automatically"),
            "{error}"
        );
    }
}
