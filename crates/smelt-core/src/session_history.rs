//! 历史会话浏览：列出某个项目下各家 agent CLI 本地保存的历史会话。每种格式由
//! 自己的 Provider 解析，共用 `SessionSummary`/`Turn`/`SessionDetail` 展示模型；
//! 续接同时支持 ACP 消息流和 CLI/TUI 两条路径。
//!
//! 各家格式调研自实测（CLI 版本可能变化，这些解析都是「尽力而为」，不是协议）：
//! - Claude: `~/.claude/projects/<项目目录编码>/<session_id>.jsonl`
//! - Codex: `~/.codex/sessions/<年>/<月>/<日>/rollout-*.jsonl`（按日期分区，不按项目）
//! - Grok: `~/.grok/sessions/<url编码cwd>/<session_id>/`（`summary.json` + `chat_history.jsonl`）
//! - Copilot: `~/.copilot/session-state/<session_id>/`（`workspace.yaml` + `events.jsonl`）
//! - Pi: `~/.pi/agent/sessions/**/<session>.jsonl`（可由 `PI_CODING_AGENT_DIR` /
//!   `PI_CODING_AGENT_SESSION_DIR` 或 `settings.json` 的 `sessionDir` 覆盖）

pub use smelt_model::session_history::*;

use crate::agent_kind::{ConversationAgentKind, HistorySourceKind};
use crate::fs::{FileSystem, LocalFs};
use chrono::{DateTime, Utc};
use serde_json::Value;
use smelt_model::runtime_path::PathStyle;
use std::cmp::Reverse;
use std::collections::HashSet;
use std::path::{Path, PathBuf};

// 项目目录编码 / transcript 路径：唯一权威来源现在是 crate::claude_paths。
// ACP 连接层挪进 smelt-core 后，续接可行性预检也要用同一份规则，不能这边一份那边一份。
pub use crate::claude_paths::{project_dir, projects_root};

fn parse_rfc3339(s: &str) -> Option<DateTime<Utc>> {
    DateTime::parse_from_rfc3339(s)
        .ok()
        .map(|t| t.with_timezone(&Utc))
}

fn same_cwd(a: &str, b: &str) -> bool {
    same_cwd_in(PathStyle::LOCAL, a, b)
}

fn same_cwd_in(style: PathStyle, a: &str, b: &str) -> bool {
    !a.trim().is_empty() && !b.trim().is_empty() && style.same_path(a, b)
}

type ListSessions = fn(&str, Option<&str>) -> Vec<SessionSummary>;
type LoadSessionDetail = fn(&Path) -> Option<SessionDetail>;

/// 一种 Agent 的历史数据 Provider。列表和详情在同一个注册点声明，调用方只负责
/// 传上下文，不再按 Agent 身份分发到具体解析器。
pub(crate) struct SessionHistoryProvider {
    pub agent: HistorySourceKind,
    list_sessions: ListSessions,
    load_detail: LoadSessionDetail,
}

impl SessionHistoryProvider {
    pub(crate) fn list_sessions(
        &self,
        cwd: &str,
        override_dir: Option<&str>,
    ) -> Vec<SessionSummary> {
        (self.list_sessions)(cwd, override_dir)
    }

    fn load_detail(&self, path: &Path) -> Option<SessionDetail> {
        (self.load_detail)(path)
    }
}

/// 历史 Provider 注册表。顺序必须与 `HistorySourceKind::ALL` 一致；完整性测试守住
/// 一种来源恰好对应一个 Provider，新增来源时不会漏掉列表或详情链路。
///
/// 注意这张表的键是 [`HistorySourceKind`] 而不是 `ConversationAgentKind`：能不能读
/// 历史取决于本机有没有落盘 transcript，跟有没有 ACP 无关。
pub(crate) static SESSION_HISTORY_PROVIDERS: &[SessionHistoryProvider] = &[
    SessionHistoryProvider {
        agent: HistorySourceKind::Conversation(ConversationAgentKind::Claude),
        list_sessions,
        load_detail: load_session_detail,
    },
    SessionHistoryProvider {
        agent: HistorySourceKind::Conversation(ConversationAgentKind::Copilot),
        list_sessions: list_copilot_sessions,
        load_detail: load_copilot_session_detail,
    },
    SessionHistoryProvider {
        agent: HistorySourceKind::Conversation(ConversationAgentKind::Codex),
        list_sessions: list_codex_sessions,
        load_detail: load_codex_session_detail,
    },
    SessionHistoryProvider {
        agent: HistorySourceKind::Conversation(ConversationAgentKind::Grok),
        list_sessions: list_grok_sessions,
        load_detail: load_grok_session_detail,
    },
    // TUI 和 `agy acp` 写的是同一份 `~/.gemini/antigravity-cli/`。
    SessionHistoryProvider {
        agent: HistorySourceKind::Conversation(ConversationAgentKind::Antigravity),
        list_sessions: list_antigravity_sessions,
        load_detail: load_antigravity_session_detail,
    },
    SessionHistoryProvider {
        agent: HistorySourceKind::Conversation(ConversationAgentKind::Cursor),
        list_sessions: list_cursor_sessions,
        load_detail: load_cursor_session_detail,
    },
    SessionHistoryProvider {
        agent: HistorySourceKind::Conversation(ConversationAgentKind::OpenCode),
        list_sessions: list_opencode_sessions,
        load_detail: load_opencode_session_detail,
    },
    SessionHistoryProvider {
        agent: HistorySourceKind::Conversation(ConversationAgentKind::Kiro),
        list_sessions: list_kiro_sessions,
        load_detail: load_kiro_session_detail,
    },
    SessionHistoryProvider {
        agent: HistorySourceKind::Conversation(ConversationAgentKind::Pi),
        list_sessions: list_pi_sessions,
        load_detail: load_pi_session_detail,
    },
];

/// 这一种来源的历史 Provider。通用 ACP（自定义 Agent）没有本地 transcript 可读，返回 None。
pub(crate) fn history_provider(
    agent: HistorySourceKind,
) -> Option<&'static SessionHistoryProvider> {
    SESSION_HISTORY_PROVIDERS
        .iter()
        .find(|provider| provider.agent == agent)
}

/// 能不能读这一种来源的历史。历史页按它决定要不要给自定义 Agent 开 tab。
pub fn has_history(agent: HistorySourceKind) -> bool {
    history_provider(agent).is_some()
}

pub fn load_agent_session_detail(agent: HistorySourceKind, path: &Path) -> Option<SessionDetail> {
    history_provider(agent)?.load_detail(path)
}

/// 从工具入参里挑出看着像文件/目录路径的值。只认各家实测存在的结构化参数名，
/// 不做启发式猜测——猜错了写进交接记录，会把下一个 agent 引到不存在的文件上。
fn tool_path_args(input: &Value) -> Vec<String> {
    const PATH_KEYS: [&str; 4] = ["file_path", "target_file", "path", "target_directory"];
    PATH_KEYS
        .iter()
        .filter_map(|key| input.get(key).and_then(|v| v.as_str()))
        .filter(|p| !p.trim().is_empty())
        .map(str::to_string)
        .collect()
}

/// 追加路径并去重（同一轮里 Read 完再 Edit 同一个文件很常见）。
fn push_unique_paths(target: &mut Vec<String>, paths: Vec<String>) {
    for path in paths {
        if !target.contains(&path) {
            target.push(path);
        }
    }
}

/// 列出某个项目目录下的所有历史会话，按最近活跃时间降序。
/// 只读扫描，可能要几十毫秒（视会话数量），调用方应放后台线程跑。
///
/// `override_dir`：多 workspace 场景下手动添加的 profile 显式指定的
/// `CLAUDE_CONFIG_DIR`（见 `crate::claude_paths::projects_root`），
/// `None` 就是默认 workspace，行为不变。
pub fn list_sessions(cwd: &str, override_dir: Option<&str>) -> Vec<SessionSummary> {
    list_sessions_with(&LocalFs, cwd, override_dir)
}

/// [`list_sessions`] 的 provider-aware 底层。路径解析仍遵循 Claude Code 的
/// 配置规则，目录扫描和 transcript 读取全部由 `fs` 决定。
pub fn list_sessions_with(
    fs: &dyn FileSystem,
    cwd: &str,
    override_dir: Option<&str>,
) -> Vec<SessionSummary> {
    let dir = projects_root(override_dir).join(project_dir(cwd));
    let Ok(entries) = fs.read_dir(&dir) else {
        return Vec::new();
    };
    let mut out: Vec<SessionSummary> = entries
        .into_iter()
        .map(|e| e.path)
        .filter(|p| p.extension().and_then(|e| e.to_str()) == Some("jsonl"))
        .filter_map(|path| summarize_session_with(fs, &path))
        .collect();
    out.sort_by_key(|item| std::cmp::Reverse(item.last_active_at));
    out
}

/// 用户消息的真实文本。`message.content` 有两种形状：老一点的纯字符串，和
/// 实测目前 Claude Code CLI（含 ACP 模式）在用的块数组
/// `[{"type":"text","text":"..."}]`——工具结果回填给 user 角色时也是数组
/// （`[{"type":"tool_result",...}]`），形状一样但不是真人发言，得按块的
/// `type` 精确区分，不能像之前那样直接把"是不是数组"当判断依据（那样会把
/// 块数组格式的真实发言也一并当成 tool_result 漏掉，历史页显示的用户消息
/// 就会全部消失）。
const CLAUDE_LOCAL_COMMAND_MARKERS: &[(&str, &str)] = &[
    ("<command-name>", "</command-name>"),
    ("<command-message>", "</command-message>"),
    ("<command-args>", "</command-args>"),
    ("<local-command-stdout>", "</local-command-stdout>"),
    ("<local-command-stderr>", "</local-command-stderr>"),
];

/// Match claude-agent-acp's replay filtering: local slash-command bookkeeping
/// is not a user turn and is deliberately omitted by `session/load`.
fn strip_claude_local_command_metadata(text: &str) -> Option<String> {
    let mut text = text.to_string();
    for (open, close) in CLAUDE_LOCAL_COMMAND_MARKERS {
        while let Some(start) = text.find(open) {
            let Some(relative_end) = text[start + open.len()..].find(close) else {
                break;
            };
            let end = start + open.len() + relative_end + close.len();
            text.replace_range(start..end, "");
        }
    }
    (!text.trim().is_empty()).then_some(text)
}

fn claude_user_text(content: &Value) -> Option<String> {
    if let Some(s) = content.as_str() {
        return strip_claude_local_command_metadata(s);
    }
    let blocks = content.as_array()?;
    let text = blocks
        .iter()
        .filter(|b| b.get("type").and_then(|t| t.as_str()) == Some("text"))
        .filter_map(|b| b.get("text").and_then(|t| t.as_str()))
        .filter_map(strip_claude_local_command_metadata)
        .collect::<Vec<_>>()
        .join("\n");
    (!text.trim().is_empty()).then_some(text)
}

fn summarize_session_with(fs: &dyn FileSystem, path: &Path) -> Option<SessionSummary> {
    let text = fs.read_to_string(path).ok()?;
    let session_id = path
        .file_stem()
        .and_then(|s| s.to_str())
        .unwrap_or("unknown")
        .to_string();

    let mut title: Option<String> = None;
    // `/rename` 起的名和 Claude 生成的标题，都是后写的算数；名字被清掉记成空。
    let mut renamed: Option<String> = None;
    let mut generated: Option<String> = None;
    let mut started_at: Option<DateTime<Utc>> = None;
    let mut last_active_at: Option<DateTime<Utc>> = None;
    let mut message_count = 0usize;
    let mut total_tokens = 0u64;
    let mut seen_uuids: HashSet<String> = HashSet::new();

    for line in text.lines() {
        let line = line.trim();
        if line.is_empty() {
            continue;
        }
        let Ok(row) = serde_json::from_str::<Value>(line) else {
            continue;
        };
        if row.get("isMeta").and_then(Value::as_bool) == Some(true) {
            continue;
        }
        let Some(kind) = row.get("type").and_then(|v| v.as_str()) else {
            continue;
        };
        let title_of = |field: &str| {
            row.get(field)
                .and_then(Value::as_str)
                .map(str::trim)
                .filter(|title| !title.is_empty())
                .map(String::from)
        };
        match kind {
            "custom-title" => renamed = title_of("customTitle"),
            "ai-title" => generated = title_of("aiTitle"),
            _ => {}
        }
        if kind != "user" && kind != "assistant" {
            continue;
        }
        let ts = row
            .get("timestamp")
            .and_then(|v| v.as_str())
            .and_then(|s| DateTime::parse_from_rfc3339(s).ok())
            .map(|t| t.with_timezone(&Utc));
        if let Some(ts) = ts {
            started_at = Some(started_at.map_or(ts, |s: DateTime<Utc>| s.min(ts)));
            last_active_at = Some(last_active_at.map_or(ts, |l: DateTime<Utc>| l.max(ts)));
        }

        if kind == "user" {
            if let Some(text) = row
                .get("message")
                .and_then(|m| m.get("content"))
                .and_then(claude_user_text)
            {
                message_count += 1;
                if title.is_none() {
                    title = Some(truncate(text.trim(), 80));
                }
            }
        } else {
            // assistant：content 数组里只要有 text 块就算一条消息；同 uuid 只算一次
            // （日志重写/追加异常会重复），token 只累加一次。
            let dup = row
                .get("uuid")
                .and_then(|v| v.as_str())
                .is_some_and(|u| !seen_uuids.insert(u.to_string()));
            let blocks = row
                .get("message")
                .and_then(|m| m.get("content"))
                .and_then(|c| c.as_array());
            let has_text = blocks.is_some_and(|blocks| {
                blocks
                    .iter()
                    .any(|b| b.get("type").and_then(|t| t.as_str()) == Some("text"))
            });
            if has_text {
                message_count += 1;
            }
            if !dup && let Some(usage) = row.get("message").and_then(|m| m.get("usage")) {
                let field = |k: &str| usage.get(k).and_then(|v| v.as_u64()).unwrap_or(0);
                total_tokens += field("input_tokens")
                    + field("output_tokens")
                    + field("cache_creation_input_tokens")
                    + field("cache_read_input_tokens");
            }
        }
    }

    // Claude ACP omits local-command-only transcripts during session/load. Do
    // not advertise those files as resumable conversations in the first place.
    let first_prompt = title?;
    // 跟 Claude 状态栏的 `session_name` 一样：起的名 > 生成的标题，都没有才用首条消息。
    let title = renamed
        .or(generated)
        .map(|title| truncate(&title, 80))
        .unwrap_or(first_prompt);
    Some(SessionSummary {
        title: title.clone(),
        agent_title: title,
        custom_title: None,
        path: path.to_string_lossy().into_owned(),
        resume_id: session_id,
        started_at,
        last_active_at,
        message_count,
        total_tokens,
    })
}

