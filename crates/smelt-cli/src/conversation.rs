//! `smelt conversation …`：侧栏里的对话。
//!
//! 对话有两个 id：工作区目录里的对话 id，和智能体对话的会话 id（`agent chat` 返回的
//! `session_id`）。这里两个都认，按需要换成对应的那个。
//!
//! `send` 把一句话作为一次外部投递发进对话（正在跑就排在这一轮后面），立刻返回投递 id；
//! 这一轮的结果之后用 `result` 按 id 取，命令行不替调用方守着等。

use crate::{control, control_within, non_empty_message, respond};
use clap::{Args, Subcommand};
use rust_i18n::t;
use smelt_model::control_api::{
    ConversationPrompt, ConversationPromptParams, ConversationTurnResult,
    ConversationTurnResultParams, WorkspaceConversationArchive, WorkspaceConversationDelete,
    WorkspaceDirectoryGet,
};
use smelt_model::workspace_directory::{
    WorkspaceConversation, WorkspaceConversationArchiveParams, WorkspaceConversationIdParams,
};
use smelt_runtime_client::protocol::control::EmptyParams;

#[derive(Subcommand, Debug)]
pub(crate) enum ConversationCommand {
    /// List conversations
    List(ListFilter),
    /// Queue a turn in an agent conversation and return a delivery_id
    Send {
        /// Conversation id, session_id, or native history_session_id
        id: String,
        /// Message text to send
        #[arg(long, value_parser = non_empty_message)]
        message: String,
    },
    /// Fetch the result of a previously queued delivery
    Result {
        /// Conversation id, session_id, or native history_session_id
        id: String,
        /// Delivery id returned by `send`
        delivery_id: String,
    },
    /// Rename an agent conversation
    Rename {
        /// Conversation id, session_id, or native history_session_id
        id: String,
        /// New title
        #[arg(long, value_parser = non_empty_title)]
        title: String,
    },
    /// Archive a conversation
    Archive {
        /// Conversation id, session_id, or native history_session_id
        id: String,
    },
    /// Unarchive a conversation
    Unarchive {
        /// Conversation id, session_id, or native history_session_id
        id: String,
    },
    /// Delete a conversation
    Delete {
        /// Conversation id, session_id, or native history_session_id
        id: String,
    },
}

#[derive(Args, Debug, Default, PartialEq, Eq)]
pub(crate) struct ListFilter {
    /// Filter to conversations belonging to one agent definition id
    #[arg(long)]
    agent: Option<String>,
    /// Include archived conversations
    #[arg(long)]
    archived: bool,
}

pub(crate) fn run(command: ConversationCommand) -> i32 {
    match command {
        ConversationCommand::List(filter) => respond(list(&filter)),
        ConversationCommand::Rename { id, title } => respond(rename(&id, &title)),
        ConversationCommand::Send { id, message } => respond(send(&id, message)),
        ConversationCommand::Result { id, delivery_id } => respond(turn_result(&id, &delivery_id)),
        ConversationCommand::Archive { id } => respond(change("archive", &id)),
        ConversationCommand::Unarchive { id } => respond(change("unarchive", &id)),
        ConversationCommand::Delete { id } => respond(change("delete", &id)),
    }
}

fn non_empty_title(value: &str) -> Result<String, String> {
    if value.trim().is_empty() {
        return Err(t!("conversation.title_missing").into_owned());
    }
    Ok(value.to_string())
}

fn directory() -> Result<Vec<WorkspaceConversation>, String> {
    control::<WorkspaceDirectoryGet>(EmptyParams::default())
        .map(|directory| directory.conversations)
}

fn list(filter: &ListFilter) -> Result<serde_json::Value, String> {
    let conversations = directory()?;
    Ok(serde_json::json!({ "conversations": summarize(&conversations, filter) }))
}

/// 新的在前；默认不列已归档的。
fn summarize(
    conversations: &[WorkspaceConversation],
    filter: &ListFilter,
) -> Vec<serde_json::Value> {
    let mut picked: Vec<&WorkspaceConversation> = conversations
        .iter()
        .filter(|conversation| filter.archived || conversation.archived_at.is_none())
        .filter(|conversation| {
            filter.agent.as_deref().is_none_or(|agent| {
                conversation
                    .acp
                    .as_ref()
                    .and_then(|acp| acp.agent_definition_id.as_deref())
                    == Some(agent)
            })
        })
        .collect();
    picked.sort_by_key(|conversation| std::cmp::Reverse(conversation.last_updated_at));
    picked.into_iter().map(summary).collect()
}

