//! `~/.smelt` 数据根目录的唯一解析入口。
//!
//! 存在的理由是一次真实事故：仓库里曾有 37 处各自 `dirs::home_dir().join(".smelt")`，
//! 没有任何重定向手段，于是 `cargo test` 会直接读写开发者本人的数据目录——实测能
//! 写 `app.log`/`daemon.log`、创建 `bin/`、改主库权限，甚至和正在跑的 smeltd 并发
//! 打开同一个 SQLite。测试和生产共用一份状态，迟早出事。
//!
//! 因此这里同时提供两道防线：
//! 1. `SMELT_HOME` 显式重定向，供集成测试与多实例调试使用；
//! 2. 测试二进制自动落进程专属沙箱。指向真实 `~/.smelt` 的 `SMELT_HOME` 不能把
//!    测试放出去——那正是这套沙箱要拦的事故。指向别处的路径（临时目录、父进程
//!    导出的沙箱）仍然生效。子进程不是测试二进制，必须靠 `export_to` 把沙箱传下去。
//!
//! 沙箱随测试进程结束而废弃，但测试框架没有全局收尾，进程自己删不掉它。所以由
//! 后来的测试进程清掉主人已经不在的沙箱；测试拉起的 smeltd 则经
//! [`TEST_OWNER_PID_ENV`] 跟着测试进程退出，不在沙箱里留孤儿。

use std::ffi::OsString;
use std::path::{Path, PathBuf};
use std::sync::OnceLock;

/// 数据根目录，默认 `~/.smelt`。
///
/// 测试二进制里，指向真实 home 的 `SMELT_HOME` 会被沙箱盖住。其它显式路径优先。
pub fn smelt_home() -> Option<PathBuf> {
    resolve(
        std::env::var_os("SMELT_HOME"),
        running_under_test().then(test_sandbox),
        dirs::home_dir(),
    )
}

/// smeltd 的本机连接口，在 `~/.smelt` 顶层。启动锁等文件名由它推出来（见 smeltd
/// `bind_single_instance`），同样要登记在 [`DECLARED_ENTRIES`] 里。
pub const SMELTD_SOCK: &str = "smeltd.sock";

/// `~/.smelt` 顶层登记过的条目：名字和谁在读写。
///
/// 设置里的「清理残留」只留这里的条目，别的一律当历史残留删掉。所以**往 `~/.smelt` 顶层
/// 新放任何文件或目录都要在这里登记**，不然用户一清理就没了。条目里面的东西归各自主人管，
/// 这里只看顶层。插件的数据一律放 `plugin-data/<插件 id>/`，不另占顶层。
pub const DECLARED_ENTRIES: &[&str] = &[
    // 运行时主库（smelt-store）。
    "smelt.sqlite3",
    // 客户端库（smelt-client-store），也存自更新状态。
    "client.sqlite3",
    // 应用日志和它轮转出来的上一代（smelt-sys `app_log`）。
    "app.log",
    "app.log.1",
    // 守护自身的生命周期日志、本机连接口，和启动时串行化 bind 的锁、Windows 的单实例锁
    // （smeltd `bind_single_instance`）。
    "daemon.log",
    SMELTD_SOCK,
    "smeltd.lock",
    "smeltd.instance.lock",
    // 运行时和客户端各自的 iroh 身份（smelt-iroh）。
    "iroh-secret",
    "client-iroh-secret",
    // 自更新的锁（smelt-client `updater`）和安装器的临时目录。
    "update.lock",
    "app-launch-gate.lock",
    "app-runtime.lock",
    "installer",
    // 托管的可执行文件：smeltd、smelt-agent、smelt 命令等。
    "bin",
    // 进程间的运行状态：插件挂载快照、MCP 网关（agent `mcp-gateway-client.ts`）。
    "run",
    // `smelt-agent x` 的 Bun 下载缓存（`cache/bun-x/`）、用户插件/覆写态字节码缓存（`cache/plugins/`）
    // 与手机终端传来的暂存图片（smeltd `terminal_stage_image`，`cache/terminal-images/`）。
    "cache",
    // 运行时升级下载、解包的临时目录（smeltd `runtime_upgrade`）。
    "staging",
    // 给 Pi 装的状态扩展（smeltd）。
    "integrations",
    // 智能体的 space、记忆、子智能体子会话（smelt-model `agent_paths`）。
    "agents",
    "memory",
    "subagents",
    // 新对话、自动化的托管工作目录。
    "workspaces",
    // 旧位置的技能，技能面板和能力库还在扫（smelt-core `skills`）。
    "skills",
    // 删掉的插件和技能先挪到这里。
    "trash",
    // 用户插件和每个插件自己的数据。
    "plugins",
    "plugin-data",
    // 装好的 MCP 插件，一个插件一个目录（smelt-core `mcp_plugins`）。
    "mcp",
    // Linux 远程桌面（`install.sh --with-desktop`）。
    "desktop",
    // 本机自签名身份的备份（`scripts/setup-codesign-identity.sh`），删了就找不回密码。
    "codesign",
    // Finder 自己放的，不归我们管。
    ".DS_Store",
];

