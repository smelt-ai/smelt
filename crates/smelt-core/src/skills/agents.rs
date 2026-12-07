//! 各家 agent 的技能目录能力表。
//!
//! 只收主流 agent：Smelt 自带的 Pi、已集成通知 hook 的那几家，加上 Gemini CLI。不在表里的
//! agent，它目录下的技能不扫描、也不替它建兼容链接。

use std::path::PathBuf;

/// 一家 agent 的技能目录。
#[derive(Debug)]
pub struct Agent {
    pub label: &'static str,
    /// 配置目录的默认位置，相对用户主目录。它在，这家 agent 就算在用。
    pub home: &'static str,
    /// 配置目录能被环境变量改到别处时，取实际位置（和这家 agent 别的功能用同一份规则）。
    pub resolve_home: Option<fn() -> PathBuf>,
    /// 有没有用户级技能目录：有的话就是配置目录下的 `skills`。
    pub has_user_dir: bool,
    /// 项目级技能目录，相对项目根；没有就是项目里只读 `.agents/skills`。
    pub project_dir: Option<&'static str>,
    pub reads_agents_dir: bool,
}

pub const AGENTS: &[Agent] = &[
    Agent {
        label: "Pi",
        home: ".pi/agent",
        resolve_home: Some(crate::pi_model_settings::pi_agent_dir),
        has_user_dir: true,
        project_dir: Some(".pi/skills"),
        reads_agents_dir: true,
    },
    Agent {
        label: "Claude Code",
        home: ".claude",
        resolve_home: Some(crate::claude_paths::config_home),
        has_user_dir: true,
        project_dir: Some(".claude/skills"),
        reads_agents_dir: false,
    },
    Agent {
        label: "Codex",
        home: ".codex",
        resolve_home: Some(codex_home),
        has_user_dir: false,
        project_dir: None,
        reads_agents_dir: true,
    },
    Agent {
        label: "Copilot",
        home: ".copilot",
        resolve_home: Some(copilot_home),
        has_user_dir: true,
        project_dir: Some(".github/skills"),
        reads_agents_dir: true,
    },
    Agent {
        label: "Cursor",
        home: ".cursor",
        resolve_home: None,
        has_user_dir: true,
        project_dir: Some(".cursor/skills"),
        reads_agents_dir: true,
    },
    Agent {
        label: "Gemini CLI",
        home: ".gemini",
        resolve_home: None,
        has_user_dir: true,
        project_dir: Some(".gemini/skills"),
        reads_agents_dir: true,
    },
    Agent {
        label: "Grok",
        home: ".grok",
        resolve_home: Some(grok_home),
        has_user_dir: false,
        project_dir: None,
        reads_agents_dir: true,
    },
    Agent {
        label: "Antigravity",
        home: ".gemini/config",
        resolve_home: None,
        has_user_dir: true,
        project_dir: None,
        reads_agents_dir: true,
    },
    Agent {
        label: "Kiro",
        home: ".kiro",
        resolve_home: None,
        has_user_dir: true,
        project_dir: Some(".kiro/skills"),
        reads_agents_dir: true,
    },
    Agent {
        label: "OpenCode",
        home: ".config/opencode",
        resolve_home: None,
        has_user_dir: true,
        project_dir: Some(".opencode/skills"),
        reads_agents_dir: true,
    },
];

fn codex_home() -> PathBuf {
    crate::session_history::codex_home(None)
}

fn copilot_home() -> PathBuf {
    crate::session_history::copilot_home(None)
}

fn grok_home() -> PathBuf {
    crate::session_history::grok_home(None)
}

pub fn find(label: &str) -> Option<&'static Agent> {
    AGENTS.iter().find(|agent| agent.label == label)
}

/// 在表里的先后，排序用。
pub fn rank(label: &str) -> usize {
    AGENTS
        .iter()
        .position(|agent| agent.label == label)
        .unwrap_or(AGENTS.len())
}
