//! 进程树。
//!
//! Unix 上根进程 `setpgid`，终止信号打到整个组。Windows 上根进程放进 Job Object，
//! `JOB_OBJECT_LIMIT_KILL_ON_JOB_CLOSE`：这个值丢掉、或者守护进程退出，组里的
//! 子进程和它们再拉起来的孙子一起结束。没有把「进程组」模拟成一串 `TerminateProcess`。

use std::io;
#[cfg(windows)]
use std::path::PathBuf;
use std::process::{Child, Command, ExitStatus};

/// 这个 pid 的进程还在。`pid == 0` 不是一个进程。
pub fn pid_is_alive(pid: u32) -> bool {
    if pid == 0 {
        return false;
    }
    #[cfg(unix)]
    {
        let Ok(pid) = i32::try_from(pid) else {
            return false;
        };
        if pid <= 0 {
            return false;
        }
        // SAFETY: 参数全是整数、不碰内存；信号 0 只做存在和权限检查，pid ≤ 0 上面已排除。
        let signalled = unsafe { libc::kill(pid, 0) } == 0;
        signalled || io::Error::last_os_error().raw_os_error() == Some(libc::EPERM)
    }
    #[cfg(windows)]
    {
        windows::pid_is_alive(pid)
    }
    #[cfg(not(any(unix, windows)))]
    {
        false
    }
}

/// 结束这个 pid。Unix 是 `SIGKILL`，Windows 是 `TerminateProcess`。
/// 进程已经不在时返回 `Ok`。
pub fn terminate_pid(pid: u32) -> io::Result<()> {
    if pid == 0 {
        return Ok(());
    }
    #[cfg(unix)]
    {
        let pid = i32::try_from(pid).map_err(|_| io::Error::other("pid out of range"))?;
        if pid <= 0 {
            return Ok(());
        }
        // SAFETY: 只传整数；pid ≤ 0（进程组、全体）上面已排除。
        if unsafe { libc::kill(pid, libc::SIGKILL) } == 0 {
            return Ok(());
        }
        let error = io::Error::last_os_error();
        if error.raw_os_error() == Some(libc::ESRCH) {
            Ok(())
        } else {
            Err(error)
        }
    }
    #[cfg(windows)]
    {
        windows::terminate_pid(pid)
    }
    #[cfg(not(any(unix, windows)))]
    {
        Err(io::Error::new(
            io::ErrorKind::Unsupported,
            "can't kill processes on this platform",
        ))
    }
}

/// 一个进程和它的后代。丢掉这个值时，Windows 上的 Job 句柄关闭，整棵树被杀掉。
/// Unix 上 drop 不发信号，和 `std::process::Child` 一样，调用方要自己 `kill`。
pub struct ProcessTree {
    child: Child,
    #[cfg(windows)]
    job: windows::OwnedHandle,
}

impl ProcessTree {
    /// 拉起 `command`。它和之后它自己拉起的子进程属于同一棵树。
    pub fn spawn(command: &mut Command) -> io::Result<Self> {
        Self::spawn_inner(command, false)
    }

    /// 和 [`spawn`] 一样，Windows 上额外带 `CREATE_NO_WINDOW`，不弹出控制台。
    pub fn spawn_no_window(command: &mut Command) -> io::Result<Self> {
        Self::spawn_inner(command, true)
    }

    pub fn pid(&self) -> u32 {
        self.child.id()
    }

    pub fn id(&self) -> u32 {
        self.pid()
    }

    /// 取走子进程的 stdout、stderr 管道（拉起时要设成 `Stdio::piped()`，否则是 `None`）。
    pub fn take_output(
        &mut self,
    ) -> (
        Option<std::process::ChildStdout>,
        Option<std::process::ChildStderr>,
    ) {
        (self.child.stdout.take(), self.child.stderr.take())
    }

    /// 请这棵树自己收尾。Unix 向进程组发 `SIGTERM`。Windows 没有对应的信号，
    /// 这里直接结束整棵树。
    pub fn terminate(&self) -> io::Result<()> {
        #[cfg(unix)]
        {
            let pid = i32::try_from(self.child.id()).unwrap_or(i32::MAX);
            // SAFETY: 只传整数；pid > 1，-pid 指这个子进程自己的进程组，不会打到全体或 init。
            if pid > 1 && unsafe { libc::kill(-pid, libc::SIGTERM) } != 0 {
                let error = io::Error::last_os_error();
                if error.raw_os_error() != Some(libc::ESRCH) {
                    return Err(error);
                }
            }
            Ok(())
        }
        #[cfg(windows)]
        {
            self.kill()
        }
        #[cfg(not(any(unix, windows)))]
        {
            Err(io::Error::new(
                io::ErrorKind::Unsupported,
                "can't kill a process tree on this platform",
            ))
        }
    }