/// 插件 id 合不合规矩：ASCII 字母、数字和 `.`、`-`、`_`，不以 `.` 开头。id 直接当 `~/.smelt`
/// 下的目录名用（`plugins/<id>`、`plugin-data/<id>`、`mcp/<id>`），所以不能带路径分隔符，也不能是
/// `.`、`..`。
pub fn is_valid_plugin_id(id: &str) -> bool {
    !id.is_empty()
        && !id.starts_with('.')
        && id
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'.' | b'-' | b'_'))
}

/// SQLite 在主库旁边放的伴生文件。
const SQLITE_COMPANIONS: &[&str] = &["-wal", "-shm", "-journal"];

/// `~/.smelt` 顶层的这个名字登记过没有（见 [`DECLARED_ENTRIES`]）。登记的 SQLite 库连同
/// 它的 `-wal`、`-shm`、`-journal` 都算。
pub fn is_declared_entry(name: &str) -> bool {
    DECLARED_ENTRIES.iter().any(|entry| {
        name == *entry
            || entry.ends_with(".sqlite3")
                && name
                    .strip_prefix(entry)
                    .is_some_and(|suffix| SQLITE_COMPANIONS.contains(&suffix))
    })
}

/// 装没装远程桌面：`install.sh --with-desktop` 会把虚拟屏幕的启动脚本放进
/// `~/.smelt/desktop/bin`。只认 Linux，macOS 上的本机运行时没有这套。
pub fn remote_desktop_installed() -> bool {
    cfg!(target_os = "linux")
        && smelt_home().is_some_and(|home| home.join("desktop/bin/display").is_file())
}

/// 纯函数形式，便于用例覆盖分支而不去动进程级环境变量。
fn resolve(
    explicit: Option<OsString>,
    sandbox: Option<PathBuf>,
    home: Option<PathBuf>,
) -> Option<PathBuf> {
    let real = home.as_ref().map(|home| home.join(".smelt"));
    let explicit = explicit
        .filter(|value| !value.is_empty())
        .map(PathBuf::from);
    if let Some(sandbox) = sandbox {
        if let Some(explicit) = explicit
            && real.as_ref().is_none_or(|real| &explicit != real)
        {
            return Some(explicit);
        }
        return Some(sandbox);
    }
    explicit.or(real)
}

/// 当前可执行文件的真实路径（已沿软链接解析到底）。
///
/// macOS 的 `std::env::current_exe()`（`_NSGetExecutablePath`）和 Windows 的
/// `GetModuleFileNameW` 都不会解开启动时经过的软链接，经 `/usr/local/bin/smelt`
/// 或 `mklink` 入口启动时会留在软链接目录，导致找不到随包工具或反推出错误目录。
/// Windows 上使用 `dunce::canonicalize` 去掉 `\\?\` 扩展前缀，避免破坏外部启动参数。
/// 若运行中二进制已被删除或替换导致规范化失败，会回落到原始路径；需要写软链接的场景
/// 必须自行严格 `canonicalize` 并在失败时报错，不得回落原值。
pub fn current_exe() -> std::io::Result<PathBuf> {
    Ok(resolve_exe_path(std::env::current_exe()?))
}

fn resolve_exe_path(exe: PathBuf) -> PathBuf {
    canonicalize_path(&exe).unwrap_or(exe)
}

#[cfg(windows)]
fn canonicalize_path(path: &Path) -> std::io::Result<PathBuf> {
    dunce::canonicalize(path)
}

#[cfg(not(windows))]
fn canonicalize_path(path: &Path) -> std::io::Result<PathBuf> {
    std::fs::canonicalize(path)
}

/// 当前进程是不是 cargo 构建出来的测试二进制。
pub fn running_under_test() -> bool {
    test_profile_dir().is_some()
}

