//! `smelt group …`：以用户身份管理本机的智能体群组、在群里发言。
//!
//! 群里的智能体发言走 `smelt peer group-post`（身份按进程树认），不走这里。

use crate::{control, respond};
use clap::{Args, Subcommand};
use smelt_model::agent_group::{
    GroupCreateParams, GroupIdParams, GroupMemberAddParams, GroupMemberParams, GroupMemberSource,
    GroupMessagesParams, GroupPostParams, GroupUpdateParams,
};
use smelt_model::control_api::{
    GroupCreate, GroupDelete, GroupList, GroupMemberAdd, GroupMemberRemove, GroupMessages,
    GroupPost, GroupUpdate,
};
use smelt_runtime_client::protocol::control::EmptyParams;

#[derive(Subcommand, Debug)]
pub(crate) enum GroupCommand {
    /// List groups and their members
    List,
    /// Create a group
    Create(CreateArgs),
    /// Pause a group: members stop being woken until it resumes
    Pause {
        /// Group id
        group: String,
    },
    /// Resume a paused group and deliver the mentions that waited
    Resume {
        /// Group id
        group: String,
    },
    /// Delete a group; conversations it created are archived
    Delete {
        /// Group id
        group: String,
    },
    /// Add a member: a new conversation (--agent) or an existing one (--session)
    Add(AddArgs),
    /// Remove a member; a conversation the group created is archived
    Remove {
        /// Group id
        #[arg(long)]
        group: String,
        /// Member id
        #[arg(long)]
        member: String,
    },
    /// Show recent messages
    Messages(MessagesArgs),
    /// Post a message as the user; @alias wakes that member
    Post {
        /// Group id
        #[arg(long)]
        group: String,
        /// Message text
        #[arg(long = "message", alias = "text")]
        message: String,
    },
}

#[derive(Args, Debug)]
pub(crate) struct CreateArgs {
    /// Group title
    #[arg(long)]
    title: String,
    /// What the group is for; shown to members
    #[arg(long, default_value = "")]
    description: String,
    /// Default directory for conversations the group creates
    #[arg(long)]
    project: Option<String>,
}

#[derive(Args, Debug)]
pub(crate) struct AddArgs {
    /// Group id
    #[arg(long)]
    group: String,
    /// Alias used for @mentions
    #[arg(long)]
    alias: String,
    /// Agent option for a new conversation (as in the new-session menu)
    #[arg(long, conflicts_with = "session", required_unless_present = "session")]
    agent: Option<String>,
    /// Working directory for the new conversation (defaults to the group's project)
    #[arg(long, requires = "agent")]
    cwd: Option<String>,
    /// Existing conversation id to add instead of creating one
    #[arg(long)]
    session: Option<String>,
    /// What this member does; shown to everyone in the group
    #[arg(long, default_value = "")]
    role: String,
    /// Make this member the coordinator (gets messages that mention nobody)
    #[arg(long)]
    coordinator: bool,
}

#[derive(Args, Debug)]
pub(crate) struct MessagesArgs {
    /// Group id
    #[arg(long)]
    group: String,
    /// Only messages before this sequence number
    #[arg(long)]
    before: Option<i64>,
    /// How many messages (default 50)
    #[arg(long)]
    limit: Option<u32>,
}

pub(crate) fn run(command: GroupCommand) -> i32 {
    match command {
        GroupCommand::List => respond(control::<GroupList>(EmptyParams::default())),
        GroupCommand::Create(args) => {
            let project_root = match args.project.as_deref().map(crate::absolute).transpose() {
                Ok(root) => root,
                Err(message) => return crate::fail(&message),
            };
            respond(control::<GroupCreate>(GroupCreateParams {
                title: args.title,
                description: args.description,
                project_root,
            }))
        }
        GroupCommand::Pause { group } => respond(control::<GroupUpdate>(paused(group, true))),
        GroupCommand::Resume { group } => respond(control::<GroupUpdate>(paused(group, false))),
        GroupCommand::Delete { group } => {
            respond(control::<GroupDelete>(GroupIdParams { group_id: group }))
        }
        GroupCommand::Add(args) => {
            let source = match (args.session, args.agent) {
                (Some(session_id), _) => GroupMemberSource::Existing { session_id },
                (None, Some(agent_option_id)) => GroupMemberSource::New {
                    agent_option_id,
                    cwd: args.cwd,
                },
                (None, None) => unreachable!("clap requires --agent or --session"),
            };
            respond(control::<GroupMemberAdd>(GroupMemberAddParams {
                group_id: args.group,
                alias: args.alias,
                role: args.role,
                coordinator: args.coordinator,
                source,
            }))
        }
        GroupCommand::Remove { group, member } => {
            respond(control::<GroupMemberRemove>(GroupMemberParams {
                group_id: group,
                member_id: member,
            }))
        }
        GroupCommand::Messages(args) => respond(control::<GroupMessages>(GroupMessagesParams {
            group_id: args.group,
            before_seq: args.before,
            limit: args.limit,
        })),
        GroupCommand::Post { group, message } => respond(control::<GroupPost>(GroupPostParams {
            group_id: group,
            content: message,
        })),
    }
}

fn paused(group_id: String, paused: bool) -> GroupUpdateParams {
    GroupUpdateParams {
        group_id,
        paused: Some(paused),
        ..Default::default()
    }
}

#[cfg(test)]
mod tests {
    use crate::{Command, test_parse};

    #[test]
    fn add_needs_exactly_one_of_agent_or_session() {
        assert!(test_parse(&["smelt", "group", "add", "--group", "g", "--alias", "a"]).is_err());
        assert!(
            test_parse(&[
                "smelt",
                "group",
                "add",
                "--group",
                "g",
                "--alias",
                "a",
                "--agent",
                "codex",
                "--session",
                "acp-1",
            ])
            .is_err()
        );
        assert!(matches!(
            test_parse(&[
                "smelt",
                "group",
                "add",
                "--group",
                "g",
                "--alias",
                "a",
                "--session",
                "acp-1",
            ]),
            Ok(Command::Group { .. })
        ));
    }
}
