//! 智能体插件目录：枚举 Pi 会话可加载的 skill 与 extension。
//!
//! 可勾选的是 skill（Agent Skills 能力包）和 extension（注册工具/命令的 TS 模块）。
//! MCP 服务器另有一份勾选（`AgentDefinition::mcp_servers`）：服务器本身是
//! `~/.pi/agent/mcp.json` 里的全局配置（见 `pi_mcp`），智能体只连自己勾的那几个。裸 Pi 会自动发现全局资源及受信任项目中的原生资源；
//! Smelt 的产品智能体则用勾选式加载：先关掉自动发现，再显式传入勾选插件和工作区技能。
//!
//! `discover_plugins` 只扫 Pi 自己也会自动发现的全局插件目录。智能体能勾选的是
//! `selectable_plugins`：再加上随 smelt-agent 发布的内置技能，它们不在 Pi 的发现路径上，
//! 只有勾选了才传。智能体 space 和绑定目录里的技能由 `workspace_skill_args` 单独显式加载，
//! 避免依赖 Pi 的 cwd / 项目信任推断。

pub use smelt_model::pi_plugin_catalog::*;

use std::collections::BTreeMap;
use std::path::{Path, PathBuf};

use crate::skills::scan::{self, Placement, Places, SkillCopy};
use crate::skills::{agents, ops};

/// Pi 会话命令列表（`get_commands`）里技能条目的名字前缀：技能 `foo` 的命令是 `/skill:foo`。
/// 会话实际加载了哪些技能，以这份列表为准。
pub const PI_SKILL_COMMAND_PREFIX: &str = "skill:";

/// 把工作区自带的技能目录换成 Pi 的显式加载参数。
///
/// 为什么必须显式加载：会话 cwd 是智能体自己的 space，绑定目录压根不是 cwd，
/// Pi 的项目级发现扫不到；而且勾选式加载已经下发了 `--no-skills` 关掉全部自动
/// 发现。`--skill` 在 `--no-skills` 之后仍然生效，且接受目录并递归找 `SKILL.md`，
/// 所以整包传目录就够了，不用逐个枚举。
pub fn workspace_skill_args(roots: &[PathBuf]) -> Vec<String> {
    let mut args = Vec::new();
    let mut seen = std::collections::BTreeSet::new();
    for root in roots {
        for relative in WORKSPACE_SKILL_DIRS {
            let dir = root.join(relative);
            if !dir.is_dir() {
                continue;
            }
            // 绑定目录可能与 space 重合，或经软链指向同一处；按真实路径去重，
            // 否则同一个技能会被加载两遍。
            let key = std::fs::canonicalize(&dir).unwrap_or_else(|_| dir.clone());
            if !seen.insert(key) {
                continue;
            }
            args.push(PiPluginKind::Skill.load_flag().to_string());
            args.push(dir.to_string_lossy().into_owned());
        }
    }
    args
}

/// 扫描 Pi 能用的全局技能和扩展。技能来自技能目录的统一扫描（见 [`crate::skills`]）：只列
/// Pi 读得到的几处（通用目录、旧位置、Pi 自己的目录）里的，同名的别的副本不管在哪都记进
/// `duplicates`，用哪份要用户挑。同一份被多处引用（软链）时按真实路径去重。
pub fn discover_plugins() -> Vec<PiPlugin> {
    let mut plugins = Vec::new();
    if let Ok(places) = Places::resolve(None) {
        collect_skills(&places, &mut plugins);
    }
    collect_extensions(&global_extension_root(), &mut plugins);
    dedupe(plugins)
}

/// 智能体可以勾选的插件：随 smelt-agent 发布的内置技能，加上全局目录里的。
pub fn selectable_plugins() -> Vec<PiPlugin> {
    let builtin = crate::managed_runtime::builtin_skills_dir()
        .map(|dir| builtin_skills_in(&dir))
        .unwrap_or_default();
    with_builtin(builtin, discover_plugins())
}

fn builtin_skills_in(dir: &Path) -> Vec<PiPlugin> {
    let Ok(entries) = std::fs::read_dir(dir) else {
        return Vec::new();
    };
    let origin = display_path(dir);
    entries
        .flatten()
        .filter_map(|entry| scan::read_copy(&entry.path(), Placement::Universal))
        .map(|copy| PiPlugin {
            builtin: true,
            origin: "Smelt".to_string(),
            ..skill_plugin(copy, origin.clone(), Vec::new())
        })
        .collect()
}

