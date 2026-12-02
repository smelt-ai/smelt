//! 项目文件与文件查看器的运行时实现：`project.*`、`file.*` 控制方法背后的业务规则。
//!
//! 搜索以项目为范围；查看器按路径打开和保存（见 `smelt_runtime_client::protocol::files`）。
//! 列目录、删除是通用的 `fs.*`，见 [`crate::fs_ops`]。

use std::path::Path;

use sha2::{Digest, Sha256};
use std::collections::BTreeSet;

use smelt_runtime_client::protocol::files::{
    Base64Bytes, CompleteFilesResult, FileContent, ProjectSearchHit, ProjectSearchResult,
    TOO_LARGE_HEAD_BYTES, is_previewable_image,
};

/// 查看器能打开的最大文本文件。再大的多半是日志或数据，编辑器也扛不住。
pub const FILE_OPEN_LIMIT: u64 = 8 * 1024 * 1024;
/// 查看器能预览的最大图片。截图、设计稿都在这以内；客户端还会再降采样。
pub const IMAGE_OPEN_LIMIT: u64 = 20 * 1024 * 1024;

#[derive(Debug, PartialEq, Eq)]
pub enum ProjectFileError {
    /// 保存时磁盘内容已经不是客户端打开时的那一版。
    Conflict,
    Io(String),
}

impl std::fmt::Display for ProjectFileError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::Conflict => f.write_str("The file was changed elsewhere"),
            Self::Io(message) => f.write_str(message),
        }
    }
}

/// 图片按内容认出的实际格式（MIME），客户端照它解码：扩展名和编码对不上（`.jpg` 实为
/// PNG）也不会解码失败。只认客户端能解的那几种；SVG 是文本、没有魔数，扩展名是 `.svg` 且
/// 开头是 `<svg` 才算。认不出返回 `None`。文件查看器和对话里读图的预览共用这一条。
pub(crate) fn image_mime(bytes: &[u8], path: &str) -> Option<&'static str> {
    use image::ImageFormat;
    match image::guess_format(bytes) {
        Ok(
            format @ (ImageFormat::Png
            | ImageFormat::Jpeg
            | ImageFormat::Gif
            | ImageFormat::WebP
            | ImageFormat::Bmp
            | ImageFormat::Tiff),
        ) => Some(format.to_mime_type()),
        Ok(_) => None,
        Err(_) => (has_svg_extension(path) && looks_like_svg(bytes)).then_some("image/svg+xml"),
    }
}

fn has_svg_extension(path: &str) -> bool {
    path.rsplit(['/', '\\'])
        .next()
        .and_then(|name| name.rsplit_once('.'))
        .is_some_and(|(_, ext)| ext.eq_ignore_ascii_case("svg"))
}

/// 开头（跳过 BOM 和空白、只看前 4 KB）是不是 SVG 标记。
fn looks_like_svg(bytes: &[u8]) -> bool {
    let Ok(text) = std::str::from_utf8(bytes) else {
        return false;
    };
    let trimmed = text.trim_start_matches('\u{feff}').trim_start();
    if !trimmed.starts_with('<') {
        return false;
    }
    let cap = trimmed.len().min(4096);
    let head_end = (0..=cap)
        .rev()
        .find(|&idx| trimmed.is_char_boundary(idx))
        .unwrap_or(0);
    trimmed[..head_end].to_ascii_lowercase().contains("<svg")
}

fn content_version(bytes: &[u8]) -> String {
    hex::encode(Sha256::digest(bytes))
}

/// 打开文件查看或编辑。可预览的图片先按扩展名挑、再按内容认格式，给原始字节；扩展名像图片、
/// 内容认不出的按二进制。
pub fn open(path: &str) -> Result<FileContent, ProjectFileError> {
    open_if_changed(path, None)
}