    /// 立刻结束整棵树。Unix 是 `SIGKILL` 进程组，Windows 是 `TerminateJobObject`。
    pub fn kill(&self) -> io::Result<()> {
        #[cfg(unix)]
        {
            let pid = i32::try_from(self.child.id()).unwrap_or(i32::MAX);
            // SAFETY: 同上，pid > 1，-pid 是这个子进程自己的进程组。
            if pid > 1 && unsafe { libc::kill(-pid, libc::SIGKILL) } != 0 {
                let error = io::Error::last_os_error();
                if error.raw_os_error() != Some(libc::ESRCH) {
                    return Err(error);
                }
            }
            Ok(())
        }
        #[cfg(windows)]
        {
            windows::terminate_job(self.job.raw())
        }
        #[cfg(not(any(unix, windows)))]
        {
            Err(io::Error::new(
                io::ErrorKind::Unsupported,
                "can't kill a process tree on this platform",
            ))
        }
    }

    pub fn try_wait(&mut self) -> io::Result<Option<ExitStatus>> {
        self.child.try_wait()
    }

    pub fn wait(&mut self) -> io::Result<ExitStatus> {
        self.child.wait()
    }

    fn spawn_inner(command: &mut Command, no_window: bool) -> io::Result<Self> {
        #[cfg(unix)]
        {
            use std::os::unix::process::CommandExt;
            let _ = no_window;
            let child = command.process_group(0).spawn()?;
            Ok(Self { child })
        }
        #[cfg(windows)]
        {
            windows::spawn_in_job(command, no_window)
        }
        #[cfg(not(any(unix, windows)))]
        {
            let _ = (command, no_window);
            Err(io::Error::new(
                io::ErrorKind::Unsupported,
                "process trees aren't available on this platform",
            ))
        }
    }
}

/// 让一棵已经登记的进程树停下来。
///
/// Unix 打到进程组：`Interrupt` 是 `SIGTERM`，`Kill` 是 `SIGKILL`。
/// Windows 没有这两个信号。两种都结束已登记的 Job；没登记过的 pid 只结束它自己。
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum TreeSignal {
    Interrupt,
    Kill,
}

pub fn signal_tree(pid: u32, signal: TreeSignal) -> io::Result<()> {
    if pid <= 1 {
        return Ok(());
    }
    #[cfg(unix)]
    {
        let signo = match signal {
            TreeSignal::Interrupt => libc::SIGTERM,
            TreeSignal::Kill => libc::SIGKILL,
        };
        let pid = i32::try_from(pid).map_err(|_| io::Error::other("pid out of range"))?;
        // SAFETY: 只传整数；函数开头已排除 pid ≤ 1，-pid 不会是全体或本进程组。
        if unsafe { libc::kill(-pid, signo) } == 0 {
            return Ok(());
        }
        let error = io::Error::last_os_error();
        if error.raw_os_error() == Some(libc::ESRCH) {
            Ok(())
        } else {
            Err(error)
        }
    }
    #[cfg(windows)]
    {
        let _ = signal;
        windows::signal_tree(pid)
    }
    #[cfg(not(any(unix, windows)))]
    {
        let _ = signal;
        Err(io::Error::new(
            io::ErrorKind::Unsupported,
            "can't kill a process tree on this platform",
        ))
    }
}

/// 放开这棵树的 Job。Windows 上句柄关掉之后，`KILL_ON_JOB_CLOSE` 会收掉还活着的
/// 后代。Unix 的进程组不靠这个值，调用是空的。
pub fn release_tree(pid: u32) {
    #[cfg(windows)]
    windows::release_tree(pid);
    #[cfg(not(windows))]
    {
        let _ = pid;
    }
}

/// 这个进程的创建时间。Windows 用 `GetProcessTimes`。其它平台不在这里查。
pub fn process_started_at(pid: u32) -> Option<std::time::SystemTime> {
    #[cfg(windows)]
    {
        windows::process_started_at(pid)
    }
    #[cfg(not(windows))]
    {
        let _ = pid;
        None
    }
}

/// 升级接班：等前任 `pid` 退出，最多等 `grace`；到时还没退就结束它，并等它真的退出。
/// 返回是否动手结束了它。
///
/// 只认创建时间早于本进程的那个 pid：前任先拉起本进程再退出，pid 之后被系统复用给的
/// 进程一定建得比本进程晚，不碰。查创建时间、等待、结束用的是同一个句柄，中途不会换成
/// 别的进程。
#[cfg(windows)]
pub fn retire_predecessor(pid: u32, grace: std::time::Duration) -> io::Result<bool> {
    windows::retire_predecessor(pid, grace)
}