/// 同名时内置的算数：以前同步进 `~/.agents/skills` 的旧副本没清掉时会撞名，智能体勾的
/// 是同一个 id，该拿到跟着运行时走的那份。
fn with_builtin(builtin: Vec<PiPlugin>, global: Vec<PiPlugin>) -> Vec<PiPlugin> {
    let ids: std::collections::BTreeSet<String> =
        builtin.iter().map(|plugin| plugin.id.clone()).collect();
    let mut plugins = builtin;
    plugins.extend(
        global
            .into_iter()
            .filter(|plugin| !ids.contains(&plugin.id)),
    );
    dedupe(plugins)
}

/// 按真实路径去重；坏条目没有真实路径，用 id 兜底避免互相顶掉。
fn dedupe(plugins: Vec<PiPlugin>) -> Vec<PiPlugin> {
    let mut seen = BTreeMap::new();
    let mut out = Vec::new();
    for plugin in plugins {
        let key = std::fs::canonicalize(&plugin.path)
            .map(|path| path.to_string_lossy().into_owned())
            .unwrap_or_else(|_| format!("<unresolved>{}", plugin.id));
        if seen.insert(key, ()).is_none() {
            out.push(plugin);
        }
    }
    out.sort_by_key(|a| (a.kind, a.name.to_lowercase()));
    out
}

/// Pi 读得到的技能：在它会扫的那几处里有一份就算。
fn pi_reads(placement: Placement) -> bool {
    match placement {
        Placement::Universal | Placement::Legacy => true,
        Placement::Agent(label) => label == PI,
    }
}

/// 能力表里 Pi 的名字。
const PI: &str = "Pi";

fn collect_skills(places: &Places, out: &mut Vec<PiPlugin>) {
    let level = places.user_level();
    let mut skills = Vec::new();
    let mut broken = Vec::new();
    scan::scan_scope(
        level,
        &scan::installed_agents(places),
        &mut skills,
        &mut broken,
    );
    for skill in skills {
        let primary = SkillCopy {
            name: skill.name,
            description: skill.description,
            dir: skill.dir,
            placement: skill.placement,
            modified: skill.modified,
        };
        let mut copies: Vec<SkillCopy> = std::iter::once(primary).chain(skill.conflicts).collect();
        let Some(index) = copies.iter().position(|copy| pi_reads(copy.placement)) else {
            continue;
        };
        let chosen = copies.remove(index);
        let origin = display_path(chosen.dir.parent().unwrap_or(&chosen.dir));
        let duplicates = copies.into_iter().map(|copy| copy.dir).collect();
        out.push(skill_plugin(chosen, origin, duplicates));
    }
    let roots: Vec<PathBuf> = [Some(level.universal()), Some(level.legacy())]
        .into_iter()
        .chain([agents::find(PI).and_then(|pi| level.agent_dir(pi))])
        .flatten()
        .collect();
    // 断了的链接列出来让用户能删，而不是静默藏起来。
    for link in broken {
        let Some(parent) = link
            .path
            .parent()
            .filter(|parent| roots.iter().any(|root| root == parent))
        else {
            continue;
        };
        let name = link
            .path
            .file_name()
            .map(|name| name.to_string_lossy().into_owned())
            .unwrap_or_default();
        out.push(PiPlugin {
            id: plugin_id(PiPluginKind::Skill, &name),
            kind: PiPluginKind::Skill,
            name,
            description: String::new(),
            origin: display_path(parent),
            path: link.path,
            broken: Some("the link target doesn't exist".to_string()),
            builtin: false,
            legacy_location: false,
            duplicates: Vec::new(),
        });
    }
    for root in &roots {
        collect_markdown_skills(root, out);
    }
}

fn skill_plugin(copy: SkillCopy, origin: String, duplicates: Vec<PathBuf>) -> PiPlugin {
    let dir_name = copy
        .dir
        .file_name()
        .map(|name| name.to_string_lossy().into_owned())
        .unwrap_or_else(|| copy.name.clone());
    PiPlugin {
        id: plugin_id(PiPluginKind::Skill, &dir_name),
        kind: PiPluginKind::Skill,
        legacy_location: copy.placement == Placement::Legacy,
        name: copy.name,
        description: copy.description,
        path: copy.dir,
        origin,
        broken: None,
        builtin: false,
        duplicates,
    }
}

