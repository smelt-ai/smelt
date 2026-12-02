//! 把运行时那台机器上的文件拉进本机缓存，交给系统预览（Quick Look、手机上的系统查看器）。
//!
//! 用现成的分段读 `fs.read`，一段一次调用：调用方一段一段地推（[`begin`] 后反复 [`step`]），
//! 进度和取消都在调用方手里，不用另开一路进度事件。没下完的留着 `.part`，下次接着下。
//!
//! 缓存按「机器 + 路径 + 大小 + 修改时间」认：文件改了就是另一项，旧的留给按最久未用清理。
//! 下载途中远程文件变了长度就报错，不拼出一个前后不一的文件。

use std::fs::{self, OpenOptions};
use std::io::Write as _;
use std::path::{Path, PathBuf};
use std::time::{Duration, SystemTime};

use base64::Engine as _;
use serde::{Deserialize, Serialize};
use sha2::{Digest as _, Sha256};

use crate::RuntimeClient;
use crate::protocol::control::ControlClientError;
use crate::protocol::files::FilePathParams;
use crate::protocol::fs::{FsEncoding, FsKind, FsReadCall, FsReadParams, FsStatCall};

/// 一段多大。走 JSON + base64，一段在线上约 1.33 倍；4 MB 在中继上也只要几秒，进度够细。
pub const CHUNK_BYTES: u64 = 4 * 1024 * 1024;
const CALL_TIMEOUT: Duration = Duration::from_secs(60);
const PART_SUFFIX: &str = ".part";

/// 一次下载走到哪了。调用方原样交回给 [`step`]；本机路径不在里面，每次按其余字段重算，
/// 交回来的东西改不了写到哪。
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct FetchState {
    /// 那台机器上的绝对路径。
    pub path: String,
    /// 开始下载时的长度和修改时间（Unix 毫秒），认缓存项用。
    pub size: u64,
    pub modified: Option<i64>,
    /// 已经下了多少字节。
    pub fetched: u64,
}

impl FetchState {
    pub fn done(&self) -> bool {
        self.fetched >= self.size
    }
}

#[derive(Debug)]
pub enum FetchError {
    Control(ControlClientError),
    Io(String),
    /// 不是普通文件（目录、设备之类）。
    NotAFile,
    /// 下载途中文件变了。
    Changed,
}

impl std::fmt::Display for FetchError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::Control(error) => write!(f, "{error}"),
            Self::Io(error) => write!(f, "{error}"),
            Self::NotAFile => f.write_str("not a regular file"),
            Self::Changed => f.write_str("the file changed while downloading; try again"),
        }
    }
}

impl std::error::Error for FetchError {}

impl From<ControlClientError> for FetchError {
    fn from(error: ControlClientError) -> Self {
        Self::Control(error)
    }
}

impl From<std::io::Error> for FetchError {
    fn from(error: std::io::Error) -> Self {
        Self::Io(error.to_string())
    }
}

/// 一台机器的缓存目录（`root` 下按机器分开）和总量上限。
#[derive(Clone, Debug)]
pub struct FetchCache {
    pub root: PathBuf,
    /// 整个缓存（所有机器）的字节上限。新下载开始前按最久未用清到放得下。
    pub budget: u64,
}

impl FetchCache {
    /// 下完的文件在本机的路径：保留原文件名，系统预览靠扩展名认类型。
    pub fn local_path(&self, machine: &str, state: &FetchState) -> PathBuf {
        let mut hash = Sha256::new();
        for part in [
            machine.as_bytes(),
            state.path.as_bytes(),
            &state.size.to_le_bytes(),
            &state.modified.unwrap_or(0).to_le_bytes(),
        ] {
            hash.update((part.len() as u64).to_le_bytes());
            hash.update(part);
        }
        let digest = hash.finalize();
        let key: String = digest[..12].iter().map(|b| format!("{b:02x}")).collect();
        self.root.join(key).join(file_name(&state.path))
    }

    fn part_path(&self, machine: &str, state: &FetchState) -> PathBuf {
        let mut local = self.local_path(machine, state).into_os_string();
        local.push(PART_SUFFIX);
        PathBuf::from(local)
    }
}

/// 开始（或接着）下载：问清远程文件现在的长度和修改时间，对上已下完的缓存就直接是下完的，
/// 有没下完的就从断处接着。空间不够时先清掉最久没用的缓存项。
pub fn begin(
    client: &RuntimeClient,
    cache: &FetchCache,
    machine: &str,
    path: &str,
) -> Result<FetchState, FetchError> {
    let stat = client.call::<FsStatCall>(
        &FilePathParams {
            path: path.to_string(),
            if_none_match: None,
        },
        CALL_TIMEOUT,
    )?;
    if stat.kind != FsKind::File && stat.target_kind != Some(FsKind::File) {
        return Err(FetchError::NotAFile);
    }
    let mut state = FetchState {
        path: path.to_string(),
        size: stat.size,
        modified: stat.modified,
        fetched: 0,
    };
    let local = cache.local_path(machine, &state);
    if fs::metadata(&local).is_ok_and(|meta| meta.len() == state.size) {
        touch(&local);
        state.fetched = state.size;
        return Ok(state);
    }
    let part = cache.part_path(machine, &state);
    state.fetched = fs::metadata(&part)
        .map(|meta| meta.len().min(state.size))
        .unwrap_or(0);
    let dir = local.parent().expect("cache entries live in a directory");
    prune(&cache.root, cache.budget, state.size - state.fetched, dir);
    fs::create_dir_all(dir)?;
    if state.done() {
        finish(&part, &local)?;
    }
    Ok(state)
}