/// 读某一份会话 transcript，还原成 Turn 列表供浏览。
/// 跳过子代理（isSidechain）消息 —— 混进主线对话会话读起来很乱，先不做嵌套展示；
/// 也跳过纯 tool_result 的 user 消息（那是工具输出回填，不是真实用户发言，assistant
/// 轮次里的工具名已经能说明调用了什么）。
pub fn load_session_detail(path: &Path) -> Option<SessionDetail> {
    load_session_detail_with(&LocalFs, path)
}

pub fn load_session_detail_with(fs: &dyn FileSystem, path: &Path) -> Option<SessionDetail> {
    let text = fs.read_to_string(path).ok()?;
    let mut turns = Vec::new();
    let mut model = None;

    for line in text.lines() {
        let line = line.trim();
        if line.is_empty() {
            continue;
        }
        let Ok(row) = serde_json::from_str::<Value>(line) else {
            continue;
        };
        if row.get("isMeta").and_then(Value::as_bool) == Some(true) {
            continue;
        }
        if row.get("isSidechain").and_then(|v| v.as_bool()) == Some(true) {
            continue;
        }
        let Some(kind) = row.get("type").and_then(|v| v.as_str()) else {
            continue;
        };
        if kind != "user" && kind != "assistant" {
            continue;
        }
        let timestamp = row
            .get("timestamp")
            .and_then(|v| v.as_str())
            .and_then(|s| DateTime::parse_from_rfc3339(s).ok())
            .map(|t| t.with_timezone(&Utc));
        let content = row.get("message").and_then(|m| m.get("content"));

        if kind == "user" {
            let Some(text) = content.and_then(claude_user_text) else {
                continue;
            };
            turns.push(Turn::message(true, timestamp, text));
        } else {
            if model.is_none() {
                model = row
                    .get("message")
                    .and_then(|m| m.get("model"))
                    .and_then(|v| v.as_str())
                    .map(str::to_string);
            }
            let blocks = content.and_then(|c| c.as_array());
            let Some(blocks) = blocks else { continue };
            let text = blocks
                .iter()
                .filter(|b| b.get("type").and_then(|t| t.as_str()) == Some("text"))
                .filter_map(|b| b.get("text").and_then(|t| t.as_str()))
                .collect::<Vec<_>>()
                .join("\n");
            let tool_blocks = blocks
                .iter()
                .filter(|b| b.get("type").and_then(|t| t.as_str()) == Some("tool_use"));
            let mut tools = Vec::new();
            let mut tool_paths = Vec::new();
            for block in tool_blocks {
                if let Some(name) = block.get("name").and_then(|n| n.as_str()) {
                    tools.push(name.to_string());
                }
                if let Some(input) = block.get("input") {
                    push_unique_paths(&mut tool_paths, tool_path_args(input));
                }
            }
            if text.trim().is_empty() && tools.is_empty() {
                continue;
            }
            turns.push(Turn {
                is_user: false,
                timestamp,
                text,
                tools,
                tool_paths,
            });
        }
    }

    Some(SessionDetail { turns, model })
}

fn truncate(s: &str, max_chars: usize) -> String {
    if s.chars().count() <= max_chars {
        return s.to_string();
    }
    let mut out: String = s.chars().take(max_chars).collect();
    out.push('…');
    out
}

pub fn truncate_title(title: &str) -> String {
    truncate(title, 80)
}

// ===================== Codex =====================
//
// `~/.codex/sessions/<年>/<月>/<日>/rollout-*.jsonl`：不像 Claude 按项目分目录，
// 只能按日期分区遍历、逐份看第一行 session_meta 里的 cwd 是否匹配——文件多的话
// 比 Claude 那版慢，调用方本来就放后台线程跑，可以接受。

fn codex_sessions_root(override_dir: Option<&str>) -> PathBuf {
    codex_home(override_dir).join("sessions")
}

/// `CODEX_HOME` 设了就整段替换默认的 `~/.codex`（同 claude_paths.rs 的
/// `CLAUDE_CONFIG_DIR` 处理，走同一份 `crate::login_env` 探测）。
/// `override_dir` 优先于全局探测——多 workspace profile 的显式指定。
fn codex_home(override_dir: Option<&str>) -> PathBuf {
    if let Some(dir) = override_dir {
        return PathBuf::from(dir);
    }
    if let Some(dir) = crate::login_env::codex_home() {
        return PathBuf::from(dir);
    }
    dirs::home_dir()
        .unwrap_or_else(std::env::temp_dir)
        .join(".codex")
}

/// Codex 给这段对话的名字，读它自己的状态库 `state_<N>.sqlite` 的 `threads` 表。
///
/// Codex 在首条消息后自动生成名字，`/rename` 也写这里：新的对话写 `name`，老的（legacy
/// history mode）写 `title`。`title` 没起名时就是首条消息原文，可能很长、带换行，按首条
/// prompt 兜底的规则（`session_title::prompt_title`）截成一行，跟没读到时的兜底一致。
/// 同 cmux 的 `CodexNativeTitleStore`（它只读 `title`）。
///
/// 在 hook 里同步调用，只读打开，碰到锁最多等 250ms 就放弃，下一次 hook 再问。
/// 库版本号会变，取编号最大的那个；库、表、列对不上都是 `None`。
#[cfg(not(any(target_os = "ios", target_os = "android")))]
pub fn codex_thread_title(override_dir: Option<&str>, thread_id: &str) -> Option<String> {
    let thread_id = thread_id.trim();
    if thread_id.is_empty() {
        return None;
    }
    let path = codex_state_db(&codex_home(override_dir))?;
    let conn = rusqlite::Connection::open_with_flags(
        path,
        rusqlite::OpenFlags::SQLITE_OPEN_READ_ONLY | rusqlite::OpenFlags::SQLITE_OPEN_NO_MUTEX,
    )
    .ok()?;
    conn.busy_timeout(std::time::Duration::from_millis(250)).ok()?;
    let (name, title): (Option<String>, Option<String>) = conn
        .query_row(
            "select name, title from threads where id = ?1 and archived = 0",
            [thread_id],
            |row| Ok((row.get(0)?, row.get(1)?)),
        )
        .ok()?;
    let name = name.map(|name| name.trim().to_string());
    name.filter(|name| !name.is_empty())
        .or_else(|| crate::session_title::prompt_title(title.as_deref()?))
}

/// 移动端不编译原生 SQLite。
#[cfg(any(target_os = "ios", target_os = "android"))]
pub fn codex_thread_title(_override_dir: Option<&str>, _thread_id: &str) -> Option<String> {
    None
}

/// `state_<N>.sqlite` 里编号最大的那个。
#[cfg(not(any(target_os = "ios", target_os = "android")))]
fn codex_state_db(codex_home: &Path) -> Option<PathBuf> {
    std::fs::read_dir(codex_home)
        .ok()?
        .flatten()
        .filter_map(|entry| {
            let name = entry.file_name();
            let version: u32 = name
                .to_str()?
                .strip_prefix("state_")?
                .strip_suffix(".sqlite")?
                .parse()
                .ok()?;
            Some((version, entry.path()))
        })
        .max_by_key(|(version, _)| *version)
        .map(|(_, path)| path)
}

pub fn list_codex_sessions(cwd: &str, override_dir: Option<&str>) -> Vec<SessionSummary> {
    list_codex_sessions_with(&LocalFs, cwd, override_dir)
}

pub fn list_codex_sessions_with(
    fs: &dyn FileSystem,
    cwd: &str,
    override_dir: Option<&str>,
) -> Vec<SessionSummary> {
    let root = codex_sessions_root(override_dir);
    let mut out = Vec::new();
    for year in read_dir_ok(fs, &root) {
        for month in read_dir_ok(fs, &year) {
            for day in read_dir_ok(fs, &month) {
                for path in read_dir_ok(fs, &day) {
                    if path.extension().and_then(|e| e.to_str()) != Some("jsonl") {
                        continue;
                    }
                    if let Some(s) = summarize_codex_session_with(fs, &path, cwd) {
                        out.push(s);
                    }
                }
            }
        }
    }
    out.sort_by_key(|item| std::cmp::Reverse(item.last_active_at));
    out
}

fn read_dir_ok(fs: &dyn FileSystem, dir: &Path) -> Vec<PathBuf> {
    fs.read_dir(dir)
        .map(|entries| entries.into_iter().map(|e| e.path).collect())
        .unwrap_or_default()
}

/// Codex 原生存档里的 user 消息还包括 CLI 注入的环境和 AGENTS.md 指令封装。
/// 它们不在 session/load 的用户回放里，不能计入可续接的对话轮次或跨 provider 交接。
/// 实测这个弱信号会漏（比如 IDE 插件注入的 `# Context from my IDE setup:` 是
/// `#` 开头，不是 `<`）——协议没有专门的「这条是合成的」标记，只能靠外观猜，
/// 猜不准的会在真人对话里多出几条奇怪的「用户消息」，暂时接受。
fn is_synthetic_codex_text(text: &str) -> bool {
    let t = crate::provider_switch::without_handoff(text).trim_start();
    t.starts_with('<')
        || t.starts_with("# Context from")
        || (t.starts_with("# AGENTS.md instructions") && t.contains("<INSTRUCTIONS>"))
}

fn summarize_codex_session_with(
    fs: &dyn FileSystem,
    path: &Path,
    want_cwd: &str,
) -> Option<SessionSummary> {
    let text = fs.read_to_string(path).ok()?;
    let mut lines = text.lines();
    let first = lines.next()?.trim();
    let meta: Value = serde_json::from_str(first).ok()?;
    if meta.get("type").and_then(|v| v.as_str()) != Some("session_meta") {
        return None;
    }
    let payload = meta.get("payload")?;
    let Some(session_cwd) = payload.get("cwd").and_then(|v| v.as_str()) else {
        return None;
    };
    if !same_cwd(session_cwd, want_cwd) {
        return None; // 先过滤 cwd，不匹配就不用往下解析整份文件
    }
    let session_id = payload
        .get("id")
        .and_then(|v| v.as_str())
        .unwrap_or("unknown")
        .to_string();

    let mut title: Option<String> = None;
    let started_at = meta
        .get("timestamp")
        .and_then(|v| v.as_str())
        .and_then(parse_rfc3339);
    let mut last_active_at = started_at;
    let mut message_count = 0usize;

    for line in lines {
        let line = line.trim();
        if line.is_empty() {
            continue;
        }
        let Ok(row) = serde_json::from_str::<Value>(line) else {
            continue;
        };
        if let Some(ts) = row
            .get("timestamp")
            .and_then(|v| v.as_str())
            .and_then(parse_rfc3339)
        {
            last_active_at = Some(last_active_at.map_or(ts, |l: DateTime<Utc>| l.max(ts)));
        }
        if row.get("type").and_then(|v| v.as_str()) != Some("response_item") {
            continue;
        }
        let Some(item) = row.get("payload") else {
            continue;
        };
        match item.get("type").and_then(|v| v.as_str()) {
            Some("message") => {
                let Some(msg_text) = codex_message_text(item) else {
                    continue;
                };
                // role 不只有 user/assistant——实测还见过 system/developer 这类指令性
                // 角色（比如 `<permissions instructions>` 说明块）。只认 user/assistant，
                // 别的一律跳过：归到 assistant 会显示成「AI 说了这段系统指令」，误导人。
                let is_user = match item.get("role").and_then(|v| v.as_str()) {
                    Some("user") => true,
                    Some("assistant") => false,
                    _ => continue,
                };
                // 合成的 <environment_context> 用户消息不计入消息数——跟
                // load_codex_session_detail 里跳过它是同一条口径，不然列表页显示的
                // 数字会比点开详情页实际看到的轮次还多，对不上。
                if is_user && is_synthetic_codex_text(&msg_text) {
                    continue;
                }
                message_count += 1;
                if is_user && title.is_none() {
                    title = Some(truncate(msg_text.trim(), 80));
                }
            }
            Some("function_call") => {}
            _ => {}
        }
    }

    let title = title.unwrap_or_else(|| session_id.clone());
    Some(SessionSummary {
        path: path.to_string_lossy().into_owned(),
        title: title.clone(),
        agent_title: title,
        custom_title: None,
        resume_id: session_id,
        started_at,
        last_active_at,
        message_count,
        // Codex 的 event_msg.token_count 是「速率限制用量占比」，不是这一份会话的
        // token 总数，跟 Claude 那份口径对不上，宁可不接也不接一个会误导人的数字。
        total_tokens: 0,
    })
}

fn codex_message_text(payload: &Value) -> Option<String> {
    let blocks = payload.get("content")?.as_array()?;
    let text = blocks
        .iter()
        .filter_map(|b| b.get("text").and_then(|t| t.as_str()))
        .collect::<Vec<_>>()
        .join("\n");
    (!text.trim().is_empty()).then_some(text)
}