/// 技能目录根下的 `.md` 是 Pi 独有的单文件技能，别的 agent 不认，所以不在技能目录的统一扫描
/// 里。Pi 只把带 description 的当技能。
fn collect_markdown_skills(root: &Path, out: &mut Vec<PiPlugin>) {
    let Ok(entries) = std::fs::read_dir(root) else {
        return;
    };
    let origin = display_path(root);
    for entry in entries.flatten() {
        let path = entry.path();
        if !path.is_file() || path.extension().and_then(|ext| ext.to_str()) != Some("md") {
            continue;
        }
        let Some(stem) = path
            .file_stem()
            .map(|stem| stem.to_string_lossy().into_owned())
            .filter(|stem| !stem.starts_with('.'))
        else {
            continue;
        };
        let Ok(text) = std::fs::read_to_string(&path) else {
            continue;
        };
        let frontmatter = scan::Frontmatter::parse(&text);
        let description = frontmatter.description.unwrap_or_default();
        if description.trim().is_empty() {
            continue;
        }
        out.push(PiPlugin {
            id: plugin_id(PiPluginKind::Skill, &stem),
            kind: PiPluginKind::Skill,
            name: frontmatter
                .name
                .filter(|name| !name.trim().is_empty())
                .unwrap_or_else(|| stem.clone()),
            description,
            path,
            origin: origin.clone(),
            broken: None,
            builtin: false,
            legacy_location: false,
            duplicates: Vec::new(),
        });
    }
}

fn collect_extensions(root: &Path, out: &mut Vec<PiPlugin>) {
    let Ok(entries) = std::fs::read_dir(root) else {
        return;
    };
    let origin = display_path(root);
    for entry in entries.flatten() {
        let path = entry.path();
        let Some(raw_name) = path
            .file_name()
            .map(|name| name.to_string_lossy().into_owned())
        else {
            continue;
        };
        if raw_name.starts_with('.') {
            continue;
        }
        if !path.exists() {
            out.push(PiPlugin {
                id: plugin_id(PiPluginKind::Extension, &raw_name),
                kind: PiPluginKind::Extension,
                name: raw_name,
                description: String::new(),
                path,
                origin: origin.clone(),
                broken: Some("the link target doesn't exist".to_string()),
                builtin: false,
                legacy_location: false,
                duplicates: Vec::new(),
            });
            continue;
        }
        // Pi 认 `extensions/*.ts` 和 `extensions/*/index.ts` 两种形态。
        let (entry_path, name) = if path.is_dir() {
            let index = path.join("index.ts");
            if !index.is_file() {
                continue;
            }
            (path, raw_name)
        } else if path.extension().and_then(|ext| ext.to_str()) == Some("ts") {
            let stem = path
                .file_stem()
                .map(|stem| stem.to_string_lossy().into_owned())
                .unwrap_or_else(|| raw_name.clone());
            (path, stem)
        } else {
            continue;
        };
        let description = read_extension_summary(&entry_path);
        out.push(PiPlugin {
            id: plugin_id(PiPluginKind::Extension, &name),
            kind: PiPluginKind::Extension,
            name,
            description,
            path: entry_path,
            origin: origin.clone(),
            broken: None,
            builtin: false,
            legacy_location: false,
            duplicates: Vec::new(),
        });
    }
}

/// 取 extension 顶部的注释当简介。Pi 的 extension 没有 manifest，只能这样给个人话提示。
fn read_extension_summary(path: &Path) -> String {
    let file = if path.is_dir() {
        path.join("index.ts")
    } else {
        path.to_path_buf()
    };
    let Ok(text) = std::fs::read_to_string(&file) else {
        return String::new();
    };
    for line in text.lines().take(20) {
        let line = line.trim();
        let comment = line
            .strip_prefix("///")
            .or_else(|| line.strip_prefix("//"))
            .or_else(|| line.strip_prefix("*"));
        if let Some(comment) = comment {
            let comment = comment.trim();
            if !comment.is_empty() && !comment.starts_with("eslint") {
                return comment.to_string();
            }
        }
    }
    String::new()
}

fn display_path(path: &Path) -> String {
    let text = path.to_string_lossy();
    if let Some(home) = dirs::home_dir()
        && let Ok(rest) = path.strip_prefix(&home)
    {
        return format!("~/{}", rest.to_string_lossy());
    }
    text.into_owned()
}

