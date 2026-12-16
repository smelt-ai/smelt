//! Pi 原生模型设置。
//!
//! 管理 Pi 位于 `~/.pi/agent/` 下的配置：
//! - `settings.json`：默认 provider、默认 model、默认 thinking level 等全局选项
//! - `models.json`：自定义 provider、网关端点、兼容模式及模型定义
//! - `auth.json`：各 provider 的 API key 等凭据（采用 0600 权限保护）

pub use smelt_model::pi_model_settings::*;

use std::path::{Path, PathBuf};

pub fn pi_settings_path() -> PathBuf {
    pi_agent_dir().join("settings.json")
}

pub fn pi_models_path() -> PathBuf {
    pi_agent_dir().join("models.json")
}

pub fn pi_auth_path() -> PathBuf {
    pi_agent_dir().join("auth.json")
}

/// 某个 provider 在 `auth.json` 里有没有凭据。
fn auth_entry_configured(auth_json: &serde_json::Value, provider_id: &str) -> bool {
    auth_json
        .get(provider_id)
        .and_then(pi_credential_kind)
        .is_some()
}

/// 从 `models.json` 和 Pi 的 `models-store.json` 拼一份可选模型目录。
/// `models-store` 只收已经配了凭据或自定义过的 provider，缓存里的其它目录不进名单。
pub fn list_pi_model_choices() -> Vec<PiModelChoice> {
    list_pi_model_choices_at(&pi_agent_dir())
}

pub fn list_pi_model_choice_groups() -> Vec<PiModelChoiceGroup> {
    group_pi_model_choices(list_pi_model_choices())
}

pub fn list_pi_model_choices_at(agent_dir: &Path) -> Vec<PiModelChoice> {
    let mut choices = Vec::new();
    let mut seen = std::collections::BTreeSet::new();
    let mut push = |choice: PiModelChoice| {
        if choice.provider.trim().is_empty() || choice.id.trim().is_empty() {
            return;
        }
        if seen.insert((choice.provider.clone(), choice.id.clone())) {
            choices.push(choice);
        }
    };

    let mut store_providers = std::collections::BTreeSet::new();
    if let Ok(custom_providers) = load_pi_custom_providers_at(agent_dir) {
        for provider in custom_providers {
            store_providers.insert(provider.id.clone());
            let provider_name = if provider.display_name.trim().is_empty() {
                provider.id.clone()
            } else {
                provider.display_name.clone()
            };
            for model in provider.models {
                let name = if model.name.trim().is_empty() {
                    model.id.clone()
                } else {
                    model.name.clone()
                };
                push(PiModelChoice {
                    provider: provider.id.clone(),
                    provider_name: provider_name.clone(),
                    id: model.id,
                    name,
                });
            }
        }
    }
    if let Some(default) = load_pi_model_settings_at(agent_dir)
        .ok()
        .and_then(|settings| settings.default_model)
    {
        store_providers.insert(default.provider.clone());
        push(PiModelChoice {
            provider: default.provider.clone(),
            provider_name: default.provider,
            id: default.model.clone(),
            name: default.model,
        });
    }

    let auth_path = agent_dir.join("auth.json");
    if let Ok(raw) = std::fs::read_to_string(&auth_path)
        && let Ok(serde_json::Value::Object(auth)) = serde_json::from_str::<serde_json::Value>(&raw)
    {
        for (provider_id, entry) in auth {
            if pi_credential_kind(&entry).is_some() {
                store_providers.insert(provider_id);
            }
        }
    }

    let store_path = agent_dir.join("models-store.json");
    if let Ok(raw) = std::fs::read_to_string(&store_path)
        && let Ok(serde_json::Value::Object(root)) = serde_json::from_str::<serde_json::Value>(&raw)
    {
        for (provider_id, entry) in root {
            if !store_providers.contains(&provider_id) {
                continue;
            }
            let provider_name = entry
                .get("name")
                .and_then(|v| v.as_str())
                .filter(|name| !name.trim().is_empty())
                .unwrap_or(&provider_id)
                .to_string();
            let Some(models) = entry.get("models").and_then(|v| v.as_array()) else {
                continue;
            };
            for model in models {
                let Some(id) = model.get("id").and_then(|v| v.as_str()).map(str::trim) else {
                    continue;
                };
                if id.is_empty() {
                    continue;
                }
                let name = model
                    .get("name")
                    .and_then(|v| v.as_str())
                    .map(str::trim)
                    .filter(|name| !name.is_empty())
                    .unwrap_or(id)
                    .to_string();
                push(PiModelChoice {
                    provider: provider_id.clone(),
                    provider_name: provider_name.clone(),
                    id: id.to_string(),
                    name,
                });
            }
        }
    }

    choices.sort_by(|left, right| {
        left.provider_name
            .to_ascii_lowercase()
            .cmp(&right.provider_name.to_ascii_lowercase())
            .then_with(|| {
                left.name
                    .to_ascii_lowercase()
                    .cmp(&right.name.to_ascii_lowercase())
            })
    });
    choices
}

/// 读取 Pi 的模型设置：用户选的默认模型和推理强度、自定义 Provider、内置 Provider 的地址改写。
///
/// 没选过的就是没有：不替 Pi 编一个兜底模型。Pi 没有默认模型时自己从已登录的 provider
/// 里挑，挑法随 Pi 版本变，这边照抄只会和它对不上。
pub fn load_pi_model_settings() -> Result<PiModelSettings, String> {
    load_pi_model_settings_at(&pi_agent_dir())
}

pub fn load_pi_model_settings_at(agent_dir: &Path) -> Result<PiModelSettings, String> {
    let settings = read_settings_json(&agent_dir.join("settings.json"))?;
    let text = |key: &str| {
        settings
            .get(key)
            .and_then(|v| v.as_str())
            .map(str::trim)
            .filter(|v| !v.is_empty())
            .map(str::to_string)
    };
    let default_model = text("defaultProvider")
        .zip(text("defaultModel"))
        .map(|(provider, model)| PiModelRef { provider, model });
    let thinking_level = text("defaultThinkingLevel");
    let ProviderEntries {
        custom_providers,
        endpoint_overrides,
    } = load_provider_entries_at(agent_dir)?;
    Ok(PiModelSettings {
        default_model,
        thinking_level,
        custom_providers,
        endpoint_overrides,
    })
}

/// 只读 `models.json` 里的自定义 Provider（带凭据现状）。运行时拼模型目录、刷新自动目录只要
/// 这份，不该因为 `settings.json` 写坏了连带读不到。
pub fn load_pi_custom_providers_at(agent_dir: &Path) -> Result<Vec<PiCustomProvider>, String> {
    load_provider_entries_at(agent_dir).map(|entries| entries.custom_providers)
}

pub fn load_pi_custom_providers() -> Result<Vec<PiCustomProvider>, String> {
    load_pi_custom_providers_at(&pi_agent_dir())
}

/// `settings.json` 读成 JSON 对象。文件不在或是空的，等于什么都没设；内容坏了报错，
/// 不当成「没设」——那样页面会显示「自动」，用户一改就把整份文件盖掉。
fn read_settings_json(path: &Path) -> Result<serde_json::Value, String> {
    let empty = || serde_json::Value::Object(Default::default());
    if !path.is_file() {
        return Ok(empty());
    }
    let raw = std::fs::read_to_string(path)
        .map_err(|e| format!("couldn't read {}: {e}", path.display()))?;
    if raw.trim().is_empty() {
        return Ok(empty());
    }
    serde_json::from_str(&raw).map_err(|e| format!("couldn't parse {}: {e}", path.display()))
}

struct ProviderEntries {
    custom_providers: Vec<PiCustomProvider>,
    endpoint_overrides: std::collections::BTreeMap<String, String>,
}

/// `models.json` 里的 provider 分两种：带 `models` 的是自定义 Provider；不带的是给 Pi 内置
/// 那个改地址（Pi 自己也是这么认的）。
fn load_provider_entries_at(agent_dir: &Path) -> Result<ProviderEntries, String> {
    let read_lenient = |path: &Path| -> Result<serde_json::Value, String> {
        if !path.is_file() {
            return Ok(serde_json::Value::Object(Default::default()));
        }
        let raw = std::fs::read_to_string(path)
            .map_err(|e| format!("couldn't read {}: {e}", path.display()))?;
        Ok(serde_json::from_str(&raw).unwrap_or(serde_json::Value::Object(Default::default())))
    };
    let auth_json = read_lenient(&agent_dir.join("auth.json"))?;
    let models_json = read_lenient(&agent_dir.join("models.json"))?;

    let mut custom_providers = Vec::new();
    let mut endpoint_overrides = std::collections::BTreeMap::new();
    let Some(providers_obj) = models_json.get("providers").and_then(|p| p.as_object()) else {
        return Ok(ProviderEntries {
            custom_providers,
            endpoint_overrides,
        });
    };
    for (provider_id, provider_val) in providers_obj {
        let base_url = provider_val
            .get("baseUrl")
            .and_then(|b| b.as_str())
            .unwrap_or("")
            .to_string();
        let Some(models_array) = provider_val.get("models").and_then(|m| m.as_array()) else {
            if !base_url.trim().is_empty() {
                endpoint_overrides.insert(provider_id.clone(), base_url);
            }
            continue;
        };
        let display_name = provider_val
            .get("name")
            .and_then(|n| n.as_str())
            .unwrap_or(provider_id.as_str())
            .to_string();
        let api = provider_val
            .get("api")
            .and_then(|a| a.as_str())
            .unwrap_or("openai-completions")
            .to_string();
        let credential_configured = auth_entry_configured(&auth_json, provider_id)
            || provider_val
                .get("apiKey")
                .and_then(|k| k.as_str())
                .is_some_and(|k| !k.trim().is_empty());
        let models = models_array
            .iter()
            .filter_map(|m| {
                let id = m.get("id")?.as_str()?.to_string();
                let name = m
                    .get("name")
                    .and_then(|n| n.as_str())
                    .filter(|n| !n.trim().is_empty())
                    .unwrap_or(&id)
                    .to_string();
                Some(PiCustomModel {
                    id,
                    name,
                    context_window: m.get("contextWindow").and_then(|c| c.as_u64()),
                    max_tokens: m.get("maxTokens").and_then(|c| c.as_u64()),
                })
            })
            .collect();
        custom_providers.push(PiCustomProvider {
            id: provider_id.clone(),
            display_name,
            api,
            base_url,
            credential_configured,
            models,
        });
    }
    Ok(ProviderEntries {
        custom_providers,
        endpoint_overrides,
    })
}