pub fn load_codex_session_detail(path: &Path) -> Option<SessionDetail> {
    load_codex_session_detail_with(&LocalFs, path)
}

pub fn load_codex_session_detail_with(fs: &dyn FileSystem, path: &Path) -> Option<SessionDetail> {
    let text = fs.read_to_string(path).ok()?;
    let mut turns: Vec<Turn> = Vec::new();
    let mut model = None;

    for line in text.lines() {
        let line = line.trim();
        if line.is_empty() {
            continue;
        }
        let Ok(row) = serde_json::from_str::<Value>(line) else {
            continue;
        };
        // 模型不在 `session_meta` 里，在每轮的 `turn_context`（实测 rollout：
        // session_meta 只有 cwd/git/cli_version 那些，model 每轮重复写一次）。
        if row.get("type").and_then(|v| v.as_str()) == Some("turn_context") && model.is_none() {
            model = row
                .get("payload")
                .and_then(|p| p.get("model"))
                .and_then(|v| v.as_str())
                .map(str::to_string);
        }
        if row.get("type").and_then(|v| v.as_str()) != Some("response_item") {
            continue;
        }
        let timestamp = row
            .get("timestamp")
            .and_then(|v| v.as_str())
            .and_then(parse_rfc3339);
        let Some(item) = row.get("payload") else {
            continue;
        };
        match item.get("type").and_then(|v| v.as_str()) {
            Some("message") => {
                let Some(msg_text) = codex_message_text(item) else {
                    continue;
                };
                let is_user = match item.get("role").and_then(|v| v.as_str()) {
                    Some("user") => true,
                    Some("assistant") => false,
                    _ => continue, // system/developer 等指令角色，不是真实对话轮次
                };
                if is_user && is_synthetic_codex_text(&msg_text) {
                    continue; // CLI 自己注入的 <environment_context>，不是真人发言
                }
                turns.push(Turn::message(is_user, timestamp, msg_text));
            }
            Some("function_call") => {
                let Some(name) = item.get("name").and_then(|v| v.as_str()) else {
                    continue;
                };
                // 工具调用挂到「上一条 assistant 轮次」上——Codex 的日志比 Claude 更碎，
                // 一次 assistant 发言常拆成「先一条 message 说要干嘛，再几条 function_call」，
                // 没有上一条 assistant 轮次就单独开一条只带工具名、没有正文的轮次。
                // 文件路径这里取不到：Codex 的工具是 `exec_command`，入参只有一条
                // shell 命令字符串（实测 arg keys 是 cmd/workdir/max_output_tokens），
                // 没有结构化的文件参数可读，`tool_paths` 一律留空。
                match turns.last_mut() {
                    Some(t) if !t.is_user => t.tools.push(name.to_string()),
                    _ => turns.push(Turn {
                        is_user: false,
                        timestamp,
                        text: String::new(),
                        tools: vec![name.to_string()],
                        tool_paths: Vec::new(),
                    }),
                }
            }
            _ => {}
        }
    }

    Some(SessionDetail { turns, model })
}

// ===================== Grok =====================
//
// `~/.grok/sessions/<url编码cwd>/<session_id>/`：`summary.json` 已经现成给了标题/
// 时间/消息数（不用像 Claude/Codex 那样扫整份 transcript 才能拿到概览，列表这块
// 效率很高），`chat_history.jsonl` 才是完整对话内容。

fn grok_sessions_root(override_dir: Option<&str>) -> PathBuf {
    grok_home(override_dir).join("sessions")
}

/// `GROK_HOME` 设了就整段替换默认的 `~/.grok`。`override_dir` 同上，优先级最高。
fn grok_home(override_dir: Option<&str>) -> PathBuf {
    if let Some(dir) = override_dir {
        return PathBuf::from(dir);
    }
    if let Some(dir) = crate::login_env::grok_home() {
        return PathBuf::from(dir);
    }
    dirs::home_dir()
        .unwrap_or_else(std::env::temp_dir)
        .join(".grok")
}

pub fn list_grok_sessions(cwd: &str, override_dir: Option<&str>) -> Vec<SessionSummary> {
    list_grok_sessions_with(&LocalFs, cwd, override_dir)
}

pub fn list_grok_sessions_with(
    fs: &dyn FileSystem,
    cwd: &str,
    override_dir: Option<&str>,
) -> Vec<SessionSummary> {
    let root = grok_sessions_root(override_dir);
    let mut out = Vec::new();
    for project_dir in read_dir_ok(fs, &root) {
        if !fs.is_dir(&project_dir) {
            continue; // 跳过同级的 session_search.sqlite
        }
        for session_dir in read_dir_ok(fs, &project_dir) {
            if let Some(s) = summarize_grok_session_with(fs, &session_dir, cwd) {
                out.push(s);
            }
        }
    }
    out.sort_by_key(|item| std::cmp::Reverse(item.last_active_at));
    out
}

fn summarize_grok_session_with(
    fs: &dyn FileSystem,
    session_dir: &Path,
    want_cwd: &str,
) -> Option<SessionSummary> {
    let summary_path = session_dir.join("summary.json");
    let text = fs.read_to_string(&summary_path).ok()?;
    let summary: Value = serde_json::from_str(&text).ok()?;
    let Some(session_cwd) = summary
        .get("info")
        .and_then(|i| i.get("cwd"))
        .and_then(|v| v.as_str())
    else {
        return None;
    };
    if !same_cwd(session_cwd, want_cwd) {
        return None;
    }
    let session_id = session_dir
        .file_name()
        .and_then(|s| s.to_str())
        .unwrap_or("unknown")
        .to_string();
    let title = summary
        .get("session_summary")
        .and_then(|v| v.as_str())
        .filter(|s| !s.trim().is_empty())
        .map(|s| truncate(s.trim(), 80))
        .unwrap_or_else(|| session_id.clone());
    Some(SessionSummary {
        path: session_dir.to_string_lossy().into_owned(),
        title: title.clone(),
        agent_title: title,
        custom_title: None,
        resume_id: session_id,
        started_at: summary
            .get("created_at")
            .and_then(|v| v.as_str())
            .and_then(parse_rfc3339),
        last_active_at: summary
            .get("updated_at")
            .and_then(|v| v.as_str())
            .and_then(parse_rfc3339),
        message_count: summary
            .get("num_chat_messages")
            .and_then(|v| v.as_u64())
            .unwrap_or(0) as usize,
        // summary.json 没有 token 统计字段（实测），跟 Codex 一样宁可留空。
        total_tokens: 0,
    })
}

/// Grok 把 IDE 环境信息 / 项目说明这类系统注入内容也存成 `type:"user"`。多数带
/// `synthetic_reason` 字段（如 `"compaction_meta"`/`"project_instructions"`）能直接
/// 识别；但实测第一轮的 `<user_info>…</user_info>` 环境块不带这个字段（大概是
/// CLI 认为它是「第一轮正常内容的一部分」而不是「事后注入」），得再兜底一层：
/// 剥掉 `<user_query>` 包装后文本仍然是尖括号开头，说明这不是真实问题、是别的
/// 原始上下文块，同样当合成消息跳过。
fn is_synthetic_grok_row(row: &Value, extracted_text: &str) -> bool {
    row.get("synthetic_reason").is_some() || extracted_text.trim_start().starts_with('<')
}

fn grok_text_blocks(content: &Value) -> String {
    content
        .as_array()
        .map(|blocks| {
            blocks
                .iter()
                .filter_map(|b| b.get("text").and_then(|t| t.as_str()))
                .collect::<Vec<_>>()
                .join("\n")
        })
        .unwrap_or_default()
}

/// 真人问题外面常包一层 `<user_query>…</user_query>`（CLI 自己加的），原样显示会
/// 让消息气泡里露出 XML 标签，剥掉更贴近「这就是用户打的字」。
fn strip_user_query_wrapper(text: &str) -> &str {
    let t = text.trim();
    let Some(rest) = t.strip_prefix("<user_query>") else {
        return text;
    };
    rest.strip_suffix("</user_query>")
        .map(str::trim)
        .unwrap_or(text)
}

pub fn load_grok_session_detail(session_dir: &Path) -> Option<SessionDetail> {
    load_grok_session_detail_with(&LocalFs, session_dir)
}

pub fn load_grok_session_detail_with(
    fs: &dyn FileSystem,
    session_dir: &Path,
) -> Option<SessionDetail> {
    let path = session_dir.join("chat_history.jsonl");
    let text = fs.read_to_string(&path).ok()?;
    let mut turns: Vec<Turn> = Vec::new();

    for line in text.lines() {
        let line = line.trim();
        if line.is_empty() {
            continue;
        }
        let Ok(row) = serde_json::from_str::<Value>(line) else {
            continue;
        };
        match row.get("type").and_then(|v| v.as_str()) {
            Some("user") => {
                let Some(content) = row.get("content") else {
                    continue;
                };
                let raw = grok_text_blocks(content);
                if raw.trim().is_empty() {
                    continue;
                }
                let text = strip_user_query_wrapper(&raw).to_string();
                if is_synthetic_grok_row(&row, &text) {
                    continue;
                }
                turns.push(Turn::message(true, None, text));
            }
            Some("assistant") => {
                let text = row
                    .get("content")
                    .and_then(|v| v.as_str())
                    .unwrap_or_default()
                    .to_string();
                let mut tools: Vec<String> = Vec::new();
                let mut tool_paths: Vec<String> = Vec::new();
                for call in row
                    .get("tool_calls")
                    .and_then(|v| v.as_array())
                    .into_iter()
                    .flatten()
                {
                    if let Some(name) = call.get("name").and_then(|n| n.as_str()) {
                        tools.push(name.to_string());
                    }
                    // Grok 的 arguments 是 JSON **字符串**（实测
                    // `{"target_directory":"."}`），不是对象，得再解一层。
                    if let Some(args) = call
                        .get("arguments")
                        .and_then(|v| v.as_str())
                        .and_then(|s| serde_json::from_str::<Value>(s).ok())
                    {
                        push_unique_paths(&mut tool_paths, tool_path_args(&args));
                    }
                }
                if text.trim().is_empty() && tools.is_empty() {
                    continue;
                }
                // Grok 的 chat_history.jsonl 逐行不带时间戳（跟 Claude/Codex 不同），
                // 只有整份会话的 created_at/updated_at（见 summary.json），没有更细的
                // 逐轮时间可用，就都留 None，UI 本来就把 None 当「不显示时间」处理。
                turns.push(Turn {
                    is_user: false,
                    timestamp: None,
                    text,
                    tools,
                    tool_paths,
                });
            }
            _ => {} // reasoning / system / tool_result：跳过，同 Claude 对 tool_result 的处理
        }
    }

    // 模型不在 chat_history.jsonl 里，在同目录的 summary.json（`current_model_id`）。
    let model = fs
        .read_to_string(&session_dir.join("summary.json"))
        .ok()
        .and_then(|text| serde_json::from_str::<Value>(&text).ok())
        .and_then(|summary| {
            summary
                .get("current_model_id")
                .and_then(|v| v.as_str())
                .map(str::to_string)
        });

    Some(SessionDetail { turns, model })
}

// ===================== Copilot =====================
//
// `~/.copilot/session-state/<session_id>/`：`workspace.yaml`（10 来行的扁平
// `key: value`，没有嵌套/列表，手写小解析器就够，不为这一个文件引入 yaml 依赖）
// 给 cwd/标题/时间，`events.jsonl` 才是完整对话内容。

fn copilot_sessions_root(override_dir: Option<&str>) -> PathBuf {
    copilot_home(override_dir).join("session-state")
}

/// `COPILOT_HOME` 优先（官方推荐用法，整段替换默认 `~/.copilot`），没设再看
/// `XDG_CONFIG_HOME`（这种情况下基准目录是 `$XDG_CONFIG_HOME/copilot`），
/// 都没设才落到默认位置。`override_dir`（多 workspace profile）优先级最高，
/// 直接就是完整的 Copilot 数据目录（不用再拼 `/copilot` 子目录）。
fn copilot_home(override_dir: Option<&str>) -> PathBuf {
    if let Some(dir) = override_dir {
        return PathBuf::from(dir);
    }
    if let Some(dir) = crate::login_env::copilot_home() {
        return PathBuf::from(dir);
    }
    if let Some(xdg) = crate::login_env::xdg_config_home() {
        return PathBuf::from(xdg).join("copilot");
    }
    dirs::home_dir()
        .unwrap_or_else(std::env::temp_dir)
        .join(".copilot")
}

fn unquote_yaml_scalar(value: &str) -> String {
    let trimmed = value.trim();
    if let Some(inner) = trimmed
        .strip_prefix('\'')
        .and_then(|s| s.strip_suffix('\''))
    {
        return inner.replace("''", "'");
    }
    if trimmed.starts_with('"')
        && trimmed.ends_with('"')
        && trimmed.len() >= 2
        && let Ok(unquoted) = serde_json::from_str::<String>(trimmed)
    {
        return unquoted;
    }
    trimmed.to_string()
}

/// 只认得住扁平 `key: value` 这一种形状——Copilot 目前这个文件就是这样（实测），
/// 真出现嵌套/列表会直接读不到对应字段，调用方本来就都用 `Option`/回退处理。
fn parse_flat_yaml(text: &str) -> std::collections::HashMap<String, String> {
    text.lines()
        .filter_map(|line| line.split_once(": "))
        .map(|(k, v)| (k.trim().to_string(), unquote_yaml_scalar(v)))
        .collect()
}

pub fn list_copilot_sessions(cwd: &str, override_dir: Option<&str>) -> Vec<SessionSummary> {
    list_copilot_sessions_with(&LocalFs, cwd, override_dir)
}

