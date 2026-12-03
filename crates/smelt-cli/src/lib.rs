//! `smelt …` 命令行：让人和智能体在终端里操作本机 Smelt。
//!
//! GUI 的 `smelt` 和控制台的 `smelt-cli` 启动时都先交给 [`maybe_run`]，没有子命令时由
//! 它们各自去开窗口。这里只拦截明确的控制命令，一律经 smeltd 读写：库只有运行时一个
//! 写入者，CLI 不绕过它。smeltd 没在跑时直接报错。
//!
//! App 里的功能（开视图、开页面等）经 `smelt app` 调插件开给命令行的命令，运行时转给本机
//! 开着的 App；宿主不认识具体命令。
//!
//! `--machine` 经本机 smeltd 转发到配对过的其它机器（见 `docs/cross-machine.md`），
//! 智能体会话只能去用户允许过的机器。
//!
//! 不开放的：配对设备和机器、改机器权限（等于把 shell 交出去，只在桌面上做）、需要浏览器的登录和凭据、采纳/删除记忆
//! （运行时只认签过名的桌面，且拒绝智能体会话进程树）、往桌面打字。

rust_i18n::i18n!("locales", fallback = "en");

mod agent;
mod app;
mod automation;
mod conversation;
mod engine;
mod group;
mod history;
mod peer;
mod pi;
mod workspace;

use clap::error::ErrorKind;
use clap::{Args, CommandFactory, Parser, Subcommand, ValueEnum};
use rust_i18n::t;
use smelt_model::appearance_settings::SettingsPatch;
use smelt_model::control_api::{
    NotifySend, NotifySendParams, PeerList, SettingsGet, SettingsUpdate,
};
use smelt_runtime_client::protocol::control::{
    ControlCall, ControlClientError, ControlMethod, EmptyParams,
};
use std::collections::BTreeMap;

#[derive(Clone, Copy, Debug, PartialEq, Eq, ValueEnum)]
pub(crate) enum OnOff {
    On,
    Off,
}

impl From<OnOff> for bool {
    fn from(value: OnOff) -> Self {
        matches!(value, OnOff::On)
    }
}

#[derive(Parser, Debug)]
#[command(name = "smelt", version = smelt_version::VERSION)]
struct Cli {
    /// Run the command on a paired machine (name or runtime id)
    #[arg(long, global = true, value_name = "MACHINE")]
    machine: Option<String>,

    #[command(subcommand)]
    command: Command,
}

#[derive(Subcommand, Debug)]
pub(crate) enum Command {
    /// Paired machines
    Machine {
        #[command(subcommand)]
        command: MachineCommand,
    },
    /// Saved agent definitions
    Agent {
        #[command(subcommand)]
        command: agent::AgentCommand,
    },
    /// Conversations in the workspace
    Conversation {
        #[command(subcommand)]
        command: conversation::ConversationCommand,
    },
    /// Local agent groups
    Group {
        #[command(subcommand)]
        command: group::GroupCommand,
    },
    /// Cross-session peer messaging fallback
    Peer {
        #[command(subcommand)]
        command: peer::PeerCommand,
    },
    /// Open and close project directories
    Project {
        #[command(subcommand)]
        command: workspace::ProjectCommand,
    },
    /// Task worktrees
    Worktree {
        #[command(subcommand)]
        command: workspace::WorktreeCommand,
    },
    /// Saved agent session history
    History {
        #[command(subcommand)]
        command: history::HistoryCommand,
    },
    /// Commands exposed by the running Smelt desktop app
    App {
        #[command(subcommand)]
        command: app::AppCommand,
    },
    /// Scheduled, webhook, and event automations
    Automation {
        #[command(subcommand)]
        command: automation::AutomationCommand,
    },
    /// Pi MCP servers
    Mcp {
        #[command(subcommand)]
        command: pi::McpCommand,
    },
    /// Pi skills and extensions
    Pi {
        #[command(subcommand)]
        command: pi::PiCommand,
    },
    /// Default model and thinking level
    Model {
        #[command(subcommand)]
        command: pi::ModelCommand,
    },
    /// Account quota status and settings
    Quota(engine::QuotaArgs),
    /// Agent CLI tools
    Engine {
        #[command(subcommand)]
        command: engine::EngineCommand,
    },
    /// Agent notification hooks
    Hooks {
        #[command(subcommand)]
        command: engine::HooksCommand,
    },
    /// Desktop appearance and memory settings
    Settings {
        #[command(subcommand)]
        command: SettingsCommand,
    },
    /// Send a notification to the desktop and paired phones
    Notify(NotifyArgs),
}

