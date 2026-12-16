//! 设置「系统 → 命令行」（macOS）：把 `smelt` 装进 `/usr/local/bin`（或卸掉），终端里直接用；渲染由 NSH 主壳承担。

use gpui::{App, Context, SharedString};
use rust_i18n::t;
use serde_json::{Value, json};
use smelt_plugin_api::{self as api, SettingsEntry, SettingsGroup, ViewSpec, text};
use smelt_ui::IconName;

use crate::Workspace;

use super::cli_command::{self, CommandError, SYSTEM_LINK, SystemCommand};

pub(crate) fn spec() -> ViewSpec {
    let keywords = [
        "smelt 命令",
        "CLI",
        "终端命令",
        "command line",
        "PATH",
        "/usr/local/bin",
    ];
    ViewSpec {
        name: "cli".into(),
        title: text!("maintenance.cli.title"),
        icon: IconName::Terminal.path(),
        draws_top_bar: false,
        instances: false,
        keep_alive: false,
        settings: Some(SettingsEntry {
            group: SettingsGroup::System,
            keywords: keywords.into_iter().map(SharedString::from).collect(),
        }),
        fills: Vec::new(),
        build: crate::host_views::nsh_managed_view_builder(),
    }
}

/// 按钮做的事：已装好就卸载，其余都是安装。
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum CliAction {
    Install,
    Uninstall,
}

#[derive(Default)]
pub(crate) struct CliState {
    system: SystemCommand,
    running: Option<CliAction>,
}

impl CliState {
    fn action(&self) -> CliAction {
        if self.system == SystemCommand::Installed {
            CliAction::Uninstall
        } else {
            CliAction::Install
        }
    }

    pub(crate) fn snapshot(&self) -> Value {
        let description = match self.system {
            SystemCommand::Unknown => t!("maintenance.cli.status.unknown").into_owned(),
            SystemCommand::Installed => {
                t!("maintenance.cli.status.installed", link = SYSTEM_LINK).into_owned()
            }
            SystemCommand::Missing => t!("maintenance.cli.status.missing").into_owned(),
            SystemCommand::Stale => {
                t!("maintenance.cli.status.stale", link = SYSTEM_LINK).into_owned()
            }
            SystemCommand::Taken => {
                t!("maintenance.cli.status.taken", link = SYSTEM_LINK).into_owned()
            }
        };
        let action = self.action();
        let button_label = match (self.running, action) {
            (Some(CliAction::Install), _) => t!("maintenance.cli.install.running"),
            (Some(CliAction::Uninstall), _) => t!("maintenance.cli.uninstall.running"),
            (None, CliAction::Install) => t!("maintenance.cli.install.action"),
            (None, CliAction::Uninstall) => t!("maintenance.cli.uninstall.action"),
        };
        let disabled = self.running.is_some() || self.system == SystemCommand::Taken;
        json!({
            "kind": "cli",
            "row_title": t!("maintenance.cli.row").into_owned(),
            "description": description,
            "action": match action {
                CliAction::Install => "install",
                CliAction::Uninstall => "uninstall",
            },
            "button_label": button_label.into_owned(),
            "running": self.running.is_some(),
            "disabled": disabled,
        })
    }

    pub(crate) fn check(
        mut accessor: impl FnMut(&mut Workspace) -> &mut Self + 'static,
        cx: &mut Context<Workspace>,
    ) {
        let check = cx
            .background_executor()
            .spawn(async { cli_command::system_command() });
        cx.spawn(async move |this, cx| {
            let system = check.await;
            let _ = this.update(cx, |workspace, cx| {
                accessor(workspace).system = system;
                workspace.sync_host_settings(cx);
            });
        })
        .detach();
    }

    /// 执行页面发来的 `install` / `uninstall`。
    pub(crate) fn run(
        &mut self,
        kind: &str,
        mut accessor: impl FnMut(&mut Workspace) -> &mut Self + 'static,
        cx: &mut Context<Workspace>,
    ) {
        let action = match kind {
            "install" => CliAction::Install,
            "uninstall" => CliAction::Uninstall,
            _ => return,
        };
        if self.running.is_some() {
            return;
        }
        self.running = Some(action);
        let task = cx.background_executor().spawn(async move {
            let result = match action {
                CliAction::Install => cli_command::install(),
                CliAction::Uninstall => cli_command::uninstall(),
            };
            (result, cli_command::system_command())
        });
        cx.spawn(async move |this, cx| {
            let (result, system) = task.await;
            let _ = this.update(cx, |workspace, cx| {
                let state = accessor(workspace);
                state.system = system;
                state.running = None;
                match (result, action) {
                    (Ok(()), CliAction::Install) => notify(
                        &t!("maintenance.notify.done"),
                        &t!("maintenance.cli.install.done"),
                        cx,
                    ),
                    (Ok(()), CliAction::Uninstall) => notify(
                        &t!("maintenance.notify.done"),
                        &t!("maintenance.cli.uninstall.done"),
                        cx,
                    ),
                    (Err(error), action) => {
                        eprintln!("[maintenance] {action:?} smelt 命令失败：{error:?}");
                        let reason = format_error(&error);
                        let body = match action {
                            CliAction::Install => {
                                t!("maintenance.cli.install.failed", error = reason)
                            }
                            CliAction::Uninstall => {
                                t!("maintenance.cli.uninstall.failed", error = reason)
                            }
                        };
                        notify(&t!("maintenance.notify.error"), &body, cx);
                    }
                }
                workspace.sync_host_settings(cx);
            });
        })
        .detach();
    }
}

fn format_error(error: &CommandError) -> String {
    match error {
        CommandError::Taken => t!("maintenance.cli.status.taken", link = SYSTEM_LINK).into_owned(),
        CommandError::NotOurs => {
            t!("maintenance.cli.error.not_ours", link = SYSTEM_LINK).into_owned()
        }
        CommandError::Cancelled => t!("maintenance.cli.error.cancelled").into_owned(),
        CommandError::NoHome => t!("maintenance.cli.error.no_home").into_owned(),
        CommandError::LinkFailed(err) => {
            t!("maintenance.cli.error.link_failed", error = err).into_owned()
        }
        CommandError::OsascriptFailed(err) => {
            t!("maintenance.cli.error.osascript_failed", error = err).into_owned()
        }
        CommandError::Failed(err) => err.clone(),
    }
}

fn notify(subtitle: &str, body: &str, cx: &mut App) {
    let notify = api::Notify {
        subtitle: subtitle.to_string(),
        body: body.to_string(),
        ..Default::default()
    };
    api::NOTIFY.run(&notify, cx).detach();
}
