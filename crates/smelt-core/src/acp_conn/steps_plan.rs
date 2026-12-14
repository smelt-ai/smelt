//! Antigravity `update_steps` 工具调用到 ACP `Plan` 的转换。
//!
//! `agy acp` 目前把步骤清单作为普通工具调用（`kind: "other"`、`title: "Run update_steps"`、
//! `rawInput.steps`）下发，而不发标准的 `SessionUpdate::Plan`。在连接层把它转成
//! `ConversationEvent::Plan`，既能复用桌面端/移动端已有的可折叠步骤条展示，又避免对话
//! 正文里刷出一排「Run update_steps」工具卡片。

use std::collections::HashSet;

use agent_client_protocol::v1::schema::{
    Implementation, Plan, PlanEntry, PlanEntryPriority, PlanEntryStatus, ToolCall, ToolCallStatus,
    ToolCallUpdate, ToolKind,
};

/// agy 1.5 在 `initialize` 的 `agentInfo.name` 里报的名字。按 agent 自报的身份认，不按启动
/// 命令猜：路径、包装脚本里带别家的名字很常见。
const ANTIGRAVITY_AGENT_NAME: &str = "Antigravity ACP Server";

pub(super) fn sends_steps_as_tool_calls(agent: Option<&Implementation>) -> bool {
    agent.is_some_and(|agent| agent.name == ANTIGRAVITY_AGENT_NAME)
}

/// `tracked` 的软上限：长会话超过该条数时清空已跟踪 ID，避免无界增长。
const MAX_TRACKED_TOOLS: usize = 1024;

#[derive(Debug, Clone, PartialEq)]
pub(super) enum StepsPlanDecision {
    Plan(Plan),
    Suppress,
    PassThrough,
}

#[derive(Default)]
pub(super) struct StepsPlanTranslator {
    tracked: HashSet<String>,
}

impl StepsPlanTranslator {
    pub(super) fn intercept_tool_call(
        &mut self,
        call: &ToolCall,
        is_top_level: bool,
    ) -> StepsPlanDecision {
        if !is_top_level || !is_update_steps_tool(Some(call.kind), Some(&call.title)) {
            return StepsPlanDecision::PassThrough;
        }
        // 即使收到的就是 Completed（如 session/load 重放），也记下 id，防止后续重复的
        // tool_call_update 因找不到原卡片而在正文里漏出一张空工具卡。
        self.track_id(call.tool_call_id.to_string());
        if call.status != ToolCallStatus::Failed
            && let Some(plan) = call.raw_input.as_ref().and_then(plan_from_update_steps)
        {
            return StepsPlanDecision::Plan(plan);
        }
        StepsPlanDecision::Suppress
    }

    pub(super) fn intercept_tool_call_update(
        &mut self,
        update: &ToolCallUpdate,
        is_top_level: bool,
    ) -> StepsPlanDecision {
        let id = update.tool_call_id.to_string();
        let recognized = self.tracked.contains(&id)
            || (is_top_level
                && is_update_steps_tool(update.fields.kind, update.fields.title.as_deref()));
        if !recognized {
            return StepsPlanDecision::PassThrough;
        }
        self.track_id(id);
        if update.fields.status != Some(ToolCallStatus::Failed)
            && let Some(plan) = update
                .fields
                .raw_input
                .as_ref()
                .and_then(plan_from_update_steps)
        {
            return StepsPlanDecision::Plan(plan);
        }
        StepsPlanDecision::Suppress
    }

    fn track_id(&mut self, id: String) {
        if !self.tracked.contains(&id) && self.tracked.len() >= MAX_TRACKED_TOOLS {
            self.tracked.clear();
        }
        self.tracked.insert(id);
    }
}

fn is_update_steps_tool(kind: Option<ToolKind>, title: Option<&str>) -> bool {
    if kind.is_some_and(|kind| kind != ToolKind::Other) {
        return false;
    }
    title.is_some_and(|title| {
        matches!(
            title.trim().to_ascii_lowercase().as_str(),
            "update_steps" | "run update_steps"
        )
    })
}

fn plan_from_update_steps(raw_input: &serde_json::Value) -> Option<Plan> {
    let steps = raw_input.get("steps")?.as_array()?;
    if steps.is_empty() {
        return Some(Plan::new(Vec::new()));
    }
    let entries: Vec<PlanEntry> = steps
        .iter()
        .filter_map(|step| {
            let title = step
                .get("title")
                .and_then(serde_json::Value::as_str)?
                .trim();
            if title.is_empty() {
                return None;
            }
            // agy 的状态是 pending / in_progress / done / skipped / failed；ACP v1 只有三种，
            // skipped、failed 都没做成，不能打勾。
            let status = match step.get("status").and_then(serde_json::Value::as_str) {
                Some("done") => PlanEntryStatus::Completed,
                Some("in_progress") => PlanEntryStatus::InProgress,
                _ => PlanEntryStatus::Pending,
            };
            Some(PlanEntry::new(title, PlanEntryPriority::Medium, status))
        })
        .collect();
    if entries.is_empty() {
        return None;
    }
    Some(Plan::new(entries))
}

#[cfg(test)]
mod tests {
    use super::*;
    use agent_client_protocol::v1::schema::ToolCallUpdateFields;
    use serde_json::json;

