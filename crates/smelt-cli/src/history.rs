//! `smelt history …`：各家 agent 存在本机的历史会话，按项目目录查。
//!
//! 历史是 agent 自己的存档（Claude 的 jsonl 等），运行时只读、只按用户的意思删。`--agent`
//! 是历史来源的 id（`claude`、`codex`、`pi`、`antigravity` 等），`--cwd` 不给就是当前目录。
//! 想接着某段历史聊，用 `resume_id` 在桌面上续接。

use crate::{absolute, control, respond, usage};
use clap::{Args, Subcommand};
use rust_i18n::t;
use smelt_model::agent_kind::HistorySourceKind;
use smelt_runtime_client::protocol::history::{
    HistoryDeleteCall, HistoryDeleteParams, HistoryDetailCall, HistoryDetailParams,
    HistoryListCall, HistoryListParams,
};

#[derive(Subcommand, Debug)]
pub(crate) enum HistoryCommand {
    /// List saved sessions for an agent in a project directory
    List(HistoryFilterArgs),
    /// Read a saved session archive
    Get {
        /// Archive file path
        path: String,
        #[arg(long, value_parser = parse_agent)]
        agent: String,
    },
    /// Delete a saved session by resume_id
    Delete {
        /// Session resume_id
        resume_id: String,
        #[command(flatten)]
        filter: HistoryFilterArgs,
    },
}

#[derive(Args, Debug, PartialEq, Eq)]
pub(crate) struct HistoryFilterArgs {
    #[arg(long, value_parser = parse_agent)]
    agent: String,
    #[arg(long)]
    profile: Option<String>,
    #[arg(long)]
    cwd: Option<String>,
}

pub(crate) fn run(command: HistoryCommand) -> i32 {
    match command {
        HistoryCommand::List(filter) => match resolve_query(filter) {
            Ok(query) => respond(list(&query)),
            Err(message) => usage(&message),
        },
        HistoryCommand::Get { path, agent } => {
            respond(control::<HistoryDetailCall>(HistoryDetailParams {
                agent,
                path,
                ..Default::default()
            }))
        }
        HistoryCommand::Delete { resume_id, filter } => match resolve_query(filter) {
            Ok(query) => respond(delete(&query, &resume_id)),
            Err(message) => usage(&message),
        },
    }
}

#[derive(Debug, PartialEq, Eq)]
struct Query {
    agent: String,
    profile_id: Option<String>,
    cwd: String,
}

fn parse_agent(agent: &str) -> Result<String, String> {
    if HistorySourceKind::from_id(agent).is_none() {
        let known: Vec<&str> = HistorySourceKind::ALL
            .iter()
            .map(|kind| kind.id())
            .collect();
        return Err(t!(
            "history.unknown_agent",
            agent = agent,
            known = known.join(", ")
        )
        .into_owned());
    }
    Ok(agent.to_string())
}

fn resolve_query(filter: HistoryFilterArgs) -> Result<Query, String> {
    let cwd = match filter.cwd {
        Some(cwd) => absolute(&cwd)?,
        None => std::env::current_dir()
            .map_err(|error| error.to_string())
            .and_then(|dir| absolute(&dir.to_string_lossy()))?,
    };
    Ok(Query {
        agent: filter.agent,
        profile_id: filter.profile,
        cwd,
    })
}

fn list_params(query: &Query) -> HistoryListParams {
    HistoryListParams {
        agent: query.agent.clone(),
        profile_id: query.profile_id.clone(),
        cwd: query.cwd.clone(),
    }
}

fn list(query: &Query) -> Result<serde_json::Value, String> {
    let result = control::<HistoryListCall>(list_params(query))?;
    Ok(serde_json::json!({
        "cwd": query.cwd,
        "sessions": result.sessions,
        "agent_definition_ids": result.agent_definition_ids,
    }))
}

/// 运行时只删这个项目的历史列表里确实有的那一份，存档路径从列表里取。
fn delete(query: &Query, resume_id: &str) -> Result<serde_json::Value, String> {
    let sessions = control::<HistoryListCall>(list_params(query))?.sessions;
    let session = sessions
        .iter()
        .find(|session| session.resume_id == resume_id)
        .ok_or_else(|| t!("history.not_found", id = resume_id, cwd = query.cwd).into_owned())?;
    control::<HistoryDeleteCall>(HistoryDeleteParams {
        agent: query.agent.clone(),
        profile_id: query.profile_id.clone(),
        cwd: query.cwd.clone(),
        resume_id: session.resume_id.clone(),
        path: session.path.clone(),
    })?;
    Ok(serde_json::json!({ "resume_id": resume_id }))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::test_parse;

    fn parse_delete(list: &[&str]) -> Result<(String, Query), String> {
        let mut argv = vec!["smelt", "history", "delete"];
        argv.extend_from_slice(list);
        match test_parse(&argv)? {
            crate::Command::History {
                command: HistoryCommand::Delete { resume_id, filter },
            } => Ok((resume_id, resolve_query(filter)?)),
            other => panic!("unexpected command: {other:?}"),
        }
    }

    #[test]
    fn parse_reads_flags_and_one_target() {
        let (target, query) = parse_delete(&["--agent", "claude", "--cwd", "/", "abc"]).unwrap();
        assert_eq!(target, "abc");
        assert_eq!(
            query,
            Query {
                agent: "claude".into(),
                profile_id: None,
                // Windows 上是当前盘的根，如 `D:\`。
                cwd: crate::absolute("/").unwrap(),
            }
        );
        assert!(
            !query.cwd.starts_with(r"\\?\"),
            "不能是 Windows 的 verbatim 路径：{}",
            query.cwd
        );
        // 位置参数在前也行。
        let (target, query) = parse_delete(&["abc", "--agent=pi", "--cwd=/"]).unwrap();
        assert_eq!(target, "abc");
        assert_eq!(query.agent, "pi");
        assert!(parse_delete(&["--cwd", "/"]).is_err());
        assert!(parse_delete(&["--agent", "nope", "--cwd", "/", "abc"]).is_err());
        assert!(parse_delete(&["--agent", "claude", "--cwd", "/", "a", "b"]).is_err());
        assert!(parse_delete(&["--agent", "claude", "--bogus", "abc"]).is_err());
    }
}