#[derive(Subcommand, Debug)]
pub(crate) enum MachineCommand {
    /// List paired machines
    List,
}

#[derive(Subcommand, Debug)]
pub(crate) enum SettingsCommand {
    /// Show current settings
    Get,
    /// Update settings as key=value pairs
    Set {
        /// key=value pairs
        #[arg(required = true, value_name = "KEY=VALUE", value_parser = parse_setting_entry)]
        entries: Vec<(String, serde_json::Value)>,
    },
}

#[derive(Args, Debug)]
pub(crate) struct NotifyArgs {
    /// Optional notification title
    #[arg(long)]
    title: Option<String>,
    /// Notification message words
    #[arg(required = true, value_name = "MESSAGE")]
    words: Vec<String>,
}

pub fn maybe_run<I, S>(args: I) -> Option<i32>
where
    I: IntoIterator<Item = S>,
    S: AsRef<str>,
{
    let args: Vec<String> = args
        .into_iter()
        .map(|arg| arg.as_ref().to_string())
        .collect();
    if !is_cli_invocation(&args) {
        return None;
    }
    Some(run(&args))
}

/// 顶层不认识的参数（如无参启动 GUI、macOS `-psn_…`、桌面端 `smelt plugin …`）放行给调用方。
fn is_cli_invocation(args: &[String]) -> bool {
    let Some(first) = args.get(1).map(String::as_str) else {
        return false;
    };
    if matches!(
        first,
        "-h" | "--help" | "help" | "-V" | "--version" | "--machine"
    ) || first.starts_with("--machine=")
    {
        return true;
    }
    Cli::command()
        .get_subcommands()
        .any(|sub| sub.get_name() == first || sub.get_all_aliases().any(|alias| alias == first))
}

/// 命令行没有自己的语言设置，用法、报错和运行时报错的原因都按系统语言说。
pub fn use_system_locale() {
    let locale = sys_locale::get_locale().map_or(smelt_model::locale::FALLBACK_LOCALE, |tag| {
        smelt_model::locale::supported_locale(&tag)
    });
    rust_i18n::set_locale(locale);
}

fn run(args: &[String]) -> i32 {
    use_system_locale();
    if args.len() == 2 && matches!(args[1].as_str(), "help" | "-h" | "--help") {
        print_help();
        return 0;
    }
    if args.len() == 2 && matches!(args[1].as_str(), "--version" | "-V") {
        println!("{}", smelt_version::VERSION);
        return 0;
    }
    let cli = match Cli::try_parse_from(args) {
        Ok(cli) => cli,
        Err(error) => match error.kind() {
            ErrorKind::DisplayHelp => {
                let _ = error.print();
                return 0;
            }
            ErrorKind::DisplayVersion => {
                println!("{}", smelt_version::VERSION);
                return 0;
            }
            _ => {
                let _ = error.print();
                return 2;
            }
        },
    };
    if let Some(machine) = cli.machine {
        let client = match machine_runtime(&machine) {
            Ok(client) => client,
            Err(message) => return fail(&message),
        };
        let _ = TARGET.set(client);
        let _ = TARGET_MACHINE.set(machine);
    }
    match cli.command {
        Command::Machine {
            command: MachineCommand::List,
        } => respond(control::<PeerList>(EmptyParams::default())),
        Command::Agent { command } => agent::run(command),
        Command::Conversation { command } => conversation::run(command),
        Command::Group { command } => group::run(command),
        Command::Peer { command } => peer::run(command),
        Command::Project { command } => workspace::run_project(command),
        Command::Worktree { command } => workspace::run_worktree(command),
        Command::History { command } => history::run(command),
        Command::App { command } => app::run(command),
        Command::Automation { command } => automation::run(command),
        Command::Mcp { command } => pi::run_mcp(command),
        Command::Pi { command } => pi::run(command),
        Command::Model { command } => pi::run_model(command),
        Command::Quota(args) => engine::run_quota(args),
        Command::Engine { command } => engine::run(command),
        Command::Hooks { command } => engine::run_hooks(command),
        Command::Settings { command } => run_settings(command),
        Command::Notify(args) => match build_notify(args) {
            Ok(params) => respond(control::<NotifySend>(params)),
            Err(message) => usage(&message),
        },
    }
}

