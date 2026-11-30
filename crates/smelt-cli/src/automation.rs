//! `smelt automation …`：自动化的增删改查、手动运行和运行记录。

use crate::{OnOff, control, fail, json_id, respond, usage};
use clap::{Args, Subcommand};
use rust_i18n::t;
use smelt_model::automation::{
    Automation, AutomationAction, AutomationCommand as ModelAutomationCommand, AutomationRun,
    AutomationSchedule, AutomationSink, AutomationTrigger, EventIngress, SCHEDULE_ALL_DAYS_MASK,
    SCHEDULE_DAY_FRI, SCHEDULE_DAY_MON, SCHEDULE_DAY_SAT, SCHEDULE_DAY_SUN, SCHEDULE_DAY_THU,
    SCHEDULE_DAY_TUE, SCHEDULE_DAY_WED, SCHEDULE_WEEKDAYS_MASK, redact_automation_credentials,
    validate_event_filter,
};
use smelt_model::control_api::{
    AgentDefinitionIdParams, AutomationGet, AutomationList, AutomationRunDetail,
    AutomationRunDetailParams,
};
use smelt_runtime_client::protocol::control::EmptyParams;

#[derive(Subcommand, Debug)]
pub(crate) enum AutomationCommand {
    /// List automations
    List,
    /// Show one automation
    Get {
        /// Automation id
        id: String,
    },
    /// Create a new automation
    Create(AutomationCreateArgs),
    /// Update an existing automation
    Update(AutomationUpdateArgs),
    /// Enable an automation
    Enable {
        /// Automation id
        id: String,
    },
    /// Disable an automation
    Disable {
        /// Automation id
        id: String,
    },
    /// Run an automation once immediately
    Run {
        /// Automation id
        id: String,
    },
    /// Cancel a running automation run
    Cancel {
        /// Run id
        run_id: String,
    },
    /// Delete an automation
    Delete {
        /// Automation id
        id: String,
    },
    /// List recent automation runs
    Runs(RunsArgs),
    /// Show output and transcript of one run
    #[command(name = "run-log")]
    RunLog {
        /// Run id
        run_id: String,
    },
}

#[derive(Args, Debug, PartialEq, Eq)]
pub(crate) struct RunsArgs {
    /// Optional automation id to filter by
    automation_id: Option<String>,
    /// Maximum number of runs to return
    #[arg(long, default_value_t = 20, value_parser = parse_positive_limit)]
    limit: usize,
}

#[derive(Args, Debug)]
pub(crate) struct AutomationCreateArgs {
    #[arg(long)]
    name: Option<String>,
    #[arg(long)]
    agent: Option<String>,
    #[arg(long)]
    prompt: Option<String>,
    #[arg(long)]
    shell: Option<String>,
    #[command(flatten)]
    triggers: TriggerArgs,
    #[arg(long, value_enum)]
    notify: Option<OnOff>,
}

#[derive(Args, Debug)]
pub(crate) struct AutomationUpdateArgs {
    /// Automation id
    id: String,
    #[arg(long)]
    name: Option<String>,
    #[arg(long)]
    agent: Option<String>,
    #[arg(long)]
    prompt: Option<String>,
    #[arg(long)]
    shell: Option<String>,
    #[command(flatten)]
    triggers: TriggerArgs,
    /// Remove all schedule triggers
    #[arg(long = "no-schedule")]
    no_schedule: bool,
    /// Remove webhook triggers
    #[arg(long = "no-webhook")]
    no_webhook: bool,
    /// Remove event triggers
    #[arg(long = "no-event")]
    no_event: bool,
    #[arg(long, value_enum)]
    notify: Option<OnOff>,
}

#[derive(Clone, Debug)]
struct EventFilterArg(Option<String>);