pub(crate) fn read_or_create_json(path: &Path) -> Result<serde_json::Value, String> {
    if path.is_file() {
        let raw = std::fs::read_to_string(path)
            .map_err(|e| format!("couldn't read {}: {e}", path.display()))?;
        serde_json::from_str(&raw).map_err(|e| format!("couldn't parse {}: {e}", path.display()))
    } else {
        Ok(serde_json::Value::Object(Default::default()))
    }
}

/// 原子写 JSON：同目录临时文件写好再 rename 过去。
///
/// - 路径是符号链接（dotfiles 常这么管 `~/.pi/agent`）时写到它最终指向的文件；直接 rename
///   到链接上会把链接换成普通文件。
/// - 已有文件沿用原来的权限位：`models.json`、`mcp.json` 里可能直接写着令牌，用户
///   `chmod 600` 过，改一次设置不能变成谁都能读。新建的文件一律 0600。
/// - `secure`（`auth.json`）：不管原来是什么都收紧到 0600。
pub(crate) fn write_json_file(
    path: &Path,
    value: &serde_json::Value,
    secure: bool,
) -> Result<(), String> {
    let path = resolve_symlinks(path)?;
    let path = path.as_path();
    if let Some(parent) = path.parent() {
        std::fs::create_dir_all(parent)
            .map_err(|e| format!("couldn't create the directory {}: {e}", parent.display()))?;
    }
    let content =
        serde_json::to_string_pretty(value).map_err(|e| format!("couldn't serialize JSON: {e}"))?;
    #[cfg(unix)]
    let mode = target_file_mode(path, secure)?;
    #[cfg(not(unix))]
    let _ = secure;

    let tmp_path = unique_tmp_path(path);
    let write_tmp = || -> Result<(), String> {
        use std::io::Write as _;
        let mut options = std::fs::OpenOptions::new();
        options.write(true).create_new(true);
        // 先以 0600 建出来，内容写进去之前就不给别人读。
        #[cfg(unix)]
        {
            use std::os::unix::fs::OpenOptionsExt as _;
            options.mode(0o600);
        }
        let mut file = options.open(&tmp_path).map_err(|e| {
            format!(
                "couldn't create the temporary file {}: {e}",
                tmp_path.display()
            )
        })?;
        // 建文件的权限受 umask 影响，这里再显式设一次，才能原样还原用户给的权限。
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt as _;
            file.set_permissions(std::fs::Permissions::from_mode(mode))
                .map_err(|e| {
                    format!(
                        "couldn't set permissions on the temporary file {}: {e}",
                        tmp_path.display()
                    )
                })?;
        }
        file.write_all(content.as_bytes()).map_err(|e| {
            format!(
                "couldn't write the temporary file {}: {e}",
                tmp_path.display()
            )
        })?;
        file.flush().map_err(|e| {
            format!(
                "couldn't flush the temporary file {}: {e}",
                tmp_path.display()
            )
        })?;
        file.sync_all().map_err(|e| {
            format!(
                "couldn't sync the temporary file {}: {e}",
                tmp_path.display()
            )
        })
    };
    if let Err(error) = write_tmp() {
        let _ = std::fs::remove_file(&tmp_path);
        return Err(error);
    }
    if let Err(error) = std::fs::rename(&tmp_path, path) {
        let _ = std::fs::remove_file(&tmp_path);
        return Err(format!("couldn't overwrite {}: {error}", path.display()));
    }
    Ok(())
}

/// 顺着符号链接找到最终路径。目标还不存在（悬空链接）也返回目标，写出来正好补上。
fn resolve_symlinks(path: &Path) -> Result<PathBuf, String> {
    // 和内核的 MAXSYMLINKS 同量级，防链接成环。
    const MAX_HOPS: usize = 40;
    let mut current = path.to_path_buf();
    for _ in 0..MAX_HOPS {
        match std::fs::symlink_metadata(&current) {
            Ok(meta) if meta.file_type().is_symlink() => {
                let target = std::fs::read_link(&current)
                    .map_err(|e| format!("couldn't read the symlink {}: {e}", current.display()))?;
                // 相对目标相对链接所在目录；绝对目标 `join` 后就是它本身。
                current = match current.parent() {
                    Some(parent) => parent.join(target),
                    None => target,
                };
            }
            _ => return Ok(current),
        }
    }
    Err(format!(
        "{} has too many levels of symlinks",
        path.display()
    ))
}

/// 写出去的文件该有的权限位。
#[cfg(unix)]
fn target_file_mode(path: &Path, secure: bool) -> Result<u32, String> {
    use std::os::unix::fs::PermissionsExt as _;
    if secure {
        return Ok(0o600);
    }
    match std::fs::metadata(path) {
        Ok(meta) => Ok(meta.permissions().mode() & 0o777),
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => Ok(0o600),
        Err(error) => Err(format!(
            "couldn't read the permissions of {}: {error}",
            path.display()
        )),
    }
}

/// Pi 和登录助手用 `proper-lockfile` 锁 `auth.json`：锁是旁边的 `auth.json.lock` 目录。
/// 不参与这把锁就可能用旧快照把刚刷新的 OAuth 覆盖掉。
const AUTH_LOCK_STALE: std::time::Duration = std::time::Duration::from_secs(30);
const AUTH_LOCK_WAIT: std::time::Duration = std::time::Duration::from_secs(30);

#[derive(Debug)]
struct AuthFileLock {
    path: PathBuf,
}

impl AuthFileLock {
    fn acquire(auth_path: &Path, wait: std::time::Duration) -> Result<Self, String> {
        if let Some(parent) = auth_path.parent() {
            std::fs::create_dir_all(parent).map_err(|error| {
                format!(
                    "couldn't create the directory {}: {error}",
                    parent.display()
                )
            })?;
            #[cfg(unix)]
            {
                use std::os::unix::fs::PermissionsExt as _;
                let _ = std::fs::set_permissions(parent, std::fs::Permissions::from_mode(0o700));
            }
        }
        let path = auth_lock_path(auth_path);
        let deadline = std::time::Instant::now() + wait;
        loop {
            match std::fs::create_dir(&path) {
                Ok(()) => return Ok(Self { path }),
                Err(error) if error.kind() == std::io::ErrorKind::AlreadyExists => {
                    if auth_lock_is_stale(&path) {
                        let _ = std::fs::remove_dir(&path);
                        continue;
                    }
                    let now = std::time::Instant::now();
                    if now >= deadline {
                        return Err(
                            "auth.json is being written by another process; try again shortly"
                                .to_string(),
                        );
                    }
                    let until_give_up = deadline.saturating_duration_since(now);
                    let until_stale =
                        auth_lock_fresh_for(&path).unwrap_or(std::time::Duration::ZERO);
                    let slice = until_give_up.min(until_stale);
                    if slice.is_zero() {
                        continue;
                    }
                    // 目录还在就堵到它被删掉，或堵到陈旧/放弃这两个截止里更早的那个。
                    wait_for_dir_delete(&path, slice);
                }
                Err(error) => {
                    return Err(format!("couldn't lock {}: {error}", auth_path.display()));
                }
            }
        }
    }
}

impl Drop for AuthFileLock {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir(&self.path);
    }
}

fn auth_lock_path(auth_path: &Path) -> PathBuf {
    let mut name = auth_path
        .file_name()
        .map(|name| name.to_os_string())
        .unwrap_or_else(|| std::ffi::OsString::from("auth.json"));
    name.push(".lock");
    auth_path.with_file_name(name)
}

fn auth_lock_is_stale(lock_path: &Path) -> bool {
    let Ok(metadata) = std::fs::metadata(lock_path) else {
        return true;
    };
    let Ok(modified) = metadata.modified() else {
        return false;
    };
    modified
        .checked_add(AUTH_LOCK_STALE)
        .is_none_or(|expires| expires <= std::time::SystemTime::now())
}

fn auth_lock_fresh_for(lock_path: &Path) -> Option<std::time::Duration> {
    let modified = std::fs::metadata(lock_path).ok()?.modified().ok()?;
    let expires = modified.checked_add(AUTH_LOCK_STALE)?;
    expires.duration_since(std::time::SystemTime::now()).ok()
}

/// 等到 `path` 这个目录被删掉，或者 `timeout` 到了。
///
/// 锁协议仍是 `mkdir` 出来的目录，这样和 Pi 的 proper-lockfile 互斥。
/// 释放是 `rmdir`，所以等的是目录自己被删掉这件事。
fn wait_for_dir_delete(path: &Path, timeout: std::time::Duration) {
    if timeout.is_zero() || !path.exists() {
        return;
    }
    #[cfg(target_os = "macos")]
    {
        wait_for_dir_delete_kqueue(path, timeout);
    }
    #[cfg(target_os = "linux")]
    {
        wait_for_dir_delete_inotify(path, timeout);
    }
    #[cfg(windows)]
    {
        wait_for_dir_delete_windows(path, timeout);
    }
    #[cfg(not(any(target_os = "macos", target_os = "linux", windows)))]
    {
        let deadline = std::time::Instant::now() + timeout;
        while path.exists() {
            let remaining = deadline.saturating_duration_since(std::time::Instant::now());
            if remaining.is_zero() {
                return;
            }
            // 轮询例外：其余平台（iOS / Android）没接目录通知，一次睡完又会让拿锁晚到
            // 截止才动；周期 50ms，上限是调用方给的 timeout（不超过 30s）。
            std::thread::park_timeout(remaining.min(std::time::Duration::from_millis(50)));
        }
    }
}