    fn steps_raw_input() -> serde_json::Value {
        json!({
            "steps": [
                {"status": "done", "title": "Check hooks"},
                {"status": "in_progress", "title": "Wire ACP plan"},
                {"status": "pending", "title": "Run tests"},
                {"status": "skipped", "title": "Optional task"},
                {"status": "failed", "title": "Broken step"}
            ]
        })
    }

    #[test]
    fn converts_replayed_completed_update_steps_call_to_plan() {
        let mut translator = StepsPlanTranslator::default();
        let call = ToolCall::new("call_1", "Run update_steps")
            .kind(ToolKind::Other)
            .status(ToolCallStatus::Completed)
            .raw_input(steps_raw_input());

        let decision = translator.intercept_tool_call(&call, true);
        let StepsPlanDecision::Plan(plan) = decision else {
            panic!("expected Plan, got {decision:?}");
        };
        let summary: Vec<(&str, &PlanEntryStatus)> = plan
            .entries
            .iter()
            .map(|entry| (entry.content.as_str(), &entry.status))
            .collect();
        assert_eq!(
            summary,
            vec![
                ("Check hooks", &PlanEntryStatus::Completed),
                ("Wire ACP plan", &PlanEntryStatus::InProgress),
                ("Run tests", &PlanEntryStatus::Pending),
                ("Optional task", &PlanEntryStatus::Pending),
                ("Broken step", &PlanEntryStatus::Pending),
            ]
        );
    }

    #[test]
    fn suppresses_trailing_update_without_raw_input_after_live_call() {
        let mut translator = StepsPlanTranslator::default();
        let live_call = ToolCall::new("call_2", "Run update_steps")
            .kind(ToolKind::Other)
            .status(ToolCallStatus::InProgress)
            .raw_input(json!({
                "steps": [{"status": "in_progress", "title": "First step"}]
            }));
        assert!(matches!(
            translator.intercept_tool_call(&live_call, true),
            StepsPlanDecision::Plan(_)
        ));

        let trailing_update = ToolCallUpdate::new(
            "call_2",
            ToolCallUpdateFields::new().status(ToolCallStatus::Completed),
        );
        assert_eq!(
            translator.intercept_tool_call_update(&trailing_update, true),
            StepsPlanDecision::Suppress
        );
    }

    #[test]
    fn extracts_plan_from_update_when_initial_call_lacked_raw_input() {
        let mut translator = StepsPlanTranslator::default();
        let initial = ToolCall::new("call_3", "update_steps")
            .kind(ToolKind::Other)
            .status(ToolCallStatus::InProgress);
        assert_eq!(
            translator.intercept_tool_call(&initial, true),
            StepsPlanDecision::Suppress
        );

        let update = ToolCallUpdate::new(
            "call_3",
            ToolCallUpdateFields::new()
                .status(ToolCallStatus::Completed)
                .raw_input(json!({
                    "steps": [{"status": "done", "title": "Finished step"}]
                })),
        );
        let StepsPlanDecision::Plan(plan) = translator.intercept_tool_call_update(&update, true)
        else {
            panic!("expected Plan from update");
        };
        assert_eq!(plan.entries.len(), 1);
        assert_eq!(plan.entries[0].content, "Finished step");
        assert_eq!(plan.entries[0].status, PlanEntryStatus::Completed);
    }

    #[test]
    fn failed_empty_and_malformed_steps_behave_safely() {
        let mut translator = StepsPlanTranslator::default();
        let failed = ToolCall::new("call_fail", "Run update_steps")
            .kind(ToolKind::Other)
            .status(ToolCallStatus::Failed)
            .raw_input(steps_raw_input());
        assert_eq!(
            translator.intercept_tool_call(&failed, true),
            StepsPlanDecision::Suppress
        );

        let cleared = ToolCall::new("call_empty", "Run update_steps")
            .kind(ToolKind::Other)
            .status(ToolCallStatus::Completed)
            .raw_input(json!({"steps": []}));
        let StepsPlanDecision::Plan(empty_plan) = translator.intercept_tool_call(&cleared, true)
        else {
            panic!("expected empty Plan to clear steps");
        };
        assert!(empty_plan.entries.is_empty());

        let malformed = ToolCall::new("call_bad", "Run update_steps")
            .kind(ToolKind::Other)
            .status(ToolCallStatus::Completed)
            .raw_input(json!({"steps": [{"status": "done", "title": "   "}]}));
        assert_eq!(
            translator.intercept_tool_call(&malformed, true),
            StepsPlanDecision::Suppress
        );
    }

    #[test]
    fn ignores_subagents_and_unrelated_tools() {
        let mut translator = StepsPlanTranslator::default();
        let subagent_steps = ToolCall::new("call_sub", "Run update_steps")
            .kind(ToolKind::Other)
            .status(ToolCallStatus::Completed)
            .raw_input(steps_raw_input());
        assert_eq!(
            translator.intercept_tool_call(&subagent_steps, false),
            StepsPlanDecision::PassThrough
        );

        let execute_tool = ToolCall::new("call_exec", "Run update_steps")
            .kind(ToolKind::Execute)
            .status(ToolCallStatus::Completed)
            .raw_input(steps_raw_input());
        assert_eq!(
            translator.intercept_tool_call(&execute_tool, true),
            StepsPlanDecision::PassThrough
        );

        let read_tool = ToolCall::new("call_read", "File src/main.rs")
            .kind(ToolKind::Read)
            .status(ToolCallStatus::Completed);
        assert_eq!(
            translator.intercept_tool_call(&read_tool, true),
            StepsPlanDecision::PassThrough
        );
    }
}