pub fn list_copilot_sessions_with(
    fs: &dyn FileSystem,
    cwd: &str,
    override_dir: Option<&str>,
) -> Vec<SessionSummary> {
    let root = copilot_sessions_root(override_dir);
    let mut out = Vec::new();
    for session_dir in read_dir_ok(fs, &root) {
        if let Some(s) = summarize_copilot_session_with(fs, &session_dir, cwd) {
            out.push(s);
        }
    }
    out.sort_by_key(|item| std::cmp::Reverse(item.last_active_at));
    out
}

fn summarize_copilot_session_with(
    fs: &dyn FileSystem,
    session_dir: &Path,
    want_cwd: &str,
) -> Option<SessionSummary> {
    let yaml_text = fs
        .read_to_string(&session_dir.join("workspace.yaml"))
        .ok()?;
    let fields = parse_flat_yaml(&yaml_text);
    if !fields
        .get("cwd")
        .is_some_and(|session_cwd| same_cwd(session_cwd, want_cwd))
    {
        return None;
    }
    let session_id = session_dir
        .file_name()
        .and_then(|s| s.to_str())
        .unwrap_or("unknown")
        .to_string();
    let title = fields
        .get("summary")
        .or_else(|| fields.get("name"))
        .filter(|s| !s.trim().is_empty())
        .map(|s| truncate(s, 80))
        .unwrap_or_else(|| session_id.clone());

    // workspace.yaml 没存消息数，要拿到它就得扫一遍 events.jsonl。
    let mut message_count = 0usize;
    if let Ok(text) = fs.read_to_string(&session_dir.join("events.jsonl")) {
        for line in text.lines() {
            let Ok(row) = serde_json::from_str::<Value>(line.trim()) else {
                continue;
            };
            match row.get("type").and_then(|v| v.as_str()) {
                Some("user.message") | Some("assistant.message") => message_count += 1,
                _ => {}
            }
        }
    }

    Some(SessionSummary {
        path: session_dir.to_string_lossy().into_owned(),
        title: title.clone(),
        agent_title: title,
        custom_title: None,
        resume_id: session_id,
        started_at: fields.get("created_at").and_then(|v| parse_rfc3339(v)),
        last_active_at: fields.get("updated_at").and_then(|v| parse_rfc3339(v)),
        message_count,
        total_tokens: 0, // events.jsonl 没有可靠的整会话 token 汇总字段（实测）
    })
}

pub fn load_copilot_session_detail(session_dir: &Path) -> Option<SessionDetail> {
    load_copilot_session_detail_with(&LocalFs, session_dir)
}

pub fn load_copilot_session_detail_with(
    fs: &dyn FileSystem,
    session_dir: &Path,
) -> Option<SessionDetail> {
    let text = fs.read_to_string(&session_dir.join("events.jsonl")).ok()?;
    let mut turns: Vec<Turn> = Vec::new();
    let mut model = None;

    for line in text.lines() {
        let line = line.trim();
        if line.is_empty() {
            continue;
        }
        let Ok(row) = serde_json::from_str::<Value>(line) else {
            continue;
        };
        let Some(data) = row.get("data") else {
            continue;
        };
        match row.get("type").and_then(|v| v.as_str()) {
            Some("user.message") => {
                // `content` 是用户原始打字；`transformedContent` 是 CLI 拼进 IDE 选区
                // 之类上下文之后的版本，混进去展示会很乱，只取干净的那份。
                let Some(text) = data.get("content").and_then(|v| v.as_str()) else {
                    continue;
                };
                if text.trim().is_empty() {
                    continue;
                }
                turns.push(Turn::message(true, None, text.to_string()));
            }
            Some("assistant.message") => {
                // 同一份会话里模型可能换过（实测有 claude-sonnet-5 / claude-opus-5 /
                // gpt-5.6-terra 混着的），交接头部要交代的是「最后在用哪个」，所以
                // 每条都覆盖，取最后一次。
                if let Some(m) = data.get("model").and_then(|v| v.as_str()) {
                    model = Some(m.to_string());
                }
                let text = data
                    .get("content")
                    .and_then(|v| v.as_str())
                    .unwrap_or_default()
                    .to_string();
                let mut tools: Vec<String> = Vec::new();
                let mut tool_paths: Vec<String> = Vec::new();
                for req in data
                    .get("toolRequests")
                    .and_then(|v| v.as_array())
                    .into_iter()
                    .flatten()
                {
                    if let Some(name) = req.get("name").and_then(|n| n.as_str()) {
                        tools.push(name.to_string());
                    }
                    // Copilot 的 arguments 已经是对象（不像 Grok 是 JSON 字符串）。
                    if let Some(args) = req.get("arguments") {
                        push_unique_paths(&mut tool_paths, tool_path_args(args));
                    }
                }
                if text.trim().is_empty() && tools.is_empty() {
                    continue;
                }
                turns.push(Turn {
                    is_user: false,
                    timestamp: None,
                    text,
                    tools,
                    tool_paths,
                });
            }
            _ => {} // tool.execution_*/hook.*/session.*/system.*：跳过，工具名已从 toolRequests 拿到
        }
    }

    Some(SessionDetail { turns, model })
}

/// Cursor CLI 本地历史尚未接入；先返回空列表，ACP 续接仍走协议自身的
/// `session/load`。
pub fn list_cursor_sessions(_cwd: &str, _override_dir: Option<&str>) -> Vec<SessionSummary> {
    Vec::new()
}

/// Cursor CLI 本地历史尚未接入；避免猜错文件格式。
pub fn load_cursor_session_detail(_session_dir: &Path) -> Option<SessionDetail> {
    None
}

/// OpenCode 本地历史尚未接入；先返回空列表，ACP 续接仍走协议自身的
/// `session/load`。
pub fn list_opencode_sessions(_cwd: &str, _override_dir: Option<&str>) -> Vec<SessionSummary> {
    Vec::new()
}

/// OpenCode 本地历史尚未接入；避免猜错文件格式。
pub fn load_opencode_session_detail(_session_dir: &Path) -> Option<SessionDetail> {
    None
}

/// Kiro CLI 本地历史尚未接入；先返回空列表，ACP 续接仍走协议自身的
/// `session/load`。官方文档写会话在 `~/.kiro/sessions/cli/`，格式确认后再接。
pub fn list_kiro_sessions(_cwd: &str, _override_dir: Option<&str>) -> Vec<SessionSummary> {
    Vec::new()
}

/// Kiro CLI 本地历史尚未接入；避免猜错文件格式。
pub fn load_kiro_session_detail(_session_dir: &Path) -> Option<SessionDetail> {
    None
}

// ===================== Pi =====================
//
// Pi 的会话是带树形 parentId 的 JSONL 文件，默认位于
// `~/.pi/agent/sessions/--<cwd>--/*.jsonl`。这里按文件头里的 cwd 过滤，而不是
// 依赖目录名编码；这样也能读 `sessionDir` 自定义位置和未来改变编码规则的存档。

fn pi_agent_dir(override_dir: Option<&str>) -> PathBuf {
    if let Some(dir) = override_dir.filter(|dir| !dir.trim().is_empty()) {
        return PathBuf::from(crate::workspace_override::expand_tilde(dir));
    }
    std::env::var("PI_CODING_AGENT_DIR")
        .ok()
        .filter(|dir| !dir.trim().is_empty())
        .map(|dir| PathBuf::from(crate::workspace_override::expand_tilde(&dir)))
        .unwrap_or_else(|| {
            dirs::home_dir()
                .unwrap_or_else(std::env::temp_dir)
                .join(".pi")
                .join("agent")
        })
}

fn pi_resolve_configured_path(base: &Path, raw: &str) -> PathBuf {
    let path = PathBuf::from(crate::workspace_override::expand_tilde(raw.trim()));
    if path.is_absolute() {
        path
    } else {
        base.join(path)
    }
}

fn pi_sessions_dir(fs: &dyn FileSystem, override_dir: Option<&str>) -> PathBuf {
    pi_sessions_dir_for(fs, override_dir, None)
}

/// `agent_dir` / `session_dir` 是这次启动显式给出的目录（`PI_CODING_AGENT_DIR`、
/// `PI_CODING_AGENT_SESSION_DIR`）。调用方给了 agent 目录时不再读进程环境里的
/// session 目录，避免测试或另一份配置漏进这次定位。两边都空才退回进程环境和
/// `settings.json`。`~` 在这里展开。
pub(crate) fn pi_sessions_dir_for(
    fs: &dyn FileSystem,
    agent_dir: Option<&str>,
    session_dir: Option<&str>,
) -> PathBuf {
    let agent_dir_path = pi_agent_dir(agent_dir);
    if let Some(session_dir) = session_dir.filter(|dir| !dir.trim().is_empty()) {
        return pi_resolve_configured_path(&agent_dir_path, session_dir);
    }
    // The environment override is intentionally ignored only for injected test/profile
    // roots. A profile-specific root is already the strongest caller-provided setting.
    if agent_dir.is_none()
        && let Ok(session_dir) = std::env::var("PI_CODING_AGENT_SESSION_DIR")
        && !session_dir.trim().is_empty()
    {
        return pi_resolve_configured_path(&agent_dir_path, &session_dir);
    }
    let agent_dir = agent_dir_path;
    let settings_path = agent_dir.join("settings.json");
    let configured = fs
        .read_to_string(&settings_path)
        .ok()
        .and_then(|raw| serde_json::from_str::<Value>(&raw).ok())
        .and_then(|settings| {
            settings
                .get("sessionDir")
                .and_then(Value::as_str)
                .filter(|dir| !dir.trim().is_empty())
                .map(|dir| pi_resolve_configured_path(&agent_dir, dir))
        });
    configured.unwrap_or_else(|| agent_dir.join("sessions"))
}

fn walk_pi_session_files(fs: &dyn FileSystem, dir: &Path, depth: usize, files: &mut Vec<PathBuf>) {
    // A malformed symlink tree must not turn a history refresh into unbounded recursion.
    if depth > 64 {
        return;
    }
    for entry in fs.read_dir(dir).unwrap_or_default() {
        let is_symlink = fs
            .symlink_metadata(&entry.path)
            .is_some_and(|meta| meta.is_symlink);
        if is_symlink {
            continue;
        }
        if entry.is_dir {
            walk_pi_session_files(fs, &entry.path, depth + 1, files);
        } else if entry.path.extension().and_then(|ext| ext.to_str()) == Some("jsonl") {
            files.push(entry.path);
        }
    }
}

fn pi_timestamp(value: Option<&Value>) -> Option<DateTime<Utc>> {
    match value {
        Some(Value::String(value)) => parse_rfc3339(value),
        Some(Value::Number(value)) => value
            .as_i64()
            .and_then(DateTime::from_timestamp_millis)
            .or_else(|| {
                value
                    .as_u64()
                    .and_then(|ms| i64::try_from(ms).ok())
                    .and_then(DateTime::from_timestamp_millis)
            }),
        _ => None,
    }
}

fn pi_entry_timestamp(entry: &Value) -> Option<DateTime<Utc>> {
    pi_timestamp(entry.get("timestamp")).or_else(|| {
        entry
            .get("message")
            .and_then(|message| pi_timestamp(message.get("timestamp")))
    })
}

fn pi_session_header(text: &str) -> Option<(String, String, Option<DateTime<Utc>>)> {
    let header = serde_json::from_str::<Value>(text.lines().next()?.trim()).ok()?;
    if header.get("type").and_then(Value::as_str) != Some("session") {
        return None;
    }
    let id = header.get("id").and_then(Value::as_str)?.trim();
    let cwd = header.get("cwd").and_then(Value::as_str)?.trim();
    if id.is_empty() || cwd.is_empty() {
        return None;
    }
    Some((
        id.to_string(),
        cwd.to_string(),
        pi_timestamp(header.get("timestamp")),
    ))
}

fn pi_content_text(content: Option<&Value>) -> String {
    match content {
        Some(Value::String(text)) => text.to_string(),
        Some(Value::Array(blocks)) => blocks
            .iter()
            .filter(|block| block.get("type").and_then(Value::as_str) == Some("text"))
            .filter_map(|block| block.get("text").and_then(Value::as_str))
            .collect::<Vec<_>>()
            .join("\n"),
        _ => String::new(),
    }
}

fn pi_tool_call_parts(block: &Value) -> Option<(String, Value)> {
    let name = block
        .get("name")
        .or_else(|| block.get("toolName"))
        .and_then(Value::as_str)
        .filter(|name| !name.trim().is_empty())?
        .to_string();
    let args = block
        .get("arguments")
        .or_else(|| block.get("input"))
        .cloned()
        .unwrap_or(Value::Null);
    let args = if let Value::String(raw) = args {
        serde_json::from_str(&raw).unwrap_or(Value::Null)
    } else {
        args
    };
    Some((name, args))
}

fn pi_assistant_parts(message: &Value) -> (String, Vec<String>, Vec<String>) {
    let mut text = String::new();
    let mut tools = Vec::new();
    let mut paths = Vec::new();
    let Some(blocks) = message.get("content").and_then(Value::as_array) else {
        return (pi_content_text(message.get("content")), tools, paths);
    };
    for block in blocks {
        match block.get("type").and_then(Value::as_str) {
            Some("text") => {
                if let Some(value) = block.get("text").and_then(Value::as_str) {
                    if !text.is_empty() {
                        text.push('\n');
                    }
                    text.push_str(value);
                }
            }
            Some("toolCall") | Some("tool_call") => {
                if let Some((name, args)) = pi_tool_call_parts(block) {
                    tools.push(name);
                    push_unique_paths(&mut paths, tool_path_args(&args));
                }
            }
            _ => {}
        }
    }
    (text, tools, paths)
}