/// Windows 没法对目录自己挂「被删」通知，改在父目录上等目录名变化
/// （`FILE_NOTIFY_CHANGE_DIR_NAME`，删子目录会触发）。父目录里别的目录增删也会
/// 叫醒，所以每次醒来都再查一遍锁目录还在不在。
#[cfg(windows)]
fn wait_for_dir_delete_windows(path: &Path, timeout: std::time::Duration) {
    use std::os::windows::ffi::OsStrExt;
    use windows_sys::Win32::Foundation::{INVALID_HANDLE_VALUE, WAIT_OBJECT_0};
    use windows_sys::Win32::Storage::FileSystem::{
        FILE_NOTIFY_CHANGE_DIR_NAME, FindCloseChangeNotification, FindFirstChangeNotificationW,
        FindNextChangeNotification,
    };
    use windows_sys::Win32::System::Threading::WaitForSingleObject;

    let Some(parent) = path
        .parent()
        .filter(|parent| !parent.as_os_str().is_empty())
    else {
        park_without_dir_notification(timeout);
        return;
    };
    let wide: Vec<u16> = parent
        .as_os_str()
        .encode_wide()
        .chain(std::iter::once(0))
        .collect();
    // SAFETY: wide 以 0 结尾、调用期间有效；失败返回 INVALID_HANDLE_VALUE，下面判。
    let handle =
        unsafe { FindFirstChangeNotificationW(wide.as_ptr(), 0, FILE_NOTIFY_CHANGE_DIR_NAME) };
    if handle == INVALID_HANDLE_VALUE {
        if path.exists() {
            park_without_dir_notification(timeout);
        }
        return;
    }
    // 通知挂上之后才查：挂之前就删掉的不会再来通知，这里直接看到不在。
    let deadline = std::time::Instant::now() + timeout;
    while path.exists() {
        let remaining = deadline.saturating_duration_since(std::time::Instant::now());
        if remaining.is_zero() {
            break;
        }
        // `INFINITE` 是 u32::MAX，换算出来的毫秒数不能撞上它。
        let millis = u32::try_from(remaining.as_millis())
            .unwrap_or(u32::MAX)
            .clamp(1, u32::MAX - 1);
        // SAFETY: handle 是上面判过有效的通知句柄。
        if unsafe { WaitForSingleObject(handle, millis) } != WAIT_OBJECT_0 {
            break;
        }
        // SAFETY: handle 是上面判过有效的通知句柄。
        if unsafe { FindNextChangeNotification(handle) } == 0 {
            break;
        }
    }
    // SAFETY: handle 由本函数打开，只关这一次。
    unsafe { FindCloseChangeNotification(handle) };
}

#[cfg(target_os = "macos")]
fn wait_for_dir_delete_kqueue(path: &Path, timeout: std::time::Duration) {
    use std::os::fd::{AsRawFd, FromRawFd, OwnedFd};
    use std::os::unix::ffi::OsStrExt;

    let Ok(c_path) = std::ffi::CString::new(path.as_os_str().as_bytes()) else {
        park_without_dir_notification(timeout);
        return;
    };
    // SAFETY: c_path 以 0 结尾、调用期间有效；失败返回负数，下面判。
    let fd = unsafe { libc::open(c_path.as_ptr(), libc::O_EVTONLY | libc::O_CLOEXEC) };
    if fd < 0 && path.exists() {
        park_without_dir_notification(timeout);
        return;
    }
    if fd < 0 {
        return;
    }
    // SAFETY: fd 是 open 刚返回、判过非负的，只在这里接管。
    let dir = unsafe { OwnedFd::from_raw_fd(fd) };
    // SAFETY: 无参数；失败返回负数，下面判。
    let kq = unsafe { libc::kqueue() };
    if kq < 0 {
        park_without_dir_notification(timeout);
        return;
    }
    // SAFETY: kq 是上面刚建、判过非负的 fd，只在这里接管。
    let kq = unsafe { OwnedFd::from_raw_fd(kq) };
    // SAFETY: kevent 是只含整数和裸指针的 C 结构，全零是合法值。
    let mut change: libc::kevent = unsafe { std::mem::zeroed() };
    change.ident = dir.as_raw_fd() as usize;
    change.filter = libc::EVFILT_VNODE;
    change.flags = libc::EV_ADD | libc::EV_ONESHOT;
    change.fflags = libc::NOTE_DELETE;
    // SAFETY: kq 和 dir 都由 OwnedFd 持有、有效；只注册 change 这一条，不收事件。
    let armed = unsafe {
        libc::kevent(
            kq.as_raw_fd(),
            &change,
            1,
            std::ptr::null_mut(),
            0,
            std::ptr::null(),
        )
    };
    if armed < 0 {
        park_without_dir_notification(timeout);
        return;
    }
    if !path.exists() {
        return;
    }
    let deadline = std::time::Instant::now() + timeout;
    // SAFETY: 同上，全零的 kevent 是合法值。
    let mut event: libc::kevent = unsafe { std::mem::zeroed() };
    loop {
        let remaining = deadline.saturating_duration_since(std::time::Instant::now());
        if remaining.is_zero() {
            return;
        }
        let ts = libc::timespec {
            tv_sec: remaining.as_secs() as libc::time_t,
            tv_nsec: remaining.subsec_nanos() as libc::c_long,
        };
        // SAFETY: kq 有效；event 和 ts 是本地值，最多收 1 个事件。
        let fired =
            unsafe { libc::kevent(kq.as_raw_fd(), std::ptr::null(), 0, &mut event, 1, &ts) };
        if fired > 0 || !path.exists() {
            return;
        }
        if fired < 0 && std::io::Error::last_os_error().raw_os_error() != Some(libc::EINTR) {
            return;
        }
    }
}

#[cfg(target_os = "linux")]
fn wait_for_dir_delete_inotify(path: &Path, timeout: std::time::Duration) {
    use std::os::fd::{AsRawFd, FromRawFd, OwnedFd};
    use std::os::unix::ffi::OsStrExt;

    let Ok(c_path) = std::ffi::CString::new(path.as_os_str().as_bytes()) else {
        park_without_dir_notification(timeout);
        return;
    };
    // SAFETY: 只传整数标志；失败返回负数，下面判。
    let fd = unsafe { libc::inotify_init1(libc::IN_CLOEXEC | libc::IN_NONBLOCK) };
    if fd < 0 {
        park_without_dir_notification(timeout);
        return;
    }
    // SAFETY: fd 是 inotify_init1 刚返回、判过非负的，只在这里接管。
    let notify = unsafe { OwnedFd::from_raw_fd(fd) };
    // SAFETY: notify 有效；c_path 以 0 结尾、调用期间有效。
    let watch = unsafe {
        libc::inotify_add_watch(notify.as_raw_fd(), c_path.as_ptr(), libc::IN_DELETE_SELF)
    };
    if watch < 0 && path.exists() {
        park_without_dir_notification(timeout);
        return;
    }
    if watch < 0 {
        return;
    }
    if !path.exists() {
        return;
    }
    let deadline = std::time::Instant::now() + timeout;
    let mut pollfd = libc::pollfd {
        fd: notify.as_raw_fd(),
        events: libc::POLLIN,
        revents: 0,
    };
    loop {
        let remaining = deadline.saturating_duration_since(std::time::Instant::now());
        if remaining.is_zero() {
            return;
        }
        let millis = i32::try_from(remaining.as_millis()).unwrap_or(i32::MAX);
        // SAFETY: pollfd 是本地值，数量 1；fd 由 notify 持有、有效。
        let ready = unsafe { libc::poll(&mut pollfd, 1, millis.max(1)) };
        if ready > 0 || !path.exists() {
            return;
        }
        if ready < 0 && std::io::Error::last_os_error().raw_os_error() != Some(libc::EINTR) {
            return;
        }
    }
}

/// 目录通知挂不上时（路径里有 NUL、kqueue / inotify / 通知句柄用尽）的退路。
#[cfg(any(target_os = "macos", target_os = "linux", windows))]
fn park_without_dir_notification(timeout: std::time::Duration) {
    // 轮询例外：挂不上目录通知就没有「锁目录被删」的事件可等，只能一次睡完再让调用方
    // 重试 mkdir；周期等于这次的 timeout，上限是锁的陈旧时间与放弃时间里更早的那个（30s）。
    std::thread::park_timeout(timeout);
}

fn update_auth_json(
    auth_path: &Path,
    mutate: impl FnOnce(&mut serde_json::Map<String, serde_json::Value>),
) -> Result<(), String> {
    let _lock = AuthFileLock::acquire(auth_path, AUTH_LOCK_WAIT)?;
    let mut auth = read_or_create_json(auth_path)?;
    let Some(obj) = auth.as_object_mut() else {
        return Err(format!("{} isn't a JSON object", auth_path.display()));
    };
    let before = obj.clone();
    mutate(obj);
    if *obj == before {
        return Ok(());
    }
    write_json_file(auth_path, &auth, true)
}

fn unique_tmp_path(path: &Path) -> PathBuf {
    use std::sync::atomic::{AtomicU64, Ordering};
    static NEXT: AtomicU64 = AtomicU64::new(1);
    let nonce = NEXT.fetch_add(1, Ordering::Relaxed);
    let mut name = path
        .file_name()
        .map(|name| name.to_os_string())
        .unwrap_or_else(|| std::ffi::OsString::from("json"));
    name.push(format!(".tmp.{}.{nonce}", std::process::id()));
    path.with_file_name(name)
}

