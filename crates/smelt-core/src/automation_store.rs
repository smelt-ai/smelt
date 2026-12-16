use std::collections::{HashMap, HashSet};
use std::fs;
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex};

use crate::acp_chat::AcpEntry;
use crate::agent_definition_store::{
    AgentExecutionDefinition, agent_space_in, build_automation_run_instructions,
    load_agent_execution_definition,
};
use crate::automation::{
    AUTOMATION_FILE_SCHEMA_VERSION, Automation, AutomationAction, AutomationCommand,
    AutomationCommandResult, AutomationEventPublished, AutomationFile, AutomationInboundEvent,
    AutomationProblem, AutomationRun, AutomationRunFailure, AutomationRunSource,
    AutomationRunStatus, AutomationState, MAX_RUN_ERROR_BYTES, MAX_RUN_OUTPUT_BYTES,
    apply_automation_command, claim_due_automations, prune_runs, publish_automation_event,
};
use crate::automation_transcript::save_run_transcript_on;
use chrono::{DateTime, Duration, Local, Offset, TimeZone};

pub type AutomationStore = Arc<Mutex<AutomationOwner>>;

#[derive(Clone, Debug)]
pub struct AutomationCommandApplied {
    pub result: AutomationCommandResult,
    pub snapshot: AutomationFile,
    pub changed: bool,
}

#[derive(Clone, Debug)]
pub struct AutomationClaimApplied {
    pub runs: Vec<AutomationRun>,
    pub snapshot: AutomationFile,
    pub changed: bool,
}

#[derive(Clone, Debug)]
pub struct AutomationEventApplied {
    pub published: AutomationEventPublished,
    pub snapshot: AutomationFile,
    pub changed: bool,
}

/// 改自动化、触发一次没成。
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum AutomationError {
    /// 自动化本身哪里不对，用户改了就能过；客户端按种类说。
    Problem(AutomationProblem),
    /// 外部触发的令牌对不上任何自动化。
    UnknownWebhook,
    /// 自动化暂停着，外部触发不跑。
    Paused,
    /// 存储、智能体执行上下文出错，说明原样给。
    Failed(String),
}

impl From<AutomationProblem> for AutomationError {
    fn from(problem: AutomationProblem) -> Self {
        Self::Problem(problem)
    }
}

impl From<String> for AutomationError {
    fn from(error: String) -> Self {
        Self::Failed(error)
    }
}

impl std::fmt::Display for AutomationError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::Problem(problem) => write!(f, "{problem}"),
            Self::UnknownWebhook => f.write_str("unknown webhook"),
            Self::Paused => f.write_str("automation is paused"),
            Self::Failed(error) => f.write_str(error),
        }
    }
}

impl std::error::Error for AutomationError {}

pub struct AutomationOwner {
    file: AutomationFile,
    /// smelt home：库和托管工作目录都在这下面。只在内存里跑的没有。
    home: Option<PathBuf>,
    /// 没有库的只在内存里改（测试和打不开库时）；打不开库的同时也不可写。
    store: Option<smelt_store::Store>,
    workspaces: Option<WorkspaceRoots>,
    writable: bool,
}

impl AutomationOwner {
    pub fn load_default() -> Self {
        Self::load_in(
            smelt_paths::smelt_home(),
            Local::now(),
            local_timezone_fingerprint(),
        )
    }

    pub fn in_memory() -> Self {
        let file = AutomationFile {
            timezone_fingerprint: "test".to_string(),
            ..Default::default()
        };
        Self {
            file,
            home: None,
            store: None,
            workspaces: None,
            writable: true,
        }
    }

    /// 读出整个自动化域，按当前时间和时区补齐调度状态；有变化就当作一次改动写回。
    /// 任何一步失败都留着读到的部分、带上错误、不可写（fail-closed）。
    fn load_in<Tz>(home: Option<PathBuf>, now: DateTime<Tz>, timezone_fingerprint: String) -> Self
    where
        Tz: TimeZone,
    {
        let mut owner = Self {
            file: AutomationFile::default(),
            workspaces: home.as_deref().map(WorkspaceRoots::in_home),
            home,
            store: None,
            writable: false,
        };
        match owner.load(now, &timezone_fingerprint) {
            Ok(()) => owner.writable = true,
            Err(error) => owner.file.store_error = Some(error),
        }
        owner
    }

    fn load<Tz>(&mut self, now: DateTime<Tz>, timezone_fingerprint: &str) -> Result<(), String>
    where
        Tz: TimeZone,
    {
        let home = self
            .home
            .as_ref()
            .ok_or_else(|| "can't determine the automation store path".to_string())?;
        let store =
            crate::sqlite_state::open_sqlite_store(&home.join(smelt_store::DATABASE_FILE_NAME))
                .map_err(|error| format!("couldn't open the automation SQLite store: {error}"))?;
        self.file = file_from_rows(store.automation_rows()?)?;
        self.store = Some(store);

        let mut candidate = self.file.clone();
        let automation_ids = candidate
            .automations
            .iter()
            .map(|automation| automation.id.clone())
            .collect::<Vec<_>>();
        assign_managed_workspaces(&mut candidate, self.workspaces.as_ref(), automation_ids)
            .map_err(|error| error.to_string())?;
        normalize_loaded_file(&mut candidate, now, timezone_fingerprint);
        if candidate != self.file {
            self.write(candidate).map_err(|error| {
                format!("couldn't update the automation startup state: {error}")
            })?;
        }
        Ok(())
    }

    pub fn snapshot(&self) -> AutomationFile {
        self.file.clone()
    }

    /// 这个会话是不是某次 Run 的执行现场。Run 的会话归运行时管（claim / 投递 / 对账 /
    /// 回收），客户端不能从旁边删掉它。
    pub fn is_run_session(&self, session_id: &str) -> bool {
        self.file
            .runs
            .iter()
            .any(|run| run.session_id.as_deref() == Some(session_id))
    }

    /// 存储被锁死后重新读盘。热路径不以磁盘为准；只有 fail-closed 时才走这条恢复入口。
    pub fn recover_if_locked<Tz>(&mut self, now: DateTime<Tz>, timezone_fingerprint: String) -> bool
    where
        Tz: TimeZone,
    {
        if self.writable && self.file.store_error.is_none() {
            return false;
        }
        if self.home.is_none() {
            return false;
        }
        *self = Self::load_in(self.home.clone(), now, timezone_fingerprint);
        self.writable && self.file.store_error.is_none()
    }

    pub fn apply<Tz>(
        &mut self,
        mut command: AutomationCommand,
        now: DateTime<Tz>,
    ) -> Result<AutomationCommandApplied, AutomationError>
    where
        Tz: TimeZone,
    {
        if matches!(&command, AutomationCommand::RunOnce { .. }) {
            return Err(AutomationError::Failed(
                "RunOnce must go through the entry point that carries an agent snapshot"
                    .to_string(),
            ));
        }
        let mut candidate = self.file.clone();
        candidate.store_error = None;
        match &mut command {
            AutomationCommand::Upsert { automation } => {
                assign_upsert_workspace(automation, self.workspaces.as_ref())?;
            }
            AutomationCommand::SetEnabled {
                automation_id,
                enabled: true,
            } => assign_managed_workspaces(
                &mut candidate,
                self.workspaces.as_ref(),
                [automation_id.clone()],
            )?,
            _ => {}
        }
        let result = apply_automation_command(&mut candidate, command, now)?;
        let changed = match &result {
            AutomationCommandResult::Applied(changed) => *changed,
            AutomationCommandResult::Run(_) => true,
        };
        if changed {
            self.commit(candidate)?;
        }
        Ok(AutomationCommandApplied {
            result,
            snapshot: self.file.clone(),
            changed,
        })
    }

    pub fn run_once<Tz>(
        &mut self,
        automation_id: String,
        now: DateTime<Tz>,
    ) -> Result<AutomationCommandApplied, AutomationError>
    where
        Tz: TimeZone,
    {
        let automation = self
            .file
            .automations
            .iter()
            .find(|automation| automation.id == automation_id)
            .cloned()
            .ok_or(AutomationProblem::NotFound)?;
        if let Some(run) = self.file.active_run_for(&automation_id) {
            return Err(AutomationProblem::AlreadyRunning {
                run: run.id.clone(),
            }
            .into());
        }
        let execution = if let Some(agent_definition_id) = automation.agent_definition_id() {
            Some(load_agent_execution_definition(agent_definition_id)?)
        } else {
            None
        };
        self.run_once_with_optional_execution(automation_id, now, execution.as_ref())
    }