fn pi_usage_total(usage: &Value) -> u64 {
    let fields = ["input", "output", "cacheRead", "cacheWrite"];
    let mut total = 0u64;
    let mut found = false;
    for field in fields {
        if let Some(value) = usage.get(field).and_then(Value::as_u64) {
            found = true;
            total = total.saturating_add(value);
        }
    }
    if found {
        total
    } else {
        usage
            .get("totalTokens")
            .and_then(Value::as_u64)
            .unwrap_or(0)
    }
}

fn pi_model_from_change(entry: &Value) -> Option<String> {
    let model = entry.get("modelId").and_then(Value::as_str)?.trim();
    if model.is_empty() {
        return None;
    }
    let provider = entry
        .get("provider")
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|provider| !provider.is_empty());
    Some(match provider {
        Some(provider) => format!("{provider}/{model}"),
        None => model.to_string(),
    })
}

/// 文件头之后的全部 entry（文件顺序）和文件头 `version`（缺省按 v1）。
/// 跟 Pi 一样跳过解析失败的行和多余的 `session` 头。
pub(crate) fn pi_session_entries(text: &str) -> (u64, Vec<Value>) {
    let mut lines = text.lines();
    let version = lines
        .next()
        .and_then(|line| serde_json::from_str::<Value>(line.trim()).ok())
        .and_then(|header| header.get("version").and_then(Value::as_u64))
        .unwrap_or(1);
    let entries = lines
        .filter_map(|line| serde_json::from_str::<Value>(line.trim()).ok())
        .filter(|entry| entry.get("type").and_then(Value::as_str) != Some("session"))
        .collect();
    (version, entries)
}

/// 按 Pi 自己加载会话的规则取当前活动分支（根 → 叶）。
///
/// Pi 不持久化叶子指针：`SessionManager._buildIndex` 把文件里最后一个 entry 当叶子，
/// `buildSessionPath` 再沿 `parentId` 走回根，父节点找不到就停（见 pi-coding-agent
/// `dist/core/session-manager.js`）。终端里 `/tree` 跳到别的节点后接着追加，旧分支
/// 仍留在文件里，逐行读会把它混进历史和交接。文件最后一条是叶子。`get_entries`
/// 的叶子由响应里的 `leafId` 指定，不在这个函数里走。跟会话文件一样保留整条链上的
/// 原始消息，不按 compaction 裁掉旧消息。
///
/// `version < 2` 的旧格式没有 id/parentId，Pi 迁移时按文件顺序串成一条链，这里同样
/// 线性返回。
pub(crate) fn pi_active_branch(version: u64, entries: &[Value]) -> Vec<&Value> {
    if version < 2 {
        return entries.iter().collect();
    }
    // 重复 id 后写的覆盖先写的，跟 Pi 的 `Map.set` 一致。
    let mut by_id = std::collections::HashMap::with_capacity(entries.len());
    for (index, entry) in entries.iter().enumerate() {
        if let Some(id) = entry.get("id").and_then(Value::as_str) {
            by_id.insert(id, index);
        }
    }
    let mut path = Vec::new();
    let mut visited = HashSet::new();
    let mut cursor = entries.len().checked_sub(1);
    // 损坏文件的 parent 链成环时 Pi 自己会死循环；历史只是预览，截断在环上即可。
    while let Some(index) = cursor.filter(|index| visited.insert(*index)) {
        path.push(&entries[index]);
        cursor = entries[index]
            .get("parentId")
            .and_then(Value::as_str)
            .and_then(|parent| by_id.get(parent).copied());
    }
    path.reverse();
    path
}

/// 一份 Pi 会话文件的活动分支。
pub(crate) struct PiSessionBranch {
    pub entries: Vec<Value>,
}

/// Pi 把 cwd 编进会话目录名：去掉开头的 `/` 或 `\`，其余 `/`、`\`、`:` 换成 `-`，
/// 再包一层 `--`。`/workspace` 得到 `--workspace--`。
pub(crate) fn pi_session_cwd_dir(cwd: &str) -> String {
    let stripped = cwd.trim().trim_start_matches(['/', '\\']);
    let encoded: String = stripped
        .chars()
        .map(|ch| match ch {
            '/' | '\\' | ':' => '-',
            other => other,
        })
        .collect();
    format!("--{encoded}--")
}

fn session_filename_matches(name: &str, session_id: &str) -> bool {
    name == format!("{session_id}.jsonl") || name.ends_with(&format!("_{session_id}.jsonl"))
}

/// 在 cwd 对应的那一个目录里按文件名定位会话，读出活动分支。
/// 不扫别的 cwd 目录，也不读不匹配文件的首行。找不到、读失败、头对不上、
/// 或多于一个文件名匹配，都返回错误，由调用方改问 Pi。只有文件头的空会话是
/// 成功的空转录。
pub(crate) fn read_pi_session_branch(
    agent_dir: Option<&str>,
    session_dir: Option<&str>,
    cwd: Option<&str>,
    session_id: &str,
) -> Result<PiSessionBranch, String> {
    if session_id.is_empty() {
        return Err("the session id is empty".to_string());
    }
    let Some(cwd) = cwd.filter(|cwd| !cwd.trim().is_empty()) else {
        return Err("no working directory, so the Pi session file can't be found".to_string());
    };
    let dir = pi_sessions_dir_for(&LocalFs, agent_dir, session_dir).join(pi_session_cwd_dir(cwd));
    let mut files = Vec::new();
    walk_pi_session_files(&LocalFs, &dir, 0, &mut files);
    let mut matches = files
        .into_iter()
        .filter(|path| {
            path.file_name()
                .and_then(|name| name.to_str())
                .is_some_and(|name| session_filename_matches(name, session_id))
        })
        .collect::<Vec<_>>();
    match matches.len() {
        0 => Err(format!("session {session_id} isn't in {}", dir.display())),
        1 => parse_pi_session_file(&matches.remove(0), session_id),
        _ => Err(format!(
            "session {session_id} matched several files in {}",
            dir.display()
        )),
    }
}

fn parse_pi_session_file(path: &Path, session_id: &str) -> Result<PiSessionBranch, String> {
    let text = std::fs::read_to_string(path)
        .map_err(|error| format!("couldn't read {}: {error}", path.display()))?;
    let header = text
        .lines()
        .next()
        .map(str::trim)
        .filter(|line| !line.is_empty())
        .ok_or_else(|| format!("{} has no session header", path.display()))?;
    let header: Value = serde_json::from_str(header).map_err(|error| {
        format!(
            "couldn't parse the session header of {}: {error}",
            path.display()
        )
    })?;
    if header.get("type").and_then(Value::as_str) != Some("session") {
        return Err(format!(
            "the first line of {} isn't a session header",
            path.display()
        ));
    }
    let id = header
        .get("id")
        .and_then(Value::as_str)
        .map(str::trim)
        .unwrap_or("");
    if id != session_id {
        return Err(format!(
            "the session header id of {} is {id}, not {session_id}",
            path.display()
        ));
    }
    let (version, entries) = pi_session_entries(&text);
    let owned = pi_active_branch(version, &entries)
        .into_iter()
        .cloned()
        .collect();
    Ok(PiSessionBranch { entries: owned })
}

/// 活动分支上最后一次模型。`model_change` 带 provider；消息上的 `model` 可能只有 id。
pub(crate) fn pi_branch_model(entries: &[Value]) -> Option<(String, String)> {
    let mut provider = None;
    let mut model_id = None;
    for entry in entries {
        match entry.get("type").and_then(Value::as_str) {
            Some("model_change") => {
                let Some(id) = entry
                    .get("modelId")
                    .and_then(Value::as_str)
                    .map(str::trim)
                    .filter(|id| !id.is_empty())
                else {
                    continue;
                };
                model_id = Some(id.to_string());
                if let Some(next) = entry
                    .get("provider")
                    .and_then(Value::as_str)
                    .map(str::trim)
                    .filter(|provider| !provider.is_empty())
                {
                    provider = Some(next.to_string());
                }
            }
            Some("message") => {
                let Some(message) = entry.get("message") else {
                    continue;
                };
                let Some(raw) = message
                    .get("model")
                    .and_then(Value::as_str)
                    .map(str::trim)
                    .filter(|model| !model.is_empty())
                else {
                    continue;
                };
                // OpenRouter 的 model id 本身含 `/`。provider 是消息上的独立字段。
                model_id = Some(raw.to_string());
                if let Some(next) = message
                    .get("provider")
                    .and_then(Value::as_str)
                    .map(str::trim)
                    .filter(|provider| !provider.is_empty())
                {
                    provider = Some(next.to_string());
                }
            }
            _ => {}
        }
    }
    Some((provider?, model_id?))
}

pub fn list_pi_sessions(cwd: &str, override_dir: Option<&str>) -> Vec<SessionSummary> {
    list_pi_sessions_with(&LocalFs, cwd, override_dir)
}

pub fn list_pi_sessions_with(
    fs: &dyn FileSystem,
    cwd: &str,
    override_dir: Option<&str>,
) -> Vec<SessionSummary> {
    let mut files = Vec::new();
    walk_pi_session_files(fs, &pi_sessions_dir(fs, override_dir), 0, &mut files);
    files.sort();
    files
        .into_iter()
        .filter_map(|path| summarize_pi_session_with(fs, &path, cwd))
        .collect()
}

fn summarize_pi_session_with(
    fs: &dyn FileSystem,
    path: &Path,
    want_cwd: &str,
) -> Option<SessionSummary> {
    let text = fs.read_to_string(path).ok()?;
    let (resume_id, session_cwd, header_timestamp) = pi_session_header(&text)?;
    if !same_cwd(&session_cwd, want_cwd) {
        return None;
    }

    let (version, entries) = pi_session_entries(&text);
    // 会话名跟 Pi 的 `getSessionName` 一样取全文件最后一个 session_info（空名即清除），
    // 不随分支走；其余统计只算当前活动分支，跟详情里展示的一致。
    let title = entries
        .iter()
        .rev()
        .find(|entry| entry.get("type").and_then(Value::as_str) == Some("session_info"))
        .and_then(|entry| entry.get("name").and_then(Value::as_str))
        .map(str::trim)
        .filter(|name| !name.is_empty())
        .map(str::to_string);
    let mut first_user_title = None;
    let mut started_at = header_timestamp;
    let mut latest_message_at: Option<DateTime<Utc>> = None;
    let mut latest_any_at = header_timestamp;
    let mut message_count = 0usize;
    let mut total_tokens = 0u64;

    for entry in pi_active_branch(version, &entries) {
        let timestamp = pi_entry_timestamp(entry);
        if let Some(timestamp) = timestamp {
            started_at = Some(started_at.map_or(timestamp, |current| current.min(timestamp)));
            latest_any_at = Some(latest_any_at.map_or(timestamp, |current| current.max(timestamp)));
        }
        if entry.get("type").and_then(Value::as_str) != Some("message") {
            continue;
        }
        if let Some(timestamp) = timestamp {
            latest_message_at =
                Some(latest_message_at.map_or(timestamp, |current| current.max(timestamp)));
        }
        let Some(message) = entry.get("message") else {
            continue;
        };
        match message.get("role").and_then(Value::as_str) {
            Some("user") => {
                let text = pi_content_text(message.get("content"));
                if !text.trim().is_empty() {
                    message_count += 1;
                    if first_user_title.is_none() {
                        first_user_title = Some(text);
                    }
                }
            }
            Some("assistant") => {
                let (text, tools, _) = pi_assistant_parts(message);
                if !text.trim().is_empty() || !tools.is_empty() {
                    message_count += 1;
                }
                if let Some(usage) = message.get("usage") {
                    total_tokens = total_tokens.saturating_add(pi_usage_total(usage));
                }
            }
            _ => {}
        }
    }

    let title = title
        .or(first_user_title)
        .map(|title| truncate(title.trim(), 80))
        .unwrap_or_else(|| resume_id.clone());
    Some(SessionSummary {
        path: path.to_string_lossy().into_owned(),
        title: title.clone(),
        agent_title: title,
        custom_title: None,
        resume_id,
        started_at,
        last_active_at: latest_message_at.or(latest_any_at),
        message_count,
        total_tokens,
    })
}

pub fn load_pi_session_detail(path: &Path) -> Option<SessionDetail> {
    load_pi_session_detail_with(&LocalFs, path)
}

pub fn load_pi_session_detail_with(fs: &dyn FileSystem, path: &Path) -> Option<SessionDetail> {
    let text = fs.read_to_string(path).ok()?;
    parse_pi_session_detail(&text)
}

fn parse_pi_session_detail(text: &str) -> Option<SessionDetail> {
    pi_session_header(text)?;
    let mut turns = Vec::new();
    let mut model = None;

    let (version, entries) = pi_session_entries(text);
    for entry in pi_active_branch(version, &entries) {
        match entry.get("type").and_then(Value::as_str) {
            Some("model_change") => {
                if let Some(value) = pi_model_from_change(entry) {
                    model = Some(value);
                }
            }
            Some("message") => {
                let Some(message) = entry.get("message") else {
                    continue;
                };
                let timestamp = pi_entry_timestamp(entry);
                match message.get("role").and_then(Value::as_str) {
                    Some("user") => {
                        let text = pi_content_text(message.get("content"));
                        if !text.trim().is_empty() {
                            turns.push(Turn::message(true, timestamp, text));
                        }
                    }
                    Some("assistant") => {
                        if let Some(value) = message.get("model").and_then(Value::as_str)
                            && !value.trim().is_empty()
                        {
                            model = Some(value.to_string());
                        }
                        let (text, tools, tool_paths) = pi_assistant_parts(message);
                        if text.trim().is_empty() && tools.is_empty() {
                            continue;
                        }
                        turns.push(Turn {
                            is_user: false,
                            timestamp,
                            text,
                            tools,
                            tool_paths,
                        });
                    }
                    _ => {}
                }
            }
            _ => {}
        }
    }

    Some(SessionDetail { turns, model })
}

// ===================== Antigravity =====================

