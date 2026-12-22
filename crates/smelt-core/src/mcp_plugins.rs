//! 装在这台机器上的 MCP 插件：`~/.smelt/mcp/<插件 id>/smelt-plugin.json`，只存配置清单。
//! 插件提供的服务器写在 Pi 的 `mcp.json` 里，和用户自己写的一样启停、登录、勾给智能体；删这台
//! 服务器时连插件目录一起删（`pi_service::remove_mcp_server`）。格式见 `docs/mcp-plugins.md`。

use std::fs;
use std::path::{Path, PathBuf};
use std::sync::{Mutex, PoisonError};

use smelt_model::mcp_plugin::{MANIFEST_FILE, McpPluginSpec, parse_manifest};
use tempfile::TempDir;

use crate::pi_model_settings::pi_agent_dir;

/// 查重、换目录、写 `mcp.json` 要一气做完：同时装两个服务器同名的插件，各自查重都会通过。
static INSTALL_LOCK: Mutex<()> = Mutex::new(());

#[derive(Clone, Debug, PartialEq)]
pub struct InstalledMcpPlugin {
    pub id: String,
    pub version: String,
    pub mcp: McpPluginSpec,
}

fn root() -> Result<PathBuf, String> {
    smelt_paths::smelt_home()
        .map(|home| home.join("mcp"))
        .ok_or_else(|| "Couldn't find the home directory".to_string())
}

pub fn installed() -> Vec<InstalledMcpPlugin> {
    root().map(|root| installed_at(&root)).unwrap_or_default()
}

/// 清单读不出、不合格的目录不算装着（装到一半的暂存目录以 `.` 开头，清单也不在那）。
fn installed_at(root: &Path) -> Vec<InstalledMcpPlugin> {
    let Ok(entries) = fs::read_dir(root) else {
        return Vec::new();
    };
    let mut plugins: Vec<_> = entries
        .filter_map(Result::ok)
        .filter_map(|entry| {
            let text = fs::read_to_string(entry.path().join(MANIFEST_FILE)).ok()?;
            let manifest = parse_manifest(&text).ok()?;
            (entry.file_name() == manifest.id.as_str()).then_some(InstalledMcpPlugin {
                id: manifest.id,
                version: manifest.version,
                mcp: manifest.mcp,
            })
        })
        .collect();
    plugins.sort_by(|a, b| a.id.cmp(&b.id));
    plugins
}

/// 按清单原文装上 MCP 插件。同一个插件装过就整个换掉，用户停用过的服务器换完还是停用。
pub fn install(manifest_text: &str) -> Result<InstalledMcpPlugin, String> {
    install_at(
        &root()?,
        &pi_agent_dir(),
        manifest_text,
        smelt_paths::remote_desktop_installed(),
    )
}

fn install_at(
    root: &Path,
    agent_dir: &Path,
    manifest_text: &str,
    remote_desktop: bool,
) -> Result<InstalledMcpPlugin, String> {
    let manifest = parse_manifest(manifest_text)?;
    fs::create_dir_all(root)
        .map_err(|error| format!("Couldn't create {}: {error}", root.display()))?;
    let staging = hidden_temp_dir(root, ".installing-")?;
    fs::write(staging.path().join(MANIFEST_FILE), manifest_text)
        .map_err(|error| format!("Couldn't write {MANIFEST_FILE}: {error}"))?;

    let _guard = INSTALL_LOCK.lock().unwrap_or_else(PoisonError::into_inner);
    let server = &manifest.mcp.server;
    for other in installed_at(root) {
        if other.id != manifest.id && other.mcp.server == *server {
            return Err(format!(
                "The plugin {} already provides the MCP server {server}",
                other.id
            ));
        }
        // 智能体勾选、登录都按服务器名记，改了名就成了另一台服务器，旧名下的条目也会失效。
        if other.id == manifest.id && other.mcp.server != *server {
            return Err(format!(
                "This version renames the MCP server from {} to {server}; remove {} first",
                other.mcp.server, other.mcp.server
            ));
        }
    }
    let dir = root.join(&manifest.id);
    let old = if dir.exists() {
        Some(set_aside(root, &dir)?)
    } else {
        None
    };
    if let Err(error) = fs::rename(staging.path(), &dir) {
        if let Some(old) = &old {
            let _ = fs::rename(old.path().join("old"), &dir);
        }
        return Err(format!(
            "Couldn't move the plugin into {}: {error}",
            dir.display()
        ));
    }
    drop(old);
    crate::pi_mcp::put_pi_mcp_server_at(
        agent_dir,
        server,
        manifest.mcp.server_entry(remote_desktop),
    )?;
    Ok(InstalledMcpPlugin {
        id: manifest.id,
        version: manifest.version,
        mcp: manifest.mcp,
    })
}

/// 删掉提供 `server` 的插件目录；不是插件装的服务器什么也不做。
pub fn remove_server_plugin(server: &str) -> Result<(), String> {
    remove_server_plugin_at(&root()?, server)
}

fn remove_server_plugin_at(root: &Path, server: &str) -> Result<(), String> {
    let _guard = INSTALL_LOCK.lock().unwrap_or_else(PoisonError::into_inner);
    for plugin in installed_at(root) {
        if plugin.mcp.server == server {
            drop(set_aside(root, &root.join(&plugin.id))?);
        }
    }
    Ok(())
}

/// 把插件目录挪进一个隐藏的临时目录，返回的临时目录一丢，里面的旧插件就删了。挪是一步：挪完
/// 这个插件就不算装着了，不会留下删到一半、清单还在的目录。
fn set_aside(root: &Path, dir: &Path) -> Result<TempDir, String> {
    let aside = hidden_temp_dir(root, ".removing-")?;
    fs::rename(dir, aside.path().join("old")).map_err(|error| {
        format!(
            "Couldn't remove {} (a running server may be using it): {error}",
            dir.display()
        )
    })?;
    Ok(aside)
}