/// 按可选 `if_none_match`（sha256）打开文件：内容未变时只返回 `NotModified`，免去整份重传。
pub fn open_if_changed(
    path: &str,
    if_none_match: Option<&str>,
) -> Result<FileContent, ProjectFileError> {
    let meta = std::fs::metadata(path).map_err(|e| ProjectFileError::Io(e.to_string()))?;
    if meta.is_dir() {
        return Err(ProjectFileError::Io(format!("{path} is a directory")));
    }
    let image = is_previewable_image(path);
    let limit = if image {
        IMAGE_OPEN_LIMIT
    } else {
        FILE_OPEN_LIMIT
    };
    if meta.len() > limit {
        return Ok(FileContent::TooLarge {
            size: meta.len(),
            limit,
            head: if image { None } else { text_head(path) },
        });
    }
    let bytes = std::fs::read(path).map_err(|e| ProjectFileError::Io(e.to_string()))?;
    let version = content_version(&bytes);
    if if_none_match.is_some_and(|expected| expected == version) {
        return Ok(FileContent::NotModified { version });
    }
    if image {
        return Ok(match image_mime(&bytes, path) {
            Some(mime) => FileContent::Image {
                data: Base64Bytes(bytes),
                mime: Some(mime.to_owned()),
                version: Some(version),
            },
            None => FileContent::Binary,
        });
    }
    Ok(match String::from_utf8(bytes) {
        Ok(text) => FileContent::Text { text, version },
        Err(_) => FileContent::Binary,
    })
}

/// 过大文件的开头：读 [`TOO_LARGE_HEAD_BYTES`]，截在最后一个换行处（没有换行就整段）。
/// 不是 UTF-8 文本（含 NUL，或在截断处之前就有非法字节）给 `None`。
fn text_head(path: &str) -> Option<String> {
    use std::io::Read as _;
    let mut bytes = Vec::with_capacity(TOO_LARGE_HEAD_BYTES);
    std::fs::File::open(path)
        .ok()?
        .take(TOO_LARGE_HEAD_BYTES as u64)
        .read_to_end(&mut bytes)
        .ok()?;
    if bytes.contains(&0) {
        return None;
    }
    if let Some(newline) = bytes.iter().rposition(|&b| b == b'\n') {
        bytes.truncate(newline + 1);
    }
    match String::from_utf8(bytes) {
        Ok(text) => Some(text),
        // 只容忍截断在最后一个字符中间（一行太长、没截在换行处）。
        Err(error) if error.as_bytes().len() - error.utf8_error().valid_up_to() < 4 => {
            let valid = error.utf8_error().valid_up_to();
            let mut bytes = error.into_bytes();
            bytes.truncate(valid);
            String::from_utf8(bytes).ok()
        }
        Err(_) => None,
    }
}

/// 保存。带了 `base_version` 就先比对磁盘当前内容，对不上返回冲突、不写入；文件
/// 读不出来（比如已被删掉）时直接写，等于重建它。返回写入后的版本。
pub fn save(
    path: &str,
    text: &str,
    base_version: Option<&str>,
) -> Result<String, ProjectFileError> {
    if let Some(base) = base_version
        && let Ok(current) = std::fs::read(path)
        && content_version(&current) != base
    {
        return Err(ProjectFileError::Conflict);
    }
    std::fs::write(path, text).map_err(|e| ProjectFileError::Io(e.to_string()))?;
    Ok(content_version(text.as_bytes()))
}

/// 搜索命中数上限：触顶即停并标记截断，避免超大仓遍历/渲染失控。
const SEARCH_HIT_LIMIT: usize = 200;
/// 内容搜索跳过的单文件大小上限（512KB）：更大的多半是数据/构建产物，逐行扫不划算。
const SEARCH_MAX_FILE_BYTES: u64 = 512 * 1024;