#[derive(Args, Debug, Default)]
struct TriggerRawArgs {
    /// Run every N minutes
    #[arg(long = "every-minutes", value_name = "N", value_parser = parse_every_minutes)]
    every_minutes: Vec<AutomationSchedule>,
    /// Run every N hours
    #[arg(long = "every-hours", value_name = "N", value_parser = parse_every_hours)]
    every_hours: Vec<AutomationSchedule>,
    /// Run daily at HH:MM
    #[arg(long = "daily", value_name = "HH:MM", value_parser = parse_daily)]
    daily: Vec<AutomationSchedule>,
    /// Run weekly, e.g. mon,wed,fri@09:30
    #[arg(long = "weekly", value_name = "DAYS@HH:MM", value_parser = parse_weekly)]
    weekly: Vec<AutomationSchedule>,
    /// Run periodically inside a daily window, e.g. 30@09:00-18:00@weekdays
    #[arg(long = "during", value_name = "SPEC", value_parser = parse_during)]
    during: Vec<AutomationSchedule>,
    /// Enable (or keep existing) webhook trigger
    #[arg(long)]
    webhook: bool,
    /// Subscribe to an event bus topic
    #[arg(long = "event", value_name = "TOPIC", value_parser = parse_event_topic)]
    event: Vec<String>,
    /// Attach a JSON filter object to the preceding --event
    #[arg(long = "event-filter", value_name = "JSON", value_parser = parse_event_filter)]
    event_filter: Vec<EventFilterArg>,
}

/// 保留多个定时项在命令行中的先后顺序，以及 `--event-filter` 与前一个 `--event` 的配对关系。
#[derive(Debug, Default)]
pub(crate) struct TriggerArgs {
    schedules: Vec<AutomationSchedule>,
    events: Vec<EventIngress>,
    webhook: bool,
}

impl clap::FromArgMatches for TriggerArgs {
    fn from_arg_matches(matches: &clap::ArgMatches) -> Result<Self, clap::Error> {
        let mut out = Self::default();
        out.update_from_arg_matches(matches)?;
        Ok(out)
    }

    fn update_from_arg_matches(&mut self, matches: &clap::ArgMatches) -> Result<(), clap::Error> {
        let mut schedules: Vec<(usize, AutomationSchedule)> = Vec::new();
        for id in ["every_minutes", "every_hours", "daily", "weekly", "during"] {
            if let (Some(indices), Some(values)) = (
                matches.indices_of(id),
                matches.get_many::<AutomationSchedule>(id),
            ) {
                schedules.extend(indices.zip(values.cloned()));
            }
        }
        schedules.sort_by_key(|(index, _)| *index);
        self.schedules = schedules
            .into_iter()
            .map(|(_, schedule)| schedule)
            .collect();

        enum EventToken {
            Topic(String),
            Filter(Option<String>),
        }
        let mut tokens: Vec<(usize, EventToken)> = Vec::new();
        if let (Some(indices), Some(topics)) = (
            matches.indices_of("event"),
            matches.get_many::<String>("event"),
        ) {
            tokens.extend(indices.zip(topics.cloned().map(EventToken::Topic)));
        }
        if let (Some(indices), Some(filters)) = (
            matches.indices_of("event_filter"),
            matches.get_many::<EventFilterArg>("event_filter"),
        ) {
            tokens.extend(indices.zip(filters.cloned().map(|filter| EventToken::Filter(filter.0))));
        }
        tokens.sort_by_key(|(index, _)| *index);

        let mut events = Vec::new();
        for (_, token) in tokens {
            match token {
                EventToken::Topic(topic) => events.push(EventIngress {
                    topic,
                    filter: None,
                }),
                EventToken::Filter(filter) => {
                    let Some(event) = events.last_mut() else {
                        return Err(clap::Error::raw(
                            clap::error::ErrorKind::ValueValidation,
                            format!("{}\n", t!("automation.event_filter_order")),
                        ));
                    };
                    event.filter = filter;
                }
            }
        }
        self.events = events;
        self.webhook = matches.get_flag("webhook");
        Ok(())
    }
}

impl clap::Args for TriggerArgs {
    fn augment_args(cmd: clap::Command) -> clap::Command {
        TriggerRawArgs::augment_args(cmd)
    }

    fn augment_args_for_update(cmd: clap::Command) -> clap::Command {
        TriggerRawArgs::augment_args_for_update(cmd)
    }
}