/// 脱离当前控制台拉起一个进程，调用方不等它。守护进程用这个，避免被桌面的
/// Job 带着一起退出。
///
/// Windows 上给它一个自己的隐藏控制台（`CREATE_NO_WINDOW`），不用 `DETACHED_PROCESS`。
/// 完全没有控制台的进程再拉起控制台程序时，没带 `CREATE_NO_WINDOW` 的子进程会各自
/// 弹出一个看得见的控制台（对话的 session host、下载解压的 curl/tar 都是）。有了隐藏
/// 控制台，子进程默认继承它，整棵树都不弹窗。
pub fn spawn_detached(command: &mut Command) -> io::Result<Child> {
    #[cfg(unix)]
    {
        use std::os::unix::process::CommandExt;
        command.process_group(0).spawn()
    }
    #[cfg(windows)]
    {
        use std::os::windows::process::CommandExt;
        // CREATE_NO_WINDOW | CREATE_NEW_PROCESS_GROUP。不要加 DETACHED_PROCESS：
        // 两者同时给时 CREATE_NO_WINDOW 被忽略，进程就没有控制台了。
        const FLAGS: u32 = CREATE_NO_WINDOW | 0x0000_0200;
        const CREATE_BREAKAWAY_FROM_JOB: u32 = 0x0100_0000;
        const ERROR_ACCESS_DENIED: i32 = 5;
        match command
            .creation_flags(FLAGS | CREATE_BREAKAWAY_FROM_JOB)
            .spawn()
        {
            // 启动我们的终端、IDE 或 CI 把我们放进了不许脱离的 Job，带这个标志的
            // CreateProcess 直接拒绝。留在 Job 里也比起不来强，只是会随那个 Job 一起结束。
            Err(error) if error.raw_os_error() == Some(ERROR_ACCESS_DENIED) => {
                command.creation_flags(FLAGS).spawn()
            }
            result => result,
        }
    }
    #[cfg(not(any(unix, windows)))]
    {
        let _ = command;
        Err(io::Error::new(
            io::ErrorKind::Unsupported,
            "can't detach from the launching process on this platform",
        ))
    }
}

#[cfg(windows)]
pub fn process_executable(pid: u32) -> io::Result<PathBuf> {
    windows::process_executable(pid)
}

#[cfg(windows)]
pub fn same_user_as_current(pid: u32) -> io::Result<bool> {
    windows::same_user_as_current(pid)
}

/// 一次 `OpenProcess` 同时取出「是不是当前用户」和映像路径。
/// 分两次打开的话，两次之间这个 pid 可能已经被复用。
#[cfg(windows)]
pub fn peer_user_and_executable(pid: u32) -> io::Result<(bool, PathBuf)> {
    windows::peer_user_and_executable(pid)
}

#[cfg(windows)]
pub fn current_user_key() -> io::Result<String> {
    windows::current_user_key()
}

/// 子进程必须已经带 `CREATE_SUSPENDED` 拉起。放进 Job、恢复线程，并按 pid 登记。
/// 登记失败时进程会被结束，不会留下一个挂起的、也不在 Job 里的进程。
#[cfg(windows)]
pub fn attach_suspended(pid: u32) -> io::Result<()> {
    windows::attach_suspended(pid)
}

/// 进程已经在跑。立刻放进 Job 并登记。来不及在 `CreateProcess` 之前挂起时用，
/// 例如 ConPTY 拉起的 shell。失败时进程还在，调用方决定要不要结束它。
#[cfg(windows)]
pub fn attach_running(pid: u32) -> io::Result<()> {
    windows::attach_running(pid)
}

#[cfg(windows)]
pub const CREATE_SUSPENDED: u32 = 0x0000_0004;

#[cfg(windows)]
pub const CREATE_NO_WINDOW: u32 = 0x0800_0000;