fn summary(conversation: &WorkspaceConversation) -> serde_json::Value {
    let acp = conversation.acp.as_ref();
    let title = conversation
        .custom_title
        .clone()
        .or_else(|| acp.and_then(|acp| acp.session_title.clone()))
        .unwrap_or_default();
    serde_json::json!({
        "id": conversation.id,
        "session_id": acp.map(|acp| &acp.sid),
        "history_session_id": acp.and_then(|acp| acp.history_session_id.as_ref()),
        "title": title,
        "agent": acp.map(|acp| &acp.agent),
        "agent_definition_id": acp.and_then(|acp| acp.agent_definition_id.as_ref()),
        "automation_id": acp.and_then(|acp| acp.automation_id.as_ref()),
        "cwd": acp.and_then(|acp| acp.cwd.as_ref()),
        "archived": conversation.archived_at.is_some(),
        "last_updated_at": conversation.last_updated_at,
        "terminal": acp.is_none(),
    })
}

/// 对话 id、守护会话 id 或 agent 原生会话 id（`history_session_id`）都行。
/// 同一段原生历史若存在已归档和当前打开的多条记录，优先命中未归档且最近更新的。
fn find<'a>(
    conversations: &'a [WorkspaceConversation],
    id: &str,
) -> Result<&'a WorkspaceConversation, String> {
    conversations
        .iter()
        .find(|conversation| {
            conversation.id == id || conversation.acp.as_ref().is_some_and(|acp| acp.sid == id)
        })
        .or_else(|| {
            conversations
                .iter()
                .filter(|conversation| {
                    conversation
                        .acp
                        .as_ref()
                        .and_then(|acp| acp.history_session_id.as_deref())
                        == Some(id)
                })
                .max_by_key(|conversation| {
                    (
                        conversation.archived_at.is_none(),
                        conversation.last_updated_at,
                    )
                })
        })
        .ok_or_else(|| t!("conversation.not_found", id = id).into_owned())
}

fn rename(id: &str, title: &str) -> Result<serde_json::Value, String> {
    let conversations = directory()?;
    let conversation = find(&conversations, id)?;
    let Some(acp) = &conversation.acp else {
        return Err(t!("conversation.terminal_rename").into_owned());
    };
    let renamed =
        smelt_client::session_ops::rename_agent_conversation(&crate::runtime(), &acp.sid, title)?;
    serde_json::to_value(renamed).map_err(|error| error.to_string())
}

/// 智能体对话的会话 id。终端没有，发不了话。
fn session_id(id: &str) -> Result<String, String> {
    let conversations = directory()?;
    let conversation = find(&conversations, id)?;
    conversation
        .acp
        .as_ref()
        .map(|acp| acp.sid.clone())
        .ok_or_else(|| t!("conversation.terminal_send").into_owned())
}

/// 挂起的对话要先唤醒、等它续上历史，运行时最多等两分钟；多留一点给往返。
const SEND_TIMEOUT: std::time::Duration = std::time::Duration::from_secs(150);

fn send(id: &str, text: String) -> Result<serde_json::Value, String> {
    let session_id = session_id(id)?;
    let delivery_id = uuid::Uuid::new_v4().to_string();
    control_within::<ConversationPrompt>(
        ConversationPromptParams {
            session_id: session_id.clone(),
            delivery_id: delivery_id.clone(),
            text,
            disallowed_tools: Vec::new(),
        },
        SEND_TIMEOUT,
    )?;
    Ok(serde_json::json!({ "session_id": session_id, "delivery_id": delivery_id }))
}

fn turn_result(id: &str, delivery_id: &str) -> Result<serde_json::Value, String> {
    let status = control::<ConversationTurnResult>(ConversationTurnResultParams {
        session_id: session_id(id)?,
        delivery_id: delivery_id.to_string(),
    })?;
    serde_json::to_value(status).map_err(|error| error.to_string())
}