/// 测试二进制所属的 cargo profile 目录（`target/<profile>`），`cargo build` 出的 smeltd
/// 等分发物就在这里。不是测试二进制返回 `None`。
///
/// 判据是可执行文件还留在 `target/<profile>/build/<包>/<哈希>/out/` 里：cargo 的
/// test/bench 可执行文件只在这里，`cargo run`（`target/debug/smelt`）和安装后的二进制
/// 都是拷出来的。cargo 换布局时这里会悄悄判错、用例直接写开发者真实的 `~/.smelt`
/// （升 Rust 1.100 时出过一次），由下面测试里的
/// `this_very_test_binary_is_detected_and_sandboxed_away_from_real_home` 拦。
pub fn test_profile_dir() -> Option<&'static Path> {
    static PROFILE: OnceLock<Option<PathBuf>> = OnceLock::new();
    PROFILE
        .get_or_init(|| {
            let exe = current_exe().ok()?;
            let out = exe.parent()?;
            let build = out.parent()?.parent()?.parent()?;
            let under_target = build
                .ancestors()
                .any(|ancestor| ancestor.file_name().is_some_and(|name| name == "target"));
            (out.file_name()? == "out" && build.file_name()? == "build" && under_target)
                .then(|| build.parent().map(Path::to_path_buf))
                .flatten()
        })
        .as_deref()
}

const SANDBOX_PREFIX: &str = "smelt-test-home-";

/// 测试进程把自己的 pid 经这个变量交给它拉起的 smeltd，守护见这个 pid 退出就跟着退出。
///
/// smeltd 自成进程组，被 launchd 收养，测试进程退出时它收不到任何信号。不跟着退，
/// 它就一直开着沙箱里的库和映像，沙箱也删不干净。
pub const TEST_OWNER_PID_ENV: &str = "SMELT_TEST_OWNER_PID";

/// 拉起本进程的测试进程 pid。不是测试拉起的返回 `None`。
pub fn test_owner_pid() -> Option<i32> {
    std::env::var(TEST_OWNER_PID_ENV)
        .ok()?
        .parse()
        .ok()
        .filter(|pid| *pid > 1)
}

/// 每个测试进程一个沙箱，互不干扰；同一进程内多次调用必须稳定，否则用例写进去的
/// 东西下一次就读不到了。
fn test_sandbox() -> PathBuf {
    static SANDBOX: OnceLock<PathBuf> = OnceLock::new();
    SANDBOX
        .get_or_init(|| {
            let tmp = std::env::temp_dir();
            remove_abandoned_sandboxes(&tmp, pid_is_alive);
            tmp.join(format!("{SANDBOX_PREFIX}{}", std::process::id()))
                .join(".smelt")
        })
        .clone()
}

/// 删掉主人已经退出的沙箱。主人就是目录名里那个 pid。
///
/// pid 被系统复用时会把废弃沙箱误认作还在用，只是晚些再删，不会删错。
fn remove_abandoned_sandboxes(tmp: &Path, alive: impl Fn(u32) -> bool) {
    let Ok(entries) = std::fs::read_dir(tmp) else {
        return;
    };
    for entry in entries.flatten() {
        let Some(owner) = entry
            .file_name()
            .to_str()
            .and_then(|name| name.strip_prefix(SANDBOX_PREFIX))
            .and_then(|pid| pid.parse::<u32>().ok())
        else {
            continue;
        };
        if owner != std::process::id() && !alive(owner) {
            let _ = std::fs::remove_dir_all(entry.path());
        }
    }
}

/// `EPERM` 说明进程在、只是不归我们管，也算活着。
#[cfg(unix)]
fn pid_is_alive(pid: u32) -> bool {
    let Ok(pid) = libc::pid_t::try_from(pid) else {
        return false;
    };
    if pid <= 0 {
        return false;
    }
    // 先落到变量里：`unsafe { … }` 开头的一行会被当成语句，后面的 `||` 就成了闭包。
    // 紧接着读 errno，中间不能再有系统调用。
    // SAFETY: 参数全是整数、不碰内存；信号 0 只做存在和权限检查，pid ≤ 0（进程组、
    // 全体）上面已排除。
    let signalled = unsafe { libc::kill(pid, 0) } == 0;
    signalled || std::io::Error::last_os_error().raw_os_error() == Some(libc::EPERM)
}