/// Linux 上只有运行时、没有图形界面，不列「启动图形界面」那一行。
pub fn print_help() {
    // Linux 上的 `smelt` 不带界面，也就没有开 App 和 Smelt 插件这两组命令。
    let (gui, plugins) = if cfg!(target_os = "linux") {
        (String::new(), String::new())
    } else {
        (
            format!("  smelt                         {}\n", t!("help.gui")),
            t!("help.plugins").into_owned(),
        )
    };
    eprint!(
        "{}",
        t!(
            "help.text",
            version = smelt_version::VERSION,
            gui = gui,
            plugins = plugins
        )
    );
}

fn build_notify(args: NotifyArgs) -> Result<NotifySendParams, String> {
    let message = args.words.join(" ");
    if message.trim().is_empty() {
        return Err(t!("notify.usage").into_owned());
    }
    Ok(NotifySendParams {
        title: args.title,
        message,
    })
}

/// 命令发给哪台机器：`--machine` 选了别的机器就经本机 smeltd 转发过去，没选就是本机。
static TARGET: std::sync::OnceLock<smelt_runtime_client::RuntimeClient> =
    std::sync::OnceLock::new();

/// `--machine` 选了别的机器时它的名字或 id，报错时用。
static TARGET_MACHINE: std::sync::OnceLock<String> = std::sync::OnceLock::new();

/// 这次命令要连的运行时。
pub(crate) fn runtime() -> smelt_runtime_client::RuntimeClient {
    TARGET
        .get_or_init(smelt_client::daemon_state::local_runtime)
        .clone()
}

/// 按名字或 runtime id 认出一台配对过的机器，返回经本机 smeltd 转发到它的客户端。
fn machine_runtime(machine: &str) -> Result<smelt_runtime_client::RuntimeClient, String> {
    let peers = smelt_client::daemon_state::local_runtime()
        .call::<PeerList>(&EmptyParams::default(), std::time::Duration::from_secs(10))
        .map_err(|error| t!("control.unreachable", error = error.to_string()).into_owned())?
        .peers;
    let runtime_id = pick_machine(&peers, machine)?;
    Ok(smelt_runtime_client::RuntimeClient::new(
        smelt_runtime_client::ForwardConnector::new(
            smelt_runtime_client::LocalConnector::new(
                smelt_client::daemon_state::smeltd_sock_path(),
            ),
            runtime_id,
        ),
    ))
}

/// runtime id 精确匹配优先，其次是名字（不分大小写）；重名时要用 runtime id。
fn pick_machine(
    peers: &[smelt_model::peer_node::PeerNode],
    machine: &str,
) -> Result<String, String> {
    if let Some(peer) = peers.iter().find(|peer| peer.runtime_id == machine) {
        return Ok(peer.runtime_id.clone());
    }
    let mut named = peers
        .iter()
        .filter(|peer| peer.name.eq_ignore_ascii_case(machine.trim()));
    match (named.next(), named.next()) {
        (Some(peer), None) => Ok(peer.runtime_id.clone()),
        (Some(_), Some(_)) => Err(t!("machine.ambiguous", name = machine).into_owned()),
        (None, _) => Err(t!("machine.not_found", name = machine).into_owned()),
    }
}

/// 一次 Control API 调用。smeltd 没在跑时给出能看懂的原因。
fn control<C: ControlCall>(params: C::Params) -> Result<C::Result, String> {
    control_within::<C>(params, std::time::Duration::from_secs(10))
}

/// 同 [`control`]，给要等网络、git 或包管理器的慢调用一个更长的上限。
fn control_within<C: ControlCall>(
    params: C::Params,
    timeout: std::time::Duration,
) -> Result<C::Result, String> {
    runtime()
        .call::<C>(&params, timeout)
        .map_err(|error| match error {
            ControlClientError::Protocol(error) => error.text(),
            ControlClientError::Transport(message)
                if C::METHOD == ControlMethod::SettingsUpdate =>
            {
                t!("control.settings_transport", error = message).into_owned()
            }
            ControlClientError::InvalidResponse(message)
                if C::METHOD == ControlMethod::SettingsUpdate =>
            {
                t!("control.settings_invalid_response", error = message).into_owned()
            }
            // 选了别的机器时，连不上多半是那台机器或转发的问题，不是本机 smeltd 没跑。
            ControlClientError::Transport(message) if TARGET_MACHINE.get().is_some() => {
                t!("machine.unreachable", error = message).into_owned()
            }
            ControlClientError::Transport(message) => {
                t!("control.unreachable", error = message).into_owned()
            }
            other => other.to_string(),
        })
}

