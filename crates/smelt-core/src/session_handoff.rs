//! 会话交接：从历史页把一份会话迁移给另一个 agent 时，新会话的首条 prompt。
//!
//! 为什么跨 agent 只能交 prompt：ACP 的 `session/load` 只认目标 agent 自己 session
//! store 里的 id（见 `acp_conn.rs` 冷恢复那段注释），协议里没有「导入一段外部历史」
//! 的方法；把历史伪造进目标 agent 的私有存档目录，要跟各家私有格式（如 Grok 一个会话
//! 就是 12 个文件外加一份 FTS sqlite 索引）赛跑，上游一改格式就静默错位，因此不做。
//!
//! 原会话的内容不抄进 prompt，只给存档路径，新 agent 用自己的读文件工具按需读。

use crate::agent_kind::ConversationAgentKind;

/// 交接的一端：哪家 agent，以及（可选的）workspace profile 名。
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct HandoffPeer<'a> {
    pub agent: ConversationAgentKind,
    /// `None` = 该 agent 的默认 workspace。
    pub profile_label: Option<&'a str>,
}

impl<'a> HandoffPeer<'a> {
    pub fn new(agent: ConversationAgentKind, profile_label: Option<&'a str>) -> Self {
        Self {
            agent,
            profile_label,
        }
    }

    /// 给人看的名字：profile 会带上底层 agent，否则「Claude Quant」这种自定义名
    /// 单独出现时看不出是哪家。
    pub fn display(&self) -> String {
        match self.profile_label {
            Some(label) => format!("{label}（{}）", self.agent.label()),
            None => self.agent.label().to_string(),
        }
    }
}

pub struct HandoffContext<'a> {
    pub source_title: &'a str,
    pub source: HandoffPeer<'a>,
    pub target: HandoffPeer<'a>,
    pub cwd: &'a str,
    /// 历史读取器发现的源模型。只作为交代写进 prompt，不会真去设置目标模型——
    /// 那是各家私有取值。
    pub source_model: Option<&'a str>,
    /// 原会话在运行时那台机器上的存档：文件或目录，各家自己的格式。
    pub archive_path: &'a str,
}

pub fn build_handoff_prompt(ctx: &HandoffContext<'_>) -> String {
    let mut lines = vec![
        format!(
            "这是从 Smelt 原会话「{title}」迁移过来的新会话：原会话由 {from} 进行，现在由你（{to}）接手。",
            title = ctx.source_title,
            from = ctx.source.display(),
            to = ctx.target.display(),
        ),
        format!("工作目录：{}", ctx.cwd),
    ];
    if let Some(model) = ctx.source_model {
        lines.push(format!("原会话使用的模型：{model}"));
    }
    lines.push(String::new());
    lines.push(format!(
        "原会话的内容没有抄在这里，存档在：`{path}`",
        path = ctx.archive_path
    ));
    lines.push(format!(
        "这是 {agent} 自己的存档（文件或目录，可能很大）。先读最后一段弄清做到哪、下一步是什么，需要细节再往前找，别整份读进来。",
        agent = ctx.source.agent.label(),
    ));
    // agy 的存档是 SQLite，正文是 protobuf（见 `antigravity_history`），按文件读只有乱码；
    // 其它几家都是 JSONL，直接读就行。
    if ctx.source.agent == ConversationAgentKind::Antigravity {
        lines.push(format!(
            "它是 SQLite，正文是二进制，直接读不出来：运行 `smelt history get --agent {agent} {path}` 拿到解析好的对话（JSON）。",
            agent = ctx.source.agent.id(),
            path = shell_words::quote(ctx.archive_path),
        ));
    }
    lines.push(String::new());
    // 跨 agent 时这句是必要的：模型、推理档位、权限模式、MCP 配置、各家自己注入的规则
    // 文件都留在原会话，目标 agent 按自己的环境重新来一遍才是对的。
    lines.push(
        "动手前先核对当前工作区文件和 Git 状态：原会话里的工具输出不一定还成立。原会话的模型、权限模式、MCP 配置和 agent 规则文件都不随迁移带过来，一切以你当前环境为准。"
            .to_string(),
    );
    lines.join("\n")
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn prompt_names_both_sides_and_points_at_the_archive() {
        let prompt = build_handoff_prompt(&HandoffContext {
            source_title: "滚动问题",
            source: HandoffPeer::new(ConversationAgentKind::Claude, Some("Claude Quant")),
            target: HandoffPeer::new(ConversationAgentKind::Codex, None),
            cwd: "/tmp/project",
            source_model: Some("claude-opus-5"),
            archive_path: "/Users/u/Claude Workspaces/quant/projects/x/s.jsonl",
        });
        assert!(prompt.contains("「滚动问题」"), "{prompt}");
        assert!(
            prompt.contains("原会话由 Claude Quant（Claude Code） 进行"),
            "{prompt}"
        );
        assert!(prompt.contains("现在由你（Codex）接手"), "{prompt}");
        assert!(prompt.contains("工作目录：/tmp/project"), "{prompt}");
        assert!(
            prompt.contains("原会话使用的模型：claude-opus-5"),
            "{prompt}"
        );
        assert!(
            prompt.contains("存档在：`/Users/u/Claude Workspaces/quant/projects/x/s.jsonl`"),
            "{prompt}"
        );
        assert!(prompt.contains("这是 Claude Code 自己的存档"), "{prompt}");
        assert!(prompt.contains("不随迁移带过来"), "{prompt}");
    }

    #[test]
    fn antigravity_archive_is_read_through_the_cli() {
        let ctx = |agent, archive_path| HandoffContext {
            source_title: "t",
            source: HandoffPeer::new(agent, None),
            target: HandoffPeer::new(ConversationAgentKind::Pi, None),
            cwd: "/tmp/project",
            source_model: None,
            archive_path,
        };
        let path = "/Users/u/gemini home/conversations/c.db";
        let prompt = build_handoff_prompt(&ctx(ConversationAgentKind::Antigravity, path));
        let command = prompt
            .lines()
            .find_map(|line| {
                line.split('`')
                    .find(|part| part.starts_with("smelt history get"))
            })
            .unwrap_or_else(|| panic!("{prompt}"));
        assert_eq!(
            shell_words::split(command).unwrap(),
            ["smelt", "history", "get", "--agent", "antigravity", path]
        );

        let prompt = build_handoff_prompt(&ctx(ConversationAgentKind::Claude, "/x/s.jsonl"));
        assert!(!prompt.contains("smelt history get"), "{prompt}");
    }
}
