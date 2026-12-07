//! `smelt app …`：调本机开着的 Smelt App 里登记的命令（开视图、开页面等）。
//!
//! 运行时把请求转给 App，App 只执行插件明确开给命令行的命令（`commands` 列出来的那些），
//! 等它做完把结果交回。App 没开时报错，不替人去开。

use crate::{control, control_within, respond};
use clap::Subcommand;
use rust_i18n::t;
use smelt_model::control_api::{AppCommandList, AppCommandRun, AppCommandRunParams};
use smelt_runtime_client::protocol::control::EmptyParams;
use std::time::Duration;

/// 运行时最多等 App 30 秒，这边多留几秒收它的结果或「结果未知」。
const RUN_TIMEOUT: Duration = Duration::from_secs(35);

#[derive(Subcommand, Debug)]
pub(crate) enum AppCommand {
    /// List commands exposed by plugins in the running app
    Commands,
    /// Run a command in the running app
    Run {
        /// Command id (e.g. smelt.app/open-view)
        command: String,
        /// Optional JSON arguments
        #[arg(long, value_parser = parse_json_args)]
        args: Option<serde_json::Value>,
    },
}

pub(crate) fn run(command: AppCommand) -> i32 {
    match command {
        AppCommand::Commands => respond(control::<AppCommandList>(EmptyParams::default())),
        AppCommand::Run { command, args } => respond(
            control_within::<AppCommandRun>(
                AppCommandRunParams {
                    command,
                    args: args.unwrap_or(serde_json::Value::Null),
                },
                RUN_TIMEOUT,
            )
            .map(|run| run.result),
        ),
    }
}

fn parse_json_args(json: &str) -> Result<serde_json::Value, String> {
    serde_json::from_str(json)
        .map_err(|error| t!("app.bad_args", error = error.to_string()).into_owned())
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::test_parse;

    fn parse_run_args(list: &[&str]) -> Result<serde_json::Value, String> {
        let mut argv = vec!["smelt", "app", "run", "smelt.app/open-view"];
        argv.extend_from_slice(list);
        match test_parse(&argv)? {
            crate::Command::App {
                command: AppCommand::Run { args, .. },
            } => Ok(args.unwrap_or(serde_json::Value::Null)),
            other => panic!("unexpected command: {other:?}"),
        }
    }

    #[test]
    fn arguments_are_one_json_value() {
        assert_eq!(parse_run_args(&[]).unwrap(), serde_json::Value::Null);
        assert_eq!(
            parse_run_args(&["--args", r#"{"view":"hello/main"}"#]).unwrap(),
            serde_json::json!({ "view": "hello/main" })
        );
        assert_eq!(
            parse_run_args(&[r#"--args={"view":"hello/main"}"#]).unwrap(),
            serde_json::json!({ "view": "hello/main" })
        );
        assert!(parse_run_args(&["--args"]).is_err());
        assert!(parse_run_args(&["--args", "{"]).is_err());
        assert!(parse_run_args(&["--bogus", "1"]).is_err());
    }
}