/// 从本地路径导入一个插件：技能装进通用目录 `~/.agents/skills` 并补上兼容链接（同技能面板的
/// 导入），扩展装进 Pi 的扩展目录。已有同名的整个换掉，旧的进回收目录。返回新插件的 id。
pub fn import_plugin(kind: PiPluginKind, source: &Path) -> Result<String, String> {
    let places = Places::resolve(None)?;
    match kind {
        PiPluginKind::Skill => {
            let request = ops::ScopeRequest {
                universal: true,
                labels: Vec::new(),
                project_scope: false,
            };
            let installed = ops::import(&places, &request, source)?;
            Ok(plugin_id(PiPluginKind::Skill, &name_of(&installed)?))
        }
        PiPluginKind::Extension => {
            let ok = (source.is_file()
                && source.extension().and_then(|ext| ext.to_str()) == Some("ts"))
                || (source.is_dir() && source.join("index.ts").is_file());
            if !ok {
                return Err(
                    "An extension must be a .ts file or a directory that contains index.ts"
                        .to_string(),
                );
            }
            let destination = global_extension_root().join(name_of(source)?);
            ops::install_copy(&places, &ops::trash_root(&places), source, &destination)?;
            let name = if destination.is_file() {
                destination.file_stem()
            } else {
                destination.file_name()
            };
            let name = name
                .map(|name| name.to_string_lossy().into_owned())
                .ok_or_else(|| "can't determine the plugin name".to_string())?;
            Ok(plugin_id(PiPluginKind::Extension, &name))
        }
    }
}

fn name_of(path: &Path) -> Result<String, String> {
    path.file_name()
        .map(|name| name.to_string_lossy().into_owned())
        .ok_or_else(|| "can't determine the plugin name".to_string())
}

/// 同名几份里以 `keep` 那份为准：别的进回收目录（同技能面板的「以哪份为准」）。留下的那份
/// Pi 读不到（在别家 agent 自己的目录里）或在旧位置，就移到通用目录，Pi 和别的 agent 都读得到。
/// 只有一份时就是把它移到通用目录。
pub fn adopt_skill(plugin: &PiPlugin, keep: &Path) -> Result<(), String> {
    adopt_skill_in(&Places::resolve(None)?, plugin, keep)
}

fn adopt_skill_in(places: &Places, plugin: &PiPlugin, keep: &Path) -> Result<(), String> {
    if plugin.path != keep && !plugin.duplicates.iter().any(|copy| copy == keep) {
        return Err(format!("{} isn't a copy of this skill", keep.display()));
    }
    let skill = ops::locate(places, keep)?;
    if !skill.conflicts.is_empty() {
        ops::resolve_conflict(places, &skill.dir, keep)?;
    }
    let placement = ops::locate(places, keep)?.placement;
    if placement == Placement::Legacy || !pi_reads(placement) {
        let request = ops::ScopeRequest {
            universal: true,
            labels: Vec::new(),
            project_scope: false,
        };
        ops::apply_scope(places, keep, &request)?;
    }
    Ok(())
}

/// 删掉一个插件。技能删掉同名的每一份、清掉指着它们的链接（同技能面板的删除）；断了的链接
/// 只删链接；单文件技能和扩展进回收目录。调用方先做二次确认。
pub fn remove_plugin(plugin: &PiPlugin) -> Result<(), String> {
    let places = Places::resolve(None)?;
    if plugin.kind == PiPluginKind::Skill && plugin.broken.is_none() && plugin.path.is_dir() {
        return ops::trash_skill(&places, &ops::locate(&places, &plugin.path)?);
    }
    ops::discard_path(&places, &plugin.path)
}

/// 把勾选结果翻译成 Pi 启动参数。
///
/// 关键语义：只要智能体走勾选式加载，就必须先关掉两类自动发现，否则用户
/// `~/.pi` 下的东西还是会全量进来，勾选就成了摆设。Smelt 自己的权限扩展走
/// inline `extensionFactories`，不受 `--no-extensions` 影响。
pub fn launch_args_for_selection(selected: &[String], available: &[PiPlugin]) -> Vec<String> {
    let mut args = vec![
        PiPluginKind::Skill.disable_discovery_flag().to_string(),
        PiPluginKind::Extension.disable_discovery_flag().to_string(),
    ];
    for id in selected {
        let Some(plugin) = available.iter().find(|plugin| &plugin.id == id) else {
            continue;
        };
        if !plugin.is_usable() {
            continue;
        }
        args.push(plugin.kind.load_flag().to_string());
        args.push(plugin.path.to_string_lossy().into_owned());
    }
    args
}

