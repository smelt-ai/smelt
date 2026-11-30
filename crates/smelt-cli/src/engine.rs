//! 各家 agent 引擎本身：命令行工具装没装（`smelt engine`）、给它们装的提醒钩子
//! （`smelt hooks`）、账户用量（`smelt quota`）。都在运行时那台机器上查和改。

use crate::{control, control_within, respond};
use clap::{Args, Subcommand};
use rust_i18n::t;
use smelt_model::control_api::{
    AgentCliInspect, AgentCliInstall, AgentCliInstallParams, AgentHooksInstall, AgentHooksStatus,
    AgentHooksUninstall, QuotaGet, QuotaRefresh, QuotaSetEnabled, QuotaSettingsGet,
};
use smelt_model::quota_service::{QuotaRefreshParams, QuotaSetEnabledParams, QuotaTarget};
use smelt_runtime_client::protocol::control::EmptyParams;
use std::time::Duration;

/// 包管理器装一个命令行工具，和桌面设置页给的一样长。
const INSTALL_TIMEOUT: Duration = Duration::from_secs(15 * 60);
/// 查一轮用量是每家一次网络往返，和桌面一样等两分钟。
const REFRESH_TIMEOUT: Duration = Duration::from_secs(120);

#[derive(Subcommand, Debug)]
pub(crate) enum EngineCommand {
    /// Inspect installed agent CLI tools
    List,
    /// Install an agent CLI tool (brew or npm)
    Install {
        /// Agent engine id
        id: String,
    },
}

#[derive(Subcommand, Debug)]
pub(crate) enum HooksCommand {
    /// Check notification hooks in each agent's config
    Status,
    /// Install notification hooks
    Install,
    /// Uninstall notification hooks
    Uninstall,
}

#[derive(Args, Debug)]
pub(crate) struct QuotaArgs {
    #[command(subcommand)]
    command: Option<QuotaCommand>,
}

#[derive(Subcommand, Debug)]
pub(crate) enum QuotaCommand {
    /// Refresh quota for all accounts or one account id
    Refresh {
        /// Optional account id (see `smelt quota settings`)
        #[arg(value_parser = target)]
        account: Option<QuotaTarget>,
    },
    /// Show quota account settings
    Settings,
    /// Enable quota polling for one account
    Enable {
        /// Account id (see `smelt quota settings`)
        #[arg(value_parser = target)]
        account: QuotaTarget,
    },
    /// Disable quota polling for one account
    Disable {
        /// Account id (see `smelt quota settings`)
        #[arg(value_parser = target)]
        account: QuotaTarget,
    },
}

pub(crate) fn run(command: EngineCommand) -> i32 {
    match command {
        EngineCommand::List => respond(control::<AgentCliInspect>(EmptyParams::default())),
        EngineCommand::Install { id } => respond(control_within::<AgentCliInstall>(
            AgentCliInstallParams { agent: id },
            INSTALL_TIMEOUT,
        )),
    }
}

pub(crate) fn run_hooks(command: HooksCommand) -> i32 {
    match command {
        HooksCommand::Status => respond(control::<AgentHooksStatus>(EmptyParams::default())),
        HooksCommand::Install => respond(control::<AgentHooksInstall>(EmptyParams::default())),
        HooksCommand::Uninstall => respond(control::<AgentHooksUninstall>(EmptyParams::default())),
    }
}

pub(crate) fn run_quota(args: QuotaArgs) -> i32 {
    match args.command {
        None => respond(control::<QuotaGet>(EmptyParams::default())),
        Some(QuotaCommand::Refresh { account }) => respond(control_within::<QuotaRefresh>(
            QuotaRefreshParams { target: account },
            REFRESH_TIMEOUT,
        )),
        Some(QuotaCommand::Settings) => {
            respond(control::<QuotaSettingsGet>(EmptyParams::default()))
        }
        Some(QuotaCommand::Enable { account }) => {
            respond(control::<QuotaSetEnabled>(QuotaSetEnabledParams {
                target: account,
                enabled: true,
            }))
        }
        Some(QuotaCommand::Disable { account }) => {
            respond(control::<QuotaSetEnabled>(QuotaSetEnabledParams {
                target: account,
                enabled: false,
            }))
        }
    }
}

/// 账户 id：`claude`、`codex` 这样的 agent id，Pi 底下的是 `pi:<provider>`。
fn target(id: &str) -> Result<QuotaTarget, String> {
    QuotaTarget::from_id(id).ok_or_else(|| t!("quota.unknown_target", id = id).into_owned())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn quota_targets_use_the_settings_ids() {
        assert_eq!(target("claude").unwrap().id(), "claude");
        assert!(target("nope").is_err());
        assert!(target("claude:anthropic").is_err());
    }
}