fn change(verb: &str, id: &str) -> Result<serde_json::Value, String> {
    let conversations = directory()?;
    let conversation_id = find(&conversations, id)?.id.clone();
    match verb {
        "archive" | "unarchive" => {
            control::<WorkspaceConversationArchive>(WorkspaceConversationArchiveParams {
                conversation_id: conversation_id.clone(),
                archived: verb == "archive",
                target_workset_id: None,
            })
        }
        _ => control::<WorkspaceConversationDelete>(WorkspaceConversationIdParams {
            conversation_id: conversation_id.clone(),
        }),
    }?;
    Ok(serde_json::json!({ "id": conversation_id }))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::test_parse;
    use smelt_model::workspace_directory::WorkspaceAcp;

    fn conversation(
        id: &str,
        sid: Option<&str>,
        agent: Option<&str>,
        updated: i64,
    ) -> WorkspaceConversation {
        WorkspaceConversation {
            id: id.into(),
            last_updated_at: updated,
            acp: sid.map(|sid| WorkspaceAcp {
                sid: sid.into(),
                agent_definition_id: agent.map(str::to_string),
                ..Default::default()
            }),
            ..Default::default()
        }
    }

    fn parse_list(list: &[&str]) -> Result<ListFilter, String> {
        let mut argv = vec!["smelt", "conversation", "list"];
        argv.extend_from_slice(list);
        match test_parse(&argv)? {
            crate::Command::Conversation {
                command: ConversationCommand::List(filter),
            } => Ok(filter),
            other => panic!("unexpected command: {other:?}"),
        }
    }

    fn parse_send(list: &[&str]) -> Result<String, String> {
        let mut argv = vec!["smelt", "conversation", "send", "c1"];
        argv.extend_from_slice(list);
        match test_parse(&argv)? {
            crate::Command::Conversation {
                command: ConversationCommand::Send { message, .. },
            } => Ok(message),
            other => panic!("unexpected command: {other:?}"),
        }
    }

    #[test]
    fn find_accepts_either_id() {
        let conversations = [conversation("c1", Some("s1"), None, 0)];
        assert_eq!(find(&conversations, "c1").unwrap().id, "c1");
        assert_eq!(find(&conversations, "s1").unwrap().id, "c1");
        assert!(find(&conversations, "s2").is_err());
    }

    #[test]
    fn find_accepts_history_session_id_and_prefers_active() {
        let mut archived = conversation("old", Some("acp-old"), None, 10);
        archived.archived_at = Some(1);
        archived.acp.as_mut().unwrap().history_session_id = Some("native-1".into());

        let mut active = conversation("cur", Some("acp-cur"), None, 5);
        active.acp.as_mut().unwrap().history_session_id = Some("native-1".into());

        let conversations = [archived, active];
        assert_eq!(find(&conversations, "native-1").unwrap().id, "cur");
        assert_eq!(find(&conversations, "acp-old").unwrap().id, "old");
    }

    #[test]
    fn summary_exposes_history_session_id() {
        let mut item = conversation("c1", Some("acp-1"), None, 1);
        item.acp.as_mut().unwrap().history_session_id = Some("native-1".into());
        let json = summary(&item);
        assert_eq!(json["session_id"], "acp-1");
        assert_eq!(json["history_session_id"], "native-1");
    }

    #[test]
    fn list_hides_archived_and_filters_by_agent() {
        let mut archived = conversation("old", Some("s0"), Some("writer"), 5);
        archived.archived_at = Some(1);
        let conversations = [
            conversation("a", Some("s1"), Some("writer"), 1),
            conversation("b", None, None, 3),
            conversation("c", Some("s2"), Some("writer"), 2),
            archived,
        ];
        let ids = |filter: &ListFilter| {
            summarize(&conversations, filter)
                .into_iter()
                .map(|summary| summary["id"].as_str().unwrap().to_string())
                .collect::<Vec<_>>()
        };
        assert_eq!(ids(&ListFilter::default()), ["b", "c", "a"]);
        assert_eq!(
            ids(&parse_list(&["--agent", "writer", "--archived"]).unwrap()),
            ["old", "c", "a"]
        );
        assert_eq!(
            ids(&parse_list(&["--agent=writer", "--archived"]).unwrap()),
            ["old", "c", "a"]
        );
        assert!(parse_list(&["--agent"]).is_err());
    }

    #[test]
    fn send_takes_exactly_one_message() {
        assert_eq!(parse_send(&["--message", "hi"]).unwrap(), "hi");
        assert_eq!(parse_send(&["--message=hi"]).unwrap(), "hi");
        assert!(parse_send(&["--message", " "]).is_err());
        assert!(parse_send(&["--message"]).is_err());
        assert!(parse_send(&["hi"]).is_err());
        assert!(parse_send(&[]).is_err());
    }
}
