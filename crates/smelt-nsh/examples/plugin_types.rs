//! 给仓库里的内置插件生成类型声明，供 `scripts/check-plugin-types.sh` 跑 tsc。
//!
//! `plugin_types <plugins 目录>`：在该目录下写 `.nsh/types/`、`.nsh/tsconfig.json`，没有
//! `tsconfig.json` 时补一份，跟 `smelt plugin types` 同一套生成逻辑，只是共享模块只从这个目录找。
//! 整个 plugins/ 就成了一个 TS 项目，所有内置插件一次查完。
//!
//! 做成 example 而不是 smelt 的子命令：`cargo test`（CI 里的 nextest）会顺带编 example，
//! 用的是测试那一套依赖特性；单为生成类型另编 smelt 要多花几分钟。

use std::{path::PathBuf, process::ExitCode};

fn main() -> ExitCode {
    let Some(dir) = std::env::args_os().nth(1).map(PathBuf::from) else {
        eprintln!("用法：plugin_types <plugins 目录>");
        return ExitCode::FAILURE;
    };
    let sources = [smelt_nsh::SourceDir {
        path: dir.clone(),
        source: smelt_nsh::PluginSource::Builtin,
        watch: false,
    }];
    match smelt_nsh::write_plugin_types(&dir, &sources) {
        Ok(_) => ExitCode::SUCCESS,
        Err(error) => {
            eprintln!("{error}");
            ExitCode::FAILURE
        }
    }
}