/// Antigravity 的时间戳形如 `2026-09-17 01:34:53.561993+00:00`——用空格分隔日期与
/// 时间，不是 RFC3339 的 `T`，直接喂 `parse_rfc3339` 会全部解析失败、导致列表
/// 排序和「跑了多久」全空。这里只补这一处形状差异，其余交给标准解析。
fn parse_antigravity_time(raw: &str) -> Option<DateTime<Utc>> {
    let raw = raw.trim();
    if raw.is_empty() {
        return None;
    }
    parse_rfc3339(raw).or_else(|| parse_rfc3339(&raw.replacen(' ', "T", 1)))
}

/// 列出 Antigravity 在本机存下的、属于该项目的会话。
///
/// 列表只读总索引库，不去翻每个会话的正文库：正文库单个可以到几十 MB，为了画
/// 一行列表去解析它们会让历史页卡住。代价是 `message_count` 用索引里的步数口径。
pub fn list_antigravity_sessions(cwd: &str, override_dir: Option<&str>) -> Vec<SessionSummary> {
    let mut out: Vec<SessionSummary> =
        crate::antigravity_history::list_conversations(override_dir, cwd)
            .into_iter()
            .map(|row| {
                let last_active_at = row
                    .last_modified
                    .as_deref()
                    .and_then(parse_antigravity_time);
                // 索引里没有「会话开始时间」，只有最后一次用户输入时间。拿它当
                // started_at 是诚实的近似：单轮会话两者相等，多轮会话则会低估
                // 时长，好过凭空捏一个开始时间。
                let started_at = row
                    .last_user_input
                    .as_deref()
                    .and_then(parse_antigravity_time)
                    .filter(|start| last_active_at.is_none_or(|last| *start <= last));
                // title 常常是空的，agy 自己的列表这时显示 preview。
                let raw_title = if row.title.trim().is_empty() {
                    row.preview.trim()
                } else {
                    row.title.trim()
                };
                let agent_title = if raw_title.is_empty() {
                    row.conversation_id.clone()
                } else {
                    truncate(raw_title, 80)
                };
                SessionSummary {
                    path: crate::antigravity_history::conversation_db(
                        override_dir,
                        &row.conversation_id,
                    )
                    .to_string_lossy()
                    .into_owned(),
                    title: agent_title.clone(),
                    agent_title,
                    custom_title: None,
                    resume_id: row.conversation_id,
                    started_at,
                    last_active_at,
                    message_count: row.step_count.max(0) as usize,
                    // agy 的索引不记 token 用量，不编一个数字出来。
                    total_tokens: 0,
                }
            })
            .collect();
    out.sort_by_key(|item| Reverse(item.last_active_at));
    out
}

