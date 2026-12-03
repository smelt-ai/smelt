//! `smelt peer …`：供未接入 ACP `mcpServers` 的第三方 / 自定义智能体经终端兜底跨对话协作。
//!
//! 来源会话由 `smeltd` 按本进程的内核 PID 进程树认定，命令行不接受伪造来源参数。

use crate::{control, respond};
use clap::{Args, Subcommand};
use smelt_model::control_api::{
    PeerGroupPost, PeerGroupRead, PeerSessionList, PeerSessionRead, PeerSessionSend,
    PeerSessionSpawn,
};

#[derive(Subcommand, Debug)]
pub(crate) enum PeerCommand {
    /// List active peer sessions
    List(ListArgs),
    /// Read recent turns from a peer session
    Read(ReadArgs),
    /// Send a message to a peer session
    Send(SendArgs),
    /// Spawn a new peer session for a task
    Spawn(SpawnArgs),
    /// Post to an agent group this conversation belongs to; @alias wakes that member
    #[command(name = "group-post")]
    GroupPost(GroupPostArgs),
    /// Read members and recent messages of an agent group this conversation belongs to
    #[command(name = "group-read")]
    GroupRead(GroupReadArgs),
}

#[derive(Args, Debug)]
pub(crate) struct GroupPostArgs {
    /// Group id (grp-…)
    #[arg(long)]
    group: String,
    /// Message text
    #[arg(long = "message", alias = "text")]
    message: String,
    /// Optional idempotency key (toolCallId)
    #[arg(long = "idempotency-key")]
    idempotency_key: Option<String>,
}

#[derive(Args, Debug)]
pub(crate) struct GroupReadArgs {
    /// Group id (grp-…)
    #[arg(long)]
    group: String,
    /// Only messages before this sequence number
    #[arg(long)]
    before: Option<i64>,
    /// How many messages (1..50, default 20)
    #[arg(long)]
    limit: Option<u64>,
}

#[derive(Args, Debug)]
pub(crate) struct ListArgs {
    /// Filter peers by query
    #[arg(long)]
    query: Option<String>,
    /// Exclude saved agent definitions from the list
    #[arg(long = "no-agents")]
    no_agents: bool,
}

#[derive(Args, Debug)]
pub(crate) struct ReadArgs {
    /// Target session id
    session_id: String,
    /// Number of recent turns to read (1..5)
    #[arg(long)]
    limit: Option<u64>,
}

#[derive(Args, Debug)]
pub(crate) struct SendArgs {
    /// Target session id
    #[arg(long)]
    to: String,
    /// Message text
    #[arg(long = "message", alias = "text")]
    message: String,
    /// Message kind: message | task | completion
    #[arg(long)]
    kind: Option<String>,
    /// Peer message id being replied to
    #[arg(long = "reply-to")]
    reply_to: Option<String>,
    /// Optional idempotency key (toolCallId)
    #[arg(long = "idempotency-key")]
    idempotency_key: Option<String>,
}

#[derive(Args, Debug)]
pub(crate) struct SpawnArgs {
    /// Session title
    #[arg(long)]
    title: String,
    /// Task instructions
    #[arg(long = "task", alias = "message")]
    task: String,
    /// Optional agent id
    #[arg(long)]
    agent: Option<String>,
    /// Optional working directory
    #[arg(long)]
    cwd: Option<String>,
    /// Optional idempotency key (toolCallId)
    #[arg(long = "idempotency-key")]
    idempotency_key: Option<String>,
}

pub(crate) fn run(command: PeerCommand) -> i32 {
    match command {
        PeerCommand::List(args) => respond(call_peer_reply::<PeerSessionList>(list_payload(args))),
        PeerCommand::Read(args) => respond(call_peer_reply::<PeerSessionRead>(read_payload(args))),
        PeerCommand::Send(args) => respond(call_peer_reply::<PeerSessionSend>(send_payload(args))),
        PeerCommand::Spawn(args) => {
            respond(call_peer_reply::<PeerSessionSpawn>(spawn_payload(args)))
        }
        PeerCommand::GroupPost(args) => {
            respond(call_peer_reply::<PeerGroupPost>(serde_json::json!({
                "group_id": args.group,
                "text": args.message,
                "toolCallId": args
                    .idempotency_key
                    .unwrap_or_else(|| format!("cli-{}", uuid::Uuid::new_v4().simple())),
            })))
        }
        PeerCommand::GroupRead(args) => {
            let mut body = serde_json::json!({ "group_id": args.group });
            if let Some(before) = args.before {
                body["before_seq"] = before.into();
            }
            if let Some(limit) = args.limit {
                body["limit"] = limit.into();
            }
            respond(call_peer_reply::<PeerGroupRead>(body))
        }
    }
}

fn call_peer_reply<C>(params: serde_json::Value) -> Result<serde_json::Value, String>
where
    C: smelt_runtime_client::protocol::control::ControlCall<
            Params = serde_json::Value,
            Result = serde_json::Value,
        >,
{
    let reply = control::<C>(params)?;
    if reply.get("ok").and_then(serde_json::Value::as_bool) == Some(false) {
        let error = reply
            .get("error")
            .and_then(serde_json::Value::as_str)
            .unwrap_or("peer request rejected");
        return Err(error.to_string());
    }
    Ok(reply)
}