#[cfg(test)]
mod tests {
    use super::*;

    fn write(path: &Path, text: &str) {
        if let Some(parent) = path.parent() {
            std::fs::create_dir_all(parent).unwrap();
        }
        std::fs::write(path, text).unwrap();
    }

    /// 绑定目录自带的技能包必须显式传给 Pi：会话 cwd 是智能体 space，绑定目录
    /// 不是 cwd，项目级发现扫不到；而且勾选式加载已经下发了 `--no-skills`。
    #[test]
    fn workspace_skill_directories_become_explicit_load_flags() {
        let root = std::env::temp_dir().join(format!("smelt-ws-skills-{}", uuid::Uuid::new_v4()));
        std::fs::create_dir_all(root.join(".agents/skills/demo")).unwrap();
        std::fs::create_dir_all(root.join(".claude/skills/demo")).unwrap();
        std::fs::create_dir_all(root.join(".pi/skills/demo")).unwrap();
        std::fs::create_dir_all(root.join(".skills/demo")).unwrap();

        let args = workspace_skill_args(std::slice::from_ref(&root));

        // 顺序跟着约定表走。
        assert_eq!(
            args,
            vec![
                "--skill".to_string(),
                root.join(".agents/skills").to_string_lossy().into_owned(),
                "--skill".to_string(),
                root.join(".claude/skills").to_string_lossy().into_owned(),
                "--skill".to_string(),
                root.join(".pi/skills").to_string_lossy().into_owned(),
            ]
        );
        std::fs::remove_dir_all(&root).ok();
    }

    /// 同一个目录既是 space 又被当成绑定目录时不能传两遍，否则技能会重复加载。
    #[test]
    fn the_same_skill_directory_is_never_loaded_twice() {
        let root = std::env::temp_dir().join(format!("smelt-ws-dedupe-{}", uuid::Uuid::new_v4()));
        std::fs::create_dir_all(root.join(".claude/skills")).unwrap();

        let args = workspace_skill_args(&[root.clone(), root.clone()]);

        assert_eq!(args.iter().filter(|arg| *arg == "--skill").count(), 1);
        std::fs::remove_dir_all(&root).ok();
    }

    /// 没有任何约定目录时不能凭空多出参数。
    #[test]
    fn a_workspace_without_skill_directories_contributes_no_flags() {
        let root = std::env::temp_dir().join(format!("smelt-ws-empty-{}", uuid::Uuid::new_v4()));
        std::fs::create_dir_all(&root).unwrap();

        assert!(workspace_skill_args(std::slice::from_ref(&root)).is_empty());
        std::fs::remove_dir_all(&root).ok();
    }

    /// 测试用的主目录：真实路径，Smelt 目录在它下面，各家 agent 都在默认位置。
    fn places(root: &Path) -> Places {
        let home = dunce::canonicalize(root).unwrap();
        Places {
            smelt_home: home.join(".smelt"),
            home,
            project: None,
            agent_homes: Vec::new(),
        }
    }

    /// 同 `discover_plugins` 里技能那部分。
    fn listed(places: &Places) -> Vec<PiPlugin> {
        let mut out = Vec::new();
        collect_skills(places, &mut out);
        dedupe(out)
    }

    #[test]
    fn skill_directories_need_a_manifest() {
        let temp = tempfile::tempdir().unwrap();
        let places = places(temp.path());
        write(
            &places.home.join(".agents/skills/good/SKILL.md"),
            "---\nname: good\ndescription: 有效技能\n---\n",
        );
        std::fs::create_dir_all(places.home.join(".agents/skills/nomanifest")).unwrap();

        let found = listed(&places);
        let ids: Vec<_> = found.iter().map(|plugin| plugin.id.as_str()).collect();
        assert_eq!(ids, vec!["skill:good"]);
        assert_eq!(found[0].description, "有效技能");
    }