impl AutomationUpdateArgs {
    fn has_any_change(&self) -> bool {
        self.name.is_some()
            || self.agent.is_some()
            || self.prompt.is_some()
            || self.shell.is_some()
            || !self.triggers.schedules.is_empty()
            || !self.triggers.events.is_empty()
            || self.triggers.webhook
            || self.no_schedule
            || self.no_webhook
            || self.no_event
            || self.notify.is_some()
    }
}

pub(crate) fn run(command: AutomationCommand) -> i32 {
    match command {
        AutomationCommand::List => respond(
            control::<AutomationList>(EmptyParams::default())
                .map(|result| serde_json::json!({ "automations": result.automations })),
        ),
        AutomationCommand::Get { id } => respond(load(&id)),
        AutomationCommand::Create(args) => match create_from(args) {
            Ok(automation) => respond(upsert(automation)),
            Err(message) => usage(&message),
        },
        AutomationCommand::Update(args) => {
            if let Err(message) = validate_update_args(&args) {
                return usage(&message);
            }
            let current = match load(&args.id) {
                Ok(automation) => automation,
                Err(error) => return fail(&error),
            };
            match apply_update(current, args) {
                Ok(automation) => respond(upsert(automation)),
                Err(message) => usage(&message),
            }
        }
        AutomationCommand::Enable { id } => respond(submit(ModelAutomationCommand::SetEnabled {
            automation_id: id,
            enabled: true,
        })),
        AutomationCommand::Disable { id } => respond(submit(ModelAutomationCommand::SetEnabled {
            automation_id: id,
            enabled: false,
        })),
        AutomationCommand::Run { id } => respond(submit(ModelAutomationCommand::RunOnce {
            automation_id: id,
        })),
        AutomationCommand::Cancel { run_id } => {
            respond(submit(ModelAutomationCommand::CancelRun { run_id }))
        }
        AutomationCommand::Delete { id } => respond(
            submit(ModelAutomationCommand::Delete {
                automation_id: id.clone(),
            })
            .map(|_| json_id(&id)),
        ),
        AutomationCommand::Runs(args) => {
            respond(list_runs(args.automation_id.as_deref(), args.limit))
        }
        AutomationCommand::RunLog { run_id } => {
            respond(control::<AutomationRunDetail>(AutomationRunDetailParams {
                run_id,
                include_archived_run: true,
                entry_version: smelt_model::acp_chat::ACP_ENTRY_VERSION,
            }))
        }
    }
}

/// 运行时给的是去掉 webhook 令牌的投影；提交回去时运行时按位置换回真令牌。
fn load(id: &str) -> Result<Automation, String> {
    control::<AutomationGet>(AgentDefinitionIdParams { id: id.to_string() })
        .map(|result| result.automation)
}

fn upsert(automation: Automation) -> Result<serde_json::Value, String> {
    submit(ModelAutomationCommand::Upsert {
        automation: Box::new(automation),
    })
}

fn submit(command: ModelAutomationCommand) -> Result<serde_json::Value, String> {
    let (result, snapshot) =
        smelt_client::session_ops::submit_automation_command(&crate::runtime(), &command)?;
    let snapshot = redact_automation_credentials(snapshot);
    Ok(serde_json::json!({
        "result": result,
        "automations": snapshot.automations,
    }))
}

fn list_runs(automation_id: Option<&str>, limit: usize) -> Result<serde_json::Value, String> {
    let snapshot = smelt_client::session_ops::automations_snapshot(&crate::runtime())?;
    Ok(serde_json::json!({ "runs": recent_runs(snapshot.runs, automation_id, limit) }))
}

/// 新的在前。
fn recent_runs(
    mut runs: Vec<AutomationRun>,
    automation_id: Option<&str>,
    limit: usize,
) -> Vec<AutomationRun> {
    runs.retain(|run| automation_id.is_none_or(|id| run.automation_id == id));
    runs.sort_by_key(|run| std::cmp::Reverse(run.created_at));
    runs.truncate(limit);
    runs
}