/// 保存默认模型配置及可选 API Key。
pub fn save_pi_default_model(
    config: &PiDefaultModelConfig,
    api_key: Option<&str>,
) -> Result<(), String> {
    save_pi_default_model_at(&pi_agent_dir(), config, api_key)
}

pub fn save_pi_default_model_at(
    agent_dir: &Path,
    config: &PiDefaultModelConfig,
    api_key: Option<&str>,
) -> Result<(), String> {
    let settings_path = agent_dir.join("settings.json");
    let auth_path = agent_dir.join("auth.json");
    let models_path = agent_dir.join("models.json");

    let mut settings = read_or_create_json(&settings_path)?;
    if let Some(obj) = settings.as_object_mut() {
        obj.insert(
            "defaultProvider".to_string(),
            serde_json::json!(config.provider.trim()),
        );
        obj.insert(
            "defaultModel".to_string(),
            serde_json::json!(config.model.trim()),
        );
        if !config.thinking_level.trim().is_empty() {
            obj.insert(
                "defaultThinkingLevel".to_string(),
                serde_json::json!(config.thinking_level.trim()),
            );
        }
    }
    write_json_file(&settings_path, &settings, false)?;

    if let Some(key) = api_key {
        let key = key.trim();
        if !key.is_empty() {
            let provider = config.provider.trim().to_string();
            update_auth_json(&auth_path, |obj| {
                obj.insert(
                    provider,
                    serde_json::json!({
                        "type": "api_key",
                        "key": key
                    }),
                );
            })?;
        }
    }

    // 空 base_url 是「这次没改地址」，不是删除。设默认模型的调用方没有这个字段，
    // 不能借保存默认模型清掉用户已经配好的网关。要清地址走 `clear_pi_provider_base_url`。
    let base_url = config.base_url.trim();
    if !base_url.is_empty() {
        let mut models = read_or_create_json(&models_path)?;
        if let Some(models_obj) = models.as_object_mut() {
            let providers = models_obj
                .entry("providers")
                .or_insert_with(|| serde_json::json!({}));
            if let Some(providers_obj) = providers.as_object_mut() {
                let entry = providers_obj
                    .entry(config.provider.trim())
                    .or_insert_with(|| serde_json::json!({}));
                if let Some(entry_obj) = entry.as_object_mut() {
                    entry_obj.insert("baseUrl".to_string(), serde_json::json!(base_url));
                    write_json_file(&models_path, &models, false)?;
                }
            }
        }
    }

    Ok(())
}

/// 写新会话的推理强度，`settings.json` 里别的不动。
pub fn save_pi_thinking_level(level: &str) -> Result<(), String> {
    save_pi_thinking_level_at(&pi_agent_dir(), level)
}

pub fn save_pi_thinking_level_at(agent_dir: &Path, level: &str) -> Result<(), String> {
    let level = level.trim();
    if level.is_empty() {
        return Err("reasoning effort is empty".into());
    }
    update_settings_json(agent_dir, |obj| {
        obj.insert("defaultThinkingLevel".into(), serde_json::json!(level));
    })
}

/// 去掉 `settings.json` 里的默认模型，Pi 开会话时自己从已登录的 provider 里挑。推理强度
/// 是另一项设置，留着。
pub fn clear_pi_default_model() -> Result<(), String> {
    clear_pi_default_model_at(&pi_agent_dir())
}

pub fn clear_pi_default_model_at(agent_dir: &Path) -> Result<(), String> {
    update_settings_json(agent_dir, |obj| {
        obj.remove("defaultProvider");
        obj.remove("defaultModel");
    })
}

/// 改 `settings.json` 顶层的几项。内容坏了报错，不拿一个空对象盖掉用户的整份设置。
fn update_settings_json(
    agent_dir: &Path,
    edit: impl FnOnce(&mut serde_json::Map<String, serde_json::Value>),
) -> Result<(), String> {
    let path = agent_dir.join("settings.json");
    let mut settings = read_settings_json(&path)?;
    let Some(obj) = settings.as_object_mut() else {
        return Err(format!("{} isn't a JSON object", path.display()));
    };
    edit(obj);
    write_json_file(&path, &settings, false)
}

/// 去掉一个 provider 的 `baseUrl` 覆写，其它字段不动。
///
/// 设置页清空地址框是明确的删除。设默认模型不走这里。
pub fn clear_pi_provider_base_url(provider_id: &str) -> Result<(), String> {
    clear_pi_provider_base_url_at(&pi_agent_dir(), provider_id)
}

pub fn clear_pi_provider_base_url_at(agent_dir: &Path, provider_id: &str) -> Result<(), String> {
    let provider_id = provider_id.trim();
    if provider_id.is_empty() {
        return Ok(());
    }
    let models_path = agent_dir.join("models.json");
    if !models_path.is_file() {
        return Ok(());
    }
    let mut models = read_or_create_json(&models_path)?;
    let mut changed = false;
    if let Some(providers) = models
        .get_mut("providers")
        .and_then(|providers| providers.as_object_mut())
        && let Some(entry) = providers
            .get_mut(provider_id)
            .and_then(|entry| entry.as_object_mut())
    {
        if entry.remove("baseUrl").is_some() {
            changed = true;
        }
        if entry.is_empty() {
            providers.remove(provider_id);
            changed = true;
        }
    }
    if changed {
        write_json_file(&models_path, &models, false)?;
    }
    Ok(())
}

/// 保存自定义 provider，并在同一次写入里把 `previous_id` 改成新 id。
///
/// 先删后存会在保存失败时把旧 provider 和凭据一起丢掉。这里只改内存里的两份
/// JSON，写盘失败则磁盘上的旧条目还在。
pub fn save_pi_custom_provider_replacing(
    previous_id: Option<&str>,
    provider: &PiCustomProvider,
    api_key: Option<&str>,
    set_default: bool,
) -> Result<(), String> {
    save_pi_custom_provider_replacing_at(
        &pi_agent_dir(),
        previous_id,
        provider,
        api_key,
        set_default,
    )
}

pub fn save_pi_custom_provider_at(
    agent_dir: &Path,
    provider: &PiCustomProvider,
    api_key: Option<&str>,
    set_default: bool,
) -> Result<(), String> {
    save_pi_custom_provider_replacing_at(agent_dir, None, provider, api_key, set_default)
}

pub fn save_pi_custom_provider_replacing_at(
    agent_dir: &Path,
    previous_id: Option<&str>,
    provider: &PiCustomProvider,
    api_key: Option<&str>,
    set_default: bool,
) -> Result<(), String> {
    let models_path = agent_dir.join("models.json");
    let auth_path = agent_dir.join("auth.json");
    let settings_path = agent_dir.join("settings.json");
    let new_id = provider.id.trim();
    if new_id.is_empty() {
        return Err("The provider ID can't be empty".to_string());
    }
    let previous_id = previous_id
        .map(str::trim)
        .filter(|id| !id.is_empty() && *id != new_id);

    let mut models = read_or_create_json(&models_path)?;
    if let Some(models_obj) = models.as_object_mut() {
        let providers = models_obj
            .entry("providers")
            .or_insert_with(|| serde_json::json!({}));
        if let Some(providers_obj) = providers.as_object_mut() {
            let existing = previous_id
                .and_then(|id| providers_obj.get(id).cloned())
                .or_else(|| providers_obj.get(new_id).cloned());
            let entry = merge_custom_provider_entry(existing.as_ref(), provider);
            if let Some(previous_id) = previous_id {
                providers_obj.remove(previous_id);
            }
            providers_obj.insert(new_id.to_string(), entry);
        }
    }

    // 两份文件不能一次 rename。持有 Pi 的 auth 锁期间先写凭据；models.json 失败时写回去。
    let new_key = api_key.map(str::trim).filter(|key| !key.is_empty());
    let _auth_lock = if new_key.is_some() || previous_id.is_some() {
        Some(AuthFileLock::acquire(&auth_path, AUTH_LOCK_WAIT)?)
    } else {
        None
    };
    let original_auth = if auth_path.is_file() {
        Some(read_or_create_json(&auth_path)?)
    } else {
        None
    };
    let mut auth_changed = false;
    if new_key.is_some() || previous_id.is_some() {
        let mut auth = original_auth
            .clone()
            .unwrap_or_else(|| serde_json::json!({}));
        if let Some(obj) = auth.as_object_mut() {
            if let Some(key) = new_key {
                obj.insert(
                    new_id.to_string(),
                    serde_json::json!({
                        "type": "api_key",
                        "key": key
                    }),
                );
                auth_changed = true;
                if let Some(previous_id) = previous_id {
                    obj.remove(previous_id);
                }
            } else if let Some(previous_id) = previous_id
                && let Some(credential) = obj.remove(previous_id)
            {
                obj.insert(new_id.to_string(), credential);
                auth_changed = true;
            }
        }
        if auth_changed {
            write_json_file(&auth_path, &auth, true)?;
        }
    }
    if let Err(error) = write_json_file(&models_path, &models, false) {
        if auth_changed {
            match &original_auth {
                Some(original) => {
                    let _ = write_json_file(&auth_path, original, true);
                }
                None => {
                    let _ = std::fs::remove_file(&auth_path);
                }
            }
        }
        return Err(error);
    }

    let should_set_default = set_default || !settings_path.is_file() || {
        read_or_create_json(&settings_path)
            .ok()
            .and_then(|val| {
                val.get("defaultProvider")
                    .and_then(|v| v.as_str())
                    .map(|s| s.trim().is_empty())
            })
            .unwrap_or(true)
    };

    if should_set_default {
        let mut settings = read_or_create_json(&settings_path)?;
        if let Some(obj) = settings.as_object_mut() {
            obj.insert(
                "defaultProvider".to_string(),
                serde_json::json!(provider.id.trim()),
            );
            if let Some(first_model) = provider.models.first() {
                obj.insert(
                    "defaultModel".to_string(),
                    serde_json::json!(first_model.id.trim()),
                );
            }
        }
        write_json_file(&settings_path, &settings, false)?;
    }

    Ok(())
}

