//! 装在这台机器上的 MCP 插件：`~/.smelt/mcp/<插件 id>/smelt-plugin.json`，只存配置清单。
//! 插件提供的服务器写在 Pi 的 `mcp.json` 里，和用户自己写的一样启停、登录、勾给智能体；删这台
//! 服务器时连插件目录一起删（`pi_service::remove_mcp_server`）。格式见 `docs/mcp-plugins.md`。

use std::fs;
use std::path::{Path, PathBuf};
use std::sync::{Mutex, PoisonError};

use smelt_model::mcp_plugin::{MANIFEST_FILE, McpPluginManifest, McpPluginSpec, parse_manifest};
use tempfile::TempDir;

use crate::pi_model_settings::pi_agent_dir;

/// 查重、换目录、写 `mcp.json` 要一气做完：同时装两个服务器同名的插件，各自查重都会通过。
/// 删服务器也是一串多步动作，智能体勾选更新也会写 `mcp_servers`，都要走同一把锁，见 [`serialize`]。
static INSTALL_LOCK: Mutex<()> = Mutex::new(());

/// 在 MCP 服务器增删与智能体勾选更新的串行边界里做一件事。删服务器要连着清智能体勾选、删插件
/// 目录、删 `mcp.json` 条目：中间放一次安装进来，装好的条目就会被随后的删除删掉，只剩没人认领的
/// 插件目录；中间放一次勾选更新进来，刚清掉的勾选又会被写回库，以后装回同名服务器时自动生效。
pub(crate) fn serialize<T, E>(run: impl FnOnce() -> Result<T, E>) -> Result<T, E> {
    let _guard = INSTALL_LOCK.lock().unwrap_or_else(PoisonError::into_inner);
    run()
}

#[derive(Clone, Debug, PartialEq)]
pub struct InstalledMcpPlugin {
    pub id: String,
    pub version: String,
    pub mcp: McpPluginSpec,
}

pub(crate) fn root() -> Result<PathBuf, String> {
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

    serialize(|| replace_plugin(root, agent_dir, &manifest, staging.path(), remote_desktop))?;
    Ok(InstalledMcpPlugin {
        id: manifest.id,
        version: manifest.version,
        mcp: manifest.mcp,
    })
}

/// 持锁执行：查重、把新清单换进插件目录、写 `mcp.json`。中途失败时把目录恢复成原样，
/// 清单和生效的服务器配置不能一半新一半旧。
fn replace_plugin(
    root: &Path,
    agent_dir: &Path,
    manifest: &McpPluginManifest,
    staging: &Path,
    remote_desktop: bool,
) -> Result<(), String> {
    let server = &manifest.mcp.server;
    let dir = root.join(&manifest.id);
    for other in installed_at(root) {
        // 智能体勾选、登录都按服务器名记，改了名就成了另一台服务器，旧名下的条目也会失效。
        if other.id == manifest.id {
            if other.mcp.server != *server {
                return Err(format!(
                    "This version renames the MCP server from {} to {server}; remove {} first",
                    other.mcp.server, other.mcp.server
                ));
            }
            continue;
        }
        // 大小写不敏感的卷（macOS、Windows 默认）上只差大小写的 id 落在同一个目录里，
        // 按字符串查重看不出来，装上就会把另一插件的清单覆盖掉。
        if same_directory(&root.join(&other.id), &dir) {
            return Err(format!(
                "The plugin {} is already installed in the same directory on this filesystem; remove {} first",
                other.id, other.id
            ));
        }
        if other.mcp.server == *server {
            return Err(format!(
                "The plugin {} already provides the MCP server {server}",
                other.id
            ));
        }
    }

    let old = if dir.exists() {
        Some(set_aside(root, &dir)?)
    } else {
        None
    };
    if let Err(error) = fs::rename(staging, &dir) {
        if let Some(old) = &old {
            let _ = fs::rename(old.path().join("old"), &dir);
        }
        return Err(format!(
            "Couldn't move the plugin into {}: {error}",
            dir.display()
        ));
    }
    if let Err(error) = crate::pi_mcp::put_pi_mcp_server_at(
        agent_dir,
        server,
        manifest.mcp.server_entry(remote_desktop),
    ) {
        return Err(roll_back_plugin(root, &dir, old, error));
    }
    drop(old);
    Ok(())
}