#[cfg(windows)]
mod windows {
    use super::{Command, ProcessTree};
    use std::collections::HashMap;
    use std::ffi::OsString;
    use std::io;
    use std::os::windows::ffi::OsStringExt;
    use std::os::windows::io::AsRawHandle;
    use std::os::windows::process::CommandExt;
    use std::path::PathBuf;
    use std::sync::{Mutex, OnceLock};
    use std::time::{Duration, SystemTime, UNIX_EPOCH};
    use windows_sys::Win32::Foundation::{
        CloseHandle, ERROR_ACCESS_DENIED, ERROR_INVALID_PARAMETER, FILETIME, GetLastError, HANDLE,
        INVALID_HANDLE_VALUE, WAIT_OBJECT_0, WAIT_TIMEOUT,
    };
    use windows_sys::Win32::Security::{
        GetLengthSid, GetTokenInformation, TOKEN_QUERY, TOKEN_USER, TokenUser,
    };
    use windows_sys::Win32::System::Diagnostics::ToolHelp::{
        CreateToolhelp32Snapshot, TH32CS_SNAPTHREAD, THREADENTRY32, Thread32First, Thread32Next,
    };
    use windows_sys::Win32::System::JobObjects::{
        AssignProcessToJobObject, CreateJobObjectW, JOB_OBJECT_LIMIT_KILL_ON_JOB_CLOSE,
        JOBOBJECT_EXTENDED_LIMIT_INFORMATION, JobObjectExtendedLimitInformation,
        SetInformationJobObject, TerminateJobObject,
    };
    use windows_sys::Win32::System::Threading::{
        GetCurrentProcess, GetProcessTimes, INFINITE, OpenProcess, OpenProcessToken, OpenThread,
        PROCESS_QUERY_LIMITED_INFORMATION, PROCESS_SET_QUOTA, PROCESS_SYNCHRONIZE,
        PROCESS_TERMINATE, QueryFullProcessImageNameW, ResumeThread, THREAD_SUSPEND_RESUME,
        TerminateProcess, WaitForSingleObject,
    };

    const CREATE_SUSPENDED: u32 = 0x0000_0004;
    const CREATE_NO_WINDOW: u32 = 0x0800_0000;

    pub struct OwnedHandle(HANDLE);

    // SAFETY: OwnedHandle 独占一个内核对象句柄，只在 Drop 里关；Windows
    // 句柄可以在任意线程使用和关闭。
    unsafe impl Send for OwnedHandle {}
    // SAFETY: &OwnedHandle 只交出句柄值；内核对象的这些 API 允许多线程同时调用。
    unsafe impl Sync for OwnedHandle {}

    impl OwnedHandle {
        pub fn raw(&self) -> HANDLE {
            self.0
        }
    }

    impl Drop for OwnedHandle {
        fn drop(&mut self) {
            if !self.0.is_null() && self.0 != INVALID_HANDLE_VALUE {
                // SAFETY: 句柄归这个 OwnedHandle 独占，判过有效，只在这里关一次。
                unsafe { CloseHandle(self.0) };
            }
        }
    }

    pub fn pid_is_alive(pid: u32) -> bool {
        // SAFETY: 只传整数参数；失败返回空句柄，下面判空。
        let process = unsafe {
            OpenProcess(
                PROCESS_QUERY_LIMITED_INFORMATION | PROCESS_SYNCHRONIZE,
                0,
                pid,
            )
        };
        if process.is_null() {
            // SAFETY: 无参数，只读本线程的错误码。
            return unsafe { GetLastError() } == ERROR_ACCESS_DENIED;
        }
        // 句柄带 SYNCHRONIZE。进程退出后这个句柄变成有信号。
        // `GetExitCodeProcess == STILL_ACTIVE` 会把真的以 259 退出的进程当成还活着。
        // SAFETY: process 是上面打开并判过非空的句柄；超时 0 只查状态不等待。
        let running = unsafe { WaitForSingleObject(process, 0) } == WAIT_TIMEOUT;
        // SAFETY: process 由本函数打开，只关这一次。
        unsafe { CloseHandle(process) };
        running
    }

    pub fn terminate_pid(pid: u32) -> io::Result<()> {
        // SAFETY: 只传整数参数；失败返回空句柄，下面判空。
        let process = unsafe { OpenProcess(PROCESS_TERMINATE | PROCESS_SYNCHRONIZE, 0, pid) };
        if process.is_null() {
            let error = io::Error::last_os_error();
            if error.raw_os_error() == Some(ERROR_ACCESS_DENIED as i32) {
                return Err(error);
            }
            return Ok(());
        }
        // SAFETY: process 是上面打开并判过非空的句柄，带 PROCESS_TERMINATE 权限。
        let killed = unsafe { TerminateProcess(process, 1) } != 0;
        if killed {
            // SAFETY: process 仍有效，带 SYNCHRONIZE 权限。
            unsafe { WaitForSingleObject(process, INFINITE) };
        }
        // SAFETY: process 由本函数打开，只关这一次。
        unsafe { CloseHandle(process) };
        if killed {
            Ok(())
        } else {
            Err(io::Error::last_os_error())
        }
    }

