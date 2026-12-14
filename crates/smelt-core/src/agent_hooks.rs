//! Agent hook 安装、卸载与状态探测（`agent.hooks.*`）。
//!
//! 各家 Agent 的配置文件在运行时那台机器上（`~/.claude`、`~/.codex`……），读写都由
//! 运行时执行；客户端只拿状态、发安装 / 卸载请求。`smelt-notify` 由安装运行时的
//! 那一步放到 `~/.smelt/bin`，这里只引用它。

pub use smelt_model::agent_hooks::*;

type HookOperation = fn() -> Result<(), String>;

struct HookIntegration {
    label: &'static str,
    /// 这家 agent 的配置根目录（参数是用户主目录）。目录在才算本机装了它；
    /// 它的 hook 文件都写在这个目录里。
    home: fn(&std::path::Path) -> std::path::PathBuf,
    installed: fn() -> bool,
    install: HookOperation,
    uninstall: HookOperation,
}

/// smelt-notify 安装路径（与 package/安装脚本约定一致）。
pub fn smelt_notify_path() -> std::path::PathBuf {
    crate::agent_event::notify_executable_path()
}

fn claude_home(user_home: &std::path::Path) -> std::path::PathBuf {
    user_home.join(".claude")
}

fn grok_home(user_home: &std::path::Path) -> std::path::PathBuf {
    user_home.join(".grok")
}

fn copilot_home(user_home: &std::path::Path) -> std::path::PathBuf {
    user_home.join(".copilot")
}

fn codex_home(user_home: &std::path::Path) -> std::path::PathBuf {
    user_home.join(".codex")
}

/// Gemini CLI 也用 `~/.gemini`，`config` 子目录才是 Antigravity 自己的。
fn antigravity_home(user_home: &std::path::Path) -> std::path::PathBuf {
    user_home.join(".gemini").join("config")
}

fn cursor_home(user_home: &std::path::Path) -> std::path::PathBuf {
    user_home.join(".cursor")
}

fn kiro_home(user_home: &std::path::Path) -> std::path::PathBuf {
    user_home.join(".kiro")
}

/// 设了 `XDG_CONFIG_HOME` 就跟随它，和 OpenCode 自己找配置的方式一致。
fn opencode_home(user_home: &std::path::Path) -> std::path::PathBuf {
    std::env::var_os("XDG_CONFIG_HOME")
        .filter(|value| !value.is_empty())
        .map(std::path::PathBuf::from)
        .unwrap_or_else(|| user_home.join(".config"))
        .join("opencode")
}

fn claude_settings_path() -> Option<std::path::PathBuf> {
    dirs::home_dir().map(|h| claude_home(&h).join("settings.json"))
}

fn grok_hooks_path() -> Option<std::path::PathBuf> {
    dirs::home_dir().map(|h| grok_home(&h).join("hooks").join("smelt-notifications.json"))
}

/// Claude Code 认的回合事件。不要把 `StopCancelled` 放进来：那是 Grok 的中断事件，
/// 写进 `~/.claude/settings.json` 会在每次启动被跳过并弹出 Settings Warning。
const CLAUDE_HOOK_EVENTS: &[&str] = &[
    "SessionStart",
    "PreToolUse",
    "PostToolUse",
    "PostToolUseFailure",
    "PermissionRequest",
    "Notification",
    "UserPromptSubmit",
    "SubagentStart",
    "SubagentStop",
    "Stop",
    "StopFailure",
    "TeammateIdle",
    "SessionEnd",
];

/// Grok 在用户中断、拒绝权限或触达轮次上限时发 `StopCancelled`，不发 `Stop`。
const GROK_ONLY_HOOK_EVENTS: &[&str] = &["StopCancelled"];

const CODEX_HOOK_EVENTS: &[&str] = &[
    "SessionStart",
    "PreToolUse",
    "PostToolUse",
    "PermissionRequest",
    "UserPromptSubmit",
    "SubagentStart",
    "SubagentStop",
    "Stop",
    "SessionStop",
    "Notification",
    "SessionEnd",
];

const COPILOT_HOOK_EVENTS: &[&str] = &[
    "sessionStart",
    "sessionEnd",
    "userPromptSubmitted",
    "preToolUse",
    "postToolUse",
    "postToolUseFailure",
    "subagentStart",
    "subagentStop",
    "preCompact",
    "agentStop",
    "errorOccurred",
    "permissionRequest",
    "notification",
];

const COPILOT_LEGACY_HOOK_EVENTS: &[&str] = &[
    "SessionStart",
    "SessionEnd",
    "UserPromptSubmit",
    "PreToolUse",
    "PostToolUse",
    "PostToolUseFailure",
    "SubagentStart",
    "subagentStart",
    "SubagentStop",
    "PreCompact",
    "Stop",
    "ErrorOccurred",
    "PermissionRequest",
    "Notification",
];

/// Antigravity 的 PreToolUse hook 必须返回权限 decision，会改变用户原有审批策略，
/// 因此状态集成只订阅不会参与裁决的事件。PostToolUse 仍携带工具名、stepIdx 和错误。
pub(crate) const ANTIGRAVITY_HOOK_EVENTS: &[&str] =
    &["PreInvocation", "PostInvocation", "PostToolUse", "Stop"];
pub(crate) const ANTIGRAVITY_HOOK_NAME: &str = "smelt-status-notifications";

const CURSOR_HOOK_EVENTS: &[&str] = &[
    "sessionStart",
    "sessionEnd",
    "preToolUse",
    "postToolUse",
    "postToolUseFailure",
    "subagentStart",
    "subagentStop",
    "beforeSubmitPrompt",
    "stop",
];

// Kiro 的全局 hooks 只由 CLI v3 / IDE 1.0+ 读取。v2 没有不改变默认 agent
// 行为的全局注册点，因此设置页会明确标成 Kiro v3，避免“已安装但当前 CLI 不触发”。
const KIRO_HOOK_EVENTS: &[&str] = &[
    "SessionStart",
    "UserPromptSubmit",
    "PreToolUse",
    "PostToolUse",
    "Stop",
];

const OPENCODE_PLUGIN_MARKER: &str = "// Managed by Smelt agent notifications v1.";

fn copilot_hooks_path() -> Option<std::path::PathBuf> {
    dirs::home_dir().map(|h| copilot_home(&h).join("hooks").join("smelt.json"))
}

fn codex_hooks_path() -> Option<std::path::PathBuf> {
    dirs::home_dir().map(|h| codex_home(&h).join("hooks.json"))
}

fn antigravity_hooks_path() -> Option<std::path::PathBuf> {
    dirs::home_dir().map(|h| antigravity_home(&h).join("hooks.json"))
}

fn cursor_hooks_path() -> Option<std::path::PathBuf> {
    dirs::home_dir().map(|h| cursor_home(&h).join("hooks.json"))
}

fn kiro_hooks_path() -> Option<std::path::PathBuf> {
    dirs::home_dir().map(|h| kiro_home(&h).join("hooks").join("smelt-notifications.json"))
}

fn opencode_plugin_path() -> Option<std::path::PathBuf> {
    dirs::home_dir().map(|h| {
        opencode_home(&h)
            .join("plugins")
            .join("smelt-notifications.js")
    })
}

fn provider_hook_command(provider: &str, event: &str) -> String {
    format_hook_command(
        &smelt_notify_path().to_string_lossy(),
        provider,
        event,
        cfg!(windows),
    )
}

fn format_hook_command(notify_path: &str, provider: &str, event: &str, windows: bool) -> String {
    if windows {
        // Windows 上 Antigravity/Cursor 等通过 `cmd /c` 调 hook，Claude/Copilot 可能走 Git Bash，
        // Codex 走 PowerShell：统一用正斜杠；不含空白、控制符和 shell 元字符时（含常规中文用户名）
        // 不加引号，三者通吃；需要加引号时 Codex 用 PowerShell `& "..."` 调用运算符，其余用 `"..."`。
        let normalized = notify_path.replace('\\', "/");
        if !windows_path_needs_quoting(&normalized) {
            return format!("{normalized} --provider {provider} --event {event}");
        }
        if provider == "codex" {
            return format!("& \"{normalized}\" --provider {provider} --event {event}");
        }
        return format!("\"{normalized}\" --provider {provider} --event {event}");
    }
    format!(
        "{} --provider {provider} --event {event}",
        shell_words::quote(notify_path)
    )
}

fn windows_path_needs_quoting(path: &str) -> bool {
    path.is_empty()
        || path.chars().any(|ch| {
            ch.is_whitespace()
                || ch.is_control()
                || matches!(
                    ch,
                    '\'' | '"'
                        | '&'
                        | '|'
                        | '<'
                        | '>'
                        | '('
                        | ')'
                        | '^'
                        | '%'
                        | '!'
                        | '$'
                        | '`'
                        | ';'
                        | ','
                        | '='
                        | '@'
                        | '#'
                        | '*'
                        | '?'
                        | '['
                        | ']'
                        | '{'
                        | '}'
                        | '~'
                )
        })
}

fn executable_is_smelt_notify(word: &str) -> bool {
    word.rsplit(['/', '\\']).next().is_some_and(|name| {
        name.eq_ignore_ascii_case("smelt-notify") || name.eq_ignore_ascii_case("smelt-notify.exe")
    })
}

fn is_env_assignment(word: &str) -> bool {
    let Some((name, _)) = word.split_once('=') else {
        return false;
    };
    !name.is_empty()
        && name
            .chars()
            .all(|ch| ch == '_' || ch.is_ascii_alphanumeric())
}