fn run_settings(command: SettingsCommand) -> i32 {
    match command {
        SettingsCommand::Get => respond(control::<SettingsGet>(EmptyParams::default())),
        SettingsCommand::Set { entries } => {
            let settings: BTreeMap<_, _> = entries.into_iter().collect();
            respond(control::<SettingsUpdate>(SettingsPatch { settings }))
        }
    }
}

fn parse_setting_entry(arg: &str) -> Result<(String, serde_json::Value), String> {
    let (key, value) = arg
        .split_once('=')
        .ok_or_else(|| t!("settings.not_key_value", arg = arg).into_owned())?;
    let parsed = if let Ok(number) = value.parse::<u64>() {
        serde_json::json!(number)
    } else if let Ok(number) = value.parse::<f64>() {
        serde_json::json!(number)
    } else {
        serde_json::json!(value)
    };
    Ok((key.to_string(), parsed))
}

pub(crate) fn non_empty_message(value: &str) -> Result<String, String> {
    if value.trim().is_empty() {
        return Err(t!("agent.message_missing").into_owned());
    }
    Ok(value.to_string())
}

/// 命令行给的路径换成绝对路径：在的话解开软链，和桌面选目录得到的写法一致。
fn absolute(path: &str) -> Result<String, String> {
    let path = std::path::Path::new(path);
    dunce::canonicalize(path)
        .or_else(|_| std::path::absolute(path))
        .map(|path| path.to_string_lossy().into_owned())
        .map_err(|error| error.to_string())
}

fn respond<T: serde::Serialize>(result: Result<T, String>) -> i32 {
    match result {
        Ok(value) => print_ok(&value),
        Err(error) => fail(&error),
    }
}

fn print_ok(value: &impl serde::Serialize) -> i32 {
    match serde_json::to_string_pretty(value) {
        Ok(json) => {
            println!("{json}");
            0
        }
        Err(error) => fail(&error.to_string()),
    }
}

fn json_id(id: &str) -> serde_json::Value {
    serde_json::json!({ "id": id })
}

fn usage(message: &str) -> i32 {
    eprintln!("{message}");
    eprintln!("{}", t!("usage_hint"));
    2
}

fn fail(message: &str) -> i32 {
    eprintln!("{message}");
    1
}

#[cfg(test)]
pub(crate) fn test_parse(argv: &[&str]) -> Result<Command, String> {
    Cli::try_parse_from(argv)
        .map(|cli| cli.command)
        .map_err(|error| error.to_string())
}

#[cfg(test)]
mod tests {
    use super::*;

    fn parse_notify(list: &[&str]) -> Result<NotifySendParams, String> {
        let mut argv = vec!["smelt", "notify"];
        argv.extend_from_slice(list);
        match test_parse(&argv)? {
            Command::Notify(args) => build_notify(args),
            other => panic!("unexpected command: {other:?}"),
        }
    }

    fn parse_settings_patch(list: &[&str]) -> Result<SettingsPatch, String> {
        let mut argv = vec!["smelt", "settings", "set"];
        argv.extend_from_slice(list);
        match test_parse(&argv)? {
            Command::Settings {
                command: SettingsCommand::Set { entries },
            } => Ok(SettingsPatch {
                settings: entries.into_iter().collect(),
            }),
            other => panic!("unexpected command: {other:?}"),
        }
    }

    #[test]
    fn clap_command_definition_is_valid() {
        Cli::command().debug_assert();
    }

    #[test]
    fn help_and_version_are_cli_commands() {
        assert_eq!(maybe_run(["smelt", "--help"]), Some(0));
        assert_eq!(maybe_run(["smelt", "--version"]), Some(0));
        assert_eq!(maybe_run(["smelt", "agent", "--help"]), Some(0));
        assert_eq!(
            maybe_run(["smelt", "automation", "create", "--help"]),
            Some(0)
        );
        assert_eq!(maybe_run(["smelt"]), None);
    }