    pub fn terminate_job(job: HANDLE) -> io::Result<()> {
        // SAFETY: 只传句柄值和整数；句柄由内核校验，无效时调用失败返回 0。
        if unsafe { TerminateJobObject(job, 1) } == 0 {
            Err(io::Error::last_os_error())
        } else {
            Ok(())
        }
    }

    pub fn spawn_in_job(command: &mut Command, no_window: bool) -> io::Result<ProcessTree> {
        let mut flags = CREATE_SUSPENDED;
        if no_window {
            flags |= CREATE_NO_WINDOW;
        }
        let mut child = command.creation_flags(flags).spawn()?;
        let job = match prepare_job() {
            Ok(job) => job,
            Err(error) => {
                let _ = terminate_pid(child.id());
                let _ = child.wait();
                return Err(error);
            }
        };
        // SAFETY: job 由 OwnedHandle 持有、有效；child 还活着，它的句柄由 Child 持有。
        let assigned = unsafe { AssignProcessToJobObject(job.raw(), child.as_raw_handle()) } != 0;
        let assign_error = if assigned {
            None
        } else {
            Some(io::Error::last_os_error())
        };
        if let Err(error) = resume_process(child.id()) {
            let _ = terminate_pid(child.id());
            let _ = child.wait();
            return Err(error);
        }
        if let Some(error) = assign_error {
            // 没放进 Job 的树，杀掉再报错。不能留下一个「调用方以为在 Job 里」的进程。
            let _ = terminate_pid(child.id());
            let _ = child.wait();
            return Err(error);
        }
        Ok(ProcessTree { child, job })
    }

    fn prepare_job() -> io::Result<OwnedHandle> {
        // SAFETY: 两个空指针表示默认安全属性、不命名；失败返回空句柄，下面判空。
        let job = unsafe { CreateJobObjectW(std::ptr::null(), std::ptr::null()) };
        if job.is_null() {
            return Err(io::Error::last_os_error());
        }
        let job = OwnedHandle(job);
        // SAFETY: JOBOBJECT_EXTENDED_LIMIT_INFORMATION 是纯整数的 C 结构，全零是合法值。
        let mut info: JOBOBJECT_EXTENDED_LIMIT_INFORMATION = unsafe { std::mem::zeroed() };
        info.BasicLimitInformation.LimitFlags = JOB_OBJECT_LIMIT_KILL_ON_JOB_CLOSE;
        // SAFETY: job 有效；info 是本地值，类型与 JobObjectExtendedLimitInformation 对应，
        // 长度如实传入。
        let ok = unsafe {
            SetInformationJobObject(
                job.raw(),
                JobObjectExtendedLimitInformation,
                (&info as *const JOBOBJECT_EXTENDED_LIMIT_INFORMATION).cast(),
                std::mem::size_of_val(&info) as u32,
            )
        };
        if ok == 0 {
            return Err(io::Error::last_os_error());
        }
        Ok(job)
    }

    fn resume_process(pid: u32) -> io::Result<()> {
        // SAFETY: 只传整数参数；失败返回空或 INVALID_HANDLE_VALUE，下面判。
        let snapshot = unsafe { CreateToolhelp32Snapshot(TH32CS_SNAPTHREAD, 0) };
        if snapshot.is_null() || snapshot == INVALID_HANDLE_VALUE {
            return Err(io::Error::last_os_error());
        }
        let _snapshot = OwnedHandle(snapshot);
        // SAFETY: THREADENTRY32 是纯整数的 C 结构，全零是合法值。
        let mut entry: THREADENTRY32 = unsafe { std::mem::zeroed() };
        entry.dwSize = std::mem::size_of::<THREADENTRY32>() as u32;
        let mut resumed = false;
        // SAFETY: snapshot 有效（_snapshot 持有）；entry 是本地值，dwSize 已按结构大小填好。
        if unsafe { Thread32First(snapshot, &mut entry) } == 0 {
            return Err(io::Error::other(
                "the suspended process has no thread to resume",
            ));
        }
        loop {
            if entry.th32OwnerProcessID == pid {
                // SAFETY: 只传整数参数；失败返回空句柄，下面判空。
                let thread = unsafe { OpenThread(THREAD_SUSPEND_RESUME, 0, entry.th32ThreadID) };
                if !thread.is_null() {
                    // SAFETY: thread 是上面打开并判过非空的句柄，带 THREAD_SUSPEND_RESUME 权限。
                    let previous = unsafe { ResumeThread(thread) };
                    // SAFETY: thread 由本循环打开，只关这一次。
                    unsafe { CloseHandle(thread) };
                    if previous == u32::MAX {
                        return Err(io::Error::last_os_error());
                    }
                    resumed = true;
                }
            }
            entry.dwSize = std::mem::size_of::<THREADENTRY32>() as u32;
            // SAFETY: 同 Thread32First：snapshot 有效，entry 的 dwSize 刚重新填好。
            if unsafe { Thread32Next(snapshot, &mut entry) } == 0 {
                break;
            }
        }
        if resumed {
            Ok(())
        } else {
            Err(io::Error::other(
                "the suspended process has no thread to resume",
            ))
        }
    }

