//! 往别的 shell 的命令行里拼词时怎么引用：交互终端的启动命令、各家 agent 跑的 hook 命令，
//! 都要按跑它的那个 shell 写。

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ShellKind {
    Posix,
    PowerShell,
    Cmd,
}

impl ShellKind {
    /// 把一个参数作为单个词拼进命令。常规路径（字母数字含非 ASCII，加 `/ : . - _`）在三种
    /// shell 里都不用引号，原样返回。cmd 没有能转义 `"` 和 `%` 的引号，碰到它们返回 None，
    /// 调用方别拼。
    pub fn quote(self, value: &str) -> Option<String> {
        if !value.is_empty()
            && value
                .chars()
                .all(|ch| ch.is_alphanumeric() || matches!(ch, '-' | '_' | '.' | '/' | ':'))
        {
            return Some(value.to_string());
        }
        match self {
            Self::Posix => Some(format!("'{}'", value.replace('\'', "'\"'\"'"))),
            // PowerShell 把弯引号也当单引号，单引号字符串里一律写两遍。
            Self::PowerShell => {
                let mut quoted = String::with_capacity(value.len() + 2);
                quoted.push('\'');
                for ch in value.chars() {
                    if matches!(ch, '\'' | '\u{2018}' | '\u{2019}' | '\u{201A}' | '\u{201B}') {
                        quoted.push(ch);
                    }
                    quoted.push(ch);
                }
                quoted.push('\'');
                Some(quoted)
            }
            Self::Cmd => (!value.contains(['"', '%'])).then(|| format!("\"{value}\"")),
        }
    }

    /// 把要跑的程序拼在命令开头。PowerShell 把开头带引号的串当字符串表达式，不执行，
    /// 要加调用运算符 `&`。
    pub fn program(self, path: &str) -> Option<String> {
        let quoted = self.quote(path)?;
        Some(if self == Self::PowerShell && quoted.starts_with('\'') {
            format!("& {quoted}")
        } else {
            quoted
        })
    }
}

#[cfg(test)]
mod tests {
    use super::ShellKind::{self, Cmd, Posix, PowerShell};

    const ALL: [ShellKind; 3] = [Posix, PowerShell, Cmd];

    #[test]
    fn plain_words_and_paths_stay_bare_in_every_shell() {
        for shell in ALL {
            for word in [
                "abc-1_2.3",
                "/Users/w/.smelt/bin/smelt-notify",
                "C:/Users/张三/.smelt/bin/smelt-notify.exe",
            ] {
                assert_eq!(shell.quote(word).as_deref(), Some(word), "{shell:?}");
                assert_eq!(shell.program(word).as_deref(), Some(word), "{shell:?}");
            }
        }
    }

    #[test]
    fn quoting_follows_the_shell() {
        assert_eq!(Posix.quote("it's").as_deref(), Some(r#"'it'"'"'s'"#));
        assert_eq!(
            PowerShell.quote(r"C:\Users\o'neil\a b.ts").as_deref(),
            Some(r"'C:\Users\o''neil\a b.ts'")
        );
        assert_eq!(
            PowerShell.quote("a\u{2019}b").as_deref(),
            Some("'a\u{2019}\u{2019}b'")
        );
        assert_eq!(
            Cmd.quote(r"C:\Users\w\a b.ts").as_deref(),
            Some(r#""C:\Users\w\a b.ts""#)
        );
        assert_eq!(Cmd.quote("50%"), None);
        assert_eq!(Cmd.quote(r#"a"b"#), None);
    }

    #[test]
    fn quoted_programs_are_invoked_in_powershell() {
        let path = "C:/Users/John Doe/smelt-notify.exe";
        assert_eq!(
            Posix.program(path).as_deref(),
            Some("'C:/Users/John Doe/smelt-notify.exe'")
        );
        assert_eq!(
            PowerShell.program(path).as_deref(),
            Some("& 'C:/Users/John Doe/smelt-notify.exe'")
        );
        assert_eq!(
            Cmd.program(path).as_deref(),
            Some("\"C:/Users/John Doe/smelt-notify.exe\"")
        );
    }
}