/// 下一段。下完最后一段时把 `.part` 换成正式文件。
pub fn step(
    client: &RuntimeClient,
    cache: &FetchCache,
    machine: &str,
    mut state: FetchState,
) -> Result<FetchState, FetchError> {
    let local = cache.local_path(machine, &state);
    if state.done() {
        return Ok(state);
    }
    let part = cache.part_path(machine, &state);
    // 交回来的进度以磁盘上为准：中途被清掉或被别处接着写过都不会错位。
    let on_disk = fs::metadata(&part).map(|meta| meta.len()).unwrap_or(0);
    if on_disk != state.fetched {
        state.fetched = on_disk.min(state.size);
        if state.done() {
            finish(&part, &local)?;
            return Ok(state);
        }
    }
    let read = client.call::<FsReadCall>(
        &FsReadParams {
            path: state.path.clone(),
            offset: state.fetched,
            length: Some(CHUNK_BYTES.min(state.size - state.fetched)),
            encoding: FsEncoding::Base64,
        },
        CALL_TIMEOUT,
    )?;
    if read.size != state.size {
        return Err(FetchError::Changed);
    }
    let bytes = base64::engine::general_purpose::STANDARD
        .decode(read.content.as_bytes())
        .map_err(|error| FetchError::Io(error.to_string()))?;
    if bytes.is_empty() {
        return Err(FetchError::Changed);
    }
    if let Some(dir) = part.parent() {
        fs::create_dir_all(dir)?;
    }
    let mut file = OpenOptions::new().create(true).append(true).open(&part)?;
    file.write_all(&bytes)?;
    file.flush()?;
    state.fetched += bytes.len() as u64;
    if state.done() {
        finish(&part, &local)?;
    }
    Ok(state)
}

fn finish(part: &Path, local: &Path) -> Result<(), FetchError> {
    if part.exists() {
        fs::rename(part, local)?;
    } else if !local.exists() {
        // 空文件：一段都不用下。
        fs::File::create(local)?;
    }
    Ok(())
}

/// 用过一次就算新的：清理按修改时间排先后。
fn touch(path: &Path) {
    if let Ok(file) = fs::File::options().append(true).open(path) {
        let _ = file.set_modified(SystemTime::now());
    }
}

/// 清到总量加上 `incoming` 不超过 `budget`：每个缓存项是一个目录，按里面文件最近的修改时间
/// 从旧到新删；`keep`（这次要下的那项）不动。
fn prune(root: &Path, budget: u64, incoming: u64, keep: &Path) {
    let Ok(entries) = fs::read_dir(root) else {
        return;
    };
    let mut items: Vec<(SystemTime, u64, PathBuf)> = entries
        .filter_map(Result::ok)
        .map(|entry| entry.path())
        .filter(|dir| dir.is_dir() && dir != keep)
        .map(|dir| {
            let (newest, bytes) = dir_usage(&dir);
            (newest, bytes, dir)
        })
        .collect();
    let mut total: u64 = items.iter().map(|(_, bytes, _)| bytes).sum::<u64>() + dir_usage(keep).1;
    items.sort_by_key(|(newest, _, _)| *newest);
    for (_, bytes, dir) in items {
        if total.saturating_add(incoming) <= budget {
            break;
        }
        if fs::remove_dir_all(&dir).is_ok() {
            total = total.saturating_sub(bytes);
        }
    }
}

fn dir_usage(dir: &Path) -> (SystemTime, u64) {
    let mut newest = SystemTime::UNIX_EPOCH;
    let mut bytes = 0;
    if let Ok(entries) = fs::read_dir(dir) {
        for entry in entries.filter_map(Result::ok) {
            if let Ok(meta) = entry.metadata() {
                bytes += meta.len();
                if let Ok(modified) = meta.modified() {
                    newest = newest.max(modified);
                }
            }
        }
    }
    (newest, bytes)
}

/// 远程路径的文件名（两种分隔符都认）；取不出来时给个占位名。
fn file_name(path: &str) -> String {
    let name = path.rsplit(['/', '\\']).next().unwrap_or_default();
    if name.is_empty() || name == "." || name == ".." {
        "file".to_string()
    } else {
        name.to_string()
    }
}

#[cfg(test)]
mod tests;