    #[test]
    fn unknown_subcommands_fail_without_touching_smeltd() {
        for group in ["agent", "conversation", "automation", "mcp", "pi", "model"] {
            assert_eq!(maybe_run(["smelt", group, "nope"]), Some(2), "{group}");
        }
        assert_eq!(maybe_run(["smelt", "pi", "skill", "nope"]), Some(2));
        assert_eq!(maybe_run(["smelt", "pi", "extension", "nope"]), Some(2));
        assert_eq!(
            maybe_run(["smelt", "agent", "list", "extra"]),
            Some(2),
            "多余参数不应被静默忽略"
        );
    }

    #[test]
    fn smelt_plugins_are_left_to_the_desktop_app() {
        // `smelt plugin` 是 Smelt 自己的界面插件，由桌面程序处理；Pi 的技能和扩展在 `smelt pi`。
        assert_eq!(maybe_run(["smelt", "plugin", "status"]), None);
        assert_eq!(maybe_run(["smelt", "-psn_0_12345"]), None);
    }

    #[test]
    fn notify_joins_words_and_takes_a_title() {
        assert_eq!(
            parse_notify(&["--title", "巡检", "磁盘", "告警"]).unwrap(),
            NotifySendParams {
                title: Some("巡检".into()),
                message: "磁盘 告警".into(),
            }
        );
        assert_eq!(
            parse_notify(&["--title=巡检", "磁盘", "告警"]).unwrap(),
            NotifySendParams {
                title: Some("巡检".into()),
                message: "磁盘 告警".into(),
            }
        );
        assert_eq!(parse_notify(&["好了"]).unwrap().title, None);
        assert!(parse_notify(&[]).is_err());
        assert!(parse_notify(&["--title", "只有标题"]).is_err());
        assert!(parse_notify(&["内容", "--title"]).is_err());
        assert_eq!(maybe_run(["smelt", "notify"]), Some(2), "没内容不碰 smeltd");
    }

    #[test]
    fn settings_set_parses_typed_values() {
        let patch =
            parse_settings_patch(&["appearance.theme_mode=light", "appearance.ui_font_px=18"])
                .unwrap();
        assert_eq!(
            patch.settings.get("appearance.theme_mode"),
            Some(&serde_json::json!("light"))
        );
        assert_eq!(
            patch.settings.get("appearance.ui_font_px"),
            Some(&serde_json::json!(18))
        );
        assert!(parse_settings_patch(&[]).is_err());
        assert!(parse_settings_patch(&["not_a_pair"]).is_err());
    }

    #[test]
    fn global_machine_flag_works_in_any_position_and_rejects_duplicates() {
        let parsed = Cli::try_parse_from(["smelt", "--machine=gpu", "agent", "list"]).unwrap();
        assert_eq!(parsed.machine.as_deref(), Some("gpu"));

        let parsed = Cli::try_parse_from(["smelt", "agent", "list", "--machine", "gpu"]).unwrap();
        assert_eq!(parsed.machine.as_deref(), Some("gpu"));

        assert!(
            Cli::try_parse_from(["smelt", "--machine", "a", "--machine", "b", "agent", "list"])
                .is_err()
        );
    }

    #[test]
    fn machines_are_picked_by_id_then_unique_name() {
        let peer = |id: &str, name: &str| smelt_model::peer_node::PeerNode {
            runtime_id: id.into(),
            endpoint_id: format!("ep-{id}"),
            name: name.into(),
            relay_url: None,
            os: None,
            agent_access: false,
            inbound: false,
            added_at_ms: 0,
        };
        let peers = [peer("a1", "cc"), peer("b2", "GPU"), peer("c3", "gpu")];
        assert_eq!(pick_machine(&peers, "a1").unwrap(), "a1");
        assert_eq!(pick_machine(&peers, "CC").unwrap(), "a1");
        assert!(pick_machine(&peers, "gpu").is_err(), "重名要用 runtime id");
        assert_eq!(pick_machine(&peers, "c3").unwrap(), "c3");
        assert!(pick_machine(&peers, "nope").is_err());
        assert_eq!(
            maybe_run(["smelt", "--machine"]),
            Some(2),
            "缺机器名不碰 smeltd"
        );
    }
}