/// 打不开但拒绝访问，说明进程在、只是不归我们管，也算活着。进程对象在最后一个句柄
/// 关掉前一直在，所以还要看它退出没有。
#[cfg(windows)]
fn pid_is_alive(pid: u32) -> bool {
    use windows_sys::Win32::Foundation::{
        CloseHandle, ERROR_ACCESS_DENIED, GetLastError, STILL_ACTIVE,
    };
    use windows_sys::Win32::System::Threading::{
        GetExitCodeProcess, OpenProcess, PROCESS_QUERY_LIMITED_INFORMATION,
    };

    // SAFETY: 只传整数参数；失败返回空句柄，下面判空。
    let process = unsafe { OpenProcess(PROCESS_QUERY_LIMITED_INFORMATION, 0, pid) };
    if process.is_null() {
        // SAFETY: 无参数，只读本线程的错误码。
        return unsafe { GetLastError() } == ERROR_ACCESS_DENIED;
    }
    let mut code = 0u32;
    // SAFETY: process 是上面打开并判过非空的句柄；code 是本地可写的 u32。
    let queried = unsafe { GetExitCodeProcess(process, &mut code) } != 0;
    // SAFETY: process 由本函数打开，只关这一次，之后不再用。
    unsafe { CloseHandle(process) };
    // 查不到退出码时当它活着：只是晚些再删，不会删错。
    !queried || code == STILL_ACTIVE as u32
}