/// 读一份 Antigravity 会话的正文。`path` 是 `conversations/<id>.db` 本身。
pub fn load_antigravity_session_detail(path: &Path) -> Option<SessionDetail> {
    let turns = crate::antigravity_history::read_turns(path)?;
    Some(SessionDetail {
        turns: turns
            .into_iter()
            .map(|turn| Turn {
                is_user: turn.is_user,
                // 每步的时间戳藏在 protobuf 里且各步形状不一，索引层面拿不到；
                // 与其猜一个，不如不给——展示层对 None 有兜底。
                timestamp: None,
                text: turn.text,
                tools: turn.tools,
                tool_paths: turn.tool_paths,
            })
            .collect(),
        // 模型名是每步生成配置的一部分，不在会话级元数据里，读不到就不写。
        model: None,
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::fs::MemFs;

    fn codex_state(home: &Path, file: &str, rows: &[(&str, Option<&str>, &str, i64)]) {
        let conn = rusqlite::Connection::open(home.join(file)).unwrap();
        conn.execute_batch(
            "create table threads (id text primary key, title text not null default '', \
             name text, archived integer not null default 0);",
        )
        .unwrap();
        for (id, name, title, archived) in rows {
            conn.execute(
                "insert into threads (id, name, title, archived) values (?1, ?2, ?3, ?4)",
                rusqlite::params![id, name, title, archived],
            )
            .unwrap();
        }
    }

    #[test]
    fn codex_thread_title_prefers_the_name_then_the_title_from_the_newest_state_db() {
        let home = tempfile::tempdir().unwrap();
        // 旧版本的库留着也不读。
        codex_state(
            home.path(),
            "state_4.sqlite",
            &[("t1", Some("旧库里的名字"), "", 0)],
        );
        codex_state(
            home.path(),
            "state_5.sqlite",
            &[
                ("t1", Some("修复侧栏标题"), "帮我看下侧栏", 0),
                ("legacy", None, "重构存储层", 0),
                ("unnamed", Some("  "), "第一行\n第二行", 0),
                ("archived", Some("归档了"), "", 1),
                ("empty", None, "", 0),
            ],
        );
        let dir = home.path().to_str();
        assert_eq!(
            codex_thread_title(dir, "t1").as_deref(),
            Some("修复侧栏标题")
        );
        assert_eq!(
            codex_thread_title(dir, "legacy").as_deref(),
            Some("重构存储层")
        );
        // 没起名时 title 是首条消息原文，按首条 prompt 兜底的规则压成一行。
        assert_eq!(
            codex_thread_title(dir, "unnamed").as_deref(),
            Some("第一行 第二行")
        );
        assert_eq!(codex_thread_title(dir, "archived"), None);
        assert_eq!(codex_thread_title(dir, "empty"), None);
        assert_eq!(codex_thread_title(dir, "missing"), None);
        assert_eq!(codex_thread_title(dir, "  "), None);

        let nothing = tempfile::tempdir().unwrap();
        assert_eq!(codex_thread_title(nothing.path().to_str(), "t1"), None);
    }

    fn write(fs: &dyn FileSystem, path: &Path, contents: &str) {
        fs.create_dir_all(path.parent().unwrap()).unwrap();
        fs.write(path, contents).unwrap();
    }

    #[test]
    fn history_providers_cover_every_source_once() {
        let registered = SESSION_HISTORY_PROVIDERS
            .iter()
            .map(|provider| provider.agent)
            .collect::<Vec<_>>();
        assert_eq!(registered, HistorySourceKind::ALL);
    }

    /// ACP 和历史解析是独立能力。没有解析器时不能把另一家的历史冒充成自己的。
    #[test]
    fn acp_agents_without_history_parser_have_no_provider() {
        for kind in [ConversationAgentKind::Custom, ConversationAgentKind::OhMyPi] {
            assert!(
                !has_history(kind.into()),
                "{} 不应冒用历史解析器",
                kind.id()
            );
        }
    }

    /// 每个登记的历史来源都要有解析器，反过来也一样：两张表说的是同一个集合。
    #[test]
    fn every_history_source_has_exactly_one_provider() {
        for source in HistorySourceKind::ALL {
            assert_eq!(
                SESSION_HISTORY_PROVIDERS
                    .iter()
                    .filter(|provider| provider.agent == source)
                    .count(),
                1,
                "{}",
                source.id()
            );
        }
        assert_eq!(
            SESSION_HISTORY_PROVIDERS.len(),
            HistorySourceKind::ALL.len()
        );
    }

    #[test]
    fn all_session_parsers_use_injected_mem_provider() {
        let fs = MemFs::new();
        let cwd = "/workspace/project";

        let claude_path = PathBuf::from("/providers/claude/projects")
            .join(project_dir(cwd))
            .join("claude-id.jsonl");
        write(
            &fs,
            &claude_path,
            concat!(
                "{\"type\":\"user\",\"timestamp\":\"2026-08-17T01:00:00Z\",",
                "\"message\":{\"content\":\"Claude question\"}}\n",
                "{\"type\":\"assistant\",\"timestamp\":\"2026-08-17T01:01:00Z\",",
                "\"message\":{\"model\":\"claude-test\",\"content\":[",
                "{\"type\":\"text\",\"text\":\"Claude answer\"}]}}\n"
            ),
        );

        let codex_path = PathBuf::from("/providers/codex/sessions/2026/08/17/rollout.jsonl");
        write(
            &fs,
            &codex_path,
            &format!(
                concat!(
                    "{{\"type\":\"session_meta\",\"timestamp\":\"2026-08-17T02:00:00Z\",",
                    "\"payload\":{{\"cwd\":\"{cwd}\",\"id\":\"codex-id\"}}}}\n",
                    "{{\"type\":\"turn_context\",\"payload\":{{\"model\":\"codex-test\"}}}}\n",
                    "{{\"type\":\"response_item\",\"timestamp\":\"2026-08-17T02:01:00Z\",",
                    "\"payload\":{{\"type\":\"message\",\"role\":\"user\",",
                    "\"content\":[{{\"text\":\"Codex question\"}}]}}}}\n",
                    "{{\"type\":\"response_item\",\"timestamp\":\"2026-08-17T02:02:00Z\",",
                    "\"payload\":{{\"type\":\"message\",\"role\":\"assistant\",",
                    "\"content\":[{{\"text\":\"Codex answer\"}}]}}}}\n"
                ),
                cwd = cwd
            ),
        );

        let grok_dir = PathBuf::from("/providers/grok/sessions/project-key/grok-id");
        write(
            &fs,
            &grok_dir.join("summary.json"),
            &format!(
                concat!(
                    "{{\"info\":{{\"cwd\":\"{cwd}\"}},\"session_summary\":\"Grok question\",",
                    "\"created_at\":\"2026-08-17T03:00:00Z\",",
                    "\"updated_at\":\"2026-08-17T03:01:00Z\",",
                    "\"num_chat_messages\":2,\"current_model_id\":\"grok-test\"}}"
                ),
                cwd = cwd
            ),
        );
        write(
            &fs,
            &grok_dir.join("chat_history.jsonl"),
            concat!(
                "{\"type\":\"user\",\"content\":[{\"text\":\"<user_query>Grok question",
                "</user_query>\"}]}\n",
                "{\"type\":\"assistant\",\"content\":\"Grok answer\"}\n"
            ),
        );

        let copilot_dir = PathBuf::from("/providers/copilot/session-state/copilot-id");
        write(
            &fs,
            &copilot_dir.join("workspace.yaml"),
            &format!(
                concat!(
                    "cwd: {cwd}\nsummary: Copilot question\n",
                    "created_at: 2026-08-17T04:00:00Z\n",
                    "updated_at: 2026-08-17T04:01:00Z\n"
                ),
                cwd = cwd
            ),
        );
        write(
            &fs,
            &copilot_dir.join("events.jsonl"),
            concat!(
                "{\"type\":\"user.message\",\"data\":{\"content\":\"Copilot question\"}}\n",
                "{\"type\":\"assistant.message\",\"data\":{\"content\":\"Copilot answer\",",
                "\"model\":\"copilot-test\"}}\n"
            ),
        );

        let claude = list_sessions_with(&fs, cwd, Some("/providers/claude"));
        assert_eq!(claude.len(), 1);
        assert_eq!(claude[0].resume_id, "claude-id");
        let detail = load_session_detail_with(&fs, Path::new(&claude[0].path)).unwrap();
        assert_eq!(detail.turns.len(), 2);
        assert_eq!(detail.model.as_deref(), Some("claude-test"));

        let codex = list_codex_sessions_with(&fs, cwd, Some("/providers/codex"));
        assert_eq!(codex.len(), 1);
        assert_eq!(codex[0].resume_id, "codex-id");
        let detail = load_codex_session_detail_with(&fs, Path::new(&codex[0].path)).unwrap();
        assert_eq!(detail.turns.len(), 2);
        assert_eq!(detail.model.as_deref(), Some("codex-test"));

        let grok = list_grok_sessions_with(&fs, cwd, Some("/providers/grok"));
        assert_eq!(grok.len(), 1);
        assert_eq!(grok[0].resume_id, "grok-id");
        let detail = load_grok_session_detail_with(&fs, Path::new(&grok[0].path)).unwrap();
        assert_eq!(detail.turns.len(), 2);
        assert_eq!(detail.model.as_deref(), Some("grok-test"));

        let copilot = list_copilot_sessions_with(&fs, cwd, Some("/providers/copilot"));
        assert_eq!(copilot.len(), 1);
        assert_eq!(copilot[0].resume_id, "copilot-id");
        let detail = load_copilot_session_detail_with(&fs, Path::new(&copilot[0].path)).unwrap();
        assert_eq!(detail.turns.len(), 2);
        assert_eq!(detail.model.as_deref(), Some("copilot-test"));
    }

    // 下面这批解析器用例走真实文件系统（不是 MemFs），所以要一个真目录做沙箱。
    // 与上面那个 `write` 分开：那个往注入的 `FileSystem` 写单串内容，这个往真
    // 路径按行写。
    fn write_lines(dir: &Path, name: &str, lines: &[&str]) {
        std::fs::write(dir.join(name), lines.join("\n")).unwrap();
    }

    /// 每个用例一个独立沙箱目录。落在 workspace 的 `target/` 下而不是 `/tmp`，
    /// 沿用 smelt 侧原来的做法：产物跟着 `cargo clean` 一起清掉。
    ///
    /// 目录名与 smelt 那份刻意区分：两个 crate 的测试二进制可能并行跑，共用同一
    /// 个 `remove_dir_all` + `create_dir_all` 的路径会互相踩。
    fn test_sandbox(name: &str) -> std::path::PathBuf {
        let dir = std::path::PathBuf::from(env!("CARGO_MANIFEST_DIR"))
            .join("../../target/test-artifacts/session-history-core")
            .join(name);
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        dir
    }

    #[test]
    fn list_sessions_summarizes_title_and_counts_and_sorts_by_recency() {
        let tmp = test_sandbox("list");
        let _ = std::fs::remove_dir_all(&tmp);
        let config_dir = tmp.join(".claude");
        let proj_root = config_dir.join("projects").join(project_dir("/x/y"));
        std::fs::create_dir_all(&proj_root).unwrap();

        write_lines(
            &proj_root,
            "older.jsonl",
            &[
                r#"{"type":"user","timestamp":"2026-07-01T00:00:00Z","message":{"content":"hello there"}}"#,
                r#"{"type":"assistant","timestamp":"2026-07-01T00:00:05Z","message":{"content":[{"type":"text","text":"hi"}]}}"#,
            ],
        );
        write_lines(
            &proj_root,
            "newer.jsonl",
            &[
                r#"{"type":"user","timestamp":"2026-07-05T00:00:00Z","message":{"content":"second session"}}"#,
            ],
        );

        let sessions = list_sessions("/x/y", config_dir.to_str());
        std::fs::remove_dir_all(&tmp).unwrap();

        assert_eq!(sessions.len(), 2);
        assert_eq!(Path::new(&sessions[0].path).file_stem().unwrap(), "newer");
        assert_eq!(sessions[0].title, "second session");
        assert_eq!(Path::new(&sessions[1].path).file_stem().unwrap(), "older");
        assert_eq!(sessions[1].message_count, 2);
    }

    #[test]
    fn claude_session_title_prefers_rename_then_generated_title() {
        let tmp = test_sandbox("claude-titles");
        let config_dir = tmp.join(".claude");
        let proj_root = config_dir.join("projects").join(project_dir("/x/y"));
        std::fs::create_dir_all(&proj_root).unwrap();

        let prompt = r#"{"type":"user","timestamp":"2026-07-01T00:00:00Z","message":{"content":"切换到main"}}"#;
        write_lines(&proj_root, "plain.jsonl", &[prompt]);
        write_lines(
            &proj_root,
            "generated.jsonl",
            &[
                prompt,
                r#"{"type":"ai-title","aiTitle":"旧标题","sessionId":"g"}"#,
                r#"{"type":"ai-title","aiTitle":"会话标题和状态逻辑","sessionId":"g"}"#,
            ],
        );
        write_lines(
            &proj_root,
            "renamed.jsonl",
            &[
                prompt,
                r#"{"type":"custom-title","customTitle":"我起的名","sessionId":"r"}"#,
                r#"{"type":"ai-title","aiTitle":"会话标题和状态逻辑","sessionId":"r"}"#,
            ],
        );
        write_lines(
            &proj_root,
            "cleared.jsonl",
            &[
                prompt,
                r#"{"type":"custom-title","customTitle":"我起的名","sessionId":"c"}"#,
                r#"{"type":"ai-title","aiTitle":"会话标题和状态逻辑","sessionId":"c"}"#,
                r#"{"type":"custom-title","customTitle":"","sessionId":"c"}"#,
            ],
        );

        let sessions = list_sessions("/x/y", config_dir.to_str());
        std::fs::remove_dir_all(&tmp).unwrap();
        let title_of = |stem: &str| {
            sessions
                .iter()
                .find(|session| Path::new(&session.path).file_stem().unwrap() == stem)
                .map(|session| (session.title.as_str(), session.agent_title.as_str()))
                .unwrap()
        };

        assert_eq!(title_of("plain"), ("切换到main", "切换到main"));
        assert_eq!(
            title_of("generated"),
            ("会话标题和状态逻辑", "会话标题和状态逻辑")
        );
        assert_eq!(title_of("renamed"), ("我起的名", "我起的名"));
        assert_eq!(
            title_of("cleared"),
            ("会话标题和状态逻辑", "会话标题和状态逻辑"),
            "名字清掉后回到生成标题"
        );
    }

    #[test]
    fn list_sessions_skips_claude_local_command_only_transcripts() {
        let tmp = test_sandbox("claude-local-command");
        let _ = std::fs::remove_dir_all(&tmp);
        let config_dir = tmp.join(".claude");
        let proj_root = config_dir.join("projects").join(project_dir("/x/y"));
        std::fs::create_dir_all(&proj_root).unwrap();

        write_lines(
            &proj_root,
            "login-only.jsonl",
            &[
                r#"{"type":"user","isMeta":true,"message":{"content":"<local-command-caveat>internal</local-command-caveat>"}}"#,
                r#"{"type":"user","message":{"content":"<command-name>/login</command-name><command-message>login</command-message><command-args></command-args>"}}"#,
                r#"{"type":"user","message":{"content":"<local-command-stdout>Login interrupted</local-command-stdout>"}}"#,
            ],
        );
        write_lines(
            &proj_root,
            "real.jsonl",
            &[
                r#"{"type":"user","message":{"content":"<command-name>/model</command-name>keep this question"}}"#,
                r#"{"type":"assistant","message":{"content":[{"type":"text","text":"answer"}]}}"#,
            ],
        );

        let sessions = list_sessions("/x/y", config_dir.to_str());
        let detail = load_session_detail(&proj_root.join("real.jsonl")).unwrap();
        std::fs::remove_dir_all(&tmp).unwrap();

        assert_eq!(sessions.len(), 1);
        assert_eq!(sessions[0].resume_id, "real");
        assert_eq!(sessions[0].title, "keep this question");
        assert_eq!(detail.turns[0].text, "keep this question");
    }

    #[test]
    fn load_session_detail_skips_tool_result_and_sidechain() {
        let tmp = std::env::temp_dir().join("smelt-session-history-test-detail.jsonl");
        write_lines(
            tmp.parent().unwrap(),
            tmp.file_name().unwrap().to_str().unwrap(),
            &[
                r#"{"type":"user","timestamp":"2026-07-01T00:00:00Z","message":{"content":"do the thing"}}"#,
                r#"{"type":"user","timestamp":"2026-07-01T00:00:01Z","message":{"content":[{"type":"tool_result","content":"raw output"}]}}"#,
                r#"{"type":"assistant","timestamp":"2026-07-01T00:00:02Z","message":{"model":"claude-opus-5","content":[{"type":"text","text":"done"},{"type":"tool_use","name":"Bash"},{"type":"tool_use","name":"Edit","input":{"file_path":"src/main.rs","old_string":"a"}},{"type":"tool_use","name":"Read","input":{"file_path":"src/main.rs"}}]}}"#,
                r#"{"type":"assistant","isSidechain":true,"timestamp":"2026-07-01T00:00:03Z","message":{"content":[{"type":"text","text":"subagent chatter"}]}}"#,
                // 实测目前 Claude Code CLI（含 ACP 模式）把用户发言也存成块数组，
                // 不是纯字符串——之前的代码只认字符串，会把这种真实发言当成
                // tool_result 漏掉，历史页里用户消息整个消失就是这么来的。
                r#"{"type":"user","timestamp":"2026-07-01T00:00:04Z","message":{"content":[{"type":"text","text":"block-array 格式的真实发言"}]}}"#,
            ],
        );

        let detail = load_session_detail(&tmp).unwrap();
        std::fs::remove_file(&tmp).unwrap();

        assert_eq!(detail.turns.len(), 3);
        assert!(detail.turns[0].is_user);
        assert_eq!(detail.turns[0].text, "do the thing");
        assert!(!detail.turns[1].is_user);
        assert_eq!(detail.turns[1].text, "done");
        assert_eq!(
            detail.turns[1].tools,
            vec!["Bash".to_string(), "Edit".to_string(), "Read".to_string()]
        );
        // 同一轮里 Edit 完再 Read 同一个文件，交接记录里只该出现一次
        assert_eq!(detail.turns[1].tool_paths, vec!["src/main.rs".to_string()]);
        assert!(detail.turns[2].is_user);
        assert_eq!(detail.turns[2].text, "block-array 格式的真实发言");
        assert_eq!(detail.model.as_deref(), Some("claude-opus-5"));
    }

    #[test]
    fn codex_reader_filters_by_cwd_skips_synthetic_context_and_groups_tool_calls() {
        let tmp = test_sandbox("codex");
        let _ = std::fs::remove_dir_all(&tmp);
        let config_dir = tmp.join(".codex");
        let day_dir = config_dir
            .join("sessions")
            .join("2026")
            .join("07")
            .join("01");
        std::fs::create_dir_all(&day_dir).unwrap();
        write_lines(
            &day_dir,
            "rollout-test.jsonl",
            &[
                r#"{"timestamp":"2026-07-01T00:00:00Z","type":"session_meta","payload":{"id":"cx-1","cwd":"/proj"}}"#,
                r#"{"timestamp":"2026-07-01T00:00:00Z","type":"turn_context","payload":{"model":"gpt-5.6-sol","cwd":"/proj"}}"#,
                r#"{"timestamp":"2026-07-01T00:00:01Z","type":"response_item","payload":{"type":"message","role":"user","content":[{"type":"input_text","text":"<environment_context>cwd stuff</environment_context>"}]}}"#,
                r##"{"timestamp":"2026-07-01T00:00:01Z","type":"response_item","payload":{"type":"message","role":"user","content":[{"type":"input_text","text":"# AGENTS.md instructions\n\n<INSTRUCTIONS>project rules</INSTRUCTIONS>\n<environment_context>cwd stuff</environment_context>"}]}}"##,
                r#"{"timestamp":"2026-07-01T00:00:02Z","type":"response_item","payload":{"type":"message","role":"user","content":[{"type":"input_text","text":"实际问题"}]}}"#,
                r#"{"timestamp":"2026-07-01T00:00:03Z","type":"response_item","payload":{"type":"message","role":"assistant","content":[{"type":"output_text","text":"我来看看"}]}}"#,
                r#"{"timestamp":"2026-07-01T00:00:04Z","type":"response_item","payload":{"type":"function_call","name":"exec_command","call_id":"c1"}}"#,
                r#"{"timestamp":"2026-07-01T00:00:05Z","type":"response_item","payload":{"type":"function_call_output","call_id":"c1","output":"ok"}}"#,
            ],
        );
        // 不同 cwd 的会话不该出现在结果里。
        write_lines(
            &day_dir,
            "rollout-other.jsonl",
            &[
                r#"{"timestamp":"2026-07-01T00:00:00Z","type":"session_meta","payload":{"id":"cx-2","cwd":"/other"}}"#,
            ],
        );

        let sessions = list_codex_sessions("/proj", config_dir.to_str());
        assert_eq!(sessions.len(), 1);
        assert_eq!(sessions[0].title, "实际问题"); // 合成的 environment_context 不该被当标题
        assert_eq!(sessions[0].message_count, 2);

        let detail = load_codex_session_detail(Path::new(&sessions[0].path)).unwrap();
        std::fs::remove_dir_all(&tmp).unwrap();
        assert_eq!(detail.turns.len(), 2); // 合成消息被跳过，剩真实问题 + assistant 轮
        assert!(detail.turns[0].is_user);
        assert_eq!(detail.turns[0].text, "实际问题");
        assert!(!detail.turns[1].is_user);
        assert_eq!(detail.turns[1].text, "我来看看");
        assert_eq!(detail.turns[1].tools, vec!["exec_command".to_string()]); // 工具调用挂在上一条 assistant 轮上
        // Codex 的工具入参只有一条 shell 命令，没有结构化文件参数可读
        assert!(detail.turns[1].tool_paths.is_empty());
        // 模型在 turn_context 里，不在 session_meta
        assert_eq!(detail.model.as_deref(), Some("gpt-5.6-sol"));
    }

    #[test]
    fn codex_reader_keeps_provider_handoff_prompts() {
        let tmp = tempfile::tempdir().unwrap();
        let path = tmp.path().join("rollout-handoff.jsonl");
        let prompt = "<smelt_context_handoff>\nshared history\n</smelt_context_handoff>\n\nContinue the task";
        let row = serde_json::json!({
            "type": "response_item",
            "payload": {"type": "message", "role": "user", "content": [{"type": "input_text", "text": prompt}]}
        });
        std::fs::write(&path, format!("{row}\n")).unwrap();
        let detail = load_codex_session_detail(&path).unwrap();
        assert_eq!(detail.turns.len(), 1);
        assert!(detail.turns[0].is_user);
        assert_eq!(detail.turns[0].text, prompt);
    }

    #[test]
    fn grok_reader_reads_summary_json_and_skips_synthetic_rows() {
        let tmp = test_sandbox("grok");
        let _ = std::fs::remove_dir_all(&tmp);
        let config_dir = tmp.join(".grok");
        let session_dir = config_dir.join("sessions").join("proj").join("s1");
        std::fs::create_dir_all(&session_dir).unwrap();
        std::fs::write(
            session_dir.join("summary.json"),
            r#"{"info":{"cwd":"/proj"},"session_summary":"聊聊策略","created_at":"2026-07-01T00:00:00Z","updated_at":"2026-07-01T00:05:00Z","num_chat_messages":2,"current_model_id":"grok-4.5"}"#,
        )
        .unwrap();
        write_lines(
            &session_dir,
            "chat_history.jsonl",
            &[
                r#"{"type":"user","synthetic_reason":"project_instructions","content":[{"type":"text","text":"注入的项目说明"}]}"#,
                // 实测：第一轮的 <user_info> 环境块不带 synthetic_reason 字段，得靠
                // 「剥完包装仍是尖括号开头」这条兜底规则识别，不是只认这个字段。
                r#"{"type":"user","content":[{"type":"text","text":"<user_info>\nOS: macos\n</user_info>"}]}"#,
                r#"{"type":"user","content":[{"type":"text","text":"<user_query>真实问题</user_query>"}]}"#,
                r#"{"type":"assistant","content":"回答","tool_calls":[{"id":"c1","name":"grep"},{"id":"c2","name":"read_file","arguments":"{\"target_file\":\"src/lib.rs\",\"limit\":50}"}]}"#,
                r#"{"type":"tool_result","tool_call_id":"c1","content":"..."}"#,
            ],
        );

        let sessions = list_grok_sessions("/proj", config_dir.to_str());
        assert_eq!(sessions.len(), 1);
        assert_eq!(sessions[0].title, "聊聊策略");
        assert_eq!(sessions[0].message_count, 2);

        let detail = load_grok_session_detail(Path::new(&sessions[0].path)).unwrap();
        std::fs::remove_dir_all(&tmp).unwrap();
        assert_eq!(detail.turns.len(), 2); // 两条合成消息（带/不带 synthetic_reason）都被跳过
        assert!(detail.turns[0].is_user);
        assert_eq!(detail.turns[0].text, "真实问题"); // <user_query> 包装被剥掉
        assert!(!detail.turns[1].is_user);
        assert_eq!(
            detail.turns[1].tools,
            vec!["grep".to_string(), "read_file".to_string()]
        );
        // Grok 的 arguments 是 JSON 字符串，得再解一层才能拿到 target_file
        assert_eq!(detail.turns[1].tool_paths, vec!["src/lib.rs".to_string()]);
        assert_eq!(detail.model.as_deref(), Some("grok-4.5"));
    }

    #[test]
    fn pi_reader_follows_session_dir_and_parses_messages_and_tool_calls() {
        let fs = MemFs::new();
        let cwd = "/workspace/project";
        let agent_dir = PathBuf::from("/providers/pi/agent");
        write(
            &fs,
            &agent_dir.join("settings.json"),
            r#"{"sessionDir":"custom-sessions"}"#,
        );
        let session = agent_dir
            .join("custom-sessions")
            .join("nested")
            .join("pi-session.jsonl");
        write(
            &fs,
            &session,
            concat!(
                r#"{"type":"session","version":3,"id":"pi-1","timestamp":"2026-08-17T05:00:00Z","cwd":"/workspace/project"}"#,
                "\n",
                r#"{"type":"model_change","id":"m1","parentId":null,"timestamp":"2026-08-17T05:00:01Z","provider":"sivla","modelId":"gpt-5.6-sol"}"#,
                "\n",
                r#"{"type":"message","id":"u1","parentId":"m1","timestamp":"2026-08-17T05:00:02Z","message":{"role":"user","content":"检查这个文件"}}"#,
                "\n",
                r#"{"type":"message","id":"a1","parentId":"u1","timestamp":"2026-08-17T05:00:03Z","message":{"role":"assistant","content":[{"type":"thinking","thinking":"先读文件"},{"type":"text","text":"我来检查"},{"type":"toolCall","id":"call-1","name":"read","arguments":{"path":"src/lib.rs"}}],"model":"sivla/gpt-5.6-sol","usage":{"input":10,"output":5,"cacheRead":3,"cacheWrite":2}}}"#,
                "\n",
                r#"{"type":"session_info","id":"i1","parentId":"a1","timestamp":"2026-08-17T05:00:04Z","name":"文件检查"}"#,
                "\n",
                "{ 这行故意是不完整 JSON",
            ),
        );
        let other = agent_dir.join("custom-sessions").join("other.jsonl");
        write(
            &fs,
            &other,
            r#"{"type":"session","version":3,"id":"pi-other","timestamp":"2026-08-17T06:00:00Z","cwd":"/workspace/other"}"#,
        );

        let sessions = list_pi_sessions_with(&fs, cwd, Some(agent_dir.to_str().unwrap()));
        assert_eq!(sessions.len(), 1);
        let summary = &sessions[0];
        assert_eq!(summary.resume_id, "pi-1");
        assert_eq!(summary.agent_title, "文件检查");
        assert_eq!(summary.message_count, 2);
        assert_eq!(summary.total_tokens, 20);
        assert_eq!(
            summary.last_active_at,
            parse_rfc3339("2026-08-17T05:00:03Z")
        );

        let detail = load_pi_session_detail_with(&fs, &session).unwrap();
        assert_eq!(detail.model.as_deref(), Some("sivla/gpt-5.6-sol"));
        assert_eq!(detail.turns.len(), 2);
        assert!(detail.turns[0].is_user);
        assert_eq!(detail.turns[0].text, "检查这个文件");
        assert_eq!(detail.turns[1].text, "我来检查");
        assert_eq!(detail.turns[1].tools, ["read"]);
        assert_eq!(detail.turns[1].tool_paths, ["src/lib.rs"]);
    }

    #[test]
    fn pi_reader_follows_only_the_branch_pi_would_load() {
        // 终端里用 `/tree` 回到 a1 再继续：u2/a2/i1 成了被放弃的分支，仍留在文件里。
        // Pi 把文件最后一个 entry（a3）当叶子沿 parentId 走回根，历史也只能看到这一条。
        let fs = MemFs::new();
        let cwd = "/workspace/project";
        let agent_dir = PathBuf::from("/providers/pi/agent");
        let session = agent_dir.join("sessions").join("branched.jsonl");
        write(
            &fs,
            &session,
            concat!(
                r#"{"type":"session","version":3,"id":"pi-branch","timestamp":"2026-08-17T05:00:00Z","cwd":"/workspace/project"}"#,
                "\n",
                r#"{"type":"message","id":"u1","parentId":null,"timestamp":"2026-08-17T05:00:01Z","message":{"role":"user","content":"第一个问题"}}"#,
                "\n",
                r#"{"type":"message","id":"a1","parentId":"u1","timestamp":"2026-08-17T05:00:02Z","message":{"role":"assistant","content":[{"type":"text","text":"第一个回答"}],"model":"p/first-model","usage":{"input":10}}}"#,
                "\n",
                r#"{"type":"message","id":"u2","parentId":"a1","timestamp":"2026-08-17T05:00:03Z","message":{"role":"user","content":"被放弃的追问"}}"#,
                "\n",
                r#"{"type":"message","id":"a2","parentId":"u2","timestamp":"2026-08-17T05:00:04Z","message":{"role":"assistant","content":[{"type":"text","text":"被放弃的回答"},{"type":"toolCall","id":"call-x","name":"edit","arguments":{"path":"src/abandoned.rs"}}],"model":"p/abandoned-model","usage":{"input":100}}}"#,
                "\n",
                r#"{"type":"session_info","id":"i1","parentId":"a2","timestamp":"2026-08-17T05:00:05Z","name":"分支会话"}"#,
                "\n",
                r#"{"type":"branch_summary","id":"b1","parentId":"a1","fromId":"i1","timestamp":"2026-08-17T05:00:06Z","summary":"放弃的分支试过改 abandoned.rs"}"#,
                "\n",
                r#"{"type":"message","id":"u3","parentId":"b1","timestamp":"2026-08-17T05:00:07Z","message":{"role":"user","content":"新分支追问"}}"#,
                "\n",
                r#"{"type":"message","id":"a3","parentId":"u3","timestamp":"2026-08-17T05:00:08Z","message":{"role":"assistant","content":[{"type":"text","text":"新分支回答"}],"usage":{"input":1}}}"#,
                "\n",
            ),
        );

        let sessions = list_pi_sessions_with(&fs, cwd, Some(agent_dir.to_str().unwrap()));
        assert_eq!(sessions.len(), 1);
        let summary = &sessions[0];
        // 会话名跟 Pi 的 getSessionName 一样取全文件最新的 session_info，不随分支走。
        assert_eq!(summary.agent_title, "分支会话");
        assert_eq!(summary.message_count, 4);
        assert_eq!(summary.total_tokens, 11);
        assert_eq!(summary.started_at, parse_rfc3339("2026-08-17T05:00:00Z"));
        assert_eq!(
            summary.last_active_at,
            parse_rfc3339("2026-08-17T05:00:08Z")
        );

        let detail = load_pi_session_detail_with(&fs, &session).unwrap();
        let texts: Vec<&str> = detail.turns.iter().map(|turn| turn.text.as_str()).collect();
        assert_eq!(
            texts,
            ["第一个问题", "第一个回答", "新分支追问", "新分支回答"]
        );
        assert!(detail.turns.iter().all(|turn| turn.tools.is_empty()));
        // a3 没带 model，活动分支上最近的是 a1；被放弃分支的 a2 不算。
        assert_eq!(detail.model.as_deref(), Some("p/first-model"));
    }

    #[test]
    fn pi_reader_treats_legacy_files_without_ids_as_linear() {
        // v1 文件头没有 version，entry 没有 id/parentId；Pi 迁移时按文件顺序串成一条链。
        let fs = MemFs::new();
        let cwd = "/workspace/project";
        let agent_dir = PathBuf::from("/providers/pi/agent");
        let session = agent_dir.join("sessions").join("legacy.jsonl");
        write(
            &fs,
            &session,
            concat!(
                r#"{"type":"session","id":"pi-legacy","timestamp":"2026-08-17T05:00:00Z","cwd":"/workspace/project"}"#,
                "\n",
                r#"{"type":"message","timestamp":"2026-08-17T05:00:01Z","message":{"role":"user","content":"旧问题"}}"#,
                "\n",
                r#"{"type":"message","timestamp":"2026-08-17T05:00:02Z","message":{"role":"assistant","content":[{"type":"text","text":"旧回答"}]}}"#,
                "\n",
                r#"{"type":"message","timestamp":"2026-08-17T05:00:03Z","message":{"role":"user","content":"再问"}}"#,
                "\n",
            ),
        );

        let sessions = list_pi_sessions_with(&fs, cwd, Some(agent_dir.to_str().unwrap()));
        assert_eq!(sessions.len(), 1);
        assert_eq!(sessions[0].message_count, 3);
        assert_eq!(sessions[0].agent_title, "旧问题");

        let detail = load_pi_session_detail_with(&fs, &session).unwrap();
        let texts: Vec<&str> = detail.turns.iter().map(|turn| turn.text.as_str()).collect();
        assert_eq!(texts, ["旧问题", "旧回答", "再问"]);
    }

    #[test]
    fn copilot_reader_reads_workspace_yaml_and_events_jsonl() {
        let tmp = test_sandbox("copilot");
        let _ = std::fs::remove_dir_all(&tmp);
        let config_dir = tmp.join(".copilot");
        let session_dir = config_dir.join("session-state").join("s1");
        std::fs::create_dir_all(&session_dir).unwrap();
        std::fs::write(
            session_dir.join("workspace.yaml"),
            "id: s1\ncwd: /proj\nsummary: 调试问题\ncreated_at: 2026-07-01T00:00:00.000Z\nupdated_at: 2026-07-01T00:05:00.000Z\n",
        )
        .unwrap();
        write_lines(
            &session_dir,
            "events.jsonl",
            &[
                r#"{"type":"user.message","data":{"content":"真实问题","transformedContent":"<ide_selection>真实问题</ide_selection>"}}"#,
                r#"{"type":"assistant.message","data":{"model":"claude-sonnet-5","content":"回答","toolRequests":[{"toolCallId":"t1","name":"bash"}]}}"#,
                r#"{"type":"assistant.message","data":{"model":"claude-opus-5","content":"再看看","toolRequests":[{"toolCallId":"t2","name":"view","arguments":{"path":"src/app.ts"}}]}}"#,
                r#"{"type":"tool.execution_start","data":{"toolCallId":"t1","toolName":"bash"}}"#,
            ],
        );

        let sessions = list_copilot_sessions("/proj", config_dir.to_str());
        assert_eq!(sessions.len(), 1);
        assert_eq!(sessions[0].title, "调试问题");
        assert_eq!(sessions[0].message_count, 3);

        let detail = load_copilot_session_detail(Path::new(&sessions[0].path)).unwrap();
        std::fs::remove_dir_all(&tmp).unwrap();
        assert_eq!(detail.turns.len(), 3);
        assert!(detail.turns[0].is_user);
        // transformedContent（带 IDE 上下文）不该混进来，只取干净的 content。
        assert_eq!(detail.turns[0].text, "真实问题");
        assert_eq!(detail.turns[1].tools, vec!["bash".to_string()]);
        // Copilot 的 arguments 已经是对象，不用像 Grok 那样再解一层字符串
        assert_eq!(detail.turns[2].tool_paths, vec!["src/app.ts".to_string()]);
        // 同一份会话里换过模型：交接头部要交代的是最后在用的那个
        assert_eq!(detail.model.as_deref(), Some("claude-opus-5"));
    }

    #[test]
    fn same_cwd_in_normalizes_windows_paths_and_keeps_posix_case() {
        assert!(same_cwd_in(
            PathStyle::Windows,
            r"E:\AI\smelt",
            "e:/ai/smelt/"
        ));
        assert!(same_cwd_in(
            PathStyle::Windows,
            r"\\?\E:\AI\smelt",
            r"E:\AI\smelt"
        ));
        assert!(!same_cwd_in(
            PathStyle::Windows,
            r"E:\AI\smelt",
            r"E:\AI\smelt-old"
        ));
        assert!(!same_cwd_in(PathStyle::Windows, "", ""));
        assert!(!same_cwd_in(PathStyle::Windows, "   ", "   "));
        assert!(same_cwd_in(
            PathStyle::Posix,
            "/Users/a/proj/",
            "/Users/a/proj"
        ));
        assert!(!same_cwd_in(
            PathStyle::Posix,
            "/Users/a/Proj",
            "/Users/a/proj"
        ));
    }

    #[test]
    fn parse_flat_yaml_unquotes_quoted_windows_paths() {
        let plain = parse_flat_yaml("cwd: E:\\AI\\smelt\nsummary: plain\n");
        assert_eq!(plain.get("cwd").map(String::as_str), Some(r"E:\AI\smelt"));

        let double_quoted = parse_flat_yaml("cwd: \"E:\\\\AI\\\\smelt\"\n");
        assert_eq!(
            double_quoted.get("cwd").map(String::as_str),
            Some(r"E:\AI\smelt")
        );

        let single_quoted = parse_flat_yaml("cwd: 'E:\\AI\\smelt'\nsummary: 'O''Reilly'\n");
        assert_eq!(
            single_quoted.get("cwd").map(String::as_str),
            Some(r"E:\AI\smelt")
        );
        assert_eq!(
            single_quoted.get("summary").map(String::as_str),
            Some("O'Reilly")
        );
    }
}
