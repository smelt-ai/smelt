//! 项目文件：逐层浏览、搜索、打开预览。第一版只读。
//!
//! 文件在运行时那台机器上，没有推送：页面打开和下拉刷新时取一次。文本的正文留在 Rust，
//! Dart 拿 [`TextDocument`] 按行取，带语法高亮的类别，颜色由 Dart 的主题给。

use std::sync::Arc;

use flutter_rust_bridge::frb;

use crate::api::error::SmeltError;

/// 目录里的一项。
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct FileEntry {
    pub name: String,
    /// 那台机器上的绝对路径。
    pub path: String,
    pub is_dir: bool,
}

/// 一条搜索命中：文件名命中没有行；内容命中带行号和那一行。
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct FileSearchHit {
    pub path: String,
    /// 相对项目根的路径，给人看。
    pub rel: String,
    /// 1 基行号。
    pub line: Option<u32>,
    pub preview: Option<String>,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct FileSearch {
    pub hits: Vec<FileSearchHit>,
    /// 命中太多被截断了。
    pub truncated: bool,
}

/// 一段文字该用什么颜色。按语义分，不按语言分；颜色在 Dart 的主题里。
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum TokenKind {
    Plain,
    Comment,
    String,
    Number,
    Constant,
    Keyword,
    Operator,
    Type,
    Function,
    Variable,
    Tag,
    Attribute,
    Punctuation,
    Heading,
    Link,
    Emphasis,
    Inserted,
    Deleted,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct TokenSpan {
    pub text: String,
    pub kind: TokenKind,
}

/// 一行。空行没有片段。
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct HighlightedLine {
    /// 1 基行号。
    pub number: u32,
    pub spans: Vec<TokenSpan>,
}

/// 一份打开着的文本文件。正文留在 Rust，按行取；Dart 不再用时自动释放。
#[frb(opaque)]
pub struct TextDocument {
    inner: Arc<crate::highlight::Document>,
}

impl TextDocument {
    pub(crate) fn from_arc(inner: Arc<crate::highlight::Document>) -> Self {
        Self { inner }
    }

    #[frb(sync, getter)]
    pub fn line_count(&self) -> u32 {
        self.inner.line_count() as u32
    }

    /// 最长一行有几个字。不换行显示时据此定横向宽度。
    #[frb(sync, getter)]
    pub fn max_line_chars(&self) -> u32 {
        self.inner.max_line_chars() as u32
    }

    #[frb(sync, getter)]
    pub fn byte_len(&self) -> u64 {
        self.inner.byte_len() as u64
    }

    /// 认出来的语言名；认不出是空。
    #[frb(sync, getter)]
    pub fn language(&self) -> Option<String> {
        self.inner.language().map(str::to_string)
    }

    /// 会不会上色。文件太大、有超长行时即使认出了语言也不上色。
    #[frb(sync, getter)]
    pub fn highlighted(&self) -> bool {
        self.inner.highlighted()
    }

    /// `[start, end)` 行，0 基。在后台线程解析，跳到很靠后的位置时要等一会儿。
    pub fn lines(&self, start: u32, end: u32) -> Vec<HighlightedLine> {
        self.inner.lines(start as usize, end as usize)
    }

    /// 全文：Markdown 渲染、复制全文用。
    pub fn full_text(&self) -> String {
        self.inner.text().to_string()
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum FilePreviewKind {
    /// `document`。
    Text,
    /// `image`、`svg`。
    Image,
    /// 不是 UTF-8 文本，也不是认得的图片，没有内容。
    Binary,
    /// 超过运行时肯读的大小：`size`、`limit`；是文本时 `document` 是开头一段（约 1 MB）。
    TooLarge,
}

/// 一个文件的预览。哪些字段有值看 `kind`。
pub struct FilePreview {
    pub kind: FilePreviewKind,
    pub document: Option<TextDocument>,
    /// 图片原始字节。
    pub image: Option<Vec<u8>>,
    /// 图片是 SVG，要交给 SVG 渲染。
    pub svg: bool,
    pub size: Option<u64>,
    pub limit: Option<u64>,
}

impl FilePreview {
    fn empty(kind: FilePreviewKind) -> Self {
        Self {
            kind,
            document: None,
            image: None,
            svg: false,
            size: None,
            limit: None,
        }
    }

    pub(crate) fn text(document: TextDocument) -> Self {
        Self {
            document: Some(document),
            ..Self::empty(FilePreviewKind::Text)
        }
    }

    pub(crate) fn image(bytes: Vec<u8>, svg: bool) -> Self {
        Self {
            image: Some(bytes),
            svg,
            ..Self::empty(FilePreviewKind::Image)
        }
    }

    pub(crate) fn binary() -> Self {
        Self::empty(FilePreviewKind::Binary)
    }

    pub(crate) fn too_large(size: u64, limit: u64, head: Option<TextDocument>) -> Self {
        Self {
            document: head,
            size: Some(size),
            limit: Some(limit),
            ..Self::empty(FilePreviewKind::TooLarge)
        }
    }
}

/// 列一个目录的一层：目录在前，按名字排，不显示 `.git`、`node_modules` 这类。
pub fn list_project_dir(runtime_id: String, dir: String) -> Result<Vec<FileEntry>, SmeltError> {
    let node = crate::fleet::fleet().node(&runtime_id)?;
    let style = node.catalog.path_style();
    node.files.list_dir(&dir, style)
}

/// 按文件名和内容搜，不区分大小写，遵守 `.gitignore`。
pub fn search_project(
    runtime_id: String,
    root: String,
    query: String,
) -> Result<FileSearch, SmeltError> {
    crate::fleet::fleet()
        .node(&runtime_id)?
        .files
        .search(&root, &query)
}

/// 打开一个文件预览。路径不限于项目里：对话里提到的文件可能在别处。
pub fn open_file(runtime_id: String, path: String) -> Result<FilePreview, SmeltError> {
    crate::fleet::fleet().node(&runtime_id)?.files.open(&path)
}

/// 手机上缓存远程文件的总量上限：放在系统可随时清理的缓存目录里。
const FETCH_CACHE_BYTES: u64 = 1024 * 1024 * 1024;

/// 一次把文件拉进手机缓存走到哪了。原样交回给 [`fetch_file_step`]。
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct FileFetch {
    pub path: String,
    pub size: u64,
    pub modified: Option<i64>,
    pub fetched: u64,
    /// 下一段要多少字节（按上一段的速度定），原样交回。
    pub chunk: u64,
    pub done: bool,
    /// 下完后在手机上的路径（保留原文件名，系统预览靠扩展名认类型）。
    pub local_path: String,
}

fn fetch_cache(cache_dir: &str) -> smelt_runtime_client::file_fetch::FetchCache {
    smelt_runtime_client::file_fetch::FetchCache {
        root: std::path::Path::new(cache_dir).join("remote-files"),
        budget: FETCH_CACHE_BYTES,
    }
}

fn to_fetch(
    cache: &smelt_runtime_client::file_fetch::FetchCache,
    runtime_id: &str,
    state: smelt_runtime_client::file_fetch::FetchState,
) -> FileFetch {
    FileFetch {
        local_path: cache
            .local_path(runtime_id, &state)
            .to_string_lossy()
            .into_owned(),
        done: state.done(),
        path: state.path,
        size: state.size,
        modified: state.modified,
        fetched: state.fetched,
        chunk: state.chunk,
    }
}

/// 开始（或接着）把文件拉进手机缓存（`cache_dir` 是系统给 App 的缓存目录）。下完的直接
/// `done`；没下完的之后反复调 [`fetch_file_step`]，进度和取消由界面掌握。
pub fn fetch_file_begin(
    runtime_id: String,
    path: String,
    cache_dir: String,
) -> Result<FileFetch, SmeltError> {
    let cache = fetch_cache(&cache_dir);
    let state =
        crate::fleet::fleet()
            .node(&runtime_id)?
            .files
            .fetch_begin(&cache, &runtime_id, &path)?;
    Ok(to_fetch(&cache, &runtime_id, state))
}

/// 再下一段（一段几 MB）。
pub fn fetch_file_step(
    runtime_id: String,
    fetch: FileFetch,
    cache_dir: String,
) -> Result<FileFetch, SmeltError> {
    let cache = fetch_cache(&cache_dir);
    let state = smelt_runtime_client::file_fetch::FetchState {
        path: fetch.path,
        size: fetch.size,
        modified: fetch.modified,
        fetched: fetch.fetched,
        chunk: fetch.chunk,
    };
    let state =
        crate::fleet::fleet()
            .node(&runtime_id)?
            .files
            .fetch_step(&cache, &runtime_id, state)?;
    Ok(to_fetch(&cache, &runtime_id, state))
}

/// `paths`（那台机器上的绝对路径）里哪些是文件，按原顺序返回。终端认链接用：文件确实在才
/// 算链接。没问到（断线、超时）报错。
pub fn existing_files(runtime_id: String, paths: Vec<String>) -> Result<Vec<String>, SmeltError> {
    crate::fleet::fleet()
        .node(&runtime_id)?
        .files
        .existing(&paths)
}

/// 对话里一段 diff 的语法高亮，和 `lines` 一一对应，每行一组片段。按 `path` 认语言，
/// 认不出时每行一段纯文本。
pub fn highlight_diff(
    path: String,
    lines: Vec<crate::api::conversation::DiffLine>,
) -> Vec<Vec<TokenSpan>> {
    crate::highlight::highlight_diff(&path, &lines)
}

/// 对话里 Markdown 链接的目标是不是那台机器上的文件。是的话给出绝对路径和行号，
/// 规则和桌面一致（`smelt_model::file_link`）。
#[frb(sync)]
pub fn resolve_file_link(
    runtime_id: String,
    cwd: Option<String>,
    target: String,
) -> Option<FileLinkTarget> {
    let style = crate::fleet::fleet()
        .node(&runtime_id)
        .map(|node| node.catalog.cached_path_style())
        .unwrap_or(smelt_model::runtime_path::PathStyle::Posix);
    let link = smelt_model::file_link::parse_file_link(&target, cwd.as_deref(), style)?;
    Some(FileLinkTarget {
        line: link.line(),
        path: link.path,
    })
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct FileLinkTarget {
    pub path: String,
    /// 1 基行号。
    pub line: Option<u32>,
}
