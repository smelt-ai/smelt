//! smeltd 协议客户端，桌面和手机共用一份。
//!
//! - [`protocol`]：wire 契约（首帧 op 名、控制 RPC 信封、`system.describe`）。服务端
//!   也引用这里的定义，两边不会各写一份。
//! - [`connector`]：给定运行时，返回一条新连接。本机是 unix socket；远程走 iroh。
//! - [`stream`]：连接的流类型 [`RuntimeStream`]，按平台选实现。
//! - [`client`]：在连接器之上的帧收发和带类型的控制调用。
//! - [`desktop`]：远程桌面的本机转发口（网页视图里的 noVNC 经它连到运行时）。
//! - [`file_fetch`]：把运行时那台机器上的文件分段拉进本机缓存，交给系统预览。
//! - [`compat`]：连上后对照 `system.describe` 判断两边版本兼不兼容。
//!
//! 依赖约束：必须能编进 iOS / Android，不许引 GPUI、原生 SQLite 或 `smelt-core`。

// 控制报错原因的文案（protocol::reason，见 docs/i18n.md）。
rust_i18n::i18n!("locales", fallback = "en");

pub mod client;
pub mod compat;
pub mod connector;
pub mod desktop;
pub mod file_fetch;
pub mod local;
pub mod protocol;
pub mod stream;

pub use client::{CallCancel, DEFAULT_REQUEST_TIMEOUT, RequestError, RuntimeClient};
pub use connector::{Connector, ForwardConnector, LocalConnector};
pub use stream::{RuntimeListener, RuntimeStream};
