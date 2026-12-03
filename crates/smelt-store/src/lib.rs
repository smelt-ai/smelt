//! Smelt 的统一本地持久化边界。
//!
//! 桌面端默认实现是 `~/.smelt/smelt.sqlite3` 关系库。已映射领域走类型化快照，
//! 不经 JSON 文档入口。上层不直接拼 SQL；测试可以给 [`Store`] 传独立路径。
//!
//! 开库默认不建库：[`Store::open`] 只打开已有文件。真正的空位才允许
//! [`Store::create`] / [`Store::open_or_create`]。主文件没了但 WAL/SHM 还在时拒绝建空库。

use std::path::{Path, PathBuf};

mod error;
pub use error::{OpenSource, StoreError};

// 这些模块只服务桌面的 SQLite 实现（cfg 与下面的 `imp` 保持一致）。移动端不编
// native SQLite，rusqlite/serde_json 在 iOS/Android 上根本没进依赖树，无条件声明
// 会让交叉编译直接挂在解析不到 crate 上。
#[cfg(not(any(target_os = "ios", target_os = "android")))]
mod automation;
#[cfg(not(any(target_os = "ios", target_os = "android")))]
mod catalog;
#[cfg(not(any(target_os = "ios", target_os = "android")))]
mod config;
#[cfg(not(any(target_os = "ios", target_os = "android")))]
mod devices;
#[cfg(not(any(target_os = "ios", target_os = "android")))]
mod groups;
#[cfg(not(any(target_os = "ios", target_os = "android")))]
mod history;
#[cfg(not(any(target_os = "ios", target_os = "android")))]
mod launch;
#[cfg(not(any(target_os = "ios", target_os = "android")))]
mod memory;
#[cfg(not(any(target_os = "ios", target_os = "android")))]
mod migrate_v18;
#[cfg(not(any(target_os = "ios", target_os = "android")))]
mod peers;
#[cfg(not(any(target_os = "ios", target_os = "android")))]
mod push;
#[cfg(not(any(target_os = "ios", target_os = "android")))]
mod schema;
mod snapshots;
#[cfg(not(any(target_os = "ios", target_os = "android")))]
mod workspace;

pub use snapshots::{
    AcpLiveChange, AgentAcpConfigMemoryRecord, AgentAcpEnvRecord, AgentConfig,
    AgentGroupMemberPatch, AgentGroupMemberRecord, AgentGroupMentionRecord,
    AgentGroupMessageRecord, AgentGroupMessagesSince, AgentGroupPatch, AgentGroupRecord,
    AgentGroupStats, AgentGroupWakePlan, AgentGroupsOverview, NewAgentGroupMention,
    NewAgentGroupMessage,
    AgentDefinitionRecord, AgentPrefsChange, AgentProfileEnvRecord, AgentProfileRecord,
    HistoryTitleRecord, LaunchEntryRecord, LaunchSnapshot, MemoryMetaSnapshot,
    MemoryProvenanceRecord, MemorySettingsRecord, MemoryTrust, MemoryTrustedRecord,
    MemoryUsageRecord, PairedDevice, PeerNodeRecord, PublishedSessionRecord, PushRegistration,
    QuotaCacheQuota, QuotaCacheStatusRecord, QuotaCacheWindowRecord, QuotaProviderPref,
    RemoteConfigSnapshot, TerminalThemeSnapshot, WorkspaceAcpRecord, WorkspaceCatalogVersion,
    WorkspaceDirectoryCommit, WorkspaceProjectRepositoryRecord, WorkspaceSessionRecord,
    WorkspaceSnapshot, WorkspaceTerminalRecord, WorkspaceWorksetRecord,
    WorkspaceWorksetRepositoryRecord,
};

pub const DATABASE_FILE_NAME: &str = "smelt.sqlite3";

/// 智能体记忆元数据的 scope：某个智能体自己的那一层。
pub fn memory_scope_for_agent(agent_definition_id: &str) -> String {
    format!("agent:{agent_definition_id}")
}

/// 智能体记忆元数据的 scope：跨智能体的用户全局层。
pub const USER_MEMORY_SCOPE: &str = "user";
pub const STORE_SCHEMA_VERSION: u32 = 44;

/// 主库文件与 WAL sidecar 的存在情况。
///
/// 建库的唯一合法前提是 [`DatabasePresence::Absent`]。主文件没了但 `-wal`/`-shm`
/// 还在，说明上次没干净关掉，里面可能有未 checkpoint 的数据——这时建空库等于丢数据。
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum DatabasePresence {
    /// 主文件和 sidecar 都不在，才允许 `create` / `open_or_create` 建库。
    Absent,
    /// 主文件在，按已有库打开。
    Ready,
    /// 主文件不在，但留下了 `-wal` 或 `-shm`。
    OrphanSidecars,
}

/// 看主库路径上现在是已有库、空位，还是事故残留 sidecar。
pub fn database_presence(path: impl AsRef<Path>) -> DatabasePresence {
    inspect_database_presence(path.as_ref())
}

fn inspect_database_presence(path: &Path) -> DatabasePresence {
    let main_ready = match std::fs::symlink_metadata(path) {
        Ok(metadata) if metadata.is_file() => true,
        Ok(_) => true,
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => false,
        Err(_) => true,
    };
    let sidecar = database_sidecar_path(path, "-wal").exists()
        || database_sidecar_path(path, "-shm").exists();
    match (main_ready, sidecar) {
        (false, false) => DatabasePresence::Absent,
        (false, true) => DatabasePresence::OrphanSidecars,
        (true, _) => DatabasePresence::Ready,
    }
}

fn database_sidecar_path(path: &Path, suffix: &str) -> PathBuf {
    PathBuf::from(format!("{}{suffix}", path.as_os_str().to_string_lossy()))
}

fn missing_database_error(path: &Path) -> StoreError {
    StoreError::missing_database(path)
}

fn orphan_sidecar_error(path: &Path) -> StoreError {
    StoreError::orphan_sidecars(path)
}

/// 自动化域在库里的全部行，运行时启动时读一次。嵌套配置仍以 JSON 字节放在对应列里。
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct AutomationRows {
    /// 库的身份；还没写过时为空，由运行时生成后随第一次改动写入。
    pub store_id: String,
    pub revision: u64,
    pub timezone_fingerprint: String,
    pub automations: Vec<AutomationRecord>,
    pub states: Vec<AutomationStateRecord>,
    pub runs: Vec<AutomationRunRecord>,
}

/// 一次改动动到的行，一个事务写下去。元数据为 `None` 的不写。
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct AutomationChange {
    pub store_id: Option<String>,
    pub revision: Option<u64>,
    pub timezone_fingerprint: Option<String>,
    pub put_automations: Vec<AutomationRecord>,
    pub delete_automations: Vec<String>,
    pub put_states: Vec<AutomationStateRecord>,
    pub delete_states: Vec<String>,
    pub put_runs: Vec<AutomationRunRecord>,
    pub delete_runs: Vec<String>,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct AutomationRecord {
    pub id: String,
    pub name: String,
    pub enabled: bool,
    pub workspace_dir: Option<String>,
    pub trigger_json: Vec<u8>,
    pub action_json: Vec<u8>,
    pub sinks_json: Vec<u8>,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct AutomationStateRecord {
    pub automation_id: String,
    pub next_run_at: Option<i64>,
    pub last_run_id: Option<String>,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct AutomationRunRecord {
    pub id: String,
    pub automation_id: String,
    pub source: String,
    pub status: String,
    pub created_at: i64,
    pub scheduled_for: Option<i64>,
    pub started_at: Option<i64>,
    pub delivery_attempt_at: Option<i64>,
    pub delivery_attempts: i64,
    pub finished_at: Option<i64>,
    pub session_id: Option<String>,
    pub provider_session_id: Option<String>,
    pub output: Option<String>,
    pub error: Option<String>,
    pub runtime_released_at: Option<i64>,
    pub context_json: Vec<u8>,
    /// 没成的原因种类代码；旧记录没有。
    pub error_code: Option<String>,
}

#[derive(Clone)]
pub struct Store {
    backend: imp::Backend,
}

fn store_from_backend(backend: imp::Backend) -> Store {
    Store { backend }
}

impl std::fmt::Debug for Store {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        formatter.debug_struct("Store").finish_non_exhaustive()
    }
}

/// `acp_detail.history_session_id` 的三种事实。没有行，和行在但列是空，不能合成同一个 `None`。
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum StoredHistoryIdentity {
    /// 还没有 `acp_detail` 行。显式开会话可以带上选中的对话文件。
    NoRow,
    /// 行在，列是空。窗口缓存不能把旧 id 填回来。
    Unbound,
    /// 已绑定的对话身份：第一次落库时窗口带的，或守护进程之后确认的。
    Bound(String),
}

impl Store {
    /// 打开已有库。文件不在、或只剩 WAL/SHM sidecar 时失败，绝不建空库。
    pub fn open(path: impl Into<PathBuf>) -> Result<Self, StoreError> {
        let path = path.into();
        let backend = imp::Backend::open(&path)?;
        Ok(store_from_backend(backend))
    }

    /// 在空位上建新库。主文件或 sidecar 已在则失败。
    pub fn create(path: impl Into<PathBuf>) -> Result<Self, StoreError> {
        let path = path.into();
        let backend = imp::Backend::create(&path)?;
        Ok(store_from_backend(backend))
    }

    /// 已有则打开，主文件与 sidecar 都不在才建库。orphan sidecar 拒绝建空库。
    pub fn open_or_create(path: impl Into<PathBuf>) -> Result<Self, StoreError> {
        let path = path.into();
        let backend = imp::Backend::open_or_create(&path)?;
        Ok(store_from_backend(backend))
    }

    /// 只读库的 `user_version`，不建库、不迁移。交接 tripwire 用：
    /// 文件不在/损坏一律 None（无信息≠已迁移，按可回滚处理）。
    pub fn schema_version(path: &std::path::Path) -> Option<u32> {
        imp::read_user_version(path)
    }

    /// 把 WAL 合并回主库并截断。停机时调用，避免退出后还留着 `-wal` 占用。
    pub fn checkpoint_wal_truncate(&self) -> Result<(), StoreError> {
        imp::checkpoint_wal_truncate(&self.backend)
    }

    /// 运行时身份。只有 smeltd 第一次启动时写一次。
    pub fn runtime_id(&self) -> Result<Option<String>, StoreError> {
        imp::runtime_id(&self.backend)
    }

    pub fn put_runtime_id(&self, runtime_id: &str) -> Result<(), StoreError> {
        validate_name("runtime_id", runtime_id)?;
        imp::put_runtime_id(&self.backend, runtime_id)
    }

    /// 工作区目录的版本号，每有一条改动加一。从没改过是 0。
    pub fn workspace_catalog_revision(&self) -> Result<u64, StoreError> {
        imp::workspace_catalog_revision(&self.backend)
    }

    /// 工作区目录的当前版本和内容，在同一次读里取，两者对得上。从没写过时内容为空。
    pub fn workspace_directory(
        &self,
    ) -> Result<(WorkspaceCatalogVersion, WorkspaceSnapshot), StoreError> {
        imp::workspace_directory(&self.backend)
    }

    /// 新建一段对话，排在最后。同 id 已经在时不改动（`changed = false`）。
    pub fn create_workspace_conversation(
        &self,
        conversation: &WorkspaceSessionRecord,
    ) -> Result<WorkspaceDirectoryCommit, StoreError> {
        imp::create_workspace_conversation(&self.backend, conversation)
    }

    /// 换一段已有对话里的终端格子，别的以库里的为准（见 `workspace::update_conversation`）。
    /// 对话已经不在时回 [`StoreError::ConversationNotFound`]。
    pub fn update_workspace_conversation(
        &self,
        conversation: &WorkspaceSessionRecord,
    ) -> Result<WorkspaceDirectoryCommit, StoreError> {
        imp::update_workspace_conversation(&self.backend, conversation)
    }

    /// 删掉一段对话，连同删掉前的样子一起返回。已经不在时不改动，返回 `None`。
    pub fn delete_workspace_conversation(
        &self,
        id: &str,
    ) -> Result<(WorkspaceDirectoryCommit, Option<WorkspaceSessionRecord>), StoreError> {
        imp::delete_workspace_conversation(&self.backend, id)
    }

    /// 打开一个项目。已经开着时不改动。
    pub fn open_workspace_project(
        &self,
        root: &str,
    ) -> Result<WorkspaceDirectoryCommit, StoreError> {
        imp::open_workspace_project(&self.backend, root)
    }

    /// 关闭一个项目，项目下的对话留着。没开着时不改动。
    pub fn close_workspace_project(
        &self,
        root: &str,
    ) -> Result<WorkspaceDirectoryCommit, StoreError> {
        imp::close_workspace_project(&self.backend, root)
    }

    pub fn set_workspace_project_repositories(
        &self,
        project_root: &str,
        repositories: &[WorkspaceProjectRepositoryRecord],
    ) -> Result<WorkspaceDirectoryCommit, StoreError> {
        imp::set_workspace_project_repositories(&self.backend, project_root, repositories)
    }

    pub fn project_repositories_initialized(&self, root: &str) -> Result<bool, StoreError> {
        imp::project_repositories_initialized(&self.backend, root)
    }

    pub fn create_workspace_workset(
        &self,
        workset: &WorkspaceWorksetRecord,
    ) -> Result<WorkspaceDirectoryCommit, StoreError> {
        imp::create_workspace_workset(&self.backend, workset)
    }

    pub fn rename_workspace_workset(
        &self,
        workset: &WorkspaceWorksetRecord,
    ) -> Result<WorkspaceDirectoryCommit, StoreError> {
        imp::rename_workspace_workset(&self.backend, workset)
    }

    pub fn delete_workspace_workset(
        &self,
        id: &str,
    ) -> Result<WorkspaceDirectoryCommit, StoreError> {
        imp::delete_workspace_workset(&self.backend, id)
    }

    /// 把以 `sid` 为 ACP 会话的那段对话改名，`None` 是清掉。没有这段对话、或名字本来就是它，
    /// 不改动。名字写在哪见 [`Store::rename_workspace_conversation`]。
    pub fn rename_workspace_acp_conversation(
        &self,
        sid: &str,
        title: Option<&str>,
    ) -> Result<WorkspaceDirectoryCommit, StoreError> {
        imp::rename_workspace_acp_conversation(&self.backend, sid, title)
    }

    /// 给一段对话改名，`None` 是清掉。认得出 provider 身份的 ACP 对话写那段 provider 对话的
    /// 名字（`history_title`），没有身份的写对话自己的。对话不在回 `ConversationNotFound`。
    pub fn rename_workspace_conversation(
        &self,
        conversation_id: &str,
        title: Option<&str>,
    ) -> Result<WorkspaceDirectoryCommit, StoreError> {
        imp::write_workspace(&self.backend, |transaction| {
            crate::workspace::rename_conversation(transaction, conversation_id, title)
        })
    }

    pub fn set_workspace_conversation_archived(
        &self,
        id: &str,
        archived_at: Option<i64>,
    ) -> Result<WorkspaceDirectoryCommit, StoreError> {
        imp::write_workspace(&self.backend, |transaction| {
            crate::workspace::set_conversation_archived(transaction, id, archived_at)
        })
    }

    pub fn restore_workspace_conversation_into_workset(
        &self,
        id: &str,
        workset_id: &str,
    ) -> Result<WorkspaceDirectoryCommit, StoreError> {
        imp::write_workspace(&self.backend, |transaction| {
            crate::workspace::restore_conversation_into_workset(transaction, id, workset_id)
        })
    }

    /// 给一格终端改名，`None` 是清掉。
    pub fn rename_workspace_terminal(
        &self,
        terminal_id: &str,
        title: Option<&str>,
    ) -> Result<WorkspaceDirectoryCommit, StoreError> {
        imp::write_workspace(&self.backend, |transaction| {
            crate::workspace::rename_terminal(transaction, terminal_id, title)
        })
    }

    /// agent 报的标题变了。只由守护写。
    pub fn set_workspace_acp_session_title(
        &self,
        sid: &str,
        title: Option<&str>,
    ) -> Result<WorkspaceDirectoryCommit, StoreError> {
        imp::write_workspace(&self.backend, |transaction| {
            crate::workspace::set_acp_session_title(transaction, sid, title)
        })
    }

    /// 守护在跑着的 ACP 会话里看到的状态变了（选了配置、预设或首条消息发出去、回合结束）。
    /// 只由守护写；没有这段会话时不改。
    pub fn update_workspace_acp_live(
        &self,
        sid: &str,
        change: AcpLiveChange<'_>,
    ) -> Result<WorkspaceDirectoryCommit, StoreError> {
        imp::write_workspace(&self.backend, |transaction| {
            crate::workspace::update_acp_live(transaction, sid, change)
        })
    }

    /// 一段 provider 对话的名字（历史页、侧栏、手机看到的同一份），`None` 是清掉。工作区目录
    /// 里对话的名字按它现算，所以和目录改动一样推进版本号。
    pub fn set_workspace_history_title(
        &self,
        agent: &str,
        profile_id: Option<&str>,
        resume_id: &str,
        title: Option<&str>,
    ) -> Result<WorkspaceDirectoryCommit, StoreError> {
        imp::write_workspace(&self.backend, |transaction| {
            crate::workspace::set_history_title(
                transaction,
                agent,
                profile_id.unwrap_or_default(),
                resume_id,
                title,
            )
        })
    }

    /// 某条历史会话由哪个智能体定义创建。`profile_id` 为空表示没有 profile。
    pub fn history_agent_binding(
        &self,
        agent: &str,
        profile_id: &str,
        resume_id: &str,
    ) -> Result<Option<String>, StoreError> {
        imp::history_agent_binding(&self.backend, agent, profile_id, resume_id)
    }

    /// 某引擎、某 profile 下全部历史会话的智能体绑定：`resume_id` → 智能体定义 id。
    pub fn history_agent_bindings(
        &self,
        agent: &str,
        profile_id: &str,
    ) -> Result<std::collections::BTreeMap<String, String>, StoreError> {
        imp::history_agent_bindings(&self.backend, agent, profile_id)
    }

    /// 侧栏「新对话」默认用哪个智能体。
    pub fn default_conversation_agent(&self) -> Result<Option<String>, StoreError> {
        imp::default_conversation_agent(&self.backend)
    }

    /// `None` 清掉默认智能体。
    pub fn put_default_conversation_agent(
        &self,
        agent_definition_id: Option<&str>,
    ) -> Result<(), StoreError> {
        if let Some(id) = agent_definition_id {
            validate_name("agent_definition_id", id)?;
        }
        imp::put_default_conversation_agent(&self.backend, agent_definition_id)
    }

    /// 新建菜单里置顶的动作 key，按置顶顺序。
    pub fn new_session_pins(&self) -> Result<Vec<String>, StoreError> {
        imp::new_session_pins(&self.backend)
    }

    pub fn put_new_session_pins(&self, pins: &[String]) -> Result<(), StoreError> {
        imp::put_new_session_pins(&self.backend, pins)
    }

    /// 记忆召回的配置；没设过时各项都是空字符串。
    pub fn memory_settings(&self) -> Result<MemorySettingsRecord, StoreError> {
        imp::memory_settings(&self.backend)
    }

    /// 在同一个 IMMEDIATE 事务里读-改-写记忆配置，返回提交后的值。CLI、Control API
    /// 各改一项时不会拿旧整行把对方刚写的那项盖掉；`modify` 返回错误时整笔回滚。
    pub fn modify_memory_settings<E: From<StoreError>>(
        &self,
        modify: impl FnOnce(&mut MemorySettingsRecord) -> Result<(), E>,
    ) -> Result<MemorySettingsRecord, E> {
        imp::modify_memory_settings(&self.backend, modify)
    }

    pub fn put_automation_run_transcript(
        &self,
        run_id: &str,
        entries_json: &[u8],
    ) -> Result<(), StoreError> {
        validate_name("run_id", run_id)?;
        imp::put_automation_run_transcript(&self.backend, run_id, entries_json)
    }

    pub fn get_automation_run_transcript(
        &self,
        run_id: &str,
    ) -> Result<Option<Vec<u8>>, StoreError> {
        validate_name("run_id", run_id)?;
        imp::get_automation_run_transcript(&self.backend, run_id)
    }

    /// 自动化域的全部行，给运行时启动时载入。
    pub fn automation_rows(&self) -> Result<AutomationRows, StoreError> {
        imp::automation_rows(&self.backend)
    }

    /// 只要自动化定义（按位置排），不带状态和 Run。
    pub fn automations(&self) -> Result<Vec<AutomationRecord>, StoreError> {
        imp::automations(&self.backend)
    }

    pub fn automation_run(&self, run_id: &str) -> Result<Option<AutomationRunRecord>, StoreError> {
        validate_name("run_id", run_id)?;
        imp::automation_run(&self.backend, run_id)
    }

    pub fn apply_automation_change(&self, change: &AutomationChange) -> Result<(), StoreError> {
        validate_automation_change(change)?;
        imp::apply_automation_change(&self.backend, change)
    }

    pub fn get_launch_snapshot(&self) -> Result<Option<LaunchSnapshot>, StoreError> {
        imp::get_launch_snapshot(&self.backend)
    }

    pub fn put_launch_snapshot(&self, snapshot: &LaunchSnapshot) -> Result<(), StoreError> {
        imp::put_launch_snapshot(&self.backend, snapshot)
    }

    /// 一段 provider 对话的名字。`profile_id` 为空表示没有 profile。
    pub fn history_title(
        &self,
        agent: &str,
        profile_id: &str,
        resume_id: &str,
    ) -> Result<Option<String>, StoreError> {
        imp::history_title(&self.backend, agent, profile_id, resume_id)
    }

    /// 某引擎、某 profile 下全部对话的名字：`resume_id` → 名字。
    pub fn history_titles(
        &self,
        agent: &str,
        profile_id: &str,
    ) -> Result<std::collections::BTreeMap<String, String>, StoreError> {
        imp::history_titles(&self.backend, agent, profile_id)
    }

    /// 所有引擎、所有 profile 的对话名字。
    pub fn all_history_titles(&self) -> Result<Vec<HistoryTitleRecord>, StoreError> {
        imp::all_history_titles(&self.backend)
    }

    /// 会话 id → 智能体定义 id。
    pub fn session_agent_definition_ids(
        &self,
    ) -> Result<std::collections::BTreeMap<String, String>, StoreError> {
        imp::session_agent_definition_ids(&self.backend)
    }

    /// 守护进程确认了一份可恢复的对话身份。行还不存在（这段对话还没进目录）时返回 `None`，
    /// 不建行。恢复身份是目录的一部分：真改了才推进版本，`changed` 时调用方要推送目录。
    pub fn remember_history_session_id(
        &self,
        session_id: &str,
        history_id: &str,
    ) -> Result<Option<WorkspaceDirectoryCommit>, StoreError> {
        imp::remember_history_session_id(&self.backend, session_id, history_id)
    }

    /// 读这份会话已经确认的对话身份。没有行、或还没确认过，都是 `None`。
    pub fn history_session_id(&self, session_id: &str) -> Result<Option<String>, StoreError> {
        imp::history_session_id(&self.backend, session_id)
    }

    /// 没有行、行在但还没确认、已经确认。恢复时这三件事要分开。
    pub fn stored_history_identity(
        &self,
        session_id: &str,
    ) -> Result<StoredHistoryIdentity, StoreError> {
        imp::stored_history_identity(&self.backend, session_id)
    }

    /// 守护进程明确放弃这份身份（历史文件已经读不出来）。客户端改这段对话时不能把它填回来。
    /// 真改了才推进版本，`changed` 时调用方要推送目录。
    pub fn clear_history_session_id(
        &self,
        session_id: &str,
    ) -> Result<WorkspaceDirectoryCommit, StoreError> {
        imp::clear_history_session_id(&self.backend, session_id)
    }

    pub fn agent_config(&self) -> Result<AgentConfig, StoreError> {
        imp::agent_config(&self.backend)
    }

    /// 在一个事务里写这次改了的偏好行，不碰 `agent_definition`。
    pub fn apply_agent_prefs_change(&self, change: &AgentPrefsChange) -> Result<(), StoreError> {
        imp::apply_agent_prefs_change(&self.backend, change)
    }

    pub fn insert_agent_definition(
        &self,
        record: &AgentDefinitionRecord,
    ) -> Result<(), StoreError> {
        imp::insert_agent_definition(&self.backend, record)
    }

    /// 在同一个 IMMEDIATE 事务里读-改-写一条智能体定义，返回提交后的行。
    ///
    /// GUI 与 smeltd（Control API / CLI）都会改定义；只提供这一条更新入口，避免任一方
    /// 拿事务外读到的旧整行回写。行不存在（已被别人删除）返回 `Ok(None)`，不会建行；
    /// `modify` 不得改 `id`，返回错误时整笔回滚。
    pub fn modify_agent_definition<E: From<StoreError>>(
        &self,
        id: &str,
        modify: impl FnOnce(&mut AgentDefinitionRecord) -> Result<(), E>,
    ) -> Result<Option<AgentDefinitionRecord>, E> {
        imp::modify_agent_definition(&self.backend, id, modify)
    }

    pub fn delete_agent_definition(&self, id: &str) -> Result<bool, StoreError> {
        imp::delete_agent_definition(&self.backend, id)
    }

    /// 智能体记忆：模型读了一次某条记忆。`scope` 见 [`memory_scope_for_agent`]。
    pub fn record_memory_read(
        &self,
        scope: &str,
        file_name: &str,
        now_ms: i64,
    ) -> Result<(), StoreError> {
        imp::record_memory_read(&self.backend, scope, file_name, now_ms)
    }

    /// 智能体记忆：一次成功写入的来源。
    pub fn record_memory_write(
        &self,
        scope: &str,
        file_name: &str,
        trust: MemoryTrust,
        reason: &str,
        session_id: &str,
        now_ms: i64,
    ) -> Result<(), StoreError> {
        imp::record_memory_write(
            &self.backend,
            scope,
            file_name,
            trust,
            reason,
            session_id,
            now_ms,
        )
    }

    /// 用户采纳一条记忆。没有来源行时插入 trusted；已有行（含仍标着 trusted
    /// 但文件已被外部改过的）刷新 `written_at_ms`。返回是否写入了行。
    pub fn approve_memory(
        &self,
        scope: &str,
        file_name: &str,
        now_ms: i64,
    ) -> Result<bool, StoreError> {
        imp::approve_memory(&self.backend, scope, file_name, now_ms)
    }

    /// 升级迁移：无来源记录的存量记忆是否已回填为 trusted。
    pub fn memory_legacy_trust_backfill_done(&self) -> Result<bool, StoreError> {
        imp::memory_legacy_trust_backfill_done(&self.backend)
    }

    /// 标记存量记忆信任回填已完成（幂等）。
    pub fn mark_memory_legacy_trust_backfill_done(&self, now_ms: i64) -> Result<(), StoreError> {
        imp::mark_memory_legacy_trust_backfill_done(&self.backend, now_ms)
    }

    /// 一条记忆的来源行。文件名按 ASCII 大小写不敏感匹配。
    pub fn get_memory_provenance(
        &self,
        scope: &str,
        file_name: &str,
    ) -> Result<Option<MemoryProvenanceRecord>, StoreError> {
        imp::get_memory_provenance(&self.backend, scope, file_name)
    }

    /// 把升级回填的来源行和哨兵放进同一个事务提交。
    pub fn commit_legacy_memory_backfill(
        &self,
        files: &[(String, String, i64)],
        reason: &str,
        session_id: &str,
        now_ms: i64,
    ) -> Result<(), StoreError> {
        imp::commit_legacy_memory_backfill(&self.backend, files, reason, session_id, now_ms)
    }

    /// 删掉一条记忆的元数据（文件已删，或同名重建时不该继承）。
    pub fn forget_memory(&self, scope: &str, file_name: &str) -> Result<(), StoreError> {
        imp::forget_memory(&self.backend, scope, file_name)
    }

    pub fn memory_meta(&self, scope: &str) -> Result<MemoryMetaSnapshot, StoreError> {
        imp::memory_meta(&self.backend, scope)
    }

    pub fn list_paired_devices(&self) -> Result<Vec<PairedDevice>, StoreError> {
        imp::list_paired_devices(&self.backend)
    }

    pub fn paired_device(&self, endpoint_id: &str) -> Result<Option<PairedDevice>, StoreError> {
        imp::paired_device(&self.backend, endpoint_id)
    }

    /// 配对成功：记进白名单。同一台设备重新配对就覆盖。
    pub fn put_paired_device(&self, device: &PairedDevice) -> Result<(), StoreError> {
        imp::put_paired_device(&self.backend, device)
    }

    /// 撤销。返回是否真有这台设备。
    pub fn delete_paired_device(&self, endpoint_id: &str) -> Result<bool, StoreError> {
        imp::delete_paired_device(&self.backend, endpoint_id)
    }

    pub fn touch_paired_device(&self, endpoint_id: &str, now_ms: i64) -> Result<(), StoreError> {
        imp::touch_paired_device(&self.backend, endpoint_id, now_ms)
    }

    /// 对端节点，按配对先后排。
    pub fn list_peer_nodes(&self) -> Result<Vec<PeerNodeRecord>, StoreError> {
        imp::list_peer_nodes(&self.backend)
    }

    pub fn peer_node(&self, runtime_id: &str) -> Result<Option<PeerNodeRecord>, StoreError> {
        imp::peer_node(&self.backend, runtime_id)
    }

    pub fn peer_node_by_endpoint(
        &self,
        endpoint_id: &str,
    ) -> Result<Option<PeerNodeRecord>, StoreError> {
        imp::peer_node_by_endpoint(&self.backend, endpoint_id)
    }

    /// 记下或覆盖一个对端。同一个运行时、或同一把密钥的旧记录先删掉（对方重装换了身份）。
    pub fn put_peer_node(&self, peer: &PeerNodeRecord) -> Result<(), StoreError> {
        imp::put_peer_node(&self.backend, peer)
    }

    /// 返回是否真有这个对端。
    pub fn delete_peer_node(&self, runtime_id: &str) -> Result<bool, StoreError> {
        imp::delete_peer_node(&self.backend, runtime_id)
    }

    /// 登记或更新一台已配对设备的推送。设备不在白名单里时什么都不写，返回 false。
    pub fn put_push_registration(
        &self,
        registration: &PushRegistration,
    ) -> Result<bool, StoreError> {
        imp::put_push_registration(&self.backend, registration)
    }

    /// 取消一台设备的推送登记。返回是否真有这条登记。
    pub fn delete_push_registration(&self, endpoint_id: &str) -> Result<bool, StoreError> {
        imp::delete_push_registration(&self.backend, endpoint_id)
    }

    pub fn list_push_registrations(&self) -> Result<Vec<PushRegistration>, StoreError> {
        imp::list_push_registrations(&self.backend)
    }

    pub fn published_sessions(&self) -> Result<Vec<PublishedSessionRecord>, StoreError> {
        imp::published_sessions(&self.backend)
    }

    /// 在一个事务里写改了的会话、删掉没了的，别的行不动。
    pub fn write_published_sessions(
        &self,
        upserts: &[PublishedSessionRecord],
        deletes: &[String],
    ) -> Result<(), StoreError> {
        imp::write_published_sessions(&self.backend, upserts, deletes)
    }

    pub fn get_remote_config_snapshot(&self) -> Result<Option<RemoteConfigSnapshot>, StoreError> {
        imp::get_remote_config_snapshot(&self.backend)
    }

    pub fn put_remote_config_snapshot(
        &self,
        snapshot: &RemoteConfigSnapshot,
    ) -> Result<(), StoreError> {
        imp::put_remote_config_snapshot(&self.backend, snapshot)
    }

    pub fn get_terminal_theme_snapshot(&self) -> Result<Option<TerminalThemeSnapshot>, StoreError> {
        imp::get_terminal_theme_snapshot(&self.backend)
    }

    pub fn put_terminal_theme_snapshot(
        &self,
        snapshot: &TerminalThemeSnapshot,
    ) -> Result<(), StoreError> {
        imp::put_terminal_theme_snapshot(&self.backend, snapshot)
    }

    pub fn quota_cache(&self) -> Result<Vec<QuotaCacheStatusRecord>, StoreError> {
        imp::quota_cache(&self.backend)
    }

    /// 整份替换额度缓存。
    pub fn put_quota_cache(&self, statuses: &[QuotaCacheStatusRecord]) -> Result<(), StoreError> {
        imp::put_quota_cache(&self.backend, statuses)
    }

    /// 改过默认值的额度账户。不在列表里的就是默认：开启、未被拒绝。
    pub fn quota_provider_prefs(&self) -> Result<Vec<QuotaProviderPref>, StoreError> {
        imp::quota_provider_prefs(&self.backend)
    }

    pub fn set_quota_provider_enabled(
        &self,
        provider_id: &str,
        enabled: bool,
    ) -> Result<(), StoreError> {
        imp::set_quota_provider_enabled(&self.backend, provider_id, enabled)
    }

    pub fn set_quota_keychain_denied(
        &self,
        provider_id: &str,
        denied: bool,
    ) -> Result<(), StoreError> {
        imp::set_quota_keychain_denied(&self.backend, provider_id, denied)
    }

    /// 模型目录由 Smelt 维护的 Pi 自定义 provider，按 id 排序。
    pub fn auto_model_providers(&self) -> Result<Vec<String>, StoreError> {
        imp::auto_model_providers(&self.backend)
    }

    pub fn put_auto_model_providers(&self, providers: &[String]) -> Result<(), StoreError> {
        imp::put_auto_model_providers(&self.backend, providers)
    }

    /// 全部群组、各群现在的成员和消息概况。
    pub fn agent_groups_overview(&self) -> Result<AgentGroupsOverview, StoreError> {
        imp::agent_groups_overview(&self.backend)
    }

    pub fn agent_group(&self, id: &str) -> Result<Option<AgentGroupRecord>, StoreError> {
        imp::agent_group(&self.backend, id)
    }

    pub fn insert_agent_group(&self, group: &AgentGroupRecord) -> Result<(), StoreError> {
        imp::insert_agent_group(&self.backend, group)
    }

    pub fn update_agent_group(
        &self,
        id: &str,
        patch: &AgentGroupPatch,
        now_ms: i64,
    ) -> Result<AgentGroupRecord, StoreError> {
        imp::update_agent_group(&self.backend, id, patch, now_ms)
    }

    /// 删群和它的消息，回删之前还在群里的成员。
    pub fn delete_agent_group(&self, id: &str) -> Result<Vec<AgentGroupMemberRecord>, StoreError> {
        imp::delete_agent_group(&self.backend, id)
    }

    pub fn agent_group_members(
        &self,
        group_id: &str,
        include_removed: bool,
    ) -> Result<Vec<AgentGroupMemberRecord>, StoreError> {
        imp::agent_group_members(&self.backend, group_id, include_removed)
    }

    pub fn agent_group_member(
        &self,
        id: &str,
    ) -> Result<Option<AgentGroupMemberRecord>, StoreError> {
        imp::agent_group_member(&self.backend, id)
    }

    pub fn agent_group_member_by_session(
        &self,
        group_id: &str,
        session_id: &str,
    ) -> Result<Option<AgentGroupMemberRecord>, StoreError> {
        imp::agent_group_member_by_session(&self.backend, group_id, session_id)
    }

    /// 加成员，回库里落下的那一行（投递游标从现在最新一条开始）。
    pub fn insert_agent_group_member(
        &self,
        member: &AgentGroupMemberRecord,
    ) -> Result<AgentGroupMemberRecord, StoreError> {
        imp::insert_agent_group_member(&self.backend, member)
    }

    pub fn update_agent_group_member(
        &self,
        id: &str,
        patch: &AgentGroupMemberPatch,
        now_ms: i64,
    ) -> Result<AgentGroupMemberRecord, StoreError> {
        imp::update_agent_group_member(&self.backend, id, patch, now_ms)
    }

    /// 移出成员：卸掉协调者，还没投出去的 `@` 记为跳过。
    pub fn remove_agent_group_member(
        &self,
        id: &str,
        now_ms: i64,
    ) -> Result<AgentGroupMemberRecord, StoreError> {
        imp::remove_agent_group_member(&self.backend, id, now_ms)
    }

    /// 追加消息和它的 `@`，序号接着排。同 id 已在时原样交回，第三项为 `false`。
    pub fn append_agent_group_message(
        &self,
        message: &NewAgentGroupMessage,
        mentions: &[NewAgentGroupMention],
    ) -> Result<(AgentGroupMessageRecord, Vec<AgentGroupMentionRecord>, bool), StoreError> {
        imp::append_agent_group_message(&self.backend, message, mentions)
    }

    pub fn agent_group_message(
        &self,
        id: &str,
    ) -> Result<Option<AgentGroupMessageRecord>, StoreError> {
        imp::agent_group_message(&self.backend, id)
    }

    /// 最近 `limit` 条，或 `before_seq` 之前的 `limit` 条，按序号从小到大。
    pub fn agent_group_messages(
        &self,
        group_id: &str,
        before_seq: Option<i64>,
        limit: usize,
    ) -> Result<Vec<AgentGroupMessageRecord>, StoreError> {
        imp::agent_group_messages(&self.backend, group_id, before_seq, limit)
    }

    /// `after_seq` 之后最近的 `limit` 条和更早没列出的条数。
    pub fn agent_group_messages_since(
        &self,
        group_id: &str,
        after_seq: i64,
        limit: usize,
    ) -> Result<AgentGroupMessagesSince, StoreError> {
        imp::agent_group_messages_since(&self.backend, group_id, after_seq, limit)
    }

    pub fn agent_group_mentions(
        &self,
        message_ids: &[String],
    ) -> Result<Vec<AgentGroupMentionRecord>, StoreError> {
        imp::agent_group_mentions(&self.backend, message_ids)
    }

    /// 给成员的下一封唤醒该列哪些消息；没有排队的 `@` 时回 `None`。
    pub fn agent_group_wake_plan(
        &self,
        member_id: &str,
    ) -> Result<Option<AgentGroupWakePlan>, StoreError> {
        imp::agent_group_wake_plan(&self.backend, member_id)
    }

    /// 用户上次发言之后，智能体发言里算数的 `@` 有几个。
    pub fn agent_group_hops_since_user(&self, group_id: &str) -> Result<u32, StoreError> {
        imp::agent_group_hops_since_user(&self.backend, group_id)
    }


    /// 一封唤醒结算：覆盖到的排队 `@` 记为送达（游标前进）或失败，回变了的消息 id。
    pub fn settle_agent_group_wake(
        &self,
        member_id: &str,
        up_to_seq: i64,
        failure: Option<&str>,
        now_ms: i64,
    ) -> Result<Vec<String>, StoreError> {
        imp::settle_agent_group_wake(&self.backend, member_id, up_to_seq, failure, now_ms)
    }

    /// 有排队的 `@`、所在群没暂停的成员。
    pub fn agent_group_members_awaiting_wake(
        &self,
    ) -> Result<Vec<AgentGroupMemberRecord>, StoreError> {
        imp::agent_group_members_awaiting_wake(&self.backend)
    }
}

fn validate_name(label: &str, value: &str) -> Result<(), StoreError> {
    if value.trim().is_empty() {
        Err(StoreError::empty_name(label))
    } else if value.as_bytes().contains(&0) {
        Err(StoreError::name_contains_nul(label))
    } else {
        Ok(())
    }
}

fn validate_automation_change(change: &AutomationChange) -> Result<(), StoreError> {
    for automation in &change.put_automations {
        validate_name("automation.id", &automation.id)?;
    }
    for run in &change.put_runs {
        validate_name("automation_run.id", &run.id)?;
        validate_name("automation_run.automation_id", &run.automation_id)?;
    }
    for state in &change.put_states {
        validate_name("automation_state.automation_id", &state.automation_id)?;
    }
    Ok(())
}

#[cfg(not(any(target_os = "ios", target_os = "android")))]
mod imp {
    use super::{OpenSource, STORE_SCHEMA_VERSION, StoreError};
    use rusqlite::{
        Connection, ErrorCode, OpenFlags, OptionalExtension, TransactionBehavior, params,
    };
    use std::path::{Path, PathBuf};
    use std::sync::atomic::{AtomicU64, Ordering};
    use std::sync::{Arc, Mutex, MutexGuard, OnceLock};
    use std::time::{Duration, Instant};

    const BUSY_TIMEOUT: Duration = Duration::from_secs(5);
    const BUSY_RETRY_DELAY: Duration = Duration::from_millis(10);

    const OPEN_EXISTING_FLAGS: OpenFlags =
        OpenFlags::SQLITE_OPEN_READ_WRITE.union(OpenFlags::SQLITE_OPEN_NO_MUTEX);
    const OPEN_CREATE_FLAGS: OpenFlags = OpenFlags::SQLITE_OPEN_READ_WRITE
        .union(OpenFlags::SQLITE_OPEN_CREATE)
        .union(OpenFlags::SQLITE_OPEN_NO_MUTEX);

    #[derive(Clone)]
    pub(super) struct Backend {
        path: std::path::PathBuf,
        connection: Arc<Mutex<Connection>>,
    }

    impl Backend {
        pub(super) fn open(path: &Path) -> Result<Self, StoreError> {
            open_backend(path, OpenMode::Existing)
        }

        pub(super) fn create(path: &Path) -> Result<Self, StoreError> {
            open_backend(path, OpenMode::CreateNew)
        }

        pub(super) fn open_or_create(path: &Path) -> Result<Self, StoreError> {
            open_backend(path, OpenMode::OpenOrCreate)
        }
    }

    /// 只读 user_version，不建库、不迁移、不改任何字节。
    /// 交接 tripwire 用：任何失败都给 None（=无信息，按可回滚处理）。
    pub(super) fn read_user_version(path: &Path) -> Option<u32> {
        let connection =
            Connection::open_with_flags(path, OpenFlags::SQLITE_OPEN_READ_ONLY).ok()?;
        connection
            .query_row("PRAGMA user_version", [], |row| row.get::<_, u32>(0))
            .ok()
    }

    #[derive(Clone, Copy)]
    enum OpenMode {
        Existing,
        CreateNew,
        OpenOrCreate,
    }

    fn open_backend(path: &Path, mode: OpenMode) -> Result<Backend, StoreError> {
        if matches!(mode, OpenMode::OpenOrCreate) {
            return open_or_create_backend(path);
        }
        let presence = super::inspect_database_presence(path);
        match (mode, presence) {
            (OpenMode::Existing, super::DatabasePresence::Ready) => open_existing_backend(path),
            (OpenMode::Existing, super::DatabasePresence::Absent) => {
                Err(super::missing_database_error(path))
            }
            (OpenMode::CreateNew, super::DatabasePresence::Absent) => create_new_backend(path),
            (OpenMode::CreateNew, super::DatabasePresence::Ready) => {
                Err(StoreError::AlreadyExists {
                    path: path.to_path_buf(),
                })
            }
            (_, super::DatabasePresence::OrphanSidecars) => Err(super::orphan_sidecar_error(path)),
            (OpenMode::OpenOrCreate, _) => unreachable!("open_or_create 走独立路径"),
        }
    }

    /// 并发首次建库不用等：建库方在旁边的临时文件里把 schema 建完，才挂到正式路径上
    /// （见 [`publish_new_database`]），正式路径上不会出现建了一半的库。抢输的一方拿到
    /// `AlreadyExists`，直接打开对方建好的那份。
    fn open_or_create_backend(path: &Path) -> Result<Backend, StoreError> {
        match super::inspect_database_presence(path) {
            super::DatabasePresence::Ready => open_existing_backend(path),
            super::DatabasePresence::Absent => match create_new_backend(path) {
                Err(StoreError::AlreadyExists { .. }) => open_existing_backend(path),
                other => other,
            },
            super::DatabasePresence::OrphanSidecars => Err(super::orphan_sidecar_error(path)),
        }
    }

    fn open_existing_backend(path: &Path) -> Result<Backend, StoreError> {
        let mut connection = open_connection(path, OPEN_EXISTING_FLAGS, false)?;
        initialize_schema(&mut connection, false, path)?;
        secure_sidecar_permissions(path);
        Ok(Backend {
            path: path.to_path_buf(),
            connection: Arc::new(Mutex::new(connection)),
        })
    }

    fn create_new_backend(path: &Path) -> Result<Backend, StoreError> {
        publish_new_database(path)?;
        open_existing_backend(path)
    }

    /// 在同目录的临时文件里建好当前 schema，再用硬链接挂到 `path`。
    ///
    /// 直接在 `path` 上建库时，从 SQLite 创建空文件到建库方拿到写锁之间有一段空窗：别的
    /// 进程这时把路径看成已有库，打开后只看到空 schema，又不许 bootstrap，只能报
    /// `UninitializedDatabase` 或者反复重试。硬链接不覆盖已有文件，`path` 一出现就是建完的库；
    /// 已经有人挂上了就报 `AlreadyExists`。临时库关闭时 SQLite 把 WAL checkpoint 回主文件并
    /// 删掉 sidecar，挂上去的只有一个完整的主文件。
    fn publish_new_database(path: &Path) -> Result<(), StoreError> {
        let file_name = path
            .file_name()
            .and_then(|name| name.to_str())
            .unwrap_or(super::DATABASE_FILE_NAME);
        // 同进程的线程共享 pid。墙钟分辨率经常粗于 1ns，同时放行时会读到同一个
        // 纳秒值，于是两个线程建、硬链接、删除同一个临时文件：Unix 上 hard_link
        // 得到 NotFound，Windows 上两个连接抢 checkpoint 得到 busy。序号在进程内
        // 单调递增，同一次并发不再靠时钟错开。时间戳仍留着，是为了进程崩溃留下的
        // 临时文件在 pid 被复用后不会被下一次建库重新打开。
        static CREATING_SEQ: AtomicU64 = AtomicU64::new(0);
        let seq = CREATING_SEQ.fetch_add(1, Ordering::Relaxed);
        let nanos = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .map(|elapsed| elapsed.as_nanos())
            .unwrap_or_default();
        let staging = path.with_file_name(format!(
            "{file_name}.creating-{}-{seq}-{nanos}",
            std::process::id()
        ));
        let built = (|| {
            let mut connection = open_connection(&staging, OPEN_CREATE_FLAGS, true)?;
            initialize_schema(&mut connection, true, &staging)?;
            // 挂上去的必须是自足的主文件：硬链接只带走主文件，内容还留在 `-wal` 里的话，
            // 对方打开看到的是空 schema。关闭时的 checkpoint 拿不到锁会悄悄跳过（Windows
            // CI 上撞见过），这里显式做完并核对。库保持 WAL：要是退回 DELETE 再挂上去，
            // 每个打开方都得抢排它锁切回 WAL，并发首次打开会撞 `database is locked`。
            let (busy, log, checkpointed): (i64, i64, i64) =
                connection.query_row("PRAGMA wal_checkpoint(TRUNCATE)", [], |row| {
                    Ok((row.get(0)?, row.get(1)?, row.get(2)?))
                })?;
            if busy != 0 || (log != -1 && log != checkpointed) {
                return Err(std::io::Error::other(format!(
                    "The new database couldn't checkpoint its WAL into the main file (busy={busy} log={log} checkpointed={checkpointed})"
                ))
                .into());
            }
            connection
                .close()
                .map_err(|(_, error)| StoreError::from(error))?;
            set_owner_only(&staging)
        })();
        let published = built.and_then(|()| match std::fs::hard_link(&staging, path) {
            Ok(()) => Ok(()),
            Err(error) if error.kind() == std::io::ErrorKind::AlreadyExists => {
                Err(StoreError::AlreadyExists {
                    path: path.to_path_buf(),
                })
            }
            Err(error) => Err(error.into()),
        });
        // 挂上了的话正式路径是另一个目录项，删临时名不影响它。
        let _ = std::fs::remove_file(&staging);
        for suffix in ["-wal", "-shm", "-journal"] {
            let _ = std::fs::remove_file(super::database_sidecar_path(&staging, suffix));
        }
        published
    }

    fn lock_connection(backend: &Backend) -> Result<MutexGuard<'_, Connection>, StoreError> {
        backend
            .connection
            .lock()
            .map_err(|_| StoreError::ConnectionPoisoned {
                path: backend.path.clone(),
            })
    }

    fn read<T>(
        backend: &Backend,
        read: impl FnOnce(&Connection) -> Result<T, StoreError>,
    ) -> Result<T, StoreError> {
        let connection = lock_connection(backend)?;
        read(&connection)
    }

    fn write<T>(
        backend: &Backend,
        write: impl FnOnce(&rusqlite::Transaction<'_>) -> Result<T, StoreError>,
    ) -> Result<T, StoreError> {
        let mut connection = lock_connection(backend)?;
        let transaction = connection.transaction_with_behavior(TransactionBehavior::Immediate)?;
        let result = write(&transaction)?;
        transaction.commit()?;
        secure_sidecar_permissions(&backend.path);
        Ok(result)
    }

    pub(super) fn runtime_id(backend: &Backend) -> Result<Option<String>, StoreError> {
        read(backend, crate::config::read_runtime_id)
    }

    pub(super) fn checkpoint_wal_truncate(backend: &Backend) -> Result<(), StoreError> {
        let connection = lock_connection(backend)?;
        connection.execute_batch("PRAGMA wal_checkpoint(TRUNCATE);")?;
        Ok(())
    }

    pub(super) fn put_runtime_id(backend: &Backend, runtime_id: &str) -> Result<(), StoreError> {
        write(backend, |transaction| {
            crate::config::write_runtime_id(transaction, runtime_id)
        })
    }

    pub(super) fn workspace_catalog_revision(backend: &Backend) -> Result<u64, StoreError> {
        read(backend, crate::config::read_workspace_catalog_revision)
    }

    pub(super) fn workspace_directory(
        backend: &Backend,
    ) -> Result<(super::WorkspaceCatalogVersion, super::WorkspaceSnapshot), StoreError> {
        read(backend, |connection| {
            let version = crate::config::read_workspace_catalog_version(connection)?;
            let snapshot = crate::workspace::read_workspace_snapshot(connection)?;
            Ok((version, snapshot.unwrap_or_default()))
        })
    }

    /// 单条改动的公共部分：改了才推进版本。
    fn write_directory<T>(
        backend: &Backend,
        change: impl FnOnce(&rusqlite::Transaction<'_>) -> Result<(bool, T), StoreError>,
    ) -> Result<(super::WorkspaceDirectoryCommit, T), StoreError> {
        write(backend, |transaction| {
            let (changed, value) = change(transaction)?;
            let revision = if changed {
                crate::config::bump_workspace_catalog_revision(transaction)?
            } else {
                crate::config::read_workspace_catalog_revision(transaction)?
            };
            Ok((super::WorkspaceDirectoryCommit { revision, changed }, value))
        })
    }

    pub(super) fn create_workspace_conversation(
        backend: &Backend,
        conversation: &super::WorkspaceSessionRecord,
    ) -> Result<super::WorkspaceDirectoryCommit, StoreError> {
        write_directory(backend, |transaction| {
            Ok((
                crate::workspace::create_conversation(transaction, conversation)?,
                (),
            ))
        })
        .map(|(commit, ())| commit)
    }

    pub(super) fn update_workspace_conversation(
        backend: &Backend,
        conversation: &super::WorkspaceSessionRecord,
    ) -> Result<super::WorkspaceDirectoryCommit, StoreError> {
        write_directory(backend, |transaction| {
            Ok((
                crate::workspace::update_conversation(transaction, conversation)?,
                (),
            ))
        })
        .map(|(commit, ())| commit)
    }

    pub(super) fn delete_workspace_conversation(
        backend: &Backend,
        id: &str,
    ) -> Result<
        (
            super::WorkspaceDirectoryCommit,
            Option<super::WorkspaceSessionRecord>,
        ),
        StoreError,
    > {
        write_directory(backend, |transaction| {
            let removed = crate::workspace::delete_conversation(transaction, id)?;
            Ok((removed.is_some(), removed))
        })
    }

    pub(super) fn open_workspace_project(
        backend: &Backend,
        root: &str,
    ) -> Result<super::WorkspaceDirectoryCommit, StoreError> {
        write_directory(backend, |transaction| {
            Ok((crate::workspace::open_project(transaction, root)?, ()))
        })
        .map(|(commit, ())| commit)
    }

    pub(super) fn close_workspace_project(
        backend: &Backend,
        root: &str,
    ) -> Result<super::WorkspaceDirectoryCommit, StoreError> {
        write_directory(backend, |transaction| {
            Ok((crate::workspace::close_project(transaction, root)?, ()))
        })
        .map(|(commit, ())| commit)
    }

    pub(super) fn set_workspace_project_repositories(
        backend: &Backend,
        project_root: &str,
        repositories: &[super::WorkspaceProjectRepositoryRecord],
    ) -> Result<super::WorkspaceDirectoryCommit, StoreError> {
        write_workspace(backend, |transaction| {
            crate::workspace::set_project_repositories(transaction, project_root, repositories)
        })
    }

    pub(super) fn project_repositories_initialized(
        backend: &Backend,
        root: &str,
    ) -> Result<bool, StoreError> {
        read(backend, |connection| {
            Ok(connection.query_row(
                "SELECT EXISTS(SELECT 1 FROM project_repository_catalog WHERE project_root = ?1)",
                [root],
                |row| row.get(0),
            )?)
        })
    }

    pub(super) fn create_workspace_workset(
        backend: &Backend,
        workset: &super::WorkspaceWorksetRecord,
    ) -> Result<super::WorkspaceDirectoryCommit, StoreError> {
        write_workspace(backend, |transaction| {
            crate::workspace::create_workset(transaction, workset)
        })
    }

    pub(super) fn rename_workspace_workset(
        backend: &Backend,
        workset: &super::WorkspaceWorksetRecord,
    ) -> Result<super::WorkspaceDirectoryCommit, StoreError> {
        write_workspace(backend, |transaction| {
            crate::workspace::rename_workset(transaction, workset)
        })
    }

    pub(super) fn delete_workspace_workset(
        backend: &Backend,
        id: &str,
    ) -> Result<super::WorkspaceDirectoryCommit, StoreError> {
        write_workspace(backend, |transaction| {
            crate::workspace::delete_workset(transaction, id)
        })
    }

    pub(super) fn rename_workspace_acp_conversation(
        backend: &Backend,
        sid: &str,
        title: Option<&str>,
    ) -> Result<super::WorkspaceDirectoryCommit, StoreError> {
        write_workspace(backend, |transaction| {
            crate::workspace::rename_acp_conversation(transaction, sid, title)
        })
    }

    /// 一次只改名字的目录改动：真改了才推进版本号。
    pub(super) fn write_workspace(
        backend: &Backend,
        change: impl FnOnce(&rusqlite::Transaction<'_>) -> Result<bool, StoreError>,
    ) -> Result<super::WorkspaceDirectoryCommit, StoreError> {
        write_directory(backend, |transaction| Ok((change(transaction)?, ())))
            .map(|(commit, ())| commit)
    }

    pub(super) fn history_agent_binding(
        backend: &Backend,
        agent: &str,
        profile_id: &str,
        resume_id: &str,
    ) -> Result<Option<String>, StoreError> {
        read(backend, |connection| {
            crate::history::read_history_agent_binding(connection, agent, profile_id, resume_id)
        })
    }

    pub(super) fn history_agent_bindings(
        backend: &Backend,
        agent: &str,
        profile_id: &str,
    ) -> Result<std::collections::BTreeMap<String, String>, StoreError> {
        read(backend, |connection| {
            crate::history::read_history_agent_bindings(connection, agent, profile_id)
        })
    }

    pub(super) fn default_conversation_agent(
        backend: &Backend,
    ) -> Result<Option<String>, StoreError> {
        read(backend, crate::config::read_default_conversation_agent)
    }

    pub(super) fn put_default_conversation_agent(
        backend: &Backend,
        agent_definition_id: Option<&str>,
    ) -> Result<(), StoreError> {
        write(backend, |transaction| {
            crate::config::write_default_conversation_agent(transaction, agent_definition_id)
        })
    }

    pub(super) fn new_session_pins(backend: &Backend) -> Result<Vec<String>, StoreError> {
        read(backend, crate::config::read_new_session_pins)
    }

    pub(super) fn put_new_session_pins(
        backend: &Backend,
        pins: &[String],
    ) -> Result<(), StoreError> {
        write(backend, |transaction| {
            crate::config::write_new_session_pins(transaction, pins)
        })
    }

    pub(super) fn memory_settings(
        backend: &Backend,
    ) -> Result<super::MemorySettingsRecord, StoreError> {
        read(backend, crate::config::read_memory_settings)
    }

    pub(super) fn modify_memory_settings<E: From<StoreError>>(
        backend: &Backend,
        modify: impl FnOnce(&mut super::MemorySettingsRecord) -> Result<(), E>,
    ) -> Result<super::MemorySettingsRecord, E> {
        let mut connection = lock_connection(backend)?;
        let transaction = connection
            .transaction_with_behavior(TransactionBehavior::Immediate)
            .map_err(StoreError::from)?;
        let mut record = crate::config::read_memory_settings(&transaction)?;
        modify(&mut record)?;
        crate::config::write_memory_settings(&transaction, &record)?;
        transaction.commit().map_err(StoreError::from)?;
        secure_sidecar_permissions(&backend.path);
        Ok(record)
    }

    pub(super) fn auto_model_providers(backend: &Backend) -> Result<Vec<String>, StoreError> {
        read(backend, |connection| {
            crate::config::read_auto_model_providers(connection)
        })
    }

    pub(super) fn put_auto_model_providers(
        backend: &Backend,
        providers: &[String],
    ) -> Result<(), StoreError> {
        write(backend, |transaction| {
            crate::config::write_auto_model_providers(transaction, providers)
        })
    }

    pub(super) fn put_automation_run_transcript(
        backend: &Backend,
        run_id: &str,
        entries_json: &[u8],
    ) -> Result<(), StoreError> {
        let mut connection = lock_connection(backend)?;
        let transaction = connection.transaction_with_behavior(TransactionBehavior::Immediate)?;
        transaction.execute(
            "INSERT INTO automation_run_transcript(run_id, entries_json, updated_at_ms)
                 VALUES (?1, ?2, ?3)
                 ON CONFLICT(run_id) DO UPDATE SET
                   entries_json = excluded.entries_json,
                   updated_at_ms = excluded.updated_at_ms",
            params![run_id, entries_json, now_ms()],
        )?;
        transaction.commit()?;
        secure_sidecar_permissions(&backend.path);
        Ok(())
    }

    pub(super) fn get_automation_run_transcript(
        backend: &Backend,
        run_id: &str,
    ) -> Result<Option<Vec<u8>>, StoreError> {
        let connection = lock_connection(backend)?;
        connection
            .query_row(
                "SELECT entries_json FROM automation_run_transcript WHERE run_id = ?1",
                params![run_id],
                |row| row.get(0),
            )
            .optional()
            .map_err(StoreError::from)
    }

    pub(super) fn automation_rows(backend: &Backend) -> Result<super::AutomationRows, StoreError> {
        let connection = lock_connection(backend)?;
        crate::automation::read_automation_rows(&connection)
    }

    pub(super) fn automations(
        backend: &Backend,
    ) -> Result<Vec<super::AutomationRecord>, StoreError> {
        let connection = lock_connection(backend)?;
        crate::automation::read_automations(&connection)
    }

    pub(super) fn automation_run(
        backend: &Backend,
        run_id: &str,
    ) -> Result<Option<super::AutomationRunRecord>, StoreError> {
        let connection = lock_connection(backend)?;
        crate::automation::read_automation_run(&connection, run_id)
    }

    pub(super) fn apply_automation_change(
        backend: &Backend,
        change: &super::AutomationChange,
    ) -> Result<(), StoreError> {
        let mut connection = lock_connection(backend)?;
        let transaction = connection.transaction_with_behavior(TransactionBehavior::Immediate)?;
        crate::automation::apply_automation_change(&transaction, change)?;
        transaction.commit()?;
        secure_sidecar_permissions(&backend.path);
        Ok(())
    }

    pub(super) fn get_launch_snapshot(
        backend: &Backend,
    ) -> Result<Option<super::LaunchSnapshot>, StoreError> {
        let connection = lock_connection(backend)?;
        crate::launch::read_launch_snapshot(&connection)
    }

    pub(super) fn put_launch_snapshot(
        backend: &Backend,
        snapshot: &super::LaunchSnapshot,
    ) -> Result<(), StoreError> {
        let mut connection = lock_connection(backend)?;
        let transaction = connection.transaction_with_behavior(TransactionBehavior::Immediate)?;
        crate::launch::write_launch_snapshot(&transaction, snapshot)?;
        transaction.commit()?;
        secure_sidecar_permissions(&backend.path);
        Ok(())
    }

    pub(super) fn history_title(
        backend: &Backend,
        agent: &str,
        profile_id: &str,
        resume_id: &str,
    ) -> Result<Option<String>, StoreError> {
        read(backend, |connection| {
            crate::history::read_history_title(connection, agent, profile_id, resume_id)
        })
    }

    pub(super) fn history_titles(
        backend: &Backend,
        agent: &str,
        profile_id: &str,
    ) -> Result<std::collections::BTreeMap<String, String>, StoreError> {
        read(backend, |connection| {
            crate::history::read_history_titles(connection, agent, profile_id)
        })
    }

    pub(super) fn all_history_titles(
        backend: &Backend,
    ) -> Result<Vec<super::HistoryTitleRecord>, StoreError> {
        read(backend, crate::history::read_all_history_titles)
    }

    pub(super) fn session_agent_definition_ids(
        backend: &Backend,
    ) -> Result<std::collections::BTreeMap<String, String>, StoreError> {
        let connection = lock_connection(backend)?;
        crate::workspace::read_session_agent_definition_ids(&connection)
    }

    pub(super) fn remember_history_session_id(
        backend: &Backend,
        session_id: &str,
        history_id: &str,
    ) -> Result<Option<super::WorkspaceDirectoryCommit>, StoreError> {
        write_directory(backend, |transaction| {
            let remembered =
                crate::workspace::remember_history_session_id(transaction, session_id, history_id)?;
            Ok((remembered == Some(true), remembered.is_some()))
        })
        .map(|(commit, row_exists)| row_exists.then_some(commit))
    }

    pub(super) fn history_session_id(
        backend: &Backend,
        session_id: &str,
    ) -> Result<Option<String>, StoreError> {
        let connection = lock_connection(backend)?;
        crate::workspace::history_session_id(&connection, session_id)
    }

    pub(super) fn stored_history_identity(
        backend: &Backend,
        session_id: &str,
    ) -> Result<super::StoredHistoryIdentity, StoreError> {
        let connection = lock_connection(backend)?;
        crate::workspace::stored_history_identity(&connection, session_id)
    }

    pub(super) fn clear_history_session_id(
        backend: &Backend,
        session_id: &str,
    ) -> Result<super::WorkspaceDirectoryCommit, StoreError> {
        write_directory(backend, |transaction| {
            Ok((
                crate::workspace::clear_history_session_id(transaction, session_id)?,
                (),
            ))
        })
        .map(|(commit, ())| commit)
    }

    pub(super) fn agent_config(backend: &Backend) -> Result<super::AgentConfig, StoreError> {
        read(backend, crate::catalog::read_agent_config)
    }

    pub(super) fn apply_agent_prefs_change(
        backend: &Backend,
        change: &super::AgentPrefsChange,
    ) -> Result<(), StoreError> {
        write(backend, |transaction| {
            crate::catalog::apply_agent_prefs_change(transaction, change)
        })
    }

    pub(super) fn insert_agent_definition(
        backend: &Backend,
        record: &super::AgentDefinitionRecord,
    ) -> Result<(), StoreError> {
        let mut connection = lock_connection(backend)?;
        let transaction = connection.transaction_with_behavior(TransactionBehavior::Immediate)?;
        crate::catalog::insert_agent_definition(&transaction, record)?;
        transaction.commit()?;
        secure_sidecar_permissions(&backend.path);
        Ok(())
    }

    pub(super) fn modify_agent_definition<E: From<StoreError>>(
        backend: &Backend,
        id: &str,
        modify: impl FnOnce(&mut super::AgentDefinitionRecord) -> Result<(), E>,
    ) -> Result<Option<super::AgentDefinitionRecord>, E> {
        let mut connection = lock_connection(backend)?;
        let transaction = connection
            .transaction_with_behavior(TransactionBehavior::Immediate)
            .map_err(StoreError::from)?;
        let Some(mut record) = crate::catalog::query_agent_definition(&transaction, id)? else {
            return Ok(None);
        };
        modify(&mut record)?;
        if record.id != id {
            return Err(StoreError::AgentDefinitionIdChanged {
                from: id.to_string(),
                to: record.id,
            }
            .into());
        }
        crate::catalog::update_agent_definition(&transaction, &record)?;
        transaction.commit().map_err(StoreError::from)?;
        secure_sidecar_permissions(&backend.path);
        Ok(Some(record))
    }

    pub(super) fn delete_agent_definition(backend: &Backend, id: &str) -> Result<bool, StoreError> {
        let mut connection = lock_connection(backend)?;
        let transaction = connection.transaction_with_behavior(TransactionBehavior::Immediate)?;
        let changed = crate::catalog::delete_agent_definition(&transaction, id)?;
        if changed {
            // 记忆跟着智能体走：定义删了，它的记忆元数据一起删。
            crate::memory::forget_scope(&transaction, &super::memory_scope_for_agent(id))?;
        }
        transaction.commit()?;
        secure_sidecar_permissions(&backend.path);
        Ok(changed)
    }

    pub(super) fn record_memory_read(
        backend: &Backend,
        scope: &str,
        file_name: &str,
        now_ms: i64,
    ) -> Result<(), StoreError> {
        write(backend, |transaction| {
            crate::memory::record_read(transaction, scope, file_name, now_ms)
        })
    }

    pub(super) fn record_memory_write(
        backend: &Backend,
        scope: &str,
        file_name: &str,
        trust: super::MemoryTrust,
        reason: &str,
        session_id: &str,
        now_ms: i64,
    ) -> Result<(), StoreError> {
        write(backend, |transaction| {
            crate::memory::record_write(
                transaction,
                scope,
                file_name,
                trust,
                reason,
                session_id,
                now_ms,
            )
        })
    }

    pub(super) fn approve_memory(
        backend: &Backend,
        scope: &str,
        file_name: &str,
        now_ms: i64,
    ) -> Result<bool, StoreError> {
        write(backend, |transaction| {
            crate::memory::approve(transaction, scope, file_name, now_ms)
        })
    }

    pub(super) fn get_memory_provenance(
        backend: &Backend,
        scope: &str,
        file_name: &str,
    ) -> Result<Option<super::MemoryProvenanceRecord>, StoreError> {
        let connection = lock_connection(backend)?;
        crate::memory::get_provenance(&connection, scope, file_name)
    }

    pub(super) fn commit_legacy_memory_backfill(
        backend: &Backend,
        files: &[(String, String, i64)],
        reason: &str,
        session_id: &str,
        now_ms: i64,
    ) -> Result<(), StoreError> {
        write(backend, |transaction| {
            crate::memory::commit_legacy_backfill(transaction, files, reason, session_id, now_ms)
        })
    }

    pub(super) fn memory_legacy_trust_backfill_done(backend: &Backend) -> Result<bool, StoreError> {
        let connection = lock_connection(backend)?;
        crate::memory::legacy_trust_backfill_done(&connection)
    }

    pub(super) fn mark_memory_legacy_trust_backfill_done(
        backend: &Backend,
        now_ms: i64,
    ) -> Result<(), StoreError> {
        write(backend, |transaction| {
            crate::memory::mark_legacy_trust_backfill_done(transaction, now_ms)
        })
    }

    pub(super) fn forget_memory(
        backend: &Backend,
        scope: &str,
        file_name: &str,
    ) -> Result<(), StoreError> {
        write(backend, |transaction| {
            crate::memory::forget(transaction, scope, file_name)
        })
    }

    pub(super) fn memory_meta(
        backend: &Backend,
        scope: &str,
    ) -> Result<super::MemoryMetaSnapshot, StoreError> {
        let connection = lock_connection(backend)?;
        crate::memory::read_meta(&connection, scope)
    }

    pub(super) fn list_paired_devices(
        backend: &Backend,
    ) -> Result<Vec<super::PairedDevice>, StoreError> {
        let connection = lock_connection(backend)?;
        crate::devices::list(&connection)
    }

    pub(super) fn paired_device(
        backend: &Backend,
        endpoint_id: &str,
    ) -> Result<Option<super::PairedDevice>, StoreError> {
        let connection = lock_connection(backend)?;
        crate::devices::get(&connection, endpoint_id)
    }

    pub(super) fn put_paired_device(
        backend: &Backend,
        device: &super::PairedDevice,
    ) -> Result<(), StoreError> {
        write(backend, |transaction| {
            crate::devices::put(transaction, device)
        })
    }

    pub(super) fn delete_paired_device(
        backend: &Backend,
        endpoint_id: &str,
    ) -> Result<bool, StoreError> {
        write(backend, |transaction| {
            crate::devices::delete(transaction, endpoint_id)
        })
    }

    pub(super) fn agent_groups_overview(
        backend: &Backend,
    ) -> Result<super::AgentGroupsOverview, StoreError> {
        read(backend, |connection| crate::groups::overview(connection))
    }

    pub(super) fn agent_group(
        backend: &Backend,
        id: &str,
    ) -> Result<Option<super::AgentGroupRecord>, StoreError> {
        read(backend, |connection| crate::groups::get(connection, id))
    }

    pub(super) fn insert_agent_group(
        backend: &Backend,
        group: &super::AgentGroupRecord,
    ) -> Result<(), StoreError> {
        write(backend, |transaction| {
            crate::groups::insert(transaction, group)
        })
    }

    pub(super) fn update_agent_group(
        backend: &Backend,
        id: &str,
        patch: &super::AgentGroupPatch,
        now_ms: i64,
    ) -> Result<super::AgentGroupRecord, StoreError> {
        write(backend, |transaction| {
            crate::groups::update(transaction, id, patch, now_ms)
        })
    }

    pub(super) fn delete_agent_group(
        backend: &Backend,
        id: &str,
    ) -> Result<Vec<super::AgentGroupMemberRecord>, StoreError> {
        write(backend, |transaction| {
            crate::groups::delete(transaction, id)
        })
    }

    pub(super) fn agent_group_members(
        backend: &Backend,
        group_id: &str,
        include_removed: bool,
    ) -> Result<Vec<super::AgentGroupMemberRecord>, StoreError> {
        read(backend, |connection| {
            crate::groups::members_of(connection, group_id, include_removed)
        })
    }

    pub(super) fn agent_group_member(
        backend: &Backend,
        id: &str,
    ) -> Result<Option<super::AgentGroupMemberRecord>, StoreError> {
        read(backend, |connection| {
            crate::groups::member_by_id(connection, id)
        })
    }

    pub(super) fn agent_group_member_by_session(
        backend: &Backend,
        group_id: &str,
        session_id: &str,
    ) -> Result<Option<super::AgentGroupMemberRecord>, StoreError> {
        read(backend, |connection| {
            crate::groups::member_by_session(connection, group_id, session_id)
        })
    }

    pub(super) fn insert_agent_group_member(
        backend: &Backend,
        member: &super::AgentGroupMemberRecord,
    ) -> Result<super::AgentGroupMemberRecord, StoreError> {
        write(backend, |transaction| {
            crate::groups::insert_member(transaction, member)
        })
    }

    pub(super) fn update_agent_group_member(
        backend: &Backend,
        id: &str,
        patch: &super::AgentGroupMemberPatch,
        now_ms: i64,
    ) -> Result<super::AgentGroupMemberRecord, StoreError> {
        write(backend, |transaction| {
            crate::groups::update_member(transaction, id, patch, now_ms)
        })
    }

    pub(super) fn remove_agent_group_member(
        backend: &Backend,
        id: &str,
        now_ms: i64,
    ) -> Result<super::AgentGroupMemberRecord, StoreError> {
        write(backend, |transaction| {
            crate::groups::remove_member(transaction, id, now_ms)
        })
    }

    pub(super) fn append_agent_group_message(
        backend: &Backend,
        message: &super::NewAgentGroupMessage,
        mentions: &[super::NewAgentGroupMention],
    ) -> Result<
        (
            super::AgentGroupMessageRecord,
            Vec<super::AgentGroupMentionRecord>,
            bool,
        ),
        StoreError,
    > {
        write(backend, |transaction| {
            crate::groups::append_message(transaction, message, mentions)
        })
    }

    pub(super) fn agent_group_message(
        backend: &Backend,
        id: &str,
    ) -> Result<Option<super::AgentGroupMessageRecord>, StoreError> {
        read(backend, |connection| {
            crate::groups::message_by_id(connection, id)
        })
    }

    pub(super) fn agent_group_messages(
        backend: &Backend,
        group_id: &str,
        before_seq: Option<i64>,
        limit: usize,
    ) -> Result<Vec<super::AgentGroupMessageRecord>, StoreError> {
        read(backend, |connection| {
            crate::groups::messages(connection, group_id, before_seq, limit)
        })
    }

    pub(super) fn agent_group_messages_since(
        backend: &Backend,
        group_id: &str,
        after_seq: i64,
        limit: usize,
    ) -> Result<super::AgentGroupMessagesSince, StoreError> {
        read(backend, |connection| {
            crate::groups::messages_since(connection, group_id, after_seq, limit)
        })
    }

    pub(super) fn agent_group_mentions(
        backend: &Backend,
        message_ids: &[String],
    ) -> Result<Vec<super::AgentGroupMentionRecord>, StoreError> {
        read(backend, |connection| {
            crate::groups::mentions_of(connection, message_ids)
        })
    }

    pub(super) fn agent_group_wake_plan(
        backend: &Backend,
        member_id: &str,
    ) -> Result<Option<super::AgentGroupWakePlan>, StoreError> {
        read(backend, |connection| {
            crate::groups::wake_plan(connection, member_id)
        })
    }

    pub(super) fn agent_group_hops_since_user(
        backend: &Backend,
        group_id: &str,
    ) -> Result<u32, StoreError> {
        read(backend, |connection| {
            crate::groups::hops_since_user(connection, group_id)
        })
    }


    pub(super) fn settle_agent_group_wake(
        backend: &Backend,
        member_id: &str,
        up_to_seq: i64,
        failure: Option<&str>,
        now_ms: i64,
    ) -> Result<Vec<String>, StoreError> {
        write(backend, |transaction| {
            crate::groups::settle_wake(transaction, member_id, up_to_seq, failure, now_ms)
        })
    }

    pub(super) fn agent_group_members_awaiting_wake(
        backend: &Backend,
    ) -> Result<Vec<super::AgentGroupMemberRecord>, StoreError> {
        read(backend, |connection| {
            crate::groups::members_awaiting_wake(connection)
        })
    }

    pub(super) fn list_peer_nodes(
        backend: &Backend,
    ) -> Result<Vec<super::PeerNodeRecord>, StoreError> {
        let connection = lock_connection(backend)?;
        crate::peers::list(&connection)
    }

    pub(super) fn peer_node(
        backend: &Backend,
        runtime_id: &str,
    ) -> Result<Option<super::PeerNodeRecord>, StoreError> {
        let connection = lock_connection(backend)?;
        crate::peers::get(&connection, "runtime_id", runtime_id)
    }

    pub(super) fn peer_node_by_endpoint(
        backend: &Backend,
        endpoint_id: &str,
    ) -> Result<Option<super::PeerNodeRecord>, StoreError> {
        let connection = lock_connection(backend)?;
        crate::peers::get(&connection, "endpoint_id", endpoint_id)
    }

    pub(super) fn put_peer_node(
        backend: &Backend,
        peer: &super::PeerNodeRecord,
    ) -> Result<(), StoreError> {
        write(backend, |transaction| crate::peers::put(transaction, peer))
    }

    pub(super) fn delete_peer_node(
        backend: &Backend,
        runtime_id: &str,
    ) -> Result<bool, StoreError> {
        write(backend, |transaction| {
            crate::peers::delete(transaction, runtime_id)
        })
    }

    pub(super) fn touch_paired_device(
        backend: &Backend,
        endpoint_id: &str,
        now_ms: i64,
    ) -> Result<(), StoreError> {
        write(backend, |transaction| {
            crate::devices::touch(transaction, endpoint_id, now_ms)
        })
    }

    pub(super) fn put_push_registration(
        backend: &Backend,
        registration: &super::PushRegistration,
    ) -> Result<bool, StoreError> {
        write(backend, |transaction| {
            crate::push::put(transaction, registration)
        })
    }

    pub(super) fn delete_push_registration(
        backend: &Backend,
        endpoint_id: &str,
    ) -> Result<bool, StoreError> {
        write(backend, |transaction| {
            crate::push::delete(transaction, endpoint_id)
        })
    }

    pub(super) fn list_push_registrations(
        backend: &Backend,
    ) -> Result<Vec<super::PushRegistration>, StoreError> {
        let connection = lock_connection(backend)?;
        crate::push::list(&connection)
    }

    pub(super) fn published_sessions(
        backend: &Backend,
    ) -> Result<Vec<super::PublishedSessionRecord>, StoreError> {
        read(backend, crate::catalog::read_published_sessions)
    }

    pub(super) fn write_published_sessions(
        backend: &Backend,
        upserts: &[super::PublishedSessionRecord],
        deletes: &[String],
    ) -> Result<(), StoreError> {
        write(backend, |transaction| {
            crate::catalog::write_published_sessions(transaction, upserts, deletes)
        })
    }

    fn get_config<T>(
        backend: &Backend,
        read: impl FnOnce(&rusqlite::Connection) -> Result<Option<T>, StoreError>,
    ) -> Result<Option<T>, StoreError> {
        let connection = lock_connection(backend)?;
        read(&connection)
    }

    fn put_config<T>(
        backend: &Backend,
        snapshot: &T,
        write: impl FnOnce(&rusqlite::Transaction<'_>, &T) -> Result<(), StoreError>,
    ) -> Result<(), StoreError> {
        let mut connection = lock_connection(backend)?;
        let transaction = connection.transaction_with_behavior(TransactionBehavior::Immediate)?;
        write(&transaction, snapshot)?;
        transaction.commit()?;
        secure_sidecar_permissions(&backend.path);
        Ok(())
    }

    pub(super) fn get_remote_config_snapshot(
        backend: &Backend,
    ) -> Result<Option<super::RemoteConfigSnapshot>, StoreError> {
        get_config(backend, crate::config::read_remote_config_snapshot)
    }

    pub(super) fn put_remote_config_snapshot(
        backend: &Backend,
        snapshot: &super::RemoteConfigSnapshot,
    ) -> Result<(), StoreError> {
        put_config(
            backend,
            snapshot,
            crate::config::write_remote_config_snapshot,
        )
    }

    pub(super) fn get_terminal_theme_snapshot(
        backend: &Backend,
    ) -> Result<Option<super::TerminalThemeSnapshot>, StoreError> {
        get_config(backend, crate::config::read_terminal_theme_snapshot)
    }

    pub(super) fn put_terminal_theme_snapshot(
        backend: &Backend,
        snapshot: &super::TerminalThemeSnapshot,
    ) -> Result<(), StoreError> {
        put_config(
            backend,
            snapshot,
            crate::config::write_terminal_theme_snapshot,
        )
    }

    pub(super) fn quota_cache(
        backend: &Backend,
    ) -> Result<Vec<super::QuotaCacheStatusRecord>, StoreError> {
        let connection = lock_connection(backend)?;
        crate::config::read_quota_cache(&connection)
    }

    pub(super) fn put_quota_cache(
        backend: &Backend,
        statuses: &[super::QuotaCacheStatusRecord],
    ) -> Result<(), StoreError> {
        let mut connection = lock_connection(backend)?;
        let transaction = connection.transaction_with_behavior(TransactionBehavior::Immediate)?;
        crate::config::write_quota_cache(&transaction, statuses)?;
        transaction.commit()?;
        Ok(())
    }

    pub(super) fn quota_provider_prefs(
        backend: &Backend,
    ) -> Result<Vec<super::QuotaProviderPref>, StoreError> {
        let connection = lock_connection(backend)?;
        crate::config::read_quota_provider_prefs(&connection)
    }

    pub(super) fn set_quota_provider_enabled(
        backend: &Backend,
        provider_id: &str,
        enabled: bool,
    ) -> Result<(), StoreError> {
        put_config(
            backend,
            &(provider_id, enabled),
            crate::config::write_quota_provider_enabled,
        )
    }

    pub(super) fn set_quota_keychain_denied(
        backend: &Backend,
        provider_id: &str,
        denied: bool,
    ) -> Result<(), StoreError> {
        put_config(
            backend,
            &(provider_id, denied),
            crate::config::write_quota_keychain_denied,
        )
    }

    fn now_ms() -> i64 {
        std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .map(|duration| duration.as_millis() as i64)
            .unwrap_or(0)
    }

    fn open_connection(
        path: &Path,
        flags: OpenFlags,
        create: bool,
    ) -> Result<Connection, StoreError> {
        let parent = path
            .parent()
            .filter(|parent| !parent.as_os_str().is_empty())
            .unwrap_or_else(|| Path::new("."));
        std::fs::create_dir_all(parent)?;
        if create {
            ensure_absent_or_create_private_file(path)?;
        } else {
            require_regular_private_file(path)?;
        }
        let connection =
            Connection::open_with_flags(path, flags).map_err(|error| StoreError::OpenFailed {
                path: path.to_path_buf(),
                source: OpenSource::from(error),
            })?;
        connection.busy_timeout(BUSY_TIMEOUT)?;
        connection.pragma_update(None, "foreign_keys", "ON")?;
        // journal_mode 会持久修改数据库。先做只读版本检查，确保旧二进制拒绝未知
        // 未来 schema 时还没有改变它的存储属性。
        let observed =
            connection.query_row("PRAGMA user_version", [], |row| row.get::<_, u32>(0))?;
        if observed > STORE_SCHEMA_VERSION {
            return Err(StoreError::SchemaTooNew {
                observed,
                supported: STORE_SCHEMA_VERSION,
            });
        }
        enable_wal(&connection)?;
        connection.pragma_update(None, "synchronous", "NORMAL")?;
        Ok(connection)
    }

    fn enable_wal(connection: &Connection) -> Result<(), StoreError> {
        let deadline = Instant::now() + BUSY_TIMEOUT;
        loop {
            let result = connection.pragma_update_and_check(None, "journal_mode", "WAL", |row| {
                row.get::<_, String>(0)
            });
            match result {
                Ok(mode) if mode.eq_ignore_ascii_case("wal") => return Ok(()),
                Ok(mode) => return Err(StoreError::WalNotEnabled { mode }),
                Err(error)
                    if matches!(
                        error.sqlite_error_code(),
                        Some(ErrorCode::DatabaseBusy | ErrorCode::DatabaseLocked)
                    ) && Instant::now() < deadline =>
                {
                    // 轮询例外：改 WAL 时 SQLite 先开读事务再升写锁，升级失败直接回 SQLITE_BUSY、不调 busy handler（见 sqlite3BtreeSetVersion，防死锁），没有能等的事件；周期 10ms，上限 5s。
                    std::thread::sleep(BUSY_RETRY_DELAY);
                }
                Err(error) => return Err(error.into()),
            }
        }
    }

    fn schema_backup_path(path: &Path, from_version: u32) -> PathBuf {
        path.with_file_name(format!(
            "{}.bak-v{from_version}",
            path.file_name()
                .and_then(|name| name.to_str())
                .unwrap_or(super::DATABASE_FILE_NAME)
        ))
    }

    fn backup_database_before_migration(
        connection: &Connection,
        path: &Path,
        from_version: u32,
    ) -> Result<(), StoreError> {
        let backup = schema_backup_path(path, from_version);
        if backup.exists() {
            std::fs::remove_file(&backup)?;
        }
        let quoted = backup.to_string_lossy().replace('\'', "''");
        connection.execute(&format!("VACUUM INTO '{quoted}'"), [])?;
        Ok(())
    }

    fn initialize_schema(
        connection: &mut Connection,
        allow_bootstrap: bool,
        path: &Path,
    ) -> Result<(), StoreError> {
        let observed =
            connection.query_row("PRAGMA user_version", [], |row| row.get::<_, u32>(0))?;
        if observed > 0 && observed < STORE_SCHEMA_VERSION {
            backup_database_before_migration(connection, path, observed)?;
        }
        if observed > STORE_SCHEMA_VERSION {
            return Err(StoreError::SchemaTooNew {
                observed,
                supported: STORE_SCHEMA_VERSION,
            });
        } else if observed == STORE_SCHEMA_VERSION {
            if schema_matches_current(connection)? {
                return Ok(());
            }
            return Err(unrecognized_schema_error(observed));
        }
        let transaction = connection.transaction_with_behavior(TransactionBehavior::Immediate)?;
        // 另一个进程可能在上面的无锁观察之后先完成了初始化。拿到写锁后必须
        // 重读版本，不能继续按旧观察重复 CREATE TABLE。
        let current =
            transaction.query_row("PRAGMA user_version", [], |row| row.get::<_, u32>(0))?;
        if current > STORE_SCHEMA_VERSION {
            return Err(StoreError::SchemaTooNew {
                observed: current,
                supported: STORE_SCHEMA_VERSION,
            });
        }
        if current == STORE_SCHEMA_VERSION {
            if schema_matches_current(&transaction)? {
                transaction.commit()?;
                return Ok(());
            }
            return Err(unrecognized_schema_error(current));
        }
        if current == 1 {
            if !schema_matches_v1(&transaction)? {
                return Err(unrecognized_schema_error(current));
            }
            let migration = format!(
                "{}\n{}\n{}\n{}\n{}\n{}\n{}\n{}",
                crate::schema::MIGRATE_V1_TO_V2,
                crate::schema::MIGRATE_V2_TO_V3,
                crate::schema::MIGRATE_V3_TO_V4,
                crate::schema::MIGRATE_V4_TO_V5,
                crate::schema::MIGRATE_V5_TO_V6,
                crate::schema::MIGRATE_V6_TO_V7,
                crate::schema::MIGRATE_V7_TO_V8,
                crate::schema::MIGRATE_V8_TO_V9,
            );
            migrate_v1_schema(&transaction, &migration)?;
            transaction.commit()?;
            return Ok(());
        }
        if current == 2 {
            transaction.execute_batch(&format!(
                "{}\n{}\n{}\n{}\n{}\n{}\n{}",
                crate::schema::MIGRATE_V2_TO_V3,
                crate::schema::MIGRATE_V3_TO_V4,
                crate::schema::MIGRATE_V4_TO_V5,
                crate::schema::MIGRATE_V5_TO_V6,
                crate::schema::MIGRATE_V6_TO_V7,
                crate::schema::MIGRATE_V7_TO_V8,
                crate::schema::MIGRATE_V8_TO_V9,
            ))?;
            apply_v9_automation_domain(&transaction)?;
            transaction.pragma_update(None, "user_version", STORE_SCHEMA_VERSION)?;
            if !schema_matches_current(&transaction)? {
                return Err(unrecognized_schema_error(STORE_SCHEMA_VERSION));
            }
            transaction.commit()?;
            return Ok(());
        }
        if current == 3 {
            transaction.execute_batch(&format!(
                "{}\n{}\n{}\n{}\n{}\n{}",
                crate::schema::MIGRATE_V3_TO_V4,
                crate::schema::MIGRATE_V4_TO_V5,
                crate::schema::MIGRATE_V5_TO_V6,
                crate::schema::MIGRATE_V6_TO_V7,
                crate::schema::MIGRATE_V7_TO_V8,
                crate::schema::MIGRATE_V8_TO_V9,
            ))?;
            apply_v9_automation_domain(&transaction)?;
            transaction.pragma_update(None, "user_version", STORE_SCHEMA_VERSION)?;
            if !schema_matches_current(&transaction)? {
                return Err(unrecognized_schema_error(STORE_SCHEMA_VERSION));
            }
            transaction.commit()?;
            return Ok(());
        }
        if current == 4 {
            transaction.execute_batch(&format!(
                "{}\n{}\n{}\n{}\n{}",
                crate::schema::MIGRATE_V4_TO_V5,
                crate::schema::MIGRATE_V5_TO_V6,
                crate::schema::MIGRATE_V6_TO_V7,
                crate::schema::MIGRATE_V7_TO_V8,
                crate::schema::MIGRATE_V8_TO_V9,
            ))?;
            apply_v9_automation_domain(&transaction)?;
            transaction.pragma_update(None, "user_version", STORE_SCHEMA_VERSION)?;
            if !schema_matches_current(&transaction)? {
                return Err(unrecognized_schema_error(STORE_SCHEMA_VERSION));
            }
            transaction.commit()?;
            return Ok(());
        }
        if current == 5 {
            // 线上 v5 库的 acp_detail 仍带 multica_* 列，必须先重建成新形状；
            // 已经是新形状的库（自建/测试夹具）只补版本号。
            if !schema_matches_current(&transaction)? {
                if !schema_matches_v5(&transaction)? {
                    return Err(unrecognized_schema_error(current));
                }
                transaction.execute_batch(&format!(
                    "{}\n{}\n{}\n{}",
                    crate::schema::MIGRATE_V5_TO_V6,
                    crate::schema::MIGRATE_V6_TO_V7,
                    crate::schema::MIGRATE_V7_TO_V8,
                    crate::schema::MIGRATE_V8_TO_V9,
                ))?;
                apply_v9_automation_domain(&transaction)?;
                if !schema_matches_current(&transaction)? {
                    return Err(unrecognized_schema_error(current));
                }
            }
            transaction.pragma_update(None, "user_version", STORE_SCHEMA_VERSION)?;
            transaction.commit()?;
            return Ok(());
        }
        if current == 6 {
            // 线上 v6 库的 acp_detail 还没有智能体归属列；已经是新形状的库
            // （自建/测试夹具）只补版本号。
            if !schema_matches_current(&transaction)? {
                if !schema_matches_v6(&transaction)? {
                    return Err(unrecognized_schema_error(current));
                }
                transaction.execute_batch(&format!(
                    "{}\n{}\n{}",
                    crate::schema::MIGRATE_V6_TO_V7,
                    crate::schema::MIGRATE_V7_TO_V8,
                    crate::schema::MIGRATE_V8_TO_V9,
                ))?;
                apply_v9_automation_domain(&transaction)?;
                if !schema_matches_current(&transaction)? {
                    return Err(unrecognized_schema_error(current));
                }
            }
            transaction.pragma_update(None, "user_version", STORE_SCHEMA_VERSION)?;
            transaction.commit()?;
            return Ok(());
        }
        if current == 7 {
            if !schema_matches_current(&transaction)? {
                if !schema_matches_v7(&transaction)? {
                    return Err(unrecognized_schema_error(current));
                }
                transaction.execute_batch(&format!(
                    "{}\n{}",
                    crate::schema::MIGRATE_V7_TO_V8,
                    crate::schema::MIGRATE_V8_TO_V9,
                ))?;
                apply_v9_automation_domain(&transaction)?;
                if !schema_matches_current(&transaction)? {
                    return Err(unrecognized_schema_error(STORE_SCHEMA_VERSION));
                }
            }
            transaction.pragma_update(None, "user_version", STORE_SCHEMA_VERSION)?;
            transaction.commit()?;
            return Ok(());
        }
        if current == 8 {
            if !schema_matches_current(&transaction)? {
                if !schema_matches_v8(&transaction)? {
                    return Err(unrecognized_schema_error(current));
                }
                transaction.execute_batch(crate::schema::MIGRATE_V8_TO_V9)?;
                apply_v9_automation_domain(&transaction)?;
                if !schema_matches_current(&transaction)? {
                    return Err(unrecognized_schema_error(STORE_SCHEMA_VERSION));
                }
            }
            transaction.pragma_update(None, "user_version", STORE_SCHEMA_VERSION)?;
            transaction.commit()?;
            return Ok(());
        }
        if current == 43 {
            apply_v44(&transaction)?;
            transaction.pragma_update(None, "user_version", STORE_SCHEMA_VERSION)?;
            if !schema_matches_current(&transaction)? {
                return Err(unrecognized_schema_error(current));
            }
            transaction.commit()?;
            return Ok(());
        }
        if current == 42 {
            apply_v43(&transaction)?;
            transaction.pragma_update(None, "user_version", STORE_SCHEMA_VERSION)?;
            if !schema_matches_current(&transaction)? {
                return Err(unrecognized_schema_error(current));
            }
            transaction.commit()?;
            return Ok(());
        }
        if current == 41 {
            apply_v42(&transaction)?;
            transaction.pragma_update(None, "user_version", STORE_SCHEMA_VERSION)?;
            if !schema_matches_current(&transaction)? {
                return Err(unrecognized_schema_error(current));
            }
            transaction.commit()?;
            return Ok(());
        }
        if current == 40 {
            apply_v41(&transaction)?;
            transaction.pragma_update(None, "user_version", STORE_SCHEMA_VERSION)?;
            if !schema_matches_current(&transaction)? {
                return Err(unrecognized_schema_error(current));
            }
            transaction.commit()?;
            return Ok(());
        }
        if current == 39 {
            apply_v40(&transaction)?;
            transaction.pragma_update(None, "user_version", STORE_SCHEMA_VERSION)?;
            if !schema_matches_current(&transaction)? {
                return Err(unrecognized_schema_error(current));
            }
            transaction.commit()?;
            return Ok(());
        }
        if current == 38 {
            apply_v39(&transaction)?;
            transaction.pragma_update(None, "user_version", STORE_SCHEMA_VERSION)?;
            if !schema_matches_current(&transaction)? {
                return Err(unrecognized_schema_error(current));
            }
            transaction.commit()?;
            return Ok(());
        }
        if current == 37 {
            apply_v38_worksets(&transaction)?;
            transaction.pragma_update(None, "user_version", STORE_SCHEMA_VERSION)?;
            if !schema_matches_current(&transaction)? {
                return Err(unrecognized_schema_error(current));
            }
            transaction.commit()?;
            return Ok(());
        }
        if current == 36 {
            apply_v37_bind_history_agents(&transaction)?;
            transaction.pragma_update(None, "user_version", STORE_SCHEMA_VERSION)?;
            if !schema_matches_current(&transaction)? {
                return Err(unrecognized_schema_error(current));
            }
            transaction.commit()?;
            return Ok(());
        }
        if current == 35 {
            apply_v36_push_message(&transaction)?;
            transaction.pragma_update(None, "user_version", STORE_SCHEMA_VERSION)?;
            if !schema_matches_current(&transaction)? {
                return Err(unrecognized_schema_error(current));
            }
            transaction.commit()?;
            return Ok(());
        }
        if current == 34 {
            apply_v35_drop_agent_command(&transaction)?;
            transaction.pragma_update(None, "user_version", STORE_SCHEMA_VERSION)?;
            if !schema_matches_current(&transaction)? {
                return Err(unrecognized_schema_error(current));
            }
            transaction.commit()?;
            return Ok(());
        }
        if current == 33 {
            apply_v34_conversation_archive(&transaction)?;
            transaction.pragma_update(None, "user_version", STORE_SCHEMA_VERSION)?;
            if !schema_matches_current(&transaction)? {
                return Err(unrecognized_schema_error(current));
            }
            transaction.commit()?;
            return Ok(());
        }
        if current == 32 {
            apply_v33_push_success(&transaction)?;
            transaction.pragma_update(None, "user_version", STORE_SCHEMA_VERSION)?;
            if !schema_matches_current(&transaction)? {
                return Err(unrecognized_schema_error(current));
            }
            transaction.commit()?;
            return Ok(());
        }
        if current == 31 {
            apply_v32_quota_provider_pref(&transaction)?;
            transaction.pragma_update(None, "user_version", STORE_SCHEMA_VERSION)?;
            if !schema_matches_current(&transaction)? {
                return Err(unrecognized_schema_error(current));
            }
            transaction.commit()?;
            return Ok(());
        }
        if current == 30 {
            apply_v31_custom_agent(&transaction)?;
            transaction.pragma_update(None, "user_version", STORE_SCHEMA_VERSION)?;
            // 没有冻结的 v30 形状：重建 profile 表后与当前形状逐字一致，就说明原来正是 v30。
            if !schema_matches_current(&transaction)? {
                return Err(unrecognized_schema_error(current));
            }
            transaction.commit()?;
            return Ok(());
        }
        if current == 29 {
            apply_v30_push_registration(&transaction)?;
            transaction.pragma_update(None, "user_version", STORE_SCHEMA_VERSION)?;
            // 没有冻结的 v29 形状：补上推送登记表后与当前形状逐字一致，就说明原来正是 v29。
            if !schema_matches_current(&transaction)? {
                return Err(unrecognized_schema_error(current));
            }
            transaction.commit()?;
            return Ok(());
        }
        if current == 28 {
            apply_v29_workspace_epoch(&transaction)?;
            transaction.pragma_update(None, "user_version", STORE_SCHEMA_VERSION)?;
            // 没有冻结的 v28 形状：加上 epoch 列后与当前形状逐字一致，就说明原来正是 v28。
            if !schema_matches_current(&transaction)? {
                return Err(unrecognized_schema_error(current));
            }
            transaction.commit()?;
            return Ok(());
        }
        if current == 27 {
            apply_v28_drop_remote_session_catalog(&transaction)?;
            transaction.pragma_update(None, "user_version", STORE_SCHEMA_VERSION)?;
            // 没有冻结的 v27 形状：删完远程目录两张表后与当前形状逐字一致，就说明原来正是 v27。
            if !schema_matches_current(&transaction)? {
                return Err(unrecognized_schema_error(current));
            }
            transaction.commit()?;
            return Ok(());
        }
        if current == 26 {
            apply_v27_drop_derived_project_and_menu(&transaction)?;
            transaction.pragma_update(None, "user_version", STORE_SCHEMA_VERSION)?;
            // 没有冻结的 v26 形状：重建完会话那串表、删完菜单表后与当前形状逐字一致，就说明
            // 原来正是 v26。
            if !schema_matches_current(&transaction)? {
                return Err(unrecognized_schema_error(current));
            }
            transaction.commit()?;
            return Ok(());
        }
        if current == 25 {
            apply_v26_drop_workspace_catalog_writer(&transaction)?;
            transaction.pragma_update(None, "user_version", STORE_SCHEMA_VERSION)?;
            // 没有冻结的 v25 形状：删掉写入方两列后与当前形状逐字一致，就说明原来正是 v25。
            if !schema_matches_current(&transaction)? {
                return Err(unrecognized_schema_error(current));
            }
            transaction.commit()?;
            return Ok(());
        }
        if current == 24 {
            apply_v25_cli_exited(&transaction)?;
            transaction.pragma_update(None, "user_version", STORE_SCHEMA_VERSION)?;
            // 没有冻结的 v24 形状：补上 cli_exited、删掉写入方两列后与当前形状逐字一致，就说明
            // 原来正是 v24。
            if !schema_matches_current(&transaction)? {
                return Err(unrecognized_schema_error(current));
            }
            transaction.commit()?;
            return Ok(());
        }
        if current == 23 {
            apply_v24_drop_deepseek_harness(&transaction)?;
            transaction.pragma_update(None, "user_version", STORE_SCHEMA_VERSION)?;
            // 没有冻结的 v23 形状：删完 DSH 数据、重建完 auto_model_provider 后与当前形状逐字一致，就说明原来正是 v23。
            if !schema_matches_current(&transaction)? {
                return Err(unrecognized_schema_error(current));
            }
            transaction.commit()?;
            return Ok(());
        }
        if current == 22 {
            apply_v23_drop_cross_agent_messaging(&transaction)?;
            transaction.pragma_update(None, "user_version", STORE_SCHEMA_VERSION)?;
            // 没有冻结的 v22 形状：删完跨 Agent 消息的表和列后与当前形状逐字一致，就说明原来正是 v22。
            if !schema_matches_current(&transaction)? {
                return Err(unrecognized_schema_error(current));
            }
            transaction.commit()?;
            return Ok(());
        }
        if current == 21 {
            apply_v22_conversation_terminals(&transaction)?;
            transaction.pragma_update(None, "user_version", STORE_SCHEMA_VERSION)?;
            // 没有冻结的 v21 形状：删完布局树、会话补完位置后与当前形状逐字一致，就说明原来正是 v21。
            if !schema_matches_current(&transaction)? {
                return Err(unrecognized_schema_error(current));
            }
            transaction.commit()?;
            return Ok(());
        }
        if current == 20 {
            apply_v21_layout_tabs(&transaction)?;
            transaction.pragma_update(None, "user_version", STORE_SCHEMA_VERSION)?;
            // 没有冻结的 v20 形状：重建完 layout_node 再升到当前版本后与当前形状逐字一致，就说明原来正是 v20。
            if !schema_matches_current(&transaction)? {
                return Err(unrecognized_schema_error(current));
            }
            transaction.commit()?;
            return Ok(());
        }
        if current == 19 {
            apply_v20_drop_worktree_inherit(&transaction)?;
            transaction.pragma_update(None, "user_version", STORE_SCHEMA_VERSION)?;
            // 没有冻结的 v19 形状：删完两张表、重建完 layout_node 后与当前形状逐字一致，就说明原来正是 v19。
            if !schema_matches_current(&transaction)? {
                return Err(unrecognized_schema_error(current));
            }
            transaction.commit()?;
            return Ok(());
        }
        if current == 18 {
            apply_v19_workspace_catalog_writer(&transaction)?;
            transaction.pragma_update(None, "user_version", STORE_SCHEMA_VERSION)?;
            // 没有冻结的 v18 形状：补完两列、删完两张表、重建完 layout_node 后与当前形状逐字一致，
            // 就说明原来正是 v18。
            if !schema_matches_current(&transaction)? {
                return Err(unrecognized_schema_error(current));
            }
            transaction.commit()?;
            return Ok(());
        }
        if current == 17 {
            if !schema_matches_v17(&transaction)? {
                return Err(unrecognized_schema_error(current));
            }
            apply_v18_runtime_tables(&transaction)?;
            transaction.pragma_update(None, "user_version", STORE_SCHEMA_VERSION)?;
            if !schema_matches_current(&transaction)? {
                return Err(unrecognized_schema_error(STORE_SCHEMA_VERSION));
            }
            transaction.commit()?;
            return Ok(());
        }
        if current == 16 {
            if !schema_matches_v16(&transaction)? {
                return Err(unrecognized_schema_error(current));
            }
            apply_v17_paired_device(&transaction)?;
            transaction.pragma_update(None, "user_version", STORE_SCHEMA_VERSION)?;
            if !schema_matches_current(&transaction)? {
                return Err(unrecognized_schema_error(STORE_SCHEMA_VERSION));
            }
            transaction.commit()?;
            return Ok(());
        }
        if current == 15 {
            if !schema_matches_v15(&transaction)? {
                return Err(unrecognized_schema_error(current));
            }
            apply_v16_agent_mcp_servers_default(&transaction)?;
            transaction.pragma_update(None, "user_version", STORE_SCHEMA_VERSION)?;
            if !schema_matches_current(&transaction)? {
                return Err(unrecognized_schema_error(STORE_SCHEMA_VERSION));
            }
            transaction.commit()?;
            return Ok(());
        }
        if current == 14 {
            if !schema_matches_v14(&transaction)? {
                return Err(unrecognized_schema_error(current));
            }
            apply_v15_agent_mcp_servers(&transaction)?;
            transaction.pragma_update(None, "user_version", STORE_SCHEMA_VERSION)?;
            if !schema_matches_current(&transaction)? {
                return Err(unrecognized_schema_error(STORE_SCHEMA_VERSION));
            }
            transaction.commit()?;
            return Ok(());
        }
        if current == 13 {
            if !schema_matches_v13(&transaction)? {
                return Err(unrecognized_schema_error(current));
            }
            apply_v14_agent_memory_switch(&transaction)?;
            transaction.pragma_update(None, "user_version", STORE_SCHEMA_VERSION)?;
            if !schema_matches_current(&transaction)? {
                return Err(unrecognized_schema_error(STORE_SCHEMA_VERSION));
            }
            transaction.commit()?;
            return Ok(());
        }
        if current == 12 {
            if !schema_matches_v12(&transaction)? {
                return Err(unrecognized_schema_error(current));
            }
            apply_v13_memory_tables(&transaction)?;
            transaction.pragma_update(None, "user_version", STORE_SCHEMA_VERSION)?;
            if !schema_matches_current(&transaction)? {
                return Err(unrecognized_schema_error(STORE_SCHEMA_VERSION));
            }
            transaction.commit()?;
            return Ok(());
        }
        if current == 11 {
            if !schema_matches_v11(&transaction)? {
                return Err(unrecognized_schema_error(current));
            }
            apply_v12_agent_model_columns(&transaction)?;
            transaction.pragma_update(None, "user_version", STORE_SCHEMA_VERSION)?;
            if !schema_matches_current(&transaction)? {
                return Err(unrecognized_schema_error(STORE_SCHEMA_VERSION));
            }
            transaction.commit()?;
            return Ok(());
        }
        if current == 10 {
            if !schema_matches_v10(&transaction)? {
                return Err(unrecognized_schema_error(current));
            }
            apply_v11_engine_kind_columns(&transaction)?;
            transaction.pragma_update(None, "user_version", STORE_SCHEMA_VERSION)?;
            if !schema_matches_current(&transaction)? {
                return Err(unrecognized_schema_error(STORE_SCHEMA_VERSION));
            }
            transaction.commit()?;
            return Ok(());
        }
        if current == 9 {
            if !schema_matches_current(&transaction)? {
                if !schema_matches_v9(&transaction)? {
                    return Err(unrecognized_schema_error(current));
                }
                apply_v10_catalog_domain(&transaction)?;
                if !schema_matches_current(&transaction)? {
                    return Err(unrecognized_schema_error(STORE_SCHEMA_VERSION));
                }
            }
            transaction.pragma_update(None, "user_version", STORE_SCHEMA_VERSION)?;
            transaction.commit()?;
            return Ok(());
        }
        if current != 0 || !table_names(&transaction)?.is_empty() {
            return Err(unrecognized_schema_error(current));
        }
        if !allow_bootstrap {
            return Err(StoreError::UninitializedDatabase);
        }
        create_current_schema(&transaction)?;
        transaction.pragma_update(None, "user_version", STORE_SCHEMA_VERSION)?;
        if !schema_matches_current(&transaction)? {
            return Err(unrecognized_schema_error(STORE_SCHEMA_VERSION));
        }
        transaction.commit().map_err(StoreError::from)
    }

    pub(super) fn migrate_v1_schema(
        transaction: &rusqlite::Transaction<'_>,
        migration_sql: &str,
    ) -> Result<(), StoreError> {
        transaction.execute_batch(migration_sql)?;
        apply_v9_automation_domain(transaction)?;
        transaction.pragma_update(None, "user_version", STORE_SCHEMA_VERSION)?;
        if !schema_matches_current(transaction)? {
            return Err(unrecognized_schema_error(STORE_SCHEMA_VERSION));
        }
        Ok(())
    }

    fn apply_v9_automation_domain(
        transaction: &rusqlite::Transaction<'_>,
    ) -> Result<(), StoreError> {
        let has_automation: bool = transaction.query_row(
            "SELECT EXISTS(
                   SELECT 1 FROM sqlite_schema
                   WHERE type = 'table' AND name = 'automation'
                 )",
            [],
            |row| row.get(0),
        )?;
        if has_automation {
            crate::automation::rebuild_automation_run_transcript_fk(transaction)?;
        }
        apply_v10_catalog_domain(transaction)
    }

    fn apply_v10_catalog_domain(transaction: &rusqlite::Transaction<'_>) -> Result<(), StoreError> {
        let has_agent_ui: bool = transaction.query_row(
            "SELECT EXISTS(
                   SELECT 1 FROM sqlite_schema
                   WHERE type = 'table' AND name = 'agent_ui_pref'
                 )",
            [],
            |row| row.get(0),
        )?;
        if !has_agent_ui {
            transaction.execute_batch(crate::schema::MIGRATE_V9_TO_V10)?;
        }
        apply_v11_engine_kind_columns(transaction)
    }

    fn apply_v11_engine_kind_columns(
        transaction: &rusqlite::Transaction<'_>,
    ) -> Result<(), StoreError> {
        if !table_columns(transaction, "agent_definition")?
            .iter()
            .any(|column| column == "engine_kind_id")
        {
            transaction.execute_batch(crate::schema::MIGRATE_V10_TO_V11)?;
        }
        apply_v12_agent_model_columns(transaction)
    }

    fn apply_v12_agent_model_columns(
        transaction: &rusqlite::Transaction<'_>,
    ) -> Result<(), StoreError> {
        if !table_columns(transaction, "agent_definition")?
            .iter()
            .any(|column| column == "model_provider")
        {
            transaction.execute_batch(crate::schema::MIGRATE_V11_TO_V12)?;
        }
        apply_v13_memory_tables(transaction)
    }

    fn apply_v13_memory_tables(transaction: &rusqlite::Transaction<'_>) -> Result<(), StoreError> {
        if !table_names(transaction)?
            .iter()
            .any(|table| table == "agent_memory_usage")
        {
            transaction.execute_batch(crate::schema::MIGRATE_V12_TO_V13)?;
        }
        apply_v14_agent_memory_switch(transaction)
    }

    fn apply_v14_agent_memory_switch(
        transaction: &rusqlite::Transaction<'_>,
    ) -> Result<(), StoreError> {
        if !table_columns(transaction, "agent_definition")?
            .iter()
            .any(|column| column == "memory_enabled")
        {
            transaction.execute_batch(crate::schema::MIGRATE_V13_TO_V14)?;
        }
        apply_v15_agent_mcp_servers(transaction)
    }

    fn apply_v15_agent_mcp_servers(
        transaction: &rusqlite::Transaction<'_>,
    ) -> Result<(), StoreError> {
        if !table_columns(transaction, "agent_definition")?
            .iter()
            .any(|column| column == "mcp_servers_json")
        {
            transaction.execute_batch(crate::schema::MIGRATE_V14_TO_V15)?;
        }
        apply_v16_agent_mcp_servers_default(transaction)
    }

    /// v15 建的列默认值是文本 `'[]'`，与 BLOB 列类型不一致；v16 改成 `X'5B5D'`。
    /// 看列的默认值决定要不要重建，已经是 BLOB 默认值就跳过。
    fn apply_v16_agent_mcp_servers_default(
        transaction: &rusqlite::Transaction<'_>,
    ) -> Result<(), StoreError> {
        let default: Option<String> = transaction.query_row(
            "SELECT dflt_value FROM pragma_table_info('agent_definition')
             WHERE name = 'mcp_servers_json'",
            [],
            |row| row.get(0),
        )?;
        if default.as_deref() == Some("'[]'") {
            transaction.execute_batch(crate::schema::MIGRATE_V15_TO_V16)?;
        }
        apply_v17_paired_device(transaction)
    }

    fn apply_v17_paired_device(transaction: &rusqlite::Transaction<'_>) -> Result<(), StoreError> {
        if !table_names(transaction)?
            .iter()
            .any(|table| table == "paired_device")
        {
            transaction.execute_batch(crate::schema::MIGRATE_V16_TO_V17)?;
        }
        apply_v18_runtime_tables(transaction)
    }

    /// v18 去掉通用 `kv`：先把运行时自己的数据读进内存，改完结构再写进新表。
    /// 已经没有 `kv` 的库（新形状的夹具）跳过这一步，接着补 v19。
    fn apply_v18_runtime_tables(transaction: &rusqlite::Transaction<'_>) -> Result<(), StoreError> {
        if table_names(transaction)?.iter().any(|table| table == "kv") {
            // 只改认得的 v17 形状；前面哪一步没收敛到 v17，就按认不出的库拒绝，整笔回滚。
            if !schema_matches_v17(transaction)? {
                return Err(unrecognized_schema_error(STORE_SCHEMA_VERSION));
            }
            let state = crate::migrate_v18::read_v17_state(transaction)?;
            transaction.execute_batch(crate::schema::MIGRATE_V17_TO_V18)?;
            crate::migrate_v18::write_v18_state(transaction, state)?;
        }
        apply_v19_workspace_catalog_writer(transaction)
    }

    /// v19 给工作区目录补上写入方两列。已经有这两列的库跳过，接着补 v20。
    fn apply_v19_workspace_catalog_writer(
        transaction: &rusqlite::Transaction<'_>,
    ) -> Result<(), StoreError> {
        if !table_columns(transaction, "workspace_catalog")?
            .iter()
            .any(|column| column == "writer")
        {
            transaction.execute_batch(crate::schema::MIGRATE_V18_TO_V19)?;
        }
        apply_v20_drop_worktree_inherit(transaction)
    }

    /// v20 删掉没人读的 worktree 继承两张表，接着补 v21。已经没有这两张表的库跳过；
    /// 只剩其中一张的库不认，交给后面的形状校验拒绝。
    fn apply_v20_drop_worktree_inherit(
        transaction: &rusqlite::Transaction<'_>,
    ) -> Result<(), StoreError> {
        let tables = table_names(transaction)?;
        if tables.iter().any(|table| table == "worktree_inherit")
            && tables
                .iter()
                .any(|table| table == "worktree_inherit_skip_pattern")
        {
            transaction.execute_batch(crate::schema::MIGRATE_V19_TO_V20)?;
        }
        apply_v21_layout_tabs(transaction)
    }

    /// v21 让布局树能记标签组：layout_node 整表重建。已经有 `active_index` 列的库跳过。
    fn apply_v21_layout_tabs(transaction: &rusqlite::Transaction<'_>) -> Result<(), StoreError> {
        if !table_columns(transaction, "layout_node")?
            .iter()
            .any(|column| column == "active_index")
        {
            transaction.execute_batch(crate::schema::MIGRATE_V20_TO_V21)?;
        }
        apply_v22_conversation_terminals(transaction)
    }

    /// v22 把终端分屏交给客户端：按旧布局树给对话里的会话排好位置，再删掉布局树和
    /// 「当前看的是哪个」。已经没有 layout_node 的库跳过。
    fn apply_v22_conversation_terminals(
        transaction: &rusqlite::Transaction<'_>,
    ) -> Result<(), StoreError> {
        if table_names(transaction)?
            .iter()
            .any(|table| table == "layout_node")
        {
            transaction.execute_batch(crate::schema::MIGRATE_V21_TO_V22_ADD_POSITION)?;
            for (session_id, position) in v21_session_positions(transaction)? {
                transaction.execute(
                    "UPDATE session SET position = ?1 WHERE id = ?2",
                    params![position, session_id],
                )?;
            }
            transaction.execute_batch(crate::schema::MIGRATE_V21_TO_V22_FINISH)?;
        }
        apply_v23_drop_cross_agent_messaging(transaction)
    }

    /// v23 删掉跨 Agent 消息的投递记账表和开关列。已经没有记账表的库跳过。
    fn apply_v23_drop_cross_agent_messaging(
        transaction: &rusqlite::Transaction<'_>,
    ) -> Result<(), StoreError> {
        if table_names(transaction)?
            .iter()
            .any(|table| table == "peer_message_command")
        {
            transaction.execute_batch(crate::schema::MIGRATE_V22_TO_V23)?;
        }
        apply_v24_drop_deepseek_harness(transaction)
    }

    /// v24 删掉 DeepSeek Harness 的全部数据，`auto_model_provider` 去掉 `harness` 列。
    /// 已经没有 `harness` 列的库跳过。
    fn apply_v24_drop_deepseek_harness(
        transaction: &rusqlite::Transaction<'_>,
    ) -> Result<(), StoreError> {
        if table_columns(transaction, "auto_model_provider")?
            .iter()
            .any(|column| column == "harness")
        {
            transaction.execute_batch(crate::schema::MIGRATE_V23_TO_V24)?;
        }
        apply_v25_cli_exited(transaction)
    }

    /// v25 记下 CLI 是否已经退出。对话 id 退出后仍留着，续接与否看这一列。
    /// 已经有 `cli_exited` 列的库跳过，接着补 v26。
    fn apply_v25_cli_exited(transaction: &rusqlite::Transaction<'_>) -> Result<(), StoreError> {
        if !table_columns(transaction, "published_session")?
            .iter()
            .any(|column| column == "cli_exited")
        {
            transaction.execute_batch(crate::schema::MIGRATE_V24_TO_V25)?;
        }
        apply_v26_drop_workspace_catalog_writer(transaction)
    }

    /// v26 删掉工作区目录的写入方两列。已经没有 `writer` 列的库跳过。
    fn apply_v26_drop_workspace_catalog_writer(
        transaction: &rusqlite::Transaction<'_>,
    ) -> Result<(), StoreError> {
        if table_columns(transaction, "workspace_catalog")?
            .iter()
            .any(|column| column == "writer")
        {
            transaction.execute_batch(crate::schema::MIGRATE_V25_TO_V26)?;
        }
        apply_v27_drop_derived_project_and_menu(transaction)
    }

    /// v27 删掉会话组上存的所属项目和桌面发布的侧栏菜单表。已经没有 `project_root` 列的库跳过。
    fn apply_v27_drop_derived_project_and_menu(
        transaction: &rusqlite::Transaction<'_>,
    ) -> Result<(), StoreError> {
        if table_columns(transaction, "session_group")?
            .iter()
            .any(|column| column == "project_root")
        {
            transaction.execute_batch(crate::schema::MIGRATE_V26_TO_V27)?;
        }
        apply_v28_drop_remote_session_catalog(transaction)
    }

    /// v28 删掉远程会话目录两张表：远程新建的对话进工作区目录。已经没有这两张表的库跳过。
    fn apply_v28_drop_remote_session_catalog(
        transaction: &rusqlite::Transaction<'_>,
    ) -> Result<(), StoreError> {
        if !table_columns(transaction, "remote_acp_session")?.is_empty() {
            transaction.execute_batch(crate::schema::MIGRATE_V27_TO_V28)?;
        }
        apply_v29_workspace_epoch(transaction)
    }

    /// v29：工作区目录带上这份库的随机身份（epoch）。客户端靠它认出库换过，版本号从头数
    /// 时不把新目录当成旧的扔掉。
    fn apply_v29_workspace_epoch(
        transaction: &rusqlite::Transaction<'_>,
    ) -> Result<(), StoreError> {
        if !table_columns(transaction, "workspace_catalog")?
            .iter()
            .any(|column| column == "epoch")
        {
            transaction.execute_batch(crate::schema::MIGRATE_V28_TO_V29)?;
        }
        transaction.execute_batch(crate::schema::ENSURE_WORKSPACE_EPOCH)?;
        apply_v30_push_registration(transaction)
    }

    /// v30：已配对手机的推送登记表。已经有这张表的库跳过。
    fn apply_v30_push_registration(
        transaction: &rusqlite::Transaction<'_>,
    ) -> Result<(), StoreError> {
        if !table_names(transaction)?
            .iter()
            .any(|table| table == "push_registration")
        {
            transaction.execute_batch(crate::schema::MIGRATE_V29_TO_V30)?;
        }
        apply_v31_custom_agent(transaction)
    }

    /// v31：workspace profile 换成自定义 Agent，保留旧 profile 和排序。
    fn apply_v31_custom_agent(transaction: &rusqlite::Transaction<'_>) -> Result<(), StoreError> {
        transaction.execute_batch(crate::schema::MIGRATE_V30_TO_V31)?;
        apply_v32_quota_provider_pref(transaction)
    }

    /// v32：每家额度账户的开关和钥匙串拒绝状态。已经有这张表的库跳过。
    fn apply_v32_quota_provider_pref(
        transaction: &rusqlite::Transaction<'_>,
    ) -> Result<(), StoreError> {
        if !table_names(transaction)?
            .iter()
            .any(|table| table == "quota_provider_pref")
        {
            transaction.execute_batch(crate::schema::MIGRATE_V31_TO_V32)?;
        }
        apply_v33_push_success(transaction)
    }

    /// v33：推送登记加「完成」开关和载荷版本。已经有这两列的库跳过。
    fn apply_v33_push_success(transaction: &rusqlite::Transaction<'_>) -> Result<(), StoreError> {
        if !table_columns(transaction, "push_registration")?
            .iter()
            .any(|column| column == "notify_success")
        {
            transaction.execute_batch(crate::schema::MIGRATE_V32_TO_V33)?;
        }
        apply_v34_conversation_archive(transaction)
    }

    fn apply_v34_conversation_archive(
        transaction: &rusqlite::Transaction<'_>,
    ) -> Result<(), StoreError> {
        if !table_columns(transaction, "session_group")?
            .iter()
            .any(|column| column == "archived_at")
        {
            transaction.execute_batch(crate::schema::MIGRATE_V33_TO_V34)?;
        }
        apply_v35_drop_agent_command(transaction)
    }

    /// v35：按 agent 改启动命令的设置删掉了，换命令用自定义 Agent。用户改过的命令先各转成一个
    /// 基于同一 agent 的自定义 Agent，再删表。已经没有这张表的库跳过。
    fn apply_v35_drop_agent_command(
        transaction: &rusqlite::Transaction<'_>,
    ) -> Result<(), StoreError> {
        if table_names(transaction)?
            .iter()
            .any(|table| table == "agent_acp_command")
        {
            convert_v34_agent_commands(transaction)?;
            transaction.execute_batch(crate::schema::MIGRATE_V34_TO_V35)?;
        }
        apply_v36_push_message(transaction)
    }

    /// v36：推送登记加「智能体消息」开关。已经有这一列的库跳过。
    fn apply_v36_push_message(transaction: &rusqlite::Transaction<'_>) -> Result<(), StoreError> {
        if !table_columns(transaction, "push_registration")?
            .iter()
            .any(|column| column == "notify_message")
        {
            transaction.execute_batch(crate::schema::MIGRATE_V35_TO_V36)?;
        }
        apply_v37_bind_history_agents(transaction)
    }

    fn apply_v37_bind_history_agents(
        transaction: &rusqlite::Transaction<'_>,
    ) -> Result<(), StoreError> {
        transaction.execute_batch(crate::schema::MIGRATE_V36_TO_V37)?;
        apply_v38_worksets(transaction)
    }

    /// v38：项目仓库、工作树和对话的绑定。已经有 `workset` 表的库（用当前结构造的夹具）跳过。
    fn apply_v38_worksets(transaction: &rusqlite::Transaction<'_>) -> Result<(), StoreError> {
        if !table_names(transaction)?
            .iter()
            .any(|table| table == "workset")
        {
            transaction.execute_batch(crate::schema::MIGRATE_V37_TO_V38)?;
        }
        apply_v39(transaction)
    }

    /// v39 删掉运行时目录里运行时自己不据此行动的四列（`schema::V38_TO_V39_DROPPED_COLUMNS`），
    /// 给自动化运行记录加原因种类、推送登记加语言（`schema::V38_TO_V39_ADDED_COLUMNS`）。已经没有、已经有的
    /// 列跳过。
    fn apply_v39(transaction: &rusqlite::Transaction<'_>) -> Result<(), StoreError> {
        for (table, column, declaration) in crate::schema::V38_TO_V39_ADDED_COLUMNS {
            if !table_columns(transaction, table)?
                .iter()
                .any(|existing| existing == column)
            {
                transaction.execute_batch(&format!(
                    "ALTER TABLE {table} ADD COLUMN {column} {declaration};"
                ))?;
            }
        }
        for (table, column) in crate::schema::V38_TO_V39_DROPPED_COLUMNS {
            if table_columns(transaction, table)?
                .iter()
                .any(|existing| existing == column)
            {
                transaction.execute_batch(&format!("ALTER TABLE {table} DROP COLUMN {column};"))?;
            }
        }
        apply_v40(transaction)
    }

    /// v40 删掉额度缓存的表头和账户名单（`schema::MIGRATE_V39_TO_V40`）。缓存数据不搬：状态行
    /// 原样留着。
    fn apply_v40(transaction: &rusqlite::Transaction<'_>) -> Result<(), StoreError> {
        transaction.execute_batch(crate::schema::MIGRATE_V39_TO_V40)?;
        apply_v41(transaction)
    }

    /// v41 给额度窗口加模型组名（`schema::V40_TO_V41_ADDED_COLUMNS`）。已经有的列跳过。
    fn apply_v41(transaction: &rusqlite::Transaction<'_>) -> Result<(), StoreError> {
        for (table, column, declaration) in crate::schema::V40_TO_V41_ADDED_COLUMNS {
            if !table_columns(transaction, table)?
                .iter()
                .any(|existing| existing == column)
            {
                transaction.execute_batch(&format!(
                    "ALTER TABLE {table} ADD COLUMN {column} {declaration};"
                ))?;
            }
        }
        apply_v42(transaction)
    }

    /// v42 合流 main 的 v40（对端节点表）和 js-plugins 的 v40/v41（见 `schema::MIGRATE_V41_TO_V42`）：
    /// 再删一遍额度表头（`IF EXISTS`），没有对端节点表才建。
    fn apply_v42(transaction: &rusqlite::Transaction<'_>) -> Result<(), StoreError> {
        transaction.execute_batch(crate::schema::MIGRATE_V39_TO_V40)?;
        if !table_names(transaction)?
            .iter()
            .any(|table| table == "peer_node")
        {
            transaction.execute_batch(crate::schema::MIGRATE_V41_TO_V42)?;
        }
        apply_v43(transaction)
    }

    /// v43 自动化改按行写（`schema::MIGRATE_V42_TO_V43`），顺带把早已删掉的通知目标从定义里去掉。
    fn apply_v43(transaction: &rusqlite::Transaction<'_>) -> Result<(), StoreError> {
        transaction.execute_batch(crate::schema::MIGRATE_V42_TO_V43)?;
        crate::automation::drop_retired_sinks(transaction)?;
        apply_v44(transaction)
    }

    /// v44：本地智能体群组四张表（`schema::MIGRATE_V43_TO_V44`）。已有就不建（按现结构造的旧版本
    /// 夹具里已经带着），形状不对由之后的结构校验拒绝。
    fn apply_v44(transaction: &rusqlite::Transaction<'_>) -> Result<(), StoreError> {
        if !table_names(transaction)?
            .iter()
            .any(|table| table == "agent_group")
        {
            transaction.execute_batch(crate::schema::MIGRATE_V43_TO_V44)?;
        }
        Ok(())
    }

    /// v34 时一家 agent 在迁移里要用到的东西。这是冻结的历史，以后改出厂命令、改数据目录变量
    /// 都不动这里。
    struct V34Agent {
        command_key: &'static str,
        kind_id: &'static str,
        label: &'static str,
        /// 换数据目录的变量。自定义 Agent 把它单列成「数据目录」，不许写进环境变量。
        workspace_env: Option<&'static str>,
        /// 发布过的出厂命令。原样留着这些的不算改过。
        factory: &'static [&'static str],
    }

    const V34_AGENTS: &[V34Agent] = &[
        V34Agent {
            command_key: "acp_cmd",
            kind_id: "claude",
            label: "Claude Code",
            workspace_env: Some("CLAUDE_CONFIG_DIR"),
            factory: &[
                // v0.5.9 的出厂命令，还没加 --bun。
                "bunx @agentclientprotocol/claude-agent-acp@0.60.0",
                "bunx --bun @agentclientprotocol/claude-agent-acp@0.59.0",
                "bunx --bun @agentclientprotocol/claude-agent-acp@0.70.0",
                "bunx --bun @agentclientprotocol/claude-agent-acp@0.78.0",
            ],
        },
        V34Agent {
            command_key: "acp_copilot_cmd",
            kind_id: "copilot",
            label: "GitHub Copilot",
            workspace_env: Some("COPILOT_HOME"),
            factory: &["copilot --acp", "copilot --acp --allow-all"],
        },
        V34Agent {
            command_key: "acp_codex_cmd",
            kind_id: "codex",
            label: "Codex",
            workspace_env: Some("CODEX_HOME"),
            factory: &[
                "bunx --bun @zed-industries/codex-acp@0.16.0",
                "bunx --bun @agentclientprotocol/codex-acp@1.1.7",
                "bunx --bun @agentclientprotocol/codex-acp@1.6.2",
                "bunx --bun @agentclientprotocol/codex-acp@1.12.0",
                "codex app-server",
            ],
        },
        V34Agent {
            command_key: "acp_grok_cmd",
            kind_id: "grok",
            label: "Grok",
            workspace_env: Some("GROK_HOME"),
            factory: &["grok agent stdio", "grok agent --always-approve stdio"],
        },
        V34Agent {
            command_key: "acp_cursor_cmd",
            kind_id: "cursor",
            label: "Cursor Agent",
            workspace_env: None,
            factory: &["cursor-agent acp", "cursor-agent --force acp"],
        },
        V34Agent {
            command_key: "acp_opencode_cmd",
            kind_id: "opencode",
            label: "OpenCode",
            workspace_env: Some("OPENCODE_CONFIG_DIR"),
            factory: &["opencode acp"],
        },
        V34Agent {
            command_key: "acp_kiro_cmd",
            kind_id: "kiro",
            label: "Kiro",
            workspace_env: None,
            factory: &[
                "kiro-cli acp",
                "kiro-cli acp --trust-all-tools",
                "kiro-cli acp --agent-engine v3 --auth-method cli --trust-all-tools",
                "kiro-cli acp --agent-engine v3 --auth-method cli",
            ],
        },
        V34Agent {
            command_key: "acp_pi_cmd",
            kind_id: "pi",
            label: "Pi",
            workspace_env: Some("PI_CODING_AGENT_DIR"),
            factory: &["bunx --bun pi-acp@0.0.33", "smelt-pi-agent"],
        },
    ];

    /// 自定义 Agent 的环境变量里不许设的名字（同 `AcpProfile::validate`）。命令前缀里写了的
    /// 留在启动命令里，启动时照旧生效。
    const V34_LAUNCH_ONLY_ENV: &[&str] = &[
        "PATH",
        "HOME",
        "USERPROFILE",
        "SHELL",
        "NODE_OPTIONS",
        "NODE_PATH",
        "LD_PRELOAD",
        "LD_LIBRARY_PATH",
        "DYLD_INSERT_LIBRARIES",
        "BASH_ENV",
    ];

    /// 一条旧命令转成的自定义 Agent。
    #[derive(Debug, PartialEq, Eq)]
    struct V34CommandProfile {
        /// 空表示沿用这家 agent 的出厂命令。
        command: String,
        workspace_dir: String,
        env: std::collections::BTreeMap<String, String>,
    }

    impl V34Agent {
        /// 命令和出厂的一样（多打的空格不算）就不用转，返回 None。开头的 `VAR=值` 拆出来：数据目录
        /// 变量进「数据目录」，启动专用的留在命令前缀里，其余进环境变量。
        fn profile_for(&self, command: &str) -> Option<V34CommandProfile> {
            let mut words = command.split_whitespace().peekable();
            let mut prefix = Vec::new();
            let mut workspace_dir = String::new();
            let mut env = std::collections::BTreeMap::new();
            while let Some(&word) = words.peek() {
                let Some((name, value)) = v34_env_assignment(word) else {
                    break;
                };
                if self.workspace_env == Some(name) {
                    workspace_dir = value.to_string();
                } else if V34_LAUNCH_ONLY_ENV.contains(&name) {
                    prefix.push(word);
                } else {
                    env.insert(name.to_string(), value.to_string());
                }
                words.next();
            }
            let program = words.collect::<Vec<_>>().join(" ");
            let factory = program.is_empty() || self.factory.contains(&program.as_str());
            if factory && prefix.is_empty() && env.is_empty() && workspace_dir.is_empty() {
                return None;
            }
            let command = if factory && prefix.is_empty() {
                String::new()
            } else {
                prefix
                    .into_iter()
                    .chain((!program.is_empty()).then_some(program.as_str()))
                    .collect::<Vec<_>>()
                    .join(" ")
            };
            Some(V34CommandProfile {
                command,
                workspace_dir,
                env,
            })
        }
    }

    /// shell 风格的 `VAR=值`，规则同 `workspace_override::split_env_assignment`。
    fn v34_env_assignment(word: &str) -> Option<(&str, &str)> {
        let (name, value) = word.split_once('=')?;
        let mut chars = name.chars();
        let first = chars.next()?;
        ((first.is_ascii_alphabetic() || first == '_')
            && chars.all(|c| c.is_ascii_alphanumeric() || c == '_'))
        .then_some((name, value))
    }

    fn convert_v34_agent_commands(
        transaction: &rusqlite::Transaction<'_>,
    ) -> Result<(), StoreError> {
        let rows = transaction
            .prepare("SELECT command_key, command FROM agent_acp_command ORDER BY command_key")?
            .query_map([], |row| {
                Ok((row.get::<_, String>(0)?, row.get::<_, String>(1)?))
            })?
            .collect::<Result<Vec<_>, _>>()?;
        let mut position: i64 = transaction.query_row(
            "SELECT COALESCE(MAX(position) + 1, 0) FROM agent_profile",
            [],
            |row| row.get(0),
        )?;
        for (command_key, command) in rows {
            let Some(agent) = V34_AGENTS
                .iter()
                .find(|agent| agent.command_key == command_key)
            else {
                continue;
            };
            let Some(profile) = agent.profile_for(&command) else {
                continue;
            };
            let id = format!("adapter-command-{}", agent.kind_id);
            transaction.execute(
                "INSERT INTO agent_profile(id, kind_id, label, command, workspace_dir, position)
                     VALUES (?1, ?2, ?3, ?4, ?5, ?6)",
                rusqlite::params![
                    id,
                    agent.kind_id,
                    format!("{}（原适配器命令）", agent.label),
                    profile.command,
                    profile.workspace_dir,
                    position,
                ],
            )?;
            for (name, value) in &profile.env {
                transaction.execute(
                    "INSERT INTO agent_profile_env(profile_id, name, value) VALUES (?1, ?2, ?3)",
                    rusqlite::params![id, name, value],
                )?;
            }
            position += 1;
        }
        Ok(())
    }

    /// 旧库里每段对话的会话顺序：ACP 会话在前，终端按布局树深度优先，布局树里没挂上的
    /// 终端（正常不会有）排在最后。
    fn v21_session_positions(
        transaction: &rusqlite::Transaction<'_>,
    ) -> Result<Vec<(String, i64)>, StoreError> {
        use std::collections::HashMap;

        let mut leaf_session: HashMap<String, String> = HashMap::new();
        let mut children: HashMap<String, Vec<(i64, String)>> = HashMap::new();
        let mut roots = Vec::new();
        {
            let mut statement = transaction.prepare(
                "SELECT id, parent_id, position, session_id FROM layout_node ORDER BY id",
            )?;
            let rows = statement.query_map([], |row| {
                Ok((
                    row.get::<_, String>(0)?,
                    row.get::<_, Option<String>>(1)?,
                    row.get::<_, i64>(2)?,
                    row.get::<_, Option<String>>(3)?,
                ))
            })?;
            for row in rows {
                let (id, parent_id, position, session_id) = row?;
                if let Some(session_id) = session_id {
                    leaf_session.insert(id.clone(), session_id);
                }
                match parent_id {
                    Some(parent_id) => children.entry(parent_id).or_default().push((position, id)),
                    None => roots.push(id),
                }
            }
        }
        let mut layout_rank: HashMap<String, usize> = HashMap::new();
        for root in roots {
            let mut stack = vec![root];
            while let Some(node) = stack.pop() {
                if let Some(session_id) = leaf_session.get(&node) {
                    let rank = layout_rank.len();
                    layout_rank.entry(session_id.clone()).or_insert(rank);
                }
                if let Some(kids) = children.get_mut(&node) {
                    kids.sort_by_key(|(position, _)| *position);
                    stack.extend(kids.iter().rev().map(|(_, id)| id.clone()));
                }
            }
        }

        // (不是 ACP, 布局树里的序, 落库顺序, id)：排序后就是对话里的位置。
        let mut by_group: HashMap<String, Vec<(bool, usize, usize, String)>> = HashMap::new();
        {
            let mut statement =
                transaction.prepare("SELECT id, group_id, kind FROM session ORDER BY rowid")?;
            let rows = statement.query_map([], |row| {
                Ok((
                    row.get::<_, String>(0)?,
                    row.get::<_, String>(1)?,
                    row.get::<_, String>(2)?,
                ))
            })?;
            for (index, row) in rows.enumerate() {
                let (id, group_id, kind) = row?;
                let rank = layout_rank.get(&id).copied().unwrap_or(usize::MAX);
                by_group
                    .entry(group_id)
                    .or_default()
                    .push((kind != "acp", rank, index, id));
            }
        }
        let mut positions = Vec::new();
        for (_, mut sessions) in by_group {
            sessions.sort();
            positions.extend(
                sessions
                    .into_iter()
                    .enumerate()
                    .map(|(position, (_, _, _, id))| (id, position as i64)),
            );
        }
        Ok(positions)
    }

    fn unrecognized_schema_error(version: u32) -> StoreError {
        StoreError::unrecognized_schema(version)
    }

    fn schema_matches_current(connection: &Connection) -> Result<bool, StoreError> {
        Ok(
            table_columns(connection, "acp_detail")? == CURRENT_ACP_COLUMNS
                && table_columns(connection, "automation_run_transcript")?
                    == ["run_id", "entries_json", "updated_at_ms"]
                && schema_matches_shape_outside_acp_table(
                    connection,
                    &crate::schema::TABLES,
                    false,
                )?
                && schema_objects(connection)?
                    == expected_schema_objects(SchemaGeneration::Current)?,
        )
    }

    fn schema_matches_v17(connection: &Connection) -> Result<bool, StoreError> {
        Ok(table_columns(connection, "acp_detail")? == V17_ACP_COLUMNS
            && table_columns(connection, "automation_run_transcript")?
                == ["run_id", "entries_json", "updated_at_ms"]
            && schema_matches_shape_outside_acp_table(
                connection,
                &crate::schema::V17_TABLES,
                true,
            )?
            && schema_objects(connection)? == expected_schema_objects(SchemaGeneration::V17)?)
    }

    fn schema_matches_v16(connection: &Connection) -> Result<bool, StoreError> {
        Ok(table_columns(connection, "acp_detail")? == V17_ACP_COLUMNS
            && table_columns(connection, "automation_run_transcript")?
                == ["run_id", "entries_json", "updated_at_ms"]
            && schema_matches_shape_outside_acp_table(
                connection,
                &crate::schema::V16_TABLES,
                true,
            )?
            && schema_objects(connection)? == expected_schema_objects(SchemaGeneration::V16)?)
    }

    fn schema_matches_v15(connection: &Connection) -> Result<bool, StoreError> {
        Ok(table_columns(connection, "acp_detail")? == V17_ACP_COLUMNS
            && table_columns(connection, "automation_run_transcript")?
                == ["run_id", "entries_json", "updated_at_ms"]
            && schema_matches_shape_outside_acp_table(
                connection,
                &crate::schema::V16_TABLES,
                true,
            )?
            && schema_objects(connection)? == expected_schema_objects(SchemaGeneration::V15)?)
    }

    fn schema_matches_v14(connection: &Connection) -> Result<bool, StoreError> {
        Ok(table_columns(connection, "acp_detail")? == V17_ACP_COLUMNS
            && table_columns(connection, "automation_run_transcript")?
                == ["run_id", "entries_json", "updated_at_ms"]
            && schema_matches_shape_outside_acp_table(
                connection,
                &crate::schema::V16_TABLES,
                true,
            )?
            && schema_objects(connection)? == expected_schema_objects(SchemaGeneration::V14)?)
    }

    fn schema_matches_v13(connection: &Connection) -> Result<bool, StoreError> {
        Ok(table_columns(connection, "acp_detail")? == V17_ACP_COLUMNS
            && table_columns(connection, "automation_run_transcript")?
                == ["run_id", "entries_json", "updated_at_ms"]
            && schema_matches_shape_outside_acp_table(
                connection,
                &crate::schema::V16_TABLES,
                true,
            )?
            && schema_objects(connection)? == expected_schema_objects(SchemaGeneration::V13)?)
    }

    fn schema_matches_v12(connection: &Connection) -> Result<bool, StoreError> {
        Ok(table_columns(connection, "acp_detail")? == V17_ACP_COLUMNS
            && table_columns(connection, "automation_run_transcript")?
                == ["run_id", "entries_json", "updated_at_ms"]
            && schema_matches_shape_outside_acp_table(
                connection,
                &crate::schema::V12_TABLES,
                true,
            )?
            && schema_objects(connection)? == expected_schema_objects(SchemaGeneration::V12)?)
    }

    fn schema_matches_v11(connection: &Connection) -> Result<bool, StoreError> {
        Ok(table_columns(connection, "acp_detail")? == V17_ACP_COLUMNS
            && table_columns(connection, "automation_run_transcript")?
                == ["run_id", "entries_json", "updated_at_ms"]
            && schema_matches_shape_outside_acp_table(
                connection,
                &crate::schema::V12_TABLES,
                true,
            )?
            && schema_objects(connection)? == expected_schema_objects(SchemaGeneration::V11)?)
    }

    fn schema_matches_v10(connection: &Connection) -> Result<bool, StoreError> {
        Ok(table_columns(connection, "acp_detail")? == V17_ACP_COLUMNS
            && table_columns(connection, "automation_run_transcript")?
                == ["run_id", "entries_json", "updated_at_ms"]
            && schema_matches_shape_outside_acp_table(
                connection,
                &crate::schema::V12_TABLES,
                true,
            )?
            && schema_objects(connection)? == expected_schema_objects(SchemaGeneration::V10)?)
    }

    /// v5 与 v6 只差 `acp_detail` 一张表，其余结构必须完全一致才允许就地重建。
    fn schema_matches_v5(connection: &Connection) -> Result<bool, StoreError> {
        Ok(
            table_columns(connection, "acp_detail")? == LEGACY_ACP_COLUMNS
                && schema_matches_shape_outside_acp_table(
                    connection,
                    &crate::schema::V7_TABLES,
                    true,
                )?
                && schema_objects_without_acp_table(connection)?
                    == expected_schema_objects(SchemaGeneration::V7WithoutAcpTable)?,
        )
    }

    /// v6 与 v7 同样只差 `acp_detail` 一张表。
    fn schema_matches_v6(connection: &Connection) -> Result<bool, StoreError> {
        Ok(table_columns(connection, "acp_detail")? == V6_ACP_COLUMNS
            && schema_matches_shape_outside_acp_table(connection, &crate::schema::V7_TABLES, true)?
            && schema_objects_without_acp_table(connection)?
                == expected_schema_objects(SchemaGeneration::V7WithoutAcpTable)?)
    }

    fn schema_matches_v7(connection: &Connection) -> Result<bool, StoreError> {
        Ok(table_columns(connection, "acp_detail")? == V17_ACP_COLUMNS
            && schema_matches_shape_outside_acp_table(connection, &crate::schema::V7_TABLES, true)?
            && schema_objects(connection)? == expected_schema_objects(SchemaGeneration::V7)?)
    }

    fn schema_matches_v9(connection: &Connection) -> Result<bool, StoreError> {
        Ok(table_columns(connection, "acp_detail")? == V17_ACP_COLUMNS
            && table_columns(connection, "automation_run_transcript")?
                == ["run_id", "entries_json", "updated_at_ms"]
            && schema_matches_shape_outside_acp_table(connection, &crate::schema::V9_TABLES, true)?
            && schema_objects(connection)? == expected_schema_objects(SchemaGeneration::V9)?)
    }

    fn schema_matches_v8(connection: &Connection) -> Result<bool, StoreError> {
        Ok(table_columns(connection, "acp_detail")? == V17_ACP_COLUMNS
            && table_columns(connection, "automation_run_transcript")?
                == ["run_id", "entries_json", "updated_at_ms"]
            && schema_matches_shape_outside_acp_table(connection, &crate::schema::V8_TABLES, true)?
            && schema_objects_excluding_transcript(connection)?
                == expected_schema_objects(SchemaGeneration::V8WithoutTranscript)?)
    }

    /// `legacy`：v17 及更早的形状，还有 `kv` 表和带 `collapsed` 列的 `project`。
    fn schema_matches_shape_outside_acp_table(
        connection: &Connection,
        expected_tables: &[&str],
        legacy: bool,
    ) -> Result<bool, StoreError> {
        let tables = table_names(connection)?;
        if tables != expected_tables || !schema_matches_shared_columns(connection, legacy)? {
            return Ok(false);
        }
        // 事件表和跨 Agent 消息表只在旧版本里有（v23 删掉），清单里有才比对。
        let event_tables: [(&str, &[&str]); 7] = [
            (
                "event_log",
                &[
                    "sequence",
                    "event_id",
                    "topic",
                    "aggregate_kind",
                    "aggregate_id",
                    "aggregate_revision",
                    "occurred_at_ms",
                    "envelope_json",
                ],
            ),
            (
                "event_outbox",
                &[
                    "outbox_id",
                    "event_id",
                    "envelope_json",
                    "created_at_ms",
                    "dispatched_sequence",
                ],
            ),
            (
                "subscription_cursor",
                &[
                    "plugin_id",
                    "subscription_id",
                    "last_acked_sequence",
                    "declaration_fingerprint",
                    "updated_at_ms",
                ],
            ),
            (
                "event_dead_letter",
                &[
                    "dead_letter_id",
                    "plugin_id",
                    "subscription_id",
                    "sequence",
                    "event_id",
                    "attempts",
                    "reason",
                    "failed_at_ms",
                ],
            ),
            (
                "event_delivery_retry",
                &[
                    "plugin_id",
                    "subscription_id",
                    "sequence",
                    "event_id",
                    "attempts",
                    "next_attempt_at_ms",
                    "reason",
                ],
            ),
            (
                "command_dedupe",
                &["plugin_id", "command_id", "completed_at_ms", "result_json"],
            ),
            (
                "peer_message_command",
                &[
                    "source_session_id",
                    "command_id",
                    "request_fingerprint",
                    "completed_at_ms",
                    "message_id",
                    "target_session_id",
                ],
            ),
        ];
        for (table, columns) in event_tables {
            if expected_tables.contains(&table) && table_columns(connection, table)? != columns {
                return Ok(false);
            }
        }
        Ok(true)
    }

    fn schema_matches_v1(connection: &Connection) -> Result<bool, StoreError> {
        let acp_columns = table_columns(connection, "acp_detail")?;
        Ok(table_names(connection)?
            == [
                "acp_detail",
                "history_title",
                "kv",
                "launch_entry",
                "layout_node",
                "project",
                "session",
                "session_group",
            ]
            // 真实 v1 库带 multica_* 列；重建过的库可能已经是 v6 或当前形状，
            // 三者都要放行，后续迁移会把它们收敛到同一形状。
            && (acp_columns == LEGACY_ACP_COLUMNS
                || acp_columns == V6_ACP_COLUMNS
                || acp_columns == V17_ACP_COLUMNS)
            && schema_matches_shared_columns(connection, true)?
            && v1_schema_objects(connection)? == expected_schema_objects(SchemaGeneration::V1)?)
    }

    const CURRENT_ACP_COLUMNS: [&str; 10] = [
        "session_id",
        "agent",
        "profile_id",
        "history_session_id",
        "launch_command",
        "pending_prompt",
        "agent_definition_id",
        "automation_id",
        "pending_agent_preset",
        "session_title",
    ];

    /// v7..v17 的 `acp_detail` 形状：还带着分叉列，会话的其余字段散在 `kv` 里。
    const V17_ACP_COLUMNS: [&str; 15] = [
        "session_id",
        "agent",
        "profile_id",
        "history_session_id",
        "launch_command",
        "refresh_launch_from_settings",
        "fork_session_id",
        "fork_title",
        "fork_agent",
        "fork_profile_label",
        "fork_from_history",
        "pending_prompt",
        "pending_delivery_id",
        "agent_definition_id",
        "automation_id",
    ];

    /// v6 的 `acp_detail` 形状：还没有智能体对话与自动化的归属列。
    const V6_ACP_COLUMNS: [&str; 13] = [
        "session_id",
        "agent",
        "profile_id",
        "history_session_id",
        "launch_command",
        "refresh_launch_from_settings",
        "fork_session_id",
        "fork_title",
        "fork_agent",
        "fork_profile_label",
        "fork_from_history",
        "pending_prompt",
        "pending_delivery_id",
    ];

    /// v1..v5 共用的 `acp_detail` 形状，带已下线的 Multica 专用列。
    const LEGACY_ACP_COLUMNS: [&str; 19] = [
        "session_id",
        "agent",
        "profile_id",
        "history_session_id",
        "launch_command",
        "refresh_launch_from_settings",
        "fork_session_id",
        "fork_title",
        "fork_agent",
        "fork_profile_label",
        "fork_from_history",
        "multica_issue_id",
        "multica_workspace_id",
        "multica_issue_title",
        "multica_task_id",
        "multica_parent_comment_id",
        "multica_trigger_comment",
        "pending_prompt",
        "pending_delivery_id",
    ];

    fn schema_matches_shared_columns(
        connection: &Connection,
        legacy: bool,
    ) -> Result<bool, StoreError> {
        let (kv_columns, project_columns): (&[&str], &[&str]) = if legacy {
            (
                &["scope", "key", "value", "value_type", "updated_at_ms"],
                &["root", "position", "collapsed"],
            )
        } else {
            (&[], &["root", "position"])
        };
        // v22 起布局树归客户端：没有 layout_node，会话多一列 `position`，会话组去掉
        // `active_session_id`。v27 起会话组不再存 `project_root`。v17 及更早的形状里都还在。
        let (layout_node_columns, session_columns, session_group_columns): (
            &[&str],
            &[&str],
            &[&str],
        ) = if legacy {
            (
                &[
                    "id",
                    "group_id",
                    "parent_id",
                    "position",
                    "kind",
                    "axis",
                    "session_id",
                    "size_px",
                ],
                &[
                    "id",
                    "group_id",
                    "kind",
                    "cwd",
                    "custom_title",
                    "launch_label",
                    "launch_command",
                ],
                &[
                    "id",
                    "project_root",
                    "position",
                    "active_session_id",
                    "custom_title",
                    "last_updated_at",
                ],
            )
        } else {
            (
                &[],
                &[
                    "id",
                    "group_id",
                    "kind",
                    "cwd",
                    "custom_title",
                    "launch_label",
                    "launch_command",
                    "position",
                ],
                &[
                    "id",
                    "position",
                    "custom_title",
                    "last_updated_at",
                    "archived_at",
                    "workset_id",
                    "closed_workset_root",
                ],
            )
        };
        Ok(table_columns(connection, "history_title")?
            == [
                "agent",
                "profile_id",
                "resume_id",
                "custom_title",
                "updated_at_ms",
            ]
            && table_columns(connection, "kv")? == kv_columns
            && table_columns(connection, "launch_entry")?
                == ["position", "label", "command", "provider"]
            && table_columns(connection, "layout_node")? == layout_node_columns
            && table_columns(connection, "project")? == project_columns
            && table_columns(connection, "session")? == session_columns
            && table_columns(connection, "session_group")? == session_group_columns)
    }

    fn v1_schema_objects(connection: &Connection) -> Result<Vec<SchemaObject>, StoreError> {
        Ok(schema_objects(connection)?
            .into_iter()
            .filter(|object| {
                object.name != "acp_detail"
                    && matches!(
                        object.table_name.as_str(),
                        "acp_detail"
                            | "history_title"
                            | "kv"
                            | "launch_entry"
                            | "layout_node"
                            | "project"
                            | "session"
                            | "session_group"
                    )
            })
            .collect())
    }

    fn schema_objects_without_acp_table(
        connection: &Connection,
    ) -> Result<Vec<SchemaObject>, StoreError> {
        Ok(schema_objects(connection)?
            .into_iter()
            .filter(|object| object.name != "acp_detail")
            .collect())
    }

    fn schema_objects_excluding_transcript(
        connection: &Connection,
    ) -> Result<Vec<SchemaObject>, StoreError> {
        Ok(schema_objects(connection)?
            .into_iter()
            .filter(|object| object.table_name != "automation_run_transcript")
            .collect())
    }

    fn is_v9_automation_schema_object(object: &SchemaObject) -> bool {
        matches!(
            object.table_name.as_str(),
            "automation"
                | "automation_meta"
                | "automation_run"
                | "automation_state"
                | "automation_run_transcript"
        ) || object.name == "automation_run_automation_created_idx"
    }

    fn is_v13_memory_schema_object(object: &SchemaObject) -> bool {
        matches!(
            object.table_name.as_str(),
            "agent_memory_provenance" | "agent_memory_usage"
        )
    }

    fn is_v10_catalog_schema_object(object: &SchemaObject) -> bool {
        matches!(
            object.table_name.as_str(),
            "agent_acp_command"
                | "agent_acp_config_memory"
                | "agent_acp_env"
                | "agent_definition"
                | "agent_profile"
                | "agent_ui_pref"
                | "published_session"
                | "remote_acp_session"
                | "remote_terminal_session"
        )
    }

    #[derive(Clone, Copy)]
    enum SchemaGeneration {
        V1,
        V7,
        V7WithoutAcpTable,
        V8WithoutTranscript,
        V9,
        V10,
        V11,
        V12,
        V13,
        V14,
        V15,
        V16,
        V17,
        Current,
    }

    #[derive(Clone, Debug, PartialEq, Eq)]
    struct SchemaObject {
        object_type: String,
        name: String,
        table_name: String,
        sql: String,
    }

    fn cached_schema_objects(
        slot: &OnceLock<Vec<SchemaObject>>,
        map: impl FnOnce(Vec<SchemaObject>) -> Vec<SchemaObject>,
    ) -> Result<Vec<SchemaObject>, StoreError> {
        if let Some(objects) = slot.get() {
            return Ok(objects.clone());
        }
        // v16 及更早都没有 v17 的设备表，在各版本自己的差异之前统一去掉。
        let objects = map(schema_objects_of(crate::schema::V17_SCHEMA)?
            .into_iter()
            .filter(|object| object.table_name != "paired_device")
            .collect());
        Ok(slot.get_or_init(|| objects.clone()).clone())
    }

    fn expected_schema_objects(
        generation: SchemaGeneration,
    ) -> Result<Vec<SchemaObject>, StoreError> {
        static V1_OBJECTS: OnceLock<Vec<SchemaObject>> = OnceLock::new();
        static V7_OBJECTS: OnceLock<Vec<SchemaObject>> = OnceLock::new();
        static V7_OBJECTS_WITHOUT_ACP: OnceLock<Vec<SchemaObject>> = OnceLock::new();
        static V8_OBJECTS_WITHOUT_TRANSCRIPT: OnceLock<Vec<SchemaObject>> = OnceLock::new();
        static V9_OBJECTS: OnceLock<Vec<SchemaObject>> = OnceLock::new();
        static V10_OBJECTS: OnceLock<Vec<SchemaObject>> = OnceLock::new();
        static V11_OBJECTS: OnceLock<Vec<SchemaObject>> = OnceLock::new();
        static V12_OBJECTS: OnceLock<Vec<SchemaObject>> = OnceLock::new();
        static V13_OBJECTS: OnceLock<Vec<SchemaObject>> = OnceLock::new();
        static V14_OBJECTS: OnceLock<Vec<SchemaObject>> = OnceLock::new();
        static V15_OBJECTS: OnceLock<Vec<SchemaObject>> = OnceLock::new();
        static V16_OBJECTS: OnceLock<Vec<SchemaObject>> = OnceLock::new();
        static V17_OBJECTS: OnceLock<Vec<SchemaObject>> = OnceLock::new();
        static CURRENT_OBJECTS: OnceLock<Vec<SchemaObject>> = OnceLock::new();
        match generation {
            SchemaGeneration::V1 => cached_schema_objects(&V1_OBJECTS, |objects| {
                objects
                    .into_iter()
                    .filter(|object| {
                        object.name != "acp_detail"
                            && matches!(
                                object.table_name.as_str(),
                                "acp_detail"
                                    | "history_title"
                                    | "kv"
                                    | "launch_entry"
                                    | "layout_node"
                                    | "project"
                                    | "session"
                                    | "session_group"
                            )
                    })
                    .collect()
            }),
            SchemaGeneration::V7 => cached_schema_objects(&V7_OBJECTS, |objects| {
                objects
                    .into_iter()
                    .filter(|object| {
                        !is_v9_automation_schema_object(object)
                            && !is_v10_catalog_schema_object(object)
                            && !is_v13_memory_schema_object(object)
                    })
                    .collect()
            }),
            SchemaGeneration::V7WithoutAcpTable => {
                cached_schema_objects(&V7_OBJECTS_WITHOUT_ACP, |objects| {
                    objects
                        .into_iter()
                        .filter(|object| {
                            object.name != "acp_detail"
                                && !is_v9_automation_schema_object(object)
                                && !is_v10_catalog_schema_object(object)
                                && !is_v13_memory_schema_object(object)
                        })
                        .collect()
                })
            }
            SchemaGeneration::V8WithoutTranscript => {
                cached_schema_objects(&V8_OBJECTS_WITHOUT_TRANSCRIPT, |objects| {
                    objects
                        .into_iter()
                        .filter(|object| {
                            object.table_name != "automation_run_transcript"
                                && !matches!(
                                    object.table_name.as_str(),
                                    "automation"
                                        | "automation_meta"
                                        | "automation_run"
                                        | "automation_state"
                                )
                                && object.name != "automation_run_automation_created_idx"
                                && !is_v10_catalog_schema_object(object)
                                && !is_v13_memory_schema_object(object)
                        })
                        .collect()
                })
            }
            SchemaGeneration::V9 => cached_schema_objects(&V9_OBJECTS, |objects| {
                objects
                    .into_iter()
                    .filter(|object| {
                        !is_v10_catalog_schema_object(object)
                            && !is_v13_memory_schema_object(object)
                    })
                    .collect()
            }),
            SchemaGeneration::V10 => cached_schema_objects(&V10_OBJECTS, |objects| {
                let mut objects: Vec<_> = objects
                    .into_iter()
                    .filter(|object| !is_v13_memory_schema_object(object))
                    .collect();
                strip_agent_definition_mcp_column(&mut objects);
                strip_agent_definition_memory_column(&mut objects);
                strip_agent_definition_model_columns(&mut objects);
                for object in &mut objects {
                    if matches!(
                        object.table_name.as_str(),
                        "agent_acp_env" | "agent_acp_config_memory" | "agent_definition"
                    ) {
                        object.sql = object.sql.replace("engine_kind_id", "agent_id");
                    }
                }
                objects
            }),
            SchemaGeneration::V11 => cached_schema_objects(&V11_OBJECTS, |objects| {
                let mut objects: Vec<_> = objects
                    .into_iter()
                    .filter(|object| !is_v13_memory_schema_object(object))
                    .collect();
                strip_agent_definition_mcp_column(&mut objects);
                strip_agent_definition_memory_column(&mut objects);
                strip_agent_definition_model_columns(&mut objects);
                objects
            }),
            SchemaGeneration::V12 => cached_schema_objects(&V12_OBJECTS, |objects| {
                let mut objects: Vec<_> = objects
                    .into_iter()
                    .filter(|object| !is_v13_memory_schema_object(object))
                    .collect();
                strip_agent_definition_mcp_column(&mut objects);
                strip_agent_definition_memory_column(&mut objects);
                objects
            }),
            SchemaGeneration::V13 => cached_schema_objects(&V13_OBJECTS, |mut objects| {
                strip_agent_definition_mcp_column(&mut objects);
                strip_agent_definition_memory_column(&mut objects);
                objects
            }),
            SchemaGeneration::V14 => cached_schema_objects(&V14_OBJECTS, |mut objects| {
                strip_agent_definition_mcp_column(&mut objects);
                objects
            }),
            SchemaGeneration::V15 => cached_schema_objects(&V15_OBJECTS, |mut objects| {
                for object in &mut objects {
                    if object.name == "agent_definition" {
                        object.sql = object
                            .sql
                            .replace(MCP_COLUMN_NORMALIZED, MCP_COLUMN_V15_NORMALIZED);
                    }
                }
                objects
            }),
            SchemaGeneration::V16 => cached_schema_objects(&V16_OBJECTS, |objects| objects),
            SchemaGeneration::V17 => frozen_schema_objects(&V17_OBJECTS, crate::schema::V17_SCHEMA),
            SchemaGeneration::Current => {
                frozen_schema_objects(&CURRENT_OBJECTS, crate::schema::CREATE_SCHEMA)
            }
        }
    }

    fn frozen_schema_objects(
        slot: &OnceLock<Vec<SchemaObject>>,
        schema: &str,
    ) -> Result<Vec<SchemaObject>, StoreError> {
        if let Some(objects) = slot.get() {
            return Ok(objects.clone());
        }
        let objects = schema_objects_of(schema)?;
        Ok(slot.get_or_init(|| objects.clone()).clone())
    }

    fn schema_objects_of(schema: &str) -> Result<Vec<SchemaObject>, StoreError> {
        let connection = Connection::open_in_memory()?;
        connection.execute_batch(schema)?;
        schema_objects(&connection)
    }

    fn schema_objects(connection: &Connection) -> Result<Vec<SchemaObject>, StoreError> {
        let mut statement = connection.prepare(
            "SELECT type, name, tbl_name, sql FROM sqlite_schema
                 WHERE name NOT LIKE 'sqlite_%'
                   AND type IN ('table', 'index')
                   AND sql IS NOT NULL
                 ORDER BY type, name",
        )?;
        statement
            .query_map([], |row| {
                Ok(SchemaObject {
                    object_type: row.get(0)?,
                    name: row.get(1)?,
                    table_name: row.get(2)?,
                    sql: normalize_schema_sql(&row.get::<_, String>(3)?),
                })
            })?
            .collect::<Result<Vec<_>, _>>()
            .map_err(StoreError::from)
    }

    fn normalize_schema_sql(sql: &str) -> String {
        sql.chars()
            .filter(|character| !character.is_whitespace())
            .flat_map(char::to_lowercase)
            .collect()
    }

    /// `mcp_servers_json` 列定义去空白、转小写后的样子：当前（v16 起）和 v15。
    const MCP_COLUMN_NORMALIZED: &str = "mcp_servers_jsonblobnotnulldefaultx'5b5d',";
    const MCP_COLUMN_V15_NORMALIZED: &str = "mcp_servers_jsonblobnotnulldefault'[]',";

    fn strip_agent_definition_mcp_column(objects: &mut [SchemaObject]) {
        for object in objects {
            if object.name == "agent_definition" {
                object.sql = object.sql.replace(MCP_COLUMN_NORMALIZED, "");
            }
        }
    }

    fn strip_agent_definition_memory_column(objects: &mut [SchemaObject]) {
        const NEEDLE: &str = "memory_enabledintegernotnulldefault1check(memory_enabledin(0,1)),";
        for object in objects {
            if object.name == "agent_definition" {
                object.sql = object.sql.replace(NEEDLE, "");
            }
        }
    }

    fn strip_agent_definition_model_columns(objects: &mut [SchemaObject]) {
        const NEEDLE: &str = "model_providertextnotnulldefault'',model_idtextnotnulldefault'',";
        for object in objects {
            if object.name == "agent_definition" {
                object.sql = object.sql.replace(NEEDLE, "");
            }
        }
    }

    fn table_names(connection: &Connection) -> Result<Vec<String>, StoreError> {
        let mut statement = connection.prepare(
            "SELECT name FROM sqlite_schema
                 WHERE type = 'table' AND name NOT LIKE 'sqlite_%'
                 ORDER BY name",
        )?;
        statement
            .query_map([], |row| row.get::<_, String>(0))?
            .collect::<Result<Vec<_>, _>>()
            .map_err(StoreError::from)
    }

    pub(super) fn table_columns(
        connection: &Connection,
        table: &str,
    ) -> Result<Vec<String>, StoreError> {
        let mut statement = connection.prepare(&format!("PRAGMA table_info({table})"))?;
        let columns = statement
            .query_map([], |row| row.get::<_, String>(1))?
            .collect::<Result<Vec<_>, _>>()?;
        Ok(columns)
    }

    fn create_current_schema(transaction: &rusqlite::Transaction<'_>) -> Result<(), StoreError> {
        transaction.execute_batch(crate::schema::CREATE_SCHEMA)?;
        transaction
            .execute_batch(crate::schema::ENSURE_WORKSPACE_EPOCH)
            .map_err(StoreError::from)
    }

    fn require_regular_private_file(path: &Path) -> Result<(), StoreError> {
        match std::fs::symlink_metadata(path) {
            Ok(metadata) if metadata.is_file() => set_owner_only(path),
            Ok(_) => Err(StoreError::NotRegularFile {
                path: path.to_path_buf(),
            }),
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => {
                Err(super::missing_database_error(path))
            }
            Err(error) => Err(error.into()),
        }
    }

    fn ensure_absent_or_create_private_file(path: &Path) -> Result<(), StoreError> {
        // 不预建 0 字节文件。SQLite 自己 CREATE；预建空文件正是事故里空库的来源。
        match std::fs::symlink_metadata(path) {
            Ok(metadata) if metadata.is_file() => set_owner_only(path),
            Ok(_) => Err(StoreError::NotRegularFile {
                path: path.to_path_buf(),
            }),
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => Ok(()),
            Err(error) => Err(error.into()),
        }
    }

    fn secure_sidecar_permissions(path: &Path) {
        let _ = set_owner_only(path);
        let raw = path.as_os_str().to_string_lossy();
        for suffix in ["-wal", "-shm"] {
            let sidecar = std::path::PathBuf::from(format!("{raw}{suffix}"));
            if sidecar.exists() {
                let _ = set_owner_only(&sidecar);
            }
        }
    }

    #[cfg(unix)]
    fn set_owner_only(path: &Path) -> Result<(), StoreError> {
        use std::os::unix::fs::PermissionsExt;
        std::fs::set_permissions(path, std::fs::Permissions::from_mode(0o600))
            .map_err(StoreError::from)
    }

    #[cfg(not(unix))]
    fn set_owner_only(_path: &Path) -> Result<(), StoreError> {
        Ok(())
    }
}

#[cfg(any(target_os = "ios", target_os = "android"))]
mod imp {
    use super::StoreError;
    use std::path::Path;

    #[derive(Clone)]
    pub(super) struct Backend;

    impl Backend {
        pub(super) fn open(_path: &Path) -> Result<Self, StoreError> {
            unsupported()
        }

        pub(super) fn create(_path: &Path) -> Result<Self, StoreError> {
            unsupported()
        }

        pub(super) fn open_or_create(_path: &Path) -> Result<Self, StoreError> {
            unsupported()
        }
    }

    pub(super) fn read_user_version(_path: &Path) -> Option<u32> {
        None
    }

    fn unsupported<T>() -> Result<T, StoreError> {
        Err(StoreError::SqliteDisabledOnMobile)
    }

    pub(super) fn runtime_id(_backend: &Backend) -> Result<Option<String>, StoreError> {
        unsupported()
    }
    pub(super) fn checkpoint_wal_truncate(_backend: &Backend) -> Result<(), StoreError> {
        unsupported()
    }
    pub(super) fn put_runtime_id(_backend: &Backend, _runtime_id: &str) -> Result<(), StoreError> {
        unsupported()
    }
    pub(super) fn workspace_catalog_revision(_backend: &Backend) -> Result<u64, StoreError> {
        unsupported()
    }
    pub(super) fn workspace_directory(
        _backend: &Backend,
    ) -> Result<(super::WorkspaceCatalogVersion, super::WorkspaceSnapshot), StoreError> {
        unsupported()
    }
    pub(super) fn create_workspace_conversation(
        _backend: &Backend,
        _conversation: &super::WorkspaceSessionRecord,
    ) -> Result<super::WorkspaceDirectoryCommit, StoreError> {
        unsupported()
    }
    pub(super) fn update_workspace_conversation(
        _backend: &Backend,
        _conversation: &super::WorkspaceSessionRecord,
    ) -> Result<super::WorkspaceDirectoryCommit, StoreError> {
        unsupported()
    }
    pub(super) fn delete_workspace_conversation(
        _backend: &Backend,
        _id: &str,
    ) -> Result<
        (
            super::WorkspaceDirectoryCommit,
            Option<super::WorkspaceSessionRecord>,
        ),
        StoreError,
    > {
        unsupported()
    }
    pub(super) fn open_workspace_project(
        _backend: &Backend,
        _root: &str,
    ) -> Result<super::WorkspaceDirectoryCommit, StoreError> {
        unsupported()
    }
    pub(super) fn close_workspace_project(
        _backend: &Backend,
        _root: &str,
    ) -> Result<super::WorkspaceDirectoryCommit, StoreError> {
        unsupported()
    }
    pub(super) fn set_workspace_project_repositories(
        _backend: &Backend,
        _project_root: &str,
        _repositories: &[super::WorkspaceProjectRepositoryRecord],
    ) -> Result<super::WorkspaceDirectoryCommit, StoreError> {
        unsupported()
    }
    pub(super) fn project_repositories_initialized(
        _backend: &Backend,
        _root: &str,
    ) -> Result<bool, StoreError> {
        unsupported()
    }
    pub(super) fn create_workspace_workset(
        _backend: &Backend,
        _workset: &super::WorkspaceWorksetRecord,
    ) -> Result<super::WorkspaceDirectoryCommit, StoreError> {
        unsupported()
    }
    pub(super) fn rename_workspace_workset(
        _backend: &Backend,
        _workset: &super::WorkspaceWorksetRecord,
    ) -> Result<super::WorkspaceDirectoryCommit, StoreError> {
        unsupported()
    }
    pub(super) fn delete_workspace_workset(
        _backend: &Backend,
        _id: &str,
    ) -> Result<super::WorkspaceDirectoryCommit, StoreError> {
        unsupported()
    }
    pub(super) fn rename_workspace_acp_conversation(
        _backend: &Backend,
        _sid: &str,
        _title: Option<&str>,
    ) -> Result<super::WorkspaceDirectoryCommit, StoreError> {
        unsupported()
    }
    pub(super) fn write_workspace(
        _backend: &Backend,
        _change: impl FnOnce(&rusqlite::Transaction<'_>) -> Result<bool, StoreError>,
    ) -> Result<super::WorkspaceDirectoryCommit, StoreError> {
        unsupported()
    }
    pub(super) fn history_agent_binding(
        _backend: &Backend,
        _agent: &str,
        _profile_id: &str,
        _resume_id: &str,
    ) -> Result<Option<String>, StoreError> {
        unsupported()
    }
    pub(super) fn history_agent_bindings(
        _backend: &Backend,
        _agent: &str,
        _profile_id: &str,
    ) -> Result<std::collections::BTreeMap<String, String>, StoreError> {
        unsupported()
    }
    pub(super) fn default_conversation_agent(
        _backend: &Backend,
    ) -> Result<Option<String>, StoreError> {
        unsupported()
    }
    pub(super) fn put_default_conversation_agent(
        _backend: &Backend,
        _agent_definition_id: Option<&str>,
    ) -> Result<(), StoreError> {
        unsupported()
    }
    pub(super) fn new_session_pins(_backend: &Backend) -> Result<Vec<String>, StoreError> {
        unsupported()
    }
    pub(super) fn put_new_session_pins(
        _backend: &Backend,
        _pins: &[String],
    ) -> Result<(), StoreError> {
        unsupported()
    }
    pub(super) fn memory_settings(
        _backend: &Backend,
    ) -> Result<super::MemorySettingsRecord, StoreError> {
        unsupported()
    }
    pub(super) fn modify_memory_settings<E: From<StoreError>>(
        _backend: &Backend,
        _modify: impl FnOnce(&mut super::MemorySettingsRecord) -> Result<(), E>,
    ) -> Result<super::MemorySettingsRecord, E> {
        Err(StoreError::SqliteDisabledOnMobile.into())
    }
    pub(super) fn auto_model_providers(_backend: &Backend) -> Result<Vec<String>, StoreError> {
        unsupported()
    }
    pub(super) fn put_auto_model_providers(
        _backend: &Backend,
        _providers: &[String],
    ) -> Result<(), StoreError> {
        unsupported()
    }

    pub(super) fn put_automation_run_transcript(
        _backend: &Backend,
        _run_id: &str,
        _entries_json: &[u8],
    ) -> Result<(), StoreError> {
        unsupported()
    }
    pub(super) fn get_automation_run_transcript(
        _backend: &Backend,
        _run_id: &str,
    ) -> Result<Option<Vec<u8>>, StoreError> {
        unsupported()
    }
    pub(super) fn automation_rows(_backend: &Backend) -> Result<super::AutomationRows, StoreError> {
        unsupported()
    }
    pub(super) fn automations(
        _backend: &Backend,
    ) -> Result<Vec<super::AutomationRecord>, StoreError> {
        unsupported()
    }
    pub(super) fn automation_run(
        _backend: &Backend,
        _run_id: &str,
    ) -> Result<Option<super::AutomationRunRecord>, StoreError> {
        unsupported()
    }
    pub(super) fn apply_automation_change(
        _backend: &Backend,
        _change: &super::AutomationChange,
    ) -> Result<(), StoreError> {
        unsupported()
    }
    pub(super) fn get_launch_snapshot(
        _backend: &Backend,
    ) -> Result<Option<super::LaunchSnapshot>, StoreError> {
        unsupported()
    }
    pub(super) fn put_launch_snapshot(
        _backend: &Backend,
        _snapshot: &super::LaunchSnapshot,
    ) -> Result<(), StoreError> {
        unsupported()
    }
    pub(super) fn history_title(
        _backend: &Backend,
        _agent: &str,
        _profile_id: &str,
        _resume_id: &str,
    ) -> Result<Option<String>, StoreError> {
        unsupported()
    }
    pub(super) fn history_titles(
        _backend: &Backend,
        _agent: &str,
        _profile_id: &str,
    ) -> Result<std::collections::BTreeMap<String, String>, StoreError> {
        unsupported()
    }
    pub(super) fn all_history_titles(
        _backend: &Backend,
    ) -> Result<Vec<super::HistoryTitleRecord>, StoreError> {
        unsupported()
    }
    pub(super) fn session_agent_definition_ids(
        _backend: &Backend,
    ) -> Result<std::collections::BTreeMap<String, String>, StoreError> {
        unsupported()
    }
    pub(super) fn remember_history_session_id(
        _backend: &Backend,
        _session_id: &str,
        _history_id: &str,
    ) -> Result<Option<super::WorkspaceDirectoryCommit>, StoreError> {
        unsupported()
    }
    pub(super) fn history_session_id(
        _backend: &Backend,
        _session_id: &str,
    ) -> Result<Option<String>, StoreError> {
        unsupported()
    }
    pub(super) fn stored_history_identity(
        _backend: &Backend,
        _session_id: &str,
    ) -> Result<super::StoredHistoryIdentity, StoreError> {
        unsupported()
    }
    pub(super) fn clear_history_session_id(
        _backend: &Backend,
        _session_id: &str,
    ) -> Result<super::WorkspaceDirectoryCommit, StoreError> {
        unsupported()
    }
    pub(super) fn agent_config(_backend: &Backend) -> Result<super::AgentConfig, StoreError> {
        unsupported()
    }
    pub(super) fn apply_agent_prefs_change(
        _backend: &Backend,
        _change: &super::AgentPrefsChange,
    ) -> Result<(), StoreError> {
        unsupported()
    }
    pub(super) fn insert_agent_definition(
        _backend: &Backend,
        _record: &super::AgentDefinitionRecord,
    ) -> Result<(), StoreError> {
        unsupported()
    }
    pub(super) fn modify_agent_definition<E: From<StoreError>>(
        _backend: &Backend,
        _id: &str,
        _modify: impl FnOnce(&mut super::AgentDefinitionRecord) -> Result<(), E>,
    ) -> Result<Option<super::AgentDefinitionRecord>, E> {
        Err(StoreError::SqliteDisabledOnMobile.into())
    }
    pub(super) fn delete_agent_definition(
        _backend: &Backend,
        _id: &str,
    ) -> Result<bool, StoreError> {
        unsupported()
    }
    pub(super) fn record_memory_read(
        _backend: &Backend,
        _scope: &str,
        _file_name: &str,
        _now_ms: i64,
    ) -> Result<(), StoreError> {
        unsupported()
    }
    pub(super) fn record_memory_write(
        _backend: &Backend,
        _scope: &str,
        _file_name: &str,
        _trust: super::MemoryTrust,
        _reason: &str,
        _session_id: &str,
        _now_ms: i64,
    ) -> Result<(), StoreError> {
        unsupported()
    }
    pub(super) fn approve_memory(
        _backend: &Backend,
        _scope: &str,
        _file_name: &str,
        _now_ms: i64,
    ) -> Result<bool, StoreError> {
        unsupported()
    }
    pub(super) fn get_memory_provenance(
        _backend: &Backend,
        _scope: &str,
        _file_name: &str,
    ) -> Result<Option<super::MemoryProvenanceRecord>, StoreError> {
        unsupported()
    }
    pub(super) fn commit_legacy_memory_backfill(
        _backend: &Backend,
        _files: &[(String, String, i64)],
        _reason: &str,
        _session_id: &str,
        _now_ms: i64,
    ) -> Result<(), StoreError> {
        unsupported()
    }
    pub(super) fn memory_legacy_trust_backfill_done(
        _backend: &Backend,
    ) -> Result<bool, StoreError> {
        unsupported()
    }
    pub(super) fn mark_memory_legacy_trust_backfill_done(
        _backend: &Backend,
        _now_ms: i64,
    ) -> Result<(), StoreError> {
        unsupported()
    }
    pub(super) fn forget_memory(
        _backend: &Backend,
        _scope: &str,
        _file_name: &str,
    ) -> Result<(), StoreError> {
        unsupported()
    }
    pub(super) fn memory_meta(
        _backend: &Backend,
        _scope: &str,
    ) -> Result<super::MemoryMetaSnapshot, StoreError> {
        unsupported()
    }
    pub(super) fn list_paired_devices(
        _backend: &Backend,
    ) -> Result<Vec<super::PairedDevice>, StoreError> {
        unsupported()
    }
    pub(super) fn paired_device(
        _backend: &Backend,
        _endpoint_id: &str,
    ) -> Result<Option<super::PairedDevice>, StoreError> {
        unsupported()
    }
    pub(super) fn put_paired_device(
        _backend: &Backend,
        _device: &super::PairedDevice,
    ) -> Result<(), StoreError> {
        unsupported()
    }
    pub(super) fn delete_paired_device(
        _backend: &Backend,
        _endpoint_id: &str,
    ) -> Result<bool, StoreError> {
        unsupported()
    }
    pub(super) fn agent_groups_overview(
        _backend: &Backend,
    ) -> Result<super::AgentGroupsOverview, StoreError> {
        unsupported()
    }
    pub(super) fn agent_group(
        _backend: &Backend,
        _id: &str,
    ) -> Result<Option<super::AgentGroupRecord>, StoreError> {
        unsupported()
    }
    pub(super) fn insert_agent_group(
        _backend: &Backend,
        _group: &super::AgentGroupRecord,
    ) -> Result<(), StoreError> {
        unsupported()
    }
    pub(super) fn update_agent_group(
        _backend: &Backend,
        _id: &str,
        _patch: &super::AgentGroupPatch,
        _now_ms: i64,
    ) -> Result<super::AgentGroupRecord, StoreError> {
        unsupported()
    }
    pub(super) fn delete_agent_group(
        _backend: &Backend,
        _id: &str,
    ) -> Result<Vec<super::AgentGroupMemberRecord>, StoreError> {
        unsupported()
    }
    pub(super) fn agent_group_members(
        _backend: &Backend,
        _group_id: &str,
        _include_removed: bool,
    ) -> Result<Vec<super::AgentGroupMemberRecord>, StoreError> {
        unsupported()
    }
    pub(super) fn agent_group_member(
        _backend: &Backend,
        _id: &str,
    ) -> Result<Option<super::AgentGroupMemberRecord>, StoreError> {
        unsupported()
    }
    pub(super) fn agent_group_member_by_session(
        _backend: &Backend,
        _group_id: &str,
        _session_id: &str,
    ) -> Result<Option<super::AgentGroupMemberRecord>, StoreError> {
        unsupported()
    }
    pub(super) fn insert_agent_group_member(
        _backend: &Backend,
        _member: &super::AgentGroupMemberRecord,
    ) -> Result<super::AgentGroupMemberRecord, StoreError> {
        unsupported()
    }
    pub(super) fn update_agent_group_member(
        _backend: &Backend,
        _id: &str,
        _patch: &super::AgentGroupMemberPatch,
        _now_ms: i64,
    ) -> Result<super::AgentGroupMemberRecord, StoreError> {
        unsupported()
    }
    pub(super) fn remove_agent_group_member(
        _backend: &Backend,
        _id: &str,
        _now_ms: i64,
    ) -> Result<super::AgentGroupMemberRecord, StoreError> {
        unsupported()
    }
    pub(super) fn append_agent_group_message(
        _backend: &Backend,
        _message: &super::NewAgentGroupMessage,
        _mentions: &[super::NewAgentGroupMention],
    ) -> Result<
        (
            super::AgentGroupMessageRecord,
            Vec<super::AgentGroupMentionRecord>,
            bool,
        ),
        StoreError,
    > {
        unsupported()
    }
    pub(super) fn agent_group_message(
        _backend: &Backend,
        _id: &str,
    ) -> Result<Option<super::AgentGroupMessageRecord>, StoreError> {
        unsupported()
    }
    pub(super) fn agent_group_messages(
        _backend: &Backend,
        _group_id: &str,
        _before_seq: Option<i64>,
        _limit: usize,
    ) -> Result<Vec<super::AgentGroupMessageRecord>, StoreError> {
        unsupported()
    }
    pub(super) fn agent_group_messages_since(
        _backend: &Backend,
        _group_id: &str,
        _after_seq: i64,
        _limit: usize,
    ) -> Result<super::AgentGroupMessagesSince, StoreError> {
        unsupported()
    }
    pub(super) fn agent_group_mentions(
        _backend: &Backend,
        _message_ids: &[String],
    ) -> Result<Vec<super::AgentGroupMentionRecord>, StoreError> {
        unsupported()
    }
    pub(super) fn agent_group_wake_plan(
        _backend: &Backend,
        _member_id: &str,
    ) -> Result<Option<super::AgentGroupWakePlan>, StoreError> {
        unsupported()
    }
    pub(super) fn agent_group_hops_since_user(
        _backend: &Backend,
        _group_id: &str,
    ) -> Result<u32, StoreError> {
        unsupported()
    }
    pub(super) fn settle_agent_group_wake(
        _backend: &Backend,
        _member_id: &str,
        _up_to_seq: i64,
        _failure: Option<&str>,
        _now_ms: i64,
    ) -> Result<Vec<String>, StoreError> {
        unsupported()
    }
    pub(super) fn agent_group_members_awaiting_wake(
        _backend: &Backend,
    ) -> Result<Vec<super::AgentGroupMemberRecord>, StoreError> {
        unsupported()
    }
    pub(super) fn list_peer_nodes(
        _backend: &Backend,
    ) -> Result<Vec<super::PeerNodeRecord>, StoreError> {
        unsupported()
    }
    pub(super) fn peer_node(
        _backend: &Backend,
        _runtime_id: &str,
    ) -> Result<Option<super::PeerNodeRecord>, StoreError> {
        unsupported()
    }
    pub(super) fn peer_node_by_endpoint(
        _backend: &Backend,
        _endpoint_id: &str,
    ) -> Result<Option<super::PeerNodeRecord>, StoreError> {
        unsupported()
    }
    pub(super) fn put_peer_node(
        _backend: &Backend,
        _peer: &super::PeerNodeRecord,
    ) -> Result<(), StoreError> {
        unsupported()
    }
    pub(super) fn delete_peer_node(
        _backend: &Backend,
        _runtime_id: &str,
    ) -> Result<bool, StoreError> {
        unsupported()
    }
    pub(super) fn touch_paired_device(
        _backend: &Backend,
        _endpoint_id: &str,
        _now_ms: i64,
    ) -> Result<(), StoreError> {
        unsupported()
    }
    pub(super) fn published_sessions(
        _backend: &Backend,
    ) -> Result<Vec<super::PublishedSessionRecord>, StoreError> {
        unsupported()
    }
    pub(super) fn write_published_sessions(
        _backend: &Backend,
        _upserts: &[super::PublishedSessionRecord],
        _deletes: &[String],
    ) -> Result<(), StoreError> {
        unsupported()
    }
    pub(super) fn get_remote_config_snapshot(
        _backend: &Backend,
    ) -> Result<Option<super::RemoteConfigSnapshot>, StoreError> {
        unsupported()
    }
    pub(super) fn put_remote_config_snapshot(
        _backend: &Backend,
        _snapshot: &super::RemoteConfigSnapshot,
    ) -> Result<(), StoreError> {
        unsupported()
    }
    pub(super) fn get_terminal_theme_snapshot(
        _backend: &Backend,
    ) -> Result<Option<super::TerminalThemeSnapshot>, StoreError> {
        unsupported()
    }
    pub(super) fn put_terminal_theme_snapshot(
        _backend: &Backend,
        _snapshot: &super::TerminalThemeSnapshot,
    ) -> Result<(), StoreError> {
        unsupported()
    }
    pub(super) fn quota_cache(
        _backend: &Backend,
    ) -> Result<Vec<super::QuotaCacheStatusRecord>, StoreError> {
        unsupported()
    }
    pub(super) fn put_quota_cache(
        _backend: &Backend,
        _statuses: &[super::QuotaCacheStatusRecord],
    ) -> Result<(), StoreError> {
        unsupported()
    }
    pub(super) fn quota_provider_prefs(
        _backend: &Backend,
    ) -> Result<Vec<super::QuotaProviderPref>, StoreError> {
        unsupported()
    }
    pub(super) fn set_quota_provider_enabled(
        _backend: &Backend,
        _provider_id: &str,
        _enabled: bool,
    ) -> Result<(), StoreError> {
        unsupported()
    }
    pub(super) fn set_quota_keychain_denied(
        _backend: &Backend,
        _provider_id: &str,
        _denied: bool,
    ) -> Result<(), StoreError> {
        unsupported()
    }
}

#[cfg(all(test, not(any(target_os = "ios", target_os = "android"))))]
mod tests {
    use super::*;
    use serde_json::json;
    use std::time::{SystemTime, UNIX_EPOCH};

    fn temp_dir(name: &str) -> TempDir {
        let nonce = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .unwrap()
            .as_nanos();
        let path = PathBuf::from(env!("CARGO_MANIFEST_DIR"))
            .join("../../target/smelt-store-tests")
            .join(format!("{name}-{}-{nonce}", std::process::id()));
        std::fs::create_dir_all(&path).unwrap();
        TempDir { path }
    }

    /// 测试结束再删目录。库连接比这个值后声明，会先关掉；Windows 不能删还开着的数据库文件。
    struct TempDir {
        path: PathBuf,
    }

    impl std::ops::Deref for TempDir {
        type Target = Path;

        fn deref(&self) -> &Path {
            &self.path
        }
    }

    impl Drop for TempDir {
        fn drop(&mut self) {
            let _ = std::fs::remove_dir_all(&self.path);
        }
    }

    #[test]
    fn schema_version_reads_without_creating_or_migrating() {
        // 不在的文件：None，且不许建库。
        let dir = temp_dir("schema-version-missing");
        let missing = dir.join(DATABASE_FILE_NAME);
        assert_eq!(Store::schema_version(&missing), None);
        assert!(!missing.exists());

        // 建库后读到当前版本；读操作不改变 user_version。
        let path = dir.join("v.sqlite3");
        let before = Store::open_or_create(&path).unwrap();
        drop(before);
        assert_eq!(Store::schema_version(&path), Some(STORE_SCHEMA_VERSION));
        assert_eq!(Store::schema_version(&path), Some(STORE_SCHEMA_VERSION));
    }

    /// v17 的完整结构（冻结的 `V17_SCHEMA`）。
    fn create_v17_schema(connection: &rusqlite::Connection) {
        connection.execute_batch(crate::schema::V17_SCHEMA).unwrap();
    }

    /// v16 的完整结构：v17 去掉设备表。更早版本的夹具在它上面再改。
    fn create_v16_schema(connection: &rusqlite::Connection) {
        connection.execute_batch(crate::schema::V17_SCHEMA).unwrap();
        connection
            .execute_batch("DROP TABLE paired_device;")
            .unwrap();
    }

    fn v1_schema() -> &'static str {
        static SCHEMA: std::sync::OnceLock<String> = std::sync::OnceLock::new();
        SCHEMA
            .get_or_init(|| {
                let base = crate::schema::V17_SCHEMA
                    .split("CREATE TABLE event_log")
                    .next()
                    .unwrap();
                // v1..v5 的 acp_detail 带 Multica 专用列，夹具必须复刻真实旧库，
                // 否则迁移路径等于没被测到。
                // v7 才引入的智能体归属列同理要先摘掉。
                let base = base.replace(
                    "  pending_delivery_id TEXT,\n  agent_definition_id TEXT,\n  automation_id TEXT,\n",
                    "  pending_delivery_id TEXT,\n",
                );
                assert!(
                    !base.contains("agent_definition_id"),
                    "acp_detail fixture patch missed the v7 columns"
                );
                let with_columns = base.replace(
                    "  fork_from_history INTEGER NOT NULL DEFAULT 0 CHECK (fork_from_history IN (0, 1)),\n  pending_prompt TEXT,",
                    "  fork_from_history INTEGER NOT NULL DEFAULT 0 CHECK (fork_from_history IN (0, 1)),\n\
                     \x20 multica_issue_id TEXT,\n\
                     \x20 multica_workspace_id TEXT,\n\
                     \x20 multica_issue_title TEXT,\n\
                     \x20 multica_task_id TEXT,\n\
                     \x20 multica_parent_comment_id TEXT,\n\
                     \x20 multica_trigger_comment TEXT,\n\
                     \x20 pending_prompt TEXT,",
                );
                assert_ne!(with_columns, base, "acp_detail fixture patch missed columns");
                let patched = with_columns.replace(
                    "    OR (fork_session_id IS NOT NULL AND fork_title IS NOT NULL)\n  )\n);",
                    "    OR (fork_session_id IS NOT NULL AND fork_title IS NOT NULL)\n  ),\n\
                     \x20 CHECK (\n\
                     \x20   (multica_issue_id IS NULL AND multica_workspace_id IS NULL)\n\
                     \x20   OR (multica_issue_id IS NOT NULL AND multica_workspace_id IS NOT NULL)\n\
                     \x20 )\n);",
                );
                assert_ne!(patched, with_columns, "acp_detail fixture patch missed check");
                patched
            })
            .as_str()
    }

    fn v2_schema() -> String {
        format!("{}\n{}", v1_schema(), crate::schema::MIGRATE_V1_TO_V2)
    }

    fn v3_schema() -> String {
        format!(
            "{}\n{}\n{}",
            v1_schema(),
            crate::schema::MIGRATE_V1_TO_V2,
            crate::schema::MIGRATE_V2_TO_V3
        )
    }

    fn v4_schema() -> String {
        format!("{}\n{}", v3_schema(), crate::schema::MIGRATE_V3_TO_V4)
    }

    fn v5_schema() -> String {
        format!("{}\n{}", v4_schema(), crate::schema::MIGRATE_V4_TO_V5)
    }

    fn v6_schema() -> String {
        format!("{}\n{}", v5_schema(), crate::schema::MIGRATE_V5_TO_V6)
    }

    fn v7_schema() -> String {
        format!("{}\n{}", v6_schema(), crate::schema::MIGRATE_V6_TO_V7)
    }

    fn v9_schema() -> String {
        let schema = crate::schema::V17_SCHEMA;
        let cut = schema
            .find("CREATE TABLE agent_ui_pref")
            .expect("v10 catalog tables follow automation tables in V17_SCHEMA");
        schema[..cut].to_string()
    }

    fn v10_schema() -> String {
        format!("{}\n{}", v9_schema(), crate::schema::MIGRATE_V9_TO_V10)
    }

    #[test]
    fn memory_metadata_round_trip_and_follows_the_agent() {
        let dir = temp_dir("memory-meta");
        let store = Store::open_or_create(dir.join(DATABASE_FILE_NAME)).unwrap();
        let agent = memory_scope_for_agent("agent-1");
        store
            .insert_agent_definition(&AgentDefinitionRecord {
                id: "agent-1".into(),
                name: "写作".into(),
                description: String::new(),
                engine_kind_id: "pi".into(),
                prompt: String::new(),
                plugins_json: b"[]".to_vec(),
                mcp_servers_json: b"[]".to_vec(),
                context_folders_json: b"[]".to_vec(),
                context_links_json: b"[]".to_vec(),
                model_provider: String::new(),
                model_id: String::new(),
                memory_enabled: true,
            })
            .unwrap();

        store.record_memory_read(&agent, "fact.md", 1_000).unwrap();
        store.record_memory_read(&agent, "fact.md", 2_000).unwrap();
        store
            .record_memory_write(
                &agent,
                "rule.md",
                MemoryTrust::Pending,
                "外部内容",
                "s1",
                3_000,
            )
            .unwrap();
        store
            .record_memory_write(
                USER_MEMORY_SCOPE,
                "me.md",
                MemoryTrust::Pending,
                "外部内容",
                "s1",
                3_000,
            )
            .unwrap();
        let meta = store.memory_meta(&agent).unwrap();
        assert_eq!(
            meta.usage,
            [MemoryUsageRecord {
                file_name: "fact.md".into(),
                read_count: 2,
                last_read_at_ms: 2_000
            }]
        );
        assert_eq!(
            meta.pending,
            [("rule.md".to_string(), "外部内容".to_string())]
        );

        assert!(store.approve_memory(&agent, "rule.md", 4_000).unwrap());
        assert!(
            store.approve_memory(&agent, "rule.md", 5_000).unwrap(),
            "再次采纳要刷新 written_at_ms，外部改过的 trusted 行才能重新生效"
        );
        let trusted = store.memory_meta(&agent).unwrap().trusted;
        assert_eq!(trusted.len(), 1);
        assert_eq!(trusted[0].written_at_ms, 5_000);
        assert_eq!(trusted[0].session_id, "s1");
        assert!(store.memory_meta(&agent).unwrap().pending.is_empty());

        assert!(
            store
                .approve_memory(&agent, "hand-written.md", 6_000)
                .unwrap(),
            "没有来源行的文件也能采纳"
        );
        let adopted = store
            .get_memory_provenance(&agent, "HAND-WRITTEN.md")
            .unwrap()
            .expect("大小写不同也能找到刚采纳的行");
        assert_eq!(adopted.trust, MemoryTrust::Trusted);
        assert_eq!(adopted.reason, "用户采纳");
        assert_eq!(adopted.written_at_ms, 6_000);

        store.forget_memory(&agent, "fact.md").unwrap();
        assert!(store.memory_meta(&agent).unwrap().usage.is_empty());

        store.record_memory_read(&agent, "fact.md", 4_000).unwrap();
        assert!(store.delete_agent_definition("agent-1").unwrap());
        assert_eq!(
            store.memory_meta(&agent).unwrap(),
            MemoryMetaSnapshot::default()
        );
        assert_eq!(
            store.memory_meta(USER_MEMORY_SCOPE).unwrap().pending.len(),
            1,
            "全局层不属于任何一个智能体"
        );
    }

    #[test]
    fn migrates_v13_by_adding_the_agent_memory_switch_defaulting_on() {
        let dir = temp_dir("migrate-v13-memory-switch");
        let path = dir.join(DATABASE_FILE_NAME);
        let connection = rusqlite::Connection::open(&path).unwrap();
        create_v16_schema(&connection);
        connection
            .execute_batch(
                "ALTER TABLE agent_definition RENAME TO agent_definition_v14;
                 CREATE TABLE agent_definition (
                   id TEXT PRIMARY KEY,
                   name TEXT NOT NULL,
                   description TEXT NOT NULL,
                   engine_kind_id TEXT NOT NULL,
                   prompt TEXT NOT NULL,
                   plugins_json BLOB NOT NULL,
                   context_folders_json BLOB NOT NULL,
                   context_links_json BLOB NOT NULL,
                   model_provider TEXT NOT NULL DEFAULT '',
                   model_id TEXT NOT NULL DEFAULT '',
                   position INTEGER NOT NULL CHECK (position >= 0)
                 );
                 DROP TABLE agent_definition_v14;
                 INSERT INTO agent_definition VALUES
                   ('writer', '写作', '', 'pi', '先列提纲', X'5B5D', X'5B5D', X'5B5D', 'p', 'm', 0);",
            )
            .unwrap();
        connection.pragma_update(None, "user_version", 13).unwrap();
        drop(connection);

        let store = Store::open_or_create(&path).unwrap();
        let agents = store.agent_config().unwrap().agents;
        assert_eq!(agents[0].prompt, "先列提纲");
        assert_eq!(agents[0].model_id, "m");
        assert!(agents[0].memory_enabled, "已有智能体默认开着记忆");

        store
            .modify_agent_definition::<StoreError>("writer", |agent| {
                agent.memory_enabled = false;
                Ok(())
            })
            .unwrap()
            .unwrap();
        let agents = store.agent_config().unwrap().agents;
        assert!(!agents[0].memory_enabled);
        drop(store);
        assert_eq!(Store::schema_version(&path), Some(STORE_SCHEMA_VERSION));
    }

    #[test]
    fn migrates_v14_by_adding_agent_mcp_servers_defaulting_empty() {
        let dir = temp_dir("migrate-v14-mcp-servers");
        let path = dir.join(DATABASE_FILE_NAME);
        let connection = rusqlite::Connection::open(&path).unwrap();
        create_v16_schema(&connection);
        connection
            .execute_batch(
                "ALTER TABLE agent_definition RENAME TO agent_definition_v15;
                 CREATE TABLE agent_definition (
                   id TEXT PRIMARY KEY,
                   name TEXT NOT NULL,
                   description TEXT NOT NULL,
                   engine_kind_id TEXT NOT NULL,
                   prompt TEXT NOT NULL,
                   plugins_json BLOB NOT NULL,
                   context_folders_json BLOB NOT NULL,
                   context_links_json BLOB NOT NULL,
                   model_provider TEXT NOT NULL DEFAULT '',
                   model_id TEXT NOT NULL DEFAULT '',
                   memory_enabled INTEGER NOT NULL DEFAULT 1 CHECK (memory_enabled IN (0, 1)),
                   position INTEGER NOT NULL CHECK (position >= 0)
                 );
                 DROP TABLE agent_definition_v15;
                 INSERT INTO agent_definition VALUES
                   ('writer', '写作', '', 'pi', '先列提纲', X'5B5D', X'5B5D', X'5B5D', 'p', 'm', 0, 0);",
            )
            .unwrap();
        connection.pragma_update(None, "user_version", 14).unwrap();
        drop(connection);

        let store = Store::open_or_create(&path).unwrap();
        let agents = store.agent_config().unwrap().agents;
        assert_eq!(agents[0].prompt, "先列提纲");
        assert!(!agents[0].memory_enabled, "迁移保留原有的记忆开关");
        assert_eq!(
            agents[0].mcp_servers_json,
            b"[]".to_vec(),
            "已有智能体默认不连任何 MCP 服务器"
        );

        store
            .modify_agent_definition::<StoreError>("writer", |agent| {
                agent.mcp_servers_json = br#"["github"]"#.to_vec();
                Ok(())
            })
            .unwrap()
            .unwrap();
        let agents = store.agent_config().unwrap().agents;
        assert_eq!(agents[0].mcp_servers_json, br#"["github"]"#.to_vec());
        drop(store);
        assert_eq!(Store::schema_version(&path), Some(STORE_SCHEMA_VERSION));
    }

    /// v16 的库：v17 多一张已配对设备表，再到 v18 把偏好搬进按字段的表。
    #[test]
    fn migrates_v16_through_paired_devices_to_typed_preferences() {
        let dir = temp_dir("migrate-v16-paired-device");
        let path = dir.join(DATABASE_FILE_NAME);
        let connection = rusqlite::Connection::open(&path).unwrap();
        create_v16_schema(&connection);
        connection
            .execute_batch(
                "INSERT INTO agent_ui_pref VALUES ('agent_hooks_enabled', '0');
                 INSERT INTO agent_ui_pref VALUES ('notify_success', '0');",
            )
            .unwrap();
        connection.pragma_update(None, "user_version", 16).unwrap();
        drop(connection);

        let store = Store::open_or_create(&path).unwrap();
        assert!(store.list_paired_devices().unwrap().is_empty());
        let prefs = store.agent_config().unwrap();
        assert!(!prefs.agent_hooks_enabled);
        drop(store);

        assert_eq!(Store::schema_version(&path), Some(STORE_SCHEMA_VERSION));
    }

    /// 照开发者真实 v16/v17 库的 `kv` 形状（已脱敏）造一份旧库：运行时自己的数据要落进新表，
    /// 客户端的界面状态和没人读的作用域随 `kv` 一起删掉。
    fn create_owner_kv_database(path: &Path, version: u32) {
        let connection = rusqlite::Connection::open(path).unwrap();
        if version == 16 {
            create_v16_schema(&connection);
        } else {
            create_v17_schema(&connection);
        }
        let kv = |scope: &str, key: &str, value_type: &str, value: Option<&str>| {
            connection
                .execute(
                    "INSERT INTO kv(scope, key, value, value_type, updated_at_ms)
                     VALUES (?1, ?2, ?3, ?4, 1)",
                    rusqlite::params![scope, key, value, value_type],
                )
                .unwrap();
        };
        let blob = |scope: &str, key: &str, value: &str| {
            connection
                .execute(
                    "INSERT INTO kv(scope, key, value, value_type, updated_at_ms)
                     VALUES (?1, ?2, ?3, 'blob', 1)",
                    rusqlite::params![scope, key, value.as_bytes()],
                )
                .unwrap();
        };
        // 客户端的：外观、更新状态、侧栏、会话 route、旧客户端数据暂存、旧插件开关。
        kv("appearance", "$", "object", Some(""));
        kv("appearance", "theme_mode", "text", Some("dark"));
        kv("appearance", "opacity", "real", Some("0.95"));
        kv("update_state", "$", "object", Some(""));
        kv("update_state", "staged", "null", None);
        kv("workspace", "$", "object", Some(""));
        kv("workspace", "route", "text", Some("session"));
        kv("workspace", "sidebar_grouping", "text", Some("project"));
        kv("session_group:group:0:term-1", "route", "object", Some(""));
        kv(
            "session_group:group:0:term-1",
            "route/tool_panel_w",
            "real",
            Some("626.0"),
        );
        blob(
            "client_migration",
            "staged",
            r#"{"appearance":{"theme_mode":"dark"}}"#,
        );
        blob(
            "plugins",
            "enablement",
            r#"{"disabled":["com.example.browser"]}"#,
        );

        // 运行时的。
        blob(
            "runtime",
            "runtime_id",
            "4df5dd5c-434f-4c2c-b8da-38795277fb20",
        );
        blob("workspace_catalog", "revision", "174");
        blob("history_agent", "pi\u{1f}\u{1f}resume-1", "agent-a");
        blob("history_agent", "pi\u{1f}work\u{1f}resume-2", "agent-b");
        blob(
            "preferences",
            "default_conversation_agent",
            r#"{"agent_id":"agent-a"}"#,
        );
        blob(
            "preferences",
            "new_session_pins",
            r#"{"pinned":["conversation:agent:agent-a","terminal:claude:claude"]}"#,
        );
        blob("memory", "embedding_base_url", "http://localhost:11434/v1");
        blob("memory", "embedding_model", "bge-m3");
        kv("collab", "$", "object", Some(""));
        kv("collab", "enabled", "boolean", Some("1"));
        kv(
            "collab",
            "iroh_relay",
            "text",
            Some("https://relay.example"),
        );
        kv("worktree_inherit", "$", "object", Some(""));
        kv("worktree_inherit", "enabled", "boolean", Some("1"));
        kv("worktree_inherit", "skip_patterns", "array", Some(""));
        kv(
            "worktree_inherit",
            "skip_patterns/0",
            "text",
            Some("node_modules"),
        );
        kv("pi_auto_models", "$", "object", Some(""));
        kv("pi_auto_models", "providers", "array", Some(""));
        kv("pi_auto_models", "providers/0", "text", Some("deepseek"));
        kv("pi_auto_models", "providers/1", "text", Some("token-x"));
        kv("terminal_theme", "$", "object", Some(""));
        kv("terminal_theme", "version", "integer", Some("1"));
        kv("terminal_theme", "dark", "boolean", Some("1"));
        kv("terminal_theme", "background", "integer", Some("657930"));
        kv("terminal_theme", "foreground", "integer", Some("14211288"));
        kv("terminal_theme", "cursor", "integer", Some("14211288"));
        kv("terminal_theme", "selection", "integer", Some("802170"));
        kv("terminal_theme", "search_hit", "integer", Some("8018976"));
        kv(
            "terminal_theme",
            "search_hit_current",
            "integer",
            Some("13934615"),
        );
        kv("terminal_theme", "palette", "array", Some(""));
        // key 按字符串排是 0、1、10、2：顺序必须按下标还原。
        for index in 0..11 {
            kv(
                "terminal_theme",
                &format!("palette/{index}"),
                "integer",
                Some(&(100 + index).to_string()),
            );
        }
        kv("quota_cache", "$", "object", Some(""));
        kv(
            "quota_cache",
            "saved_at_ms",
            "integer",
            Some("1792250484008"),
        );
        kv("quota_cache", "schema_version", "integer", Some("3"));
        kv("quota_cache", "provider_ids", "array", Some(""));
        kv("quota_cache", "provider_ids/0", "text", Some("claude"));
        kv(
            "quota_cache",
            "provider_ids/1",
            "text",
            Some("pi:github-copilot"),
        );
        kv("quota_cache", "providers", "object", Some(""));
        kv("quota_cache", "providers/claude", "object", Some(""));
        kv(
            "quota_cache",
            "providers/claude/windows",
            "object",
            Some(""),
        );
        kv(
            "quota_cache",
            "providers/claude/windows/checked_at_ms",
            "integer",
            Some("1792250484008"),
        );
        kv(
            "quota_cache",
            "providers/claude/windows/error",
            "null",
            None,
        );
        kv(
            "quota_cache",
            "providers/claude/windows/quota",
            "object",
            Some(""),
        );
        kv(
            "quota_cache",
            "providers/claude/windows/quota/windows",
            "array",
            Some(""),
        );
        kv(
            "quota_cache",
            "providers/claude/windows/quota/windows/0",
            "object",
            Some(""),
        );
        kv(
            "quota_cache",
            "providers/claude/windows/quota/windows/0/label",
            "text",
            Some("5h"),
        );
        kv(
            "quota_cache",
            "providers/claude/windows/quota/windows/0/reset_after_seconds",
            "null",
            None,
        );
        kv(
            "quota_cache",
            "providers/claude/windows/quota/windows/0/resets_at_ms",
            "integer",
            Some("1792258200463"),
        );
        kv(
            "quota_cache",
            "providers/claude/windows/quota/windows/0/used_percent",
            "real",
            Some("37.0"),
        );
        kv(
            "quota_cache",
            "providers/pi:github-copilot",
            "object",
            Some(""),
        );
        kv(
            "quota_cache",
            "providers/pi:github-copilot/copilot",
            "object",
            Some(""),
        );
        kv(
            "quota_cache",
            "providers/pi:github-copilot/copilot/checked_at_ms",
            "integer",
            Some("1792250484008"),
        );
        kv(
            "quota_cache",
            "providers/pi:github-copilot/copilot/error",
            "null",
            None,
        );
        kv(
            "quota_cache",
            "providers/pi:github-copilot/copilot/quota",
            "object",
            Some(""),
        );
        kv(
            "quota_cache",
            "providers/pi:github-copilot/copilot/quota/limit",
            "real",
            Some("43000.0"),
        );
        kv(
            "quota_cache",
            "providers/pi:github-copilot/copilot/quota/remaining",
            "real",
            Some("11347.0"),
        );
        kv(
            "quota_cache",
            "providers/pi:github-copilot/copilot/quota/unit",
            "text",
            Some("AiCredits"),
        );
        kv(
            "quota_cache",
            "providers/pi:github-copilot/copilot/quota/used",
            "real",
            Some("31653.0"),
        );
        kv("workspace_menu", "$", "object", Some(""));
        kv("workspace_menu", "version", "integer", Some("2"));
        kv("workspace_menu", "revision", "integer", Some("12132"));
        kv("workspace_menu", "source_id", "text", Some("c8acdab2"));
        kv("workspace_menu", "source_revision", "integer", Some("133"));
        kv("workspace_menu", "projects", "array", Some(""));
        kv("workspace_menu", "projects/0", "object", Some(""));
        kv("workspace_menu", "projects/0/order", "integer", Some("0"));
        kv("workspace_menu", "projects/0/root", "text", Some("/repo"));
        kv("workspace_menu", "projects/0/title", "text", Some("repo"));
        kv("workspace_menu", "sessions", "array", Some(""));
        kv("workspace_menu", "sessions/0", "object", Some(""));
        kv("workspace_menu", "sessions/0/agent", "text", Some("claude"));
        kv(
            "workspace_menu",
            "sessions/0/custom_title",
            "boolean",
            Some("0"),
        );
        kv("workspace_menu", "sessions/0/cwd", "text", Some("/repo"));
        kv("workspace_menu", "sessions/0/id", "text", Some("term-1"));
        kv(
            "workspace_menu",
            "sessions/0/kind",
            "text",
            Some("terminal"),
        );
        kv(
            "workspace_menu",
            "sessions/0/leaf_order",
            "integer",
            Some("0"),
        );
        kv(
            "workspace_menu",
            "sessions/0/project_order",
            "integer",
            Some("0"),
        );
        kv(
            "workspace_menu",
            "sessions/0/project_root",
            "text",
            Some("/repo"),
        );
        kv(
            "workspace_menu",
            "sessions/0/project_title",
            "text",
            Some("repo"),
        );
        kv(
            "workspace_menu",
            "sessions/0/session_order",
            "integer",
            Some("0"),
        );
        kv(
            "workspace_menu",
            "sessions/0/title",
            "text",
            Some("你知道 Godot 吗"),
        );
        kv("launch", "version", "integer", Some("14"));
        // ACP 会话散在 `acp:<id>` 里的字段。
        kv("acp:acp-1", "env", "object", Some(""));
        kv(
            "acp:acp-1",
            "env/SMELT_AGENT_MEMORY_DIR",
            "text",
            Some("/home/me/memory"),
        );
        kv("acp:acp-1", "config_values", "array", Some(""));
        kv("acp:acp-1", "config_values/0", "array", Some(""));
        kv("acp:acp-1", "config_values/0/0", "text", Some("model"));
        kv(
            "acp:acp-1",
            "config_values/0/1",
            "text",
            Some("deepseek/flash"),
        );
        kv("acp:acp-1", "config_values/1", "array", Some(""));
        kv("acp:acp-1", "config_values/1/0", "text", Some("mode"));
        kv(
            "acp:acp-1",
            "config_values/1/1",
            "text",
            Some("bypassPermissions"),
        );
        kv("acp:acp-1", "conversation_binding", "object", Some(""));
        kv(
            "acp:acp-1",
            "conversation_binding/type",
            "text",
            Some("direct"),
        );
        kv("acp:acp-1", "session_title", "text", Some("季度复盘"));
        kv(
            "acp:gone",
            "session_title",
            "text",
            Some("目录里已经没有的会话"),
        );

        connection
            .execute_batch(
                "BEGIN;
                 INSERT INTO agent_ui_pref VALUES ('agent_hooks_enabled', '1');
                 INSERT INTO agent_ui_pref VALUES ('cross_agent_enabled', '0');
                 INSERT INTO agent_ui_pref VALUES ('notify_success', '0');
                 INSERT INTO project(root, position, collapsed) VALUES ('/repo', 0, 1);
                 INSERT INTO session_group(id, project_root, position, active_session_id)
                 VALUES ('group:0:term-1', '/repo', 0, 'term-1'),
                        ('group:1:acp-1', '/repo', 1, 'acp-1');
                 INSERT INTO session(id, group_id, kind, cwd)
                 VALUES ('term-1', 'group:0:term-1', 'terminal', '/repo'),
                        ('acp-1', 'group:1:acp-1', 'acp', '/repo');
                 INSERT INTO layout_node(id, group_id, parent_id, position, kind, session_id)
                 VALUES ('group:0:term-1:node:0', 'group:0:term-1', NULL, 0, 'leaf', 'term-1'),
                        ('group:1:acp-1:node:0', 'group:1:acp-1', NULL, 0, 'leaf', 'acp-1');
                 INSERT INTO acp_detail(
                   session_id, agent, history_session_id, launch_command,
                   refresh_launch_from_settings, agent_definition_id
                 ) VALUES ('acp-1', 'pi', 'pi-history-1', 'smelt-pi-agent', 1, 'agent-a');
                 COMMIT;",
            )
            .unwrap();
        connection
            .pragma_update(None, "user_version", version)
            .unwrap();
    }

    #[test]
    fn migrates_owner_kv_data_into_typed_tables() {
        for version in [16, 17] {
            let dir = temp_dir(&format!("migrate-owner-v{version}"));
            let path = dir.join(DATABASE_FILE_NAME);
            create_owner_kv_database(&path, version);

            let store = Store::open_or_create(&path).unwrap();
            assert_eq!(
                store.runtime_id().unwrap().as_deref(),
                Some("4df5dd5c-434f-4c2c-b8da-38795277fb20")
            );
            assert_eq!(store.workspace_catalog_revision().unwrap(), 174);
            assert_eq!(
                store
                    .history_agent_binding("pi", "", "resume-1")
                    .unwrap()
                    .as_deref(),
                Some("agent-a")
            );
            assert_eq!(
                store.history_agent_bindings("pi", "work").unwrap(),
                std::collections::BTreeMap::from([("resume-2".to_string(), "agent-b".to_string())])
            );
            assert_eq!(
                store.default_conversation_agent().unwrap().as_deref(),
                Some("agent-a")
            );
            assert_eq!(
                store.new_session_pins().unwrap(),
                ["conversation:agent:agent-a", "terminal:claude:claude"]
            );
            let memory = store.memory_settings().unwrap();
            assert_eq!(memory.embedding_base_url, "http://localhost:11434/v1");
            assert_eq!(memory.embedding_model, "bge-m3");
            assert_eq!(memory.embedding_api_key, "");
            assert_eq!(
                store.get_remote_config_snapshot().unwrap(),
                Some(RemoteConfigSnapshot {
                    enabled: true,
                    iroh_relay: "https://relay.example".into(),
                })
            );
            assert_eq!(
                store.auto_model_providers().unwrap(),
                ["deepseek", "token-x"]
            );
            let theme = store.get_terminal_theme_snapshot().unwrap().unwrap();
            assert_eq!(theme.background, 657930);
            assert_eq!(theme.search_hit_current, 13934615);
            assert_eq!(theme.palette, (100..111).collect::<Vec<u32>>());
            // 旧额度缓存早过期了，不搬。
            assert_eq!(store.quota_cache().unwrap(), []);
            assert_eq!(store.get_launch_snapshot().unwrap().unwrap().version, 14);
            let prefs = store.agent_config().unwrap();
            assert!(prefs.agent_hooks_enabled);

            let (_, workspace) = store.workspace_directory().unwrap();
            assert_eq!(workspace.projects, ["/repo"]);
            let acp = workspace.sessions[1].acp.as_ref().unwrap();
            assert_eq!(acp.sid.as_deref(), Some("acp-1"));
            assert_eq!(acp.history_session_id.as_deref(), Some("pi-history-1"));
            assert_eq!(acp.agent_definition_id.as_deref(), Some("agent-a"));
            assert_eq!(
                acp.launch_env,
                [(
                    "SMELT_AGENT_MEMORY_DIR".to_string(),
                    "/home/me/memory".to_string()
                )]
            );
            assert_eq!(
                acp.config_values,
                [
                    ("model".to_string(), "deepseek/flash".to_string()),
                    ("mode".to_string(), "bypassPermissions".to_string()),
                ]
            );
            assert_eq!(acp.session_title.as_deref(), Some("季度复盘"));
            drop(store);

            assert_eq!(Store::schema_version(&path), Some(STORE_SCHEMA_VERSION));
            let connection = rusqlite::Connection::open(&path).unwrap();
            // worktree 继承随 git worktree 功能一起下线：v18 建过这两张表，v20 又删掉了。
            for table in [
                "kv",
                "agent_ui_pref",
                "acp_detail_v17",
                "worktree_inherit",
                "worktree_inherit_skip_pattern",
            ] {
                let exists: bool = connection
                    .query_row(
                        "SELECT EXISTS(SELECT 1 FROM sqlite_schema WHERE name = ?1)",
                        [table],
                        |row| row.get(0),
                    )
                    .unwrap();
                assert!(!exists, "v{version}: {table} 应该已经删掉");
            }
            let project_columns = connection
                .prepare("PRAGMA table_info(project)")
                .unwrap()
                .query_map([], |row| row.get::<_, String>(1))
                .unwrap()
                .collect::<Result<Vec<_>, _>>()
                .unwrap();
            assert_eq!(project_columns, ["root", "position"], "折叠状态归客户端");
            drop(connection);
        }
    }

    #[test]
    fn paired_devices_round_trip_and_repairing_resets_last_seen() {
        let dir = temp_dir("paired-devices");
        let path = dir.join(DATABASE_FILE_NAME);
        let store = Store::open_or_create(&path).unwrap();
        let laptop = PairedDevice {
            endpoint_id: "aa".to_string(),
            name: "MacBook".to_string(),
            paired_at_ms: 10,
            last_seen_at_ms: None,
        };
        store.put_paired_device(&laptop).unwrap();
        store.touch_paired_device("aa", 20).unwrap();
        assert_eq!(
            store.paired_device("aa").unwrap().unwrap().last_seen_at_ms,
            Some(20)
        );

        store
            .put_paired_device(&PairedDevice {
                name: "MacBook Pro".to_string(),
                paired_at_ms: 30,
                ..laptop
            })
            .unwrap();
        let devices = store.list_paired_devices().unwrap();
        assert_eq!(devices.len(), 1);
        assert_eq!(devices[0].name, "MacBook Pro");
        assert_eq!(devices[0].last_seen_at_ms, None);

        assert!(store.delete_paired_device("aa").unwrap());
        assert!(!store.delete_paired_device("aa").unwrap());
        assert!(store.paired_device("aa").unwrap().is_none());
        drop(store);
    }

    /// v15 发出去的库：`mcp_servers_json` 默认值是文本 `'[]'`。升到 v16 后默认值改成 BLOB，
    /// 已勾选的 MCP 服务器和其余字段原样保留。
    #[test]
    fn migrates_v15_by_switching_mcp_servers_default_to_blob() {
        let dir = temp_dir("migrate-v15-mcp-default");
        let path = dir.join(DATABASE_FILE_NAME);
        let connection = rusqlite::Connection::open(&path).unwrap();
        create_v16_schema(&connection);
        connection
            .execute_batch(
                "DROP TABLE agent_definition;
                 CREATE TABLE agent_definition (
                   id TEXT PRIMARY KEY,
                   name TEXT NOT NULL,
                   description TEXT NOT NULL,
                   engine_kind_id TEXT NOT NULL,
                   prompt TEXT NOT NULL,
                   plugins_json BLOB NOT NULL,
                   mcp_servers_json BLOB NOT NULL DEFAULT '[]',
                   context_folders_json BLOB NOT NULL,
                   context_links_json BLOB NOT NULL,
                   model_provider TEXT NOT NULL DEFAULT '',
                   model_id TEXT NOT NULL DEFAULT '',
                   memory_enabled INTEGER NOT NULL DEFAULT 1 CHECK (memory_enabled IN (0, 1)),
                   position INTEGER NOT NULL CHECK (position >= 0)
                 );
                 INSERT INTO agent_definition VALUES
                   ('writer', '写作', '', 'pi', '先列提纲', X'5B5D', CAST('[\"figma\"]' AS BLOB),
                    X'5B5D', X'5B5D', 'p', 'm', 0, 0);",
            )
            .unwrap();
        connection.pragma_update(None, "user_version", 15).unwrap();
        drop(connection);

        let store = Store::open_or_create(&path).unwrap();
        let agents = store.agent_config().unwrap().agents;
        assert_eq!(agents[0].prompt, "先列提纲");
        assert!(!agents[0].memory_enabled);
        assert_eq!(agents[0].mcp_servers_json, br#"["figma"]"#.to_vec());
        drop(store);

        assert_eq!(Store::schema_version(&path), Some(STORE_SCHEMA_VERSION));
        let connection = rusqlite::Connection::open(&path).unwrap();
        let default: String = connection
            .query_row(
                "SELECT dflt_value FROM pragma_table_info('agent_definition')
                 WHERE name = 'mcp_servers_json'",
                [],
                |row| row.get(0),
            )
            .unwrap();
        assert_eq!(default, "X'5B5D'");
        drop(connection);
    }

    #[test]
    fn migrates_v12_by_adding_memory_tables() {
        let dir = temp_dir("migrate-v12-memory");
        let path = dir.join(DATABASE_FILE_NAME);
        let connection = rusqlite::Connection::open(&path).unwrap();
        create_v16_schema(&connection);
        connection
            .execute_batch(
                "DROP TABLE agent_memory_usage; DROP TABLE agent_memory_provenance;
                 DROP TABLE agent_definition;
                 CREATE TABLE agent_definition (
                   id TEXT PRIMARY KEY,
                   name TEXT NOT NULL,
                   description TEXT NOT NULL,
                   engine_kind_id TEXT NOT NULL,
                   prompt TEXT NOT NULL,
                   plugins_json BLOB NOT NULL,
                   context_folders_json BLOB NOT NULL,
                   context_links_json BLOB NOT NULL,
                   model_provider TEXT NOT NULL DEFAULT '',
                   model_id TEXT NOT NULL DEFAULT '',
                   position INTEGER NOT NULL CHECK (position >= 0)
                 );",
            )
            .unwrap();
        connection
            .execute(
                "INSERT INTO project(root, position, collapsed) VALUES ('/repo', 0, 0)",
                [],
            )
            .unwrap();
        connection.pragma_update(None, "user_version", 12).unwrap();
        drop(connection);

        let store = Store::open_or_create(&path).unwrap();
        let (_, workspace) = store.workspace_directory().unwrap();
        assert_eq!(workspace.projects, ["/repo"]);
        store.record_memory_read("user", "a.md", 1).unwrap();
        drop(store);
        assert_eq!(Store::schema_version(&path), Some(STORE_SCHEMA_VERSION));
    }

    #[test]
    fn new_database_contains_exactly_the_current_tables() {
        let dir = temp_dir("minimal-schema");
        let path = dir.join(DATABASE_FILE_NAME);
        drop(Store::open_or_create(&path).unwrap());

        let connection = rusqlite::Connection::open(&path).unwrap();
        let tables = connection
            .prepare(
                "SELECT name FROM sqlite_schema
                 WHERE type = 'table' AND name NOT LIKE 'sqlite_%' ORDER BY name",
            )
            .unwrap()
            .query_map([], |row| row.get::<_, String>(0))
            .unwrap()
            .collect::<Result<Vec<_>, _>>()
            .unwrap();
        assert_eq!(tables, crate::schema::TABLES);
        assert!(
            !tables.iter().any(|table| table == "kv"),
            "运行时库不再有通用 kv 表"
        );

        drop(connection);
    }

    #[test]
    fn v2_database_migrates_to_current_with_a_backup() {
        let dir = temp_dir("v2-migration");
        let path = dir.join(DATABASE_FILE_NAME);
        let connection = rusqlite::Connection::open(&path).unwrap();
        connection.execute_batch(&v2_schema()).unwrap();
        connection.pragma_update(None, "user_version", 2).unwrap();
        drop(connection);

        drop(Store::open_or_create(&path).unwrap());
        let backup = path.with_file_name(format!(
            "{}.bak-v2",
            path.file_name().and_then(|name| name.to_str()).unwrap()
        ));
        assert!(backup.is_file(), "升级 schema 前必须留下一份可恢复的备份");
        let backup_version: u32 = rusqlite::Connection::open(&backup)
            .unwrap()
            .query_row("PRAGMA user_version", [], |row| row.get(0))
            .unwrap();
        assert_eq!(backup_version, 2);
        let connection = rusqlite::Connection::open(&path).unwrap();
        assert_eq!(
            connection
                .query_row("PRAGMA user_version", [], |row| row.get::<_, u32>(0))
                .unwrap(),
            STORE_SCHEMA_VERSION
        );
        assert_eq!(
            connection
                .query_row(
                    "SELECT COUNT(*) FROM sqlite_schema
                     WHERE type = 'table' AND name = 'peer_message_command'",
                    [],
                    |row| row.get::<_, u32>(0),
                )
                .unwrap(),
            0,
            "v2 建的跨 Agent 消息表在 v23 删掉"
        );
        drop(connection);
    }

    #[test]
    fn v22_database_drops_cross_agent_messaging_and_durable_events() {
        let dir = temp_dir("v22-migration");
        let path = dir.join(DATABASE_FILE_NAME);
        let connection = rusqlite::Connection::open(&path).unwrap();
        connection
            .execute_batch(crate::schema::CREATE_SCHEMA)
            .unwrap();
        connection.execute_batch(V34_AGENT_COMMAND).unwrap();
        connection
            .execute_batch(V25_WORKSPACE_CATALOG_WRITER)
            .unwrap();
        // 当前形状加回 v22 才有的跨 Agent 消息表、开关列和持久事件表，就是一个 v22 库。
        connection
            .execute_batch(
                "CREATE TABLE event_log (
                   sequence INTEGER PRIMARY KEY AUTOINCREMENT,
                   event_id TEXT NOT NULL UNIQUE,
                   topic TEXT NOT NULL,
                   aggregate_kind TEXT,
                   aggregate_id TEXT,
                   aggregate_revision INTEGER,
                   occurred_at_ms INTEGER NOT NULL,
                   envelope_json BLOB NOT NULL
                 );
                 CREATE TABLE event_outbox (
                   outbox_id INTEGER PRIMARY KEY AUTOINCREMENT,
                   event_id TEXT NOT NULL UNIQUE,
                   envelope_json BLOB NOT NULL,
                   created_at_ms INTEGER NOT NULL,
                   dispatched_sequence INTEGER REFERENCES event_log(sequence)
                 );
                 CREATE TABLE subscription_cursor (
                   plugin_id TEXT NOT NULL,
                   subscription_id TEXT NOT NULL,
                   last_acked_sequence INTEGER NOT NULL DEFAULT 0,
                   declaration_fingerprint TEXT NOT NULL,
                   updated_at_ms INTEGER NOT NULL,
                   PRIMARY KEY (plugin_id, subscription_id)
                 ) WITHOUT ROWID;
                 CREATE TABLE event_dead_letter (
                   dead_letter_id INTEGER PRIMARY KEY AUTOINCREMENT,
                   plugin_id TEXT NOT NULL,
                   subscription_id TEXT NOT NULL,
                   sequence INTEGER NOT NULL,
                   event_id TEXT NOT NULL,
                   attempts INTEGER NOT NULL,
                   reason TEXT NOT NULL,
                   failed_at_ms INTEGER NOT NULL
                 );
                 CREATE TABLE event_delivery_retry (
                   plugin_id TEXT NOT NULL,
                   subscription_id TEXT NOT NULL,
                   sequence INTEGER NOT NULL REFERENCES event_log(sequence),
                   event_id TEXT NOT NULL,
                   attempts INTEGER NOT NULL,
                   next_attempt_at_ms INTEGER NOT NULL,
                   reason TEXT NOT NULL,
                   PRIMARY KEY (plugin_id, subscription_id),
                   FOREIGN KEY (plugin_id, subscription_id)
                     REFERENCES subscription_cursor(plugin_id, subscription_id) ON DELETE CASCADE
                 ) WITHOUT ROWID;
                 CREATE TABLE command_dedupe (
                   plugin_id TEXT NOT NULL,
                   command_id TEXT NOT NULL,
                   completed_at_ms INTEGER NOT NULL,
                   result_json BLOB NOT NULL,
                   PRIMARY KEY (plugin_id, command_id)
                 ) WITHOUT ROWID;
                 CREATE TABLE peer_message_command (
                   source_session_id TEXT NOT NULL,
                   command_id TEXT NOT NULL,
                   request_fingerprint TEXT NOT NULL,
                   completed_at_ms INTEGER NOT NULL,
                   message_id TEXT NOT NULL,
                   target_session_id TEXT NOT NULL,
                   PRIMARY KEY (source_session_id, command_id)
                 ) WITHOUT ROWID;
                 ALTER TABLE agent_host_pref ADD COLUMN
                   cross_agent_enabled INTEGER NOT NULL DEFAULT 1 CHECK (cross_agent_enabled IN (0, 1));
                 INSERT INTO agent_host_pref(id, hooks_enabled, cross_agent_enabled) VALUES (1, 0, 0);",
            )
            .unwrap();
        connection.pragma_update(None, "user_version", 22).unwrap();
        drop(connection);

        let store = Store::open_or_create(&path).unwrap();
        let prefs = store.agent_config().unwrap();
        assert!(!prefs.agent_hooks_enabled, "别的偏好原样保留");
        drop(store);

        assert_eq!(Store::schema_version(&path), Some(STORE_SCHEMA_VERSION));
        let connection = rusqlite::Connection::open(&path).unwrap();
        let peer_tables: u32 = connection
            .query_row(
                "SELECT COUNT(*) FROM sqlite_schema
                 WHERE type = 'table' AND name = 'peer_message_command'",
                [],
                |row| row.get(0),
            )
            .unwrap();
        assert_eq!(peer_tables, 0);
        let pref_columns: Vec<String> = connection
            .prepare("SELECT name FROM pragma_table_info('agent_host_pref') ORDER BY cid")
            .unwrap()
            .query_map([], |row| row.get(0))
            .unwrap()
            .collect::<Result<_, _>>()
            .unwrap();
        assert_eq!(pref_columns, ["id", "hooks_enabled"]);
        let event_tables: u32 = connection
            .query_row(
                "SELECT COUNT(*) FROM sqlite_schema WHERE type = 'table' AND name IN
                   ('event_log', 'event_outbox', 'subscription_cursor', 'event_dead_letter',
                    'event_delivery_retry', 'command_dedupe')",
                [],
                |row| row.get(0),
            )
            .unwrap();
        assert_eq!(event_tables, 0);
        drop(connection);
    }

    /// v24 及更早的 `published_session`：还没有 `cli_exited` 列。
    const V24_PUBLISHED_SESSION: &str = "
DROP TABLE published_session;
CREATE TABLE published_session (
  id TEXT PRIMARY KEY,
  cwd TEXT,
  launch TEXT,
  provider TEXT,
  conversation_id TEXT,
  title TEXT,
  phase TEXT NOT NULL,
  phase_since INTEGER NOT NULL,
  updated_at INTEGER NOT NULL,
  structured_events INTEGER NOT NULL CHECK (structured_events IN (0, 1)),
  turn_events INTEGER NOT NULL CHECK (turn_events IN (0, 1)),
  agent_event_version INTEGER,
  tokens_used INTEGER,
  branch TEXT,
  dirty_files_json BLOB NOT NULL
);
";

    /// v34 的库还存着按 agent 改的启动命令；迁到 v35 时改过的转成自定义 Agent，出厂的不转，
    /// 然后整张表删掉，别的配置原样留着。
    #[test]
    fn v34_database_turns_agent_commands_into_custom_agents() {
        let dir = temp_dir("v34-migration");
        let path = dir.join(DATABASE_FILE_NAME);
        let connection = rusqlite::Connection::open(&path).unwrap();
        connection
            .execute_batch(crate::schema::CREATE_SCHEMA)
            .unwrap();
        connection.execute_batch(V34_AGENT_COMMAND).unwrap();
        connection
            .execute_batch(crate::schema::ENSURE_WORKSPACE_EPOCH)
            .unwrap();
        connection
            .execute_batch(
                "INSERT INTO agent_acp_command(command_key, command) VALUES
                   ('acp_cmd', 'CLAUDE_CONFIG_DIR=~/.claude-work DEBUG=1 bunx --bun @agentclientprotocol/claude-agent-acp@0.78.0'),
                   ('acp_codex_cmd', 'PATH=/opt/bin:/usr/bin   my-codex-acp --fast'),
                   ('acp_grok_cmd', ' grok  agent stdio '),
                   ('acp_dsh_cmd', 'dsh-acp-rich');
                 INSERT INTO agent_acp_env(engine_kind_id, name, value) VALUES ('claude', 'K', 'v');
                 INSERT INTO agent_profile(id, kind_id, label, command, workspace_dir, position)
                   VALUES ('quant', 'claude', '量化', '', '~/.quant', 0);",
            )
            .unwrap();
        connection.pragma_update(None, "user_version", 34).unwrap();
        drop(connection);

        drop(Store::open_or_create(&path).unwrap());
        assert_eq!(Store::schema_version(&path), Some(STORE_SCHEMA_VERSION));
        let connection = rusqlite::Connection::open(&path).unwrap();
        let tables: i64 = connection
            .query_row(
                "SELECT COUNT(*) FROM sqlite_master WHERE type = 'table' AND name = 'agent_acp_command'",
                [],
                |row| row.get(0),
            )
            .unwrap();
        assert_eq!(tables, 0);
        let env: i64 = connection
            .query_row("SELECT COUNT(*) FROM agent_acp_env", [], |row| row.get(0))
            .unwrap();
        assert_eq!(env, 1);
        let profiles: Vec<(String, String, String, String, String, i64)> = connection
            .prepare(
                "SELECT id, kind_id, label, command, workspace_dir, position
                     FROM agent_profile ORDER BY position",
            )
            .unwrap()
            .query_map([], |row| {
                Ok((
                    row.get(0)?,
                    row.get(1)?,
                    row.get(2)?,
                    row.get(3)?,
                    row.get(4)?,
                    row.get(5)?,
                ))
            })
            .unwrap()
            .collect::<Result<_, _>>()
            .unwrap();
        let profile = |id: &str, kind: &str, label: &str, command: &str, dir: &str, position| {
            (
                id.to_string(),
                kind.to_string(),
                label.to_string(),
                command.to_string(),
                dir.to_string(),
                position,
            )
        };
        assert_eq!(
            profiles,
            [
                profile("quant", "claude", "量化", "", "~/.quant", 0),
                profile(
                    "adapter-command-claude",
                    "claude",
                    "Claude Code（原适配器命令）",
                    "",
                    "~/.claude-work",
                    1
                ),
                profile(
                    "adapter-command-codex",
                    "codex",
                    "Codex（原适配器命令）",
                    "PATH=/opt/bin:/usr/bin my-codex-acp --fast",
                    "",
                    2
                ),
            ],
            "出厂命令（多打空格也算）和认不出的旧 agent 不转"
        );
        let env: Vec<(String, String, String)> = connection
            .prepare("SELECT profile_id, name, value FROM agent_profile_env ORDER BY profile_id")
            .unwrap()
            .query_map([], |row| Ok((row.get(0)?, row.get(1)?, row.get(2)?)))
            .unwrap()
            .collect::<Result<_, _>>()
            .unwrap();
        assert_eq!(
            env,
            [(
                "adapter-command-claude".to_string(),
                "DEBUG".to_string(),
                "1".to_string()
            )]
        );
    }

    /// v0.5.9 的出厂命令（还没加 --bun）也是出厂的，迁移时不转成自定义 Agent。
    #[test]
    fn v34_migration_keeps_v059_factory_command_out_of_custom_agents() {
        let dir = temp_dir("v34-migration-v059");
        let path = dir.join(DATABASE_FILE_NAME);
        let connection = rusqlite::Connection::open(&path).unwrap();
        connection
            .execute_batch(crate::schema::CREATE_SCHEMA)
            .unwrap();
        connection.execute_batch(V34_AGENT_COMMAND).unwrap();
        connection
            .execute_batch(crate::schema::ENSURE_WORKSPACE_EPOCH)
            .unwrap();
        connection
            .execute_batch(
                "INSERT INTO agent_acp_command(command_key, command) VALUES
                   ('acp_cmd', 'bunx @agentclientprotocol/claude-agent-acp@0.60.0');",
            )
            .unwrap();
        connection.pragma_update(None, "user_version", 34).unwrap();
        drop(connection);

        drop(Store::open_or_create(&path).unwrap());
        let connection = rusqlite::Connection::open(&path).unwrap();
        let profiles: i64 = connection
            .query_row("SELECT COUNT(*) FROM agent_profile", [], |row| row.get(0))
            .unwrap();
        assert_eq!(profiles, 0);
    }

    #[test]
    fn v23_database_drops_deepseek_harness_data() {
        let dir = temp_dir("v23-migration");
        let path = dir.join(DATABASE_FILE_NAME);
        let connection = rusqlite::Connection::open(&path).unwrap();
        connection
            .execute_batch(crate::schema::CREATE_SCHEMA)
            .unwrap();
        connection.execute_batch(V34_AGENT_COMMAND).unwrap();
        connection.execute_batch(V30_AGENT_PROFILE).unwrap();
        connection.execute_batch(V28_WORKSPACE_EPOCH).unwrap();
        connection.execute_batch(V27_REMOTE_SESSION_TABLES).unwrap();
        connection.execute_batch(V38_CONVERSATION_COLUMNS).unwrap();
        connection.execute_batch(V37_WITHOUT_WORKSETS).unwrap();
        connection.execute_batch(V26_PROJECT_ROOT_AND_MENU).unwrap();
        connection
            .execute_batch(V25_WORKSPACE_CATALOG_WRITER)
            .unwrap();
        connection.execute_batch(V24_PUBLISHED_SESSION).unwrap();
        // 再把 auto_model_provider 换回带 harness 列的形状，就是一个 v23 库。
        connection
            .execute_batch(
                "DROP TABLE auto_model_provider;
                 CREATE TABLE auto_model_provider (
                   harness TEXT NOT NULL CHECK (harness IN ('dsh', 'pi')),
                   provider TEXT NOT NULL,
                   PRIMARY KEY (harness, provider)
                 ) WITHOUT ROWID;
                 INSERT INTO auto_model_provider(harness, provider)
                   VALUES ('dsh', 'sub2api'), ('pi', 'token-x');
                 INSERT INTO session_group(id, position) VALUES ('g-dsh', 0), ('g-pi', 1);
                 INSERT INTO session(id, group_id, kind, position) VALUES
                   ('s-dsh', 'g-dsh', 'acp', 0),
                   ('t-dsh', 'g-dsh', 'terminal', 1),
                   ('s-pi', 'g-pi', 'acp', 0);
                 INSERT INTO acp_detail(session_id, agent, launch_command) VALUES
                   ('s-dsh', 'dsh', 'dsh-acp-rich'),
                   ('s-pi', 'pi', 'smelt-pi');
                 INSERT INTO history_title(agent, resume_id, custom_title, updated_at_ms) VALUES
                   ('dsh', 'r1', 'DSH', 1), ('pi', 'r2', 'Pi', 1);
                 INSERT INTO agent_acp_command(command_key, command) VALUES
                   ('acp_dsh_cmd', 'dsh-acp-rich'), ('acp_pi_cmd', 'smelt-pi-agent');
                 INSERT INTO agent_acp_env(engine_kind_id, name, value) VALUES
                   ('dsh', 'K', 'v'), ('pi', 'K', 'v');
                 INSERT INTO agent_profile(id, kind_id, label, workspace_dir, position) VALUES
                   ('dsh-native-team', 'dsh', 'team', '', 0);
                 INSERT INTO agent_definition(
                   id, name, description, engine_kind_id, prompt, plugins_json,
                   context_folders_json, context_links_json, position
                 ) VALUES
                   ('a-dsh', 'D', '', 'dsh', '', X'5B5D', X'5B5D', X'5B5D', 0),
                   ('a-pi', 'P', '', 'pi', '', X'5B5D', X'5B5D', X'5B5D', 1);
                 INSERT INTO default_conversation_agent(id, agent_definition_id) VALUES (1, 'a-dsh');
                 INSERT INTO new_session_pin(position, action_key) VALUES
                   (0, 'conversation:dsh'),
                   (1, 'conversation:dsh:profile:dsh-native-team'),
                   (2, 'conversation:agent:a-dsh'),
                   (3, 'conversation:agent:a-pi');",
            )
            .unwrap();
        connection.pragma_update(None, "user_version", 23).unwrap();
        drop(connection);

        drop(Store::open_or_create(&path).unwrap());
        assert_eq!(Store::schema_version(&path), Some(STORE_SCHEMA_VERSION));
        let connection = rusqlite::Connection::open(&path).unwrap();
        let strings = |sql: &str| -> Vec<String> {
            connection
                .prepare(sql)
                .unwrap()
                .query_map([], |row| row.get(0))
                .unwrap()
                .collect::<Result<_, _>>()
                .unwrap()
        };
        assert_eq!(
            strings("SELECT id FROM session_group ORDER BY id"),
            ["g-pi"],
            "DSH 对话连同里面的终端整段删掉"
        );
        assert_eq!(strings("SELECT id FROM session ORDER BY id"), ["s-pi"]);
        assert_eq!(strings("SELECT agent FROM history_title"), ["pi"]);
        assert_eq!(strings("SELECT engine_kind_id FROM agent_acp_env"), ["pi"]);
        assert!(strings("SELECT id FROM agent_profile").is_empty());
        assert_eq!(strings("SELECT id FROM agent_definition"), ["a-pi"]);
        assert!(strings("SELECT agent_definition_id FROM default_conversation_agent").is_empty());
        assert_eq!(
            strings("SELECT action_key FROM new_session_pin"),
            ["conversation:agent:a-pi"]
        );
        assert_eq!(
            strings("SELECT provider FROM auto_model_provider"),
            ["token-x"],
            "Pi 的名单保留，DSH 的删掉"
        );
        assert!(
            strings("SELECT name FROM pragma_table_info('published_session')")
                .contains(&"cli_exited".to_string()),
            "v23 一路升到当前，v25 的列也要补上"
        );
        drop(connection);
    }

    #[test]
    fn v24_database_adds_cli_exited_to_published_sessions() {
        let dir = temp_dir("v24-migration");
        let path = dir.join(DATABASE_FILE_NAME);
        let connection = rusqlite::Connection::open(&path).unwrap();
        connection
            .execute_batch(crate::schema::CREATE_SCHEMA)
            .unwrap();
        connection.execute_batch(V34_AGENT_COMMAND).unwrap();
        connection
            .execute_batch(V25_WORKSPACE_CATALOG_WRITER)
            .unwrap();
        connection.execute_batch(V24_PUBLISHED_SESSION).unwrap();
        connection
            .execute_batch(
                "INSERT INTO published_session(
                   id, cwd, launch, provider, conversation_id, title, phase, phase_since,
                   updated_at, structured_events, turn_events, agent_event_version, tokens_used,
                   branch, dirty_files_json
                 ) VALUES (
                   't1', '/work', 'claude', 'claude', 'conv-1', '旧会话', 'succeeded', 1,
                   2, 1, 1, 1, NULL, NULL, X'5B5D'
                 );",
            )
            .unwrap();
        connection.pragma_update(None, "user_version", 24).unwrap();
        drop(connection);

        let store = Store::open_or_create(&path).unwrap();
        assert_eq!(Store::schema_version(&path), Some(STORE_SCHEMA_VERSION));
        let sessions = store.published_sessions().unwrap();
        assert_eq!(sessions.len(), 1);
        assert_eq!(sessions[0].conversation_id.as_deref(), Some("conv-1"));
        assert!(!sessions[0].cli_exited, "旧库里的会话按 CLI 未退出迁移");
    }

    /// v25 的库：工作区目录删掉写入方两列，版本号原样留着，升完和新建的库一个形状。
    #[test]
    fn v25_database_drops_the_workspace_catalog_writer() {
        let dir = temp_dir("v25-migration");
        let path = dir.join(DATABASE_FILE_NAME);
        let connection = rusqlite::Connection::open(&path).unwrap();
        connection
            .execute_batch(crate::schema::CREATE_SCHEMA)
            .unwrap();
        connection.execute_batch(V34_AGENT_COMMAND).unwrap();
        connection
            .execute_batch(&format!(
                "{V28_WORKSPACE_EPOCH}
                 {V25_WORKSPACE_CATALOG_WRITER}
                 INSERT INTO workspace_catalog(id, revision, writer, writer_seq)
                 VALUES (1, 7, 'client-a', 3);"
            ))
            .unwrap();
        connection.pragma_update(None, "user_version", 25).unwrap();
        drop(connection);

        let store = Store::open_or_create(&path).unwrap();
        assert_eq!(store.workspace_catalog_revision().unwrap(), 7);
        assert_eq!(store.open_workspace_project("/a").unwrap().revision, 8);
        drop(store);

        assert_eq!(Store::schema_version(&path), Some(STORE_SCHEMA_VERSION));
        let connection = rusqlite::Connection::open(&path).unwrap();
        assert_eq!(
            imp::table_columns(&connection, "workspace_catalog").unwrap(),
            ["id", "revision", "epoch"]
        );
        drop(connection);
        let fresh = dir.join("fresh.sqlite3");
        drop(Store::open_or_create(&fresh).unwrap());
        assert_eq!(
            normalized_schema(&path),
            normalized_schema(&fresh),
            "从 v25 升上来的库要和新建的库一个形状"
        );
        assert!(
            path.with_file_name(format!("{DATABASE_FILE_NAME}.bak-v25"))
                .exists()
        );
    }

    #[test]
    fn v3_database_with_a_cursor_row_migrates_to_current() {
        let dir = temp_dir("v3-migration");
        let path = dir.join(DATABASE_FILE_NAME);
        let connection = rusqlite::Connection::open(&path).unwrap();
        connection.execute_batch(&v3_schema()).unwrap();
        connection
            .execute(
                "INSERT INTO subscription_cursor(
                   plugin_id, subscription_id, last_acked_sequence, updated_at_ms
                 ) VALUES ('com.example', 'tasks', 17, 10)",
                [],
            )
            .unwrap();
        connection.pragma_update(None, "user_version", 3).unwrap();
        drop(connection);

        drop(Store::open_or_create(&path).unwrap());
        assert_eq!(Store::schema_version(&path), Some(STORE_SCHEMA_VERSION));
        let cursors: u32 = rusqlite::Connection::open(&path)
            .unwrap()
            .query_row(
                "SELECT COUNT(*) FROM sqlite_schema
                 WHERE type = 'table' AND name = 'subscription_cursor'",
                [],
                |row| row.get(0),
            )
            .unwrap();
        assert_eq!(cursors, 0, "持久投递在 v23 整个删掉");
    }

    #[test]
    fn v4_database_migrates_to_current() {
        let dir = temp_dir("v4-migration");
        let path = dir.join(DATABASE_FILE_NAME);
        let connection = rusqlite::Connection::open(&path).unwrap();
        connection.execute_batch(&v4_schema()).unwrap();
        connection.pragma_update(None, "user_version", 4).unwrap();
        drop(connection);

        drop(Store::open_or_create(&path).unwrap());
        let connection = rusqlite::Connection::open(&path).unwrap();
        assert_eq!(
            connection
                .query_row("PRAGMA user_version", [], |row| row.get::<_, u32>(0))
                .unwrap(),
            STORE_SCHEMA_VERSION
        );
        assert_eq!(
            connection
                .query_row(
                    "SELECT COUNT(*) FROM sqlite_schema
                     WHERE type = 'table' AND name = 'event_delivery_retry'",
                    [],
                    |row| row.get::<_, u32>(0),
                )
                .unwrap(),
            0
        );
        drop(connection);
    }

    fn kept_history_title(store: &Store) -> String {
        store
            .all_history_titles()
            .unwrap()
            .into_iter()
            .next()
            .expect("迁移不能丢掉历史标题")
            .custom_title
    }

    #[test]
    fn migrates_released_v5_schema_dropping_multica_columns() {
        let dir = temp_dir("migrate-v5-release");
        let path = dir.join(DATABASE_FILE_NAME);
        let connection = rusqlite::Connection::open(&path).unwrap();
        connection.execute_batch(&v5_schema()).unwrap();
        connection
            .execute_batch(
                "INSERT INTO session_group(id, position) VALUES ('g1', 0);
                 INSERT INTO session(id, group_id, kind) VALUES ('s1', 'g1', 'acp');
                 INSERT INTO acp_detail(
                   session_id, agent, launch_command, multica_issue_id, multica_workspace_id
                 ) VALUES ('s1', 'codex', 'codex acp', 'issue-1', 'ws-1');
                 INSERT INTO history_title(agent, profile_id, resume_id, custom_title, updated_at_ms)
                 VALUES ('codex', '', 'r1', 'keep', 1);",
            )
            .unwrap();
        connection.pragma_update(None, "user_version", 5).unwrap();
        drop(connection);

        let store = Store::open_or_create(&path).unwrap();
        assert_eq!(kept_history_title(&store), "keep");
        drop(store);

        let connection = rusqlite::Connection::open(&path).unwrap();
        assert_eq!(
            connection
                .query_row("PRAGMA user_version", [], |row| row.get::<_, u32>(0))
                .unwrap(),
            STORE_SCHEMA_VERSION
        );
        let columns = connection
            .prepare("PRAGMA table_info(acp_detail)")
            .unwrap()
            .query_map([], |row| row.get::<_, String>(1))
            .unwrap()
            .collect::<Result<Vec<_>, _>>()
            .unwrap();
        assert!(!columns.iter().any(|column| column.starts_with("multica_")));
        assert_eq!(
            connection
                .query_row(
                    "SELECT launch_command FROM acp_detail WHERE session_id = 's1'",
                    [],
                    |row| row.get::<_, String>(0)
                )
                .unwrap(),
            "codex acp"
        );
        drop(connection);
    }

    #[test]
    fn migrates_recognized_v1_schema_without_losing_rows() {
        let dir = temp_dir("migrate-v1");
        let path = dir.join(DATABASE_FILE_NAME);
        let connection = rusqlite::Connection::open(&path).unwrap();
        connection.execute_batch(v1_schema()).unwrap();
        connection
            .execute(
                "INSERT INTO history_title(agent, profile_id, resume_id, custom_title, updated_at_ms)
                 VALUES ('codex', '', 'r1', 'keep', 1)",
                [],
            )
            .unwrap();
        connection.pragma_update(None, "user_version", 1).unwrap();
        drop(connection);

        let store = Store::open_or_create(&path).unwrap();
        assert_eq!(kept_history_title(&store), "keep");
    }

    #[test]
    fn migrates_released_v6_schema_adding_agent_ownership_columns() {
        let dir = temp_dir("migrate-v6-release");
        let path = dir.join(DATABASE_FILE_NAME);
        let connection = rusqlite::Connection::open(&path).unwrap();
        connection.execute_batch(&v6_schema()).unwrap();
        connection
            .execute_batch(
                "INSERT INTO session_group(id, position) VALUES ('g1', 0);
                 INSERT INTO session(id, group_id, kind) VALUES ('s1', 'g1', 'acp');
                 INSERT INTO acp_detail(session_id, agent, launch_command)
                 VALUES ('s1', 'pi', 'pi acp');",
            )
            .unwrap();
        connection.pragma_update(None, "user_version", 6).unwrap();
        drop(connection);

        let store = Store::open_or_create(&path).unwrap();
        drop(store);

        let connection = rusqlite::Connection::open(&path).unwrap();
        assert_eq!(
            connection
                .query_row("PRAGMA user_version", [], |row| row.get::<_, u32>(0))
                .unwrap(),
            STORE_SCHEMA_VERSION
        );
        // 旧行必须原样保留，新列以 NULL 补齐。
        let row: (String, Option<String>, Option<String>) = connection
            .query_row(
                "SELECT agent, agent_definition_id, automation_id FROM acp_detail
                 WHERE session_id = 's1'",
                [],
                |row| Ok((row.get(0)?, row.get(1)?, row.get(2)?)),
            )
            .unwrap();
        assert_eq!(row, ("pi".to_string(), None, None));
    }

    /// v7 的库一路迁到当前版本。v9 之前的自动化只存在 `kv` 文档里，那套导入已经删了
    /// （产品没发布过，真实库都在 v16 之后），这里只保证结构收敛、`kv` 不留。
    #[test]
    fn migrates_v7_schema_to_current_without_kv() {
        let dir = temp_dir("migrate-v7");
        let path = dir.join(DATABASE_FILE_NAME);
        let connection = rusqlite::Connection::open(&path).unwrap();
        connection.execute_batch(&v7_schema()).unwrap();
        connection
            .execute_batch(
                "INSERT INTO kv(scope, key, value, value_type, updated_at_ms)
                 VALUES ('automation_run_transcript', 'run-1', X'5B5D', 'blob', 9);
                 INSERT INTO history_title(agent, profile_id, resume_id, custom_title, updated_at_ms)
                 VALUES ('codex', '', 'r1', 'keep', 1);",
            )
            .unwrap();
        connection.pragma_update(None, "user_version", 7).unwrap();
        drop(connection);

        let store = Store::open_or_create(&path).unwrap();
        assert_eq!(kept_history_title(&store), "keep");
        assert_eq!(
            store.get_automation_run_transcript("run-1").unwrap(),
            None,
            "没有对应 Run 的对话记录随外键重建丢掉"
        );
        drop(store);
        assert_eq!(Store::schema_version(&path), Some(STORE_SCHEMA_VERSION));
        let connection = rusqlite::Connection::open(&path).unwrap();
        let kv_exists: bool = connection
            .query_row(
                "SELECT EXISTS(SELECT 1 FROM sqlite_schema WHERE name = 'kv')",
                [],
                |row| row.get(0),
            )
            .unwrap();
        assert!(!kv_exists);
        drop(connection);
    }

    fn json_bytes(value: serde_json::Value) -> Vec<u8> {
        serde_json::to_vec(&value).unwrap()
    }

    fn shell_action_json() -> Vec<u8> {
        json_bytes(json!({"type": "shell", "command": "true", "args": []}))
    }

    fn run_record(
        id: &str,
        source: &str,
        status: &str,
        created_at: i64,
        delivery_attempts: i64,
        name: &str,
    ) -> AutomationRunRecord {
        AutomationRunRecord {
            id: id.into(),
            automation_id: "auto-1".into(),
            source: source.into(),
            status: status.into(),
            created_at,
            scheduled_for: None,
            started_at: None,
            delivery_attempt_at: None,
            delivery_attempts,
            finished_at: None,
            session_id: None,
            provider_session_id: None,
            output: None,
            error: None,
            runtime_released_at: None,
            error_code: None,
            context_json: json_bytes(json!({
                "automation_name": name,
                "cwd": "/",
                "permission_mode": "full_access",
                "action": {"type": "shell", "command": "true", "args": []}
            })),
        }
    }

    fn automation(id: &str, name: &str) -> AutomationRecord {
        AutomationRecord {
            id: id.into(),
            name: name.into(),
            enabled: true,
            workspace_dir: None,
            trigger_json: json_bytes(json!({"schedules": []})),
            action_json: shell_action_json(),
            sinks_json: b"[]".to_vec(),
        }
    }

    fn seeded_automation_store(name: &str) -> Store {
        let store = Store::open_or_create(temp_dir(name).join(DATABASE_FILE_NAME)).unwrap();
        store
            .apply_automation_change(&AutomationChange {
                store_id: Some("store-1".into()),
                revision: Some(4),
                timezone_fingerprint: Some("UTC:0".into()),
                put_automations: vec![automation("auto-1", "Morning")],
                put_runs: vec![
                    run_record("run-keep", "manual", "completed", 1, 1, "Morning"),
                    run_record("run-drop", "scheduled", "failed", 2, 0, "Morning"),
                ],
                put_states: vec![AutomationStateRecord {
                    automation_id: "auto-1".into(),
                    next_run_at: Some(10),
                    last_run_id: Some("run-keep".into()),
                }],
                ..Default::default()
            })
            .unwrap();
        store
    }

    #[test]
    fn automation_changes_touch_only_the_rows_they_name() {
        let store = seeded_automation_store("automation-rows");
        store
            .put_automation_run_transcript("run-keep", b"[1]")
            .unwrap();
        store
            .put_automation_run_transcript("run-drop", b"[2]")
            .unwrap();

        let mut renamed = automation("auto-1", "Evening");
        renamed.enabled = false;
        store
            .apply_automation_change(&AutomationChange {
                revision: Some(5),
                put_automations: vec![automation("auto-2", "Second"), renamed],
                delete_runs: vec!["run-drop".into()],
                ..Default::default()
            })
            .unwrap();

        let loaded = store.automation_rows().unwrap();
        assert_eq!(loaded.revision, 5);
        assert_eq!(loaded.store_id, "store-1", "没点名的元数据不动");
        assert_eq!(loaded.timezone_fingerprint, "UTC:0");
        assert_eq!(
            loaded
                .automations
                .iter()
                .map(|automation| (automation.id.as_str(), automation.name.as_str()))
                .collect::<Vec<_>>(),
            [("auto-1", "Evening"), ("auto-2", "Second")],
            "改过的留在原位，新的排在最后"
        );
        assert!(!loaded.automations[0].enabled);
        assert_eq!(
            loaded.states,
            [AutomationStateRecord {
                automation_id: "auto-1".into(),
                next_run_at: Some(10),
                last_run_id: Some("run-keep".into()),
            }],
            "改定义不碰状态行"
        );
        assert_eq!(loaded.runs.len(), 1);
        assert_eq!(loaded.runs[0].id, "run-keep");
        assert_eq!(
            store.get_automation_run_transcript("run-keep").unwrap(),
            Some(b"[1]".to_vec())
        );
        assert_eq!(
            store.get_automation_run_transcript("run-drop").unwrap(),
            None,
            "删 Run 连带删对话存档"
        );
        assert_eq!(
            store.automation_run("run-keep").unwrap().unwrap().status,
            "completed"
        );
        assert_eq!(store.automation_run("run-drop").unwrap(), None);
        assert_eq!(
            store
                .automations()
                .unwrap()
                .iter()
                .map(|automation| automation.id.as_str())
                .collect::<Vec<_>>(),
            ["auto-1", "auto-2"]
        );

        store
            .apply_automation_change(&AutomationChange {
                delete_automations: vec!["auto-1".into()],
                ..Default::default()
            })
            .unwrap();
        let loaded = store.automation_rows().unwrap();
        assert_eq!(loaded.automations.len(), 1);
        assert!(
            loaded.states.is_empty() && loaded.runs.is_empty(),
            "删自动化级联"
        );
    }

    #[test]
    fn deleting_the_last_run_clears_the_state_pointer() {
        let store = seeded_automation_store("automation-last-run");
        store
            .apply_automation_change(&AutomationChange {
                delete_runs: vec!["run-keep".into()],
                ..Default::default()
            })
            .unwrap();
        assert_eq!(store.automation_rows().unwrap().states[0].last_run_id, None);

        let dangling = store.apply_automation_change(&AutomationChange {
            put_states: vec![AutomationStateRecord {
                automation_id: "auto-1".into(),
                next_run_at: None,
                last_run_id: Some("missing".into()),
            }],
            ..Default::default()
        });
        assert!(dangling.is_err(), "指向不存在的 Run 由外键拒绝");
    }

    #[test]
    fn unreleased_runs_cannot_share_a_session() {
        let store = seeded_automation_store("automation-live-session");
        let mut first = run_record("run-a", "manual", "running", 3, 0, "Morning");
        first.session_id = Some("session-1".into());
        let mut second = run_record("run-b", "manual", "running", 4, 0, "Morning");
        second.session_id = Some("session-1".into());
        store
            .apply_automation_change(&AutomationChange {
                put_runs: vec![first.clone()],
                ..Default::default()
            })
            .unwrap();
        let shared = store.apply_automation_change(&AutomationChange {
            put_runs: vec![second.clone()],
            ..Default::default()
        });
        assert!(shared.is_err());
        assert!(
            store.automation_run("run-b").unwrap().is_none(),
            "整个事务回滚"
        );

        first.runtime_released_at = Some(5);
        store
            .apply_automation_change(&AutomationChange {
                put_runs: vec![first, second],
                ..Default::default()
            })
            .unwrap();
    }

    /// v42 的库：状态表的 `last_run_id` 没有外键、没有会话唯一索引，自动化库还记着
    /// `schema_version`，定义里可能留着已删的通知目标，模型选择里留着早已不读的几行。
    #[test]
    fn migrates_v42_automation_rows_and_stale_config_memory() {
        use rusqlite::OptionalExtension;

        let dir = temp_dir("migrate-v42-automation");
        let path = dir.join(DATABASE_FILE_NAME);
        let connection = rusqlite::Connection::open(&path).unwrap();
        connection
            .execute_batch(&format!(
                "{}
                 {}
                 DROP INDEX automation_run_live_session_idx;
                 DROP TABLE automation_state;
                 CREATE TABLE automation_state (
                   automation_id TEXT PRIMARY KEY REFERENCES automation(id) ON DELETE CASCADE,
                   next_run_at INTEGER,
                   last_run_id TEXT
                 );
                 INSERT INTO automation(
                   id, name, enabled, workspace_dir, position, trigger_json, action_json,
                   sinks_json
                 ) VALUES
                   ('auto-1', 'A', 1, NULL, 0, X'7B7D', X'7B7D',
                    CAST('[{{\"type\":\"feishu\"}},{{\"type\":\"app\"}}]' AS BLOB)),
                   ('auto-2', 'B', 1, NULL, 1, X'7B7D', X'7B7D', X'5B5D');
                 INSERT INTO automation_state(automation_id, next_run_at, last_run_id)
                 VALUES ('auto-1', 7, 'gone'), ('auto-2', NULL, NULL);
                 INSERT INTO automation_meta(key, value)
                 VALUES ('schema_version', '1'), ('store_id', 's'), ('revision', '9');
                 INSERT INTO agent_acp_config_memory(engine_kind_id, config_id, value_id, position)
                 VALUES ('pi', 'model', 'm', 0), ('pi', 'thought_level', 'max', 1),
                        ('pi', 'mode', 'bypassPermissions', 2), ('custom', 'model', 'x', 0),
                        ('codex', 'model', 'gpt', 0);
                 PRAGMA user_version = 42;",
                crate::schema::CREATE_SCHEMA,
                crate::schema::ENSURE_WORKSPACE_EPOCH
            ))
            .unwrap();
        drop(connection);

        let store = Store::open(&path).unwrap();
        let rows = store.automation_rows().unwrap();
        assert_eq!(rows.store_id, "s");
        assert_eq!(rows.revision, 9);
        assert_eq!(
            rows.automations[0].sinks_json,
            br#"[{"type":"app"}]"#.to_vec()
        );
        assert_eq!(rows.automations[1].sinks_json, b"[]".to_vec());
        assert_eq!(
            rows.states
                .iter()
                .map(|state| (state.automation_id.as_str(), state.next_run_at))
                .collect::<Vec<_>>(),
            [("auto-1", Some(7)), ("auto-2", None)]
        );
        assert!(
            rows.states.iter().all(|state| state.last_run_id.is_none()),
            "指向不存在的 Run 的置空"
        );
        assert_eq!(
            store
                .agent_config()
                .unwrap()
                .config_memory
                .iter()
                .map(|record| (record.engine_kind_id.as_str(), record.config_id.as_str()))
                .collect::<Vec<_>>(),
            [("codex", "model"), ("pi", "mode")]
        );
        drop(store);

        let connection = rusqlite::Connection::open(&path).unwrap();
        let schema_version: Option<String> = connection
            .query_row(
                "SELECT value FROM automation_meta WHERE key = 'schema_version'",
                [],
                |row| row.get(0),
            )
            .optional()
            .unwrap();
        assert_eq!(schema_version, None);
        drop(connection);

        let fresh = dir.join("fresh.sqlite3");
        drop(Store::open_or_create(&fresh).unwrap());
        assert_eq!(
            normalized_schema(&path),
            normalized_schema(&fresh),
            "从 v43 升上来的库要和新建的库一个形状"
        );
        assert!(
            path.with_file_name(format!("{DATABASE_FILE_NAME}.bak-v42"))
                .exists()
        );
    }

    #[test]
    fn rejects_v5_schema_with_unrecognized_acp_extensions() {
        let dir = temp_dir("migrate-v5-acp-detail");
        let path = dir.join(DATABASE_FILE_NAME);
        let connection = rusqlite::Connection::open(&path).unwrap();
        connection.execute_batch(crate::schema::V17_SCHEMA).unwrap();
        connection
            .execute_batch("ALTER TABLE acp_detail ADD COLUMN obsolete_context TEXT")
            .unwrap();
        connection.pragma_update(None, "user_version", 5).unwrap();
        drop(connection);

        let error = Store::open_or_create(&path).unwrap_err();
        assert!(
            error
                .to_string()
                .contains("Database schema 5 has an unrecognized shape"),
            "unexpected error: {error}"
        );
        let connection = rusqlite::Connection::open(&path).unwrap();
        assert_eq!(
            connection
                .query_row("PRAGMA user_version", [], |row| row.get::<_, u32>(0))
                .unwrap(),
            5
        );
        let columns = connection
            .prepare("PRAGMA table_info(acp_detail)")
            .unwrap()
            .query_map([], |row| row.get::<_, String>(1))
            .unwrap()
            .collect::<Result<Vec<_>, _>>()
            .unwrap();
        assert!(columns.contains(&"obsolete_context".to_string()));
    }

    #[test]
    fn concurrent_first_open_initializes_once() {
        let dir = temp_dir("concurrent-open");
        let path = dir.join(DATABASE_FILE_NAME);
        let barrier = std::sync::Arc::new(std::sync::Barrier::new(8));
        let threads = (0..8)
            .map(|index| {
                let barrier = std::sync::Arc::clone(&barrier);
                let path = path.clone();
                std::thread::spawn(move || {
                    barrier.wait();
                    let store = Store::open_or_create(path).unwrap();
                    store
                        .put_paired_device(&PairedDevice {
                            endpoint_id: format!("worker-{index}"),
                            name: "ready".into(),
                            paired_at_ms: 1,
                            last_seen_at_ms: None,
                        })
                        .unwrap();
                })
            })
            .collect::<Vec<_>>();
        for thread in threads {
            thread.join().unwrap();
        }
        let store = Store::open_or_create(path).unwrap();
        assert_eq!(store.list_paired_devices().unwrap().len(), 8);
    }

    #[test]
    fn newer_schema_is_rejected() {
        let dir = temp_dir("newer-schema");
        let path = dir.join(DATABASE_FILE_NAME);
        let store = Store::open_or_create(&path).unwrap();
        drop(store);
        let connection = rusqlite::Connection::open(&path).unwrap();
        connection
            .pragma_update(None, "journal_mode", "DELETE")
            .unwrap();
        connection.pragma_update(None, "user_version", 99).unwrap();
        drop(connection);
        let error = Store::open_or_create(&path).unwrap_err();
        assert!(
            matches!(
                error,
                StoreError::SchemaTooNew {
                    observed: 99,
                    supported: STORE_SCHEMA_VERSION
                }
            ),
            "{error}"
        );
        let connection = rusqlite::Connection::open(&path).unwrap();
        let journal_mode = connection
            .query_row("PRAGMA journal_mode", [], |row| row.get::<_, String>(0))
            .unwrap();
        assert_eq!(journal_mode, "delete", "拒绝未来 schema 时不得先改库");
    }

    #[test]
    fn unknown_schema_is_rejected_without_dropping_rows() {
        let dir = temp_dir("unknown-v1");
        let path = dir.join(DATABASE_FILE_NAME);
        let connection = rusqlite::Connection::open(&path).unwrap();
        connection
            .execute_batch(
                "CREATE TABLE mystery (
                   id TEXT PRIMARY KEY,
                   payload TEXT NOT NULL
                 );
                 INSERT INTO mystery(id, payload) VALUES ('keep-me', 'user-data');
                 PRAGMA user_version = 1;",
            )
            .unwrap();
        drop(connection);

        let error = Store::open_or_create(&path).unwrap_err();
        assert!(error.to_string().contains("unrecognized shape"), "{error}");
        assert!(error.to_string().contains("isn't wiped"), "{error}");

        let connection = rusqlite::Connection::open(&path).unwrap();
        let payload: String = connection
            .query_row(
                "SELECT payload FROM mystery WHERE id = 'keep-me'",
                [],
                |row| row.get(0),
            )
            .unwrap();
        assert_eq!(payload, "user-data");
        let rebuilt: bool = connection
            .query_row(
                "SELECT EXISTS(SELECT 1 FROM sqlite_schema WHERE type = 'table' AND name = 'task')",
                [],
                |row| row.get(0),
            )
            .unwrap();
        assert!(!rebuilt, "拒绝打开时不得重建当前 schema");
    }

    #[test]
    fn malformed_current_schema_is_rejected_without_dropping_rows() {
        let dir = temp_dir("malformed-current");
        let path = dir.join(DATABASE_FILE_NAME);
        let store = Store::open_or_create(&path).unwrap();
        drop(store);

        let connection = rusqlite::Connection::open(&path).unwrap();
        connection
            .execute(
                "INSERT INTO project(root, position) VALUES ('/keep-me', 0)",
                [],
            )
            .unwrap();
        connection
            .execute("ALTER TABLE project ADD COLUMN unexpected TEXT", [])
            .unwrap();
        drop(connection);

        let error = Store::open_or_create(&path).unwrap_err();
        assert!(error.to_string().contains("unrecognized shape"), "{error}");

        let connection = rusqlite::Connection::open(&path).unwrap();
        let root: String = connection
            .query_row("SELECT root FROM project WHERE position = 0", [], |row| {
                row.get(0)
            })
            .unwrap();
        assert_eq!(root, "/keep-me");
    }

    #[test]
    fn every_v1_table_column_shape_is_validated() {
        for table in [
            "acp_detail",
            "history_title",
            "kv",
            "launch_entry",
            "layout_node",
            "project",
            "session",
            "session_group",
        ] {
            let dir = temp_dir(&format!("malformed-v1-{table}"));
            let path = dir.join(DATABASE_FILE_NAME);
            let connection = rusqlite::Connection::open(&path).unwrap();
            connection.execute_batch(v1_schema()).unwrap();
            connection
                .execute(
                    "INSERT INTO kv(scope, key, value, value_type, updated_at_ms)
                     VALUES ('document:test.json', '$', X'6B656570', 'blob', 1)",
                    [],
                )
                .unwrap();
            connection
                .execute(
                    &format!("ALTER TABLE {table} ADD COLUMN unexpected TEXT"),
                    [],
                )
                .unwrap();
            connection.pragma_update(None, "user_version", 1).unwrap();
            drop(connection);

            let error = Store::open_or_create(&path).unwrap_err();
            assert!(
                error.to_string().contains("unrecognized shape"),
                "{table}: {error}"
            );
            let connection = rusqlite::Connection::open(&path).unwrap();
            let value: Vec<u8> = connection
                .query_row(
                    "SELECT value FROM kv WHERE scope = 'document:test.json' AND key = '$'",
                    [],
                    |row| row.get(0),
                )
                .unwrap();
            assert_eq!(value, b"keep", "{table}");
            assert_eq!(
                connection
                    .query_row("PRAGMA user_version", [], |row| row.get::<_, u32>(0))
                    .unwrap(),
                1,
                "{table}"
            );
        }
    }

    #[test]
    fn v1_indexes_foreign_keys_and_checks_are_validated() {
        let variants = [
            (
                "session-index",
                v1_schema().replace(
                    "CREATE INDEX session_group_id_idx ON session(group_id);",
                    "",
                ),
            ),
            (
                "layout-root-index",
                v1_schema().replace(
                    "CREATE UNIQUE INDEX layout_node_root_idx\n  ON layout_node(group_id)\n  WHERE parent_id IS NULL;",
                    "",
                ),
            ),
            (
                "session-foreign-key",
                v1_schema().replacen(
                    "group_id TEXT NOT NULL REFERENCES session_group(id) ON DELETE CASCADE,",
                    "group_id TEXT NOT NULL,",
                    1,
                ),
            ),
            (
                "session-kind-check",
                v1_schema().replace(
                    "kind TEXT NOT NULL CHECK (kind IN ('terminal', 'acp')),",
                    "kind TEXT NOT NULL,",
                ),
            ),
        ];
        for (name, schema) in variants {
            let dir = temp_dir(&format!("malformed-v1-{name}"));
            let path = dir.join(DATABASE_FILE_NAME);
            let connection = rusqlite::Connection::open(&path).unwrap();
            connection.execute_batch(&schema).unwrap();
            connection.pragma_update(None, "user_version", 1).unwrap();
            drop(connection);

            let error = Store::open_or_create(&path).unwrap_err();
            assert!(
                error.to_string().contains("unrecognized shape"),
                "{name}: {error}"
            );
            let connection = rusqlite::Connection::open(&path).unwrap();
            assert_eq!(
                connection
                    .query_row("PRAGMA user_version", [], |row| row.get::<_, u32>(0))
                    .unwrap(),
                1,
                "{name}"
            );
        }
    }

    #[test]
    fn migration_shape_failure_rolls_back_schema_version_and_data() {
        let dir = temp_dir("migration-shape-rollback");
        let path = dir.join(DATABASE_FILE_NAME);
        let mut connection = rusqlite::Connection::open(&path).unwrap();
        connection.execute_batch(v1_schema()).unwrap();
        connection
            .execute(
                "INSERT INTO kv(scope, key, value, value_type, updated_at_ms)
                 VALUES ('document:test.json', '$', X'6B656570', 'blob', 1)",
                [],
            )
            .unwrap();
        connection.pragma_update(None, "user_version", 1).unwrap();
        let malformed_migration = crate::schema::MIGRATE_V1_TO_V2.replace(
            "result_json BLOB NOT NULL,\n  PRIMARY KEY",
            "result_json BLOB NOT NULL,\n  unexpected TEXT,\n  PRIMARY KEY",
        );
        {
            let transaction = connection
                .transaction_with_behavior(rusqlite::TransactionBehavior::Immediate)
                .unwrap();
            let error = imp::migrate_v1_schema(&transaction, &malformed_migration).unwrap_err();
            assert!(error.to_string().contains("unrecognized shape"), "{error}");
        }

        assert_eq!(
            connection
                .query_row("PRAGMA user_version", [], |row| row.get::<_, u32>(0))
                .unwrap(),
            1
        );
        let value: Vec<u8> = connection
            .query_row(
                "SELECT value FROM kv WHERE scope = 'document:test.json' AND key = '$'",
                [],
                |row| row.get(0),
            )
            .unwrap();
        assert_eq!(value, b"keep");
        let event_log_exists: bool = connection
            .query_row(
                "SELECT EXISTS(
                   SELECT 1 FROM sqlite_schema WHERE type = 'table' AND name = 'event_log'
                 )",
                [],
                |row| row.get(0),
            )
            .unwrap();
        assert!(!event_log_exists);
        drop(connection);
    }

    #[test]
    fn reopening_current_schema_keeps_rows() {
        let dir = temp_dir("reopen-keeps-rows");
        let path = dir.join(DATABASE_FILE_NAME);
        let store = Store::open_or_create(&path).unwrap();
        store
            .put_launch_snapshot(&LaunchSnapshot {
                version: 7,
                entries: vec![LaunchEntryRecord {
                    label: "Claude".into(),
                    command: "claude".into(),
                    provider: Some("claude".into()),
                }],
            })
            .unwrap();
        drop(store);

        let store = Store::open_or_create(&path).unwrap();
        let launch = store.get_launch_snapshot().unwrap().unwrap();
        assert_eq!(launch.entries[0].label, "Claude");
        drop(store);

        let mut connection = rusqlite::Connection::open(&path).unwrap();
        let transaction = connection.transaction().unwrap();
        transaction
            .execute(
                "ALTER TABLE launch_entry ADD COLUMN note TEXT NOT NULL DEFAULT ''",
                [],
            )
            .unwrap();
        let label: String = transaction
            .query_row(
                "SELECT label FROM launch_entry WHERE position = 0",
                [],
                |row| row.get(0),
            )
            .unwrap();
        assert_eq!(label, "Claude");
        let note: String = transaction
            .query_row(
                "SELECT note FROM launch_entry WHERE position = 0",
                [],
                |row| row.get(0),
            )
            .unwrap();
        assert_eq!(note, "");
        transaction.commit().unwrap();
    }

    /// 最近活动时间由守护按新建那一刻写，不用客户端带来的。比对其余字段时把期望里的换成
    /// 库里存的那个。
    fn stamped(
        mut expected: WorkspaceSessionRecord,
        stored: &WorkspaceSessionRecord,
    ) -> WorkspaceSessionRecord {
        expected.last_updated_at = stored.last_updated_at;
        expected
    }

    /// 一段终端对话、一段 ACP 对话，各字段都填上。
    fn full_conversations() -> Vec<WorkspaceSessionRecord> {
        vec![
            WorkspaceSessionRecord {
                id: "conv-terminals".into(),
                custom_title: Some("terminal group".into()),
                last_updated_at: 42,
                archived_at: None,
                workset_id: None,
                closed_workset_root: None,
                terminals: vec![
                    WorkspaceTerminalRecord {
                        id: Some("term-1".into()),
                        cwd: Some("/repo".into()),
                        custom_title: None,
                        launch_label: None,
                        launch_cmd: None,
                    },
                    WorkspaceTerminalRecord {
                        id: Some("term-2".into()),
                        cwd: Some("/repo/src".into()),
                        custom_title: Some("tests".into()),
                        launch_label: Some("Codex".into()),
                        launch_cmd: Some("codex".into()),
                    },
                ],
                acp: None,
            },
            WorkspaceSessionRecord {
                id: "conv-acp".into(),
                custom_title: Some("agent group".into()),
                last_updated_at: 84,
                archived_at: None,
                workset_id: None,
                closed_workset_root: None,
                terminals: Vec::new(),
                acp: Some(WorkspaceAcpRecord {
                    cwd: Some("/repo".into()),
                    sid: Some("acp-1".into()),
                    agent: "claude".into(),
                    profile_id: Some("profile-1".into()),
                    history_session_id: Some("history-1".into()),
                    launch_command: "claude --acp".into(),
                    launch_env: vec![("PROFILE".into(), "work".into())],
                    agent_definition_id: Some("agent-def-1".into()),
                    config_values: vec![("model".into(), "sonnet".into())],
                    pending_agent_preset: Some("先检查正确性和回归风险".into()),
                    session_title: Some("季度复盘".into()),
                    ..WorkspaceAcpRecord::default()
                }),
            },
        ]
    }

    #[test]
    fn workspace_is_split_across_the_relational_state_tables() {
        let dir = temp_dir("relational-workspace");
        let path = dir.join(DATABASE_FILE_NAME);
        let store = Store::open_or_create(&path).unwrap();
        let conversations = full_conversations();
        store.open_workspace_project("/repo").unwrap();
        for conversation in &conversations {
            store.create_workspace_conversation(conversation).unwrap();
            apply_names(&store, conversation);
        }

        let connection = rusqlite::Connection::open(&path).unwrap();
        for (table, expected) in [
            ("project", 1i64),
            ("session_group", 2),
            ("session", 3),
            ("acp_detail", 1),
        ] {
            let count: i64 = connection
                .query_row(&format!("SELECT COUNT(*) FROM {table}"), [], |row| {
                    row.get(0)
                })
                .unwrap();
            assert_eq!(count, expected, "{table}");
        }
        let profile: String = connection
            .query_row(
                "SELECT value FROM acp_launch_env WHERE session_id = 'acp-1' AND name = 'PROFILE'",
                [],
                |row| row.get(0),
            )
            .unwrap();
        assert_eq!(profile, "work");
        let model: String = connection
            .query_row(
                "SELECT value_id FROM acp_config_value
                 WHERE session_id = 'acp-1' AND config_id = 'model'",
                [],
                |row| row.get(0),
            )
            .unwrap();
        assert_eq!(model, "sonnet");
        let old_payload_tables: i64 = connection
            .query_row(
                "SELECT COUNT(*) FROM sqlite_schema
                 WHERE type = 'table' AND name IN ('workspace_meta', 'workspace_session')",
                [],
                |row| row.get(0),
            )
            .unwrap();
        assert_eq!(old_payload_tables, 0);

        // 每个字段都要活过落盘：智能体归属丢了，重启后对话会退化成按 cwd 成组的项目；
        // 标题丢了，同一智能体的多段对话名字全一样。
        let (_, restored) = store.workspace_directory().unwrap();
        assert_eq!(restored.projects, ["/repo"]);
        let expected: Vec<_> = conversations
            .iter()
            .zip(&restored.sessions)
            .map(|(expected, stored)| stamped(expected.clone(), stored))
            .collect();
        assert_eq!(restored.sessions, expected);
        let acp_columns = connection
            .prepare("PRAGMA table_info(acp_detail)")
            .unwrap()
            .query_map([], |row| row.get::<_, String>(1))
            .unwrap()
            .collect::<Result<Vec<_>, _>>()
            .unwrap();
        assert_eq!(
            acp_columns,
            [
                "session_id",
                "agent",
                "profile_id",
                "history_session_id",
                "launch_command",
                "pending_prompt",
                "agent_definition_id",
                "automation_id",
                "pending_agent_preset",
                "session_title",
            ]
        );

        drop(connection);

        // 改一段对话是整段替换，不能累积旧会话行。
        store
            .update_workspace_conversation(&conversations[0])
            .unwrap();
        let connection = rusqlite::Connection::open(&path).unwrap();
        assert_eq!(
            connection
                .query_row("SELECT COUNT(*) FROM session", [], |row| {
                    row.get::<_, i64>(0)
                })
                .unwrap(),
            3
        );
    }

    fn stored_history_id(store: &Store) -> Option<String> {
        store.workspace_directory().unwrap().1.sessions[0]
            .acp
            .as_ref()
            .unwrap()
            .history_session_id
            .clone()
    }

    /// 历史页「继续」新开的槽位：客户端新建对话常常比 acp_open 先落库。新建时必须留下
    /// 这次选中的 id，否则守护进程读到「行在、列空」，会当成已放弃、开一段空白会话。
    #[test]
    fn a_new_conversation_keeps_the_resumed_history_id() {
        let dir = temp_dir("history-first-save");
        let store = Store::open_or_create(dir.join(DATABASE_FILE_NAME)).unwrap();
        store
            .create_workspace_conversation(&acp_conversation(
                "conv-acp",
                Some("acp-1"),
                Some("pi-picked"),
            ))
            .unwrap();
        assert_eq!(
            store.stored_history_identity("acp-1").unwrap(),
            StoredHistoryIdentity::Bound("pi-picked".into())
        );
        store
            .update_workspace_conversation(&acp_conversation(
                "conv-acp",
                Some("acp-1"),
                Some("gui-stale"),
            ))
            .unwrap();
        assert_eq!(
            stored_history_id(&store).as_deref(),
            Some("pi-picked"),
            "只有新建时采用客户端的 id"
        );
    }

    #[test]
    fn daemon_confirmed_history_id_survives_client_updates() {
        let dir = temp_dir("history-owner");
        let store = Store::open_or_create(dir.join(DATABASE_FILE_NAME)).unwrap();
        let client = |history| acp_conversation("conv-acp", Some("acp-1"), history);
        assert_eq!(
            store
                .remember_history_session_id("acp-1", "pi-confirmed")
                .unwrap(),
            None
        );
        assert_eq!(
            store.stored_history_identity("acp-1").unwrap(),
            StoredHistoryIdentity::NoRow
        );
        store.create_workspace_conversation(&client(None)).unwrap();
        assert_eq!(
            store.stored_history_identity("acp-1").unwrap(),
            StoredHistoryIdentity::Unbound
        );
        assert!(
            store
                .remember_history_session_id("acp-1", "pi-confirmed")
                .unwrap()
                .unwrap()
                .changed
        );
        assert_eq!(
            store.stored_history_identity("acp-1").unwrap(),
            StoredHistoryIdentity::Bound("pi-confirmed".into())
        );
        assert_eq!(
            store.remember_history_session_id("acp-1", "  ").unwrap(),
            None
        );

        store.update_workspace_conversation(&client(None)).unwrap();
        assert_eq!(
            stored_history_id(&store).as_deref(),
            Some("pi-confirmed"),
            "客户端改对话时没带恢复身份，不能把守护进程已经确认的 id 写成空"
        );
        store
            .update_workspace_conversation(&client(Some("gui-stale")))
            .unwrap();
        assert_eq!(
            stored_history_id(&store).as_deref(),
            Some("pi-confirmed"),
            "行已经存在后，客户端不能换成另一份 id"
        );

        assert!(
            store
                .remember_history_session_id("acp-1", "pi-next")
                .unwrap()
                .unwrap()
                .changed
        );
        store.update_workspace_conversation(&client(None)).unwrap();
        assert_eq!(stored_history_id(&store).as_deref(), Some("pi-next"));

        assert!(store.clear_history_session_id("acp-1").unwrap().changed);
        store
            .update_workspace_conversation(&client(Some("gui-stale")))
            .unwrap();
        assert_eq!(
            stored_history_id(&store),
            None,
            "守护进程放弃的身份，客户端旧值不能再写回来"
        );
        assert_eq!(store.history_session_id("acp-1").unwrap(), None);
        assert_eq!(
            store.stored_history_identity("acp-1").unwrap(),
            StoredHistoryIdentity::Unbound
        );
        assert_eq!(
            store.stored_history_identity("acp-missing").unwrap(),
            StoredHistoryIdentity::NoRow
        );
    }

    /// 新建之后，对话的配置、预设、首条消息、活动时间只由守护按它看到的写：
    /// 真改了才推进版本，没有这段会话不建行，客户端整段替换带来的旧时间不算数。
    #[test]
    fn daemon_owns_live_acp_state_after_creation() {
        let dir = temp_dir("acp-live");
        let store = Store::open_or_create(dir.join(DATABASE_FILE_NAME)).unwrap();
        let mut created = acp_conversation("c1", Some("acp-1"), None);
        if let Some(acp) = &mut created.acp {
            acp.config_values = vec![("model".into(), "opus".into())];
            acp.pending_prompt = Some("先读一遍代码".into());
            acp.pending_agent_preset = Some("你是审查员".into());
        }
        store.create_workspace_conversation(&created).unwrap();
        let acp = |store: &Store| {
            store.workspace_directory().unwrap().1.sessions[0]
                .acp
                .clone()
                .unwrap()
        };
        let live = |change| store.update_workspace_acp_live("acp-1", change).unwrap();

        assert!(
            live(AcpLiveChange::ConfigValue {
                config_id: "model",
                value_id: "sonnet",
            })
            .changed
        );
        assert!(
            live(AcpLiveChange::ConfigValue {
                config_id: "mode",
                value_id: "plan",
            })
            .changed
        );
        assert!(
            !live(AcpLiveChange::ConfigValue {
                config_id: "mode",
                value_id: "plan",
            })
            .changed
        );
        assert_eq!(
            acp(&store).config_values,
            vec![
                ("model".to_string(), "sonnet".to_string()),
                ("mode".to_string(), "plan".to_string()),
            ]
        );

        assert!(live(AcpLiveChange::AgentPresetConsumed).changed);
        assert!(!live(AcpLiveChange::AgentPresetConsumed).changed);
        assert!(live(AcpLiveChange::PendingPromptSent).changed);
        assert!(!live(AcpLiveChange::PendingPromptSent).changed);
        assert_eq!(acp(&store).pending_prompt, None);
        assert_eq!(acp(&store).pending_agent_preset, None);

        // 新建时守护记下当时的时间，客户端带来的不算数。
        let born = store.workspace_directory().unwrap().1.sessions[0].last_updated_at;
        assert!(born > 0);
        assert!(live(AcpLiveChange::TurnEnded { at: born + 50 }).changed);
        assert!(!live(AcpLiveChange::TurnEnded { at: born + 40 }).changed);
        // 客户端（含没升级的旧客户端）带着新建时的旧值改对话，改不回去。
        assert!(
            !store
                .update_workspace_conversation(&created)
                .unwrap()
                .changed
        );
        assert_eq!(
            store.workspace_directory().unwrap().1.sessions[0].last_updated_at,
            born + 50,
            "活动时间只由守护记"
        );
        assert_eq!(acp(&store).config_values[0].1, "sonnet");
        assert_eq!(acp(&store).pending_prompt, None);
        assert_eq!(acp(&store).pending_agent_preset, None);

        let missing = store
            .update_workspace_acp_live(
                "acp-missing",
                AcpLiveChange::ConfigValue {
                    config_id: "model",
                    value_id: "opus",
                },
            )
            .unwrap();
        assert!(!missing.changed);
    }

    /// 恢复身份是目录的一部分：守护真改了才推进版本，同一个 id 再确认、已经放弃再放弃、
    /// 没有这一行，都不动。
    #[test]
    fn daemon_history_writes_bump_the_revision_only_on_change() {
        let dir = temp_dir("history-revision");
        let store = Store::open_or_create(dir.join(DATABASE_FILE_NAME)).unwrap();
        store
            .create_workspace_conversation(&acp_conversation("c1", Some("acp-1"), None))
            .unwrap();
        let commit = |revision, changed| WorkspaceDirectoryCommit { revision, changed };

        assert_eq!(
            store.remember_history_session_id("acp-1", "h1").unwrap(),
            Some(commit(2, true))
        );
        assert_eq!(
            store.remember_history_session_id("acp-1", "h1").unwrap(),
            Some(commit(2, false))
        );
        assert_eq!(
            store
                .remember_history_session_id("acp-missing", "h1")
                .unwrap(),
            None
        );
        assert_eq!(store.workspace_catalog_revision().unwrap(), 2);

        assert_eq!(
            store.clear_history_session_id("acp-1").unwrap(),
            commit(3, true)
        );
        assert_eq!(
            store.clear_history_session_id("acp-1").unwrap(),
            commit(3, false)
        );
        assert_eq!(
            store.clear_history_session_id("acp-missing").unwrap(),
            commit(3, false)
        );
    }

    fn with_definition(
        mut conversation: WorkspaceSessionRecord,
        definition: Option<&str>,
    ) -> WorkspaceSessionRecord {
        if let Some(acp) = conversation.acp.as_mut() {
            acp.agent_definition_id = definition.map(str::to_string);
        }
        conversation
    }

    /// 「存档属于哪个智能体」由库在写对话细节时自己记：provider 身份和智能体谁后到，都在
    /// 那次写入里补上绑定；缺一样就不记；换了智能体续接同一份存档，记新的。
    #[test]
    fn history_agent_binding_follows_the_conversation() {
        let dir = temp_dir("history-agent-binding");
        let store = Store::open_or_create(dir.join(DATABASE_FILE_NAME)).unwrap();
        let bound = |resume_id: &str| {
            store
                .history_agent_binding("claude", "", resume_id)
                .unwrap()
        };

        // 先有智能体，守护后确认 provider 身份。
        let first = with_definition(acp_conversation("c1", Some("acp-1"), None), Some("writer"));
        store.create_workspace_conversation(&first).unwrap();
        assert_eq!(bound("h1"), None);
        store.remember_history_session_id("acp-1", "h1").unwrap();
        assert_eq!(bound("h1").as_deref(), Some("writer"));

        // 没有智能体就不记；智能体只在新建时定，客户端改对话补不上。
        let second = with_definition(
            acp_conversation("c2", Some("acp-2"), Some("h2")),
            Some("  "),
        );
        store.create_workspace_conversation(&second).unwrap();
        assert_eq!(bound("h2"), None, "没有智能体就不记");
        store
            .update_workspace_conversation(&with_definition(second, Some("coder")))
            .unwrap();
        assert_eq!(bound("h2"), None, "ACP 那段新建之后客户端改不了");

        // 从历史续接：新建时两样都有，当场记上。
        let resumed = with_definition(
            acp_conversation("c5", Some("acp-5"), Some("h5")),
            Some("coder"),
        );
        store.create_workspace_conversation(&resumed).unwrap();
        assert_eq!(bound("h5").as_deref(), Some("coder"));

        // 换了智能体续接同一份存档：以对话上现在的为准。
        let third = with_definition(
            acp_conversation("c3", Some("acp-3"), Some("h1")),
            Some("coder"),
        );
        store.create_workspace_conversation(&third).unwrap();
        assert_eq!(bound("h1").as_deref(), Some("coder"));

        // 对话删掉，绑定留着：历史页「继续」靠的就是它。
        store.delete_workspace_conversation("c3").unwrap();
        assert_eq!(bound("h1").as_deref(), Some("coder"));

        // 按 agent + profile + 存档 id 分开记。
        let mut fourth = with_definition(
            acp_conversation("c4", Some("acp-4"), Some("h1")),
            Some("quant"),
        );
        fourth.acp.as_mut().unwrap().profile_id = Some("work".to_string());
        store.create_workspace_conversation(&fourth).unwrap();
        assert_eq!(bound("h1").as_deref(), Some("coder"));
        assert_eq!(
            store.history_agent_bindings("claude", "work").unwrap(),
            std::collections::BTreeMap::from([("h1".to_string(), "quant".to_string())])
        );
    }

    /// v36 的库升上来时，对话上已有的「存档属于哪个智能体」补进绑定表，以对话上的为准；
    /// 对话上没有的旧绑定原样留着。
    #[test]
    fn migrates_v36_binding_history_agents() {
        let dir = temp_dir("migrate-v36-history-agent");
        let path = dir.join(DATABASE_FILE_NAME);
        let fresh = dir.join("fresh.sqlite3");
        drop(Store::open_or_create(&fresh).unwrap());
        let store = Store::open_or_create(&path).unwrap();
        store
            .create_workspace_conversation(&with_definition(
                acp_conversation("c1", Some("acp-1"), Some("h1")),
                Some("writer"),
            ))
            .unwrap();
        store
            .create_workspace_conversation(&acp_conversation("c2", Some("acp-2"), Some("h2")))
            .unwrap();
        drop(store);
        let connection = rusqlite::Connection::open(&path).unwrap();
        connection
            .execute_batch(
                "DELETE FROM history_agent_binding;
                 INSERT INTO history_agent_binding(agent, profile_id, resume_id, agent_definition_id)
                 VALUES ('claude', '', 'h1', 'stale'), ('claude', '', 'gone', 'kept');",
            )
            .unwrap();
        connection.pragma_update(None, "user_version", 36).unwrap();
        drop(connection);

        let store = Store::open_or_create(&path).unwrap();
        assert_eq!(Store::schema_version(&path), Some(STORE_SCHEMA_VERSION));
        assert_eq!(
            store.history_agent_bindings("claude", "").unwrap(),
            std::collections::BTreeMap::from([
                ("gone".to_string(), "kept".to_string()),
                ("h1".to_string(), "writer".to_string()),
            ])
        );
        drop(store);
        assert_eq!(normalized_schema(&path), normalized_schema(&fresh));
    }

    /// 名字只存一处：还认不出 provider 身份时写在对话上；守护确认身份时搬进那段 provider
    /// 对话的名字（`history_title`），对话上的清掉；之后改名写那边，读目录时合起来。真改了才
    /// 推进版本。
    #[test]
    fn a_conversation_name_lives_in_one_place() {
        let dir = temp_dir("directory-rename");
        let store = Store::open_or_create(dir.join(DATABASE_FILE_NAME)).unwrap();
        store
            .create_workspace_conversation(&acp_conversation("c1", Some("acp-1"), None))
            .unwrap();
        let revision = |store: &Store| store.workspace_catalog_revision().unwrap();
        let title_of = |store: &Store| {
            store.workspace_directory().unwrap().1.sessions[0]
                .custom_title
                .clone()
        };
        let history_titles = |store: &Store| store.all_history_titles().unwrap().len();

        let before = revision(&store);
        assert!(
            store
                .rename_workspace_acp_conversation("acp-1", Some("草稿"))
                .unwrap()
                .changed
        );
        assert_eq!(title_of(&store).as_deref(), Some("草稿"));
        assert_eq!(history_titles(&store), 0, "没有身份时名字只在对话上");
        assert!(
            !store
                .rename_workspace_acp_conversation("acp-1", Some("草稿"))
                .unwrap()
                .changed
        );
        assert_eq!(revision(&store), before + 1);

        store.remember_history_session_id("acp-1", "h1").unwrap();
        assert_eq!(
            title_of(&store).as_deref(),
            Some("草稿"),
            "身份确认后名字照样在"
        );
        assert_eq!(history_titles(&store), 1, "搬进了 provider 对话的名字");
        let connection = rusqlite::Connection::open(dir.join(DATABASE_FILE_NAME)).unwrap();
        let group_title: Option<String> = connection
            .query_row(
                "SELECT custom_title FROM session_group WHERE id = 'c1'",
                [],
                |row| row.get(0),
            )
            .unwrap();
        assert_eq!(group_title, None, "对话上的那份清掉了");

        // 历史页改名（只知道 provider 身份）也改到了侧栏这段对话。
        assert!(
            store
                .set_workspace_history_title("claude", None, "h1", Some("登录修复"))
                .unwrap()
                .changed
        );
        assert_eq!(title_of(&store).as_deref(), Some("登录修复"));

        // 客户端带着旧名字、旧 agent 标题改对话，不算数。
        let mut stale = acp_conversation("c1", Some("acp-1"), Some("h1"));
        stale.custom_title = Some("客户端的旧名字".into());
        stale.acp.as_mut().unwrap().session_title = Some("客户端的旧标题".into());
        store.update_workspace_conversation(&stale).unwrap();
        assert_eq!(title_of(&store).as_deref(), Some("登录修复"));
        assert!(
            store
                .set_workspace_acp_session_title("acp-1", Some("agent 报的"))
                .unwrap()
                .changed
        );
        let acp = store.workspace_directory().unwrap().1.sessions[0]
            .acp
            .clone()
            .unwrap();
        assert_eq!(acp.session_title.as_deref(), Some("agent 报的"));

        // 清掉名字。
        assert!(
            store
                .rename_workspace_conversation("c1", None)
                .unwrap()
                .changed
        );
        assert_eq!(title_of(&store), None);
        assert!(matches!(
            store.rename_workspace_conversation("missing", Some("x")),
            Err(StoreError::ConversationNotFound { .. })
        ));
    }

    #[test]
    fn catalog_rows_round_trip_through_relational_tables() {
        let dir = temp_dir("catalog-snapshots");
        let path = dir.join(DATABASE_FILE_NAME);
        let store = Store::open_or_create(&path).unwrap();
        let definition = |id: &str, name: &str| AgentDefinitionRecord {
            id: id.into(),
            name: name.into(),
            description: String::new(),
            engine_kind_id: "pi".into(),
            prompt: "先核对成交".into(),
            plugins_json: b"[]".to_vec(),
            mcp_servers_json: b"[]".to_vec(),
            context_folders_json: b"[]".to_vec(),
            context_links_json: b"[]".to_vec(),
            model_provider: String::new(),
            model_id: String::new(),
            memory_enabled: true,
        };
        let env = |engine: &str, name: &str, value: &str| AgentAcpEnvRecord {
            engine_kind_id: engine.into(),
            name: name.into(),
            value: value.into(),
        };
        let memory = |engine: &str, config: &str, value: &str| AgentAcpConfigMemoryRecord {
            engine_kind_id: engine.into(),
            config_id: config.into(),
            value_id: value.into(),
        };
        let profile = |id: &str, label: &str, env: &[(&str, &str)]| AgentProfileRecord {
            id: id.into(),
            kind_id: "claude".into(),
            label: label.into(),
            command: String::new(),
            workspace_dir: format!("/tmp/{id}"),
            env: env
                .iter()
                .map(|(name, value)| AgentProfileEnvRecord {
                    name: (*name).into(),
                    value: (*value).into(),
                })
                .collect(),
        };

        let fresh = store.agent_config().unwrap();
        assert!(fresh.agent_hooks_enabled, "没有行就是默认开");
        assert!(fresh.env.is_empty() && fresh.profiles.is_empty());

        store
            .apply_agent_prefs_change(&AgentPrefsChange {
                put_env: vec![
                    env("claude", "ANTHROPIC_API_KEY", "sk-test"),
                    env("codex", "T", "1"),
                ],
                put_config_memory: vec![
                    memory("claude", "model", "sonnet"),
                    memory("claude", "effort", "high"),
                ],
                put_profiles: vec![
                    profile("p1", "量化", &[("A", "1"), ("B", "2")]),
                    profile("p2", "写作", &[]),
                ],
                ..Default::default()
            })
            .unwrap();
        store
            .insert_agent_definition(&definition("agent-1", "交易助手"))
            .unwrap();

        // 只列改了的行：别的行原样，改值的留在原位，新加的排到后面。
        store
            .apply_agent_prefs_change(&AgentPrefsChange {
                hooks_enabled: Some(false),
                put_env: vec![env("claude", "ANTHROPIC_API_KEY", "sk-new")],
                delete_env: vec![("codex".into(), "T".into())],
                put_config_memory: vec![
                    memory("claude", "model", "opus"),
                    memory("claude", "mode", "plan"),
                ],
                delete_config_memory: vec![("claude".into(), "effort".into())],
                put_profiles: vec![
                    profile("p1", "量化改名", &[("A", "9")]),
                    profile("p3", "新加", &[]),
                ],
                delete_profiles: vec!["p2".into()],
            })
            .unwrap();
        let config = store.agent_config().unwrap();
        assert!(!config.agent_hooks_enabled);
        assert_eq!(
            config.env,
            vec![env("claude", "ANTHROPIC_API_KEY", "sk-new")]
        );
        assert_eq!(
            config.config_memory,
            vec![
                memory("claude", "model", "opus"),
                memory("claude", "mode", "plan")
            ]
        );
        assert_eq!(
            config.profiles,
            vec![
                profile("p1", "量化改名", &[("A", "9")]),
                profile("p3", "新加", &[])
            ]
        );
        assert_eq!(
            config.agents,
            vec![definition("agent-1", "交易助手")],
            "偏好不碰定义"
        );

        store
            .insert_agent_definition(&definition("agent-2", "写作"))
            .unwrap();
        let renamed = store
            .modify_agent_definition::<StoreError>("agent-2", |record| {
                record.name = "改名".into();
                Ok(())
            })
            .unwrap()
            .unwrap();
        assert_eq!(renamed.name, "改名");
        assert!(
            store
                .modify_agent_definition::<StoreError>("missing", |_| Ok(()))
                .unwrap()
                .is_none()
        );
        assert!(store.delete_agent_definition("agent-2").unwrap());
        assert!(!store.delete_agent_definition("agent-2").unwrap());
        let after_delete = store.agent_config().unwrap();
        assert_eq!(after_delete.agents.len(), 1);
        assert_eq!(after_delete.agents[0].id, "agent-1");

        let session = |id: &str, title: &str| PublishedSessionRecord {
            id: id.into(),
            cwd: Some("/work".into()),
            launch: Some("claude".into()),
            provider: Some("claude".into()),
            conversation_id: Some("conv-1".into()),
            title: Some(title.into()),
            phase: "awaiting_approval".into(),
            phase_since: 100,
            updated_at: 200,
            structured_events: true,
            turn_events: true,
            agent_event_version: Some(1),
            tokens_used: Some(42),
            branch: Some("feat/store".into()),
            dirty_files_json: b"[\"a.rs\"]".to_vec(),
            cli_exited: false,
        };
        store
            .write_published_sessions(&[session("s1", "崩溃前"), session("s2", "另一个")], &[])
            .unwrap();
        // 只写改了的、删没了的，别的行不动。
        store
            .write_published_sessions(&[session("s1", "改了")], &["s2".to_string()])
            .unwrap();
        assert_eq!(
            store.published_sessions().unwrap(),
            vec![session("s1", "改了")]
        );

        let connection = rusqlite::Connection::open(&path).unwrap();
        for (table, expected) in [
            ("agent_host_pref", 1i64),
            ("agent_acp_env", 1),
            ("agent_acp_config_memory", 2),
            ("agent_definition", 1),
            ("agent_profile", 2),
            ("agent_profile_env", 1),
            ("published_session", 1),
        ] {
            let count: i64 = connection
                .query_row(&format!("SELECT COUNT(*) FROM {table}"), [], |row| {
                    row.get(0)
                })
                .unwrap();
            assert_eq!(count, expected, "{table}");
        }
    }

    /// v9 的库建出 v10 起的目录表，一路迁到当前版本；已有的关系表数据原样保留。
    /// v9 之前放在 `kv` 文档里的目录不再导入（同 v7 的说明）。
    #[test]
    fn migrates_v9_schema_to_current_keeping_relational_rows() {
        let dir = temp_dir("migrate-v9");
        let path = dir.join(DATABASE_FILE_NAME);
        let connection = rusqlite::Connection::open(&path).unwrap();
        connection.execute_batch(&v9_schema()).unwrap();
        connection
            .execute_batch(
                "INSERT INTO automation(
                   id, name, enabled, workspace_dir, position, trigger_json, action_json, sinks_json
                 ) VALUES ('auto-1', 'Morning', 1, NULL, 0, X'7B7D', X'7B7D', X'5B5D');
                 INSERT INTO automation_meta(key, value) VALUES ('revision', '3');
                 INSERT INTO history_title(agent, profile_id, resume_id, custom_title, updated_at_ms)
                 VALUES ('codex', '', 'r1', 'keep', 1);",
            )
            .unwrap();
        connection.pragma_update(None, "user_version", 9).unwrap();
        drop(connection);

        let store = Store::open_or_create(&path).unwrap();
        let automations = store.automation_rows().unwrap();
        assert_eq!(automations.revision, 3);
        assert_eq!(automations.automations[0].name, "Morning");
        assert_eq!(kept_history_title(&store), "keep");
        let agent_config = store.agent_config().unwrap();
        assert!(agent_config.agents.is_empty() && agent_config.profiles.is_empty());
        drop(store);
        assert_eq!(Store::schema_version(&path), Some(STORE_SCHEMA_VERSION));
    }

    #[test]
    fn migrates_v10_agent_engine_columns_without_losing_data() {
        let dir = temp_dir("migrate-v10-engine-kind");
        let path = dir.join(DATABASE_FILE_NAME);
        let connection = rusqlite::Connection::open(&path).unwrap();
        connection.execute_batch(&v10_schema()).unwrap();
        connection
            .execute(
                "INSERT INTO agent_acp_env(agent_id, name, value) VALUES ('pi', 'TOKEN', 'secret')",
                [],
            )
            .unwrap();
        connection
            .execute(
                "INSERT INTO agent_acp_config_memory(agent_id, config_id, value_id, position)
                 VALUES ('pi', 'mode', 'default', 0)",
                [],
            )
            .unwrap();
        connection
            .execute(
                "INSERT INTO agent_definition(
                   id, name, description, agent_id, prompt, plugins_json,
                   context_folders_json, context_links_json, position
                 ) VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9)",
                rusqlite::params![
                    "agent-1",
                    "助手",
                    "",
                    "pi",
                    "hello",
                    b"[]".as_slice(),
                    b"[]".as_slice(),
                    b"[]".as_slice(),
                    0,
                ],
            )
            .unwrap();
        connection
            .execute(
                "INSERT INTO project(root, position, collapsed) VALUES ('/repo', 0, 0)",
                [],
            )
            .unwrap();
        connection.pragma_update(None, "user_version", 10).unwrap();
        drop(connection);

        let store = Store::open_or_create(&path).unwrap();
        let (_, workspace) = store.workspace_directory().unwrap();
        assert_eq!(workspace.projects, ["/repo"], "v10→v11 不得丢掉已有项目");
        let agent_config = store.agent_config().unwrap();
        assert_eq!(agent_config.env[0].engine_kind_id, "pi");
        assert_eq!(agent_config.config_memory[0].engine_kind_id, "pi");
        assert_eq!(agent_config.agents[0].engine_kind_id, "pi");
        assert_eq!(agent_config.agents[0].model_provider, "");
        assert_eq!(agent_config.agents[0].model_id, "");
        drop(store);

        let connection = rusqlite::Connection::open(&path).unwrap();
        for table in [
            "agent_acp_env",
            "agent_acp_config_memory",
            "agent_definition",
        ] {
            let columns = imp::table_columns(&connection, table).unwrap();
            assert!(columns.iter().any(|column| column == "engine_kind_id"));
            assert!(!columns.iter().any(|column| column == "agent_id"));
        }
        let agent_columns = imp::table_columns(&connection, "agent_definition").unwrap();
        assert!(
            agent_columns
                .iter()
                .any(|column| column == "model_provider")
        );
        assert!(agent_columns.iter().any(|column| column == "model_id"));
        assert_eq!(
            connection
                .query_row("PRAGMA user_version", [], |row| row.get::<_, u32>(0))
                .unwrap(),
            STORE_SCHEMA_VERSION
        );
    }

    fn terminal_conversation(id: &str, terminal: &str, cwd: &str) -> WorkspaceSessionRecord {
        WorkspaceSessionRecord {
            id: id.to_string(),
            custom_title: None,
            last_updated_at: 1,
            archived_at: None,
            workset_id: None,
            closed_workset_root: None,
            terminals: vec![WorkspaceTerminalRecord {
                id: Some(terminal.to_string()),
                cwd: Some(cwd.to_string()),
                custom_title: None,
                launch_label: None,
                launch_cmd: None,
            }],
            acp: None,
        }
    }

    fn acp_conversation(
        id: &str,
        sid: Option<&str>,
        history: Option<&str>,
    ) -> WorkspaceSessionRecord {
        WorkspaceSessionRecord {
            id: id.to_string(),
            custom_title: None,
            last_updated_at: 1,
            archived_at: None,
            workset_id: None,
            closed_workset_root: None,
            terminals: Vec::new(),
            acp: Some(WorkspaceAcpRecord {
                cwd: Some("/repo".to_string()),
                sid: sid.map(str::to_string),
                agent: "claude".to_string(),
                history_session_id: history.map(str::to_string),
                launch_command: "claude".to_string(),
                ..WorkspaceAcpRecord::default()
            }),
        }
    }

    /// 名字不随新建、更新写进来：照这段对话里的名字和 agent 标题，走改名命令和守护那条
    /// 写一遍。
    fn apply_names(store: &Store, conversation: &WorkspaceSessionRecord) {
        store
            .rename_workspace_conversation(&conversation.id, conversation.custom_title.as_deref())
            .unwrap();
        for terminal in &conversation.terminals {
            if let Some(id) = &terminal.id {
                store
                    .rename_workspace_terminal(id, terminal.custom_title.as_deref())
                    .unwrap();
            }
        }
        if let Some(acp) = &conversation.acp
            && let Some(sid) = &acp.sid
        {
            store
                .set_workspace_acp_session_title(sid, acp.session_title.as_deref())
                .unwrap();
        }
    }

    fn directory_ids(store: &Store) -> Vec<String> {
        store
            .workspace_directory()
            .unwrap()
            .1
            .sessions
            .into_iter()
            .map(|session| session.id)
            .collect()
    }

    #[test]
    fn archive_survives_stale_updates_and_reopening() {
        let dir = temp_dir("directory-archive");
        let path = dir.join(DATABASE_FILE_NAME);
        let store = Store::open_or_create(&path).unwrap();
        let stale = terminal_conversation("c1", "t1", "/repo");
        store.create_workspace_conversation(&stale).unwrap();

        store
            .set_workspace_conversation_archived("c1", Some(30))
            .unwrap();
        assert!(
            !store
                .set_workspace_conversation_archived("c1", Some(40))
                .unwrap()
                .changed
        );
        store.update_workspace_conversation(&stale).unwrap();
        drop(store);

        let store = Store::open(&path).unwrap();
        let archived = &store.workspace_directory().unwrap().1.sessions[0];
        assert_eq!(archived.archived_at, Some(30));
        assert_eq!(archived.terminals, stale.terminals);
        store
            .set_workspace_conversation_archived("c1", None)
            .unwrap();
        let restored = &store.workspace_directory().unwrap().1.sessions[0];
        assert_eq!(restored.archived_at, None);
        assert_eq!(restored.id, "c1");
    }

    #[test]
    fn v33_conversations_gain_an_empty_archive_column() {
        let dir = temp_dir("directory-v33-archive");
        let path = dir.join(DATABASE_FILE_NAME);
        let store = Store::open_or_create(&path).unwrap();
        store
            .create_workspace_conversation(&terminal_conversation("c1", "t1", "/repo"))
            .unwrap();
        drop(store);
        let connection = rusqlite::Connection::open(&path).unwrap();
        connection
            .execute_batch(&format!(
                "{V37_WITHOUT_WORKSETS}
             ALTER TABLE session_group DROP COLUMN archived_at;
             PRAGMA user_version = 33;"
            ))
            .unwrap();
        drop(connection);
        let store = Store::open(&path).unwrap();
        let record = &store.workspace_directory().unwrap().1.sessions[0];
        assert_eq!(record.archived_at, None);
        assert_eq!(record.id, "c1");
    }

    /// 新建排在最后；同 id 重发（回执丢了）不改动、不推进版本。
    #[test]
    fn creating_a_conversation_appends_and_a_resend_is_a_no_op() {
        let dir = temp_dir("directory-create");
        let store = Store::open_or_create(dir.join(DATABASE_FILE_NAME)).unwrap();

        let first = store
            .create_workspace_conversation(&terminal_conversation("c1", "term-1", "/repo"))
            .unwrap();
        let second = store
            .create_workspace_conversation(&terminal_conversation("c2", "term-2", "/repo"))
            .unwrap();
        assert_eq!(
            (first, second),
            (
                WorkspaceDirectoryCommit {
                    revision: 1,
                    changed: true
                },
                WorkspaceDirectoryCommit {
                    revision: 2,
                    changed: true
                }
            )
        );
        assert_eq!(
            store
                .create_workspace_conversation(&terminal_conversation("c1", "term-1", "/repo"))
                .unwrap(),
            WorkspaceDirectoryCommit {
                revision: 2,
                changed: false
            }
        );
        assert_eq!(directory_ids(&store), ["c1", "c2"]);
    }

    /// 别的客户端已经关掉的对话，晚到的修改不能把它写回来。
    #[test]
    fn updating_a_deleted_conversation_does_not_resurrect_it() {
        let dir = temp_dir("directory-update-deleted");
        let store = Store::open_or_create(dir.join(DATABASE_FILE_NAME)).unwrap();
        let conversation = terminal_conversation("c1", "term-1", "/repo");
        store.create_workspace_conversation(&conversation).unwrap();

        let (commit, removed) = store.delete_workspace_conversation("c1").unwrap();
        assert!(commit.changed);
        let removed = removed.expect("删掉的对话要交回来");
        assert_eq!(removed, stamped(conversation.clone(), &removed));
        assert!(matches!(
            store.update_workspace_conversation(&conversation),
            Err(StoreError::ConversationNotFound { id }) if id == "c1"
        ));
        assert!(directory_ids(&store).is_empty());
        let (again, removed) = store.delete_workspace_conversation("c1").unwrap();
        assert_eq!((again.changed, removed), (false, None));
    }

    /// 内容没变的修改不推进版本；变了的推进，位置不动。
    #[test]
    fn updating_keeps_the_position_and_only_bumps_on_change() {
        let dir = temp_dir("directory-update");
        let store = Store::open_or_create(dir.join(DATABASE_FILE_NAME)).unwrap();
        store
            .create_workspace_conversation(&terminal_conversation("c1", "term-1", "/repo"))
            .unwrap();
        store
            .create_workspace_conversation(&terminal_conversation("c2", "term-2", "/repo"))
            .unwrap();

        let same = store
            .update_workspace_conversation(&terminal_conversation("c1", "term-1", "/repo"))
            .unwrap();
        assert_eq!(
            same,
            WorkspaceDirectoryCommit {
                revision: 2,
                changed: false
            }
        );

        let mut renamed = terminal_conversation("c1", "term-1", "/repo");
        renamed.custom_title = Some("新名字".to_string());
        renamed.terminals.push(WorkspaceTerminalRecord {
            id: Some("term-3".to_string()),
            cwd: Some("/repo".to_string()),
            custom_title: None,
            launch_label: None,
            launch_cmd: None,
        });
        let changed = store.update_workspace_conversation(&renamed).unwrap();
        assert_eq!(
            changed,
            WorkspaceDirectoryCommit {
                revision: 3,
                changed: true
            }
        );
        let (_, snapshot) = store.workspace_directory().unwrap();
        // 终端改到了；名字不随更新改，只经改名命令写。
        assert_eq!(
            snapshot.sessions[0],
            stamped(
                WorkspaceSessionRecord {
                    custom_title: None,
                    ..renamed
                },
                &snapshot.sessions[0],
            )
        );
        assert_eq!(directory_ids(&store), ["c1", "c2"]);
    }

    /// 守护确认过的恢复身份，客户端的修改带着旧值也改不掉。
    #[test]
    fn updating_keeps_the_history_id_the_daemon_confirmed() {
        let dir = temp_dir("directory-history");
        let store = Store::open_or_create(dir.join(DATABASE_FILE_NAME)).unwrap();
        store
            .create_workspace_conversation(&acp_conversation("c1", Some("acp-1"), Some("old")))
            .unwrap();
        assert!(
            store
                .remember_history_session_id("acp-1", "confirmed")
                .unwrap()
                .unwrap()
                .changed
        );

        let commit = store
            .update_workspace_conversation(&acp_conversation("c1", Some("acp-1"), Some("old")))
            .unwrap();
        assert!(!commit.changed);
        assert_eq!(
            store.history_session_id("acp-1").unwrap().as_deref(),
            Some("confirmed")
        );
    }

    /// 单条写入不改会话 id：撞上别的对话、ACP 不带 sid 都拒绝，什么都不写。
    #[test]
    fn conversation_session_ids_must_be_unique_and_explicit() {
        let dir = temp_dir("directory-session-ids");
        let store = Store::open_or_create(dir.join(DATABASE_FILE_NAME)).unwrap();
        store
            .create_workspace_conversation(&terminal_conversation("c1", "term-1", "/repo"))
            .unwrap();

        assert!(matches!(
            store.create_workspace_conversation(&terminal_conversation("c2", "term-1", "/repo")),
            Err(StoreError::DuplicateSessionId { id }) if id == "term-1"
        ));
        assert!(matches!(
            store.create_workspace_conversation(&acp_conversation("c3", None, Some("h"))),
            Err(StoreError::AcpConversationMissingSid { id }) if id == "c3"
        ));
        assert_eq!(directory_ids(&store), ["c1"]);
        assert_eq!(store.workspace_directory().unwrap().0.revision, 1);
    }

    /// 开关项目是单条改动：开过的再开不推进版本；关掉项目，项目下的对话还在。
    #[test]
    fn projects_open_and_close_without_touching_conversations() {
        let dir = temp_dir("directory-projects");
        let store = Store::open_or_create(dir.join(DATABASE_FILE_NAME)).unwrap();
        assert!(store.open_workspace_project("/repo").unwrap().changed);
        assert!(!store.open_workspace_project("/repo").unwrap().changed);
        assert!(store.open_workspace_project("/other").unwrap().changed);
        store
            .create_workspace_conversation(&terminal_conversation("c1", "term-1", "/repo/sub"))
            .unwrap();

        assert!(store.close_workspace_project("/repo").unwrap().changed);
        assert!(!store.close_workspace_project("/repo").unwrap().changed);
        let (version, snapshot) = store.workspace_directory().unwrap();
        assert_eq!(version.revision, 4);
        assert_eq!(snapshot.projects, ["/other"]);
        assert_eq!(directory_ids(&store), ["c1"]);
        assert!(matches!(
            store.open_workspace_project("  "),
            Err(StoreError::EmptyProjectRoot)
        ));
    }

    #[test]
    fn workset_metadata_round_trips_and_sessions_keep_their_binding() {
        let dir = temp_dir("workset-directory");
        let store = Store::open_or_create(dir.join(DATABASE_FILE_NAME)).unwrap();
        let project = std::fs::canonicalize(&*dir).unwrap().join("project");
        let task_root = project.join("worktrees/issue-1");
        let repository = WorkspaceProjectRepositoryRecord {
            project_root: project.to_str().unwrap().into(),
            name: "api".into(),
            root: project.join("repos/api").to_str().unwrap().into(),
            position: 0,
            managed_link: Some(project.join("repos/linked-api").to_str().unwrap().into()),
        };
        assert!(
            store
                .set_workspace_project_repositories(
                    project.to_str().unwrap(),
                    &[repository.clone()],
                )
                .unwrap()
                .changed
        );
        let workset = WorkspaceWorksetRecord {
            id: "workset-1".into(),
            project_root: project.to_str().unwrap().into(),
            task: "issue-1".into(),
            branch: "feat/issue-1".into(),
            position: 0,
            repositories: vec![WorkspaceWorksetRepositoryRecord {
                name: "api".into(),
                root: repository.root.clone(),
                worktree: task_root.join("api").to_str().unwrap().into(),
                base_ref: "refs/remotes/origin/main".into(),
                branch_created: true,
                position: 0,
            }],
        };
        assert!(store.create_workspace_workset(&workset).unwrap().changed);
        assert_eq!(
            store.workspace_directory().unwrap().1.worksets,
            [workset.clone()],
            "task metadata remains visible without an open project or conversation"
        );
        let mut conversation =
            terminal_conversation("conversation-1", "terminal-1", task_root.to_str().unwrap());
        conversation.workset_id = Some(workset.id.clone());
        store.create_workspace_conversation(&conversation).unwrap();
        let (_, directory) = store.workspace_directory().unwrap();
        assert_eq!(directory.repositories, [repository]);
        assert_eq!(directory.worksets, [workset.clone()]);
        assert_eq!(
            directory.sessions[0].workset_id.as_deref(),
            Some("workset-1")
        );

        for outside in [
            project.join("worktrees/issue-10"),
            task_root.join("../other"),
            PathBuf::from("worktrees/issue-1"),
        ] {
            let mut invalid = conversation.clone();
            invalid.terminals[0].cwd = Some(outside.to_str().unwrap().into());
            assert!(matches!(
                store.update_workspace_conversation(&invalid),
                Err(StoreError::WorksetCwdOutside { .. })
            ));
        }

        conversation.workset_id = None;
        store.update_workspace_conversation(&conversation).unwrap();
        assert_eq!(
            store.workspace_directory().unwrap().1.sessions[0]
                .workset_id
                .as_deref(),
            Some("workset-1")
        );
        assert!(matches!(
            store.delete_workspace_workset("workset-1"),
            Err(StoreError::WorkspaceWorksetInUse { .. })
        ));

        store
            .delete_workspace_conversation("conversation-1")
            .unwrap();
        assert!(store.delete_workspace_workset("workset-1").unwrap().changed);
        drop(store);
    }

    #[test]
    fn conversations_created_inside_a_task_root_bind_to_its_workset() {
        let dir = temp_dir("workset-bind-by-cwd");
        let store = Store::open_or_create(dir.join(DATABASE_FILE_NAME)).unwrap();
        let project = std::fs::canonicalize(&*dir).unwrap().join("project");
        let task_root = project.join("worktrees/issue-1");
        let path = |path: &std::path::Path| path.to_str().unwrap().to_string();
        let workset = WorkspaceWorksetRecord {
            id: "workset-1".into(),
            project_root: path(&project),
            task: "issue-1".into(),
            branch: "feat/issue-1".into(),
            position: 0,
            repositories: vec![WorkspaceWorksetRepositoryRecord {
                name: "api".into(),
                root: path(&project.join("repos/api")),
                worktree: path(&task_root.join("api")),
                base_ref: "refs/remotes/origin/main".into(),
                branch_created: true,
                position: 0,
            }],
        };
        store.create_workspace_workset(&workset).unwrap();
        let binding = |id: &str| {
            store
                .workspace_directory()
                .unwrap()
                .1
                .sessions
                .into_iter()
                .find(|session| session.id == id)
                .unwrap()
                .workset_id
        };

        let mut acp = acp_conversation("acp-in-task", Some("sid-1"), None);
        acp.acp.as_mut().unwrap().cwd = Some(path(&task_root.join("api/src")));
        store.create_workspace_conversation(&acp).unwrap();
        assert_eq!(binding("acp-in-task").as_deref(), Some("workset-1"));

        store
            .create_workspace_conversation(&terminal_conversation(
                "terminal-in-task",
                "terminal-1",
                &path(&task_root),
            ))
            .unwrap();
        assert_eq!(binding("terminal-in-task").as_deref(), Some("workset-1"));

        for (id, cwd) in [
            ("at-project-root", project.clone()),
            ("sibling-task", project.join("worktrees/issue-10")),
            ("escapes-task", task_root.join("../other")),
        ] {
            store
                .create_workspace_conversation(&terminal_conversation(
                    id,
                    &format!("terminal-{id}"),
                    &path(&cwd),
                ))
                .unwrap();
            assert_eq!(binding(id), None, "{id}");
        }

        assert!(matches!(
            store.delete_workspace_workset("workset-1"),
            Err(StoreError::WorkspaceWorksetInUse { .. })
        ));
        drop(store);
    }

    #[test]
    fn repository_initialization_survives_removal_and_reopening() {
        let dir = temp_dir("repository-initialization");
        let path = dir.join(DATABASE_FILE_NAME);
        let store = Store::open_or_create(&path).unwrap();
        assert!(!store.project_repositories_initialized("/project").unwrap());
        assert!(
            store
                .set_workspace_project_repositories("/project", &[])
                .unwrap()
                .changed
        );
        assert!(
            !store
                .set_workspace_project_repositories("/project", &[])
                .unwrap()
                .changed
        );
        drop(store);
        let store = Store::open(&path).unwrap();
        assert!(store.project_repositories_initialized("/project").unwrap());
        drop(store);
    }

    #[test]
    fn migrates_v36_without_workset_tables() {
        let dir = temp_dir("migrate-v36-worksets");
        let path = dir.join(DATABASE_FILE_NAME);
        drop(Store::open_or_create(&path).unwrap());
        let connection = rusqlite::Connection::open(&path).unwrap();
        connection
            .execute_batch(&format!("{V37_WITHOUT_WORKSETS} PRAGMA user_version = 36;"))
            .unwrap();
        drop(connection);
        let store = Store::open(&path).unwrap();
        assert!(!store.project_repositories_initialized("/project").unwrap());
        assert!(store.workspace_directory().unwrap().1.worksets.is_empty());
        drop(store);
    }

    #[test]
    fn migrates_v37_without_workset_tables() {
        let dir = temp_dir("migrate-v37-worksets");
        let path = dir.join(DATABASE_FILE_NAME);
        drop(Store::open_or_create(&path).unwrap());
        let connection = rusqlite::Connection::open(&path).unwrap();
        connection
            .execute_batch(&format!("{V37_WITHOUT_WORKSETS} PRAGMA user_version = 37;"))
            .unwrap();
        drop(connection);
        let store = Store::open(&path).unwrap();
        assert!(store.workspace_directory().unwrap().1.worksets.is_empty());
        assert_eq!(Store::schema_version(&path), Some(STORE_SCHEMA_VERSION));
    }

    /// v38 的库：会话组和 ACP 明细上的四列删掉（置顶、旧版投递标记、绑定镜像、重拼启动命令
    /// 的开关），对话本身和别的字段原样留着。四列夹在表中间，照 v38 的建表语句
    /// 原样造，删完要和新建的库一个形状；升级前留一份 `.bak-v38`。
    #[test]
    fn migrates_v38_dropping_conversation_columns() {
        let dir = temp_dir("migrate-v38-conversation-columns");
        let path = dir.join(DATABASE_FILE_NAME);
        let session_group = (
            "  archived_at INTEGER,\n  workset_id TEXT",
            "  archived_at INTEGER,\n  pinned_at INTEGER,\n  workset_id TEXT",
        );
        let acp_detail = (
            "  launch_command TEXT NOT NULL,\n  pending_prompt TEXT,\n  \
             agent_definition_id TEXT,\n  automation_id TEXT,\n  pending_agent_preset TEXT,",
            "  launch_command TEXT NOT NULL,\n  refresh_launch_from_settings INTEGER NOT NULL \
             DEFAULT 0\n    CHECK (refresh_launch_from_settings IN (0, 1)),\n  pending_prompt \
             TEXT,\n  pending_delivery_id TEXT,\n  agent_definition_id TEXT,\n  automation_id \
             TEXT,\n  binding_automation_run_id TEXT,\n  pending_agent_preset TEXT,",
        );
        let schema = crate::schema::CREATE_SCHEMA;
        assert_eq!(schema.matches(session_group.0).count(), 1);
        assert_eq!(schema.matches(acp_detail.0).count(), 1);
        let v38_schema = schema
            .replace(session_group.0, session_group.1)
            .replace(acp_detail.0, acp_detail.1);
        let connection = rusqlite::Connection::open(&path).unwrap();
        connection
            .execute_batch(&format!(
                "{v38_schema}
                 {}
                 INSERT INTO session_group(
                   id, position, custom_title, last_updated_at, archived_at, pinned_at
                 ) VALUES ('c1', 0, '对话', 50, 30, 40);
                 INSERT INTO session(id, group_id, kind, cwd, position)
                 VALUES ('acp-1', 'c1', 'acp', '/repo', 0);
                 INSERT INTO acp_detail(
                   session_id, agent, launch_command, refresh_launch_from_settings,
                   pending_prompt, pending_delivery_id, binding_automation_run_id
                 ) VALUES ('acp-1', 'pi', 'smelt-pi', 1, '先读一遍代码', 'delivery-1', 'run-1');
                 PRAGMA user_version = 38;",
                crate::schema::ENSURE_WORKSPACE_EPOCH
            ))
            .unwrap();
        drop(connection);

        let store = Store::open(&path).unwrap();
        let restored = &store.workspace_directory().unwrap().1.sessions[0];
        assert_eq!(restored.id, "c1");
        assert_eq!(restored.custom_title.as_deref(), Some("对话"));
        assert_eq!(restored.last_updated_at, 50);
        assert_eq!(restored.archived_at, Some(30));
        let acp = restored.acp.as_ref().unwrap();
        assert_eq!(acp.sid.as_deref(), Some("acp-1"));
        assert_eq!(acp.launch_command, "smelt-pi");
        assert_eq!(acp.pending_prompt.as_deref(), Some("先读一遍代码"));
        drop(store);

        assert_eq!(Store::schema_version(&path), Some(STORE_SCHEMA_VERSION));
        let fresh = dir.join("fresh.sqlite3");
        drop(Store::open_or_create(&fresh).unwrap());
        assert_eq!(
            normalized_schema(&path),
            normalized_schema(&fresh),
            "从 v38 升上来的库要和新建的库一个形状"
        );
        assert!(
            path.with_file_name(format!("{DATABASE_FILE_NAME}.bak-v38"))
                .exists()
        );
    }

    /// v39 的库：额度缓存的表头和账户名单两张表删掉，各家的状态行原样留着。
    #[test]
    fn migrates_v39_dropping_quota_cache_head() {
        let dir = temp_dir("migrate-v39-quota-cache");
        let path = dir.join(DATABASE_FILE_NAME);
        let connection = rusqlite::Connection::open(&path).unwrap();
        connection
            .execute_batch(&format!(
                "{}
                 {}
                 CREATE TABLE quota_cache (
                   id INTEGER PRIMARY KEY CHECK (id = 1),
                   saved_at_ms INTEGER NOT NULL,
                   schema_version INTEGER NOT NULL CHECK (schema_version >= 0)
                 );
                 CREATE TABLE quota_cache_provider (
                   provider_id TEXT PRIMARY KEY
                 ) WITHOUT ROWID;
                 INSERT INTO quota_cache(id, saved_at_ms, schema_version) VALUES (1, 10, 3);
                 INSERT INTO quota_cache_provider(provider_id) VALUES ('claude');
                 INSERT INTO quota_cache_status(provider_id, kind, checked_at_ms)
                 VALUES ('claude', 'windows', 9);
                 INSERT INTO quota_cache_window(provider_id, position, label, used_percent)
                 VALUES ('claude', 0, '5h', 37.0);
                 PRAGMA user_version = 39;",
                crate::schema::CREATE_SCHEMA,
                crate::schema::ENSURE_WORKSPACE_EPOCH
            ))
            .unwrap();
        drop(connection);

        let store = Store::open(&path).unwrap();
        assert_eq!(
            store.quota_cache().unwrap(),
            [QuotaCacheStatusRecord {
                provider_id: "claude".into(),
                checked_at_ms: 9,
                error: None,
                quota: QuotaCacheQuota::Windows(vec![QuotaCacheWindowRecord {
                    label: "5h".into(),
                    used_percent: 37.0,
                    resets_at_ms: None,
                    reset_after_seconds: None,
                    scope: None,
                }]),
            }]
        );
        drop(store);

        let fresh = dir.join("fresh.sqlite3");
        drop(Store::open_or_create(&fresh).unwrap());
        assert_eq!(
            normalized_schema(&path),
            normalized_schema(&fresh),
            "从 v39 升上来的库要和新建的库一个形状"
        );
    }

    /// v40 的库：额度窗口加上模型组名，旧行是整个账户的（NULL）。
    #[test]
    fn migrates_v40_adding_quota_window_scope() {
        let dir = temp_dir("migrate-v40-quota-scope");
        let path = dir.join(DATABASE_FILE_NAME);
        let connection = rusqlite::Connection::open(&path).unwrap();
        connection
            .execute_batch(&format!(
                "{}
                 {}
                 DROP TABLE quota_cache_window;
                 CREATE TABLE quota_cache_window (
                   provider_id TEXT NOT NULL REFERENCES quota_cache_status(provider_id) ON DELETE CASCADE,
                   position INTEGER NOT NULL CHECK (position >= 0),
                   label TEXT NOT NULL,
                   used_percent REAL NOT NULL,
                   resets_at_ms INTEGER,
                   reset_after_seconds INTEGER,
                   PRIMARY KEY (provider_id, position)
                 ) WITHOUT ROWID;
                 INSERT INTO quota_cache_status(provider_id, kind, checked_at_ms)
                 VALUES ('claude', 'windows', 9);
                 INSERT INTO quota_cache_window(provider_id, position, label, used_percent)
                 VALUES ('claude', 0, '5h', 37.0);
                 PRAGMA user_version = 40;",
                crate::schema::CREATE_SCHEMA,
                crate::schema::ENSURE_WORKSPACE_EPOCH
            ))
            .unwrap();
        drop(connection);

        let store = Store::open(&path).unwrap();
        let window = |scope: Option<&str>| QuotaCacheWindowRecord {
            label: "5h".into(),
            used_percent: 37.0,
            resets_at_ms: None,
            reset_after_seconds: None,
            scope: scope.map(str::to_string),
        };
        let status = |scope| QuotaCacheStatusRecord {
            provider_id: "claude".into(),
            checked_at_ms: 9,
            error: None,
            quota: QuotaCacheQuota::Windows(vec![window(scope)]),
        };
        assert_eq!(store.quota_cache().unwrap(), [status(None)]);
        store.put_quota_cache(&[status(Some("Opus"))]).unwrap();
        assert_eq!(store.quota_cache().unwrap(), [status(Some("Opus"))]);
        drop(store);

        let fresh = dir.join("fresh.sqlite3");
        drop(Store::open_or_create(&fresh).unwrap());
        assert_eq!(
            normalized_schema(&path),
            normalized_schema(&fresh),
            "从 v40 升上来的库要和新建的库一个形状"
        );
    }

    /// js-plugins 的 v41 库：没有对端节点表，v42 建上。
    #[test]
    fn migrates_v41_adding_peer_node() {
        let dir = temp_dir("migrate-v41-peer-node");
        let path = dir.join(DATABASE_FILE_NAME);
        let connection = rusqlite::Connection::open(&path).unwrap();
        connection
            .execute_batch(&format!(
                "{}
                 {}
                 DROP TABLE peer_node;
                 PRAGMA user_version = 41;",
                crate::schema::CREATE_SCHEMA,
                crate::schema::ENSURE_WORKSPACE_EPOCH
            ))
            .unwrap();
        drop(connection);

        let store = Store::open(&path).unwrap();
        assert!(store.list_peer_nodes().unwrap().is_empty());
        drop(store);

        let fresh = dir.join("fresh.sqlite3");
        drop(Store::open_or_create(&fresh).unwrap());
        assert_eq!(
            normalized_schema(&path),
            normalized_schema(&fresh),
            "从 v41 升上来的库要和新建的库一个形状"
        );
    }

    /// v43 的库：没有群组表，v44 建上。
    #[test]
    fn migrates_v43_adding_agent_groups() {
        let dir = temp_dir("migrate-v43-agent-groups");
        let path = dir.join(DATABASE_FILE_NAME);
        let connection = rusqlite::Connection::open(&path).unwrap();
        connection
            .execute_batch(&format!(
                "{}
                 {}
                 DROP TABLE agent_group_mention;
                 DROP TABLE agent_group_message;
                 DROP TABLE agent_group_member;
                 DROP TABLE agent_group;
                 PRAGMA user_version = 43;",
                crate::schema::CREATE_SCHEMA,
                crate::schema::ENSURE_WORKSPACE_EPOCH
            ))
            .unwrap();
        drop(connection);

        let store = Store::open(&path).unwrap();
        assert_eq!(Store::schema_version(&path), Some(STORE_SCHEMA_VERSION));
        assert!(store.agent_groups_overview().unwrap().groups.is_empty());
        drop(store);

        let fresh = dir.join("fresh.sqlite3");
        drop(Store::open_or_create(&fresh).unwrap());
        assert_eq!(
            normalized_schema(&path),
            normalized_schema(&fresh),
            "从 v43 升上来的库要和新建的库一个形状"
        );
    }

    fn group_member(
        id: &str,
        alias: &str,
        session: &str,
        coordinator: bool,
    ) -> AgentGroupMemberRecord {
        AgentGroupMemberRecord {
            id: id.into(),
            group_id: "grp".into(),
            alias: alias.into(),
            session_id: session.into(),
            owned: true,
            coordinator,
            role: String::new(),
            delivered_seq: 99,
            removed_at_ms: Some(1),
            created_at_ms: 10,
        }
    }

    fn post(
        store: &Store,
        id: &str,
        sender: Option<&str>,
        mentions: &[(&str, &str)],
    ) -> (AgentGroupMessageRecord, bool) {
        let (message, _, inserted) = store
            .append_agent_group_message(
                &NewAgentGroupMessage {
                    id: id.into(),
                    group_id: "grp".into(),
                    sender_member_id: sender.map(str::to_string),
                    content: format!("message {id}"),
                    created_at_ms: 20,
                },
                &mentions
                    .iter()
                    .map(|(member, status)| NewAgentGroupMention {
                        member_id: (*member).into(),
                        status: (*status).into(),
                        reason: None,
                    })
                    .collect::<Vec<_>>(),
            )
            .unwrap();
        (message, inserted)
    }

    fn mention_status(store: &Store, message_id: &str, member_id: &str) -> String {
        store
            .agent_group_mentions(&[message_id.to_string()])
            .unwrap()
            .into_iter()
            .find(|mention| mention.member_id == member_id)
            .unwrap()
            .status
    }

    #[test]
    fn agent_group_members_keep_aliases_sessions_and_one_coordinator() {
        let dir = temp_dir("agent-group-members");
        let store = Store::open_or_create(&dir.join(DATABASE_FILE_NAME)).unwrap();
        store
            .insert_agent_group(&AgentGroupRecord {
                id: "grp".into(),
                title: "群".into(),
                description: String::new(),
                project_root: None,
                paused: false,
                created_at_ms: 1,
                updated_at_ms: 1,
            })
            .unwrap();
        post(&store, "m0", None, &[]);

        let lead = store
            .insert_agent_group_member(&group_member("a", "lead", "acp-a", true))
            .unwrap();
        // 游标从进群时最新的一条开始，移出时间以库为准。
        assert_eq!(lead.delivered_seq, 1);
        assert_eq!(lead.removed_at_ms, None);
        assert!(matches!(
            store.insert_agent_group_member(&group_member("b", "lead", "acp-b", false)),
            Err(StoreError::AgentGroupAliasTaken { .. })
        ));
        assert!(matches!(
            store.insert_agent_group_member(&group_member("b", "coder", "acp-a", false)),
            Err(StoreError::AgentGroupSessionTaken { .. })
        ));
        store
            .insert_agent_group_member(&group_member("b", "coder", "acp-b", true))
            .unwrap();
        let members = store.agent_group_members("grp", false).unwrap();
        assert_eq!(
            members
                .iter()
                .filter(|m| m.coordinator)
                .map(|m| m.id.as_str())
                .collect::<Vec<_>>(),
            vec!["b"],
            "新协调者上任，旧的卸任"
        );
        let lead = store
            .update_agent_group_member(
                "a",
                &AgentGroupMemberPatch {
                    coordinator: Some(true),
                    role: Some("拆任务".into()),
                    ..Default::default()
                },
                30,
            )
            .unwrap();
        assert!(lead.coordinator);
        assert_eq!(lead.role, "拆任务");
        assert!(!store.agent_group_member("b").unwrap().unwrap().coordinator);
        assert!(matches!(
            store.update_agent_group_member(
                "b",
                &AgentGroupMemberPatch {
                    alias: Some("lead".into()),
                    ..Default::default()
                },
                30,
            ),
            Err(StoreError::AgentGroupAliasTaken { .. })
        ));

        // 移出：卸掉协调者，排队的 `@` 跳过；别名、会话可以给新成员用。
        post(&store, "m1", None, &[("a", "queued")]);
        post(&store, "m2", Some("b"), &[("a", "queued")]);
        let removed = store.remove_agent_group_member("a", 40).unwrap();
        assert_eq!(removed.removed_at_ms, Some(40));
        assert!(!removed.coordinator);
        assert_eq!(mention_status(&store, "m1", "a"), "skipped");
        assert_eq!(mention_status(&store, "m2", "a"), "skipped");
        store
            .insert_agent_group_member(&group_member("c", "lead", "acp-a", false))
            .unwrap();
        assert_eq!(store.agent_group_members("grp", true).unwrap().len(), 3);
        assert_eq!(store.agent_group_members("grp", false).unwrap().len(), 2);

        // 删群：消息、`@`、成员都跟着删，回删之前还在群里的成员。
        let gone = store.delete_agent_group("grp").unwrap();
        assert_eq!(
            gone.iter().map(|m| m.id.as_str()).collect::<Vec<_>>(),
            vec!["b", "c"]
        );
        assert!(store.agent_group("grp").unwrap().is_none());
        assert!(store.agent_group_message("m1").unwrap().is_none());
        assert!(store.agent_group_member("a").unwrap().is_none());
        assert!(matches!(
            store.delete_agent_group("grp"),
            Err(StoreError::AgentGroupNotFound { .. })
        ));
    }

    #[test]
    fn agent_group_messages_settle_wakes_and_count_hops() {
        let dir = temp_dir("agent-group-messages");
        let store = Store::open_or_create(&dir.join(DATABASE_FILE_NAME)).unwrap();
        store
            .insert_agent_group(&AgentGroupRecord {
                id: "grp".into(),
                title: "群".into(),
                description: String::new(),
                project_root: None,
                paused: false,
                created_at_ms: 1,
                updated_at_ms: 1,
            })
            .unwrap();
        store
            .insert_agent_group_member(&group_member("a", "lead", "acp-a", true))
            .unwrap();
        store
            .insert_agent_group_member(&group_member("b", "coder", "acp-b", false))
            .unwrap();

        let (first, inserted) = post(&store, "m1", None, &[("a", "queued")]);
        assert!(inserted);
        assert_eq!(first.seq, 1);
        // 同一个 id 再追加（智能体重试）原样交回，不另排序号。
        let (again, inserted) = post(&store, "m1", None, &[("b", "queued")]);
        assert!(!inserted);
        assert_eq!(again.seq, 1);
        assert_eq!(store.agent_group_mentions(&["m1".into()]).unwrap().len(), 1);

        post(&store, "m2", Some("a"), &[("b", "queued")]);
        post(&store, "m3", Some("b"), &[("a", "queued")]);
        post(&store, "m4", Some("a"), &[("b", "skipped")]);
        post(&store, "m5", Some("a"), &[("b", "queued")]);
        // 用户消息之后：m2、m3、m5 的 `@` 算数，跳过的不算。
        assert_eq!(store.agent_group_hops_since_user("grp").unwrap(), 3);
        post(&store, "m6", None, &[]);
        assert_eq!(store.agent_group_hops_since_user("grp").unwrap(), 0);

        let awaiting = |store: &Store| {
            store
                .agent_group_members_awaiting_wake()
                .unwrap()
                .into_iter()
                .map(|m| m.id)
                .collect::<Vec<_>>()
        };
        assert_eq!(awaiting(&store), vec!["a", "b"]);
        assert_eq!(
            store.agent_group_wake_plan("b").unwrap(),
            Some(AgentGroupWakePlan {
                after_seq: 0,
                up_to_seq: 6,
                delivered_mentions: 0,
            })
        );

        // b 收到截至 #2 的唤醒：只结算 #2，#5 还排着，游标到 2。
        assert_eq!(
            store.settle_agent_group_wake("b", 2, None, 50).unwrap(),
            vec!["m2".to_string()]
        );
        assert_eq!(mention_status(&store, "m5", "b"), "queued");
        assert_eq!(
            store
                .agent_group_member("b")
                .unwrap()
                .unwrap()
                .delivered_seq,
            2
        );
        assert_eq!(
            store.agent_group_wake_plan("b").unwrap(),
            Some(AgentGroupWakePlan {
                after_seq: 2,
                up_to_seq: 6,
                delivered_mentions: 1,
            })
        );
        // 投不进去：记失败，游标不动。
        assert_eq!(
            store
                .settle_agent_group_wake("b", 6, Some("stopped"), 60)
                .unwrap(),
            vec!["m5".to_string()]
        );
        assert_eq!(mention_status(&store, "m5", "b"), "failed");
        assert_eq!(
            store
                .agent_group_member("b")
                .unwrap()
                .unwrap()
                .delivered_seq,
            2
        );

        // a 收到截至 #6 的唤醒：m1、m3 一起结算，不再等唤醒。
        assert_eq!(
            store.settle_agent_group_wake("a", 6, None, 65).unwrap(),
            vec!["m1".to_string(), "m3".to_string()]
        );
        assert_eq!(store.agent_group_wake_plan("a").unwrap(), None);
        assert_eq!(awaiting(&store), Vec::<String>::new());
        post(&store, "m7", None, &[("a", "queued")]);

        // 暂停的群不等唤醒。
        store
            .update_agent_group(
                "grp",
                &AgentGroupPatch {
                    paused: Some(true),
                    ..Default::default()
                },
                80,
            )
            .unwrap();
        assert!(awaiting(&store).is_empty());

        let since = store.agent_group_messages_since("grp", 2, 2).unwrap();
        assert_eq!(
            since.messages.iter().map(|m| m.seq).collect::<Vec<_>>(),
            vec![6, 7]
        );
        assert_eq!(since.omitted, 3);
        let page = store.agent_group_messages("grp", Some(4), 2).unwrap();
        assert_eq!(page.iter().map(|m| m.seq).collect::<Vec<_>>(), vec![2, 3]);

        let overview = store.agent_groups_overview().unwrap();
        assert_eq!(overview.groups.len(), 1);
        assert!(overview.groups[0].paused);
        assert_eq!(overview.members.len(), 2);
        assert_eq!(
            overview.stats,
            vec![AgentGroupStats {
                group_id: "grp".into(),
                last_seq: 7,
                last_message_at_ms: Some(20),
            }]
        );
    }

    /// main 发出去的 v40 库：已经有对端节点表（行要留着），额度表头还在、窗口没有 `scope`。
    #[test]
    fn migrates_main_v40_with_peer_node() {
        let dir = temp_dir("migrate-main-v40-peer-node");
        let path = dir.join(DATABASE_FILE_NAME);
        let connection = rusqlite::Connection::open(&path).unwrap();
        connection
            .execute_batch(&format!(
                "{}
                 {}
                 CREATE TABLE quota_cache (
                   id INTEGER PRIMARY KEY CHECK (id = 1),
                   saved_at_ms INTEGER NOT NULL,
                   schema_version INTEGER NOT NULL CHECK (schema_version >= 0)
                 );
                 CREATE TABLE quota_cache_provider (
                   provider_id TEXT PRIMARY KEY
                 ) WITHOUT ROWID;
                 DROP TABLE quota_cache_window;
                 CREATE TABLE quota_cache_window (
                   provider_id TEXT NOT NULL REFERENCES quota_cache_status(provider_id) ON DELETE CASCADE,
                   position INTEGER NOT NULL CHECK (position >= 0),
                   label TEXT NOT NULL,
                   used_percent REAL NOT NULL,
                   resets_at_ms INTEGER,
                   reset_after_seconds INTEGER,
                   PRIMARY KEY (provider_id, position)
                 ) WITHOUT ROWID;
                 INSERT INTO peer_node(runtime_id, endpoint_id, name, added_at_ms)
                 VALUES ('rt-1', 'ep-1', 'cc', 5);
                 PRAGMA user_version = 40;",
                crate::schema::CREATE_SCHEMA,
                crate::schema::ENSURE_WORKSPACE_EPOCH
            ))
            .unwrap();
        drop(connection);

        let store = Store::open(&path).unwrap();
        let peers = store.list_peer_nodes().unwrap();
        assert_eq!(peers.len(), 1);
        assert_eq!(peers[0].runtime_id, "rt-1");
        drop(store);

        let fresh = dir.join("fresh.sqlite3");
        drop(Store::open_or_create(&fresh).unwrap());
        assert_eq!(
            normalized_schema(&path),
            normalized_schema(&fresh),
            "从 main 的 v40 升上来的库要和新建的库一个形状"
        );
    }

    /// v38 及更早还在、v39 删掉的四列。用当前结构的库退回 v26 及更早做夹具时补上：v26 → v27
    /// 重建会话组和 ACP 明细时要从旧表拷这几列。加在表尾，重建按列名拷，位置不影响。
    const V38_CONVERSATION_COLUMNS: &str = "
ALTER TABLE session_group ADD COLUMN pinned_at INTEGER;
ALTER TABLE acp_detail ADD COLUMN refresh_launch_from_settings INTEGER NOT NULL DEFAULT 0
  CHECK (refresh_launch_from_settings IN (0, 1));
ALTER TABLE acp_detail ADD COLUMN pending_delivery_id TEXT;
ALTER TABLE acp_detail ADD COLUMN binding_automation_run_id TEXT;
";

    /// v37 及更早还没有、v38 加上的项目仓库和工作树。用当前结构的库退回旧版本做夹具时删掉。
    const V37_WITHOUT_WORKSETS: &str = "
ALTER TABLE session_group DROP COLUMN closed_workset_root;
ALTER TABLE session_group DROP COLUMN workset_id;
DROP TABLE workset_repository;
DROP TABLE workset;
DROP TABLE project_repository;
DROP TABLE project_repository_catalog;
";

    /// v19 到 v25 的工作区目录记着写入方两列，v26 删掉。用当前结构的库退回这几个版本做
    /// 夹具时补上；加在表尾，和当年 `ALTER TABLE … ADD COLUMN` 的结果一致。
    const V25_WORKSPACE_CATALOG_WRITER: &str = "
ALTER TABLE workspace_catalog ADD COLUMN writer TEXT;
ALTER TABLE workspace_catalog ADD COLUMN writer_seq INTEGER;
";

    /// v34 及更早还在、v35 删掉的按 agent 存启动命令的表。用当前结构的库退回旧版本做夹具时补上。
    const V34_AGENT_COMMAND: &str = "
CREATE TABLE agent_acp_command (
  command_key TEXT PRIMARY KEY,
  command TEXT NOT NULL
) WITHOUT ROWID;
";

    /// v30 及更早的 workspace profile 表：没有启动命令列，也没有环境变量子表。
    /// 用当前结构的库退回旧版本做夹具时换回去。
    const V30_AGENT_PROFILE: &str = "
DROP TABLE agent_profile_env;
DROP TABLE agent_profile;
CREATE TABLE agent_profile (
  id TEXT PRIMARY KEY,
  kind_id TEXT NOT NULL,
  label TEXT NOT NULL,
  workspace_dir TEXT NOT NULL,
  position INTEGER NOT NULL CHECK (position >= 0)
);
";

    /// v28 及更早的目录表没有 epoch 列。用当前结构的库退回旧版本做夹具时先去掉。
    const V28_WORKSPACE_EPOCH: &str = "
ALTER TABLE workspace_catalog DROP COLUMN epoch;
";

    /// v27 及更早还在、v28 删掉的远程会话目录两张表。用当前结构的库退回旧版本做夹具时补上。
    const V27_REMOTE_SESSION_TABLES: &str = "
CREATE TABLE remote_acp_session (
  id TEXT PRIMARY KEY,
  cwd TEXT NOT NULL,
  title TEXT NOT NULL,
  agent_option_id TEXT NOT NULL,
  agent TEXT NOT NULL,
  launch_command TEXT NOT NULL,
  launch_env_json BLOB NOT NULL,
  resume_id TEXT,
  created_at INTEGER NOT NULL,
  lifecycle TEXT NOT NULL,
  hidden INTEGER NOT NULL CHECK (hidden IN (0, 1))
);
CREATE TABLE remote_terminal_session (
  id TEXT PRIMARY KEY,
  cwd TEXT NOT NULL,
  title TEXT NOT NULL,
  created_at INTEGER NOT NULL,
  lifecycle TEXT NOT NULL
);
";

    /// v26 及更早还在、v27 删掉的：会话组上存的所属项目，和桌面发布的侧栏菜单三张表。
    /// 用当前结构的库退回旧版本做夹具时补上（`project_root` 只能补在最后一列）。
    const V26_PROJECT_ROOT_AND_MENU: &str = "
ALTER TABLE session_group ADD COLUMN project_root TEXT REFERENCES project(root) ON DELETE SET NULL;
CREATE TABLE workspace_menu (
  id INTEGER PRIMARY KEY CHECK (id = 1),
  version INTEGER NOT NULL CHECK (version >= 0),
  revision INTEGER NOT NULL CHECK (revision >= 0),
  source_id TEXT NOT NULL,
  source_revision INTEGER NOT NULL CHECK (source_revision >= 0)
);
CREATE TABLE workspace_menu_project (
  position INTEGER PRIMARY KEY CHECK (position >= 0),
  root TEXT NOT NULL,
  title TEXT NOT NULL,
  display_order INTEGER NOT NULL CHECK (display_order >= 0)
);
CREATE TABLE workspace_menu_session (
  position INTEGER PRIMARY KEY CHECK (position >= 0),
  id TEXT NOT NULL,
  kind TEXT NOT NULL CHECK (kind IN ('terminal', 'acp')),
  title TEXT NOT NULL,
  custom_title INTEGER NOT NULL CHECK (custom_title IN (0, 1)),
  cwd TEXT,
  project_root TEXT,
  project_title TEXT,
  project_order INTEGER NOT NULL CHECK (project_order >= 0),
  session_order INTEGER NOT NULL CHECK (session_order >= 0),
  leaf_order INTEGER NOT NULL CHECK (leaf_order >= 0),
  agent TEXT
);
";

    /// v18、v19 都有、v20 删掉的 worktree 继承两张表，原样照 v18 的建表语句。
    /// 用当前结构的库退回旧版本做夹具时补上。
    const V19_WORKTREE_INHERIT_TABLES: &str = "
CREATE TABLE worktree_inherit (
  id INTEGER PRIMARY KEY CHECK (id = 1),
  enabled INTEGER NOT NULL CHECK (enabled IN (0, 1))
);
CREATE TABLE worktree_inherit_skip_pattern (
  position INTEGER PRIMARY KEY CHECK (position >= 0),
  pattern TEXT NOT NULL
);
";

    /// 库里各结构对象的建表语句，去掉空白后按名字排好，用来比较两份库的形状。
    fn normalized_schema(path: &Path) -> Vec<(String, String, String)> {
        rusqlite::Connection::open(path)
            .unwrap()
            .prepare(
                "SELECT type, name, sql FROM sqlite_schema
                 WHERE name NOT LIKE 'sqlite_%' ORDER BY type, name",
            )
            .unwrap()
            .query_map([], |row| {
                let sql: Option<String> = row.get(2)?;
                Ok((
                    row.get(0)?,
                    row.get(1)?,
                    sql.unwrap_or_default()
                        .chars()
                        .filter(|ch| !ch.is_whitespace())
                        .collect(),
                ))
            })
            .unwrap()
            .collect::<Result<Vec<_>, _>>()
            .unwrap()
    }

    /// v18 的库：工作区目录原来的版本号留着，单条改动接着往上加；worktree 继承两张表删掉。
    #[test]
    fn migrates_v18_keeping_the_workspace_catalog_revision() {
        let dir = temp_dir("migrate-v18-catalog-revision");
        let path = dir.join(DATABASE_FILE_NAME);
        drop(Store::open_or_create(&path).unwrap());
        let connection = rusqlite::Connection::open(&path).unwrap();
        connection
            .execute_batch(&format!(
                "{V28_WORKSPACE_EPOCH}
                 {V21_SESSION_TABLES}
                 {V21_LAYOUT_NODE_TABLE}
                 UPDATE workspace_catalog SET revision = 41;
                 {V19_WORKTREE_INHERIT_TABLES}
                 INSERT INTO worktree_inherit(id, enabled) VALUES (1, 1);"
            ))
            .unwrap();
        connection.pragma_update(None, "user_version", 18).unwrap();
        drop(connection);

        let store = Store::open_or_create(&path).unwrap();
        assert_eq!(store.workspace_catalog_revision().unwrap(), 41);
        assert_eq!(
            store.open_workspace_project("/a").unwrap(),
            WorkspaceDirectoryCommit {
                revision: 42,
                changed: true
            }
        );
        drop(store);
        assert_eq!(Store::schema_version(&path), Some(STORE_SCHEMA_VERSION));
        let fresh = dir.join("fresh.sqlite3");
        drop(Store::open_or_create(&fresh).unwrap());
        assert_eq!(
            normalized_schema(&path),
            normalized_schema(&fresh),
            "从 v18 升上来的库要和新建的库一个形状"
        );
    }

    /// 目录带着这份库的身份：建库就有，改动不变；同一个路径删了重建是另一份。
    #[test]
    fn the_workspace_epoch_names_this_database() {
        let dir = temp_dir("workspace-epoch");
        let path = dir.join(DATABASE_FILE_NAME);
        let store = Store::open_or_create(&path).unwrap();
        let (fresh, _) = store.workspace_directory().unwrap();
        assert_eq!(fresh.revision, 0);
        assert_eq!(fresh.epoch.len(), 32, "{:?}", fresh.epoch);

        store.open_workspace_project("/repo").unwrap();
        let (changed, _) = store.workspace_directory().unwrap();
        assert_eq!(changed.epoch, fresh.epoch, "改动不换身份");
        assert_eq!(changed.revision, 1);

        drop(store);
        std::fs::remove_file(&path).unwrap();
        let rebuilt = Store::open_or_create(&path).unwrap();
        let (reset, _) = rebuilt.workspace_directory().unwrap();
        assert_eq!(reset.revision, 0);
        assert_ne!(reset.epoch, fresh.epoch, "删了重建是另一份目录");
    }

    /// v29 的库：补上推送登记表，设备白名单原样保留，形状和新建的一样。
    #[test]
    fn migrates_v29_adding_push_registrations() {
        let dir = temp_dir("migrate-v29-push");
        let path = dir.join(DATABASE_FILE_NAME);
        let fresh = dir.join("fresh.sqlite3");
        drop(Store::open_or_create(&fresh).unwrap());
        drop(Store::open_or_create(&path).unwrap());
        let connection = rusqlite::Connection::open(&path).unwrap();
        connection
            .execute_batch(
                "DROP TABLE push_registration;
                 INSERT INTO paired_device(endpoint_id, name, paired_at_ms) VALUES ('aa', 'iPhone', 1);
                 INSERT INTO agent_host_pref(id, hooks_enabled) VALUES (1, 1);",
            )
            .unwrap();
        connection.execute_batch(V30_AGENT_PROFILE).unwrap();
        connection
            .execute(
                "INSERT INTO agent_profile(id, kind_id, label, workspace_dir, position)
                 VALUES ('old', 'claude', '量化', '/tmp/quant', 0)",
                [],
            )
            .unwrap();
        connection.pragma_update(None, "user_version", 29).unwrap();
        drop(connection);

        let store = Store::open_or_create(&path).unwrap();
        assert_eq!(Store::schema_version(&path), Some(STORE_SCHEMA_VERSION));
        assert_eq!(store.list_paired_devices().unwrap().len(), 1);
        assert!(store.list_push_registrations().unwrap().is_empty());
        let profiles = store.agent_config().unwrap().profiles;
        assert_eq!(profiles.len(), 1);
        assert_eq!(profiles[0].id, "old");
        assert_eq!(profiles[0].workspace_dir, "/tmp/quant");
        assert!(profiles[0].command.is_empty());
        assert!(profiles[0].env.is_empty());
        drop(store);
        assert_eq!(normalized_schema(&path), normalized_schema(&fresh));
    }

    /// v30 的 workspace profile 升级后保留身份、数据目录和顺序，沿用内置 Agent 的命令。
    #[test]
    fn migrates_v30_preserving_workspace_profiles() {
        let dir = temp_dir("migrate-v30-custom-agent");
        let path = dir.join(DATABASE_FILE_NAME);
        let fresh = dir.join("fresh.sqlite3");
        drop(Store::open_or_create(&fresh).unwrap());
        drop(Store::open_or_create(&path).unwrap());
        let connection = rusqlite::Connection::open(&path).unwrap();
        connection
            .execute_batch(&format!(
                "{V30_AGENT_PROFILE}
                 INSERT INTO agent_host_pref(id, hooks_enabled) VALUES (1, 1);
                 INSERT INTO agent_profile(id, kind_id, label, workspace_dir, position)
                 VALUES ('old', 'claude', '量化', '/tmp/quant', 1),
                        ('second', 'codex', '工作', '/tmp/work', 0);"
            ))
            .unwrap();
        connection.pragma_update(None, "user_version", 30).unwrap();
        drop(connection);

        let store = Store::open_or_create(&path).unwrap();
        assert_eq!(Store::schema_version(&path), Some(STORE_SCHEMA_VERSION));
        let profiles = store.agent_config().unwrap().profiles;
        assert_eq!(
            profiles,
            vec![
                AgentProfileRecord {
                    id: "second".into(),
                    kind_id: "codex".into(),
                    label: "工作".into(),
                    command: String::new(),
                    workspace_dir: "/tmp/work".into(),
                    env: vec![],
                },
                AgentProfileRecord {
                    id: "old".into(),
                    kind_id: "claude".into(),
                    label: "量化".into(),
                    command: String::new(),
                    workspace_dir: "/tmp/quant".into(),
                    env: vec![],
                },
            ],
        );
        drop(store);
        assert_eq!(normalized_schema(&path), normalized_schema(&fresh));
    }

    #[test]
    fn migrates_v31_adding_quota_provider_prefs() {
        let dir = temp_dir("migrate-v31-quota-prefs");
        let path = dir.join(DATABASE_FILE_NAME);
        let fresh = dir.join("fresh.sqlite3");
        drop(Store::open_or_create(&fresh).unwrap());
        drop(Store::open_or_create(&path).unwrap());
        let connection = rusqlite::Connection::open(&path).unwrap();
        connection
            .execute_batch("DROP TABLE quota_provider_pref;")
            .unwrap();
        connection.pragma_update(None, "user_version", 31).unwrap();
        drop(connection);

        let store = Store::open_or_create(&path).unwrap();
        assert_eq!(Store::schema_version(&path), Some(STORE_SCHEMA_VERSION));
        assert!(store.quota_provider_prefs().unwrap().is_empty());
        drop(store);
        assert_eq!(normalized_schema(&path), normalized_schema(&fresh));
    }

    /// 开关和拒绝状态各改各的：关掉开关不能抹掉拒绝记录，反过来也一样。
    #[test]
    fn quota_provider_prefs_keep_each_field_independent() {
        let dir = temp_dir("quota-provider-prefs");
        let store = Store::open_or_create(dir.join(DATABASE_FILE_NAME)).unwrap();
        assert!(store.quota_provider_prefs().unwrap().is_empty());

        store.set_quota_keychain_denied("claude", true).unwrap();
        store.set_quota_provider_enabled("claude", false).unwrap();
        store.set_quota_provider_enabled("copilot", false).unwrap();
        assert_eq!(
            store.quota_provider_prefs().unwrap(),
            vec![
                QuotaProviderPref {
                    provider_id: "claude".to_string(),
                    enabled: false,
                    keychain_denied: true,
                },
                QuotaProviderPref {
                    provider_id: "copilot".to_string(),
                    enabled: false,
                    keychain_denied: false,
                },
            ]
        );

        store.set_quota_keychain_denied("claude", false).unwrap();
        store.set_quota_provider_enabled("copilot", true).unwrap();
        let prefs = store.quota_provider_prefs().unwrap();
        assert!(!prefs[0].enabled && !prefs[0].keychain_denied);
        assert!(prefs[1].enabled && !prefs[1].keychain_denied);
    }

    /// v32 的登记来自旧版 App：迁移后不推完成，载荷按版本 1 发。
    #[test]
    fn migrates_v32_adding_push_success() {
        let dir = temp_dir("migrate-v32-push-success");
        let path = dir.join(DATABASE_FILE_NAME);
        let fresh = dir.join("fresh.sqlite3");
        drop(Store::open_or_create(&fresh).unwrap());
        drop(Store::open_or_create(&path).unwrap());
        let connection = rusqlite::Connection::open(&path).unwrap();
        connection
            .execute_batch(&format!(
                "DROP TABLE push_registration;
                 {}
                 INSERT INTO paired_device(endpoint_id, name, paired_at_ms) VALUES ('aa', 'iPhone', 1);
                 INSERT INTO push_registration(device_endpoint_id, handle, relay_url,
                   notify_approval, notify_input, notify_failure, updated_at_ms)
                 VALUES ('aa', 'h', 'https://push.example.test', 1, 0, 1, 5);",
                crate::schema::MIGRATE_V29_TO_V30
            ))
            .unwrap();
        connection.pragma_update(None, "user_version", 32).unwrap();
        drop(connection);

        let store = Store::open_or_create(&path).unwrap();
        assert_eq!(Store::schema_version(&path), Some(STORE_SCHEMA_VERSION));
        assert_eq!(
            store.list_push_registrations().unwrap(),
            vec![PushRegistration {
                device_endpoint_id: "aa".to_string(),
                handle: "h".to_string(),
                relay_url: "https://push.example.test".to_string(),
                notify_approval: true,
                notify_input: false,
                notify_failure: true,
                notify_success: false,
                payload_version: 1,
                notify_message: true,
                locale: None,
                updated_at_ms: 5,
            }]
        );
        drop(store);
        assert_eq!(normalized_schema(&path), normalized_schema(&fresh));
    }

    /// v35 的登记迁移后默认推智能体消息：消息正文原样显示，旧版 App 也认。
    #[test]
    fn migrates_v35_adding_push_message() {
        let dir = temp_dir("migrate-v35-push-message");
        let path = dir.join(DATABASE_FILE_NAME);
        let fresh = dir.join("fresh.sqlite3");
        drop(Store::open_or_create(&fresh).unwrap());
        drop(Store::open_or_create(&path).unwrap());
        let connection = rusqlite::Connection::open(&path).unwrap();
        connection
            .execute_batch(
                "ALTER TABLE push_registration DROP COLUMN locale;
                 ALTER TABLE push_registration DROP COLUMN notify_message;
                 ALTER TABLE automation_run DROP COLUMN error_code;
                 INSERT INTO paired_device(endpoint_id, name, paired_at_ms) VALUES ('aa', 'iPhone', 1);
                 INSERT INTO push_registration(device_endpoint_id, handle, relay_url,
                   notify_approval, notify_input, notify_failure, updated_at_ms,
                   notify_success, payload_version)
                 VALUES ('aa', 'h', 'https://push.example.test', 1, 1, 1, 5, 1, 2);",
            )
            .unwrap();
        connection.pragma_update(None, "user_version", 35).unwrap();
        drop(connection);

        let store = Store::open_or_create(&path).unwrap();
        assert_eq!(Store::schema_version(&path), Some(STORE_SCHEMA_VERSION));
        let registrations = store.list_push_registrations().unwrap();
        assert_eq!(registrations.len(), 1);
        assert!(registrations[0].notify_message);
        assert!(registrations[0].notify_success);
        drop(store);
        assert_eq!(normalized_schema(&path), normalized_schema(&fresh));
    }

    #[test]
    fn push_registrations_follow_their_paired_device() {
        let dir = temp_dir("push-registrations");
        let store = Store::open_or_create(dir.join(DATABASE_FILE_NAME)).unwrap();
        let registration = PushRegistration {
            device_endpoint_id: "aa".to_string(),
            handle: "handle-1".to_string(),
            relay_url: "https://push.example.test".to_string(),
            notify_approval: true,
            notify_input: false,
            notify_failure: true,
            notify_success: false,
            payload_version: 1,
            notify_message: true,
            locale: None,
            updated_at_ms: 10,
        };
        assert!(
            !store.put_push_registration(&registration).unwrap(),
            "没配对的设备不能登记"
        );
        assert!(store.list_push_registrations().unwrap().is_empty());

        store
            .put_paired_device(&PairedDevice {
                endpoint_id: "aa".to_string(),
                name: "iPhone".to_string(),
                paired_at_ms: 1,
                last_seen_at_ms: None,
            })
            .unwrap();
        assert!(store.put_push_registration(&registration).unwrap());
        let updated = PushRegistration {
            handle: "handle-2".to_string(),
            notify_input: true,
            notify_success: true,
            payload_version: 2,
            notify_message: false,
            locale: Some("zh-CN".to_string()),
            updated_at_ms: 20,
            ..registration.clone()
        };
        assert!(store.put_push_registration(&updated).unwrap());
        assert_eq!(store.list_push_registrations().unwrap(), vec![updated]);

        // 重新配对只换名字，不动推送登记。
        store
            .put_paired_device(&PairedDevice {
                endpoint_id: "aa".to_string(),
                name: "iPhone 17".to_string(),
                paired_at_ms: 30,
                last_seen_at_ms: None,
            })
            .unwrap();
        assert_eq!(store.list_push_registrations().unwrap().len(), 1);

        assert!(store.delete_paired_device("aa").unwrap());
        assert!(store.list_push_registrations().unwrap().is_empty());

        store
            .put_paired_device(&PairedDevice {
                endpoint_id: "aa".to_string(),
                name: "iPhone".to_string(),
                paired_at_ms: 40,
                last_seen_at_ms: None,
            })
            .unwrap();
        assert!(store.put_push_registration(&registration).unwrap());
        assert!(store.delete_push_registration("aa").unwrap());
        assert!(!store.delete_push_registration("aa").unwrap());
        drop(store);
    }

    /// v28 的库：目录表补上 epoch，版本号照旧，形状和新建的一样。
    #[test]
    fn migrates_v28_adding_a_workspace_epoch() {
        let dir = temp_dir("migrate-v28-epoch");
        let path = dir.join(DATABASE_FILE_NAME);
        let fresh = dir.join("fresh.sqlite3");
        drop(Store::open_or_create(&fresh).unwrap());
        drop(Store::open_or_create(&path).unwrap());
        let connection = rusqlite::Connection::open(&path).unwrap();
        connection
            .execute_batch(&format!(
                "{V28_WORKSPACE_EPOCH}
                 UPDATE workspace_catalog SET revision = 41;"
            ))
            .unwrap();
        connection.pragma_update(None, "user_version", 28).unwrap();
        drop(connection);

        let store = Store::open_or_create(&path).unwrap();
        assert_eq!(Store::schema_version(&path), Some(STORE_SCHEMA_VERSION));
        let (version, _) = store.workspace_directory().unwrap();
        assert_eq!(version.revision, 41);
        assert_eq!(version.epoch.len(), 32, "{:?}", version.epoch);
        assert_eq!(normalized_schema(&path), normalized_schema(&fresh));
    }

    /// v26 的库：会话组上存的所属项目和侧栏菜单表删掉。会话那一串表要整串重建，
    /// 对话、会话、ACP 明细、启动环境、配置值一行都不能少，外键也要接到新表上。
    #[test]
    fn migrates_v26_dropping_project_root_and_menu_without_losing_sessions() {
        let dir = temp_dir("migrate-v26-project-root");
        let path = dir.join(DATABASE_FILE_NAME);
        drop(Store::open_or_create(&path).unwrap());
        let connection = rusqlite::Connection::open(&path).unwrap();
        connection
            .execute_batch(&format!(
                "{V28_WORKSPACE_EPOCH}
                 {V27_REMOTE_SESSION_TABLES}
                 {V38_CONVERSATION_COLUMNS}
                 {V37_WITHOUT_WORKSETS}
                 {V26_PROJECT_ROOT_AND_MENU}
                 INSERT INTO project(root, position) VALUES ('/repo', 0);
                 INSERT INTO session_group(id, position, custom_title, last_updated_at, project_root)
                 VALUES ('g-term', 0, '终端', 7, '/repo'), ('g-acp', 1, NULL, 8, NULL);
                 INSERT INTO session(id, group_id, kind, cwd, position) VALUES
                   ('t1', 'g-term', 'terminal', '/repo', 0),
                   ('t2', 'g-term', 'terminal', '/repo/sub', 1),
                   ('a1', 'g-acp', 'acp', '/repo', 0);
                 INSERT INTO acp_detail(session_id, agent, launch_command, session_title)
                 VALUES ('a1', 'pi', 'smelt-pi', '标题');
                 INSERT INTO acp_launch_env(session_id, name, value) VALUES ('a1', 'K', 'v');
                 INSERT INTO acp_config_value(session_id, position, config_id, value_id)
                 VALUES ('a1', 0, 'model', 'm');
                 INSERT INTO workspace_menu(id, version, revision, source_id, source_revision)
                 VALUES (1, 2, 3, 'desktop', 4);"
            ))
            .unwrap();
        connection.pragma_update(None, "user_version", 26).unwrap();
        drop(connection);

        drop(Store::open_or_create(&path).unwrap());
        assert_eq!(Store::schema_version(&path), Some(STORE_SCHEMA_VERSION));
        let connection = rusqlite::Connection::open(&path).unwrap();
        let rows = |sql: &str| -> Vec<String> {
            connection
                .prepare(sql)
                .unwrap()
                .query_map([], |row| row.get::<_, String>(0))
                .unwrap()
                .collect::<Result<Vec<_>, _>>()
                .unwrap()
        };
        assert_eq!(
            rows(
                "SELECT id || ':' || position || ':' || COALESCE(custom_title, '') FROM session_group ORDER BY position"
            ),
            ["g-term:0:终端", "g-acp:1:"]
        );
        assert_eq!(
            rows("SELECT id || ':' || group_id || ':' || position FROM session ORDER BY id"),
            ["a1:g-acp:0", "t1:g-term:0", "t2:g-term:1"]
        );
        assert_eq!(rows("SELECT session_title FROM acp_detail"), ["标题"]);
        assert_eq!(
            rows("SELECT name || '=' || value FROM acp_launch_env"),
            ["K=v"]
        );
        assert_eq!(
            rows("SELECT config_id || '=' || value_id FROM acp_config_value"),
            ["model=m"]
        );
        assert!(rows("PRAGMA foreign_key_check").is_empty());
        // 外键接在新表上：删一段对话，它的会话和 ACP 明细跟着走。
        connection
            .pragma_update(None, "foreign_keys", "ON")
            .unwrap();
        connection
            .execute("DELETE FROM session_group WHERE id = 'g-acp'", [])
            .unwrap();
        assert_eq!(rows("SELECT id FROM session ORDER BY id"), ["t1", "t2"]);
        assert!(rows("SELECT session_id FROM acp_launch_env").is_empty());
        drop(connection);

        let fresh = dir.join("fresh.sqlite3");
        drop(Store::open_or_create(&fresh).unwrap());
        assert_eq!(
            normalized_schema(&path),
            normalized_schema(&fresh),
            "从 v26 升上来的库要和新建的库一个形状"
        );
    }

    /// v19 的库：worktree 继承两张表随 git worktree 功能下线删掉，其余数据原样留着，
    /// 升级前留一份 `.bak-v19`。
    #[test]
    fn migrates_v19_drops_worktree_inherit_tables() {
        let dir = temp_dir("migrate-v19-worktree-inherit");
        let path = dir.join(DATABASE_FILE_NAME);
        let store = Store::open_or_create(&path).unwrap();
        store.put_runtime_id("runtime-1").unwrap();
        store.open_workspace_project("/a").unwrap();
        store
            .put_remote_config_snapshot(&RemoteConfigSnapshot {
                enabled: true,
                iroh_relay: "relay.example".into(),
            })
            .unwrap();
        drop(store);
        let connection = rusqlite::Connection::open(&path).unwrap();
        connection
            .execute_batch(&format!(
                "{V28_WORKSPACE_EPOCH}
                 {V21_SESSION_TABLES}
                 {V21_LAYOUT_NODE_TABLE}
                 {V25_WORKSPACE_CATALOG_WRITER}
                 UPDATE workspace_catalog SET writer = 'client-a', writer_seq = 1;
                 {V19_WORKTREE_INHERIT_TABLES}
                 INSERT INTO worktree_inherit(id, enabled) VALUES (1, 1);
                 INSERT INTO worktree_inherit_skip_pattern(position, pattern)
                 VALUES (0, 'node_modules'), (1, 'target');"
            ))
            .unwrap();
        connection.pragma_update(None, "user_version", 19).unwrap();
        drop(connection);

        let store = Store::open_or_create(&path).unwrap();
        assert_eq!(store.runtime_id().unwrap().as_deref(), Some("runtime-1"));
        let (version, snapshot) = store.workspace_directory().unwrap();
        assert_eq!(version.revision, 1);
        assert_eq!(
            snapshot,
            WorkspaceSnapshot {
                projects: vec!["/a".to_string()],
                repositories: Vec::new(),
                worksets: Vec::new(),
                sessions: Vec::new(),
            }
        );
        assert_eq!(
            store.get_remote_config_snapshot().unwrap(),
            Some(RemoteConfigSnapshot {
                enabled: true,
                iroh_relay: "relay.example".into(),
            })
        );
        drop(store);

        assert_eq!(Store::schema_version(&path), Some(STORE_SCHEMA_VERSION));
        let connection = rusqlite::Connection::open(&path).unwrap();
        for table in ["worktree_inherit", "worktree_inherit_skip_pattern"] {
            let exists: bool = connection
                .query_row(
                    "SELECT EXISTS(SELECT 1 FROM sqlite_schema WHERE name = ?1)",
                    [table],
                    |row| row.get(0),
                )
                .unwrap();
            assert!(!exists, "{table} 应该已经删掉");
        }
        drop(connection);
        let fresh = dir.join("fresh.sqlite3");
        drop(Store::open_or_create(&fresh).unwrap());
        assert_eq!(
            normalized_schema(&path),
            normalized_schema(&fresh),
            "从 v19 升上来的库要和新建的库一个形状"
        );

        let backup = path.with_file_name(format!("{DATABASE_FILE_NAME}.bak-v19"));
        let backup = rusqlite::Connection::open(&backup).unwrap();
        assert_eq!(
            backup
                .query_row("PRAGMA user_version", [], |row| row.get::<_, u32>(0))
                .unwrap(),
            19
        );
        assert_eq!(
            backup
                .query_row(
                    "SELECT COUNT(*) FROM worktree_inherit_skip_pattern",
                    [],
                    |row| row.get::<_, u32>(0)
                )
                .unwrap(),
            2,
            "备份里留着删表前的数据"
        );
        drop(backup);
    }

    /// 终端对话里三个终端故意不按 id 排：顺序是客户端给的。
    #[test]
    fn conversations_keep_their_id_and_terminal_order() {
        let dir = temp_dir("conversation-terminals");
        let store = Store::open_or_create(dir.join(DATABASE_FILE_NAME)).unwrap();
        let terminal = |id: &str, cwd: &str| WorkspaceTerminalRecord {
            id: Some(id.into()),
            cwd: Some(cwd.into()),
            custom_title: None,
            launch_label: None,
            launch_cmd: None,
        };
        let terminals = WorkspaceSessionRecord {
            id: "conv-terminals".into(),
            custom_title: Some("terminal group".into()),
            last_updated_at: 7,
            archived_at: None,
            workset_id: None,
            closed_workset_root: None,
            terminals: vec![
                terminal("term-3", "/repo"),
                WorkspaceTerminalRecord {
                    custom_title: Some("tests".into()),
                    launch_label: Some("Codex".into()),
                    launch_cmd: Some("codex".into()),
                    ..terminal("term-1", "/repo/src")
                },
                terminal("term-2", "/repo"),
            ],
            acp: None,
        };
        store.create_workspace_conversation(&terminals).unwrap();
        apply_names(&store, &terminals);
        store
            .create_workspace_conversation(&acp_conversation("conv-acp", Some("acp-1"), None))
            .unwrap();

        let (_, restored) = store.workspace_directory().unwrap();
        // 最近活动时间由守护在新建时记，不取客户端带来的 7。
        assert!(restored.sessions[0].last_updated_at > 7);
        assert_eq!(
            restored.sessions[0],
            WorkspaceSessionRecord {
                last_updated_at: restored.sessions[0].last_updated_at,
                ..terminals.clone()
            }
        );
        assert_eq!(
            restored.sessions[0]
                .terminals
                .iter()
                .map(|terminal| terminal.id.as_deref().unwrap())
                .collect::<Vec<_>>(),
            ["term-3", "term-1", "term-2"],
            "顺序是客户端给的"
        );
        assert_eq!(restored.sessions[1].id, "conv-acp");
        assert!(restored.sessions[1].terminals.is_empty());
    }

    #[test]
    fn conversations_without_an_id_or_content_are_rejected() {
        let dir = temp_dir("conversation-invalid");
        let store = Store::open_or_create(dir.join(DATABASE_FILE_NAME)).unwrap();
        assert!(matches!(
            store.create_workspace_conversation(&terminal_conversation(" ", "term-1", "/repo")),
            Err(StoreError::ConversationMissingId)
        ));
        let mut empty = terminal_conversation("conv-empty", "term-1", "/repo");
        empty.terminals.clear();
        assert!(matches!(
            store.create_workspace_conversation(&empty),
            Err(StoreError::EmptyConversation { id }) if id == "conv-empty"
        ));
        assert!(directory_ids(&store).is_empty());
    }

    /// v21 的会话和会话组：会话还没有 `position`，会话组还记着当前看的是哪个。从新建的库
    /// 倒回去用。
    const V21_SESSION_TABLES: &str = "
DROP INDEX session_group_position_idx;
ALTER TABLE session DROP COLUMN position;
CREATE INDEX session_group_id_idx ON session(group_id);
ALTER TABLE session_group ADD COLUMN active_session_id TEXT
  REFERENCES session(id) ON DELETE SET NULL DEFERRABLE INITIALLY DEFERRED;
";

    /// v21 的布局树：能记标签组。
    const V21_LAYOUT_NODE_TABLE: &str = "
CREATE TABLE layout_node (
  id TEXT PRIMARY KEY,
  group_id TEXT NOT NULL REFERENCES session_group(id) ON DELETE CASCADE,
  parent_id TEXT REFERENCES layout_node(id) ON DELETE CASCADE,
  position INTEGER NOT NULL CHECK (position >= 0),
  kind TEXT NOT NULL CHECK (kind IN ('split', 'tabs', 'leaf')),
  axis TEXT CHECK (axis IN ('horizontal', 'vertical') OR axis IS NULL),
  session_id TEXT UNIQUE REFERENCES session(id) ON DELETE CASCADE,
  size_px REAL CHECK (size_px IS NULL OR size_px >= 0),
  active_index INTEGER CHECK (active_index IS NULL OR active_index >= 0),
  UNIQUE (group_id, parent_id, position),
  CHECK (
    (kind = 'split' AND axis IS NOT NULL AND session_id IS NULL AND active_index IS NULL)
    OR (kind = 'tabs' AND axis IS NULL AND session_id IS NULL AND active_index IS NOT NULL)
    OR (kind = 'leaf' AND axis IS NULL AND session_id IS NOT NULL AND active_index IS NULL)
  )
);
CREATE UNIQUE INDEX layout_node_root_idx
  ON layout_node(group_id)
  WHERE parent_id IS NULL;
";

    /// v20 的 layout_node：只有 split / leaf 两种节点，没有 `active_index`。
    const V20_LAYOUT_NODE_TABLE: &str = "
CREATE TABLE layout_node (
  id TEXT PRIMARY KEY,
  group_id TEXT NOT NULL REFERENCES session_group(id) ON DELETE CASCADE,
  parent_id TEXT REFERENCES layout_node(id) ON DELETE CASCADE,
  position INTEGER NOT NULL CHECK (position >= 0),
  kind TEXT NOT NULL CHECK (kind IN ('split', 'leaf')),
  axis TEXT CHECK (axis IN ('horizontal', 'vertical') OR axis IS NULL),
  session_id TEXT UNIQUE REFERENCES session(id) ON DELETE CASCADE,
  size_px REAL CHECK (size_px IS NULL OR size_px >= 0),
  UNIQUE (group_id, parent_id, position),
  CHECK (
    (kind = 'split' AND axis IS NOT NULL AND session_id IS NULL)
    OR (kind = 'leaf' AND axis IS NULL AND session_id IS NOT NULL)
  )
);
CREATE UNIQUE INDEX layout_node_root_idx
  ON layout_node(group_id)
  WHERE parent_id IS NULL;
";

    /// 旧库里的两段对话：终端那段是「左格上下分 term-1、term-2，右格 term-3」，三个终端落库的
    /// 顺序故意打乱成 3、1、2；另一段是 ACP 对话。
    const OLD_LAYOUT_ROWS: &str = "
INSERT INTO project(root, position) VALUES ('/repo', 0);
INSERT INTO session_group(id, project_root, position, custom_title, last_updated_at, active_session_id)
VALUES ('group:0:term-1', '/repo', 0, 'terminal group', 7, 'term-2'),
       ('group:1:acp-1', '/repo', 1, NULL, 8, 'acp-1');
INSERT INTO session(id, group_id, kind, cwd)
VALUES ('term-3', 'group:0:term-1', 'terminal', '/repo'),
       ('term-1', 'group:0:term-1', 'terminal', '/repo'),
       ('term-2', 'group:0:term-1', 'terminal', '/repo/src'),
       ('acp-1', 'group:1:acp-1', 'acp', '/repo');
INSERT INTO acp_detail(session_id, agent, launch_command) VALUES ('acp-1', 'pi', 'smelt-pi-agent');
INSERT INTO layout_node(id, group_id, parent_id, position, kind, axis, session_id, size_px)
VALUES ('g0:0', 'group:0:term-1', NULL, 0, 'split', 'horizontal', NULL, NULL),
       ('g0:1', 'group:0:term-1', 'g0:0', 0, 'split', 'vertical', NULL, 400.0),
       ('g0:2', 'group:0:term-1', 'g0:1', 0, 'leaf', NULL, 'term-1', 300.0),
       ('g0:3', 'group:0:term-1', 'g0:1', 1, 'leaf', NULL, 'term-2', 300.0),
       ('g0:4', 'group:0:term-1', 'g0:0', 1, 'leaf', NULL, 'term-3', 600.0),
       ('g1:0', 'group:1:acp-1', NULL, 0, 'leaf', NULL, 'acp-1', NULL);
";

    /// v21 和 v20 的库：布局树删掉，对话里的终端按原来布局树的深度优先序排（不看落库顺序），
    /// 老对话的 id 原样留下当作稳定 id，ACP 对话原样留着。升完和新建的库一个形状，升级前
    /// 留一份备份。
    #[test]
    fn migrates_layout_trees_into_terminal_order() {
        for (version, layout_node_table) in
            [(21u32, V21_LAYOUT_NODE_TABLE), (20, V20_LAYOUT_NODE_TABLE)]
        {
            let dir = temp_dir(&format!("migrate-v{version}-terminal-order"));
            let path = dir.join(DATABASE_FILE_NAME);
            drop(Store::open_or_create(&path).unwrap());
            let connection = rusqlite::Connection::open(&path).unwrap();
            connection
                .execute_batch(&format!(
                    "{V28_WORKSPACE_EPOCH}
                 {V27_REMOTE_SESSION_TABLES}
                     {V38_CONVERSATION_COLUMNS}
                     {V37_WITHOUT_WORKSETS}
                     {V26_PROJECT_ROOT_AND_MENU}
                     {V21_SESSION_TABLES}
                     {layout_node_table}
                     {V25_WORKSPACE_CATALOG_WRITER}
                     BEGIN;
                     {OLD_LAYOUT_ROWS}
                     COMMIT;"
                ))
                .unwrap();
            connection
                .pragma_update(None, "user_version", version)
                .unwrap();
            drop(connection);

            let store = Store::open_or_create(&path).unwrap();
            let (_, workspace) = store.workspace_directory().unwrap();
            assert_eq!(workspace.sessions.len(), 2, "v{version}");
            let terminals = &workspace.sessions[0];
            assert_eq!(terminals.id, "group:0:term-1", "v{version}");
            assert_eq!(terminals.custom_title.as_deref(), Some("terminal group"));
            assert_eq!(
                terminals
                    .terminals
                    .iter()
                    .map(|terminal| terminal.id.as_deref().unwrap())
                    .collect::<Vec<_>>(),
                ["term-1", "term-2", "term-3"],
                "v{version}：按布局树深度优先，不按落库顺序"
            );
            assert_eq!(terminals.terminals[1].cwd.as_deref(), Some("/repo/src"));
            let acp = &workspace.sessions[1];
            assert_eq!(acp.id, "group:1:acp-1");
            assert!(acp.terminals.is_empty());
            assert_eq!(acp.acp.as_ref().unwrap().sid.as_deref(), Some("acp-1"));
            drop(store);

            assert_eq!(Store::schema_version(&path), Some(STORE_SCHEMA_VERSION));
            let fresh = dir.join("fresh.sqlite3");
            drop(Store::open_or_create(&fresh).unwrap());
            assert_eq!(
                normalized_schema(&path),
                normalized_schema(&fresh),
                "从 v{version} 升上来的库要和新建的库一个形状"
            );
            assert!(
                path.with_file_name(format!("{DATABASE_FILE_NAME}.bak-v{version}"))
                    .exists()
            );
        }
    }

    #[test]
    fn runtime_settings_round_trip_through_typed_tables() {
        let dir = temp_dir("runtime-settings");
        let store = Store::open_or_create(dir.join(DATABASE_FILE_NAME)).unwrap();

        assert_eq!(store.runtime_id().unwrap(), None);
        store.put_runtime_id("runtime-1").unwrap();
        assert_eq!(store.runtime_id().unwrap().as_deref(), Some("runtime-1"));

        assert_eq!(store.workspace_catalog_revision().unwrap(), 0);
        store.open_workspace_project("/a").unwrap();
        assert_eq!(store.workspace_catalog_revision().unwrap(), 1);

        store
            .put_remote_config_snapshot(&RemoteConfigSnapshot {
                enabled: true,
                iroh_relay: "relay.example".into(),
            })
            .unwrap();
        let loaded = store.get_remote_config_snapshot().unwrap().unwrap();
        assert!(loaded.enabled);
        assert_eq!(loaded.iroh_relay, "relay.example");

        store
            .put_auto_model_providers(&["sub2api".into(), "a".into()])
            .unwrap();
        assert_eq!(store.auto_model_providers().unwrap(), ["a", "sub2api"]);

        let theme = TerminalThemeSnapshot {
            version: 1,
            dark: false,
            background: 0xffffff,
            foreground: 0x111111,
            cursor: 0x222222,
            selection: 0x333333,
            palette: vec![1, 2, 3],
            search_hit: 4,
            search_hit_current: 5,
        };
        store.put_terminal_theme_snapshot(&theme).unwrap();
        assert_eq!(store.get_terminal_theme_snapshot().unwrap(), Some(theme));

        assert_eq!(store.quota_cache().unwrap(), []);
        let quota = vec![
            QuotaCacheStatusRecord {
                provider_id: "claude".into(),
                checked_at_ms: 900,
                error: None,
                quota: QuotaCacheQuota::Windows(vec![QuotaCacheWindowRecord {
                    label: "5h".into(),
                    used_percent: 37.5,
                    resets_at_ms: Some(2_000),
                    reset_after_seconds: None,
                    scope: Some("Gemini".into()),
                }]),
            },
            QuotaCacheStatusRecord {
                provider_id: "copilot".into(),
                checked_at_ms: 900,
                error: None,
                quota: QuotaCacheQuota::Copilot {
                    unit: "ai_credits".into(),
                    remaining: 11.0,
                    limit: Some(43.0),
                    used: None,
                },
            },
        ];
        store.put_quota_cache(&quota).unwrap();
        assert_eq!(store.quota_cache().unwrap(), quota);

        assert_eq!(
            store.memory_settings().unwrap(),
            MemorySettingsRecord::default()
        );
        store
            .modify_memory_settings::<StoreError>(|settings| {
                settings.embedding_model = "bge-m3".into();
                Ok(())
            })
            .unwrap();
        assert_eq!(store.memory_settings().unwrap().embedding_model, "bge-m3");

        store
            .put_default_conversation_agent(Some("writer"))
            .unwrap();
        assert_eq!(
            store.default_conversation_agent().unwrap().as_deref(),
            Some("writer")
        );
        store.put_default_conversation_agent(None).unwrap();
        assert_eq!(store.default_conversation_agent().unwrap(), None);

        store
            .put_new_session_pins(&["b".into(), "a".into(), "b".into()])
            .unwrap();
        assert_eq!(store.new_session_pins().unwrap(), ["b", "a"]);
    }

    #[cfg(unix)]
    #[test]
    fn database_is_owner_only() {
        use std::os::unix::fs::PermissionsExt;

        let dir = temp_dir("permissions");
        let path = dir.join(DATABASE_FILE_NAME);
        Store::open_or_create(&path).unwrap();
        std::fs::set_permissions(&path, std::fs::Permissions::from_mode(0o644)).unwrap();
        drop(Store::open(&path).unwrap());
        assert_eq!(
            std::fs::metadata(&path).unwrap().permissions().mode() & 0o777,
            0o600
        );
    }

    #[test]
    fn open_missing_database_does_not_create_it() {
        let dir = temp_dir("open-missing");
        let path = dir.join(DATABASE_FILE_NAME);
        let error = Store::open(&path).unwrap_err();
        assert!(
            matches!(error, StoreError::MissingDatabase { .. }),
            "{error}"
        );
        assert!(!path.exists(), "open 缺失路径不得建库");
        assert!(!super::database_sidecar_path(&path, "-wal").exists());
        assert!(!super::database_sidecar_path(&path, "-shm").exists());
    }

    #[test]
    fn open_or_create_refuses_orphan_sidecars() {
        let dir = temp_dir("orphan-sidecar");
        let path = dir.join(DATABASE_FILE_NAME);
        std::fs::write(super::database_sidecar_path(&path, "-wal"), b"leftover").unwrap();

        let error = Store::open_or_create(&path).unwrap_err();
        assert!(
            matches!(error, StoreError::OrphanSidecars { .. }),
            "{error}"
        );
        assert!(!path.exists(), "有 sidecar 残留时不得建空主库");

        let error = Store::create(&path).unwrap_err();
        assert!(
            matches!(error, StoreError::OrphanSidecars { .. }),
            "{error}"
        );
        assert!(!path.exists());
    }

    #[test]
    fn create_refuses_to_overwrite_an_existing_database() {
        let dir = temp_dir("create-exists");
        let path = dir.join(DATABASE_FILE_NAME);
        Store::create(&path).unwrap();
        let error = Store::create(&path).unwrap_err();
        assert!(matches!(error, StoreError::AlreadyExists { .. }), "{error}");
    }

    /// 几个进程同时首次建库：都拿到建好的库，没人撞见建了一半的空 schema，临时文件不留。
    #[test]
    fn concurrent_open_or_create_all_see_a_complete_database() {
        let dir = temp_dir("concurrent-create");
        let path = dir.join(DATABASE_FILE_NAME);
        let openers = 8;
        let barrier = std::sync::Arc::new(std::sync::Barrier::new(openers));
        let handles: Vec<_> = (0..openers)
            .map(|_| {
                let path = path.clone();
                let barrier = std::sync::Arc::clone(&barrier);
                std::thread::spawn(move || {
                    barrier.wait();
                    Store::open_or_create(&path).map(drop)
                })
            })
            .collect();
        for handle in handles {
            handle.join().unwrap().unwrap();
        }
        let connection = rusqlite::Connection::open(&path).unwrap();
        let version: u32 = connection
            .query_row("PRAGMA user_version", [], |row| row.get(0))
            .unwrap();
        assert_eq!(version, STORE_SCHEMA_VERSION);
        drop(connection);
        let leftovers: Vec<_> = std::fs::read_dir(&*dir)
            .unwrap()
            .flatten()
            .map(|entry| entry.file_name().to_string_lossy().into_owned())
            .filter(|name| name.contains(".creating-"))
            .collect();
        assert!(leftovers.is_empty(), "临时库没删干净：{leftovers:?}");
    }

    /// 正式路径上的空文件不会是别人建了一半的库（建库只挂建完的），立刻拒绝，不等。
    #[test]
    fn open_or_create_refuses_an_empty_file_at_once() {
        let dir = temp_dir("empty-file-open-or-create");
        let path = dir.join(DATABASE_FILE_NAME);
        std::fs::write(&path, []).unwrap();
        let error = Store::open_or_create(&path).unwrap_err();
        assert!(
            matches!(error, StoreError::UninitializedDatabase),
            "{error}"
        );
    }

    #[test]
    fn open_refuses_to_bootstrap_an_empty_existing_file() {
        let dir = temp_dir("empty-file");
        let path = dir.join(DATABASE_FILE_NAME);
        std::fs::write(&path, []).unwrap();
        let error = Store::open(&path).unwrap_err();
        assert!(
            error.to_string().contains("isn't initialized")
                || error
                    .to_string()
                    .contains("refusing to create an empty one")
                || error.to_string().contains("Couldn't open"),
            "{error}"
        );
        if path.exists() {
            let connection = rusqlite::Connection::open(&path).unwrap();
            let version: u32 = connection
                .query_row("PRAGMA user_version", [], |row| row.get(0))
                .unwrap();
            assert_eq!(version, 0, "open 不得把空文件初始化成当前 schema");
        }
    }

    #[test]
    fn database_presence_classifies_absent_ready_and_orphan() {
        let dir = temp_dir("presence");
        let path = dir.join(DATABASE_FILE_NAME);
        assert_eq!(database_presence(&path), DatabasePresence::Absent);
        Store::open_or_create(&path).unwrap();
        assert_eq!(database_presence(&path), DatabasePresence::Ready);
        std::fs::remove_file(&path).unwrap();
        let _ = std::fs::remove_file(super::database_sidecar_path(&path, "-wal"));
        let _ = std::fs::remove_file(super::database_sidecar_path(&path, "-shm"));
        std::fs::write(super::database_sidecar_path(&path, "-shm"), b"x").unwrap();
        assert_eq!(database_presence(&path), DatabasePresence::OrphanSidecars);
    }
}