    pub fn process_executable(pid: u32) -> io::Result<PathBuf> {
        let process = open_query(pid)?;
        let _process = OwnedHandle(process);
        image_path(process)
    }

    pub fn same_user_as_current(pid: u32) -> io::Result<bool> {
        Ok(peer_user_and_executable(pid)?.0)
    }

    pub fn peer_user_and_executable(pid: u32) -> io::Result<(bool, PathBuf)> {
        let process = open_query(pid)?;
        let _process = OwnedHandle(process);
        // SAFETY: 无参数，返回本进程的伪句柄，不用关。
        let current = user_sid_bytes(unsafe { GetCurrentProcess() })?;
        let peer = user_sid_bytes(process)?;
        let executable = image_path(process)?;
        Ok((current == peer, executable))
    }

    fn open_query(pid: u32) -> io::Result<HANDLE> {
        // SAFETY: 只传整数参数；失败返回空句柄，下面判空。
        let process = unsafe { OpenProcess(PROCESS_QUERY_LIMITED_INFORMATION, 0, pid) };
        if process.is_null() {
            Err(io::Error::last_os_error())
        } else {
            Ok(process)
        }
    }

    fn image_path(process: HANDLE) -> io::Result<PathBuf> {
        let mut buf = vec![0u16; 32 * 1024];
        let mut len = buf.len() as u32;
        // SAFETY: process 有效（调用方持有）；buf 可写，len 如实给出容量，函数最多写这么多个 u16。
        let ok = unsafe { QueryFullProcessImageNameW(process, 0, buf.as_mut_ptr(), &mut len) };
        if ok == 0 {
            return Err(io::Error::last_os_error());
        }
        Ok(PathBuf::from(OsString::from_wide(&buf[..len as usize])))
    }

    pub fn current_user_key() -> io::Result<String> {
        // SAFETY: 无参数，返回本进程的伪句柄，不用关。
        let bytes = user_sid_bytes(unsafe { GetCurrentProcess() })?;
        Ok(bytes.iter().map(|byte| format!("{byte:02x}")).collect())
    }

    fn user_sid_bytes(process: HANDLE) -> io::Result<Vec<u8>> {
        let mut token: HANDLE = std::ptr::null_mut();
        // SAFETY: process 有效（调用方持有）；token 是本地可写的句柄变量。
        if unsafe { OpenProcessToken(process, TOKEN_QUERY, &mut token) } == 0 {
            return Err(io::Error::last_os_error());
        }
        let _token = OwnedHandle(token);
        let mut needed = 0u32;
        // SAFETY: 缓冲传空、长度 0，只问所需长度；needed 是本地可写的 u32。
        unsafe {
            GetTokenInformation(token, TokenUser, std::ptr::null_mut(), 0, &mut needed);
        }
        if needed == 0 {
            return Err(io::Error::last_os_error());
        }
        let mut buffer = vec![0u8; needed as usize];
        // SAFETY: buffer 可写，长度 needed 如实传入；token 由 _token 持有、有效。
        if unsafe {
            GetTokenInformation(
                token,
                TokenUser,
                buffer.as_mut_ptr().cast(),
                needed,
                &mut needed,
            )
        } == 0
        {
            return Err(io::Error::last_os_error());
        }
        // SAFETY: GetTokenInformation 成功时 buffer 开头是一份完整的 TOKEN_USER；Vec<u8>
        // 不保证对齐，所以按不对齐读出一份副本。
        let user = unsafe { buffer.as_ptr().cast::<TOKEN_USER>().read_unaligned() };
        let sid = user.User.Sid;
        if sid.is_null() {
            return Err(io::Error::other("the process token has no user SID"));
        }
        // SAFETY: sid 判过非空，指向 buffer 里 GetTokenInformation 填好的 SID，buffer 还活着。
        let len = unsafe { GetLengthSid(sid) } as usize;
        if len == 0 {
            return Err(io::Error::other(
                "the process token's user SID has length 0",
            ));
        }
        let mut bytes = vec![0u8; len];
        // SAFETY: sid 指向 buffer 里长 len 字节的 SID；bytes 是新分配的 len 字节，两者不重叠。
        unsafe {
            std::ptr::copy_nonoverlapping(sid.cast::<u8>(), bytes.as_mut_ptr(), len);
        }
        Ok(bytes)
    }