fn first_raw_windows_executable(command: &str) -> Option<&str> {
    let mut rest = command.trim_start();
    if let Some(after_amp) = rest.strip_prefix('&')
        && after_amp.starts_with(char::is_whitespace)
    {
        rest = after_amp.trim_start();
    } else {
        loop {
            let end = rest.find(char::is_whitespace).unwrap_or(rest.len());
            let token = &rest[..end];
            if is_env_assignment(token) {
                rest = rest[end..].trim_start();
            } else {
                break;
            }
        }
    }
    if rest.is_empty() {
        return None;
    }
    if let Some(quote) = rest.chars().next().filter(|ch| matches!(ch, '"' | '\'')) {
        let after = &rest[quote.len_utf8()..];
        let end = after.find(quote)?;
        return Some(&after[..end]);
    }
    let end = rest.find(char::is_whitespace).unwrap_or(rest.len());
    Some(&rest[..end])
}

pub(crate) fn command_uses_smelt_notify(command: &str) -> bool {
    if let Ok(words) = shell_words::split(command) {
        let found = if words.first().map(String::as_str) == Some("&") {
            words.get(1).map(String::as_str)
        } else {
            words
                .iter()
                .find(|word| !is_env_assignment(word))
                .map(String::as_str)
        };
        if found.is_some_and(executable_is_smelt_notify) {
            return true;
        }
    }
    first_raw_windows_executable(command).is_some_and(executable_is_smelt_notify)
}

fn command_uses_current_smelt_hook(command: &str, provider: &str, event: &str) -> bool {
    command_uses_current_smelt_hook_for_platform(command, provider, event, cfg!(windows))
}

fn command_uses_current_smelt_hook_for_platform(
    command: &str,
    provider: &str,
    event: &str,
    windows: bool,
) -> bool {
    let trimmed = command.trim_start();
    if windows {
        if trimmed.starts_with('\'') {
            return false;
        }
        if provider == "codex" && trimmed.starts_with('"') {
            return false;
        }
    }
    let Ok(words) = shell_words::split(command) else {
        return false;
    };
    let exe_word = if windows && provider == "codex" {
        if words.first().map(String::as_str) == Some("&") {
            words.get(1)
        } else {
            words.first()
        }
    } else {
        if words.first().map(String::as_str) == Some("&") {
            return false;
        }
        words.first()
    };
    exe_word.is_some_and(|word| executable_is_smelt_notify(word))
        && words
            .windows(2)
            .any(|pair| pair[0] == "--provider" && pair[1] == provider)
        && words
            .windows(2)
            .any(|pair| pair[0] == "--event" && pair[1] == event)
}

fn smelt_notify_available() -> bool {
    smelt_notify_path().is_file()
}

/// 本机装了的 agent 的 hooks 接入状态；没装的不列。每次实时读配置文件；客户端自己缓存结果。
pub fn hooks_status() -> AgentHooksStatus {
    let providers = dirs::home_dir()
        .map(|user_home| {
            installed_agents(&user_home)
                .map(|integration| HookProviderStatus {
                    label: integration.label.to_string(),
                    installed: (integration.installed)(),
                })
                .collect()
        })
        .unwrap_or_default();
    AgentHooksStatus {
        providers,
        notify_path: smelt_notify_path().to_string_lossy().into_owned(),
    }
}

fn hook_file_installed(path: Option<std::path::PathBuf>, events: &[&str], provider: &str) -> bool {
    if !smelt_notify_available() {
        return false;
    }
    let Some(path) = path else { return false };
    let Ok(raw) = std::fs::read_to_string(path) else {
        return false;
    };
    let Ok(root) = serde_json::from_str::<serde_json::Value>(&raw) else {
        return false;
    };
    let Some(hooks) = root.get("hooks").and_then(|h| h.as_object()) else {
        return false;
    };
    events.iter().all(|event| {
        hooks
            .get(*event)
            .and_then(|v| v.as_array())
            .is_some_and(|groups| {
                groups.iter().any(|group| {
                    group
                        .get("hooks")
                        .and_then(|v| v.as_array())
                        .is_some_and(|handlers| {
                            handlers.iter().any(|handler| {
                                ["command", "bash"].iter().any(|key| {
                                    handler.get(*key).and_then(|v| v.as_str()).is_some_and(
                                        |command| {
                                            command_uses_current_smelt_hook(
                                                command, provider, event,
                                            )
                                        },
                                    )
                                })
                            })
                        })
                })
            })
    })
}

pub(crate) fn write_json_atomic(
    path: &std::path::Path,
    root: &serde_json::Value,
) -> Result<(), String> {
    let out = serde_json::to_string_pretty(root).map_err(|e| e.to_string())? + "\n";
    write_text_atomic(path, &out)
}

fn write_text_atomic(path: &std::path::Path, out: &str) -> Result<(), String> {
    let target = if std::fs::symlink_metadata(path)
        .is_ok_and(|metadata| metadata.file_type().is_symlink())
    {
        std::fs::canonicalize(path).map_err(|e| e.to_string())?
    } else {
        path.to_path_buf()
    };
    let parent = target
        .parent()
        .ok_or_else(|| format!("{} has no parent directory", target.display()))?;
    std::fs::create_dir_all(parent).map_err(|e| e.to_string())?;
    let nonce = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map_or(0, |duration| duration.as_nanos());
    let staged = parent.join(format!(
        ".{}.smelt-{}-{nonce}.tmp",
        target
            .file_name()
            .and_then(|name| name.to_str())
            .unwrap_or("hooks"),
        std::process::id()
    ));
    std::fs::write(&staged, out).map_err(|e| e.to_string())?;
    if let Ok(metadata) = std::fs::metadata(&target) {
        std::fs::set_permissions(&staged, metadata.permissions()).map_err(|e| e.to_string())?;
    }
    std::fs::rename(&staged, &target).map_err(|e| {
        let _ = std::fs::remove_file(&staged);
        e.to_string()
    })
}

fn install_hook_file(
    path: std::path::PathBuf,
    events: &[&str],
    provider: &str,
    copilot_format: bool,
) -> Result<(), String> {
    let notify = smelt_notify_path();
    if !notify.is_file() {
        return Err(format!(
            "Can't find {}; build and install smelt-notify first",
            notify.display()
        ));
    }
    if let Some(parent) = path.parent() {
        std::fs::create_dir_all(parent).map_err(|e| e.to_string())?;
    }
    let mut root = if path.is_file() {
        let raw = std::fs::read_to_string(&path).map_err(|e| e.to_string())?;
        serde_json::from_str(&raw)
            .map_err(|e| format!("{} isn't valid JSON: {e}", path.display()))?
    } else {
        serde_json::json!({})
    };
    if copilot_format {
        root["version"] = serde_json::json!(1);
    }
    let hooks = root
        .as_object_mut()
        .ok_or_else(|| format!("the root of {} isn't an object", path.display()))?
        .entry("hooks")
        .or_insert_with(|| serde_json::json!({}));
    let hooks = hooks
        .as_object_mut()
        .ok_or_else(|| "hooks isn't an object".to_string())?;
    for event in events {
        let command = provider_hook_command(provider, event);
        let groups = hooks
            .entry(*event)
            .or_insert_with(|| serde_json::json!([]))
            .as_array_mut()
            .ok_or_else(|| format!("hooks.{event} isn't an array"))?;
        groups.retain_mut(|group| {
            let Some(handlers) = group.get_mut("hooks").and_then(|v| v.as_array_mut()) else {
                return true;
            };
            let contained_smelt = handlers.iter().any(|handler| {
                ["command", "bash"].iter().any(|key| {
                    handler
                        .get(*key)
                        .and_then(|v| v.as_str())
                        .is_some_and(command_uses_smelt_notify)
                })
            });
            if contained_smelt {
                handlers.retain(|handler| {
                    !["command", "bash"].iter().any(|key| {
                        handler
                            .get(*key)
                            .and_then(|v| v.as_str())
                            .is_some_and(command_uses_smelt_notify)
                    })
                });
            }
            !contained_smelt || !handlers.is_empty()
        });
        let handler = if copilot_format {
            serde_json::json!({ "type": "command", "bash": command, "timeoutSec": 3 })
        } else {
            serde_json::json!({ "type": "command", "command": command, "timeout": 3 })
        };
        groups.push(serde_json::json!({ "matcher": "", "hooks": [handler] }));
    }
    write_json_atomic(&path, &root)
}

pub(crate) fn uninstall_hook_file(
    path: Option<std::path::PathBuf>,
    events: &[&str],
) -> Result<(), String> {
    let Some(path) = path else { return Ok(()) };
    if !path.is_file() {
        return Ok(());
    }
    let raw = std::fs::read_to_string(&path).map_err(|e| e.to_string())?;
    let mut root: serde_json::Value = serde_json::from_str(&raw).map_err(|e| e.to_string())?;
    let Some(hooks) = root.get_mut("hooks").and_then(|v| v.as_object_mut()) else {
        return Ok(());
    };
    for event in events {
        let Some(groups) = hooks.get_mut(*event).and_then(|v| v.as_array_mut()) else {
            continue;
        };
        groups.retain_mut(|group| {
            let Some(handlers) = group.get_mut("hooks").and_then(|v| v.as_array_mut()) else {
                return true;
            };
            handlers.retain(|handler| {
                !["command", "bash"].iter().any(|key| {
                    handler
                        .get(*key)
                        .and_then(|v| v.as_str())
                        .is_some_and(command_uses_smelt_notify)
                })
            });
            !handlers.is_empty()
        });
        if groups.is_empty() {
            hooks.remove(*event);
        }
    }
    write_json_atomic(&path, &root)
}