    /// 只列 Pi 读得到的：通用目录、旧位置、Pi 自己的目录。同名的别的副本不管在哪都算重复，
    /// 只在别家 agent 目录里的不列。
    #[test]
    fn only_skills_pi_can_read_are_listed_with_every_other_copy() {
        let temp = tempfile::tempdir().unwrap();
        let places = places(temp.path());
        let home = &places.home;
        write(
            &home.join(".agents/skills/demo/SKILL.md"),
            &skill_manifest("demo", "通用"),
        );
        write(
            &home.join(".claude/skills/demo/SKILL.md"),
            &skill_manifest("demo", "Claude 那份"),
        );
        write(
            &home.join(".cursor/skills/cur/SKILL.md"),
            &skill_manifest("cur", "只给 Cursor"),
        );
        write(
            &home.join(".pi/agent/skills/mine/SKILL.md"),
            &skill_manifest("mine", "Pi 的"),
        );
        write(
            &home.join(".smelt/skills/old/SKILL.md"),
            &skill_manifest("old", "旧位置"),
        );

        let found = listed(&places);
        let ids: Vec<_> = found.iter().map(|plugin| plugin.id.as_str()).collect();
        assert_eq!(ids, vec!["skill:demo", "skill:mine", "skill:old"]);
        assert_eq!(found[0].path, home.join(".agents/skills/demo"));
        assert_eq!(found[0].duplicates, vec![home.join(".claude/skills/demo")]);
        assert!(!found[1].legacy_location);
        assert!(found[2].legacy_location);
    }

    /// 技能目录根下带 description 的 `.md` 是 Pi 的单文件技能，id 取文件名。
    #[test]
    fn root_markdown_skills_keep_their_stem_as_id() {
        let temp = tempfile::tempdir().unwrap();
        let places = places(temp.path());
        write(
            &places.home.join(".agents/skills/note.md"),
            &skill_manifest("Note", "单文件"),
        );
        write(
            &places.home.join(".agents/skills/readme.md"),
            "# 没有 frontmatter\n",
        );

        let found = listed(&places);
        assert_eq!(found.len(), 1);
        assert_eq!(found[0].id, "skill:note");
        assert_eq!(found[0].name, "Note");
    }

    #[cfg(unix)]
    #[test]
    fn broken_symlinks_pi_would_read_are_listed_so_they_can_be_removed() {
        let temp = tempfile::tempdir().unwrap();
        let places = places(temp.path());
        std::fs::create_dir_all(places.home.join(".agents/skills")).unwrap();
        std::fs::create_dir_all(places.home.join(".claude/skills")).unwrap();
        std::os::unix::fs::symlink("/nowhere", places.home.join(".agents/skills/dangling"))
            .unwrap();
        std::os::unix::fs::symlink("/nowhere", places.home.join(".claude/skills/other")).unwrap();

        let found = listed(&places);
        assert_eq!(found.len(), 1);
        assert_eq!(found[0].id, "skill:dangling");
        assert!(!found[0].is_usable());
    }

    /// 在能力库里留下别家 agent 目录里那份：别的进回收目录，留下的移到通用目录，Pi 才读得到。
    #[test]
    fn keeping_a_copy_pi_cant_read_moves_it_to_the_shared_folder() {
        let temp = tempfile::tempdir().unwrap();
        let places = places(temp.path());
        let home = &places.home;
        write(
            &home.join(".agents/skills/demo/SKILL.md"),
            &skill_manifest("demo", "通用"),
        );
        write(
            &home.join(".claude/skills/demo/SKILL.md"),
            &skill_manifest("demo", "留这份"),
        );
        let plugin = listed(&places).remove(0);
        let keep = home.join(".claude/skills/demo");

        adopt_skill_in(&places, &plugin, &keep).unwrap();

        let shared = home.join(".agents/skills/demo/SKILL.md");
        assert!(std::fs::read_to_string(&shared).unwrap().contains("留这份"));
        assert!(
            std::fs::symlink_metadata(&keep)
                .unwrap()
                .file_type()
                .is_symlink()
        );
        let found = listed(&places);
        assert_eq!(found.len(), 1);
        assert!(found[0].duplicates.is_empty());
    }