/// 写 `mcp.json` 失败：撤掉刚放进来的新清单，有上一版就放回去（首次安装则什么都不留）。
/// 返回给用户看的错误；恢复也失败时把两件事都写进错误里，磁盘上留着的那份也说明在哪。
fn roll_back_plugin(root: &Path, dir: &Path, old: Option<TempDir>, error: String) -> String {
    // 先落成变量，别让带 Drop 的临时目录留在 `if let` 的条件里活到整个块结束。
    let removed = set_aside(root, dir);
    if let Err(undo) = removed {
        let mut message = format!(
            "{error}; the new plugin files at {} couldn't be removed: {undo}",
            dir.display()
        );
        // 新清单撤不掉也得留住上一版，不能随 `old` 一起删了。
        if let Some(old) = old {
            let kept = old.keep();
            message.push_str(&format!(
                "; the previous version is kept at {}",
                kept.join("old").display()
            ));
        }
        return message;
    }
    let Some(old) = old else {
        return error;
    };
    let previous = old.path().join("old");
    match fs::rename(&previous, dir) {
        Ok(()) => error,
        Err(restore) => {
            let kept = old.keep();
            format!(
                "{error}; the previous version couldn't be put back ({restore}), it's kept at {}",
                kept.join("old").display()
            )
        }
    }
}

/// 两个插件目录在这台机器的文件系统上是不是同一个目录。大小写不敏感的卷上 `demo.alpha` 和
/// `DEMO.ALPHA` 是同一个目录，路径字符串看不出来，要按文件身份比。
fn same_directory(a: &Path, b: &Path) -> bool {
    #[cfg(unix)]
    {
        use std::os::unix::fs::MetadataExt as _;
        match (fs::metadata(a), fs::metadata(b)) {
            (Ok(a), Ok(b)) => a.dev() == b.dev() && a.ino() == b.ino(),
            _ => false,
        }
    }
    #[cfg(not(unix))]
    {
        // Windows 上 canonicalize 会解析成磁盘上的实际大小写。
        match (fs::canonicalize(a), fs::canonicalize(b)) {
            (Ok(a), Ok(b)) => a == b,
            _ => false,
        }
    }
}