    pub fn run_once_with_execution<Tz>(
        &mut self,
        automation_id: String,
        now: DateTime<Tz>,
        execution: &AgentExecutionDefinition,
    ) -> Result<AutomationCommandApplied, AutomationError>
    where
        Tz: TimeZone,
    {
        self.run_once_with_optional_execution(automation_id, now, Some(execution))
    }

    pub fn run_once_with_optional_execution<Tz>(
        &mut self,
        automation_id: String,
        now: DateTime<Tz>,
        execution: Option<&AgentExecutionDefinition>,
    ) -> Result<AutomationCommandApplied, AutomationError>
    where
        Tz: TimeZone,
    {
        let mut candidate = self.file.clone();
        candidate.store_error = None;
        assign_managed_workspaces(
            &mut candidate,
            self.workspaces.as_ref(),
            [automation_id.clone()],
        )?;
        let result = apply_automation_command(
            &mut candidate,
            AutomationCommand::RunOnce { automation_id },
            now,
        )?;
        let run_id = match &result {
            AutomationCommandResult::Run(run) => run.id.clone(),
            AutomationCommandResult::Applied(_) => unreachable!("RunOnce returns a Run"),
        };
        if let Some(execution) = execution {
            bind_agent_execution(&mut candidate, &run_id, execution, self.workspaces.as_ref())?;
        }
        self.commit(candidate)?;
        let result = AutomationCommandResult::Run(Box::new(
            self.file
                .runs
                .iter()
                .find(|run| run.id == run_id)
                .cloned()
                .expect("committed Run remains in bounded active history"),
        ));
        Ok(AutomationCommandApplied {
            result,
            snapshot: self.file.clone(),
            changed: true,
        })
    }

    pub fn claim_due<Tz>(&mut self, now: DateTime<Tz>) -> Result<AutomationClaimApplied, String>
    where
        Tz: TimeZone,
    {
        let mut candidate = self.file.clone();
        candidate.store_error = None;
        let before = candidate.clone();
        let enabled_ids = candidate
            .automations
            .iter()
            .filter(|automation| automation.enabled)
            .map(|automation| automation.id.clone())
            .collect::<Vec<_>>();
        assign_managed_workspaces(&mut candidate, self.workspaces.as_ref(), enabled_ids)
            .map_err(|error| error.to_string())?;
        let claimed = claim_due_automations(&mut candidate, now.clone());
        let mut runs = Vec::new();
        for claimed_run in claimed {
            if let Some(agent_definition_id) = claimed_run.context.action.agent_definition_id() {
                match load_agent_execution_definition(agent_definition_id) {
                    Ok(execution) => {
                        bind_agent_execution(
                            &mut candidate,
                            &claimed_run.id,
                            &execution,
                            self.workspaces.as_ref(),
                        )?;
                        runs.push(
                            candidate
                                .runs
                                .iter()
                                .find(|run| run.id == claimed_run.id)
                                .cloned()
                                .expect("claimed Run remains active"),
                        );
                    }
                    Err(error) => {
                        let run = candidate
                            .runs
                            .iter_mut()
                            .find(|run| run.id == claimed_run.id)
                            .expect("claimed Run remains in candidate");
                        run.status = AutomationRunStatus::Failed;
                        run.finished_at = Some(now.timestamp());
                        run.error_code = Some(AutomationRunFailure::AgentUnavailable);
                        run.error = bounded_text(error, MAX_RUN_ERROR_BYTES);
                        run.runtime_released_at = Some(now.timestamp());
                    }
                }
            } else {
                runs.push(
                    candidate
                        .runs
                        .iter()
                        .find(|run| run.id == claimed_run.id)
                        .cloned()
                        .expect("claimed Run remains active"),
                );
            }
        }
        let changed = candidate != before;
        if changed {
            self.commit(candidate)?;
        }
        Ok(AutomationClaimApplied {
            runs,
            snapshot: self.file.clone(),
            changed,
        })
    }

    pub fn publish_event<Tz>(
        &mut self,
        event: AutomationInboundEvent,
        now: DateTime<Tz>,
    ) -> Result<AutomationEventApplied, AutomationError>
    where
        Tz: TimeZone,
    {
        let mut candidate = self.file.clone();
        candidate.store_error = None;
        let before = candidate.clone();
        event.validate()?;
        let topic = event.normalized_topic();
        let payload = event.payload.clone();
        let matched_ids = candidate
            .automations
            .iter()
            .filter(|automation| {
                automation.enabled
                    && automation
                        .trigger
                        .matches_inbound_event(&topic, payload.as_ref())
            })
            .map(|automation| automation.id.clone())
            .collect::<Vec<_>>();
        assign_managed_workspaces(&mut candidate, self.workspaces.as_ref(), matched_ids)?;
        let published = publish_automation_event(&mut candidate, &event, now.clone())?;
        for run in &published.runs {
            if run.status != AutomationRunStatus::Starting {
                continue;
            }
            let Some(agent_definition_id) = run.context.action.agent_definition_id() else {
                continue;
            };
            match load_agent_execution_definition(agent_definition_id) {
                Ok(execution) => bind_agent_execution(
                    &mut candidate,
                    &run.id,
                    &execution,
                    self.workspaces.as_ref(),
                )?,
                Err(error) => {
                    let stored = candidate
                        .runs
                        .iter_mut()
                        .find(|candidate_run| candidate_run.id == run.id)
                        .expect("published Run remains in candidate");
                    stored.status = AutomationRunStatus::Failed;
                    stored.finished_at = Some(now.timestamp());
                    stored.error_code = Some(AutomationRunFailure::AgentUnavailable);
                    stored.error = bounded_text(error, MAX_RUN_ERROR_BYTES);
                    stored.runtime_released_at = Some(now.timestamp());
                }
            }
        }
        let published = AutomationEventPublished {
            event_id: published.event_id,
            topic: published.topic,
            already_recorded: published.already_recorded,
            runs: published
                .runs
                .into_iter()
                .map(|run| {
                    candidate
                        .runs
                        .iter()
                        .find(|candidate_run| candidate_run.id == run.id)
                        .cloned()
                        .expect("published Run remains in candidate")
                })
                .collect(),
        };
        let changed = candidate != before;
        if changed {
            self.commit(candidate)?;
        }
        Ok(AutomationEventApplied {
            published,
            snapshot: self.file.clone(),
            changed,
        })
    }

    pub fn trigger_webhook<Tz>(
        &mut self,
        token: &str,
        payload: Option<serde_json::Value>,
        now: DateTime<Tz>,
    ) -> Result<AutomationCommandApplied, AutomationError>
    where
        Tz: TimeZone,
    {
        let automation = self
            .file
            .webhook_automation_for(token)
            .cloned()
            .ok_or(AutomationError::UnknownWebhook)?;
        if !automation.enabled {
            return Err(AutomationError::Paused);
        }
        let automation_id = automation.id;
        let mut candidate = self.file.clone();
        candidate.store_error = None;
        assign_managed_workspaces(
            &mut candidate,
            self.workspaces.as_ref(),
            [automation_id.clone()],
        )?;
        let result = apply_automation_command(
            &mut candidate,
            AutomationCommand::Trigger {
                automation_id,
                source: AutomationRunSource::Webhook,
                payload,
            },
            now.clone(),
        )?;
        let changed = match &result {
            AutomationCommandResult::Applied(changed) => *changed,
            AutomationCommandResult::Run(_) => true,
        };
        if changed {
            if let AutomationCommandResult::Run(run) = &result
                && let Some(agent_definition_id) = run.context.action.agent_definition_id()
            {
                match load_agent_execution_definition(agent_definition_id) {
                    Ok(execution) => bind_agent_execution(
                        &mut candidate,
                        &run.id,
                        &execution,
                        self.workspaces.as_ref(),
                    )?,
                    Err(error) => {
                        let stored = candidate
                            .runs
                            .iter_mut()
                            .find(|candidate_run| candidate_run.id == run.id)
                            .expect("webhook Run remains in candidate");
                        stored.status = AutomationRunStatus::Failed;
                        stored.finished_at = Some(now.timestamp());
                        stored.error_code = Some(AutomationRunFailure::AgentUnavailable);
                        stored.error = bounded_text(error, MAX_RUN_ERROR_BYTES);
                        stored.runtime_released_at = Some(now.timestamp());
                    }
                }
            }
            self.commit(candidate)?;
        }
        let result = match result {
            AutomationCommandResult::Run(run) => AutomationCommandResult::Run(Box::new(
                self.file
                    .runs
                    .iter()
                    .find(|candidate| candidate.id == run.id)
                    .cloned()
                    .expect("committed webhook Run remains in history"),
            )),
            other => other,
        };
        Ok(AutomationCommandApplied {
            result,
            snapshot: self.file.clone(),
            changed,
        })
    }