fn create_from(args: AutomationCreateArgs) -> Result<Automation, String> {
    let name = args
        .name
        .filter(|name| !name.trim().is_empty())
        .ok_or_else(|| t!("automation.name_missing").into_owned())?;
    let action = automation_action(args.agent, args.shell, args.prompt)?;
    let mut trigger = AutomationTrigger {
        schedules: args.triggers.schedules,
        webhooks: Vec::new(),
        events: args.triggers.events,
    };
    if args.triggers.webhook {
        trigger = trigger.with_webhook_secret(new_webhook_secret());
    }
    if is_untriggered(&trigger) {
        return Err(t!("automation.trigger_missing").into_owned());
    }
    Ok(Automation {
        id: uuid::Uuid::new_v4().to_string(),
        name,
        enabled: true,
        workspace_dir: None,
        trigger,
        action,
        sinks: notify_sinks(Vec::new(), args.notify.map(bool::from)),
    })
}

fn validate_update_args(args: &AutomationUpdateArgs) -> Result<(), String> {
    if !args.has_any_change() {
        return Err(t!("automation.update_empty").into_owned());
    }
    if args.no_schedule && !args.triggers.schedules.is_empty() {
        return Err(t!(
            "automation.conflict",
            given = "--every-minutes/--every-hours/--daily/--weekly/--during",
            removal = "--no-schedule"
        )
        .into_owned());
    }
    if args.no_webhook && args.triggers.webhook {
        return Err(t!(
            "automation.conflict",
            given = "--webhook",
            removal = "--no-webhook"
        )
        .into_owned());
    }
    if args.no_event && !args.triggers.events.is_empty() {
        return Err(t!(
            "automation.conflict",
            given = "--event",
            removal = "--no-event"
        )
        .into_owned());
    }
    Ok(())
}

/// 只改写了的那几项。触发条件按类别合并：给了定时就整组换掉定时，webhook 和事件不动；
/// `--webhook` 已经有了就保留原来的地址（换令牌等于让对方的调用全部失效）。
fn apply_update(
    mut automation: Automation,
    args: AutomationUpdateArgs,
) -> Result<Automation, String> {
    validate_update_args(&args)?;
    if let Some(name) = args.name.filter(|name| !name.trim().is_empty()) {
        automation.name = name;
    }
    if args.agent.is_some() || args.shell.is_some() {
        let current_agent = automation.agent_definition_id().map(str::to_string);
        let current_prompt = automation.prompt().map(str::to_string);
        // 换成 Shell 时不沿用原来的智能体。
        let agent = args
            .agent
            .or(current_agent.filter(|_| args.shell.is_none()));
        automation.action = automation_action(agent, args.shell, args.prompt.or(current_prompt))?;
    } else if let Some(prompt) = args.prompt {
        match &mut automation.action {
            AutomationAction::Agent { prompt: slot, .. } => *slot = Some(prompt),
            AutomationAction::Shell { .. } => {
                return Err(t!("automation.shell_prompt").into_owned());
            }
        }
    }

    let trigger = &mut automation.trigger;
    if args.no_schedule || !args.triggers.schedules.is_empty() {
        trigger.schedules = args.triggers.schedules;
    }
    if args.no_webhook {
        trigger.webhooks.clear();
    } else if args.triggers.webhook && trigger.webhooks.is_empty() {
        *trigger = std::mem::take(trigger).with_webhook_secret(new_webhook_secret());
    }
    if args.no_event || !args.triggers.events.is_empty() {
        trigger.events = args.triggers.events;
    }
    if is_untriggered(trigger) {
        return Err(t!("automation.trigger_all_removed").into_owned());
    }

    automation.sinks = notify_sinks(
        std::mem::take(&mut automation.sinks),
        args.notify.map(bool::from),
    );
    Ok(automation)
}

fn is_untriggered(trigger: &AutomationTrigger) -> bool {
    trigger.schedules.is_empty() && trigger.webhooks.is_empty() && trigger.events.is_empty()
}

fn new_webhook_secret() -> String {
    uuid::Uuid::new_v4().to_string()
}

/// 空列表沿用应用通知（见 `AutomationNotify::from_sinks`）。打开时已有的「仅失败时」留着。
fn notify_sinks(mut sinks: Vec<AutomationSink>, notify: Option<bool>) -> Vec<AutomationSink> {
    match notify {
        None => sinks,
        Some(false) => vec![AutomationSink::Off],
        Some(true) => {
            sinks.retain(|sink| !sink.is_off());
            if !sinks.iter().any(AutomationSink::is_local) {
                sinks.push(AutomationSink::local());
            }
            sinks
        }
    }
}

