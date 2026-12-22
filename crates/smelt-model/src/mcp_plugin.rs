//! MCP 插件的清单（`smelt-plugin.json` 里的 `mcp` 字段）和它生成的 Pi `mcp.json` 条目。
//! MCP 插件只做声明式配置，不打包服务器代码。格式见 `docs/mcp-plugins.md`。

use serde::Deserialize;
use serde_json::{Map, Value};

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

/// 读 MCP 插件的清单并校验。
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
    for (where_, fields) in [
        ("config", Some(&spec.config)),
        ("on_remote_desktop", spec.on_remote_desktop.as_ref()),
    ] {
        let Some(fields) = fields else { continue };
        if fields.get("command").is_some_and(|v| !v.is_string()) {
            return Err(format!("`{where_}.command` must be a string"));
        }
        if fields.get("url").is_some_and(|v| !v.is_string()) {
            return Err(format!("`{where_}.url` must be a string"));
        }
        if fields.get("args").is_some_and(|args| !args.is_array()) {
            return Err(format!("`{where_}.args` must be an array"));
        }
        if fields.get("env").is_some_and(|env| !env.is_object()) {
            return Err(format!("`{where_}.env` must be an object"));
        }
    }
    for remote_desktop in [false, true] {
        let resolved = spec.config_for(remote_desktop);
        let has_url = resolved
            .get("url")
            .and_then(Value::as_str)
            .is_some_and(|url| !url.trim().is_empty());
        let has_command = resolved
            .get("command")
            .and_then(Value::as_str)
            .is_some_and(|cmd| !cmd.trim().is_empty());
        if has_url == has_command {
            return Err(
                "an MCP plugin needs exactly one of `config.command` and `config.url`".into(),
            );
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

impl McpPluginSpec {
    /// 有远程桌面的机器上，`on_remote_desktop` 的字段整个换掉 `config` 的同名字段。
    fn config_for(&self, remote_desktop: bool) -> Map<String, Value> {
        let mut config = self.config.clone();
        if remote_desktop && let Some(over) = &self.on_remote_desktop {
            config.extend(over.clone());
        }
        config
    }

    /// 写进 Pi `mcp.json` 的条目。
    pub fn server_entry(&self, remote_desktop: bool) -> Map<String, Value> {
        self.config_for(remote_desktop)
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
    fn command_plugin_entry_applies_remote_desktop_overrides() {
        let spec = parse_manifest(&manifest(json!({
            "server": "playwright",
            "config": {
                "command": "~/.smelt/bin/smelt-agent",
                "args": ["x", "--bun", "@playwright/mcp@0.0.87", "--extension"],
                "env": { "BUN_BE_BUN": "1" },
                "exposure": "deferred"
            },
            "on_remote_desktop": {
                "args": ["x", "--bun", "@playwright/mcp@0.0.87", "--cdp-endpoint", "http://127.0.0.1:9222"]
            }
        })))
        .unwrap()
        .mcp;

        assert_eq!(
            Value::Object(spec.server_entry(false)),
            json!({
                "command": "~/.smelt/bin/smelt-agent",
                "args": ["x", "--bun", "@playwright/mcp@0.0.87", "--extension"],
                "env": { "BUN_BE_BUN": "1" },
                "exposure": "deferred"
            })
        );
        assert_eq!(
            spec.server_entry(true)["args"],
            json!([
                "x",
                "--bun",
                "@playwright/mcp@0.0.87",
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
        assert_eq!(Value::Object(spec.server_entry(true)), config);
    }

    #[test]
    fn rejects_manifests_that_cannot_become_one_working_entry() {
        let url = json!({ "url": "https://example.com/mcp" });
        let cmd = json!({ "command": "npx", "args": ["-y", "demo"] });
        for (mcp, why) in [
            (json!({ "server": "a", "config": {} }), "exactly one"),
            (
                json!({ "server": "a", "config": { "command": "npx", "url": "https://example.com/mcp" } }),
                "exactly one",
            ),
            (
                json!({ "server": "a", "config": cmd, "on_remote_desktop": url }),
                "exactly one",
            ),
            (
                json!({ "server": "a", "config": { "command": 123 } }),
                "string",
            ),
            (
                json!({ "server": "a", "config": { "command": "npx", "args": "--x" } }),
                "array",
            ),
            (
                json!({ "server": "a", "config": { "command": "npx", "env": "x" } }),
                "object",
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