    pub fn bind_run_execution(
        &mut self,
        run_id: &str,
        execution: &AgentExecutionDefinition,
    ) -> Result<AutomationFile, String> {
        let workspaces = self.workspaces.clone();
        self.mutate_run(run_id, |run| {
            if run.status.is_terminal() {
                return Err(format!("Run {} has ended", run.id));
            }
            if let Some(existing) = run.context.engine_kind_id.as_deref()
                && existing != execution.kind.id()
            {
                return Err("the run is bound to a different agent engine".to_string());
            }
            bind_run_context(run, execution, workspaces.as_ref());
            Ok(())
        })
    }

    pub fn bind_run_session(
        &mut self,
        run_id: &str,
        session_id: String,
        _now: i64,
    ) -> Result<AutomationFile, String> {
        self.mutate_run(run_id, |run| {
            if run.status != AutomationRunStatus::Starting {
                return Err(format!("Run {} is already {:?}", run.id, run.status));
            }
            run.status = AutomationRunStatus::Queued;
            run.session_id = Some(session_id);
            Ok(())
        })
    }

    pub fn mark_run_status(
        &mut self,
        run_id: &str,
        status: AutomationRunStatus,
        provider_session_id: Option<String>,
        now: i64,
    ) -> Result<AutomationFile, String> {
        if !status.is_active() || status == AutomationRunStatus::Starting {
            return Err(format!("can't reduce an active run to {status:?}"));
        }
        self.mutate_run(run_id, |run| {
            if run.status.is_terminal() {
                return Ok(());
            }
            run.status = status;
            if status == AutomationRunStatus::Dispatching {
                run.delivery_attempt_at = Some(now);
                run.delivery_attempts = run.delivery_attempts.saturating_add(1);
            } else if matches!(
                status,
                AutomationRunStatus::Running
                    | AutomationRunStatus::AwaitingApproval
                    | AutomationRunStatus::WaitingForUser
            ) {
                run.started_at.get_or_insert(now);
            }
            if provider_session_id.is_some() {
                run.provider_session_id = provider_session_id;
            }
            Ok(())
        })
    }

    pub fn defer_run_delivery(&mut self, run_id: &str, now: i64) -> Result<AutomationFile, String> {
        self.mutate_run(run_id, |run| {
            if run.status.is_terminal() {
                return Ok(());
            }
            if run.status != AutomationRunStatus::Dispatching {
                return Err(format!("Run {} isn't at a delivery boundary", run.id));
            }
            run.status = AutomationRunStatus::Queued;
            run.delivery_attempt_at = Some(now);
            Ok(())
        })
    }

    #[allow(clippy::too_many_arguments)]
    pub fn finish_run(
        &mut self,
        run_id: &str,
        status: AutomationRunStatus,
        output: Option<String>,
        error_code: Option<AutomationRunFailure>,
        error: Option<String>,
        provider_session_id: Option<String>,
        now: i64,
    ) -> Result<AutomationFile, String> {
        if !status.is_terminal() || status == AutomationRunStatus::Skipped {
            return Err(format!("can't end a run as {status:?}"));
        }
        self.mutate_run(run_id, |run| {
            if run.status.is_terminal() {
                return Ok(());
            }
            run.status = status;
            run.finished_at = Some(now);
            run.output = output.and_then(|value| bounded_text(value, MAX_RUN_OUTPUT_BYTES));
            run.error_code = error_code;
            run.error = error.and_then(|value| bounded_text(value, MAX_RUN_ERROR_BYTES));
            if run.session_id.is_none() {
                run.runtime_released_at = Some(now);
            }
            if provider_session_id.is_some() {
                run.provider_session_id = provider_session_id;
            }
            Ok(())
        })
    }

    pub fn mark_runtime_released(
        &mut self,
        run_id: &str,
        now: i64,
    ) -> Result<AutomationFile, String> {
        self.mutate_run(run_id, |run| {
            if !run.status.is_terminal() {
                return Err("a running run can't release its runtime".to_string());
            }
            run.runtime_released_at = Some(now);
            Ok(())
        })
    }

    pub fn refresh_schedules<Tz>(&mut self, now: DateTime<Tz>) -> Result<AutomationFile, String>
    where
        Tz: TimeZone,
    {
        let mut candidate = self.file.clone();
        candidate.store_error = None;
        refresh_schedule_states(&mut candidate, now, true);
        candidate.timezone_fingerprint = local_timezone_fingerprint();
        if candidate == self.file {
            return Ok(self.file.clone());
        }
        self.commit(candidate)?;
        Ok(self.file.clone())
    }

    fn mutate_run(
        &mut self,
        run_id: &str,
        mutate: impl FnOnce(&mut AutomationRun) -> Result<(), String>,
    ) -> Result<AutomationFile, String> {
        let mut candidate = self.file.clone();
        candidate.store_error = None;
        let run = candidate
            .runs
            .iter_mut()
            .find(|run| run.id == run_id)
            .ok_or_else(|| format!("the run doesn't exist: {run_id}"))?;
        let before = run.clone();
        mutate(run)?;
        if *run == before {
            return Ok(self.file.clone());
        }
        prune_runs(&mut candidate);
        self.commit(candidate)?;
        Ok(self.file.clone())
    }

    fn commit(&mut self, candidate: AutomationFile) -> Result<(), String> {
        if !self.writable {
            return Err(self.file.store_error.clone().unwrap_or_else(|| {
                "the automation store can't be written safely right now".to_string()
            }));
        }
        self.write(candidate)
    }

    /// 和当前这份比出动过的行，一个事务写进库，写成了才换上候选。
    fn write(&mut self, mut candidate: AutomationFile) -> Result<(), String> {
        candidate.revision = self.file.revision.checked_add(1).ok_or_else(|| {
            "the automation store revision hit its limit; refusing to overwrite state".to_string()
        })?;
        candidate.store_error = None;
        candidate.webhook_base_url = None;
        let change = row_change(&self.file, &candidate)?;
        if let Some(store) = &self.store {
            store.apply_automation_change(&change)?;
        }
        self.file = candidate;
        Ok(())
    }

    pub fn save_run_transcript(&self, run_id: &str, entries: &[AcpEntry]) -> Result<(), String> {
        let Some(store) = &self.store else {
            return Ok(());
        };
        save_run_transcript_on(store, run_id, entries)
    }
}

/// 内存里这一份和库里的行一一对应：改动前后逐行比，变了的写、没了的删。
/// 删掉的自动化会级联带走它的状态和 Run，它们也照样列进删除，不影响结果。
fn row_change(
    before: &AutomationFile,
    after: &AutomationFile,
) -> Result<smelt_store::AutomationChange, String> {
    let mut change = smelt_store::AutomationChange {
        store_id: (after.store_id != before.store_id).then(|| after.store_id.clone()),
        revision: (after.revision != before.revision).then_some(after.revision),
        timezone_fingerprint: (after.timezone_fingerprint != before.timezone_fingerprint)
            .then(|| after.timezone_fingerprint.clone()),
        ..Default::default()
    };
    let (put, delete) = changed_rows(&before.automations, &after.automations, |automation| {
        automation.id.as_str()
    });
    for automation in put {
        automation
            .validate()
            .map_err(|problem| format!("自动化 {} 不合法：{problem}", automation.id))?;
        change.put_automations.push(automation_record(automation)?);
    }
    change.delete_automations = delete;
    let (put, delete) = changed_rows(&before.runs, &after.runs, |run| run.id.as_str());
    for run in put {
        run.validate()?;
        change.put_runs.push(run_record(run)?);
    }
    change.delete_runs = delete;
    let (put, delete) = changed_rows(&before.states, &after.states, |state| {
        state.automation_id.as_str()
    });
    change.put_states = put.into_iter().map(state_record).collect();
    change.delete_states = delete;
    Ok(change)
}

/// `after` 里新出现或内容变了的行（保持 `after` 的顺序），和 `before` 里有、`after` 里没了的键。
fn changed_rows<'a, T: PartialEq>(
    before: &[T],
    after: &'a [T],
    key: impl Fn(&T) -> &str,
) -> (Vec<&'a T>, Vec<String>) {
    let previous = before
        .iter()
        .map(|row| (key(row), row))
        .collect::<HashMap<_, _>>();
    let current = after.iter().map(&key).collect::<HashSet<_>>();
    let put = after
        .iter()
        .filter(|row| previous.get(key(row)) != Some(row))
        .collect();
    let delete = before
        .iter()
        .map(&key)
        .filter(|id| !current.contains(id))
        .map(str::to_owned)
        .collect();
    (put, delete)
}

