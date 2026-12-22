//! MCP 插件的清单（`smelt-plugin.json` 里的 `mcp` 字段）和它生成的 Pi `mcp.json` 条目。
//! 格式见 `docs/mcp-plugins.md`。

use std::path::{Component, Path, PathBuf};

use serde::Deserialize;
use serde_json::{Map, Value};

use crate::agent_paths::{BUN_BE_BUN, SMELT_AGENT_LAUNCHER_HOME_PATH};

pub const MANIFEST_FILE: &str = "smelt-plugin.json";

/// 界面插件的字段。MCP 插件只装进运行时那台机器，桌面不加载它，写了也不会生效。
const UI_FIELDS: &[&str] = &["entry", "module", "types", "requires", "pages", "layouts"];

#[derive(Clone, Debug, PartialEq)]
pub struct McpPluginManifest {
    pub id: String,
    pub version: String,
    pub mcp: McpPluginSpec,
}

#[derive(Clone, Debug, PartialEq, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct McpPluginSpec {
    pub server: String,
    #[serde(default)]
    pub run: Option<String>,
    pub config: Map<String, Value>,
    #[serde(default)]
    pub on_remote_desktop: Option<Map<String, Value>>,
    #[serde(default)]
    pub extension_url: Option<String>,
}

#[derive(Deserialize)]
struct RawManifest {
    id: String,
    version: String,
    mcp: Option<McpPluginSpec>,
    #[serde(flatten)]
    rest: Map<String, Value>,
}

/// 读 MCP 插件的清单并校验。不查 `run` 指的文件在不在，那要看解开的包。
pub fn parse_manifest(text: &str) -> Result<McpPluginManifest, String> {
    let raw: RawManifest = serde_json::from_str(text)
        .map_err(|error| format!("{MANIFEST_FILE} isn't valid: {error}"))?;
    if !smelt_paths::is_valid_plugin_id(&raw.id) {
        return Err(format!("invalid plugin id: {}", raw.id));
    }
    if raw.version.trim().is_empty() {
        return Err("the plugin has no version".into());
    }
    let mcp = raw
        .mcp
        .ok_or_else(|| format!("{} isn't an MCP plugin: no `mcp` field", raw.id))?;
    if let Some(field) = UI_FIELDS
        .iter()
        .find(|field| raw.rest.contains_key(**field))
    {
        return Err(format!("an MCP plugin can't have `{field}`"));
    }
    validate(&mcp)?;
    Ok(McpPluginManifest {
        id: raw.id,
        version: raw.version,
        mcp,
    })
}

fn validate(spec: &McpPluginSpec) -> Result<(), String> {
    if !valid_server_name(&spec.server) {
        return Err(format!(
            "invalid server name {:?}: use lowercase letters, digits and single `-` between them",
            spec.server
        ));
    }
    if let Some(run) = &spec.run
        && run_path(run).is_none()
    {
        return Err(format!(
            "`run` must be a relative path inside the plugin: {run}"
        ));
    }
    for (where_, fields) in [
        ("config", Some(&spec.config)),
        ("on_remote_desktop", spec.on_remote_desktop.as_ref()),
    ] {
        let Some(fields) = fields else { continue };
        if fields.contains_key("command") {
            return Err(format!(
                "`{where_}` can't set `command`: the server runs on the app's own Bun"
            ));
        }
        if fields.get("args").is_some_and(|args| !args.is_array()) {
            return Err(format!("`{where_}.args` must be an array"));
        }
        if fields.get("env").is_some_and(|env| !env.is_object()) {
            return Err(format!("`{where_}.env` must be an object"));
        }
    }
    for remote_desktop in [false, true] {
        let has_url = spec
            .config_for(remote_desktop)
            .get("url")
            .and_then(Value::as_str)
            .is_some_and(|url| !url.trim().is_empty());
        if has_url == spec.run.is_some() {
            return Err("an MCP plugin needs exactly one of `run` and `config.url`".into());
        }
    }
    Ok(())
}

/// Pi 认 `[A-Za-z0-9_-]`，但只差在 `-` 和 `_` 上的两个名字会撞到同一个工具名前缀，所以只留 `-`。
fn valid_server_name(name: &str) -> bool {
    !name.is_empty()
        && name.split('-').all(|part| {
            !part.is_empty()
                && part
                    .bytes()
                    .all(|b| b.is_ascii_lowercase() || b.is_ascii_digit())
        })
}

/// `run` 按 `/` 分段拼成本机路径；绝对路径、`..`、`.` 和空段都不收。
fn run_path(run: &str) -> Option<PathBuf> {
    let mut path = PathBuf::new();
    for part in run.split('/') {
        let mut components = Path::new(part).components();
        match (components.next(), components.next()) {
            (Some(Component::Normal(name)), None) if name == part => path.push(name),
            _ => return None,
        }
    }
    Some(path)
}

impl McpPluginSpec {
    /// 有远程桌面的机器上，`on_remote_desktop` 的字段整个换掉 `config` 的同名字段。
    fn config_for(&self, remote_desktop: bool) -> Map<String, Value> {
        let mut config = self.config.clone();
        if remote_desktop && let Some(over) = &self.on_remote_desktop {
            config.extend(over.clone());
        }
        config
    }

    /// `run` 在插件目录里的位置。清单校验过才有意义。
    pub fn run_file(&self, plugin_dir: &Path) -> Option<PathBuf> {
        self.run
            .as_deref()
            .and_then(run_path)
            .map(|run| plugin_dir.join(run))
    }