/// 按 `root` 删掉提供 `server` 的插件目录；不是插件装的服务器什么也不做。
///
/// 删服务器还要接着删 `mcp.json` 里的条目，两步要在同一把 [`serialize`] 锁里做完，
/// 见 `pi_service::remove_mcp_server`。
pub(crate) fn remove_server_plugin_locked(root: &Path, server: &str) -> Result<(), String> {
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

        let remove = |server| serialize(|| remove_server_plugin_locked(&machine.root, server));
        remove("a").unwrap();
        remove("hand-written").unwrap();

        let ids: Vec<_> = installed_at(&machine.root)
            .into_iter()
            .map(|plugin| plugin.id)
            .collect();
        assert_eq!(ids, ["ai.smelt.mcp.b"]);
        assert_eq!(fs::read_dir(&machine.root).unwrap().count(), 1);
    }

    /// 写 `mcp.json` 失败时不能留下和配置对不上的清单：升级失败还是原来的版本，修好配置再装能接上。
    #[test]
    fn a_failed_config_write_leaves_the_previous_version_in_place() {
        let machine = Machine::new();
        let v1 = manifest("ai.smelt.mcp.demo", "1.0.0", "demo");
        machine.install(&v1).unwrap();

        // 读不了的 `mcp.json` 让写配置那一步失败。
        fs::write(machine.agent_dir.join("mcp.json"), "{ not json").unwrap();
        let error = machine
            .install(&manifest("ai.smelt.mcp.demo", "2.0.0", "demo"))
            .unwrap_err();
        assert!(error.contains("couldn't parse"), "{error}");

        let installed = installed_at(&machine.root);
        assert_eq!(installed.len(), 1);
        assert_eq!(installed[0].version, "1.0.0");
        assert_eq!(fs::read_dir(&machine.root).unwrap().count(), 1);

        fs::write(machine.agent_dir.join("mcp.json"), "{}").unwrap();
        assert_eq!(
            machine
                .install(&manifest("ai.smelt.mcp.demo", "2.0.0", "demo"))
                .unwrap()
                .version,
            "2.0.0"
        );
        assert_eq!(
            machine.servers()["demo"]["args"],
            json!(["x", "--bun", "demo-mcp@2.0.0"])
        );
    }

    /// 首次安装写配置失败时，刚放进来的清单也要撤掉，不能留下没有服务器条目的孤儿插件。
    #[test]
    fn a_failed_first_config_write_leaves_no_plugin_behind() {
        let machine = Machine::new();
        fs::create_dir_all(&machine.agent_dir).unwrap();
        fs::write(machine.agent_dir.join("mcp.json"), "{ not json").unwrap();

        let error = machine
            .install(&manifest("ai.smelt.mcp.demo", "1.0.0", "demo"))
            .unwrap_err();
        assert!(error.contains("couldn't parse"), "{error}");

        assert!(installed_at(&machine.root).is_empty());
        assert_eq!(fs::read_dir(&machine.root).unwrap().count(), 0);
    }

    /// 大小写不敏感的卷上，只差大小的两个 id 是同一个目录，后装的不能把先装的清单覆盖掉。
    /// 区分大小写的卷上两者是不同的插件，可以各自安装。
    #[test]
    fn ids_that_only_differ_in_case_dont_overwrite_each_other() {
        let machine = Machine::new();
        let first = manifest("ai.smelt.mcp.demo", "1.0.0", "alpha");
        let second = manifest("AI.SMELT.MCP.DEMO", "1.0.0", "beta");
        machine.install(&first).unwrap();

        let result = machine.install(&second);

        let shared_dir = same_directory(
            &machine.root.join("ai.smelt.mcp.demo"),
            &machine.root.join("AI.SMELT.MCP.DEMO"),
        );
        if shared_dir {
            let error = result.unwrap_err();
            assert!(error.contains("ai.smelt.mcp.demo"), "{error}");
            let installed = installed_at(&machine.root);
            assert_eq!(installed.len(), 1);
            assert_eq!(installed[0].id, "ai.smelt.mcp.demo");
            assert_eq!(installed[0].mcp.server, "alpha");
            assert!(machine.servers().get("beta").is_none());
            assert_eq!(
                machine.servers()["alpha"]["args"],
                json!(["x", "--bun", "alpha-mcp@1.0.0"])
            );
        } else {
            result.unwrap();
            assert_eq!(installed_at(&machine.root).len(), 2);
        }
    }

    /// 删服务器走到一半（插件目录已删、`mcp.json` 条目还在）时，同名的安装要等删完再进来，
    /// 否则装好的条目会被随后的删除删掉，只剩没人认领的插件目录。
    #[test]
    fn installing_the_same_server_waits_for_a_removal_in_progress() {
        let machine = Machine::new();
        let text = manifest("ai.smelt.mcp.demo", "1.0.0", "demo");
        machine.install(&text).unwrap();

        let (entered_tx, entered_rx) = std::sync::mpsc::channel();
        let (resume_tx, resume_rx) = std::sync::mpsc::channel::<()>();
        crate::pi_service::set_after_plugin_removed_hook(Some(Box::new(move || {
            entered_tx.send(()).unwrap();
            resume_rx.recv().unwrap();
        })));
        let remover = {
            let (root, agent_dir) = (machine.root.clone(), machine.agent_dir.clone());
            std::thread::spawn(move || {
                crate::pi_service::remove_mcp_server_with(&root, &agent_dir, "demo", || Ok(()))
            })
        };
        entered_rx.recv().unwrap();

        let (installed_tx, installed_rx) = std::sync::mpsc::channel();
        let installer = {
            let (root, agent_dir, text) = (machine.root.clone(), machine.agent_dir.clone(), text);
            std::thread::spawn(move || {
                let result = install_at(&root, &agent_dir, &text, false);
                installed_tx.send(()).unwrap();
                result
            })
        };
        let install_finished_early = installed_rx
            .recv_timeout(std::time::Duration::from_millis(300))
            .is_ok();
        resume_tx.send(()).unwrap();
        remover.join().unwrap().unwrap();
        installer.join().unwrap().unwrap();
        assert!(
            !install_finished_early,
            "the install finished while the removal was still in progress"
        );

        // 删完再装：服务器条目和插件清单都在，配套一致。
        assert_eq!(installed_at(&machine.root).len(), 1);
        assert_eq!(
            machine.servers()["demo"]["args"],
            json!(["x", "--bun", "demo-mcp@1.0.0"])
        );
    }

    /// 回滚连新目录都撤不掉时，也不能把保存的上一版随临时目录一起删掉，错误里要写明它在哪。
    #[test]
    fn a_rollback_that_cant_remove_the_new_dir_keeps_the_previous_version() {
        let temp = tempfile::tempdir().unwrap();
        let root = temp.path().join("mcp");
        fs::create_dir_all(&root).unwrap();
        let aside = hidden_temp_dir(&root, ".removing-").unwrap();
        fs::create_dir_all(aside.path().join("old")).unwrap();
        fs::write(aside.path().join("old").join(MANIFEST_FILE), "{}").unwrap();
        let previous = aside.path().join("old");

        // 新目录已经不在，`set_aside` 失败，走的是回滚自己也没撤成新清单那条分支。
        let error = roll_back_plugin(
            &root,
            &root.join("ai.smelt.mcp.demo"),
            Some(aside),
            "config write failed".into(),
        );

        assert!(error.contains("couldn't be removed"), "{error}");
        assert!(error.contains(&previous.display().to_string()), "{error}");
        assert!(previous.join(MANIFEST_FILE).is_file());
    }

    /// 删服务器先清掉智能体的勾选，另一个客户端随后保存时又把同一台服务器勾了上去：
    /// 更新要等整个删除做完，已经删掉的服务器不能再回到勾选里。
    #[test]
    fn an_agent_update_racing_a_removal_does_not_leave_the_selection_behind() {
        let machine = Machine::new();
        machine
            .install(&manifest("ai.smelt.mcp.demo", "1.0.0", "demo"))
            .unwrap();
        let db = tempfile::tempdir().unwrap();
        let store =
            smelt_store::Store::open_or_create(db.path().join(smelt_store::DATABASE_FILE_NAME))
                .unwrap();
        crate::agent_definition_store::create_agent_definition_on(
            &store,
            &machine.agent_dir,
            crate::agent_definition_store::AgentDefinitionCreate {
                id: Some("writer".into()),
                name: "写作".into(),
                mcp_servers: vec!["demo".into()],
                ..Default::default()
            },
        )
        .unwrap();

        let (entered_tx, entered_rx) = std::sync::mpsc::channel();
        let (resume_tx, resume_rx) = std::sync::mpsc::channel::<()>();
        crate::pi_service::set_after_plugin_removed_hook(Some(Box::new(move || {
            entered_tx.send(()).unwrap();
            resume_rx.recv().unwrap();
        })));
        let (root, agent_dir) = (machine.root, machine.agent_dir);
        let remover = {
            let (agent_dir, store) = (agent_dir.clone(), store.clone());
            std::thread::spawn(move || {
                crate::pi_service::remove_mcp_server_with(&root, &agent_dir, "demo", || {
                    crate::agent_definition_store::forget_mcp_server_on(&store, "demo")
                        .map_err(|error| error.to_string())
                })
            })
        };
        entered_rx.recv().unwrap();

        let (updated_tx, updated_rx) = std::sync::mpsc::channel();
        let updater = {
            let store = store.clone();
            std::thread::spawn(move || {
                // 另一个客户端手里还拿着删之前的勾选，保存时把 demo 又写了一遍。
                let result = crate::agent_definition_store::update_agent_definition_on(
                    &store,
                    &agent_dir,
                    "writer",
                    crate::agent_definition_store::AgentDefinitionPatch {
                        mcp_servers: Some(vec!["demo".into()]),
                        ..Default::default()
                    },
                );
                updated_tx.send(()).unwrap();
                result
            })
        };
        let update_finished_early = updated_rx
            .recv_timeout(std::time::Duration::from_millis(300))
            .is_ok();
        resume_tx.send(()).unwrap();
        remover.join().unwrap().unwrap();
        let updated = updater.join().unwrap().unwrap();
        assert!(
            !update_finished_early,
            "the agent update finished while the removal was still in progress"
        );

        assert!(updated.mcp_servers.is_empty(), "{:?}", updated.mcp_servers);
        let stored =
            crate::agent_definition_store::get_agent_definition_on(&store, "writer").unwrap();
        assert!(stored.mcp_servers.is_empty(), "{:?}", stored.mcp_servers);
    }
}