pub fn copilot_hooks_installed() -> bool {
    if !smelt_notify_available() {
        return false;
    }
    let Some(path) = copilot_hooks_path() else {
        return false;
    };
    let Ok(raw) = std::fs::read_to_string(path) else {
        return false;
    };
    let Ok(root) = serde_json::from_str::<serde_json::Value>(&raw) else {
        return false;
    };
    let Some(hooks) = root.get("hooks").and_then(|v| v.as_object()) else {
        return false;
    };
    COPILOT_HOOK_EVENTS.iter().all(|event| {
        hooks
            .get(*event)
            .and_then(|v| v.as_array())
            .is_some_and(|handlers| {
                handlers.iter().any(|handler| {
                    handler
                        .get("bash")
                        .and_then(|v| v.as_str())
                        .is_some_and(|command| {
                            command_uses_current_smelt_hook(command, "copilot", event)
                        })
                })
            })
    })
}

pub fn codex_hooks_installed() -> bool {
    hook_file_installed(codex_hooks_path(), CODEX_HOOK_EVENTS, "codex")
}

pub(crate) fn antigravity_event_installed(definition: &serde_json::Value, event: &str) -> bool {
    let Some(handlers) = definition.get(event).and_then(|value| value.as_array()) else {
        return false;
    };
    if event == "PostToolUse" {
        handlers.iter().any(|group| {
            group
                .get("hooks")
                .and_then(|value| value.as_array())
                .is_some_and(|nested| {
                    nested.iter().any(|handler| {
                        handler
                            .get("command")
                            .and_then(|value| value.as_str())
                            .is_some_and(|command| {
                                command_uses_current_smelt_hook(command, "antigravity", event)
                            })
                    })
                })
        })
    } else {
        handlers.iter().any(|handler| {
            handler
                .get("command")
                .and_then(|value| value.as_str())
                .is_some_and(|command| {
                    command_uses_current_smelt_hook(command, "antigravity", event)
                })
        })
    }
}

pub fn antigravity_hooks_installed() -> bool {
    if !smelt_notify_available() {
        return false;
    }
    let Some(path) = antigravity_hooks_path() else {
        return false;
    };
    let Ok(raw) = std::fs::read_to_string(path) else {
        return false;
    };
    let Ok(root) = serde_json::from_str::<serde_json::Value>(&raw) else {
        return false;
    };
    let Some(definition) = root.get(ANTIGRAVITY_HOOK_NAME) else {
        return false;
    };
    definition.get("enabled").and_then(|value| value.as_bool()) != Some(false)
        && ANTIGRAVITY_HOOK_EVENTS
            .iter()
            .all(|event| antigravity_event_installed(definition, event))
}

fn remove_smelt_antigravity_handlers(definition: &mut serde_json::Map<String, serde_json::Value>) {
    for event in ANTIGRAVITY_HOOK_EVENTS {
        let Some(handlers) = definition
            .get_mut(*event)
            .and_then(|value| value.as_array_mut())
        else {
            continue;
        };
        if *event == "PostToolUse" {
            handlers.retain_mut(|group| {
                let Some(nested) = group
                    .get_mut("hooks")
                    .and_then(|value| value.as_array_mut())
                else {
                    return true;
                };
                nested.retain(|handler| {
                    !handler
                        .get("command")
                        .and_then(|value| value.as_str())
                        .is_some_and(command_uses_smelt_notify)
                });
                !nested.is_empty()
            });
        } else {
            handlers.retain(|handler| {
                !handler
                    .get("command")
                    .and_then(|value| value.as_str())
                    .is_some_and(command_uses_smelt_notify)
            });
        }
        if handlers.is_empty() {
            definition.remove(*event);
        }
    }
}

pub(crate) fn merge_antigravity_hooks(root: &mut serde_json::Value) -> Result<(), String> {
    let root = root
        .as_object_mut()
        .ok_or_else(|| "the root of the Antigravity hooks file isn't an object".to_string())?;
    let definition = root
        .entry(ANTIGRAVITY_HOOK_NAME)
        .or_insert_with(|| serde_json::json!({}))
        .as_object_mut()
        .ok_or_else(|| format!("Antigravity hook {ANTIGRAVITY_HOOK_NAME} isn't an object"))?;
    remove_smelt_antigravity_handlers(definition);
    definition.insert("enabled".into(), serde_json::json!(true));

    for event in ANTIGRAVITY_HOOK_EVENTS {
        let command = provider_hook_command("antigravity", event);
        let handler = serde_json::json!({
            "type": "command",
            "command": command,
            "timeout": 3,
        });
        let handlers = definition
            .entry(*event)
            .or_insert_with(|| serde_json::json!([]))
            .as_array_mut()
            .ok_or_else(|| format!("{ANTIGRAVITY_HOOK_NAME}.{event} isn't an array"))?;
        if *event == "PostToolUse" {
            handlers.push(serde_json::json!({
                "matcher": "",
                "hooks": [handler],
            }));
        } else {
            handlers.push(handler);
        }
    }
    Ok(())
}

fn install_antigravity_hooks_at(path: &std::path::Path) -> Result<(), String> {
    if let Some(parent) = path.parent() {
        std::fs::create_dir_all(parent).map_err(|error| error.to_string())?;
    }
    let mut root = if path.is_file() {
        let raw = std::fs::read_to_string(path).map_err(|error| error.to_string())?;
        serde_json::from_str(&raw)
            .map_err(|error| format!("{} isn't valid JSON: {error}", path.display()))?
    } else {
        serde_json::json!({})
    };
    merge_antigravity_hooks(&mut root)?;
    write_json_atomic(path, &root)
}

pub fn install_antigravity_hooks() -> Result<(), String> {
    let notify = smelt_notify_path();
    if !notify.is_file() {
        return Err(format!(
            "Can't find {}; build and install smelt-notify first",
            notify.display()
        ));
    }
    let path = antigravity_hooks_path().ok_or_else(|| "no home directory".to_string())?;
    install_antigravity_hooks_at(&path)
}

pub(crate) fn uninstall_antigravity_hooks_at(path: &std::path::Path) -> Result<(), String> {
    if !path.is_file() {
        return Ok(());
    }
    let raw = std::fs::read_to_string(path).map_err(|error| error.to_string())?;
    let mut root: serde_json::Value = serde_json::from_str(&raw)
        .map_err(|error| format!("{} isn't valid JSON: {error}", path.display()))?;
    let Some(root_object) = root.as_object_mut() else {
        return Ok(());
    };
    let remove_definition = root_object
        .get_mut(ANTIGRAVITY_HOOK_NAME)
        .and_then(|value| value.as_object_mut())
        .is_some_and(|definition| {
            remove_smelt_antigravity_handlers(definition);
            definition.keys().all(|key| key == "enabled")
        });
    if remove_definition {
        root_object.remove(ANTIGRAVITY_HOOK_NAME);
    }
    write_json_atomic(path, &root)
}

pub fn uninstall_antigravity_hooks() -> Result<(), String> {
    let Some(path) = antigravity_hooks_path() else {
        return Ok(());
    };
    uninstall_antigravity_hooks_at(&path)
}

pub fn install_copilot_hooks() -> Result<(), String> {
    let path = copilot_hooks_path().ok_or_else(|| "no home directory".to_string())?;
    let notify = smelt_notify_path();
    if !notify.is_file() {
        return Err(format!(
            "Can't find {}; build and install smelt-notify first",
            notify.display()
        ));
    }
    if let Some(parent) = path.parent() {
        std::fs::create_dir_all(parent).map_err(|e| e.to_string())?;
    }
    let mut root = if path.is_file() {
        serde_json::from_str(&std::fs::read_to_string(&path).map_err(|e| e.to_string())?)
            .map_err(|e| format!("{} isn't valid JSON: {e}", path.display()))?
    } else {
        serde_json::json!({})
    };
    let root_obj = root
        .as_object_mut()
        .ok_or_else(|| "the root of the hooks file isn't an object".to_string())?;
    root_obj.insert("version".into(), serde_json::json!(1));
    let hooks = root_obj
        .entry("hooks")
        .or_insert_with(|| serde_json::json!({}))
        .as_object_mut()
        .ok_or_else(|| "hooks isn't an object".to_string())?;
    for event in COPILOT_LEGACY_HOOK_EVENTS {
        let Some(handlers) = hooks.get_mut(*event).and_then(|v| v.as_array_mut()) else {
            continue;
        };
        handlers.retain(|handler| {
            !handler
                .get("bash")
                .and_then(|v| v.as_str())
                .is_some_and(command_uses_smelt_notify)
        });
        if handlers.is_empty() {
            hooks.remove(*event);
        }
    }
    for event in COPILOT_HOOK_EVENTS {
        let command = provider_hook_command("copilot", event);
        let handlers = hooks
            .entry(*event)
            .or_insert_with(|| serde_json::json!([]))
            .as_array_mut()
            .ok_or_else(|| format!("hooks.{event} isn't an array"))?;
        handlers.retain(|handler| {
            !handler
                .get("bash")
                .and_then(|v| v.as_str())
                .is_some_and(command_uses_smelt_notify)
        });
        handlers.push(serde_json::json!({ "type": "command", "bash": command, "timeoutSec": 3 }));
    }
    write_json_atomic(&path, &root)
}