fn automation_workspace_path(root: &Path, automation_id: &str) -> PathBuf {
    root.join(crate::automation::managed_workspace_name(automation_id))
}

/// 自动化托管工作目录的两个根，都从存储所在的 smelt home 推出来。用户自己选了目录的
/// 不归这里管（[`Automation::custom_workspace`]），原样用，不建也不改权限。
///
/// 智能体自动化跑在它的 space 下的 `automations/` 里，每条一个子目录：能读到它在
/// 对话里攒下的东西，又不会和别的自动化互相覆盖。Shell 没有智能体，留在托管目录；
/// 那里也是智能体自动化搬进 space 之前的旧位置。
#[derive(Clone, Debug)]
struct WorkspaceRoots {
    managed: PathBuf,
    agent_spaces: PathBuf,
}

impl WorkspaceRoots {
    fn in_home(home: &Path) -> Self {
        Self {
            managed: home.join("workspaces").join("automations"),
            agent_spaces: home.join("agents"),
        }
    }

    fn agent_space(&self, agent_definition_id: &str) -> Option<PathBuf> {
        agent_space_in(&self.agent_spaces, agent_definition_id)
    }

    fn workspace_for(&self, automation: &Automation) -> Result<PathBuf, String> {
        match &automation.action {
            AutomationAction::Agent {
                agent_definition_id,
                ..
            } => {
                let space = self.agent_space(agent_definition_id).ok_or_else(|| {
                    format!("the agent id can't be a directory name: {agent_definition_id}")
                })?;
                Ok(automation_workspace_path(
                    &space.join("automations"),
                    &automation.id,
                ))
            }
            AutomationAction::Shell { .. } => {
                Ok(automation_workspace_path(&self.managed, &automation.id))
            }
        }
    }
}

/// 旧产出跟着搬进 space。搬不动（比如 space 链到了另一块盘）就留在原处、
/// 从空目录开始，不为此拦下整个存储的载入。
fn move_legacy_workspace(legacy: &Path, workspace: &Path) {
    if legacy == workspace || fs::symlink_metadata(workspace).is_ok() {
        return;
    }
    if !fs::symlink_metadata(legacy).is_ok_and(|metadata| metadata.is_dir()) {
        return;
    }
    if let Some(parent) = workspace.parent()
        && fs::create_dir_all(parent).is_ok()
    {
        let _ = fs::rename(legacy, workspace);
    }
}

fn ensure_automation_workspace(
    roots: &WorkspaceRoots,
    automation: &Automation,
) -> Result<String, String> {
    let workspace = roots.workspace_for(automation)?;
    move_legacy_workspace(
        &automation_workspace_path(&roots.managed, &automation.id),
        &workspace,
    );
    fs::create_dir_all(&workspace).map_err(|error| {
        format!(
            "couldn't create the automation's Smelt workspace ({}): {error}",
            workspace.display()
        )
    })?;
    let metadata = fs::symlink_metadata(&workspace).map_err(|error| {
        format!(
            "couldn't read the automation's Smelt workspace ({}): {error}",
            workspace.display()
        )
    })?;
    if !metadata.is_dir() {
        return Err(format!(
            "the automation's Smelt workspace isn't a directory: {}",
            workspace.display()
        ));
    }
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        fs::set_permissions(&workspace, fs::Permissions::from_mode(0o700)).map_err(|error| {
            format!(
                "couldn't set permissions on the automation's Smelt workspace ({}): {error}",
                workspace.display()
            )
        })?;
    }
    workspace.to_str().map(str::to_owned).ok_or_else(|| {
        format!(
            "the automation's Smelt workspace path isn't valid UTF-8: {}",
            workspace.display()
        )
    })
}

fn assign_managed_workspaces(
    file: &mut AutomationFile,
    roots: Option<&WorkspaceRoots>,
    automation_ids: impl IntoIterator<Item = String>,
) -> Result<(), AutomationError> {
    let Some(roots) = roots else {
        return Ok(());
    };
    let automation_ids = automation_ids
        .into_iter()
        .filter(|automation_id| {
            file.automations
                .iter()
                .any(|automation| automation.id == automation_id.as_str())
        })
        .collect::<Vec<_>>();
    for automation_id in &automation_ids {
        file.automations
            .iter()
            .find(|automation| automation.id == automation_id.as_str())
            .expect("managed workspace ids were filtered against this file")
            .validate()?;
    }
    let workspaces = automation_ids
        .iter()
        .filter_map(|automation_id| {
            let automation = file
                .automations
                .iter()
                .find(|automation| automation.id == automation_id.as_str())
                .expect("managed workspace ids were filtered against this file");
            (automation.custom_workspace().is_none()).then(|| {
                ensure_automation_workspace(roots, automation)
                    .map(|workspace| (automation_id, workspace))
            })
        })
        .collect::<Result<Vec<_>, _>>()?;
    for (automation_id, workspace) in workspaces {
        if let Some(automation) = file
            .automations
            .iter_mut()
            .find(|automation| automation.id == automation_id.as_str())
        {
            automation.workspace_dir = Some(workspace);
        }
    }
    Ok(())
}

fn assign_upsert_workspace(
    automation: &mut Automation,
    roots: Option<&WorkspaceRoots>,
) -> Result<(), AutomationError> {
    let Some(roots) = roots else {
        return Ok(());
    };
    automation.validate()?;
    if automation.custom_workspace().is_none() {
        automation.workspace_dir = Some(ensure_automation_workspace(roots, automation)?);
    }
    Ok(())
}

pub fn new_automation_store() -> AutomationStore {
    Arc::new(Mutex::new(AutomationOwner::load_default()))
}

fn file_from_rows(rows: smelt_store::AutomationRows) -> Result<AutomationFile, String> {
    Ok(AutomationFile {
        schema_version: AUTOMATION_FILE_SCHEMA_VERSION,
        store_id: rows.store_id,
        revision: rows.revision,
        timezone_fingerprint: rows.timezone_fingerprint,
        automations: rows
            .automations
            .into_iter()
            .map(automation_from_record)
            .collect::<Result<Vec<_>, _>>()?,
        states: rows.states.into_iter().map(state_from_record).collect(),
        runs: rows
            .runs
            .into_iter()
            .map(run_from_record)
            .collect::<Result<Vec<_>, _>>()?,
        store_error: None,
        webhook_base_url: None,
    })
}

fn automation_record(
    automation: &crate::automation::Automation,
) -> Result<smelt_store::AutomationRecord, String> {
    Ok(smelt_store::AutomationRecord {
        id: automation.id.clone(),
        name: automation.name.clone(),
        enabled: automation.enabled,
        workspace_dir: automation.workspace_dir.clone(),
        trigger_json: encode_json(&automation.trigger)?,
        action_json: encode_json(&automation.action)?,
        sinks_json: encode_json(&automation.sinks)?,
    })
}

fn automation_from_record(
    record: smelt_store::AutomationRecord,
) -> Result<crate::automation::Automation, String> {
    Ok(crate::automation::Automation {
        id: record.id,
        name: record.name,
        enabled: record.enabled,
        workspace_dir: record.workspace_dir,
        trigger: decode_json(&record.trigger_json, "trigger")?,
        action: decode_json(&record.action_json, "action")?,
        sinks: decode_json(&record.sinks_json, "sinks")?,
    })
}

fn state_record(state: &AutomationState) -> smelt_store::AutomationStateRecord {
    smelt_store::AutomationStateRecord {
        automation_id: state.automation_id.clone(),
        next_run_at: state.next_run_at,
        last_run_id: state.last_run_id.clone(),
    }
}

fn state_from_record(record: smelt_store::AutomationStateRecord) -> AutomationState {
    AutomationState {
        automation_id: record.automation_id,
        next_run_at: record.next_run_at,
        last_run_id: record.last_run_id,
    }
}

fn run_record(run: &AutomationRun) -> Result<smelt_store::AutomationRunRecord, String> {
    Ok(smelt_store::AutomationRunRecord {
        id: run.id.clone(),
        automation_id: run.automation_id.clone(),
        source: run_source_name(run.source).to_string(),
        status: run_status_name(run.status).to_string(),
        created_at: run.created_at,
        scheduled_for: run.scheduled_for,
        started_at: run.started_at,
        delivery_attempt_at: run.delivery_attempt_at,
        delivery_attempts: i64::from(run.delivery_attempts),
        finished_at: run.finished_at,
        session_id: run.session_id.clone(),
        provider_session_id: run.provider_session_id.clone(),
        output: run.output.clone(),
        error: run.error.clone(),
        runtime_released_at: run.runtime_released_at,
        context_json: encode_json(&run.context)?,
        error_code: run.error_code.map(run_failure_name),
    })
}