/// 只改编辑器拥有的字段。`headers`、`apiKey`、模型上的 `input` 等未建模字段留在原对象上。
fn merge_custom_provider_entry(
    existing: Option<&serde_json::Value>,
    provider: &PiCustomProvider,
) -> serde_json::Value {
    let mut entry = existing
        .filter(|value| value.is_object())
        .cloned()
        .unwrap_or_else(|| serde_json::json!({}));
    let existing_models = entry
        .get("models")
        .and_then(|models| models.as_array())
        .cloned()
        .unwrap_or_default();
    let display_name = if provider.display_name.trim().is_empty() {
        provider.id.trim()
    } else {
        provider.display_name.trim()
    };
    let Some(obj) = entry.as_object_mut() else {
        return serde_json::json!({});
    };
    obj.insert("name".to_string(), serde_json::json!(display_name));
    obj.insert("api".to_string(), serde_json::json!(provider.api.trim()));
    if provider.base_url.trim().is_empty() {
        obj.remove("baseUrl");
    } else {
        obj.insert(
            "baseUrl".to_string(),
            serde_json::json!(provider.base_url.trim()),
        );
    }
    let models = provider
        .models
        .iter()
        .filter(|model| !model.id.trim().is_empty())
        .map(|model| merge_custom_model(&existing_models, model))
        .collect();
    obj.insert("models".to_string(), serde_json::Value::Array(models));
    entry
}

fn merge_custom_model(
    existing_models: &[serde_json::Value],
    model: &PiCustomModel,
) -> serde_json::Value {
    let id = model.id.trim();
    let mut item = existing_models
        .iter()
        .find(|candidate| candidate.get("id").and_then(|value| value.as_str()) == Some(id))
        .filter(|candidate| candidate.is_object())
        .cloned()
        .unwrap_or_else(|| serde_json::json!({}));
    let name = if model.name.trim().is_empty() {
        id
    } else {
        model.name.trim()
    };
    let Some(obj) = item.as_object_mut() else {
        return serde_json::json!({ "id": id, "name": name });
    };
    obj.insert("id".to_string(), serde_json::json!(id));
    obj.insert("name".to_string(), serde_json::json!(name));
    match model.context_window {
        Some(context_window) => {
            obj.insert(
                "contextWindow".to_string(),
                serde_json::json!(context_window),
            );
        }
        None => {
            obj.remove("contextWindow");
        }
    }
    match model.max_tokens {
        Some(max_tokens) => {
            obj.insert("maxTokens".to_string(), serde_json::json!(max_tokens));
        }
        None => {
            obj.remove("maxTokens");
        }
    }
    item
}

/// 读一个自定义 provider 的 API key。
///
/// `auth.json` 是 Pi 存凭据的正路，但 `models.json` 的 provider 节点上也可以直接
/// 写 `apiKey`（Pi 两处都认）。自动刷新目录时要拿它去请求端点，两处都得看，否则
/// 只在 `models.json` 里配了 key 的用户会得到一次 401。
pub fn read_pi_provider_api_key_at(agent_dir: &Path, provider_id: &str) -> Option<String> {
    let read = |path: PathBuf| -> Option<serde_json::Value> {
        let raw = std::fs::read_to_string(path).ok()?;
        serde_json::from_str(&raw).ok()
    };
    let from_auth = read(agent_dir.join("auth.json")).and_then(|auth| {
        auth.get(provider_id)?
            .get("key")?
            .as_str()
            .map(str::trim)
            .filter(|key| !key.is_empty())
            .map(str::to_string)
    });
    from_auth.or_else(|| {
        read(agent_dir.join("models.json")).and_then(|models| {
            models
                .get("providers")?
                .get(provider_id)?
                .get("apiKey")?
                .as_str()
                .map(str::trim)
                .filter(|key| !key.is_empty())
                .map(str::to_string)
        })
    })
}

/// 只替换一个已存在 provider 的 `models` 数组，其余字段（名字、协议、baseUrl、
/// apiKey）原样保留。
///
/// 自动刷新用它。**不会**新建 provider：provider 已经不在配置里时刷新是无意义
/// 的，凭一份端点回答把它重新造出来更糟。
pub fn replace_pi_provider_models_at(
    agent_dir: &Path,
    provider_id: &str,
    models: &[crate::provider_api::DiscoveredModel],
) -> Result<(), String> {
    let models_path = agent_dir.join("models.json");
    let mut root = read_or_create_json(&models_path)?;
    let entry = root
        .get_mut("providers")
        .and_then(|providers| providers.get_mut(provider_id))
        .and_then(serde_json::Value::as_object_mut)
        .ok_or_else(|| format!("{provider_id} isn't in {}", models_path.display()))?;
    let items: Vec<serde_json::Value> = models
        .iter()
        .map(|model| {
            let mut item = serde_json::json!({ "id": model.id, "name": model.label() });
            let obj = item.as_object_mut().expect("just built an object");
            // 网关不报告输入能力（OpenAI 兼容协议没有这个字段），Pi 对未声明 `input`
            // 的模型默认按纯文本处理、直接丢弃图片。这里统一写 [`INPUT_TEXT_IMAGE`]
            // 兼容声明：拦截在客户端解除，模型真实能力由服务端回答，报错时用户能
            // 看到明确信息而不是图片被静默省略。
            obj.insert(
                "input".to_string(),
                serde_json::json!(crate::provider_api::INPUT_TEXT_IMAGE),
            );
            if let Some(context_window) = model.context_window {
                obj.insert(
                    "contextWindow".to_string(),
                    serde_json::json!(context_window),
                );
            }
            if let Some(max_tokens) = model.max_tokens {
                obj.insert("maxTokens".to_string(), serde_json::json!(max_tokens));
            }
            item
        })
        .collect();
    entry.insert("models".to_string(), serde_json::Value::Array(items));
    write_json_file(&models_path, &root, false)
}

/// 移除指定的自定义 Provider。
pub fn remove_pi_custom_provider(provider_id: &str) -> Result<(), String> {
    remove_pi_custom_provider_at(&pi_agent_dir(), provider_id)
}