/// 把当前解析结果显式传给子进程。
///
/// 沙箱是**按进程**判定的：子进程不在 cargo 的编译目录里，自己会认定"非测试"从而
/// 回落到真实 home。所以隔离必须沿进程树传播，否则第一个子进程就漏了——测试拉起的
/// smeltd 会直接跑去开发者真实的 `~/.smelt` 开库，正是这套机制要拦的事故。
///
/// 测试进程还会带上自己的 pid（[`TEST_OWNER_PID_ENV`]）。中间隔着非测试进程时，
/// 这个变量随环境继承下去，不在这里覆盖。
pub fn export_to(command: &mut std::process::Command) {
    if let Some(root) = smelt_home() {
        command.env("SMELT_HOME", root);
    }
    if running_under_test() {
        command.env(TEST_OWNER_PID_ENV, std::process::id().to_string());
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn declared_databases_cover_their_sqlite_companions_only() {
        assert!(is_declared_entry("smelt.sqlite3"));
        assert!(is_declared_entry("smelt.sqlite3-wal"));
        assert!(is_declared_entry("client.sqlite3-shm"));
        assert!(!is_declared_entry("smelt.sqlite3.bak-v38"));
        assert!(!is_declared_entry("smelt.sqlite3-wal.old"));
        assert!(!is_declared_entry("app.log-wal"), "只有库才有伴生文件");
        assert!(is_declared_entry("bin"));
        assert!(!is_declared_entry("models"));
    }

    #[test]
    fn explicit_override_wins_over_sandbox_and_home() {
        let resolved = resolve(
            Some(OsString::from("/tmp/explicit")),
            Some(PathBuf::from("/tmp/sandbox")),
            Some(PathBuf::from("/Users/someone")),
        );
        assert_eq!(resolved, Some(PathBuf::from("/tmp/explicit")));
    }

    #[test]
    fn empty_override_is_ignored_so_a_blank_env_cannot_point_at_the_filesystem_root() {
        let resolved = resolve(
            Some(OsString::new()),
            None,
            Some(PathBuf::from("/Users/someone")),
        );
        assert_eq!(resolved, Some(PathBuf::from("/Users/someone/.smelt")));
    }

    #[test]
    fn real_home_override_does_not_escape_the_sandbox() {
        let home = PathBuf::from("/Users/someone");
        let real = home.join(".smelt");
        let resolved = resolve(
            Some(real.as_os_str().to_os_string()),
            Some(PathBuf::from("/tmp/sandbox")),
            Some(home),
        );
        assert_eq!(resolved, Some(PathBuf::from("/tmp/sandbox")));
    }

    #[test]
    fn sandbox_shadows_real_home_when_no_override_is_set() {
        let resolved = resolve(
            None,
            Some(PathBuf::from("/tmp/sandbox")),
            Some(PathBuf::from("/Users/someone")),
        );
        assert_eq!(resolved, Some(PathBuf::from("/tmp/sandbox")));
    }

    #[test]
    fn falls_back_to_real_home_only_outside_tests() {
        let resolved = resolve(None, None, Some(PathBuf::from("/Users/someone")));
        assert_eq!(resolved, Some(PathBuf::from("/Users/someone/.smelt")));
    }

    #[test]
    fn this_very_test_binary_is_detected_and_sandboxed_away_from_real_home() {
        assert!(
            running_under_test(),
            "测试二进制必须被识别，否则用例会写进开发者真实的 ~/.smelt"
        );
        let home = smelt_home().expect("沙箱路径必定存在");
        let real = dirs::home_dir().map(|home| home.join(".smelt"));
        assert_ne!(Some(home), real);
    }

    #[test]
    fn sandbox_is_stable_within_a_process() {
        assert_eq!(test_sandbox(), test_sandbox());
    }

    #[test]
    fn exported_env_lets_a_child_process_land_in_the_same_sandbox() {
        let mut command = std::process::Command::new("/bin/echo");
        export_to(&mut command);
        let exported = command
            .get_envs()
            .find(|(key, _)| *key == "SMELT_HOME")
            .and_then(|(_, value)| value)
            .map(PathBuf::from);
        assert_eq!(exported, smelt_home());
        assert_ne!(exported, dirs::home_dir().map(|home| home.join(".smelt")));
    }

    #[test]
    fn exported_env_names_this_test_process_as_the_owner() {
        let mut command = std::process::Command::new("/bin/echo");
        export_to(&mut command);
        let owner = command
            .get_envs()
            .find(|(key, _)| *key == TEST_OWNER_PID_ENV)
            .and_then(|(_, value)| value)
            .and_then(|value| value.to_str())
            .map(str::to_string);
        assert_eq!(owner, Some(std::process::id().to_string()));
    }

    #[test]
    fn abandoned_sandboxes_are_removed_and_live_ones_kept() {
        let stamp = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .unwrap()
            .as_nanos();
        let tmp =
            std::env::temp_dir().join(format!("smelt-paths-sweep-{}-{stamp}", std::process::id()));
        let dead = tmp.join(format!("{SANDBOX_PREFIX}101")).join(".smelt");
        let live = tmp.join(format!("{SANDBOX_PREFIX}202")).join(".smelt");
        let mine = tmp
            .join(format!("{SANDBOX_PREFIX}{}", std::process::id()))
            .join(".smelt");
        let unrelated = tmp.join(format!("{SANDBOX_PREFIX}not-a-pid"));
        for dir in [&dead, &live, &mine, &unrelated] {
            std::fs::create_dir_all(dir).unwrap();
        }

        remove_abandoned_sandboxes(&tmp, |pid| pid == 202);

        assert!(!tmp.join(format!("{SANDBOX_PREFIX}101")).exists());
        assert!(live.exists());
        assert!(mine.exists(), "自己的沙箱不能删，哪怕判活出错");
        assert!(unrelated.exists(), "名字对不上 pid 的目录不归这里管");
        std::fs::remove_dir_all(tmp).unwrap();
    }

    #[test]
    fn liveness_check_sees_this_process_and_not_a_reaped_child() {
        assert!(pid_is_alive(std::process::id()));
        #[cfg(unix)]
        let mut child = std::process::Command::new("/usr/bin/true").spawn().unwrap();
        #[cfg(windows)]
        let mut child = std::process::Command::new("cmd")
            .args(["/C", "exit"])
            .spawn()
            .unwrap();
        let pid = child.id();
        child.wait().unwrap();
        assert!(!pid_is_alive(pid));
    }

    #[cfg(unix)]
    #[test]
    fn resolve_exe_path_follows_chained_symlinks() {
        let stamp = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .unwrap()
            .as_nanos();
        let root =
            std::env::temp_dir().join(format!("smelt-paths-exe-{}-{stamp}", std::process::id()));
        std::fs::create_dir_all(&root).unwrap();
        let real = root.join("real-smelt");
        let managed = root.join("managed-smelt");
        let system = root.join("system-smelt");
        std::fs::write(&real, "").unwrap();
        std::os::unix::fs::symlink(&real, &managed).unwrap();
        std::os::unix::fs::symlink(&managed, &system).unwrap();

        assert_eq!(
            resolve_exe_path(system),
            std::fs::canonicalize(&real).unwrap()
        );

        let missing = root.join("missing-smelt");
        assert_eq!(resolve_exe_path(missing.clone()), missing);
        std::fs::remove_dir_all(root).unwrap();
    }

    #[test]
    fn current_exe_resolves_to_real_file() {
        let exe = current_exe().unwrap();
        let meta = std::fs::symlink_metadata(&exe).unwrap();
        assert!(meta.is_file());
        assert!(!meta.file_type().is_symlink());
    }
}