pub fn install_codex_hooks() -> Result<(), String> {
    let path = codex_hooks_path().ok_or_else(|| "no home directory".to_string())?;
    install_hook_file(path.clone(), CODEX_HOOK_EVENTS, "codex", false)?;
    let commands = CODEX_HOOK_EVENTS
        .iter()
        .map(|event| provider_hook_command("codex", event))
        .collect::<Vec<_>>();
    let cwd = std::env::current_dir()
        .map_err(|error| format!("couldn't read the current directory: {error}"))?;
    crate::codex_app_server::grant_codex_hook_trust(&path, &cwd, &commands)
        .map(|_| ())
        .map_err(|error| {
            format!("Codex hooks are installed, but trusting them automatically failed: {error}")
        })
}

pub fn uninstall_copilot_hooks() -> Result<(), String> {
    let Some(path) = copilot_hooks_path() else {
        return Ok(());
    };
    if !path.is_file() {
        return Ok(());
    }
    let mut root: serde_json::Value =
        serde_json::from_str(&std::fs::read_to_string(&path).map_err(|e| e.to_string())?)
            .map_err(|e| e.to_string())?;
    let Some(hooks) = root.get_mut("hooks").and_then(|v| v.as_object_mut()) else {
        return Ok(());
    };
    for event in COPILOT_HOOK_EVENTS.iter().chain(COPILOT_LEGACY_HOOK_EVENTS) {
        let Some(handlers) = hooks.get_mut(*event).and_then(|v| v.as_array_mut()) else {
            continue;
        };
        handlers.retain(|handler| {
            !handler
                .get("bash")
                .and_then(|v| v.as_str())
                .is_some_and(command_uses_smelt_notify)
        });
        if handlers.is_empty() {
            hooks.remove(*event);
        }
    }
    write_json_atomic(&path, &root)
}

pub fn uninstall_codex_hooks() -> Result<(), String> {
    uninstall_hook_file(codex_hooks_path(), CODEX_HOOK_EVENTS)
}

/// Claude Code settings 是否已完整装上 smelt-notify。
pub fn claude_hooks_installed() -> bool {
    hook_file_installed(claude_settings_path(), CLAUDE_HOOK_EVENTS, "claude")
}

/// 把 smelt-notify 写入 Claude settings（幂等）。
///
/// `StopCancelled` 只属于 Grok，这里从已有的 Claude settings 里清掉。旧版本把它
/// 和 Claude 事件写在同一张表里，Claude Code 会因此每次启动弹出 Settings Warning。
pub fn install_claude_hooks() -> Result<(), String> {
    let claude = claude_settings_path().ok_or_else(|| "no home directory".to_string())?;
    install_hook_file(claude.clone(), CLAUDE_HOOK_EVENTS, "claude", false)?;
    uninstall_hook_file(Some(claude), GROK_ONLY_HOOK_EVENTS)
}

/// 从 Claude settings 移除 smelt-notify（其它 hook 保留）。
pub fn uninstall_claude_hooks() -> Result<(), String> {
    uninstall_hook_file(claude_settings_path(), CLAUDE_HOOK_EVENTS)?;
    uninstall_hook_file(claude_settings_path(), GROK_ONLY_HOOK_EVENTS)
}

fn grok_hooks_installed() -> bool {
    hook_file_installed(grok_hooks_path(), CLAUDE_HOOK_EVENTS, "grok")
        && hook_file_installed(grok_hooks_path(), GROK_ONLY_HOOK_EVENTS, "grok")
}

/// 把 smelt-notify 写入 Grok 自己的 hooks 目录（幂等）。
///
/// Grok TUI 读 `~/.grok/hooks/` 与 config 层，不只读 `~/.claude/settings.json`。
/// 只写 Claude 时，Grok 会话能靠 OSC 改标题，但 Stop/idle 进不了 smeltd，
/// 侧栏会停在最后一次 PostToolUse 的运行蓝。
fn install_grok_hooks() -> Result<(), String> {
    let grok = grok_hooks_path().ok_or_else(|| "no home directory".to_string())?;
    install_hook_file(grok.clone(), CLAUDE_HOOK_EVENTS, "grok", false)?;
    install_hook_file(grok, GROK_ONLY_HOOK_EVENTS, "grok", false)
}

fn uninstall_grok_hooks() -> Result<(), String> {
    uninstall_hook_file(grok_hooks_path(), CLAUDE_HOOK_EVENTS)?;
    uninstall_hook_file(grok_hooks_path(), GROK_ONLY_HOOK_EVENTS)
}

fn read_json_or_empty(path: &std::path::Path, provider: &str) -> Result<serde_json::Value, String> {
    if !path.is_file() {
        return Ok(serde_json::json!({}));
    }
    let raw = std::fs::read_to_string(path).map_err(|error| error.to_string())?;
    serde_json::from_str(&raw).map_err(|error| {
        format!(
            "the {provider} config in {} isn't valid JSON: {error}",
            path.display()
        )
    })
}

fn cursor_event_installed(root: &serde_json::Value, event: &str) -> bool {
    root.pointer(&format!("/hooks/{event}"))
        .and_then(serde_json::Value::as_array)
        .is_some_and(|handlers| {
            handlers.iter().any(|handler| {
                handler
                    .get("command")
                    .and_then(serde_json::Value::as_str)
                    .is_some_and(|command| {
                        command_uses_current_smelt_hook(command, "cursor", event)
                    })
            })
        })
}

fn remove_cursor_hooks(root: &mut serde_json::Value) {
    let Some(hooks) = root
        .get_mut("hooks")
        .and_then(serde_json::Value::as_object_mut)
    else {
        return;
    };
    let event_names = hooks.keys().cloned().collect::<Vec<_>>();
    for event in event_names {
        let Some(handlers) = hooks
            .get_mut(&event)
            .and_then(serde_json::Value::as_array_mut)
        else {
            continue;
        };
        handlers.retain(|handler| {
            !handler
                .get("command")
                .and_then(serde_json::Value::as_str)
                .is_some_and(command_uses_smelt_notify)
        });
        if handlers.is_empty() {
            hooks.remove(&event);
        }
    }
}

fn merge_cursor_hooks(root: &mut serde_json::Value) -> Result<(), String> {
    remove_cursor_hooks(root);
    let root = root
        .as_object_mut()
        .ok_or_else(|| "the root of the Cursor hooks file isn't an object".to_string())?;
    root.insert("version".into(), serde_json::json!(1));
    let hooks = root
        .entry("hooks")
        .or_insert_with(|| serde_json::json!({}))
        .as_object_mut()
        .ok_or_else(|| "Cursor hooks isn't an object".to_string())?;
    for event in CURSOR_HOOK_EVENTS {
        let handlers = hooks
            .entry(*event)
            .or_insert_with(|| serde_json::json!([]))
            .as_array_mut()
            .ok_or_else(|| format!("Cursor hooks.{event} isn't an array"))?;
        handlers.push(serde_json::json!({
            "command": provider_hook_command("cursor", event),
            "timeout": 3,
        }));
    }
    Ok(())
}

fn cursor_hooks_installed() -> bool {
    if !smelt_notify_available() {
        return false;
    }
    let Some(path) = cursor_hooks_path() else {
        return false;
    };
    let Ok(raw) = std::fs::read_to_string(path) else {
        return false;
    };
    let Ok(root) = serde_json::from_str::<serde_json::Value>(&raw) else {
        return false;
    };
    CURSOR_HOOK_EVENTS
        .iter()
        .all(|event| cursor_event_installed(&root, event))
}

fn install_cursor_hooks() -> Result<(), String> {
    let notify = smelt_notify_path();
    if !notify.is_file() {
        return Err(format!(
            "Can't find {}; build and install smelt-notify first",
            notify.display()
        ));
    }
    let path = cursor_hooks_path().ok_or_else(|| "no home directory".to_string())?;
    let mut root = read_json_or_empty(&path, "Cursor")?;
    merge_cursor_hooks(&mut root)?;
    write_json_atomic(&path, &root)
}

fn uninstall_cursor_hooks() -> Result<(), String> {
    let Some(path) = cursor_hooks_path() else {
        return Ok(());
    };
    if !path.is_file() {
        return Ok(());
    }
    let mut root = read_json_or_empty(&path, "Cursor")?;
    remove_cursor_hooks(&mut root);
    write_json_atomic(&path, &root)
}

fn kiro_event_installed(root: &serde_json::Value, event: &str) -> bool {
    root.get("hooks")
        .and_then(serde_json::Value::as_array)
        .is_some_and(|hooks| {
            hooks.iter().any(|hook| {
                hook.get("trigger").and_then(serde_json::Value::as_str) == Some(event)
                    && hook.get("enabled").and_then(serde_json::Value::as_bool) != Some(false)
                    && hook
                        .pointer("/action/command")
                        .and_then(serde_json::Value::as_str)
                        .is_some_and(|command| {
                            command_uses_current_smelt_hook(command, "kiro", event)
                        })
            })
        })
}

fn remove_kiro_hooks(root: &mut serde_json::Value) {
    let Some(hooks) = root
        .get_mut("hooks")
        .and_then(serde_json::Value::as_array_mut)
    else {
        return;
    };
    hooks.retain(|hook| {
        !hook
            .pointer("/action/command")
            .and_then(serde_json::Value::as_str)
            .is_some_and(command_uses_smelt_notify)
    });
}

fn merge_kiro_hooks(root: &mut serde_json::Value) -> Result<(), String> {
    remove_kiro_hooks(root);
    let root = root
        .as_object_mut()
        .ok_or_else(|| "the root of the Kiro hooks file isn't an object".to_string())?;
    root.insert("version".into(), serde_json::json!("v1"));
    let hooks = root
        .entry("hooks")
        .or_insert_with(|| serde_json::json!([]))
        .as_array_mut()
        .ok_or_else(|| "Kiro hooks isn't an array".to_string())?;
    for event in KIRO_HOOK_EVENTS {
        hooks.push(serde_json::json!({
            "name": format!("Smelt status · {event}"),
            "description": "Reports agent status to Smelt; takes no part in tool permission decisions",
            "trigger": event,
            "action": {
                "type": "command",
                "command": provider_hook_command("kiro", event),
            },
            "timeout": 3,
            "enabled": true,
        }));
    }
    Ok(())
}