    fn jobs() -> &'static Mutex<HashMap<u32, OwnedHandle>> {
        static JOBS: OnceLock<Mutex<HashMap<u32, OwnedHandle>>> = OnceLock::new();
        JOBS.get_or_init(|| Mutex::new(HashMap::new()))
    }

    /// 哪一步失败都结束进程。挂起的进程不会自己跑起来，留着只会让等它退出的人一直等。
    pub fn attach_suspended(pid: u32) -> io::Result<()> {
        match assign_and_resume(pid) {
            Ok(job) => {
                remember(pid, job);
                Ok(())
            }
            Err(error) => {
                let _ = terminate_pid(pid);
                Err(error)
            }
        }
    }

    fn assign_and_resume(pid: u32) -> io::Result<OwnedHandle> {
        let job = prepare_job()?;
        let process = open_for_job(pid)?;
        // SAFETY: job 由 OwnedHandle 持有；process 是 open_for_job 刚打开的有效句柄。
        let assigned = unsafe { AssignProcessToJobObject(job.raw(), process) } != 0;
        let assign_error = (!assigned).then(io::Error::last_os_error);
        // SAFETY: process 由本函数打开，只关这一次。
        unsafe { CloseHandle(process) };
        if let Some(error) = assign_error {
            return Err(error);
        }
        resume_process(pid)?;
        Ok(job)
    }

    pub fn attach_running(pid: u32) -> io::Result<()> {
        let job = prepare_job()?;
        let process = open_for_job(pid)?;
        // SAFETY: job 由 OwnedHandle 持有；process 是 open_for_job 刚打开的有效句柄。
        let assigned = unsafe { AssignProcessToJobObject(job.raw(), process) } != 0;
        // SAFETY: process 由本函数打开，只关这一次。
        unsafe { CloseHandle(process) };
        if !assigned {
            return Err(io::Error::last_os_error());
        }
        remember(pid, job);
        Ok(())
    }

    pub fn signal_tree(pid: u32) -> io::Result<()> {
        let guard = jobs().lock().unwrap_or_else(|poison| poison.into_inner());
        if let Some(job) = guard.get(&pid) {
            return terminate_job(job.raw());
        }
        drop(guard);
        terminate_pid(pid)
    }

    pub fn release_tree(pid: u32) {
        jobs()
            .lock()
            .unwrap_or_else(|poison| poison.into_inner())
            .remove(&pid);
    }

    pub fn process_started_at(pid: u32) -> Option<SystemTime> {
        // SAFETY: 只传整数参数；失败返回空句柄，下面判空。
        let process = unsafe { OpenProcess(PROCESS_QUERY_LIMITED_INFORMATION, 0, pid) };
        if process.is_null() {
            return None;
        }
        let process = OwnedHandle(process);
        let ticks = creation_ticks(process.raw()).ok()?;
        // FILETIME 是从 1601-01-01 起的 100 纳秒。到 Unix 纪元是 11_644_473_600 秒。
        const EPOCH_DIFF: u64 = 11_644_473_600 * 10_000_000;
        let unix_100ns = ticks.checked_sub(EPOCH_DIFF)?;
        let secs = unix_100ns / 10_000_000;
        let nanos = (unix_100ns % 10_000_000) * 100;
        UNIX_EPOCH.checked_add(Duration::new(secs, nanos as u32))
    }

    /// 进程的创建时间，FILETIME 的 100 纳秒刻度。
    fn creation_ticks(process: HANDLE) -> io::Result<u64> {
        let mut created = FILETIME::default();
        let mut exited = FILETIME::default();
        let mut kernel = FILETIME::default();
        let mut user = FILETIME::default();
        // SAFETY: process 有效（调用方持有）；四个 FILETIME 都是本地可写的值。
        if unsafe { GetProcessTimes(process, &mut created, &mut exited, &mut kernel, &mut user) }
            == 0
        {
            return Err(io::Error::last_os_error());
        }
        Ok((u64::from(created.dwHighDateTime) << 32) | u64::from(created.dwLowDateTime))
    }

    pub fn retire_predecessor(pid: u32, grace: Duration) -> io::Result<bool> {
        // SAFETY: 无参数，返回本进程的伪句柄，不用关。
        let ours = creation_ticks(unsafe { GetCurrentProcess() })?;
        retire_if_born_before(pid, grace, ours)
    }

    /// [`retire_predecessor`] 的本体。`born_before` 单独拿出来，测试才能对自己拉起的
    /// 子进程走「结束它」那条路。
    pub(super) fn retire_if_born_before(
        pid: u32,
        grace: Duration,
        born_before: u64,
    ) -> io::Result<bool> {
        // SAFETY: 只传整数参数；失败返回空句柄，下面判空。
        let process = unsafe {
            OpenProcess(
                PROCESS_QUERY_LIMITED_INFORMATION | PROCESS_SYNCHRONIZE | PROCESS_TERMINATE,
                0,
                pid,
            )
        };
        if process.is_null() {
            let error = io::Error::last_os_error();
            // 已经退出、pid 也没被复用。
            if error.raw_os_error() == Some(ERROR_INVALID_PARAMETER as i32) {
                return Ok(false);
            }
            return Err(error);
        }
        let process = OwnedHandle(process);
        if creation_ticks(process.raw())? >= born_before {
            return Ok(false);
        }
        let millis = u32::try_from(grace.as_millis()).unwrap_or(INFINITE - 1);
        // SAFETY: process 由 OwnedHandle 持有、有效，带 SYNCHRONIZE 权限。
        match unsafe { WaitForSingleObject(process.raw(), millis) } {
            WAIT_OBJECT_0 => return Ok(false),
            WAIT_TIMEOUT => {}
            _ => return Err(io::Error::last_os_error()),
        }
        // SAFETY: process 有效，带 PROCESS_TERMINATE 权限。
        if unsafe { TerminateProcess(process.raw(), 1) } == 0 {
            let error = io::Error::last_os_error();
            // 恰好在这一刻自己退了。
            // SAFETY: process 有效；超时 0 只查状态不等待。
            if unsafe { WaitForSingleObject(process.raw(), 0) } == WAIT_OBJECT_0 {
                return Ok(false);
            }
            return Err(error);
        }
        // TerminateProcess 只是发起。等它真的退出，它手里的管道实例和锁才都关掉。
        // SAFETY: process 有效，带 SYNCHRONIZE 权限。
        unsafe { WaitForSingleObject(process.raw(), INFINITE) };
        Ok(true)
    }

    fn open_for_job(pid: u32) -> io::Result<HANDLE> {
        // SAFETY: 只传整数参数；失败返回空句柄，下面判空。
        let process = unsafe { OpenProcess(PROCESS_SET_QUOTA | PROCESS_TERMINATE, 0, pid) };
        if process.is_null() {
            Err(io::Error::last_os_error())
        } else {
            Ok(process)
        }
    }

    fn remember(pid: u32, job: OwnedHandle) {
        jobs()
            .lock()
            .unwrap_or_else(|poison| poison.into_inner())
            .insert(pid, job);
    }
}

