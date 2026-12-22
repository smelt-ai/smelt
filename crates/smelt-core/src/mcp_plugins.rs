//! 装在这台机器上的 MCP 插件：`~/.smelt/mcp/<插件 id>/`，一个插件一个目录，清单和服务器代码都在
//! 里面。插件提供的服务器写在 Pi 的 `mcp.json` 里，和用户自己写的一样启停、登录、勾给智能体；删这台
//! 服务器时连插件目录一起删（`pi_service::remove_mcp_server`）。格式见 `docs/mcp-plugins.md`。

use std::fs::{self, File};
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

/// 装上 `archive`（这台机器上的 tar.gz 插件包）。同一个插件装过就整个换掉，用户停用过的服务器
/// 换完还是停用。
pub fn install(archive: &Path) -> Result<InstalledMcpPlugin, String> {
    install_at(
        &root()?,
        &pi_agent_dir(),
        archive,
        smelt_paths::remote_desktop_installed(),
    )
}

fn install_at(
    root: &Path,
    agent_dir: &Path,
    archive: &Path,
    remote_desktop: bool,
) -> Result<InstalledMcpPlugin, String> {
    fs::create_dir_all(root)
        .map_err(|error| format!("Couldn't create {}: {error}", root.display()))?;
    let staging = hidden_temp_dir(root, ".installing-")?;
    unpack(archive, staging.path())?;
    let text = fs::read_to_string(staging.path().join(MANIFEST_FILE))
        .map_err(|error| format!("The package has no readable {MANIFEST_FILE}: {error}"))?;
    let manifest = parse_manifest(&text)?;
    if let (Some(run), Some(file)) = (&manifest.mcp.run, manifest.mcp.run_file(staging.path()))
        && !file.is_file()
    {
        return Err(format!("The package has no {run}, which `run` points to"));
    }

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
        manifest.mcp.server_entry(&dir, remote_desktop),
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

/// 只解普通文件和目录：软链、硬链可能指到插件目录外面，设备文件更不该有。
fn unpack(archive: &Path, into: &Path) -> Result<(), String> {
    let unreadable =
        |error: std::io::Error| format!("Couldn't unpack {}: {error}", archive.display());
    let file = File::open(archive)
        .map_err(|error| format!("Couldn't open {}: {error}", archive.display()))?;
    let mut tar = tar::Archive::new(flate2::read::GzDecoder::new(file));
    for entry in tar.entries().map_err(unreadable)? {
        let mut entry = entry.map_err(unreadable)?;
        let kind = entry.header().entry_type();
        if !kind.is_file() && !kind.is_dir() {
            continue;
        }
        if !entry.unpack_in(into).map_err(unreadable)? {
            return Err(format!(
                "The package has a path outside the plugin: {}",
                entry.path().map_err(unreadable)?.display()
            ));
        }
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::{Value, json};

    struct Machine {
        _temp: TempDir,
        root: PathBuf,
        agent_dir: PathBuf,
        packages: PathBuf,
    }

    impl Machine {
        fn new() -> Self {
            let temp = tempfile::tempdir().unwrap();
            let [root, agent_dir, packages] =
                ["mcp", "agent", "packages"].map(|name| temp.path().join(name));
            fs::create_dir_all(&agent_dir).unwrap();
            fs::create_dir_all(&packages).unwrap();
            Self {
                _temp: temp,
                root,
                agent_dir,
                packages,
            }
        }

        fn install(&self, archive: &Path) -> Result<InstalledMcpPlugin, String> {
            install_at(&self.root, &self.agent_dir, archive, false)
        }

        fn servers(&self) -> Value {
            let text = fs::read_to_string(self.agent_dir.join("mcp.json")).unwrap();
            serde_json::from_str::<Value>(&text).unwrap()["mcpServers"].clone()
        }

        /// 照市场的打法（`tar -czf 包 -C 目录 .`）：包里是 `./` 开头的相对路径。
        fn package(&self, name: &str, files: &[(&str, &str)]) -> PathBuf {
            let path = self.packages.join(format!("{name}.tar.gz"));
            let gz = flate2::write::GzEncoder::new(
                File::create(&path).unwrap(),
                flate2::Compression::fast(),
            );
            let mut tar = tar::Builder::new(gz);
            for (file, content) in files {
                let mut header = tar::Header::new_gnu();
                header.set_size(content.len() as u64);
                header.set_mode(0o644);
                tar.append_data(&mut header, format!("./{file}"), content.as_bytes())
                    .unwrap();
            }
            tar.into_inner().unwrap().finish().unwrap();
            path
        }
    }

    fn manifest(id: &str, version: &str, server: &str) -> String {
        json!({
            "id": id,
            "version": version,
            "mcp": { "server": server, "run": "server/cli.js", "config": { "args": ["--stdio"] } }
        })
        .to_string()
    }

    #[test]
    fn installed_server_runs_the_script_unpacked_into_the_plugin_dir() {
        let machine = Machine::new();
        let package = machine.package(
            "demo",
            &[
                (
                    "smelt-plugin.json",
                    &manifest("ai.smelt.mcp.demo", "1.0.0", "demo"),
                ),
                ("server/cli.js", "console.log(1)"),
            ],
        );

        let plugin = machine.install(&package).unwrap();

        assert_eq!(
            (plugin.id.as_str(), plugin.version.as_str()),
            ("ai.smelt.mcp.demo", "1.0.0")
        );
        let entry = &machine.servers()["demo"];
        assert_eq!(entry["command"], "~/.smelt/bin/smelt-agent");
        let script = PathBuf::from(entry["args"][1].as_str().unwrap());
        assert_eq!(fs::read_to_string(&script).unwrap(), "console.log(1)");
        assert!(script.starts_with(machine.root.join("ai.smelt.mcp.demo")));
        assert_eq!(installed_at(&machine.root), vec![plugin]);
    }

    #[test]
    fn reinstall_replaces_the_files_and_keeps_the_server_disabled() {
        let machine = Machine::new();
        let v1 = machine.package(
            "v1",
            &[
                (
                    "smelt-plugin.json",
                    &manifest("ai.smelt.mcp.demo", "1.0.0", "demo"),
                ),
                ("server/cli.js", "v1"),
                ("server/only-in-v1.js", "v1"),
            ],
        );
        let v2 = machine.package(
            "v2",
            &[
                (
                    "smelt-plugin.json",
                    &manifest("ai.smelt.mcp.demo", "2.0.0", "demo"),
                ),
                ("server/cli.js", "v2"),
            ],
        );
        machine.install(&v1).unwrap();
        crate::pi_mcp::set_pi_mcp_server_enabled_at(&machine.agent_dir, "demo", false).unwrap();

        assert_eq!(machine.install(&v2).unwrap().version, "2.0.0");

        let dir = machine.root.join("ai.smelt.mcp.demo");
        assert_eq!(fs::read_to_string(dir.join("server/cli.js")).unwrap(), "v2");
        assert!(!dir.join("server/only-in-v1.js").exists());
        assert_eq!(machine.servers()["demo"]["enabled"], false);
        let leftovers: Vec<_> = fs::read_dir(&machine.root).unwrap().collect();
        assert_eq!(leftovers.len(), 1, "{leftovers:?}");
    }

    #[test]
    fn refuses_a_server_name_another_plugin_provides_or_a_renamed_server() {
        let machine = Machine::new();
        let first = machine.package(
            "a",
            &[
                (
                    "smelt-plugin.json",
                    &manifest("ai.smelt.mcp.a", "1.0.0", "demo"),
                ),
                ("server/cli.js", "a"),
            ],
        );
        let same_server = machine.package(
            "b",
            &[
                (
                    "smelt-plugin.json",
                    &manifest("ai.smelt.mcp.b", "1.0.0", "demo"),
                ),
                ("server/cli.js", "b"),
            ],
        );
        let renamed = machine.package(
            "a2",
            &[
                (
                    "smelt-plugin.json",
                    &manifest("ai.smelt.mcp.a", "2.0.0", "other"),
                ),
                ("server/cli.js", "a2"),
            ],
        );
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
    fn refuses_a_package_whose_run_file_is_missing() {
        let machine = Machine::new();
        let package = machine.package(
            "demo",
            &[(
                "smelt-plugin.json",
                &manifest("ai.smelt.mcp.demo", "1.0.0", "demo"),
            )],
        );

        assert!(
            machine
                .install(&package)
                .unwrap_err()
                .contains("server/cli.js")
        );
        assert!(installed_at(&machine.root).is_empty());
    }

    #[test]
    fn links_in_the_package_are_not_unpacked_and_paths_cannot_escape() {
        let machine = Machine::new();
        let path = machine.packages.join("links.tar.gz");
        let gz = flate2::write::GzEncoder::new(
            File::create(&path).unwrap(),
            flate2::Compression::fast(),
        );
        let mut tar = tar::Builder::new(gz);
        let body = manifest("ai.smelt.mcp.demo", "1.0.0", "demo");
        for (name, content) in [("smelt-plugin.json", body.as_str()), ("server/cli.js", "x")] {
            let mut header = tar::Header::new_gnu();
            header.set_size(content.len() as u64);
            header.set_mode(0o644);
            tar.append_data(&mut header, name, content.as_bytes())
                .unwrap();
        }
        let mut link = tar::Header::new_gnu();
        link.set_entry_type(tar::EntryType::Symlink);
        link.set_size(0);
        tar.append_link(&mut link, "server/secrets", "/etc")
            .unwrap();
        tar.into_inner().unwrap().finish().unwrap();

        machine.install(&path).unwrap();
        assert!(
            fs::symlink_metadata(machine.root.join("ai.smelt.mcp.demo/server/secrets")).is_err()
        );

        // `tar::Header::set_path` 不让写 `..`，直接改头里的名字。
        let escape = machine.packages.join("escape.tar.gz");
        let gz = flate2::write::GzEncoder::new(
            File::create(&escape).unwrap(),
            flate2::Compression::fast(),
        );
        let mut tar = tar::Builder::new(gz);
        let mut header = tar::Header::new_old();
        header.as_old_mut().name[..9].copy_from_slice(b"../out.js");
        header.set_size(1);
        header.set_mode(0o644);
        header.set_cksum();
        tar.append(&header, &b"x"[..]).unwrap();
        tar.into_inner().unwrap().finish().unwrap();

        assert!(
            machine
                .install(&escape)
                .unwrap_err()
                .contains("outside the plugin")
        );
        assert!(!machine.root.parent().unwrap().join("out.js").exists());
    }

    #[test]
    fn removing_the_server_removes_only_its_plugin() {
        let machine = Machine::new();
        for (id, server) in [("ai.smelt.mcp.a", "a"), ("ai.smelt.mcp.b", "b")] {
            let package = machine.package(
                id,
                &[
                    ("smelt-plugin.json", &manifest(id, "1.0.0", server)),
                    ("server/cli.js", "x"),
                ],
            );
            machine.install(&package).unwrap();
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