fn kiro_hooks_installed() -> bool {
    if !smelt_notify_available() {
        return false;
    }
    let Some(path) = kiro_hooks_path() else {
        return false;
    };
    let Ok(raw) = std::fs::read_to_string(path) else {
        return false;
    };
    let Ok(root) = serde_json::from_str::<serde_json::Value>(&raw) else {
        return false;
    };
    KIRO_HOOK_EVENTS
        .iter()
        .all(|event| kiro_event_installed(&root, event))
}

fn install_kiro_hooks() -> Result<(), String> {
    let notify = smelt_notify_path();
    if !notify.is_file() {
        return Err(format!(
            "Can't find {}; build and install smelt-notify first",
            notify.display()
        ));
    }
    let path = kiro_hooks_path().ok_or_else(|| "no home directory".to_string())?;
    let mut root = read_json_or_empty(&path, "Kiro")?;
    merge_kiro_hooks(&mut root)?;
    write_json_atomic(&path, &root)
}

fn uninstall_kiro_hooks() -> Result<(), String> {
    let Some(path) = kiro_hooks_path() else {
        return Ok(());
    };
    if !path.is_file() {
        return Ok(());
    }
    let mut root = read_json_or_empty(&path, "Kiro")?;
    remove_kiro_hooks(&mut root);
    write_json_atomic(&path, &root)
}

fn opencode_plugin_source(notify_path: &std::path::Path) -> String {
    let quoted_notify = serde_json::to_string(notify_path.to_string_lossy().as_ref())
        .expect("序列化本地路径不会失败");
    let template = r#"__SMELT_MARKER__
const SMELT_NOTIFY = __SMELT_NOTIFY__;

const phaseBySession = new Map();
const parentBySession = new Map();
const titleBySession = new Map();
const activeSubagents = new Set();
let rootSessionID;
let rootIdlePending = false;
let forwardedRootTitle;

const sessionIDFrom = (value) =>
  value?.sessionID ??
  value?.sessionId ??
  value?.session_id ??
  value?.info?.id ??
  value?.session?.id;

const parentIDFrom = (value) =>
  value?.info?.parentID ??
  value?.session?.parentID ??
  value?.parentID ??
  value?.parentId ??
  value?.parent_id;

const sessionTitleFrom = (properties) => {
  const title = properties.info?.title;
  return typeof title === "string" && title.trim() ? title.trim() : undefined;
};

const belongsToRoot = (sessionID) => {
  if (!sessionID || !rootSessionID) return false;
  const visited = new Set();
  let current = sessionID;
  while (current && !visited.has(current)) {
    if (current === rootSessionID) return true;
    visited.add(current);
    current = parentBySession.get(current);
  }
  return false;
};

const isSubagentSession = (sessionID) =>
  sessionID !== rootSessionID && belongsToRoot(sessionID);

const forward = async (hookEvent, payload = {}) => {
  if (!process.env.SMELT_SESSION_ID || !process.env.SMELT_SOCK) return;
  try {
    const child = Bun.spawn([SMELT_NOTIFY], {
      env: {
        ...process.env,
        SMELT_HOOK_PROVIDER: "opencode",
        SMELT_HOOK_EVENT: hookEvent,
      },
      stdin: "pipe",
      stdout: "ignore",
      stderr: "ignore",
    });
    child.stdin.write(JSON.stringify({ ...payload, hook_event_name: hookEvent }));
    child.stdin.end();
    await child.exited;
  } catch {
    // 状态上报必须 fail-open，不能打断 OpenCode 的 agent loop。
  }
};

const transition = async (sessionID, phase, hookEvent, payload = {}) => {
  const key = sessionID ?? "smelt-session";
  if (phaseBySession.get(key) === phase) return;
  phaseBySession.set(key, phase);
  await forward(hookEvent, { ...payload, session_id: sessionID });
};

const topKnownAncestor = (sessionID) => {
  const visited = new Set();
  let current = sessionID;
  while (parentBySession.has(current) && !visited.has(current)) {
    visited.add(current);
    current = parentBySession.get(current);
  }
  return current;
};

const forwardRootTitle = async (sessionID) => {
  if (!sessionID || sessionID !== rootSessionID) return;
  const title = titleBySession.get(sessionID);
  if (!title || title === forwardedRootTitle) return;
  await forward("SessionTitleChanged", { session_id: sessionID, title });
  forwardedRootTitle = title;
};

const adoptRootSession = async (sessionID) => {
  if (rootSessionID || !sessionID) return;
  rootSessionID = topKnownAncestor(sessionID);
  await transition(rootSessionID, "started", "SessionStart");
  await forwardRootTitle(rootSessionID);
};

const subagentNameFrom = (properties) =>
  properties.info?.title ?? properties.info?.agent ?? properties.agent;

const flushRootStop = async () => {
  if (!rootIdlePending || activeSubagents.size !== 0 || !rootSessionID) return;
  rootIdlePending = false;
  await transition(rootSessionID, "idle", "Stop");
};

const startSubagent = async (sessionID, properties = {}) => {
  if (!isSubagentSession(sessionID) || activeSubagents.has(sessionID)) return;
  activeSubagents.add(sessionID);
  phaseBySession.set(sessionID, "subagent-active");
  await forward("SubagentStart", {
    session_id: sessionID,
    agent_type: subagentNameFrom(properties),
  });
};

const stopSubagent = async (sessionID) => {
  if (!activeSubagents.delete(sessionID)) return;
  phaseBySession.set(sessionID, "idle");
  await forward("SubagentStop", { session_id: sessionID });
  await flushRootStop();
};

const stopRootWhenChildrenFinish = async () => {
  if (activeSubagents.size === 0) {
    rootIdlePending = false;
    await transition(rootSessionID, "idle", "Stop");
    return;
  }
  rootIdlePending = true;
  phaseBySession.set(rootSessionID, "idle-pending");
};

const errorMessage = (error) => {
  const message = error?.data?.message ?? error?.message ?? error;
  return typeof message === "string" ? message : "OpenCode session error";
};

export const SmeltNotifications = async () => ({
  "tool.execute.before": async (input, output) => {
    await adoptRootSession(input.sessionID);
    if (!belongsToRoot(input.sessionID)) return;
    await startSubagent(input.sessionID);
    await forward("PreToolUse", {
      session_id: input.sessionID,
      tool_name: input.tool,
      tool_input: output.args,
      tool_use_id: input.callID,
    });
  },

  "tool.execute.after": async (input) => {
    await adoptRootSession(input.sessionID);
    if (!belongsToRoot(input.sessionID)) return;
    await forward("PostToolUse", {
      session_id: input.sessionID,
      tool_name: input.tool,
      tool_use_id: input.callID,
    });
  },

  event: async ({ event }) => {
    const properties = event.properties ?? {};
    const sessionID = sessionIDFrom(properties);
    const sessionTitle = sessionTitleFrom(properties);
    if (sessionID && sessionTitle) titleBySession.set(sessionID, sessionTitle);

    if (event.type === "session.created") {
      const parentID = parentIDFrom(properties);
      if (sessionID && parentID) parentBySession.set(sessionID, parentID);

      if (!rootSessionID && sessionID && !parentID) {
        await adoptRootSession(sessionID);
      } else if (isSubagentSession(sessionID)) {
        await startSubagent(sessionID, properties);
      }
      return;
    }

    const status = properties.status?.type ?? properties.status;
    const establishesActivity =
      (event.type === "session.status" && status === "busy") ||
      event.type === "permission.updated" ||
      event.type === "permission.asked" ||
      event.type === "permission.v2.asked" ||
      event.type === "question.asked" ||
      event.type === "question.v2.asked";
    if (establishesActivity) await adoptRootSession(sessionID);

    // OpenCode 的事件总线会广播同目录下其它会话；只聚合当前根 Session 及其后代。
    if (!belongsToRoot(sessionID)) return;

    switch (event.type) {
      case "session.updated":
        await forwardRootTitle(sessionID);
        break;
      case "session.status": {
        if (isSubagentSession(sessionID)) {
          if (status === "busy") {
            await startSubagent(sessionID, properties);
            phaseBySession.set(sessionID, "busy");
          } else if (status === "idle") {
            await stopSubagent(sessionID);
          } else if (status === "retry") {
            await transition(sessionID, "retry", "ErrorOccurred", {
              recoverable: true,
              message: errorMessage(properties.status),
            });
          }
        } else if (status === "busy") {
          rootIdlePending = false;
          await transition(sessionID, "busy", "UserPromptSubmit");
        } else if (status === "idle") {
          await stopRootWhenChildrenFinish();
        } else if (status === "retry") {
          await transition(sessionID, "retry", "ErrorOccurred", {
            recoverable: true,
            message: errorMessage(properties.status),
          });
        }
        break;
      }
      case "session.idle":
        if (isSubagentSession(sessionID)) {
          await stopSubagent(sessionID);
        } else {
          await stopRootWhenChildrenFinish();
        }
        break;
      case "session.error": {
        const child = isSubagentSession(sessionID);
        await transition(sessionID, "failed", "ErrorOccurred", {
          recoverable: child,
          message: errorMessage(properties.error),
        });
        if (child) {
          await stopSubagent(sessionID);
        } else {
          rootIdlePending = false;
        }
        break;
      }
      case "session.deleted":
        if (isSubagentSession(sessionID)) {
          await stopSubagent(sessionID);
        } else {
          rootIdlePending = false;
          await forward("SessionEnd", { session_id: sessionID });
        }
        phaseBySession.delete(sessionID ?? "smelt-session");
        titleBySession.delete(sessionID);
        break;
      case "permission.updated":
      case "permission.asked":
      case "permission.v2.asked": {
        const permission =
          typeof properties.permission === "object" ? properties.permission : properties;
        await forward("PermissionRequest", {
          session_id: sessionID,
          tool_name: permission.permission ?? permission.action ?? permission.type ?? "tool",
          message: permission.title,
        });
        break;
      }
      case "permission.replied":
      case "permission.v2.replied":
        await forward("PostToolUse", { session_id: sessionID });
        break;
      case "question.asked":
      case "question.v2.asked": {
        const question = properties.question ?? properties;
        const message =
          question.questions?.[0]?.question ??
          question.questions?.[0]?.header ??
          question.text ??
          question.title ??
          "OpenCode is waiting for your input";
        await forward("Notification", {
          session_id: sessionID,
          notification_type: "elicitation_dialog",
          message,
        });
        break;
      }
      case "question.replied":
      case "question.rejected":
      case "question.v2.replied":
      case "question.v2.rejected":
        await forward("PostToolUse", { session_id: sessionID });
        break;
    }
  },
});
"#;
    template
        .replacen("__SMELT_MARKER__", OPENCODE_PLUGIN_MARKER, 1)
        .replacen("__SMELT_NOTIFY__", &quoted_notify, 1)
}