fn automation_action(
    agent: Option<String>,
    shell: Option<String>,
    prompt: Option<String>,
) -> Result<AutomationAction, String> {
    match (agent, shell) {
        (Some(agent_id), None) => Ok(AutomationAction::agent(agent_id, prompt)),
        (None, Some(command)) => Ok(AutomationAction::shell(command, Vec::new())),
        _ => Err(t!("automation.action_choice").into_owned()),
    }
}

fn parse_positive_limit(value: &str) -> Result<usize, String> {
    value
        .parse::<usize>()
        .ok()
        .filter(|limit| *limit > 0)
        .ok_or_else(|| t!("automation.positive", flag = "--limit").into_owned())
}

fn positive(flag: &str, value: &str) -> Result<u32, String> {
    value
        .parse::<u32>()
        .ok()
        .filter(|value| *value > 0)
        .ok_or_else(|| t!("automation.positive", flag = flag).into_owned())
}

fn validated_schedule(schedule: AutomationSchedule) -> Result<AutomationSchedule, String> {
    schedule.validate().map_err(|problem| problem.to_string())?;
    Ok(schedule)
}

fn parse_every_minutes(value: &str) -> Result<AutomationSchedule, String> {
    validated_schedule(AutomationSchedule::EveryMinutes {
        minutes: positive("--every-minutes", value)?,
    })
}

fn parse_every_hours(value: &str) -> Result<AutomationSchedule, String> {
    validated_schedule(AutomationSchedule::EveryHours {
        hours: positive("--every-hours", value)?,
    })
}

fn parse_daily(value: &str) -> Result<AutomationSchedule, String> {
    let (hour, minute) = parse_clock(value)?;
    validated_schedule(AutomationSchedule::Daily { hour, minute })
}

fn parse_event_topic(value: &str) -> Result<String, String> {
    let topic = value.trim();
    if topic.is_empty() {
        return Err(t!("automation.event_topic_missing").into_owned());
    }
    Ok(topic.to_string())
}

fn parse_event_filter(value: &str) -> Result<EventFilterArg, String> {
    validate_event_filter(Some(value))
        .map(EventFilterArg)
        .map_err(|problem| problem.to_string())
}

fn parse_clock(value: &str) -> Result<(u8, u8), String> {
    let invalid = || t!("automation.clock_format", value = value).into_owned();
    let (hour, minute) = value.trim().split_once(':').ok_or_else(invalid)?;
    let hour = hour.parse::<u8>().map_err(|_| invalid())?;
    let minute = minute.parse::<u8>().map_err(|_| invalid())?;
    if hour > 23 || minute > 59 {
        return Err(t!("automation.clock_range").into_owned());
    }
    Ok((hour, minute))
}

/// `mon,wed,fri@09:30`
fn parse_weekly(value: &str) -> Result<AutomationSchedule, String> {
    let (days, clock) = value
        .split_once('@')
        .ok_or_else(|| t!("automation.weekly_format").into_owned())?;
    let (hour, minute) = parse_clock(clock)?;
    validated_schedule(AutomationSchedule::Weekly {
        days: parse_days(days)?,
        hour,
        minute,
    })
}

/// `30@09:00-18:00` 或 `30@09:00-18:00@weekdays`：时段内每 30 分钟一次，不写星期就是每天。
fn parse_during(value: &str) -> Result<AutomationSchedule, String> {
    let format = || t!("automation.during_format").into_owned();
    let mut parts = value.splitn(3, '@');
    let minutes = parts.next().unwrap_or_default();
    let window = parts.next().ok_or_else(format)?;
    let days = match parts.next() {
        Some(days) => parse_days(days)?,
        None => SCHEDULE_ALL_DAYS_MASK,
    };
    let (start, end) = window.split_once('-').ok_or_else(format)?;
    let (start_hour, start_minute) = parse_clock(start)?;
    let (end_hour, end_minute) = parse_clock(end)?;
    validated_schedule(AutomationSchedule::During {
        minutes: positive("--during", minutes)?,
        days,
        start_hour,
        start_minute,
        end_hour,
        end_minute,
    })
}

