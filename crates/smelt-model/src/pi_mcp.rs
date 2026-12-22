//! Pi 的 MCP 服务器数据。读写 `mcp.json`、登录在运行时。

/// 给人看的连接方式：运行时读 `mcp.json` 时已用 [`crate::redact`] 打过码（地址里的
/// `?api_key=…`、命令行里的 `--token xxx` 之类），原样显示即可，不能拿来连接。
#[derive(Clone, Debug, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
#[serde(tag = "type", rename_all = "snake_case")]
pub enum PiMcpTransport {
    Http {
        url: String,
    },
    Stdio {
        command: String,
        args: Vec<String>,
    },
    /// 只覆盖开关、没有 `command` / `url` 的条目（Pi 允许项目级这样写），或写错了的条目。
    Unknown,
}

#[derive(Clone, Debug, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
pub struct PiMcpServer {
    pub name: String,
    pub transport: PiMcpTransport,
    pub enabled: bool,
    pub description: Option<String>,
    /// `mcp-auth.json` 里有这台服务器的令牌。只用于显示：令牌可能已经过期，真正能不能连
    /// 以会话里的连接结果为准，「登录」本身也会先试一次连接。
    pub signed_in: bool,
    /// 由哪个 MCP 插件装的；用户自己写的是 `None`。旧运行时不发这一项。
    #[serde(default)]
    pub plugin: Option<PiMcpServerPlugin>,
}

#[derive(Clone, Debug, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
pub struct PiMcpServerPlugin {
    pub id: String,
    pub version: String,
    /// 清单里的 `extension_url`：要配套装的浏览器扩展。
    pub extension_url: Option<String>,
}
