//! 交互终端起哪个 shell、怎么起；往命令行里拼参数的引用见 `smelt_core::shell`。
//!
//! Unix 用 `$SHELL`，起成 login + interactive。Windows 和 Windows Terminal、VS Code 的
//! 默认一致：PowerShell 7（`pwsh`）→ 系统自带的 Windows PowerShell 5.1 → `COMSPEC`（cmd）。
//! `COMSPEC` 是给批处理和 `system()` 用的命令解释器，不是用户的交互 shell；自动化和后台
//! 任务的单行命令仍走 `cmd /d /c`（见 `smelt_model::automation`）。

pub(crate) use smelt_core::shell::ShellKind;

#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct TerminalShell {
    pub(crate) program: String,
    pub(crate) kind: ShellKind,
}

impl TerminalShell {
    /// 每次起终端时现查：用户装上 pwsh 之后新开的终端就用它，不用重启守护。
    pub(crate) fn detect() -> Self {
        #[cfg(windows)]
        {
            windows_shell()
        }
        #[cfg(not(windows))]
        {
            let program = std::env::var("SHELL")
                .ok()
                .filter(|shell| !shell.trim().is_empty())
                .unwrap_or_else(|| "/bin/zsh".to_string());
            Self {
                program,
                kind: ShellKind::Posix,
            }
        }
    }

    /// `launch`：项目「+」悬浮菜单的 Claude Code / Codex 快捷入口——把要跑的命令直接编进
    /// 启动命令行，而不是等 shell 起来后再补发按键。这样从根上没有「shell 是否已经在读
    /// stdin」的时序问题；命令跑完留在一个正常的交互 shell 里，之后就是一个普通会话。
    pub(crate) fn launch_args(&self, launch: Option<&str>) -> Vec<String> {
        match (self.kind, launch) {
            // interactive + login：用户级 CLI 安装器通常把 PATH 写进 .zshrc，只用 `-lc`
            // 读不到，Dock 启动的 smeltd 又只有系统 PATH。
            (ShellKind::Posix, Some(launch)) => vec![
                "-ilc".to_string(),
                format!("{launch}; exec {} -l", self.program),
            ],
            (ShellKind::Posix, None) => vec!["-l".to_string()],
            // 照常读用户的 profile（相当于 login shell 读 rc），-NoExit 跑完命令留在提示符。
            (ShellKind::PowerShell, Some(launch)) => vec![
                "-NoLogo".to_string(),
                "-NoExit".to_string(),
                "-Command".to_string(),
                launch.to_string(),
            ],
            (ShellKind::PowerShell, None) => vec!["-NoLogo".to_string()],
            // cmd 不读 AutoRun（/d），/k 跑完命令留在提示符。
            (ShellKind::Cmd, Some(launch)) => {
                vec!["/d".to_string(), "/k".to_string(), launch.to_string()]
            }
            (ShellKind::Cmd, None) => vec!["/d".to_string(), "/k".to_string()],
        }
    }
}

#[cfg(windows)]
fn windows_shell() -> TerminalShell {
    use std::path::{Path, PathBuf};

    // 应用商店装的 pwsh 是 WindowsApps 下的执行别名（重解析点），跟随它取元数据会失败，
    // 只看链接本身在不在。
    fn exists(path: &Path) -> bool {
        path.symlink_metadata().is_ok()
    }

    let on_path = || {
        std::env::split_paths(&std::env::var_os("PATH")?)
            .map(|dir| dir.join("pwsh.exe"))
            .find(|path| exists(path))
    };
    let installed_pwsh = || {
        let root = std::env::var_os("ProgramFiles")?;
        Some(PathBuf::from(root).join(r"PowerShell\7\pwsh.exe")).filter(|path| exists(path))
    };
    let system_root = std::env::var("SystemRoot").unwrap_or_else(|_| r"C:\Windows".to_string());
    let windows_powershell = || {
        Some(Path::new(&system_root).join(r"System32\WindowsPowerShell\v1.0\powershell.exe"))
            .filter(|path| exists(path))
    };
    if let Some(path) = on_path()
        .or_else(installed_pwsh)
        .or_else(windows_powershell)
    {
        return TerminalShell {
            program: path.to_string_lossy().into_owned(),
            kind: ShellKind::PowerShell,
        };
    }
    let program = std::env::var("COMSPEC")
        .ok()
        .filter(|shell| exists(Path::new(shell)))
        .unwrap_or_else(|| {
            Path::new(&system_root)
                .join(r"System32\cmd.exe")
                .to_string_lossy()
                .into_owned()
        });
    TerminalShell {
        program,
        kind: ShellKind::Cmd,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn shell(program: &str, kind: ShellKind) -> TerminalShell {
        TerminalShell {
            program: program.to_string(),
            kind,
        }
    }

    #[test]
    fn agent_launch_stays_in_an_interactive_shell_afterwards() {
        let launch = Some("claude --dangerously-skip-permissions");
        assert_eq!(
            shell("/bin/zsh", ShellKind::Posix).launch_args(launch),
            [
                "-ilc",
                "claude --dangerously-skip-permissions; exec /bin/zsh -l"
            ]
        );
        assert_eq!(
            shell("/bin/zsh", ShellKind::Posix).launch_args(None),
            ["-l"]
        );
        assert_eq!(
            shell("pwsh.exe", ShellKind::PowerShell).launch_args(launch),
            [
                "-NoLogo",
                "-NoExit",
                "-Command",
                "claude --dangerously-skip-permissions"
            ]
        );
        assert_eq!(
            shell("pwsh.exe", ShellKind::PowerShell).launch_args(None),
            ["-NoLogo"]
        );
        assert_eq!(
            shell("cmd.exe", ShellKind::Cmd).launch_args(launch),
            ["/d", "/k", "claude --dangerously-skip-permissions"]
        );
        assert_eq!(
            shell("cmd.exe", ShellKind::Cmd).launch_args(None),
            ["/d", "/k"]
        );
    }

    #[cfg(windows)]
    #[test]
    fn windows_prefers_powershell() {
        assert_eq!(TerminalShell::detect().kind, ShellKind::PowerShell);
    }
}
