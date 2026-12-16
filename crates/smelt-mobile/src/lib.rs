//! Smelt 手机客户端内核，通过 flutter_rust_bridge 暴露给 Flutter。
//!
//! - [`api`]：FRB 唯一扫描的模块，只放 Dart 用的视图模型和入口。
//! - `fleet`：进程级单例「机队」：设备身份、登记的机器，每台一个节点同时连着。
//! - `connection`：一台机器的连接状态机，传输可注入，便于测试。
//! - `iroh_dialer`：真实传输，经 iroh `smelt/runtime/1` 连运行时，按所有机器的 relay 定形态。
//! - `store`：本机业务数据（SQLite，按版本迁移）：机器登记、消息草稿。
//! - `cache`：离线缓存（SQLite，坏了重建）。
//! - `agents`：一台机器上智能体的新建、编辑、删除和记忆审阅（一问一答）。
//! - `files`：一台机器上的项目文件：列目录、搜索、打开预览（一问一答）。
//! - `highlight`：文件预览的语法高亮，按行窗口解析。
//! - `catalog`：一台机器的事件订阅 → 会话摘要、attention、工作区、自动化、历史、新建删除。
//! - `conversation`：一台机器的 acp_watch 镜像 → 对话视图模型，分页、动作、图片。
//! - `terminal`：一台机器的终端 watch 字节流、输入、尺寸。
//! - `pass`：跨机器投影（指挥台的单据与灶台）。
// flutter_rust_bridge 的 `#[frb]` 属性宏内部使用 `frb_expand` cfg 展开,
// 对 Rust 新版属于「未知 cfg」,这里显式允许(宏自身维护,非手写代码)。
#![allow(unexpected_cfgs)]

rust_i18n::i18n!("locales", fallback = "en");

mod agents;
pub mod api;
mod cache;
mod catalog;
mod connection;
mod conversation;
mod files;
mod fleet;
// 生成的代码不按本仓库规则格式化、查 lint：import 顺序和本仓库 rustfmt 风格不同，格式化了
// 下次生成又会变回去；unsafe 块没有 `// SAFETY:` 注释，也不归我们补。
#[rustfmt::skip]
#[allow(clippy::all, clippy::undocumented_unsafe_blocks)]
mod frb_generated; /* AUTO INJECTED BY flutter_rust_bridge. */
mod highlight;
mod iroh_dialer;
mod pass;
mod push;
mod store;
mod terminal;
