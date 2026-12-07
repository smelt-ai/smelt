//! 技能放在哪、谁读得到、怎么搬：用户级和项目级的通用目录、旧位置、各家 agent 自己的目录，
//! 以及导入、换作用范围、同名选主、补兼容链接、移进回收目录。技能面板（`skills.*`）和能力库
//! （`pi.plugins.*`）共用这一份。

pub mod agents;
pub(crate) mod fsx;
pub mod ops;
pub mod scan;
#[cfg(all(test, unix))]
mod tests;
