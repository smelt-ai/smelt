//! 运行时连接：这台桌面配对了哪些远程机器、各自连得怎样，以及加、移除、改名、改中继、
//! 重连、升级。
//!
//! 连接表归宿主：它据此拨号、订阅各台机器的会话，存在客户端库里。插件经
//! [`crate::Host::connections`] 读，经这里的命令改；变了发 [`crate::HostEvent::MachinesChanged`]。
//! 本机不在这张表里：本机运行时总在，不用配对、不能移除。

use serde::{Deserialize, Serialize};

use crate::{Command, RuntimeKey, machine_json};

#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct Connections {
    pub remotes: Vec<Connection>,
    /// 启动读取机器列表失败时的原因（此时 `remotes` 为空，供界面提示而非静默当成无机器）。
    pub load_error: Option<String>,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct Connection {
    #[serde(with = "machine_json")]
    pub machine: RuntimeKey,
    pub name: String,
    /// `None` 表示使用 n0 公共 relay。
    pub relay: Option<String>,
    /// 最近一次连上时报的系统名，离线时保留；从未连上过为 `None`。
    pub os: Option<String>,
    pub state: ConnectionState,
    /// 仅在有人查看时采样（[`REFRESH_CONNECTIONS`]）或 iroh 切换路径时更新。
    pub link: Option<ConnectionLink>,
    pub upgrade_note: Option<String>,
    pub can_upgrade: bool,
    pub can_reconnect: bool,
    /// `None` 表示尚未迁到本机运行时的旧直连机器，无此设置。
    #[serde(default)]
    pub agent_access: Option<bool>,
    /// 关闭时对方只能回复这边发过去的消息；`None` 同 `agent_access`。
    #[serde(default)]
    pub inbound: Option<bool>,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "state", rename_all = "snake_case")]
pub enum ConnectionState {
    Connecting,
    Online {
        version: String,
        /// 旧运行时不上报。
        platform: Option<String>,
    },
    Offline {
        error: String,
    },
    Incompatible {
        version: String,
        detail: String,
    },
    Upgrading {
        progress: String,
    },
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct ConnectionLink {
    pub route: LinkRoute,
    pub rtt_ms: u32,
    /// 慢连接阈值由宿主统一判定，侧栏与设置页共用同一口径。
    pub slow: bool,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "snake_case")]
pub enum LinkRoute {
    Direct,
    Relay { relay: String },
    Other,
}

/// 用配对串添加一台远程机器：以这台电脑的主机名和它配对，问出它的身份记下来。同一台
/// 机器重新配对就更新原来那条。要走公网拨号，最长等半分钟。
pub const ADD_MACHINE: Command<AddMachine, AddedMachine> = Command::new("smelt.app/add-machine");

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct AddMachine {
    /// `smelt+iroh://…`，在那台机器上 `smeltd pair` 或它的远程设置里生成，只能用一次。
    pub pairing_uri: String,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct AddedMachine {
    #[serde(with = "machine_json")]
    pub machine: RuntimeKey,
    pub name: String,
}

/// 移除一台远程机器：这台电脑不再连它，它的项目和会话从这边一起移走；它上面的会话照常
/// 运行。在线时顺手请它撤销这台电脑的配对，离线的不等。
pub const REMOVE_MACHINE: Command<MachineTarget, ()> = Command::new("smelt.app/remove-machine");

/// 请宿主马上重连一台离线或版本对不上的机器，不等下一次退避。
pub const RECONNECT_MACHINE: Command<MachineTarget, ()> =
    Command::new("smelt.app/reconnect-machine");

/// 请一台机器把运行时升到 GitHub 上最新的发版。进度和结果看 [`Connection::state`]、
/// [`Connection::upgrade_note`]。
pub const UPGRADE_MACHINE: Command<MachineTarget, ()> = Command::new("smelt.app/upgrade-machine");

/// 哪台远程机器。
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct MachineTarget {
    #[serde(with = "machine_json")]
    pub machine: RuntimeKey,
}

/// 改一台远程机器在这台电脑上的显示名，只在这台电脑上生效。
pub const RENAME_MACHINE: Command<RenameMachine, ()> = Command::new("smelt.app/rename-machine");

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct RenameMachine {
    #[serde(with = "machine_json")]
    pub machine: RuntimeKey,
    pub name: String,
}

/// 改连一台远程机器用的中继。在线时先请它自己改用新中继，成了再改这边记下的；离线时只改
/// 这边（那台机器要已经用 `smeltd relay` 改成同一个）。改完马上重连。
pub const SET_MACHINE_RELAY: Command<SetMachineRelay, ()> =
    Command::new("smelt.app/set-machine-relay");

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct SetMachineRelay {
    #[serde(with = "machine_json")]
    pub machine: RuntimeKey,
    /// 自建 iroh relay 的域名、IP 或 URL；空的是 n0 的公共 relay。
    pub relay: String,
}

/// 改一台远程机器的权限，只改给了的：`agents` 是这台电脑上的智能体（经 `smelt --machine`、
/// 会话消息）能不能用它，`inbound` 是它能不能连进来操作这台电脑。都默认不允许。
pub const SET_MACHINE_ACCESS: Command<SetMachineAccess, ()> =
    Command::new("smelt.app/set-machine-access");

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct SetMachineAccess {
    #[serde(with = "machine_json")]
    pub machine: RuntimeKey,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub agents: Option<bool>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub inbound: Option<bool>,
}

/// 有人在看连接状态了：现在重读各台连着的机器走哪条路、多慢（不拨号），离线的叫宿主现在
/// 探一次。看着连接状态的界面露出来时调一次，不要定时调。
pub const REFRESH_CONNECTIONS: Command<(), ()> = Command::new("smelt.app/refresh-connections");