pub fn remove_pi_custom_provider_at(agent_dir: &Path, provider_id: &str) -> Result<(), String> {
    let models_path = agent_dir.join("models.json");
    let auth_path = agent_dir.join("auth.json");

    let mut models = read_or_create_json(&models_path)?;
    if let Some(models_obj) = models.as_object_mut()
        && let Some(providers) = models_obj
            .get_mut("providers")
            .and_then(|p| p.as_object_mut())
    {
        providers.remove(provider_id);
    }
    write_json_file(&models_path, &models, false)?;

    if auth_path.is_file() {
        update_auth_json(&auth_path, |obj| {
            obj.remove(provider_id);
        })?;
    }

    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    use crate::provider_api::DiscoveredModel;

    /// `/login` 选订阅登录写下的是 OAuth 令牌，不是 `key`。只认 `key` 会把每个
    /// 登录过 GitHub Copilot、Claude Pro 的用户都报成「缺少凭据」。
    #[test]
    fn an_oauth_login_counts_as_a_configured_credential() {
        let oauth = serde_json::json!({
            "type": "oauth",
            "refresh": "r",
            "access": "a",
            "expires": 1_760_000_000_000u64
        });
        assert_eq!(pi_credential_kind(&oauth), Some(PiCredentialKind::OAuth));
        // access 过期与否不在这里判：刷新是 Pi 的事，把只是令牌过期的账号显示
        // 成「未登录」会让人以为要重新登录。
        let expired =
            serde_json::json!({ "type": "oauth", "refresh": "r", "access": "", "expires": 1 });
        assert_eq!(pi_credential_kind(&expired), Some(PiCredentialKind::OAuth));
    }

    #[test]
    fn api_keys_and_empty_entries_are_told_apart() {
        assert_eq!(
            pi_credential_kind(&serde_json::json!({ "type": "api_key", "key": "sk-x" })),
            Some(PiCredentialKind::ApiKey)
        );
        // 早期条目可能没有 type。
        assert_eq!(
            pi_credential_kind(&serde_json::json!({ "key": "sk-x" })),
            Some(PiCredentialKind::ApiKey)
        );
        assert_eq!(
            pi_credential_kind(&serde_json::json!({ "type": "api_key", "key": "  " })),
            None
        );
        assert_eq!(
            pi_credential_kind(&serde_json::json!({ "type": "oauth" })),
            None
        );
        assert_eq!(pi_credential_kind(&serde_json::json!({})), None);
        // 认不出的 type 也可能带着一份能用的凭据（Pi 更新过、我们还没跟上）。
        assert_eq!(
            pi_credential_kind(&serde_json::json!({ "type": "device", "access": "a" })),
            Some(PiCredentialKind::OAuth)
        );
    }

    #[test]
    fn custom_provider_with_oauth_login_counts_as_configured() {
        let temp = tempfile::tempdir().unwrap();
        std::fs::write(
            temp.path().join("models.json"),
            r#"{"providers":{"gw":{"baseUrl":"https://gw.example/v1","models":[]}}}"#,
        )
        .unwrap();
        std::fs::write(
            temp.path().join("auth.json"),
            r#"{"gw":{"type":"oauth","refresh":"r","access":"a","expires":1}}"#,
        )
        .unwrap();
        let providers = load_pi_custom_providers_at(temp.path()).unwrap();
        assert!(providers[0].credential_configured);
    }

    /// 没选过默认模型就是没有：不编一个兜底模型，Pi 开会话时自己挑。
    #[test]
    fn unset_default_model_is_none() {
        let temp = tempfile::tempdir().unwrap();
        let settings = load_pi_model_settings_at(temp.path()).unwrap();
        assert_eq!(settings.default_model, None);
        assert_eq!(settings.thinking_level, None);

        std::fs::write(temp.path().join("settings.json"), "  \n").unwrap();
        assert_eq!(
            load_pi_model_settings_at(temp.path())
                .unwrap()
                .default_model,
            None
        );

        // 只写了一半也是没选：Pi 要 provider 和模型都在才用。
        std::fs::write(
            temp.path().join("settings.json"),
            r#"{"defaultProvider":"anthropic","defaultModel":"  "}"#,
        )
        .unwrap();
        assert_eq!(
            load_pi_model_settings_at(temp.path())
                .unwrap()
                .default_model,
            None
        );
    }

    /// `settings.json` 坏了要报出来（否则页面显示「自动」，一改就盖掉整份文件），但运行时
    /// 拼模型目录要的自定义 Provider 不受连累。
    #[test]
    fn broken_settings_json_is_reported_without_hiding_custom_providers() {
        let temp = tempfile::tempdir().unwrap();
        std::fs::write(temp.path().join("settings.json"), "{ not json").unwrap();
        std::fs::write(
            temp.path().join("models.json"),
            r#"{"providers":{"gw":{"baseUrl":"https://gw.example/v1","models":[{"id":"m"}]}}}"#,
        )
        .unwrap();
        assert!(load_pi_model_settings_at(temp.path()).is_err());
        let providers = load_pi_custom_providers_at(temp.path()).unwrap();
        assert_eq!(providers[0].id, "gw");
        assert_eq!(
            list_pi_model_choices_at(temp.path())
                .into_iter()
                .map(|choice| choice.id)
                .collect::<Vec<_>>(),
            ["m"]
        );
    }

    /// 推理强度是 Pi 的全局设置：没选默认模型也能写；交回自动只去掉默认模型，别的设置不动。
    #[test]
    fn thinking_level_and_clearing_default_touch_only_their_keys() {
        let temp = tempfile::tempdir().unwrap();
        save_pi_thinking_level_at(temp.path(), "xhigh").unwrap();
        let settings = load_pi_model_settings_at(temp.path()).unwrap();
        assert_eq!(settings.default_model, None);
        assert_eq!(settings.thinking_level.as_deref(), Some("xhigh"));

        std::fs::write(
            temp.path().join("settings.json"),
            r#"{"defaultProvider":"anthropic","defaultModel":"claude-x","defaultThinkingLevel":"low","theme":"dark"}"#,
        )
        .unwrap();
        clear_pi_default_model_at(temp.path()).unwrap();
        let raw: serde_json::Value = serde_json::from_str(
            &std::fs::read_to_string(temp.path().join("settings.json")).unwrap(),
        )
        .unwrap();
        assert_eq!(
            raw,
            serde_json::json!({"defaultThinkingLevel": "low", "theme": "dark"})
        );
    }

    /// 文件坏了不能当空对象写回去，那会把用户别的设置一起抹掉。
    #[test]
    fn broken_settings_json_is_not_overwritten() {
        let temp = tempfile::tempdir().unwrap();
        let path = temp.path().join("settings.json");
        std::fs::write(&path, "{ not json").unwrap();
        assert!(save_pi_thinking_level_at(temp.path(), "low").is_err());
        assert!(clear_pi_default_model_at(temp.path()).is_err());
        assert_eq!(std::fs::read_to_string(&path).unwrap(), "{ not json");
    }

    /// 不带 `models` 的条目是给 Pi 内置 provider 改地址，不是一个没有模型的自定义 Provider。
    #[test]
    fn provider_entry_without_models_is_an_endpoint_override() {
        let temp = tempfile::tempdir().unwrap();
        std::fs::write(
            temp.path().join("models.json"),
            r#"{"providers":{
                "github-copilot":{"baseUrl":"https://proxy.example/copilot"},
                "gw":{"baseUrl":"https://gw.example/v1","models":[]}
            }}"#,
        )
        .unwrap();
        let settings = load_pi_model_settings_at(temp.path()).unwrap();
        assert_eq!(
            settings
                .endpoint_overrides
                .get("github-copilot")
                .map(String::as_str),
            Some("https://proxy.example/copilot")
        );
        assert_eq!(
            settings
                .custom_providers
                .iter()
                .map(|provider| provider.id.as_str())
                .collect::<Vec<_>>(),
            ["gw"]
        );
    }

    fn discovered(id: &str) -> DiscoveredModel {
        DiscoveredModel {
            id: id.to_string(),
            name: None,
            context_window: None,
            max_tokens: None,
        }
    }

    /// 刷新目录只能动 `models`。把用户填的协议/地址/凭据一起覆盖掉，等于每次
    /// 启动都悄悄改坏他的配置。
    #[test]
    fn refreshing_models_keeps_every_other_provider_field() {
        let temp = tempfile::tempdir().unwrap();
        let provider = PiCustomProvider {
            id: "gw".to_string(),
            display_name: "网关".to_string(),
            api: "openai-responses".to_string(),
            base_url: "https://gw.example.com/v1".to_string(),
            credential_configured: false,
            models: vec![PiCustomModel {
                id: "old".to_string(),
                name: "Old".to_string(),
                context_window: None,
                max_tokens: None,
            }],
        };
        save_pi_custom_provider_at(temp.path(), &provider, Some("sk-test"), false).unwrap();

        let fresh = vec![
            DiscoveredModel {
                id: "new-a".to_string(),
                name: Some("New A".to_string()),
                context_window: Some(1_000_000),
                max_tokens: Some(16384),
            },
            discovered("new-b"),
        ];
        replace_pi_provider_models_at(temp.path(), "gw", &fresh).unwrap();

        let reloaded = load_pi_model_settings_at(temp.path()).unwrap();
        let entry = reloaded
            .custom_providers
            .iter()
            .find(|candidate| candidate.id == "gw")
            .expect("provider survives a refresh");
        assert_eq!(entry.api, "openai-responses");
        assert_eq!(entry.base_url, "https://gw.example.com/v1");
        let ids: Vec<&str> = entry.models.iter().map(|m| m.id.as_str()).collect();
        assert_eq!(ids, vec!["new-a", "new-b"]);
        assert_eq!(entry.models[0].context_window, Some(1_000_000));
        // 端点不报告输入能力，落盘也要带上乐观的 input 声明，否则 Pi 会把图片丢在客户端。
        let raw = std::fs::read_to_string(temp.path().join("models.json")).unwrap();
        let root: serde_json::Value = serde_json::from_str(&raw).unwrap();
        let persisted = &root["providers"]["gw"]["models"];
        for model in persisted.as_array().unwrap() {
            assert_eq!(
                model["input"],
                serde_json::json!(["text", "image"]),
                "落盘的每个模型都应携带 input 声明：{}",
                model["id"]
            );
        }
        // 端点没给名字的，退回 id，不能落一个空名字。
        assert_eq!(entry.models[1].name, "new-b");
        assert_eq!(
            read_pi_provider_api_key_at(temp.path(), "gw").as_deref(),
            Some("sk-test")
        );
    }

    #[test]
    fn setting_default_model_keeps_an_unspecified_base_url() {
        let temp = tempfile::tempdir().unwrap();
        std::fs::write(
            temp.path().join("models.json"),
            r#"{"providers":{"gw":{"baseUrl":"https://gw.example/v1","headers":{"X-Test":"1"}}}}"#,
        )
        .unwrap();
        save_pi_default_model_at(
            temp.path(),
            &PiDefaultModelConfig {
                provider: "gw".to_string(),
                model: "m1".to_string(),
                base_url: String::new(),
                thinking_level: String::new(),
            },
            None,
        )
        .unwrap();
        let raw = std::fs::read_to_string(temp.path().join("models.json")).unwrap();
        let value: serde_json::Value = serde_json::from_str(&raw).unwrap();
        assert_eq!(value["providers"]["gw"]["baseUrl"], "https://gw.example/v1");
        assert_eq!(value["providers"]["gw"]["headers"]["X-Test"], "1");

        clear_pi_provider_base_url_at(temp.path(), "gw").unwrap();
        let raw = std::fs::read_to_string(temp.path().join("models.json")).unwrap();
        let value: serde_json::Value = serde_json::from_str(&raw).unwrap();
        assert!(value["providers"]["gw"].get("baseUrl").is_none());
        assert_eq!(value["providers"]["gw"]["headers"]["X-Test"], "1");
    }

    #[test]
    fn saving_custom_provider_keeps_unmodeled_fields() {
        let temp = tempfile::tempdir().unwrap();
        std::fs::write(
            temp.path().join("models.json"),
            r#"{"providers":{"gw":{"name":"Old","api":"openai-completions","baseUrl":"https://old.example/v1","apiKey":"sk-inline","headers":{"X-Test":"1"},"models":[{"id":"m1","name":"M1","input":["text","image"],"cost":{"input":1}}]}}}"#,
        )
        .unwrap();
        std::fs::write(
            temp.path().join("auth.json"),
            r#"{"gw":{"type":"api_key","key":"sk-auth"}}"#,
        )
        .unwrap();
        let provider = PiCustomProvider {
            id: "gw2".to_string(),
            display_name: "Gateway".to_string(),
            api: "openai-responses".to_string(),
            base_url: "https://new.example/v1".to_string(),
            credential_configured: false,
            models: vec![PiCustomModel {
                id: "m1".to_string(),
                name: "M1 renamed".to_string(),
                context_window: None,
                max_tokens: None,
            }],
        };
        save_pi_custom_provider_replacing_at(temp.path(), Some("gw"), &provider, None, false)
            .unwrap();
        let raw = std::fs::read_to_string(temp.path().join("models.json")).unwrap();
        let value: serde_json::Value = serde_json::from_str(&raw).unwrap();
        assert!(value["providers"].get("gw").is_none());
        let saved = &value["providers"]["gw2"];
        assert_eq!(saved["apiKey"], "sk-inline");
        assert_eq!(saved["headers"]["X-Test"], "1");
        assert_eq!(saved["name"], "Gateway");
        assert_eq!(saved["api"], "openai-responses");
        assert_eq!(saved["models"][0]["input"][0], "text");
        assert_eq!(saved["models"][0]["cost"]["input"], 1);
        assert_eq!(saved["models"][0]["name"], "M1 renamed");
        let auth = std::fs::read_to_string(temp.path().join("auth.json")).unwrap();
        let auth: serde_json::Value = serde_json::from_str(&auth).unwrap();
        assert!(auth.get("gw").is_none());
        assert_eq!(auth["gw2"]["key"], "sk-auth");
    }

    #[test]
    fn auth_writes_take_the_pi_directory_lock_and_release_it() {
        let temp = tempfile::tempdir().unwrap();
        let auth_path = temp.path().join("auth.json");
        std::fs::write(&auth_path, r#"{"gw":{"type":"api_key","key":"old"}}"#).unwrap();
        let lock_path = auth_lock_path(&auth_path);
        std::fs::create_dir(&lock_path).unwrap();
        let error = match AuthFileLock::acquire(&auth_path, std::time::Duration::from_millis(40)) {
            Err(error) => error,
            Ok(_) => panic!("a fresh Pi lock must not be stolen"),
        };
        assert!(error.contains("being written"));
        assert!(lock_path.is_dir());

        let stale = std::time::SystemTime::now() - std::time::Duration::from_secs(31);
        // Windows 上 `File::open` 打不开目录。
        smelt_sys::set_modified(&lock_path, stale).unwrap();
        update_auth_json(&auth_path, |obj| {
            obj.insert(
                "gw".to_string(),
                serde_json::json!({"type": "api_key", "key": "new"}),
            );
        })
        .unwrap();
        assert!(!lock_path.exists(), "lock must be released after the write");
        let auth: serde_json::Value =
            serde_json::from_str(&std::fs::read_to_string(&auth_path).unwrap()).unwrap();
        assert_eq!(auth["gw"]["key"], "new");
    }

    #[test]
    fn auth_lock_unblocks_when_the_directory_is_removed() {
        let temp = tempfile::tempdir().unwrap();
        let auth_path = temp.path().join("auth.json");
        std::fs::write(&auth_path, "{}").unwrap();
        let lock_path = auth_lock_path(&auth_path);
        std::fs::create_dir(&lock_path).unwrap();
        let lock_for_releaser = lock_path.clone();
        std::thread::spawn(move || {
            std::thread::sleep(std::time::Duration::from_millis(200));
            let _ = std::fs::remove_dir(&lock_for_releaser);
        });
        let started = std::time::Instant::now();
        let lock = AuthFileLock::acquire(&auth_path, std::time::Duration::from_secs(5))
            .expect("目录被删掉后应拿到锁");
        let elapsed = started.elapsed();
        assert!(lock_path.is_dir(), "拿到锁时目录应还在");
        drop(lock);
        assert!(
            elapsed < std::time::Duration::from_secs(2),
            "等到目录删除即可返回，实际 {elapsed:?}"
        );
        assert!(!lock_path.exists(), "锁在 drop 时释放");
    }

    /// provider 已经被删掉了就不该被一次刷新重新造出来。
    #[test]
    fn refreshing_an_unknown_provider_is_an_error_not_an_insert() {
        let temp = tempfile::tempdir().unwrap();
        assert!(replace_pi_provider_models_at(temp.path(), "ghost", &[discovered("m")]).is_err());
    }

    /// key 直接写在 models.json 的 provider 节点上也算配了。
    #[test]
    fn api_key_is_read_from_models_json_too() {
        let temp = tempfile::tempdir().unwrap();
        std::fs::write(
            temp.path().join("models.json"),
            r#"{"providers":{"gw":{"apiKey":"sk-inline"}}}"#,
        )
        .unwrap();
        assert_eq!(
            read_pi_provider_api_key_at(temp.path(), "gw").as_deref(),
            Some("sk-inline")
        );
        assert_eq!(read_pi_provider_api_key_at(temp.path(), "other"), None);
    }

    #[test]
    fn saves_default_model() {
        let temp = tempfile::tempdir().unwrap();
        let config = PiDefaultModelConfig {
            provider: "deepseek".to_string(),
            model: "deepseek-reasoner".to_string(),
            base_url: "https://api.deepseek.com".to_string(),
            thinking_level: "high".to_string(),
        };
        save_pi_default_model_at(temp.path(), &config, Some("sk-test-123456")).unwrap();

        let updated = load_pi_model_settings_at(temp.path()).unwrap();
        assert_eq!(
            updated.default_model,
            Some(PiModelRef {
                provider: "deepseek".into(),
                model: "deepseek-reasoner".into(),
            })
        );
        assert_eq!(updated.thinking_level.as_deref(), Some("high"));
        assert_eq!(
            updated
                .endpoint_overrides
                .get("deepseek")
                .map(String::as_str),
            Some("https://api.deepseek.com")
        );
        assert_eq!(
            read_pi_provider_api_key_at(temp.path(), "deepseek").as_deref(),
            Some("sk-test-123456")
        );
    }

    #[test]
    fn manages_custom_providers() {
        let temp = tempfile::tempdir().unwrap();
        let provider = PiCustomProvider {
            id: "my-gateway".to_string(),
            display_name: "My Gateway".to_string(),
            api: "openai-completions".to_string(),
            base_url: "https://gateway.example.com/v1".to_string(),
            credential_configured: false,
            models: vec![
                PiCustomModel {
                    id: "model-a".to_string(),
                    name: "Model A".to_string(),
                    context_window: Some(128000),
                    max_tokens: Some(4096),
                },
                PiCustomModel {
                    id: "model-b".to_string(),
                    name: "Model B".to_string(),
                    context_window: None,
                    max_tokens: None,
                },
            ],
        };

        save_pi_custom_provider_at(temp.path(), &provider, Some("key-gw-999"), true).unwrap();

        let loaded = load_pi_model_settings_at(temp.path()).unwrap();
        assert_eq!(
            loaded.default_model,
            Some(PiModelRef {
                provider: "my-gateway".into(),
                model: "model-a".into(),
            })
        );
        assert_eq!(loaded.custom_providers.len(), 1);
        let cp = &loaded.custom_providers[0];
        assert_eq!(cp.id, "my-gateway");
        assert_eq!(cp.display_name, "My Gateway");
        assert_eq!(cp.api, "openai-completions");
        assert_eq!(cp.base_url, "https://gateway.example.com/v1");
        assert!(cp.credential_configured);
        assert_eq!(cp.models.len(), 2);
        assert_eq!(cp.models[0].id, "model-a");
        assert_eq!(cp.models[0].context_window, Some(128000));

        // Now remove provider
        remove_pi_custom_provider_at(temp.path(), "my-gateway").unwrap();
        let after_remove = load_pi_model_settings_at(temp.path()).unwrap();
        assert_eq!(after_remove.custom_providers.len(), 0);
    }

    #[test]
    fn custom_model_empty_name_falls_back_to_id() {
        let temp = tempfile::tempdir().unwrap();
        let provider = PiCustomProvider {
            id: "test-provider".to_string(),
            display_name: String::new(),
            api: "openai-completions".to_string(),
            base_url: String::new(),
            credential_configured: false,
            models: vec![PiCustomModel {
                id: "custom-m1".to_string(),
                name: String::new(),
                context_window: None,
                max_tokens: None,
            }],
        };

        save_pi_custom_provider_at(temp.path(), &provider, None, false).unwrap();

        // Check raw models.json
        let raw = std::fs::read_to_string(temp.path().join("models.json")).unwrap();
        let val: serde_json::Value = serde_json::from_str(&raw).unwrap();
        assert_eq!(
            val["providers"]["test-provider"]["name"].as_str(),
            Some("test-provider")
        );
        assert_eq!(
            val["providers"]["test-provider"]["models"][0]["name"].as_str(),
            Some("custom-m1")
        );

        let loaded = load_pi_model_settings_at(temp.path()).unwrap();
        assert_eq!(loaded.custom_providers[0].display_name, "test-provider");
        assert_eq!(loaded.custom_providers[0].models[0].name, "custom-m1");
    }

    #[test]
    fn lists_custom_provider_models_for_the_agent_picker() {
        let temp = tempfile::tempdir().unwrap();
        let provider = PiCustomProvider {
            id: "Token-X".to_string(),
            display_name: "Token-X".to_string(),
            api: "openai-responses".to_string(),
            base_url: "https://model.example/v1".to_string(),
            credential_configured: false,
            models: vec![PiCustomModel {
                id: "Claude-Opus-5".to_string(),
                name: "Claude Opus 5".to_string(),
                context_window: None,
                max_tokens: None,
            }],
        };
        save_pi_custom_provider_at(temp.path(), &provider, None, false).unwrap();
        let choices = list_pi_model_choices_at(temp.path());
        assert!(
            choices
                .iter()
                .any(|choice| { choice.provider == "Token-X" && choice.id == "Claude-Opus-5" }),
            "{choices:?}"
        );
        let groups = group_pi_model_choices(choices);
        assert_eq!(groups.len(), 1);
        assert_eq!(groups[0].provider, "Token-X");
        assert_eq!(groups[0].models.len(), 1);
    }

    #[test]
    fn model_store_catalogs_without_credentials_stay_out_of_the_picker() {
        let temp = tempfile::tempdir().unwrap();
        std::fs::write(
            temp.path().join("auth.json"),
            r#"{"github-copilot":{"type":"oauth","refresh":"r","access":"a"}}"#,
        )
        .unwrap();
        std::fs::write(
            temp.path().join("models-store.json"),
            r#"{
                "github-copilot":{"name":"GitHub Copilot","models":[{"id":"gpt-5","name":"GPT-5"}]},
                "anthropic":{"name":"Anthropic","models":[{"id":"claude-opus-4.5","name":"Opus"}]}
            }"#,
        )
        .unwrap();
        let choices = list_pi_model_choices_at(temp.path());
        assert!(
            choices
                .iter()
                .any(|choice| choice.provider == "github-copilot" && choice.id == "gpt-5"),
            "{choices:?}"
        );
        assert!(
            choices.iter().all(|choice| choice.provider != "anthropic"),
            "{choices:?}"
        );
    }

    #[test]
    fn custom_provider_id_allows_mixed_case_hyphenated_slugs() {
        assert!(validate_custom_provider_id("acme-gateway").is_ok());
        assert!(validate_custom_provider_id("Token-X").is_ok());
        assert!(validate_custom_provider_id("Acme").is_ok());
        assert!(validate_custom_provider_id("a").is_ok());
        assert!(validate_custom_provider_id("gpt4").is_ok());
        assert!(validate_custom_provider_id("a1-b2").is_ok());

        assert!(validate_custom_provider_id("").is_err());
        assert!(validate_custom_provider_id("acme_gateway").is_err());
        assert!(validate_custom_provider_id("1acme").is_err());
        assert!(validate_custom_provider_id("-acme").is_err());
        assert!(validate_custom_provider_id("acme-").is_err());
        assert!(validate_custom_provider_id("acme--gw").is_err());
        assert!(validate_custom_provider_id("token x").is_err());

        // 设置页按种类写字：空的和写错的是两种。
        assert_eq!(
            custom_provider_id_problem(""),
            Some(ProviderInputProblem::IdRequired)
        );
        assert_eq!(
            custom_provider_id_problem("acme_gateway"),
            Some(ProviderInputProblem::IdInvalid)
        );
        assert_eq!(custom_provider_id_problem("Token-X"), None);
    }

    #[test]
    fn api_base_url_must_be_a_full_http_url() {
        assert_eq!(api_base_url_problem("https://api.example.com/v1"), None);
        assert_eq!(api_base_url_problem("http://localhost:11434/v1"), None);
        for bad in ["ftp://example.com", "not-a-url", "http://", ""] {
            assert_eq!(
                api_base_url_problem(bad),
                Some(ProviderInputProblem::BaseUrlInvalid),
                "{bad}"
            );
        }
    }
}