/// 放在 `root` 里，和插件目录在同一个文件系统上才能一步挪过去；以 `.` 开头，不会被当成插件。
fn hidden_temp_dir(root: &Path, prefix: &str) -> Result<TempDir, String> {
    tempfile::Builder::new()
        .prefix(prefix)
        .tempdir_in(root)
        .map_err(|error| {
            format!(
                "Couldn't create a temporary directory in {}: {error}",
                root.display()
            )
        })
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::{Value, json};

    struct Machine {
        _temp: TempDir,
        root: PathBuf,
        agent_dir: PathBuf,
    }

    impl Machine {
        fn new() -> Self {
            let temp = tempfile::tempdir().unwrap();
            let [root, agent_dir] = ["mcp", "agent"].map(|name| temp.path().join(name));
            fs::create_dir_all(&agent_dir).unwrap();
            Self {
                _temp: temp,
                root,
                agent_dir,
            }
        }

        fn install(&self, manifest: &str) -> Result<InstalledMcpPlugin, String> {
            install_at(&self.root, &self.agent_dir, manifest, false)
        }

        fn install_on_remote_desktop(&self, manifest: &str) -> Result<InstalledMcpPlugin, String> {
            install_at(&self.root, &self.agent_dir, manifest, true)
        }

        fn servers(&self) -> Value {
            let text = fs::read_to_string(self.agent_dir.join("mcp.json")).unwrap();
            serde_json::from_str::<Value>(&text).unwrap()["mcpServers"].clone()
        }
    }

    fn manifest(id: &str, version: &str, server: &str) -> String {
        json!({
            "id": id,
            "version": version,
            "mcp": {
                "server": server,
                "config": {
                    "command": "~/.smelt/bin/smelt-agent",
                    "args": ["x", "--bun", format!("{server}-mcp@{version}")],
                    "env": { "BUN_BE_BUN": "1" }
                },
                "on_remote_desktop": {
                    "args": ["x", "--bun", format!("{server}-mcp@{version}"), "--cdp"]
                }
            }
        })
        .to_string()
    }

    #[test]
    fn installs_config_into_mcp_json_and_tracks_plugin_manifest() {
        let machine = Machine::new();
        let text = manifest("ai.smelt.mcp.demo", "1.0.0", "demo");

        let plugin = machine.install(&text).unwrap();

        assert_eq!(
            (plugin.id.as_str(), plugin.version.as_str()),
            ("ai.smelt.mcp.demo", "1.0.0")
        );
        let entry = &machine.servers()["demo"];
        assert_eq!(entry["command"], "~/.smelt/bin/smelt-agent");
        assert_eq!(entry["args"], json!(["x", "--bun", "demo-mcp@1.0.0"]));
        assert_eq!(installed_at(&machine.root), vec![plugin]);

        machine.install_on_remote_desktop(&text).unwrap();
        assert_eq!(
            machine.servers()["demo"]["args"],
            json!(["x", "--bun", "demo-mcp@1.0.0", "--cdp"])
        );
    }

    #[test]
    fn reinstall_updates_manifest_and_keeps_the_server_disabled() {
        let machine = Machine::new();
        let v1 = manifest("ai.smelt.mcp.demo", "1.0.0", "demo");
        let v2 = manifest("ai.smelt.mcp.demo", "2.0.0", "demo");
        machine.install(&v1).unwrap();
        crate::pi_mcp::set_pi_mcp_server_enabled_at(&machine.agent_dir, "demo", false).unwrap();

        assert_eq!(machine.install(&v2).unwrap().version, "2.0.0");

        assert_eq!(
            machine.servers()["demo"]["args"],
            json!(["x", "--bun", "demo-mcp@2.0.0"])
        );
        assert_eq!(machine.servers()["demo"]["enabled"], false);
        let leftovers: Vec<_> = fs::read_dir(&machine.root).unwrap().collect();
        assert_eq!(leftovers.len(), 1, "{leftovers:?}");
    }

    #[test]
    fn refuses_a_server_name_another_plugin_provides_or_a_renamed_server() {
        let machine = Machine::new();
        let first = manifest("ai.smelt.mcp.a", "1.0.0", "demo");
        let same_server = manifest("ai.smelt.mcp.b", "1.0.0", "demo");
        let renamed = manifest("ai.smelt.mcp.a", "2.0.0", "other");
        machine.install(&first).unwrap();

        assert!(
            machine
                .install(&same_server)
                .unwrap_err()
                .contains("ai.smelt.mcp.a")
        );
        assert!(machine.install(&renamed).unwrap_err().contains("renames"));
        assert_eq!(installed_at(&machine.root)[0].version, "1.0.0");
        assert_eq!(machine.servers().as_object().unwrap().len(), 1);
    }

    #[test]
    fn removing_the_server_removes_only_its_plugin() {
        let machine = Machine::new();
        for (id, server) in [("ai.smelt.mcp.a", "a"), ("ai.smelt.mcp.b", "b")] {
            machine.install(&manifest(id, "1.0.0", server)).unwrap();
        }

        remove_server_plugin_at(&machine.root, "a").unwrap();
        remove_server_plugin_at(&machine.root, "hand-written").unwrap();

        let ids: Vec<_> = installed_at(&machine.root)
            .into_iter()
            .map(|plugin| plugin.id)
            .collect();
        assert_eq!(ids, ["ai.smelt.mcp.b"]);
        assert_eq!(fs::read_dir(&machine.root).unwrap().count(), 1);
    }
}