    /// 写进 Pi `mcp.json` 的条目。有 `run` 时补上用 App 自带 Bun 跑它的命令：`--no-install` 不让
    /// Bun 缺依赖时自己去 npm 下载，`BUN_BE_BUN` 不让插件改掉，改了 smelt-agent 就不当 Bun 用了。
    pub fn server_entry(&self, plugin_dir: &Path, remote_desktop: bool) -> Map<String, Value> {
        let mut entry = self.config_for(remote_desktop);
        let Some(run) = self.run_file(plugin_dir) else {
            return entry;
        };
        let mut args = vec![
            Value::from("--no-install"),
            Value::from(run.to_string_lossy().into_owned()),
        ];
        if let Some(Value::Array(extra)) = entry.remove("args") {
            args.extend(extra);
        }
        let mut env = match entry.remove("env") {
            Some(Value::Object(env)) => env,
            _ => Map::new(),
        };
        env.insert(BUN_BE_BUN.0.into(), BUN_BE_BUN.1.into());
        entry.insert("command".into(), SMELT_AGENT_LAUNCHER_HOME_PATH.into());
        entry.insert("args".into(), Value::Array(args));
        entry.insert("env".into(), Value::Object(env));
        entry
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    fn manifest(mcp: Value) -> String {
        json!({ "id": "ai.smelt.mcp.demo", "version": "1.0.0", "mcp": mcp }).to_string()
    }

    fn rejects(mcp: Value) -> String {
        parse_manifest(&manifest(mcp)).unwrap_err()
    }

    #[test]
    fn run_plugin_entry_runs_the_bundled_server_on_the_app_bun_without_installing() {
        let spec = parse_manifest(&manifest(json!({
            "server": "playwright",
            "run": "server/cli.js",
            "config": {
                "args": ["--extension"],
                "env": { "DEBUG": "1", "BUN_BE_BUN": "0" },
                "exposure": "deferred"
            },
            "on_remote_desktop": { "args": ["--cdp-endpoint", "http://127.0.0.1:9222"] }
        })))
        .unwrap()
        .mcp;
        let dir = Path::new("/home/u/.smelt/mcp/ai.smelt.mcp.demo");
        let script = dir
            .join("server")
            .join("cli.js")
            .to_string_lossy()
            .into_owned();

        assert_eq!(
            Value::Object(spec.server_entry(dir, false)),
            json!({
                "command": "~/.smelt/bin/smelt-agent",
                "args": ["--no-install", script, "--extension"],
                "env": { "DEBUG": "1", "BUN_BE_BUN": "1" },
                "exposure": "deferred"
            })
        );
        assert_eq!(
            spec.server_entry(dir, true)["args"],
            json!([
                "--no-install",
                script,
                "--cdp-endpoint",
                "http://127.0.0.1:9222"
            ])
        );
    }

    #[test]
    fn url_plugin_entry_is_the_config_as_written() {
        let config =
            json!({ "url": "https://mcp.figma.com/mcp", "oauth": { "clientName": "Claude Code" } });
        let spec = parse_manifest(&manifest(json!({ "server": "figma", "config": config })))
            .unwrap()
            .mcp;
        assert_eq!(
            Value::Object(spec.server_entry(Path::new("/x"), true)),
            config
        );
    }

    #[test]
    fn rejects_manifests_that_cannot_become_one_working_entry() {
        let url = json!({ "url": "https://example.com/mcp" });
        for (mcp, why) in [
            (json!({ "server": "a", "config": {} }), "exactly one"),
            (
                json!({ "server": "a", "run": "x.js", "config": url }),
                "exactly one",
            ),
            (
                json!({ "server": "a", "run": "x.js", "config": {}, "on_remote_desktop": url }),
                "exactly one",
            ),
            (
                json!({ "server": "a", "run": "x.js", "config": { "command": "npx" } }),
                "command",
            ),
            (
                json!({ "server": "a", "run": "../x.js", "config": {} }),
                "relative path",
            ),
            (
                json!({ "server": "a", "run": "/x.js", "config": {} }),
                "relative path",
            ),
            (
                json!({ "server": "a", "run": "a//x.js", "config": {} }),
                "relative path",
            ),
            (
                json!({ "server": "a", "run": "x.js", "config": { "args": "--x" } }),
                "array",
            ),
            (
                json!({ "server": "My_Server", "config": url }),
                "server name",
            ),
            (json!({ "server": "a--b", "config": url }), "server name"),
            (
                json!({ "server": "a", "config": url, "extra": 1 }),
                "unknown field",
            ),
        ] {
            let error = rejects(mcp.clone());
            assert!(error.contains(why), "{mcp}: {error}");
        }
    }

    #[test]
    fn rejects_non_mcp_and_ui_manifests() {
        let mcp = json!({ "server": "a", "config": { "url": "https://example.com/mcp" } });
        assert!(
            parse_manifest(&json!({ "id": "a.b", "version": "1.0.0" }).to_string())
                .unwrap_err()
                .contains("no `mcp`")
        );
        assert!(
            parse_manifest(
                &json!({ "id": "a.b", "version": "1.0.0", "entry": "nsh.tsx", "mcp": mcp })
                    .to_string()
            )
            .unwrap_err()
            .contains("`entry`")
        );
        assert!(
            parse_manifest(&json!({ "id": "../a", "version": "1.0.0", "mcp": mcp }).to_string())
                .unwrap_err()
                .contains("invalid plugin id")
        );
    }
}