#[cfg(test)]
mod pi_model_settings_integration_tests {
    #[cfg(unix)]
    use crate::pi_model_settings::write_json_file;
    use crate::pi_model_settings::{
        PiCustomModel, PiCustomProvider, PiDefaultModelConfig, PiModelRef,
        load_pi_model_settings_at, remove_pi_custom_provider_at, save_pi_custom_provider_at,
        save_pi_default_model_at,
    };
    #[cfg(unix)]
    use std::path::Path;

    #[test]
    fn pi_model_settings_lifecycle_in_isolated_dir() {
        let temp_dir = std::env::temp_dir().join(format!("smelt-pi-test-{}", uuid::Uuid::new_v4()));
        let _ = std::fs::create_dir_all(&temp_dir);
        let temp = temp_dir.as_path();
        let initial = load_pi_model_settings_at(temp).expect("load initial");
        assert_eq!(initial.default_model, None);
        assert!(initial.custom_providers.is_empty());

        let default_config = PiDefaultModelConfig {
            provider: "deepseek".to_string(),
            model: "deepseek-chat".to_string(),
            base_url: "https://api.deepseek.com".to_string(),
            thinking_level: "low".to_string(),
        };
        save_pi_default_model_at(temp, &default_config, Some("sk-official-key"))
            .expect("save default");

        let custom_provider = PiCustomProvider {
            id: "local-vllm".to_string(),
            display_name: "Local vLLM".to_string(),
            api: "openai-completions".to_string(),
            base_url: "http://localhost:8000/v1".to_string(),
            credential_configured: false,
            models: vec![PiCustomModel {
                id: "qwen-2.5-coder".to_string(),
                name: "Qwen 2.5 Coder 32B".to_string(),
                context_window: Some(65536),
                max_tokens: Some(4096),
            }],
        };
        save_pi_custom_provider_at(temp, &custom_provider, None, false).expect("save custom");

        let reloaded = load_pi_model_settings_at(temp).expect("reload");
        assert_eq!(
            reloaded.default_model,
            Some(PiModelRef {
                provider: "deepseek".into(),
                model: "deepseek-chat".into(),
            })
        );
        assert_eq!(reloaded.thinking_level.as_deref(), Some("low"));
        assert_eq!(
            reloaded
                .endpoint_overrides
                .get("deepseek")
                .map(String::as_str),
            Some("https://api.deepseek.com")
        );
        assert_eq!(reloaded.custom_providers.len(), 1);
        assert_eq!(reloaded.custom_providers[0].id, "local-vllm");
        assert_eq!(reloaded.custom_providers[0].models[0].id, "qwen-2.5-coder");

        remove_pi_custom_provider_at(temp, "local-vllm").expect("remove custom");
        let after_removal = load_pi_model_settings_at(temp).expect("after remove");
        assert!(after_removal.custom_providers.is_empty());
        let _ = std::fs::remove_dir_all(&temp_dir);
    }