fn run_from_record(record: smelt_store::AutomationRunRecord) -> Result<AutomationRun, String> {
    Ok(AutomationRun {
        id: record.id,
        automation_id: record.automation_id,
        context: decode_json(&record.context_json, "context")?,
        source: run_source_from_name(&record.source)?,
        scheduled_for: record.scheduled_for,
        status: run_status_from_name(&record.status)?,
        created_at: record.created_at,
        started_at: record.started_at,
        delivery_attempt_at: record.delivery_attempt_at,
        delivery_attempts: u32::try_from(record.delivery_attempts.max(0)).unwrap_or(u32::MAX),
        finished_at: record.finished_at,
        session_id: record.session_id,
        provider_session_id: record.provider_session_id,
        output: record.output,
        error_code: record.error_code.as_deref().map(run_failure_from_name),
        error: record.error,
        runtime_released_at: record.runtime_released_at,
    })
}

/// 原因种类按线上的代码存；不认识的（比这个运行时新的库）读成 `Other`，界面只说细节。
fn run_failure_name(failure: AutomationRunFailure) -> String {
    match serde_json::to_value(failure) {
        Ok(serde_json::Value::String(name)) => name,
        _ => unreachable!("AutomationRunFailure 序列化成字符串"),
    }
}

fn run_failure_from_name(name: &str) -> AutomationRunFailure {
    serde_json::from_value(serde_json::Value::String(name.to_string()))
        .unwrap_or(AutomationRunFailure::Other)
}

/// 点开 Run 详情时读 SQLite 里的正文；直播投影不带这些字段。
pub fn load_run(run_id: &str) -> Option<AutomationRun> {
    let run_id = run_id.trim();
    if run_id.is_empty() {
        return None;
    }
    let store = crate::sqlite_state::default_sqlite_store().ok()?;
    run_from_record(store.automation_run(run_id).ok()??).ok()
}

fn run_source_name(source: AutomationRunSource) -> &'static str {
    match source {
        AutomationRunSource::Manual => "manual",
        AutomationRunSource::Scheduled => "scheduled",
        AutomationRunSource::Webhook => "webhook",
        AutomationRunSource::Event => "event",
    }
}

fn run_source_from_name(name: &str) -> Result<AutomationRunSource, String> {
    match name {
        "manual" => Ok(AutomationRunSource::Manual),
        "scheduled" => Ok(AutomationRunSource::Scheduled),
        "webhook" => Ok(AutomationRunSource::Webhook),
        "event" => Ok(AutomationRunSource::Event),
        other => Err(format!("unknown run source: {other}")),
    }
}

fn run_status_name(status: AutomationRunStatus) -> &'static str {
    match status {
        AutomationRunStatus::Starting => "starting",
        AutomationRunStatus::Queued => "queued",
        AutomationRunStatus::Dispatching => "dispatching",
        AutomationRunStatus::Running => "running",
        AutomationRunStatus::AwaitingApproval => "awaiting_approval",
        AutomationRunStatus::WaitingForUser => "waiting_for_user",
        AutomationRunStatus::Completed => "completed",
        AutomationRunStatus::Failed => "failed",
        AutomationRunStatus::Cancelled => "cancelled",
        AutomationRunStatus::Skipped => "skipped",
    }
}

fn run_status_from_name(name: &str) -> Result<AutomationRunStatus, String> {
    match name {
        "starting" => Ok(AutomationRunStatus::Starting),
        "queued" => Ok(AutomationRunStatus::Queued),
        "dispatching" => Ok(AutomationRunStatus::Dispatching),
        "running" => Ok(AutomationRunStatus::Running),
        "awaiting_approval" => Ok(AutomationRunStatus::AwaitingApproval),
        "waiting_for_user" => Ok(AutomationRunStatus::WaitingForUser),
        "completed" => Ok(AutomationRunStatus::Completed),
        "failed" => Ok(AutomationRunStatus::Failed),
        "cancelled" => Ok(AutomationRunStatus::Cancelled),
        "skipped" => Ok(AutomationRunStatus::Skipped),
        other => Err(format!("unknown run status: {other}")),
    }
}

fn encode_json<T: serde::Serialize>(value: &T) -> Result<Vec<u8>, String> {
    serde_json::to_vec(value).map_err(|error| error.to_string())
}

fn decode_json<T: serde::de::DeserializeOwned>(raw: &[u8], field: &str) -> Result<T, String> {
    serde_json::from_slice(raw)
        .map_err(|error| format!("couldn't parse the automation {field}: {error}"))
}

fn bind_agent_execution(
    file: &mut AutomationFile,
    run_id: &str,
    execution: &AgentExecutionDefinition,
    workspaces: Option<&WorkspaceRoots>,
) -> Result<(), String> {
    let run = file
        .runs
        .iter_mut()
        .find(|run| run.id == run_id)
        .ok_or_else(|| format!("the run doesn't exist: {run_id}"))?;
    bind_run_context(run, execution, workspaces);
    Ok(())
}

/// 固化这次运行的智能体快照；定义之后再改，不影响已经排上的运行。
fn bind_run_context(
    run: &mut AutomationRun,
    execution: &AgentExecutionDefinition,
    workspaces: Option<&WorkspaceRoots>,
) {
    let space = workspaces.and_then(|roots| roots.agent_space(&execution.definition.id));
    run.context.agent_definition_name = Some(execution.definition.name.clone());
    run.context.engine_kind_id = Some(execution.kind.id().to_string());
    run.context.agent_instructions = Some(build_automation_run_instructions(
        &execution.definition,
        space.as_deref(),
    ));
}

fn refresh_schedule_states<Tz>(file: &mut AutomationFile, now: DateTime<Tz>, timezone_changed: bool)
where
    Tz: TimeZone,
{
    for automation in file.automations.clone() {
        let existing = file
            .state_for(&automation.id)
            .and_then(|state| state.next_run_at);
        let calendar_schedule = automation.trigger.has_calendar_schedule();
        let next_run_at = if !automation.enabled {
            None
        } else if let Some(when) = automation.trigger.next_after(now.clone()) {
            if existing.is_none() || timezone_changed && calendar_schedule {
                Some(when.timestamp())
            } else {
                existing
            }
        } else {
            None
        };
        if let Some(state) = file.state_for_mut(&automation.id) {
            state.next_run_at = next_run_at;
        } else {
            file.states.push(AutomationState {
                automation_id: automation.id,
                next_run_at,
                last_run_id: None,
            });
        }
    }
}

pub fn local_timezone_fingerprint() -> String {
    if let Ok(zone) = iana_time_zone::get_timezone() {
        return format!("iana:{zone}");
    }
    let now = Local::now();
    [0_i64, 90, 180, 270]
        .into_iter()
        .map(|days| {
            let sample = now + Duration::days(days);
            format!(
                "{}:{}",
                sample.offset().fix().local_minus_utc(),
                sample.format("%Z")
            )
        })
        .collect::<Vec<_>>()
        .join("|")
}

/// 载入后补齐：库还没有身份就生成一个，按当前时间和时区重算调度，裁掉超出上限的历史。
fn normalize_loaded_file<Tz>(
    file: &mut AutomationFile,
    now: DateTime<Tz>,
    timezone_fingerprint: &str,
) where
    Tz: TimeZone,
{
    if file.store_id.is_empty() {
        file.store_id = uuid::Uuid::new_v4().to_string();
    }
    let timezone_changed = file.timezone_fingerprint != timezone_fingerprint;
    refresh_schedule_states(file, now, timezone_changed);
    file.timezone_fingerprint = timezone_fingerprint.to_string();
    prune_runs(file);
}