fn opencode_plugin_installed() -> bool {
    if !smelt_notify_available() {
        return false;
    }
    let Some(path) = opencode_plugin_path() else {
        return false;
    };
    std::fs::read_to_string(path)
        .is_ok_and(|source| source == opencode_plugin_source(&smelt_notify_path()))
}

fn install_opencode_plugin_at(
    path: &std::path::Path,
    notify: &std::path::Path,
) -> Result<(), String> {
    if path.is_file() {
        let source = std::fs::read_to_string(path).map_err(|error| error.to_string())?;
        if !source.starts_with(OPENCODE_PLUGIN_MARKER) {
            return Err(format!(
                "{} already exists and isn't a plugin Smelt manages; rename it and try again",
                path.display()
            ));
        }
    }
    write_text_atomic(path, &opencode_plugin_source(notify))
}

fn install_opencode_plugin() -> Result<(), String> {
    let notify = smelt_notify_path();
    if !notify.is_file() {
        return Err(format!(
            "Can't find {}; build and install smelt-notify first",
            notify.display()
        ));
    }
    let path = opencode_plugin_path().ok_or_else(|| "no home/config directory".to_string())?;
    install_opencode_plugin_at(&path, &notify)
}

fn uninstall_opencode_plugin_at(path: &std::path::Path) -> Result<(), String> {
    let Ok(source) = std::fs::read_to_string(path) else {
        return Ok(());
    };
    if source.starts_with(OPENCODE_PLUGIN_MARKER) {
        std::fs::remove_file(path).map_err(|error| error.to_string())?;
    }
    Ok(())
}

fn uninstall_opencode_plugin() -> Result<(), String> {
    let Some(path) = opencode_plugin_path() else {
        return Ok(());
    };
    uninstall_opencode_plugin_at(&path)
}

const HOOK_INTEGRATIONS: &[HookIntegration] = &[
    HookIntegration {
        label: "Claude Code",
        home: claude_home,
        installed: claude_hooks_installed,
        install: install_claude_hooks,
        uninstall: uninstall_claude_hooks,
    },
    HookIntegration {
        label: "Grok",
        home: grok_home,
        installed: grok_hooks_installed,
        install: install_grok_hooks,
        uninstall: uninstall_grok_hooks,
    },
    HookIntegration {
        label: "Copilot",
        home: copilot_home,
        installed: copilot_hooks_installed,
        install: install_copilot_hooks,
        uninstall: uninstall_copilot_hooks,
    },
    HookIntegration {
        label: "Codex",
        home: codex_home,
        installed: codex_hooks_installed,
        install: install_codex_hooks,
        uninstall: uninstall_codex_hooks,
    },
    HookIntegration {
        label: "Antigravity",
        home: antigravity_home,
        installed: antigravity_hooks_installed,
        install: install_antigravity_hooks,
        uninstall: uninstall_antigravity_hooks,
    },
    HookIntegration {
        label: "Cursor",
        home: cursor_home,
        installed: cursor_hooks_installed,
        install: install_cursor_hooks,
        uninstall: uninstall_cursor_hooks,
    },
    HookIntegration {
        label: "OpenCode",
        home: opencode_home,
        installed: opencode_plugin_installed,
        install: install_opencode_plugin,
        uninstall: uninstall_opencode_plugin,
    },
    HookIntegration {
        label: "Kiro v3",
        home: kiro_home,
        installed: kiro_hooks_installed,
        install: install_kiro_hooks,
        uninstall: uninstall_kiro_hooks,
    },
];

/// 本机装了的 agent：配置根目录在才算。不替没装的 agent 建目录、写 hook。
fn installed_agents(
    user_home: &std::path::Path,
) -> impl Iterator<Item = &'static HookIntegration> + '_ {
    HOOK_INTEGRATIONS
        .iter()
        .filter(move |integration| (integration.home)(user_home).is_dir())
}

fn run_hook_operations<'a>(
    integrations: impl Iterator<Item = &'a HookIntegration>,
    operation: fn(&HookIntegration) -> HookOperation,
) -> Result<(), String> {
    let errors = integrations
        .filter_map(|integration| {
            operation(integration)()
                .err()
                .map(|error| format!("{}: {error}", integration.label))
        })
        .collect::<Vec<_>>();
    if errors.is_empty() {
        Ok(())
    } else {
        Err(errors.join("；"))
    }
}

pub fn install_agent_hooks() -> Result<(), String> {
    if !smelt_notify_available() {
        return Err(format!(
            "{} doesn't exist; the runtime isn't installed correctly, reinstall it",
            smelt_notify_path().display()
        ));
    }
    let user_home = dirs::home_dir().ok_or_else(|| "no home directory".to_string())?;
    run_hook_operations(installed_agents(&user_home), |integration| {
        integration.install
    })
}

/// 卸载不看 agent 装没装：各家的卸载在文件不在时本来就什么都不写。
pub fn uninstall_agent_hooks() -> Result<(), String> {
    run_hook_operations(HOOK_INTEGRATIONS.iter(), |integration| {
        integration.uninstall
    })
}

#[cfg(test)]
mod provider_extension_tests {
    use super::*;

    fn smelt_handler_count(handlers: &[serde_json::Value]) -> usize {
        handlers
            .iter()
            .filter(|handler| {
                handler
                    .get("command")
                    .and_then(serde_json::Value::as_str)
                    .is_some_and(command_uses_smelt_notify)
            })
            .count()
    }

    #[test]
    fn hook_registry_covers_every_terminal_agent_with_an_official_event_surface() {
        let labels = HOOK_INTEGRATIONS
            .iter()
            .map(|integration| integration.label)
            .collect::<Vec<_>>();
        assert_eq!(
            labels,
            vec![
                "Claude Code",
                "Grok",
                "Copilot",
                "Codex",
                "Antigravity",
                "Cursor",
                "OpenCode",
                "Kiro v3",
            ]
        );
        assert!(CLAUDE_HOOK_EVENTS.contains(&"Stop"));
        assert!(
            !CLAUDE_HOOK_EVENTS.contains(&"StopCancelled"),
            "StopCancelled 只属于 Grok，写进 Claude settings 会触发 Settings Warning"
        );
        assert_eq!(GROK_ONLY_HOOK_EVENTS, &["StopCancelled"]);
        assert!(CLAUDE_HOOK_EVENTS.contains(&"TeammateIdle"));
        assert!(CODEX_HOOK_EVENTS.contains(&"Stop"));
        assert!(CODEX_HOOK_EVENTS.contains(&"SessionStop"));
        assert!(CURSOR_HOOK_EVENTS.contains(&"stop"));
        assert!(COPILOT_HOOK_EVENTS.contains(&"agentStop"));
        assert!(KIRO_HOOK_EVENTS.contains(&"Stop"));
        assert_eq!(
            grok_hooks_path().map(|path| path
                .file_name()
                .and_then(|name| name.to_str())
                .unwrap_or_default()
                .to_string()),
            Some("smelt-notifications.json".into())
        );
    }

    #[test]
    fn cursor_hook_merge_is_idempotent_and_preserves_other_handlers() {
        let mut root = serde_json::json!({
            "version": 1,
            "hooks": {
                "stop": [{"command":"/tmp/other-cursor-hook"}]
            }
        });
        merge_cursor_hooks(&mut root).unwrap();
        merge_cursor_hooks(&mut root).unwrap();

        for event in CURSOR_HOOK_EVENTS {
            assert!(cursor_event_installed(&root, event));
        }
        let stop = root["hooks"]["stop"].as_array().unwrap();
        assert_eq!(smelt_handler_count(stop), 1);
        assert!(
            stop.iter()
                .any(|handler| handler["command"] == "/tmp/other-cursor-hook")
        );

        remove_cursor_hooks(&mut root);
        let stop = root["hooks"]["stop"].as_array().unwrap();
        assert_eq!(smelt_handler_count(stop), 0);
        assert!(
            stop.iter()
                .any(|handler| handler["command"] == "/tmp/other-cursor-hook")
        );
    }