#[cfg(all(test, windows))]
mod tests {
    use std::process::{Child, Command, Stdio};
    use std::time::{Duration, Instant};

    use super::retire_predecessor;
    use super::windows::retire_if_born_before;

    /// 一个会自己跑上半分钟的子进程。
    fn long_running() -> Child {
        Command::new("ping")
            .args(["-n", "30", "127.0.0.1"])
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .spawn()
            .unwrap()
    }

    /// pid 被复用给比本进程晚建的进程时不碰它：本进程拉起的子进程就是这种。
    #[test]
    fn a_process_started_after_us_is_never_terminated() {
        let mut child = long_running();
        let retired = retire_predecessor(child.id(), Duration::from_millis(50)).unwrap();
        assert!(!retired);
        assert!(child.try_wait().unwrap().is_none(), "子进程不该被结束");
        let _ = child.kill();
        let _ = child.wait();
    }

    /// 到时还没退出的前任被结束，返回时已经真的退出。
    #[test]
    fn a_predecessor_still_running_after_the_grace_is_terminated() {
        let mut child = long_running();
        let retired =
            retire_if_born_before(child.id(), Duration::from_millis(50), u64::MAX).unwrap();
        assert!(retired);
        let status = child.try_wait().unwrap().expect("返回时前任应该已经退出");
        assert_eq!(status.code(), Some(1));
    }

    /// 前任已经退出时立刻返回，不等满宽限期。
    #[test]
    fn a_predecessor_that_already_exited_is_not_waited_for() {
        let mut child = long_running();
        child.kill().unwrap();
        child.wait().unwrap();
        let started = Instant::now();
        let retired = retire_if_born_before(child.id(), Duration::from_secs(30), u64::MAX).unwrap();
        assert!(!retired);
        assert!(started.elapsed() < Duration::from_secs(5));
    }
}