fn bounded_text(mut value: String, max_bytes: usize) -> Option<String> {
    if value.trim().is_empty() {
        return None;
    }
    if value.len() > max_bytes {
        let mut end = max_bytes;
        while !value.is_char_boundary(end) {
            end -= 1;
        }
        value.truncate(end);
        value.push_str("\n...[truncated]");
    }
    Some(value)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::agent_definition::AgentDefinition;
    use crate::agent_kind::ConversationAgentKind;
    use crate::automation::{
        Automation, AutomationRunContext, AutomationRunSource, AutomationSchedule,
        AutomationTrigger,
    };
    use chrono::{TimeZone, Utc};
    use chrono_tz::America::New_York;
    use std::path::Path;

    fn automation() -> Automation {
        Automation {
            id: "automation-1".into(),
            name: "Report".into(),
            enabled: true,
            workspace_dir: Some(std::env::temp_dir().to_string_lossy().into_owned()),
            trigger: AutomationTrigger::schedule(AutomationSchedule::EveryMinutes { minutes: 10 }),
            action: crate::automation::AutomationAction::Agent {
                agent_definition_id: "agent-1".into(),
                prompt: Some("Run".into()),
            },
            sinks: Vec::new(),
        }
    }

    fn open_store(root: &Path) -> smelt_store::Store {
        smelt_store::Store::open_or_create(root.join(smelt_store::DATABASE_FILE_NAME)).unwrap()
    }

    /// 把一整份写进空库：和空的一份比，所有行都是新的。
    fn seed_rows(root: &Path, file: &AutomationFile) {
        let empty = AutomationFile {
            store_id: String::new(),
            ..Default::default()
        };
        open_store(root)
            .apply_automation_change(&row_change(&empty, file).unwrap())
            .unwrap();
    }

    fn persisted_file(root: &Path) -> AutomationFile {
        file_from_rows(open_store(root).automation_rows().unwrap()).unwrap()
    }

    /// 行的先后由库的排序决定，比内容时两边按同样的键排好。
    fn sorted(mut file: AutomationFile) -> AutomationFile {
        file.states
            .sort_by(|left, right| left.automation_id.cmp(&right.automation_id));
        file.runs
            .sort_by(|left, right| (left.created_at, &left.id).cmp(&(right.created_at, &right.id)));
        file
    }

    #[test]
    fn owner_rolls_back_a_failed_persist() {
        let temp = tempfile::tempdir().unwrap();
        std::fs::create_dir(temp.path().join(smelt_store::DATABASE_FILE_NAME)).unwrap();
        let mut owner = AutomationOwner::load_in(
            Some(temp.path().to_path_buf()),
            Utc::now(),
            "UTC".to_string(),
        );
        assert!(owner.snapshot().store_error.is_some());
        let result = owner.apply(
            AutomationCommand::Upsert {
                automation: Box::new(automation()),
            },
            Utc::now(),
        );
        assert!(result.is_err());
        assert!(owner.snapshot().automations.is_empty());
        assert_eq!(owner.snapshot().revision, 0);
    }

    #[test]
    fn a_new_store_keeps_the_identity_it_generated() {
        let temp = tempfile::tempdir().unwrap();
        let first = AutomationOwner::load_in(Some(temp.path().into()), Utc::now(), "UTC".into());
        let snapshot = first.snapshot();
        assert!(snapshot.store_error.is_none());
        assert!(!snapshot.store_id.is_empty());
        assert!(snapshot.automations.is_empty());
        drop(first);

        let again = AutomationOwner::load_in(Some(temp.path().into()), Utc::now(), "UTC".into());
        assert_eq!(again.snapshot().store_id, snapshot.store_id);
        assert_eq!(again.snapshot().revision, snapshot.revision, "没变化就不写");
    }

    #[test]
    fn agent_automation_works_inside_its_agent_space() {
        let temp = tempfile::tempdir().unwrap();
        let home = temp.path().to_path_buf();
        let space = temp.path().join("agents").join("agent-1");
        let workspace_root = space.join("automations");
        let mut owner = AutomationOwner::load_in(Some(home), Utc::now(), "UTC".to_string());
        let missing_workspace = automation_workspace_path(&workspace_root, "missing");
        assert!(
            owner
                .apply(
                    AutomationCommand::SetEnabled {
                        automation_id: "missing".into(),
                        enabled: true,
                    },
                    Utc::now(),
                )
                .is_err()
        );
        assert!(!missing_workspace.exists());

        // 换智能体前的托管目录（客户端原样带回来的）认得出是托管的，换成现在这位的。
        let stale = automation_workspace_path(
            &temp
                .path()
                .join("agents")
                .join("old-agent")
                .join("automations"),
            "automation-1",
        );
        let mut definition = automation();
        definition.workspace_dir = stale.to_str().map(str::to_owned);

        owner
            .apply(
                AutomationCommand::Upsert {
                    automation: Box::new(definition),
                },
                Utc::now(),
            )
            .unwrap();

        let workspace = owner.snapshot().automations[0]
            .workspace_dir
            .clone()
            .unwrap();
        let workspace = PathBuf::from(workspace);
        assert!(workspace.starts_with(&workspace_root));
        assert!(workspace.is_dir());
        assert_eq!(
            workspace,
            automation_workspace_path(&workspace_root, "automation-1")
        );
        assert!(!stale.exists());

        std::fs::remove_dir_all(&workspace).unwrap();
        let applied = owner
            .apply(
                AutomationCommand::SetEnabled {
                    automation_id: "automation-1".into(),
                    enabled: true,
                },
                Utc::now(),
            )
            .unwrap();
        assert!(!applied.changed);
        assert!(workspace.is_dir());
        assert_eq!(
            owner.snapshot().automations[0].workspace_dir.as_deref(),
            workspace.to_str()
        );

        let execution = AgentExecutionDefinition {
            definition: AgentDefinition {
                id: "agent-1".into(),
                name: "Agent".into(),
                description: String::new(),
                engine_kind_id: ConversationAgentKind::Pi.id().into(),
                prompt: "Instructions".into(),
                plugins: Vec::new(),
                context_folders: vec!["/work/reports".into()],
                context_links: Vec::new(),
                ..Default::default()
            },
            kind: ConversationAgentKind::Pi,
            launch: ConversationAgentKind::Pi.default_launch(),
        };
        let run = owner
            .run_once_with_execution("automation-1".into(), Utc::now(), &execution)
            .unwrap()
            .result
            .run()
            .unwrap();
        assert_eq!(run.context.cwd, workspace.to_str().unwrap());
        let instructions = run.context.agent_instructions.unwrap();
        assert!(instructions.starts_with("Instructions"), "{instructions}");
        assert!(instructions.contains("/work/reports"), "{instructions}");
        assert!(
            instructions.contains(space.to_str().unwrap()),
            "{instructions}"
        );
    }

    #[test]
    fn shell_automation_keeps_a_managed_workspace() {
        let temp = tempfile::tempdir().unwrap();
        let mut owner = AutomationOwner::load_in(
            Some(temp.path().to_path_buf()),
            Utc::now(),
            "UTC".to_string(),
        );
        let mut definition = automation();
        definition.workspace_dir = None;
        definition.action = crate::automation::AutomationAction::shell("true");

        owner
            .apply(
                AutomationCommand::Upsert {
                    automation: Box::new(definition),
                },
                Utc::now(),
            )
            .unwrap();

        let expected = automation_workspace_path(
            &temp.path().join("workspaces").join("automations"),
            "automation-1",
        );
        assert_eq!(
            owner.snapshot().automations[0].workspace_dir.as_deref(),
            expected.to_str()
        );
        assert!(expected.is_dir());
    }

    #[test]
    fn startup_moves_an_agent_workspace_into_its_agent_space() {
        let temp = tempfile::tempdir().unwrap();
        let legacy = automation_workspace_path(
            &temp.path().join("workspaces").join("automations"),
            "automation-1",
        );
        std::fs::create_dir_all(&legacy).unwrap();
        std::fs::write(legacy.join("report.md"), "yesterday").unwrap();
        let mut file = AutomationFile {
            timezone_fingerprint: "UTC".to_string(),
            ..Default::default()
        };
        let mut definition = automation();
        definition.workspace_dir = legacy.to_str().map(str::to_owned);
        file.automations.push(definition);
        seed_rows(temp.path(), &file);

        let owner = AutomationOwner::load_in(
            Some(temp.path().to_path_buf()),
            Utc::now(),
            "UTC".to_string(),
        );

        let moved = automation_workspace_path(
            &temp
                .path()
                .join("agents")
                .join("agent-1")
                .join("automations"),
            "automation-1",
        );
        assert_eq!(
            owner.snapshot().automations[0].workspace_dir.as_deref(),
            moved.to_str()
        );
        assert_eq!(
            std::fs::read_to_string(moved.join("report.md")).unwrap(),
            "yesterday"
        );
        assert!(!legacy.exists());
    }

    #[test]
    fn a_chosen_workspace_is_kept_as_is() {
        let temp = tempfile::tempdir().unwrap();
        let home = temp.path().to_path_buf();
        let chosen = temp.path().join("repo");
        std::fs::create_dir_all(&chosen).unwrap();
        let chosen = chosen.to_str().unwrap().to_string();
        let mut owner = AutomationOwner::load_in(Some(home.clone()), Utc::now(), "UTC".to_string());
        let mut definition = automation();
        definition.workspace_dir = Some(chosen.clone());
        owner
            .apply(
                AutomationCommand::Upsert {
                    automation: Box::new(definition.clone()),
                },
                Utc::now(),
            )
            .unwrap();
        assert_eq!(
            owner.snapshot().automations[0].workspace_dir.as_deref(),
            Some(chosen.as_str())
        );
        // 托管目录没建出来。
        assert!(!temp.path().join("agents").exists());

        // 重启照样用它。
        let owner = AutomationOwner::load_in(Some(home), Utc::now(), "UTC".to_string());
        assert_eq!(
            owner.snapshot().automations[0].workspace_dir.as_deref(),
            Some(chosen.as_str())
        );

        // 选的目录不在了：保存时就报出来。
        let mut owner = owner;
        definition.workspace_dir = Some(temp.path().join("gone").to_string_lossy().into_owned());
        assert!(
            owner
                .apply(
                    AutomationCommand::Upsert {
                        automation: Box::new(definition.clone()),
                    },
                    Utc::now(),
                )
                .is_err()
        );

        // 改回默认就用托管目录。
        definition.workspace_dir = None;
        owner
            .apply(
                AutomationCommand::Upsert {
                    automation: Box::new(definition),
                },
                Utc::now(),
            )
            .unwrap();
        let managed = automation_workspace_path(
            &temp
                .path()
                .join("agents")
                .join("agent-1")
                .join("automations"),
            "automation-1",
        );
        assert_eq!(
            owner.snapshot().automations[0].workspace_dir.as_deref(),
            managed.to_str()
        );
        assert!(managed.is_dir());
    }

    #[cfg(unix)]
    #[test]
    fn owner_rejects_a_symlinked_managed_workspace() {
        use std::os::unix::fs::symlink;

        let temp = tempfile::tempdir().unwrap();
        let home = temp.path().to_path_buf();
        let workspace_root = temp
            .path()
            .join("agents")
            .join("agent-1")
            .join("automations");
        std::fs::create_dir_all(&workspace_root).unwrap();
        let outside = temp.path().join("outside");
        std::fs::create_dir(&outside).unwrap();
        symlink(
            &outside,
            automation_workspace_path(&workspace_root, "automation-1"),
        )
        .unwrap();
        let mut owner = AutomationOwner::load_in(Some(home), Utc::now(), "UTC".to_string());

        let error = owner
            .apply(
                AutomationCommand::Upsert {
                    automation: Box::new(Automation {
                        workspace_dir: None,
                        ..automation()
                    }),
                },
                Utc::now(),
            )
            .unwrap_err();

        assert!(error.to_string().contains("isn't a directory"), "{error}");
        assert!(owner.snapshot().automations.is_empty());
    }

    #[test]
    fn startup_recomputes_calendar_cursor_when_timezone_changes() {
        let now = New_York.with_ymd_and_hms(2026, 3, 7, 10, 0, 0).unwrap();
        let mut file = AutomationFile::default();
        let mut daily = automation();
        daily.trigger = AutomationTrigger::schedule(AutomationSchedule::Daily {
            hour: 9,
            minute: 35,
        });
        file.automations.push(daily);
        file.states.push(AutomationState {
            automation_id: "automation-1".into(),
            next_run_at: Some(1),
            last_run_id: None,
        });
        file.timezone_fingerprint = "old-zone".into();

        normalize_loaded_file(&mut file, now, "new-zone");

        let next = New_York
            .timestamp_opt(file.states[0].next_run_at.unwrap(), 0)
            .single()
            .unwrap();
        assert_eq!(next.date_naive().to_string(), "2026-03-08");
        assert_eq!(next.time().format("%H:%M").to_string(), "09:35");
        assert_eq!(next.offset().to_string(), "EDT");
    }

    #[test]
    fn timezone_change_does_not_rebase_interval_cursor() {
        let now = New_York.with_ymd_and_hms(2026, 3, 7, 10, 0, 0).unwrap();
        let mut file = AutomationFile::default();
        file.automations.push(automation());
        file.states.push(AutomationState {
            automation_id: "automation-1".into(),
            next_run_at: Some(1_800_000_000),
            last_run_id: None,
        });
        file.timezone_fingerprint = "old-zone".into();

        normalize_loaded_file(&mut file, now, "new-zone");

        assert_eq!(file.states[0].next_run_at, Some(1_800_000_000));
    }

    #[test]
    fn concurrent_manual_claims_have_exactly_one_winner() {
        let temp = tempfile::tempdir().unwrap();
        let mut definition = automation();
        definition.workspace_dir = Some(temp.path().to_string_lossy().into_owned());
        let mut owner = AutomationOwner::in_memory();
        owner
            .apply(
                AutomationCommand::Upsert {
                    automation: Box::new(definition),
                },
                Utc::now(),
            )
            .unwrap();
        let owner = std::sync::Arc::new(std::sync::Mutex::new(owner));
        let execution = AgentExecutionDefinition {
            definition: AgentDefinition {
                id: "agent-1".into(),
                name: "Agent".into(),
                description: String::new(),
                engine_kind_id: ConversationAgentKind::Pi.id().into(),
                prompt: "Follow the rules".into(),
                plugins: Vec::new(),
                context_folders: Vec::new(),
                context_links: Vec::new(),
                ..Default::default()
            },
            kind: ConversationAgentKind::Pi,
            launch: ConversationAgentKind::Pi.default_launch(),
        };
        let barrier = std::sync::Arc::new(std::sync::Barrier::new(3));
        let mut handles = Vec::new();
        for _ in 0..2 {
            let owner = std::sync::Arc::clone(&owner);
            let execution = execution.clone();
            let barrier = std::sync::Arc::clone(&barrier);
            handles.push(std::thread::spawn(move || {
                barrier.wait();
                owner.lock().unwrap().run_once_with_execution(
                    "automation-1".into(),
                    Utc::now(),
                    &execution,
                )
            }));
        }
        barrier.wait();
        let results = handles
            .into_iter()
            .map(|handle| handle.join().unwrap())
            .collect::<Vec<_>>();

        assert_eq!(results.iter().filter(|result| result.is_ok()).count(), 1);
        assert_eq!(results.iter().filter(|result| result.is_err()).count(), 1);
        let snapshot = owner.lock().unwrap().snapshot();
        assert_eq!(snapshot.runs.len(), 1);
        assert_eq!(snapshot.runs[0].status, AutomationRunStatus::Starting);
        assert_eq!(
            snapshot.runs[0].context.agent_definition_name.as_deref(),
            Some("Agent")
        );
    }

    #[test]
    fn delivery_attempts_are_persisted_when_a_dispatch_is_deferred() {
        let mut owner = AutomationOwner::in_memory();
        owner
            .apply(
                AutomationCommand::Upsert {
                    automation: Box::new(automation()),
                },
                Utc::now(),
            )
            .unwrap();
        let execution = AgentExecutionDefinition {
            definition: AgentDefinition {
                id: "agent-1".into(),
                name: "Agent".into(),
                description: String::new(),
                engine_kind_id: ConversationAgentKind::Pi.id().into(),
                prompt: "Follow the rules".into(),
                plugins: Vec::new(),
                context_folders: Vec::new(),
                context_links: Vec::new(),
                ..Default::default()
            },
            kind: ConversationAgentKind::Pi,
            launch: ConversationAgentKind::Pi.default_launch(),
        };
        let run = owner
            .run_once_with_execution("automation-1".into(), Utc::now(), &execution)
            .unwrap()
            .result
            .run()
            .unwrap();
        owner
            .bind_run_session(&run.id, "session-1".into(), 100)
            .unwrap();
        owner
            .mark_run_status(&run.id, AutomationRunStatus::Dispatching, None, 100)
            .unwrap();
        owner.defer_run_delivery(&run.id, 101).unwrap();

        let snapshot = owner.snapshot();
        let run = &snapshot.runs[0];
        assert_eq!(run.status, AutomationRunStatus::Queued);
        assert_eq!(run.delivery_attempts, 1);
        assert_eq!(run.delivery_attempt_at, Some(101));
    }

    #[test]
    fn terminal_history_is_bounded_per_automation() {
        let mut file = AutomationFile::default();
        file.automations.push(automation());
        for index in 0..(crate::automation::MAX_RUNS_PER_AUTOMATION + 10) {
            file.runs.push(AutomationRun {
                id: format!("run-{index}"),
                automation_id: "automation-1".into(),
                context: AutomationRunContext {
                    automation_name: "Report".into(),
                    action: crate::automation::AutomationAction::Agent {
                        agent_definition_id: "agent-1".into(),
                        prompt: Some("Run".into()),
                    },
                    cwd: "/tmp".into(),
                    trigger_payload: None,
                    prompt: Some("Run".into()),
                    agent_definition_name: Some("Agent".into()),
                    engine_kind_id: Some("pi".into()),
                    agent_instructions: Some("Be useful".into()),
                },
                source: AutomationRunSource::Manual,
                scheduled_for: None,
                status: AutomationRunStatus::Completed,
                created_at: index as i64,
                started_at: Some(index as i64),
                delivery_attempt_at: Some(index as i64),
                delivery_attempts: 1,
                finished_at: Some(index as i64),
                session_id: None,
                provider_session_id: None,
                output: None,
                error_code: None,
                error: None,
                runtime_released_at: Some(index as i64),
            });
        }
        prune_runs(&mut file);
        assert_eq!(file.runs.len(), crate::automation::MAX_RUNS_PER_AUTOMATION);
        assert!(file.runs.iter().all(|run| run.created_at >= 10));
    }

    #[test]
    fn recover_if_locked_reloads_after_the_store_becomes_openable() {
        let temp = tempfile::tempdir().unwrap();
        let home = temp.path().to_path_buf();
        let database = temp.path().join(smelt_store::DATABASE_FILE_NAME);
        std::fs::create_dir(&database).unwrap();

        let mut owner = AutomationOwner::load_in(Some(home), Utc::now(), "UTC".to_string());
        assert!(owner.snapshot().store_error.is_some());
        assert!(
            owner
                .apply(
                    AutomationCommand::Upsert {
                        automation: Box::new(automation()),
                    },
                    Utc::now(),
                )
                .is_err()
        );

        std::fs::remove_dir(&database).unwrap();
        assert!(owner.recover_if_locked(Utc::now(), "UTC".to_string()));
        assert!(owner.snapshot().store_error.is_none());
        owner
            .apply(
                AutomationCommand::Upsert {
                    automation: Box::new(automation()),
                },
                Utc::now(),
            )
            .unwrap();
        assert_eq!(owner.snapshot().automations.len(), 1);
        assert_eq!(persisted_file(temp.path()).automations.len(), 1);
    }

    #[test]
    fn persisted_runs_keep_transcripts_in_sqlite_and_drop_them_with_the_automation() {
        let temp = tempfile::tempdir().unwrap();
        let home = temp.path().to_path_buf();
        let mut owner = AutomationOwner::load_in(Some(home), Utc::now(), "UTC".to_string());
        owner
            .apply(
                AutomationCommand::Upsert {
                    automation: Box::new(automation()),
                },
                Utc::now(),
            )
            .unwrap();
        let execution = AgentExecutionDefinition {
            definition: AgentDefinition {
                id: "agent-1".into(),
                name: "Agent".into(),
                description: String::new(),
                engine_kind_id: ConversationAgentKind::Pi.id().into(),
                prompt: "Instructions".into(),
                plugins: Vec::new(),
                context_folders: Vec::new(),
                context_links: Vec::new(),
                ..Default::default()
            },
            kind: ConversationAgentKind::Pi,
            launch: ConversationAgentKind::Pi.default_launch(),
        };
        let run = owner
            .run_once_with_execution("automation-1".into(), Utc::now(), &execution)
            .unwrap()
            .result
            .run()
            .unwrap();
        owner
            .save_run_transcript(&run.id, &[AcpEntry::User("完整对话".into())])
            .unwrap();
        let store =
            smelt_store::Store::open_or_create(temp.path().join(smelt_store::DATABASE_FILE_NAME))
                .unwrap();
        assert!(crate::automation_transcript::load_run_transcript_on(&store, &run.id).is_some());

        owner
            .finish_run(
                &run.id,
                AutomationRunStatus::Completed,
                Some("ok".into()),
                None,
                None,
                None,
                Utc::now().timestamp(),
            )
            .unwrap();
        owner
            .apply(
                AutomationCommand::Delete {
                    automation_id: "automation-1".into(),
                },
                Utc::now(),
            )
            .unwrap();
        let store =
            smelt_store::Store::open_or_create(temp.path().join(smelt_store::DATABASE_FILE_NAME))
                .unwrap();
        assert!(crate::automation_transcript::load_run_transcript_on(&store, &run.id).is_none());
    }

    #[test]
    fn in_memory_owner_does_not_write_transcripts() {
        let mut owner = AutomationOwner::in_memory();
        owner
            .apply(
                AutomationCommand::Upsert {
                    automation: Box::new(automation()),
                },
                Utc::now(),
            )
            .unwrap();
        let execution = AgentExecutionDefinition {
            definition: AgentDefinition {
                id: "agent-1".into(),
                name: "Agent".into(),
                description: String::new(),
                engine_kind_id: ConversationAgentKind::Pi.id().into(),
                prompt: "Instructions".into(),
                plugins: Vec::new(),
                context_folders: Vec::new(),
                context_links: Vec::new(),
                ..Default::default()
            },
            kind: ConversationAgentKind::Pi,
            launch: ConversationAgentKind::Pi.default_launch(),
        };
        let run = owner
            .run_once_with_execution("automation-1".into(), Utc::now(), &execution)
            .unwrap()
            .result
            .run()
            .unwrap();
        owner
            .save_run_transcript(&run.id, &[AcpEntry::User("should not persist".into())])
            .unwrap();
        assert!(owner.store.is_none());
    }

    fn pi_execution() -> AgentExecutionDefinition {
        AgentExecutionDefinition {
            definition: AgentDefinition {
                id: "agent-1".into(),
                name: "Agent".into(),
                engine_kind_id: ConversationAgentKind::Pi.id().into(),
                prompt: "Follow the rules".into(),
                ..Default::default()
            },
            kind: ConversationAgentKind::Pi,
            launch: ConversationAgentKind::Pi.default_launch(),
        }
    }

    fn upsert(owner: &mut AutomationOwner, automation: Automation) {
        owner
            .apply(
                AutomationCommand::Upsert {
                    automation: Box::new(automation),
                },
                Utc::now(),
            )
            .unwrap();
    }

    #[test]
    fn reloaded_rows_match_memory_after_every_change() {
        let temp = tempfile::tempdir().unwrap();
        let mut owner =
            AutomationOwner::load_in(Some(temp.path().to_path_buf()), Utc::now(), "UTC".into());
        let matches_disk = |owner: &AutomationOwner, step: &str| {
            assert_eq!(
                sorted(persisted_file(temp.path())),
                sorted(owner.snapshot()),
                "{step}"
            );
        };
        matches_disk(&owner, "startup");

        upsert(&mut owner, automation());
        let mut other = automation();
        other.id = "automation-2".into();
        other.name = "Other".into();
        upsert(&mut owner, other);
        matches_disk(&owner, "upsert");

        let run = owner
            .run_once_with_execution("automation-1".into(), Utc::now(), &pi_execution())
            .unwrap()
            .result
            .run()
            .unwrap();
        matches_disk(&owner, "run once");
        owner
            .bind_run_session(&run.id, "session-1".into(), 100)
            .unwrap();
        owner
            .mark_run_status(
                &run.id,
                AutomationRunStatus::Running,
                Some("provider-1".into()),
                101,
            )
            .unwrap();
        matches_disk(&owner, "running");
        owner
            .finish_run(
                &run.id,
                AutomationRunStatus::Completed,
                Some("done".into()),
                None,
                None,
                None,
                102,
            )
            .unwrap();
        owner.mark_runtime_released(&run.id, 103).unwrap();
        matches_disk(&owner, "finished");

        owner
            .apply(
                AutomationCommand::SetEnabled {
                    automation_id: "automation-1".into(),
                    enabled: false,
                },
                Utc::now(),
            )
            .unwrap();
        owner
            .apply(
                AutomationCommand::Delete {
                    automation_id: "automation-2".into(),
                },
                Utc::now(),
            )
            .unwrap();
        matches_disk(&owner, "disable and delete");
    }

    #[test]
    fn a_change_leaves_rows_it_did_not_touch() {
        let temp = tempfile::tempdir().unwrap();
        let mut owner =
            AutomationOwner::load_in(Some(temp.path().to_path_buf()), Utc::now(), "UTC".into());
        upsert(&mut owner, automation());
        let mut other = automation();
        other.id = "automation-2".into();
        upsert(&mut owner, other);
        rusqlite::Connection::open(temp.path().join(smelt_store::DATABASE_FILE_NAME))
            .unwrap()
            .execute(
                "UPDATE automation SET name = 'Renamed elsewhere' WHERE id = 'automation-2'",
                [],
            )
            .unwrap();

        owner
            .apply(
                AutomationCommand::SetEnabled {
                    automation_id: "automation-1".into(),
                    enabled: false,
                },
                Utc::now(),
            )
            .unwrap();

        let stored = open_store(temp.path()).automations().unwrap();
        assert!(!stored[0].enabled);
        assert_eq!(stored[1].name, "Renamed elsewhere", "没动的行不写回");
    }
}