    #[test]
    fn kiro_hook_merge_is_idempotent_and_preserves_other_hooks() {
        let mut root = serde_json::json!({
            "version": "v1",
            "hooks": [{
                "name": "other-hook",
                "trigger": "Stop",
                "action": {"type":"command","command":"/tmp/other-kiro-hook"}
            }]
        });
        merge_kiro_hooks(&mut root).unwrap();
        merge_kiro_hooks(&mut root).unwrap();

        for event in KIRO_HOOK_EVENTS {
            assert!(kiro_event_installed(&root, event));
        }
        let hooks = root["hooks"].as_array().unwrap();
        assert_eq!(
            hooks
                .iter()
                .filter(|hook| {
                    hook.pointer("/action/command")
                        .and_then(serde_json::Value::as_str)
                        .is_some_and(command_uses_smelt_notify)
                })
                .count(),
            KIRO_HOOK_EVENTS.len()
        );

        remove_kiro_hooks(&mut root);
        let hooks = root["hooks"].as_array().unwrap();
        assert_eq!(hooks.len(), 1);
        assert_eq!(hooks[0]["name"], "other-hook");
    }

    #[test]
    fn opencode_plugin_is_owned_and_forwards_structured_events() {
        let source = opencode_plugin_source(std::path::Path::new("/tmp/Smelt App/smelt-notify"));
        assert!(source.starts_with(OPENCODE_PLUGIN_MARKER));
        assert!(source.contains(r#"const SMELT_NOTIFY = "/tmp/Smelt App/smelt-notify";"#));
        assert!(source.contains("tool.execute.before"));
        assert!(source.contains("permission.updated"));
        assert!(source.contains("permission.asked"));
        assert!(source.contains("permission.v2.asked"));
        assert!(source.contains("question.asked"));
        assert!(source.contains("session.status"));
    }

    #[test]
    fn opencode_plugin_forwards_session_titles_without_changing_turn_phase() {
        let source = opencode_plugin_source(std::path::Path::new("/tmp/smelt-notify"));

        assert!(
            source.contains(r#"case "session.updated""#),
            "必须订阅 OpenCode 的 session.updated 标题事实"
        );
        assert!(
            source.contains(r#"forward("SessionTitleChanged""#),
            "标题更新必须走独立事件，不能冒充 UserPromptSubmit"
        );
        assert!(
            source.contains("properties.info?.title"),
            "标题必须读取 SDK 的 properties.info.title"
        );
    }

    #[test]
    fn opencode_plugin_aggregates_child_sessions_into_the_root_turn() {
        let source = opencode_plugin_source(std::path::Path::new("/tmp/smelt-notify"));

        assert!(source.contains("parentID"), "必须识别 OpenCode 子 Session");
        assert!(
            source.contains("activeSubagents"),
            "必须跟踪仍在运行的子 Session"
        );
        assert!(
            source.contains("rootIdlePending"),
            "根 Session idle 必须可延迟提交"
        );
        assert!(source.contains(r#"forward("SubagentStart""#));
        assert!(source.contains(r#"forward("SubagentStop""#));
        assert!(
            source.contains("adoptRootSession"),
            "恢复已有 OpenCode Session 时必须从首个活动事件认领根 Session"
        );
    }

    #[test]
    fn opencode_install_never_overwrites_an_unowned_plugin() {
        let nonce = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .unwrap()
            .as_nanos();
        let dir = std::env::temp_dir().join(format!(
            "smelt-opencode-hook-test-{}-{nonce}",
            std::process::id()
        ));
        let path = dir.join("smelt-notifications.js");
        std::fs::create_dir_all(&dir).unwrap();
        std::fs::write(&path, "export const UserPlugin = async () => ({});\n").unwrap();

        let result = install_opencode_plugin_at(&path, std::path::Path::new("/tmp/smelt-notify"));
        assert!(result.is_err());
        assert_eq!(
            std::fs::read_to_string(&path).unwrap(),
            "export const UserPlugin = async () => ({});\n"
        );

        std::fs::remove_file(&path).unwrap();
        install_opencode_plugin_at(&path, std::path::Path::new("/tmp/smelt-notify")).unwrap();
        assert!(
            std::fs::read_to_string(&path)
                .unwrap()
                .starts_with(OPENCODE_PLUGIN_MARKER)
        );
        uninstall_opencode_plugin_at(&path).unwrap();
        assert!(!path.exists());
        std::fs::remove_dir_all(dir).unwrap();
    }
}

#[cfg(test)]
mod hook_file_tests {
    use super::*;

    fn temp_dir(label: &str) -> std::path::PathBuf {
        let dir = std::env::temp_dir().join(format!(
            "smelt-{label}-{}-{}",
            std::process::id(),
            uuid::Uuid::new_v4()
        ));
        std::fs::create_dir_all(&dir).unwrap();
        dir
    }

    fn smelt_handler_count(definition: &serde_json::Value, event: &str) -> usize {
        let Some(handlers) = definition.get(event).and_then(|value| value.as_array()) else {
            return 0;
        };
        if event == "PostToolUse" {
            handlers
                .iter()
                .filter_map(|group| group.get("hooks").and_then(|value| value.as_array()))
                .flatten()
                .filter(|handler| {
                    handler
                        .get("command")
                        .and_then(|value| value.as_str())
                        .is_some_and(command_uses_smelt_notify)
                })
                .count()
        } else {
            handlers
                .iter()
                .filter(|handler| {
                    handler
                        .get("command")
                        .and_then(|value| value.as_str())
                        .is_some_and(command_uses_smelt_notify)
                })
                .count()
        }
    }

    #[test]
    fn only_agents_whose_config_home_exists_get_hooks() {
        let user_home = temp_dir("hook-installed-agents");
        std::fs::create_dir_all(user_home.join(".claude")).unwrap();
        std::fs::create_dir_all(user_home.join(".gemini").join("config")).unwrap();
        std::fs::create_dir_all(user_home.join(".kiro")).unwrap();
        // 只有 `~/.gemini` 是 Gemini CLI，不算装了 Antigravity；同名文件也不算目录。
        let gemini_only = temp_dir("hook-gemini-only");
        std::fs::create_dir_all(gemini_only.join(".gemini")).unwrap();
        std::fs::write(gemini_only.join(".grok"), "").unwrap();

        let labels = |home: &std::path::Path| {
            installed_agents(home)
                .map(|integration| integration.label)
                .collect::<Vec<_>>()
        };
        assert_eq!(
            labels(&user_home),
            vec!["Claude Code", "Antigravity", "Kiro v3"]
        );
        assert!(labels(&gemini_only).is_empty());
        std::fs::remove_dir_all(user_home).unwrap();
        std::fs::remove_dir_all(gemini_only).unwrap();
    }

    #[test]
    fn hook_ownership_requires_smelt_notify_as_the_executable() {
        assert!(command_uses_smelt_notify(
            "SMELT_HOOK_PROVIDER=copilot /Users/test/.smelt/bin/smelt-notify"
        ));
        assert!(command_uses_smelt_notify(
            "SMELT_HOOK_PROVIDER=antigravity SMELT_HOOK_EVENT=Stop 'C:\\Users\\Administrator\\.smelt\\bin\\smelt-notify.exe'"
        ));
        assert!(command_uses_smelt_notify(
            "C:/Users/Administrator/.smelt/bin/smelt-notify.exe --provider antigravity --event Stop"
        ));
        assert!(command_uses_smelt_notify(
            "\"C:/Users/John Doe/.smelt/bin/smelt-notify.exe\" --provider antigravity --event Stop"
        ));
        assert!(command_uses_smelt_notify(
            "& \"C:/Users/John Doe/.smelt/bin/smelt-notify.exe\" --provider codex --event Stop"
        ));
        assert!(command_uses_smelt_notify(
            r"C:\Users\Administrator\.smelt\bin\smelt-notify.exe --provider antigravity --event Stop"
        ));
        assert!(command_uses_smelt_notify(
            "'/Applications/Smelt App/smelt-notify'"
        ));
        assert!(!command_uses_smelt_notify("echo smelt-notify"));
        assert!(!command_uses_smelt_notify("& echo smelt-notify"));
        assert!(!command_uses_smelt_notify(
            "if test -x /tmp/smelt-notify; then /tmp/other-hook; fi"
        ));
    }

    #[test]
    fn hook_command_format_is_shell_safe_on_windows_and_unix() {
        assert_eq!(
            format_hook_command(
                r"C:\Users\Administrator\.smelt\bin\smelt-notify.exe",
                "antigravity",
                "PreInvocation",
                true,
            ),
            "C:/Users/Administrator/.smelt/bin/smelt-notify.exe --provider antigravity --event PreInvocation"
        );
        // 常规非 ASCII 用户名不含空白和元字符，保持不加引号以兼容 cmd /c、PowerShell 与 Git Bash。
        assert_eq!(
            format_hook_command(
                r"C:\Users\张三\.smelt\bin\smelt-notify.exe",
                "codex",
                "Stop",
                true,
            ),
            "C:/Users/张三/.smelt/bin/smelt-notify.exe --provider codex --event Stop"
        );
        assert_eq!(
            format_hook_command(
                r"C:\Users\张三\.smelt\bin\smelt-notify.exe",
                "antigravity",
                "Stop",
                true,
            ),
            "C:/Users/张三/.smelt/bin/smelt-notify.exe --provider antigravity --event Stop"
        );
        assert_eq!(
            format_hook_command(
                r"C:\Users\John Doe\.smelt\bin\smelt-notify.exe",
                "antigravity",
                "Stop",
                true,
            ),
            "\"C:/Users/John Doe/.smelt/bin/smelt-notify.exe\" --provider antigravity --event Stop"
        );
        assert_eq!(
            format_hook_command(
                r"C:\Users\John Doe\.smelt\bin\smelt-notify.exe",
                "codex",
                "Stop",
                true,
            ),
            "& \"C:/Users/John Doe/.smelt/bin/smelt-notify.exe\" --provider codex --event Stop"
        );
        assert_eq!(
            format_hook_command(
                r"C:\Users\张三\O'Brien\.smelt\bin\smelt-notify.exe",
                "claude",
                "Stop",
                true,
            ),
            "\"C:/Users/张三/O'Brien/.smelt/bin/smelt-notify.exe\" --provider claude --event Stop"
        );
        assert_eq!(
            format_hook_command(
                r"C:\Users\张三\O'Brien\.smelt\bin\smelt-notify.exe",
                "codex",
                "Stop",
                true,
            ),
            "& \"C:/Users/张三/O'Brien/.smelt/bin/smelt-notify.exe\" --provider codex --event Stop"
        );
        assert_eq!(
            format_hook_command(
                "/Users/test/.smelt/bin/smelt-notify",
                "antigravity",
                "Stop",
                false,
            ),
            "/Users/test/.smelt/bin/smelt-notify --provider antigravity --event Stop"
        );
        assert_eq!(
            format_hook_command(
                "/Applications/Smelt App/smelt-notify",
                "antigravity",
                "Stop",
                false,
            ),
            "'/Applications/Smelt App/smelt-notify' --provider antigravity --event Stop"
        );
    }

    #[test]
    fn current_smelt_hook_rejects_legacy_env_prefix_single_quotes_and_prefix_collisions() {
        let legacy_win = "SMELT_HOOK_PROVIDER=antigravity SMELT_HOOK_EVENT=Stop 'C:\\Users\\Administrator\\.smelt\\bin\\smelt-notify.exe'";
        assert!(command_uses_smelt_notify(legacy_win));
        assert!(!command_uses_current_smelt_hook_for_platform(
            legacy_win,
            "antigravity",
            "Stop",
            true,
        ));
        assert!(!command_uses_current_smelt_hook_for_platform(
            legacy_win,
            "antigravity",
            "Stop",
            false,
        ));

        let single_quoted_win = "'C:/Users/Administrator/.smelt/bin/smelt-notify.exe' --provider antigravity --event Stop";
        assert!(!command_uses_current_smelt_hook_for_platform(
            single_quoted_win,
            "antigravity",
            "Stop",
            true,
        ));

        let codex_ps_quoted =
            "& \"C:/Users/John Doe/.smelt/bin/smelt-notify.exe\" --provider codex --event Stop";
        assert!(command_uses_current_smelt_hook_for_platform(
            codex_ps_quoted,
            "codex",
            "Stop",
            true,
        ));
        let codex_bare_double_quoted =
            "\"C:/Users/John Doe/.smelt/bin/smelt-notify.exe\" --provider codex --event Stop";
        assert!(!command_uses_current_smelt_hook_for_platform(
            codex_bare_double_quoted,
            "codex",
            "Stop",
            true,
        ));
        let antigravity_with_amp = "& \"C:/Users/John Doe/.smelt/bin/smelt-notify.exe\" --provider antigravity --event Stop";
        assert!(!command_uses_current_smelt_hook_for_platform(
            antigravity_with_amp,
            "antigravity",
            "Stop",
            true,
        ));

        let stop_failure = "C:/Users/Administrator/.smelt/bin/smelt-notify.exe --provider claude --event StopFailure";
        assert!(!command_uses_current_smelt_hook_for_platform(
            stop_failure,
            "claude",
            "Stop",
            true,
        ));
        assert!(command_uses_current_smelt_hook_for_platform(
            stop_failure,
            "claude",
            "StopFailure",
            true,
        ));
        assert!(!command_uses_current_smelt_hook_for_platform(
            stop_failure,
            "antigravity",
            "StopFailure",
            true,
        ));
    }

    #[test]
    fn removing_smelt_hook_preserves_third_party_handlers() {
        // 目录名只用标签。测试线程名里有冒号，不能拿来当文件名。
        let dir = temp_dir("hook-remove");
        let path = dir.join("hooks.json");
        std::fs::write(
            &path,
            serde_json::to_vec_pretty(&serde_json::json!({
                "hooks": {
                    "PreToolUse": [{
                        "matcher": "*",
                        "hooks": [
                            {"type":"command","command":"/tmp/smelt-notify"},
                            {"type":"command","command":"/tmp/orca-hook"}
                        ]
                    }]
                }
            }))
            .unwrap(),
        )
        .unwrap();

        uninstall_hook_file(Some(path.clone()), &["PreToolUse"]).unwrap();
        let value: serde_json::Value =
            serde_json::from_slice(&std::fs::read(&path).unwrap()).unwrap();
        let handlers = value["hooks"]["PreToolUse"][0]["hooks"].as_array().unwrap();
        assert_eq!(handlers.len(), 1);
        assert_eq!(handlers[0]["command"], "/tmp/orca-hook");
        std::fs::remove_dir_all(dir).unwrap();
    }

    #[cfg(unix)]
    #[test]
    fn atomic_json_write_keeps_dotfile_symlink() {
        use std::os::unix::fs::symlink;

        let dir = std::env::temp_dir().join(format!(
            "smelt-hook-symlink-{}-{}",
            std::process::id(),
            std::thread::current().name().unwrap_or("test")
        ));
        std::fs::create_dir_all(&dir).unwrap();
        let target = dir.join("managed-settings.json");
        let link = dir.join("settings.json");
        std::fs::write(&target, "{}").unwrap();
        symlink(&target, &link).unwrap();

        write_json_atomic(&link, &serde_json::json!({"hooks":{"Stop":[]}})).unwrap();
        assert!(
            std::fs::symlink_metadata(&link)
                .unwrap()
                .file_type()
                .is_symlink()
        );
        let value: serde_json::Value =
            serde_json::from_slice(&std::fs::read(&target).unwrap()).unwrap();
        assert_eq!(value["hooks"]["Stop"], serde_json::json!([]));
        std::fs::remove_dir_all(dir).unwrap();
    }

    #[test]
    fn antigravity_hook_merge_is_idempotent_and_preserves_other_hooks() {
        let mut root = serde_json::json!({
            "third-party": {
                "Stop": [{"type":"command","command":"/tmp/other-stop-hook"}]
            },
            "smelt-status-notifications": {
                "PreInvocation": [
                    {
                        "type": "command",
                        "command": "SMELT_HOOK_PROVIDER=antigravity SMELT_HOOK_EVENT=PreInvocation 'C:\\Users\\Administrator\\.smelt\\bin\\smelt-notify.exe'"
                    }
                ],
                "PostInvocation": [
                    {"type":"command","command":"/tmp/other-invocation-hook"}
                ],
                "PostToolUse": [
                    {
                        "matcher": "",
                        "hooks": [
                            {
                                "type": "command",
                                "command": "SMELT_HOOK_PROVIDER=antigravity SMELT_HOOK_EVENT=PostToolUse 'C:\\Users\\Administrator\\.smelt\\bin\\smelt-notify.exe'"
                            }
                        ]
                    }
                ],
                "Stop": [
                    {
                        "type": "command",
                        "command": "SMELT_HOOK_PROVIDER=antigravity SMELT_HOOK_EVENT=Stop 'C:\\Users\\Administrator\\.smelt\\bin\\smelt-notify.exe'"
                    }
                ]
            }
        });
        merge_antigravity_hooks(&mut root).unwrap();
        merge_antigravity_hooks(&mut root).unwrap();

        let definition = &root[ANTIGRAVITY_HOOK_NAME];
        for event in ANTIGRAVITY_HOOK_EVENTS {
            assert!(antigravity_event_installed(definition, event));
            assert_eq!(smelt_handler_count(definition, event), 1);
        }
        assert_eq!(
            definition["PostInvocation"][0]["command"],
            "/tmp/other-invocation-hook"
        );
        assert_eq!(
            root["third-party"]["Stop"][0]["command"],
            "/tmp/other-stop-hook"
        );
    }

    #[test]
    fn antigravity_hook_uninstall_removes_only_smelt_handlers() {
        let dir = temp_dir("antigravity-hook-uninstall");
        let path = dir.join("hooks.json");
        let mut root = serde_json::json!({
            "third-party": {
                "Stop": [{"type":"command","command":"/tmp/other-stop-hook"}]
            },
            "smelt-status-notifications": {
                "PostInvocation": [
                    {"type":"command","command":"/tmp/other-invocation-hook"}
                ]
            }
        });
        merge_antigravity_hooks(&mut root).unwrap();
        write_json_atomic(&path, &root).unwrap();

        uninstall_antigravity_hooks_at(&path).unwrap();
        let value: serde_json::Value =
            serde_json::from_slice(&std::fs::read(&path).unwrap()).unwrap();
        let definition = &value[ANTIGRAVITY_HOOK_NAME];
        for event in ANTIGRAVITY_HOOK_EVENTS {
            assert_eq!(smelt_handler_count(definition, event), 0);
        }
        assert_eq!(
            definition["PostInvocation"][0]["command"],
            "/tmp/other-invocation-hook"
        );
        assert_eq!(
            value["third-party"]["Stop"][0]["command"],
            "/tmp/other-stop-hook"
        );
        std::fs::remove_dir_all(dir).unwrap();
    }
}