/// 后台遍历项目搜索 query（大小写不敏感）：文件名命中或文件内容逐行命中。
/// 使用 `ignore` crate 遵循 `.gitignore`、`.git/info/exclude`、全局 gitignore 与隐藏文件规则，
/// 兜底跳过 .git/node_modules/target/.DS_Store，并采用流式行读取避免大文件占用过多内存。
/// 文件名命中排在内容命中前。
///
/// 不支持中途取消：客户端换了查询只是丢弃旧结果，这一轮由命中上限和遍历本身收住。
pub fn search(root: &str, query: &str) -> ProjectSearchResult {
    let needle = query.to_lowercase();
    let mut name_hits: Vec<ProjectSearchHit> = Vec::new();
    let mut content_hits: Vec<ProjectSearchHit> = Vec::new();
    let root_path = std::path::Path::new(root);
    let mut truncated = false;

    let walker = ignore::WalkBuilder::new(root)
        .hidden(true)
        .git_ignore(true)
        .git_global(true)
        .git_exclude(true)
        .require_git(false)
        .ignore(true)
        .parents(true)
        .filter_entry(|entry| {
            let name = entry.file_name().to_string_lossy();
            if matches!(
                name.as_ref(),
                ".git" | "node_modules" | "target" | ".DS_Store"
            ) {
                return false;
            }
            true
        })
        .build();

    for entry in walker.flatten() {
        let Some(ft) = entry.file_type() else {
            continue;
        };
        if !ft.is_file() {
            continue;
        }

        let path = entry.path();
        let name = entry.file_name().to_string_lossy();
        let rel = portable_rel(path.strip_prefix(root_path).unwrap_or(path));
        let abs = path.to_string_lossy().to_string();

        // 1. 文件名命中：直接记一条（不再看内容），命中行留空
        if name.to_lowercase().contains(&needle) {
            name_hits.push(ProjectSearchHit {
                path: abs,
                rel,
                line: None,
            });
            if name_hits.len() + content_hits.len() >= SEARCH_HIT_LIMIT {
                truncated = true;
                break;
            }
            continue;
        }

        // 2. 内容命中：跳过大文件
        let Ok(metadata) = entry.metadata() else {
            continue;
        };
        if metadata.len() > SEARCH_MAX_FILE_BYTES {
            continue;
        }

        // 流式逐行扫描，避免将大文件全部读入内存；含 NUL 视为二进制并中断
        let Ok(file) = std::fs::File::open(path) else {
            continue;
        };
        let mut reader = std::io::BufReader::new(file);
        let mut line_buf = String::new();
        let mut line_no = 0usize;

        use std::io::BufRead as _;
        while let Ok(n) = reader.read_line(&mut line_buf) {
            if n == 0 {
                break;
            }
            line_no += 1;
            // 含 NUL 视为二进制，不逐行扫
            if line_buf.as_bytes().contains(&0) {
                break;
            }
            if line_buf.to_lowercase().contains(&needle) {
                // 预览行去掉首尾空白并截断，避免超长行撑爆列表
                let preview: String = line_buf.trim().chars().take(200).collect();
                content_hits.push(ProjectSearchHit {
                    path: abs,
                    rel,
                    line: Some((line_no, preview)),
                });
                if name_hits.len() + content_hits.len() >= SEARCH_HIT_LIMIT {
                    truncated = true;
                }
                break;
            }
            line_buf.clear();
        }

        if truncated {
            break;
        }
    }

    // 保持相对路径顺序稳定
    name_hits.sort_by(|a, b| a.rel.cmp(&b.rel));
    content_hits.sort_by(|a, b| a.rel.cmp(&b.rel));

    name_hits.extend(content_hits);
    ProjectSearchResult {
        hits: name_hits,
        truncated,
    }
}

/// 相对路径用 `/`。搜索结果要和 git 的路径一样，不随本机分隔符变。
fn portable_rel(path: &Path) -> String {
    let text = path.to_string_lossy();
    if cfg!(windows) {
        text.replace('\\', "/")
    } else {
        text.into_owned()
    }
}

/// `@` 补全候选的上限。超大 monorepo 一次全给会让每次打开补全都传几 MB。
const COMPLETE_FILES_LIMIT: usize = 50_000;

/// `@` 补全候选：列一个目录下的文件（相对路径）。优先 `git ls-files`：它天然尊重
/// `.gitignore`，不会把 `target/` 里几万个构建产物灌进补全菜单；非 git 目录
/// 退回浅层遍历，只走两层，够用且不会在大目录上卡住。
pub fn complete_files(cwd: &str) -> CompleteFilesResult {
    let files = git_ls_files(cwd).unwrap_or_else(|| {
        let mut out = Vec::new();
        walk(Path::new(cwd), Path::new(cwd), 0, &mut out);
        out
    });
    let mut entries = with_parent_directories(files);
    let truncated = entries.len() > COMPLETE_FILES_LIMIT;
    entries.truncate(COMPLETE_FILES_LIMIT);
    CompleteFilesResult { entries, truncated }
}