fn parse_days(value: &str) -> Result<u8, String> {
    let mut days = 0;
    for day in value
        .split(',')
        .map(str::trim)
        .filter(|day| !day.is_empty())
    {
        days |= match day.to_ascii_lowercase().as_str() {
            "mon" => SCHEDULE_DAY_MON,
            "tue" => SCHEDULE_DAY_TUE,
            "wed" => SCHEDULE_DAY_WED,
            "thu" => SCHEDULE_DAY_THU,
            "fri" => SCHEDULE_DAY_FRI,
            "sat" => SCHEDULE_DAY_SAT,
            "sun" => SCHEDULE_DAY_SUN,
            "weekdays" => SCHEDULE_WEEKDAYS_MASK,
            "weekend" => SCHEDULE_DAY_SAT | SCHEDULE_DAY_SUN,
            "everyday" => SCHEDULE_ALL_DAYS_MASK,
            other => {
                return Err(t!("automation.unknown_day", day = other).into_owned());
            }
        };
    }
    if days == 0 {
        return Err(t!("automation.no_days").into_owned());
    }
    Ok(days)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::test_parse;
    use smelt_model::automation::{AutomationNotify, WebhookIngress};

    fn create(list: &[&str]) -> Result<Automation, String> {
        let mut argv = vec!["smelt", "automation", "create"];
        argv.extend_from_slice(list);
        match test_parse(&argv)? {
            crate::Command::Automation {
                command: AutomationCommand::Create(args),
            } => create_from(args),
            other => panic!("unexpected command: {other:?}"),
        }
    }

    fn update(automation: &Automation, list: &[&str]) -> Result<Automation, String> {
        let mut argv = vec!["smelt", "automation", "update", "auto-1"];
        argv.extend_from_slice(list);
        match test_parse(&argv)? {
            crate::Command::Automation {
                command: AutomationCommand::Update(args),
            } => apply_update(automation.clone(), args),
            other => panic!("unexpected command: {other:?}"),
        }
    }

    fn parse_runs(list: &[&str]) -> Result<RunsArgs, String> {
        let mut argv = vec!["smelt", "automation", "runs"];
        argv.extend_from_slice(list);
        match test_parse(&argv)? {
            crate::Command::Automation {
                command: AutomationCommand::Runs(args),
            } => Ok(args),
            other => panic!("unexpected command: {other:?}"),
        }
    }

    /// 运行时给 CLI 的投影：令牌位是占位，提交回去时按位置换回。
    fn daily_with_webhook() -> Automation {
        let mut automation = create(&[
            "--name",
            "日报",
            "--agent",
            "writer",
            "--prompt",
            "写日报",
            "--daily",
            "09:30",
            "--event",
            "feishu.message",
        ])
        .unwrap();
        automation.trigger.webhooks = vec![WebhookIngress {
            endpoint: "<redacted>".into(),
            secret: None,
        }];
        automation
    }

    #[test]
    fn create_builds_a_hourly_agent_job() {
        let automation = create(&[
            "--name",
            "盯盘",
            "--agent",
            "writer",
            "--every-hours",
            "1",
            "--prompt",
            "看一下持仓",
        ])
        .unwrap();
        assert_eq!(automation.name, "盯盘");
        assert_eq!(automation.agent_definition_id(), Some("writer"));
        assert_eq!(automation.prompt(), Some("看一下持仓"));
        assert_eq!(
            automation.trigger.schedule_values(),
            &[AutomationSchedule::EveryHours { hours: 1 }]
        );
        assert!(automation.sinks.is_empty(), "不写 --notify 就沿用应用通知");
    }

    #[test]
    fn create_accepts_webhook_without_a_schedule() {
        let automation = create(&["--name", "外部", "--agent", "writer", "--webhook"]).unwrap();
        assert!(automation.trigger.webhook_token().is_some());
        assert!(automation.trigger.schedule_values().is_empty());
    }

    #[test]
    fn create_combines_triggers_and_preserves_order() {
        let automation = create(&[
            "--name=巡检",
            "--shell",
            "make check",
            "--weekly",
            "mon,fri@18:00",
            "--daily=09:00",
            "--event",
            "ci.done",
            "--event",
            "git.push",
            "--event-filter",
            r#"{"branch":"main"}"#,
            "--webhook",
        ])
        .unwrap();
        assert_eq!(
            automation.trigger.schedules,
            [
                AutomationSchedule::Weekly {
                    days: SCHEDULE_DAY_MON | SCHEDULE_DAY_FRI,
                    hour: 18,
                    minute: 0
                },
                AutomationSchedule::Daily { hour: 9, minute: 0 },
            ]
        );
        assert_eq!(automation.trigger.events.len(), 2);
        assert_eq!(automation.trigger.events[0].topic, "ci.done");
        assert_eq!(automation.trigger.events[0].filter, None);
        assert_eq!(automation.trigger.events[1].topic, "git.push");
        assert_eq!(
            automation.trigger.events[1].filter.as_deref(),
            Some(r#"{"branch":"main"}"#)
        );
        assert_eq!(automation.trigger.webhooks.len(), 1);

        assert!(create(&["--name", "空", "--agent", "writer"]).is_err());
        assert!(
            create(&[
                "--name",
                "x",
                "--agent",
                "w",
                "--no-webhook",
                "--daily",
                "09:00"
            ])
            .is_err()
        );
        assert!(create(&["--name", "x", "--agent", "w", "--event-filter", "{}"]).is_err());
        assert!(
            create(&[
                "--name",
                "x",
                "--agent",
                "w",
                "--event-filter",
                "{}",
                "--event",
                "a",
            ])
            .is_err()
        );
        assert!(
            create(&[
                "--name",
                "x",
                "--agent",
                "w",
                "--event",
                "a",
                "--event-filter",
                "[1]"
            ])
            .is_err()
        );
    }

    #[test]
    fn update_with_a_schedule_keeps_webhook_and_events() {
        let current = daily_with_webhook();
        let updated = update(&current, &["--daily", "10:00"]).unwrap();
        assert_eq!(
            updated.trigger.schedules,
            [AutomationSchedule::Daily {
                hour: 10,
                minute: 0
            }]
        );
        assert_eq!(
            updated.trigger.webhooks, current.trigger.webhooks,
            "webhook 原样交回，运行时按位置换回真令牌"
        );
        assert_eq!(updated.trigger.events, current.trigger.events);
    }

    #[test]
    fn update_webhook_keeps_the_existing_address() {
        let current = daily_with_webhook();
        let updated = update(&current, &["--webhook"]).unwrap();
        assert_eq!(updated.trigger, current.trigger, "已有 webhook 时不换令牌");

        let mut without = current.clone();
        without.trigger.webhooks.clear();
        let added = update(&without, &["--webhook"]).unwrap();
        assert!(added.trigger.webhook_token().is_some());
        assert_eq!(added.trigger.schedules, current.trigger.schedules);
    }

    #[test]
    fn update_removes_one_kind_of_trigger() {
        let current = daily_with_webhook();
        let updated = update(&current, &["--no-schedule"]).unwrap();
        assert!(updated.trigger.schedules.is_empty());
        assert_eq!(updated.trigger.webhooks, current.trigger.webhooks);

        let switched = update(
            &current,
            &["--no-event", "--no-webhook", "--every-hours", "2"],
        )
        .unwrap();
        assert_eq!(
            switched.trigger,
            AutomationTrigger::schedule(AutomationSchedule::EveryHours { hours: 2 })
        );

        assert!(
            update(&current, &["--no-schedule", "--no-webhook", "--no-event"]).is_err(),
            "不能把触发条件删光"
        );
        assert!(update(&current, &["--no-webhook", "--webhook"]).is_err());
        assert!(update(&current, &[]).is_err());
    }

    #[test]
    fn update_switching_to_shell_drops_the_agent() {
        let current = daily_with_webhook();
        let updated = update(&current, &["--shell", "echo hi"]).unwrap();
        assert_eq!(
            updated.action,
            AutomationAction::shell("echo hi", Vec::new())
        );
        assert!(update(&updated, &["--prompt", "x"]).is_err());
    }

    #[test]
    fn notify_flag_turns_app_notifications_on_or_off() {
        let current = daily_with_webhook();
        let off = update(&current, &["--notify", "off"]).unwrap();
        assert_eq!(off.sinks, [AutomationSink::Off]);
        let on = update(&off, &["--notify", "on"]).unwrap();
        assert_eq!(on.sinks, [AutomationSink::local()]);
        // 「仅失败时」打开着再 --notify on 不改成每次都弹。
        let mut failures = on.clone();
        failures.sinks = AutomationNotify::FailuresOnly.to_sinks();
        assert_eq!(
            update(&failures, &["--notify", "on"]).unwrap().notify(),
            AutomationNotify::FailuresOnly
        );
        assert_eq!(update(&on, &["--name", "改名"]).unwrap().sinks, on.sinks);
    }

    #[test]
    fn calendar_schedules_parse_days_and_windows() {
        assert_eq!(
            parse_weekly("weekdays@08:05").unwrap(),
            AutomationSchedule::Weekly {
                days: SCHEDULE_WEEKDAYS_MASK,
                hour: 8,
                minute: 5
            }
        );
        assert_eq!(
            parse_during("30@09:00-18:00").unwrap(),
            AutomationSchedule::During {
                minutes: 30,
                days: SCHEDULE_ALL_DAYS_MASK,
                start_hour: 9,
                start_minute: 0,
                end_hour: 18,
                end_minute: 0
            }
        );
        assert_eq!(
            parse_during("15@09:00-12:00@sat,sun").unwrap(),
            AutomationSchedule::During {
                minutes: 15,
                days: SCHEDULE_DAY_SAT | SCHEDULE_DAY_SUN,
                start_hour: 9,
                start_minute: 0,
                end_hour: 12,
                end_minute: 0
            }
        );
        assert!(parse_weekly("09:30").is_err());
        assert!(parse_weekly("someday@09:30").is_err());
        assert!(parse_during("30@09:00").is_err());
        assert!(parse_during("30@18:00-09:00").is_err(), "结束要晚于开始");
        assert!(parse_every_minutes("0").is_err());
        assert!(parse_daily("24:00").is_err());
    }

    #[test]
    fn runs_are_newest_first_and_filtered() {
        let run = |id: &str, automation_id: &str, created_at: i64| AutomationRun {
            id: id.into(),
            automation_id: automation_id.into(),
            context: smelt_model::automation::AutomationRunContext {
                automation_name: "a".into(),
                action: AutomationAction::shell("true", Vec::new()),
                cwd: "/tmp".into(),
                trigger_payload: None,
                prompt: None,
                agent_definition_name: None,
                engine_kind_id: None,
                agent_instructions: None,
            },
            source: smelt_model::automation::AutomationRunSource::Manual,
            scheduled_for: None,
            status: smelt_model::automation::AutomationRunStatus::Queued,
            created_at,
            started_at: None,
            delivery_attempt_at: None,
            delivery_attempts: 0,
            finished_at: None,
            session_id: None,
            provider_session_id: None,
            output: None,
            error_code: None,
            error: None,
            runtime_released_at: None,
        };
        let runs = vec![run("1", "a", 1), run("2", "b", 2), run("3", "a", 3)];
        let ids = |runs: Vec<AutomationRun>| runs.into_iter().map(|run| run.id).collect::<Vec<_>>();
        assert_eq!(ids(recent_runs(runs.clone(), Some("a"), 10)), ["3", "1"]);
        assert_eq!(ids(recent_runs(runs, None, 2)), ["3", "2"]);

        assert_eq!(
            parse_runs(&["a", "--limit", "5"]).unwrap(),
            RunsArgs {
                automation_id: Some("a".into()),
                limit: 5,
            }
        );
        assert_eq!(
            parse_runs(&["--limit=5", "a"]).unwrap(),
            RunsArgs {
                automation_id: Some("a".into()),
                limit: 5,
            }
        );
        assert!(parse_runs(&["--limit", "0"]).is_err());
        assert!(parse_runs(&["a", "b"]).is_err());
    }
}