    #[test]
    fn selection_disables_discovery_and_loads_only_checked_plugins() {
        let available = vec![
            PiPlugin {
                id: "skill:a".into(),
                kind: PiPluginKind::Skill,
                name: "a".into(),
                description: String::new(),
                path: PathBuf::from("/skills/a"),
                origin: String::new(),
                broken: None,
                builtin: false,
                legacy_location: false,
                duplicates: Vec::new(),
            },
            PiPlugin {
                id: "skill:b".into(),
                kind: PiPluginKind::Skill,
                name: "b".into(),
                description: String::new(),
                path: PathBuf::from("/skills/b"),
                origin: String::new(),
                broken: None,
                builtin: false,
                legacy_location: false,
                duplicates: Vec::new(),
            },
            PiPlugin {
                id: "extension:e".into(),
                kind: PiPluginKind::Extension,
                name: "e".into(),
                description: String::new(),
                path: PathBuf::from("/ext/e.ts"),
                origin: String::new(),
                broken: None,
                builtin: false,
                legacy_location: false,
                duplicates: Vec::new(),
            },
        ];

        let args = launch_args_for_selection(
            &["skill:a".to_string(), "extension:e".to_string()],
            &available,
        );
        assert_eq!(
            args,
            vec![
                "--no-skills",
                "--no-extensions",
                "--skill",
                "/skills/a",
                "-e",
                "/ext/e.ts",
            ]
        );

        // 一个都不勾也必须关掉发现，否则「不加载」会变成「全量加载」。
        let none = launch_args_for_selection(&[], &available);
        assert_eq!(none, vec!["--no-skills", "--no-extensions"]);
    }

    #[test]
    fn unknown_and_broken_selections_are_skipped() {
        let available = vec![PiPlugin {
            id: "skill:gone".into(),
            kind: PiPluginKind::Skill,
            name: "gone".into(),
            description: String::new(),
            path: PathBuf::from("/skills/gone"),
            origin: String::new(),
            broken: Some("the link target doesn't exist".into()),
            builtin: false,
            legacy_location: false,
            duplicates: Vec::new(),
        }];
        let args = launch_args_for_selection(
            &["skill:gone".to_string(), "skill:never".to_string()],
            &available,
        );
        assert_eq!(args, vec!["--no-skills", "--no-extensions"]);
    }

    #[test]
    fn plugin_ids_round_trip() {
        let id = plugin_id(PiPluginKind::Skill, "hithink-finance-fund");
        assert_eq!(id, "skill:hithink-finance-fund");
        let (kind, name) = split_plugin_id(&id).unwrap();
        assert_eq!(kind, PiPluginKind::Skill);
        assert_eq!(name, "hithink-finance-fund");
        assert!(split_plugin_id("skill:").is_none());
        assert!(split_plugin_id("mcp:x").is_none());
        assert!(split_plugin_id("noscheme").is_none());
    }

    fn skill_manifest(name: &str, description: &str) -> String {
        format!("---\nname: {name}\ndescription: {description}\n---\n")
    }

    /// 内置技能可以勾选、勾了就按它的路径传；全局目录里同名的旧副本让给它。
    #[test]
    fn builtin_skills_are_selectable_and_win_over_a_global_copy() {
        let dir = tempfile::tempdir().unwrap();
        let places = places(dir.path());
        let temp = places.home.clone();
        write(
            &temp.join("bundle/skills/smelt/SKILL.md"),
            &skill_manifest("smelt", "内置"),
        );
        write(
            &temp.join(".agents/skills/smelt/SKILL.md"),
            &skill_manifest("smelt", "旧副本"),
        );
        write(
            &temp.join(".agents/skills/other/SKILL.md"),
            &skill_manifest("other", "别的"),
        );

        let plugins = with_builtin(
            builtin_skills_in(&temp.join("bundle/skills")),
            listed(&places),
        );
        let smelt: Vec<_> = plugins
            .iter()
            .filter(|plugin| plugin.id == "skill:smelt")
            .collect();
        assert_eq!(smelt.len(), 1);
        assert!(smelt[0].builtin);
        assert_eq!(smelt[0].description, "内置");
        assert!(
            plugins
                .iter()
                .any(|plugin| plugin.id == "skill:other" && !plugin.builtin)
        );

        let args = launch_args_for_selection(&["skill:smelt".to_string()], &plugins);
        assert_eq!(args.len(), 4, "{args:?}");
        assert_eq!(args[2], "--skill");
        // 目录枚举拼出的分隔符和一次 join 整段相对路径不一定相同，按路径比较。
        assert_eq!(
            Path::new(&args[3]),
            temp.join("bundle/skills/smelt").as_path(),
            "{args:?}"
        );
    }
}