fn with_parent_directories(files: Vec<String>) -> Vec<String> {
    let mut entries = BTreeSet::new();
    for file in files {
        let mut parent = std::path::Path::new(&file).parent();
        while let Some(path) = parent {
            if path.as_os_str().is_empty() {
                break;
            }
            if let Some(path_text) = path.to_str() {
                entries.insert(format!("{path_text}/"));
            }
            parent = path.parent();
        }
        entries.insert(file);
    }
    entries.into_iter().collect()
}

fn git_ls_files(cwd: &str) -> Option<Vec<String>> {
    let out = std::process::Command::new("git")
        .args([
            "-C",
            cwd,
            "ls-files",
            "--cached",
            "--others",
            "--exclude-standard",
        ])
        .output()
        .ok()?;
    if !out.status.success() {
        return None;
    }
    let list: Vec<String> = String::from_utf8_lossy(&out.stdout)
        .lines()
        .filter(|l| !l.is_empty())
        .map(str::to_string)
        .collect();
    (!list.is_empty()).then_some(list)
}

fn walk(root: &std::path::Path, dir: &std::path::Path, depth: usize, out: &mut Vec<String>) {
    if depth > 2 || out.len() > 2000 {
        return;
    }
    let Ok(entries) = std::fs::read_dir(dir) else {
        return;
    };
    for e in entries.flatten() {
        let path = e.path();
        let name = e.file_name();
        let name = name.to_string_lossy();
        if name.starts_with('.') || name == "target" || name == "node_modules" {
            continue;
        }
        if path.is_dir() {
            walk(root, &path, depth + 1, out);
        } else if let Some(rel) = path.strip_prefix(root).ok().and_then(|p| p.to_str()) {
            out.push(rel.to_string());
        }
    }
}