fn list_payload(args: ListArgs) -> serde_json::Value {
    let mut map = serde_json::Map::new();
    map.insert("includeAgents".into(), (!args.no_agents).into());
    if let Some(query) = args.query {
        map.insert("query".into(), query.into());
    }
    serde_json::Value::Object(map)
}

fn read_payload(args: ReadArgs) -> serde_json::Value {
    let mut map = serde_json::Map::new();
    map.insert("sessionId".into(), args.session_id.into());
    if let Some(limit) = args.limit {
        map.insert("limit".into(), limit.into());
    }
    serde_json::Value::Object(map)
}

fn send_payload(args: SendArgs) -> serde_json::Value {
    let mut map = serde_json::Map::new();
    map.insert("to".into(), args.to.into());
    map.insert("text".into(), args.message.into());
    map.insert(
        "toolCallId".into(),
        args.idempotency_key
            .unwrap_or_else(|| format!("cli-{}", uuid::Uuid::new_v4().simple()))
            .into(),
    );
    if let Some(kind) = args.kind {
        map.insert("kind".into(), kind.into());
    }
    if let Some(reply_to) = args.reply_to {
        map.insert("replyTo".into(), reply_to.into());
    }
    serde_json::Value::Object(map)
}

fn spawn_payload(args: SpawnArgs) -> serde_json::Value {
    let mut map = serde_json::Map::new();
    map.insert("title".into(), args.title.into());
    map.insert("task".into(), args.task.into());
    map.insert(
        "toolCallId".into(),
        args.idempotency_key
            .unwrap_or_else(|| format!("cli-{}", uuid::Uuid::new_v4().simple()))
            .into(),
    );
    if let Some(agent) = args.agent {
        map.insert("agent".into(), agent.into());
    }
    if let Some(cwd) = args.cwd {
        map.insert("cwd".into(), cwd.into());
    }
    serde_json::Value::Object(map)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::test_parse;

    fn parse_peer(sub: &[&str]) -> Result<PeerCommand, String> {
        let mut argv = vec!["smelt", "peer"];
        argv.extend_from_slice(sub);
        match test_parse(&argv)? {
            crate::Command::Peer { command } => Ok(command),
            other => panic!("unexpected command: {other:?}"),
        }
    }

    #[test]
    fn parse_peer_subcommands_builds_expected_payloads() {
        let PeerCommand::List(list_args) =
            parse_peer(&["list", "--query", "codex", "--no-agents"]).unwrap()
        else {
            panic!("expected peer list");
        };
        let listed = list_payload(list_args);
        assert_eq!(listed["query"], "codex");
        assert_eq!(listed["includeAgents"], false);

        let PeerCommand::Read(read_args) = parse_peer(&["read", "acp-1", "--limit=3"]).unwrap()
        else {
            panic!("expected peer read");
        };
        let read = read_payload(read_args);
        assert_eq!(read["sessionId"], "acp-1");
        assert_eq!(read["limit"], 3);

        let PeerCommand::Send(send_args) = parse_peer(&[
            "send",
            "--to",
            "acp-2",
            "--message",
            "好了",
            "--kind",
            "completion",
            "--reply-to",
            "pm-1",
            "--idempotency-key",
            "k1",
        ])
        .unwrap() else {
            panic!("expected peer send");
        };
        let sent = send_payload(send_args);
        assert_eq!(sent["to"], "acp-2");
        assert_eq!(sent["text"], "好了");
        assert_eq!(sent["kind"], "completion");
        assert_eq!(sent["replyTo"], "pm-1");
        assert_eq!(sent["toolCallId"], "k1");

        // `--text` alias on send and `--message` alias on spawn continue working.
        let PeerCommand::Send(alias_send) =
            parse_peer(&["send", "--to", "acp-2", "--text", "ok"]).unwrap()
        else {
            panic!("expected peer send");
        };
        assert_eq!(send_payload(alias_send)["text"], "ok");

        let PeerCommand::Spawn(spawn_args) = parse_peer(&[
            "spawn",
            "--title",
            "Codex 写单测",
            "--task",
            "补齐单测",
            "--agent",
            "codex",
            "--cwd",
            "/work/app",
        ])
        .unwrap() else {
            panic!("expected peer spawn");
        };
        let spawned = spawn_payload(spawn_args);
        assert_eq!(spawned["title"], "Codex 写单测");
        assert_eq!(spawned["agent"], "codex");
        assert_eq!(spawned["cwd"], "/work/app");
        assert!(spawned["toolCallId"].as_str().unwrap().starts_with("cli-"));

        let PeerCommand::Spawn(alias_spawn) =
            parse_peer(&["spawn", "--title", "t", "--message", "do it"]).unwrap()
        else {
            panic!("expected peer spawn");
        };
        assert_eq!(spawn_payload(alias_spawn)["task"], "do it");
    }
}