    #[cfg(unix)]
    fn file_mode(path: &Path) -> u32 {
        use std::os::unix::fs::PermissionsExt as _;
        std::fs::metadata(path).unwrap().permissions().mode() & 0o777
    }

    #[cfg(unix)]
    fn set_file_mode(path: &Path, mode: u32) {
        use std::os::unix::fs::PermissionsExt as _;
        std::fs::set_permissions(path, std::fs::Permissions::from_mode(mode)).unwrap();
    }

    /// 用户把写着令牌的配置 `chmod 600` 了，改一次设置不能让它变成谁都能读；
    /// 特意放开的权限也不该被我们改掉。
    #[cfg(unix)]
    #[test]
    fn rewriting_keeps_the_existing_file_mode() {
        let temp = tempfile::tempdir().unwrap();
        let path = temp.path().join("mcp.json");
        for mode in [0o600, 0o640, 0o644] {
            std::fs::write(&path, "{}").unwrap();
            set_file_mode(&path, mode);
            write_json_file(&path, &serde_json::json!({ "mcpServers": {} }), false).unwrap();
            assert_eq!(file_mode(&path), mode, "原来是 {mode:o}");
        }
    }

    #[cfg(unix)]
    #[test]
    fn new_files_are_private_and_auth_is_always_tightened() {
        let temp = tempfile::tempdir().unwrap();
        let fresh = temp.path().join("models.json");
        write_json_file(&fresh, &serde_json::json!({}), false).unwrap();
        assert_eq!(file_mode(&fresh), 0o600, "新建的配置里可能会写进令牌");

        let auth = temp.path().join("auth.json");
        std::fs::write(&auth, "{}").unwrap();
        set_file_mode(&auth, 0o644);
        write_json_file(&auth, &serde_json::json!({}), true).unwrap();
        assert_eq!(file_mode(&auth), 0o600);
    }

    /// dotfiles 把 `~/.pi/agent/mcp.json` 链到仓库里：写的是仓库里那份，链接保持原样。
    #[cfg(unix)]
    #[test]
    fn rewriting_through_a_symlink_updates_the_target_and_keeps_the_link() {
        let temp = tempfile::tempdir().unwrap();
        let dotfiles = temp.path().join("dotfiles");
        let agent = temp.path().join("agent");
        std::fs::create_dir_all(&dotfiles).unwrap();
        std::fs::create_dir_all(&agent).unwrap();
        let target = dotfiles.join("mcp.json");
        std::fs::write(&target, "{}").unwrap();
        set_file_mode(&target, 0o600);
        let link = agent.join("mcp.json");
        // 相对链接：相对的是链接所在目录，不是进程当前目录。
        std::os::unix::fs::symlink("../dotfiles/mcp.json", &link).unwrap();

        write_json_file(&link, &serde_json::json!({ "k": 1 }), false).unwrap();

        assert!(
            std::fs::symlink_metadata(&link)
                .unwrap()
                .file_type()
                .is_symlink(),
            "链接不能被换成普通文件"
        );
        let written: serde_json::Value =
            serde_json::from_str(&std::fs::read_to_string(&target).unwrap()).unwrap();
        assert_eq!(written["k"], 1);
        assert_eq!(file_mode(&target), 0o600);
        let leftovers: Vec<_> = std::fs::read_dir(&agent)
            .unwrap()
            .chain(std::fs::read_dir(&dotfiles).unwrap())
            .map(|entry| entry.unwrap().file_name())
            .filter(|name| name.to_string_lossy().contains(".tmp."))
            .collect();
        assert!(leftovers.is_empty(), "临时文件没清掉：{leftovers:?}");
    }

    #[cfg(unix)]
    #[test]
    fn dangling_symlink_is_filled_in_instead_of_replaced() {
        let temp = tempfile::tempdir().unwrap();
        let target = temp.path().join("store").join("mcp.json");
        let link = temp.path().join("mcp.json");
        std::os::unix::fs::symlink(&target, &link).unwrap();

        write_json_file(&link, &serde_json::json!({}), false).unwrap();

        assert!(
            std::fs::symlink_metadata(&link)
                .unwrap()
                .file_type()
                .is_symlink()
        );
        assert!(target.is_file());
        assert_eq!(file_mode(&target), 0o600);
    }

    #[cfg(unix)]
    #[test]
    fn symlink_loops_are_reported() {
        let temp = tempfile::tempdir().unwrap();
        let a = temp.path().join("a.json");
        let b = temp.path().join("b.json");
        std::os::unix::fs::symlink(&b, &a).unwrap();
        std::os::unix::fs::symlink(&a, &b).unwrap();
        assert!(write_json_file(&a, &serde_json::json!({}), false).is_err());
    }
}