/// `workspace.browse_dirs`：列出一个目录的子项，给客户端的目录选择器用。隐藏项不列。
pub fn browse_dirs(
    params: &smelt_runtime_client::protocol::workspace::BrowseDirsParams,
) -> Result<smelt_runtime_client::protocol::workspace::BrowseDirsResult, ProjectFileError> {
    use smelt_runtime_client::protocol::workspace::{BrowseDirsResult, BrowseEntry};

    let home = dirs::home_dir()
        .ok_or_else(|| ProjectFileError::Io("can't find the home directory".into()))?;
    let requested = params
        .path
        .as_deref()
        .map(str::trim)
        .filter(|path| !path.is_empty())
        .map(std::path::PathBuf::from)
        .unwrap_or_else(|| home.clone());
    // 不用 std::fs::canonicalize：它在 Windows 上返回 `\\?\C:\...`，选中的路径会原样
    // 成为项目根、出现在侧栏。dunce 能去掉这个前缀时就去掉，其它平台等同 std。
    let dir = dunce::canonicalize(&requested).map_err(|error| {
        ProjectFileError::Io(format!("couldn't open {}: {error}", requested.display()))
    })?;
    if !dir.is_dir() {
        return Err(ProjectFileError::Io(format!(
            "not a directory: {}",
            dir.display()
        )));
    }
    let mut entries = std::fs::read_dir(&dir)
        .map_err(|error| ProjectFileError::Io(format!("couldn't read {}: {error}", dir.display())))?
        .filter_map(Result::ok)
        .filter_map(|entry| {
            let name = entry.file_name().to_string_lossy().into_owned();
            if name.starts_with('.') {
                return None;
            }
            // 跟着软链走：链到目录的也当目录列出来。
            let is_dir = std::fs::metadata(entry.path()).is_ok_and(|meta| meta.is_dir());
            (is_dir || params.include_files).then(|| BrowseEntry {
                path: entry.path().to_string_lossy().into_owned(),
                name,
                is_dir,
            })
        })
        .collect::<Vec<_>>();
    entries.sort_by(|a, b| {
        b.is_dir
            .cmp(&a.is_dir)
            .then_with(|| a.name.to_lowercase().cmp(&b.name.to_lowercase()))
    });
    Ok(BrowseDirsResult {
        parent: dir
            .parent()
            .map(|parent| parent.to_string_lossy().into_owned()),
        path: dir.to_string_lossy().into_owned(),
        home: home.to_string_lossy().into_owned(),
        entries,
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    /// PNG 文件头加 IHDR 开头：够 `image::guess_format` 认出来。
    const PNG_BYTES: &[u8] = b"\x89PNG\r\n\x1a\n\x00\x00\x00\rIHDR";

    #[test]
    fn image_mime_follows_content_and_only_known_formats() {
        assert_eq!(image_mime(PNG_BYTES, "/a/shot.jpg"), Some("image/png"));
        assert_eq!(
            image_mime(&[0xFF, 0xD8, 0xFF, 0xE0], "C:\\a\\b.JPG"),
            Some("image/jpeg")
        );
        let svg = [
            b"\xef\xbb\xbf  ".as_slice(),
            br#"<?xml version="1.0"?><svg xmlns="http://www.w3.org/2000/svg"/>"#,
        ]
        .concat();
        assert_eq!(image_mime(&svg, "/a/icon.SVG"), Some("image/svg+xml"));
        assert_eq!(
            image_mime(&svg, "/a/icon.png"),
            None,
            "SVG 内容只在 .svg 上认"
        );
        assert_eq!(image_mime(b"not xml at all", "/a/broken.svg"), None);
        assert_eq!(
            image_mime(b"\x00\x00\x01\x00", "/a/app.ico"),
            None,
            "客户端解不了的格式不认"
        );
    }

    #[test]
    fn browsing_lists_visible_dirs_first_and_files_only_on_request() {
        use smelt_runtime_client::protocol::workspace::BrowseDirsParams;

        let root = tempfile::tempdir().unwrap();
        std::fs::create_dir(root.path().join("beta")).unwrap();
        std::fs::create_dir(root.path().join("Alpha")).unwrap();
        std::fs::create_dir(root.path().join(".hidden")).unwrap();
        std::fs::write(root.path().join("notes.md"), "x").unwrap();

        let dirs_only = browse_dirs(&BrowseDirsParams {
            path: Some(root.path().to_string_lossy().into_owned()),
            include_files: false,
        })
        .unwrap();
        let names: Vec<_> = dirs_only.entries.iter().map(|e| e.name.as_str()).collect();
        assert_eq!(names, ["Alpha", "beta"]);
        assert!(dirs_only.parent.is_some());

        let with_files = browse_dirs(&BrowseDirsParams {
            path: Some(root.path().to_string_lossy().into_owned()),
            include_files: true,
        })
        .unwrap();
        let last = with_files.entries.last().unwrap();
        assert_eq!((last.name.as_str(), last.is_dir), ("notes.md", false));

        // 选中的路径会成为项目根：Windows 上不能带 `\\?\` 前缀。
        let returned = std::iter::once(&with_files.path)
            .chain(with_files.parent.as_ref())
            .chain(with_files.entries.iter().map(|entry| &entry.path));
        for path in returned {
            assert!(!path.starts_with(r"\\?\"), "路径带了 verbatim 前缀：{path}");
        }
    }

    /// `@` 的候选源必须真能列出文件——列空了菜单就是个空壳，而且不会报错。
    #[test]
    fn lists_files_under_cwd() {
        let cwd = env!("CARGO_MANIFEST_DIR");
        let files = complete_files(cwd).entries;
        assert!(!files.is_empty(), "本 crate 目录下不该一个文件都列不出来");
        assert!(
            files.iter().any(|f| f.ends_with("project_files.rs")),
            "应当列出本文件，实际前几条：{:?}",
            &files[..files.len().min(5)]
        );
        assert!(
            files.iter().any(|entry| entry.ends_with('/')),
            "文件补全也应包含可继续下钻的目录"
        );
        // git ls-files 尊重 .gitignore：构建产物不该混进补全菜单。
        assert!(
            !files.iter().any(|f| f.starts_with("target/")),
            "target/ 不该出现"
        );
    }

    fn temp_dir(tag: &str) -> std::path::PathBuf {
        let dir = std::env::temp_dir().join(format!(
            "smelt-project-files-{tag}-{}",
            uuid::Uuid::new_v4()
        ));
        std::fs::create_dir_all(&dir).unwrap();
        dir
    }

    #[test]
    fn open_reports_binary_and_oversized_files_without_content() {
        let root = temp_dir("open");
        let text = root.join("a.txt");
        let binary = root.join("b.bin");
        std::fs::write(&text, "hello").unwrap();
        std::fs::write(&binary, [0xff, 0xfe, 0x00]).unwrap();
        let picture = root.join("shot.jpg");
        std::fs::write(&picture, PNG_BYTES).unwrap();
        assert!(
            matches!(
                open(picture.to_str().unwrap()).unwrap(),
                FileContent::Image {
                    data: Base64Bytes(ref bytes),
                    mime: Some(ref mime),
                    version: Some(_),
                } if bytes == PNG_BYTES && mime == "image/png"
            ),
            "扩展名是 .jpg、内容是 PNG：按内容报 image/png"
        );
        let not_image = root.join("error-page.png");
        std::fs::write(&not_image, "<html>404</html>").unwrap();
        assert_eq!(
            open(not_image.to_str().unwrap()).unwrap(),
            FileContent::Binary,
            "扩展名像图片、内容认不出的不当图片给"
        );

        let FileContent::Text { text: body, .. } = open(text.to_str().unwrap()).unwrap() else {
            panic!("UTF-8 文件应作为文本打开");
        };
        assert_eq!(body, "hello");
        assert_eq!(open(binary.to_str().unwrap()).unwrap(), FileContent::Binary);

        let big = root.join("big.log");
        let file = std::fs::File::create(&big).unwrap();
        file.set_len(FILE_OPEN_LIMIT + 1).unwrap();
        assert!(
            matches!(
                open(big.to_str().unwrap()).unwrap(),
                FileContent::TooLarge { head: None, .. }
            ),
            "全是 NUL 的大文件不是文本，不给开头"
        );

        // 过大的文本给出开头，截在整行处。
        let log = root.join("huge.log");
        let line = "第 n 行：some log line\n";
        let repeat = (FILE_OPEN_LIMIT as usize) / line.len() + 2;
        std::fs::write(&log, line.repeat(repeat)).unwrap();
        let FileContent::TooLarge {
            size,
            head: Some(head),
            ..
        } = open(log.to_str().unwrap()).unwrap()
        else {
            panic!("过大的文本应带开头");
        };
        assert_eq!(size, (line.len() * repeat) as u64);
        assert!(
            head.len() <= TOO_LARGE_HEAD_BYTES && head.len() > TOO_LARGE_HEAD_BYTES - line.len()
        );
        assert!(head.ends_with('\n') && head.starts_with(line));
        let _ = std::fs::remove_dir_all(root);
    }

    #[test]
    fn text_head_cuts_inside_a_long_line_on_a_char_boundary() {
        let root = temp_dir("text-head");
        let path = root.join("one-line.txt");
        // 没有换行、全是三字节的汉字：截在字符边界上，不当成二进制。
        std::fs::write(&path, "字".repeat(TOO_LARGE_HEAD_BYTES)).unwrap();
        let head = text_head(path.to_str().unwrap()).unwrap();
        assert!(head.chars().all(|c| c == '字'));
        assert!(TOO_LARGE_HEAD_BYTES - head.len() < 3);
        let _ = std::fs::remove_dir_all(root);
    }

    #[test]
    fn open_if_changed_skips_unchanged_content_and_rejects_directories() {
        let root = temp_dir("open-if-changed");
        let text = root.join("doc.md");
        std::fs::write(&text, "v1").unwrap();
        let text_path = text.to_str().unwrap();
        let FileContent::Text { version, .. } = open(text_path).unwrap() else {
            panic!("expected text");
        };
        assert_eq!(
            open_if_changed(text_path, Some(&version)).unwrap(),
            FileContent::NotModified {
                version: version.clone()
            }
        );
        std::fs::write(&text, "v2").unwrap();
        assert!(matches!(
            open_if_changed(text_path, Some(&version)).unwrap(),
            FileContent::Text { text, .. } if text == "v2"
        ));

        let img = root.join("pic.png");
        std::fs::write(&img, PNG_BYTES).unwrap();
        let img_path = img.to_str().unwrap();
        let FileContent::Image {
            version: Some(img_ver),
            ..
        } = open(img_path).unwrap()
        else {
            panic!("expected image with version");
        };
        assert_eq!(
            open_if_changed(img_path, Some(&img_ver)).unwrap(),
            FileContent::NotModified { version: img_ver }
        );

        let dir_err = open(root.to_str().unwrap()).unwrap_err();
        assert!(dir_err.to_string().contains("directory"), "{dir_err}");
        let _ = std::fs::remove_dir_all(root);
    }

    /// agent 在用户编辑期间改了文件：带旧版本保存必须被拒绝，不能悄悄覆盖；
    /// 用户确认覆盖（不带版本）才写。
    #[test]
    fn save_refuses_to_overwrite_a_file_changed_since_it_was_opened() {
        let root = temp_dir("save");
        let file = root.join("a.txt");
        std::fs::write(&file, "v1").unwrap();
        let path = file.to_str().unwrap();
        let FileContent::Text { version, .. } = open(path).unwrap() else {
            panic!("应作为文本打开");
        };

        std::fs::write(&file, "changed by agent").unwrap();
        assert_eq!(
            save(path, "mine", Some(&version)),
            Err(ProjectFileError::Conflict)
        );
        assert_eq!(std::fs::read_to_string(&file).unwrap(), "changed by agent");

        let forced = save(path, "mine", None).unwrap();
        assert_eq!(std::fs::read_to_string(&file).unwrap(), "mine");
        save(path, "mine again", Some(&forced)).unwrap();
        assert_eq!(std::fs::read_to_string(&file).unwrap(), "mine again");
        let _ = std::fs::remove_dir_all(root);
    }

    #[test]
    fn search_respects_gitignore_and_matches_content() {
        let temp = temp_dir("search");
        let src_dir = temp.join("src");
        let target_dir = temp.join("target");
        let venv_dir = temp.join(".venv");
        std::fs::create_dir_all(&src_dir).unwrap();
        std::fs::create_dir_all(&target_dir).unwrap();
        std::fs::create_dir_all(&venv_dir).unwrap();

        std::fs::write(temp.join(".gitignore"), "target/\n.venv/\nignored.txt\n").unwrap();
        std::fs::write(
            src_dir.join("main.rs"),
            "fn main() {\n    println!(\"hello smelt_search\");\n}\n",
        )
        .unwrap();
        std::fs::write(
            temp.join("README.md"),
            "# Welcome to smelt_search project\n",
        )
        .unwrap();
        std::fs::write(target_dir.join("build.rs"), "smelt_search target file\n").unwrap();
        std::fs::write(venv_dir.join("lib.py"), "smelt_search venv file\n").unwrap();
        std::fs::write(temp.join("ignored.txt"), "smelt_search ignored text\n").unwrap();

        let result = search(temp.to_str().unwrap(), "smelt_search");
        assert!(!result.truncated);

        let hit_paths: Vec<_> = result.hits.iter().map(|h| h.rel.as_str()).collect();
        assert!(
            hit_paths.contains(&"README.md"),
            "README.md should be matched"
        );
        assert!(
            hit_paths.contains(&"src/main.rs"),
            "src/main.rs should be matched"
        );
        assert!(
            !hit_paths.iter().any(|p| p.starts_with("target/")),
            "target should be ignored"
        );
        assert!(
            !hit_paths.iter().any(|p| p.starts_with(".venv/")),
            ".venv should be ignored"
        );
        assert!(
            !hit_paths.contains(&"ignored.txt"),
            "ignored.txt should be ignored"
        );

        let _ = std::fs::remove_dir_all(&temp);
    }
}
