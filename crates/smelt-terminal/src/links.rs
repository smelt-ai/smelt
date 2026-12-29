//! 从终端网格里认出可点的网址和本地路径。

use std::sync::Arc;

use smelt_model::file_link::parse_file_link;
use smelt_model::runtime_path::PathStyle;

use crate::terminal::Cell;

/// 链接点开是什么。
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) enum LinkTarget {
    Url(String),
    /// 会话所在机器上的绝对路径，和 1 基行号。
    File {
        path: String,
        line: Option<u32>,
    },
}

/// 会话所在的机器和目录，解析文件链接用。
#[derive(Clone, Copy)]
pub(crate) struct LinkContext<'a> {
    /// 本机才能查文件在不在。
    pub local: bool,
    pub path_style: PathStyle,
    /// 会话启动时的目录。
    pub cwd: Option<&'a str>,
}

/// 网址遇到这些字符一定结束。取自 VS Code 的 `linkComputer.ts`，补了它没列的 `！？“”【】《》`；
/// 手机端 `bare_url.dart` 有同一份。
const FULLWIDTH_STOPS: &str = "、。｡､，．：；！？‘’“”〈〉《》「」『』【】〔〕（）［］｛｝｢｣｀～…";

/// 中日韩文字和全角字符从这里开始。
const FIRST_CJK: char = '\u{2E80}';

fn is_fullwidth_stop(c: char) -> bool {
    FULLWIDTH_STOPS.contains(c)
}

/// 在一行里找出所有 URL，返回 (起列, 止列含, url)。
pub(crate) fn find_urls(row: &[Cell]) -> Vec<(usize, usize, String)> {
    let n = row.len();
    let mut out = Vec::new();
    let mut i = 0;
    while i < n {
        let Some(end) = url_end(row, i) else {
            i += 1;
            continue;
        };
        let url = cells_to_token(row, i, end);
        // 最短合法 URL 大约 "http://a.b"（10 字符级）；滤掉误扫到的短前缀
        if url.len() >= 10 {
            out.push((i, end - 1, url));
        }
        i = end;
    }
    out
}

/// 从 `start` 起的网址到哪一列为止（不含）；那里不是网址返回 None。
///
/// 中文句子里网址后面不加空格，不断开会把后半句算进去：全角标点一律断开，汉字只在路径
/// 开始之前断开（`/wiki/中文` 是网址的一部分）。右括号只有在网址里有对应的左括号时才算
/// 网址的一部分：`(https://a.b)` 不含，`https://a.b/Foo_(bar)` 含。
fn url_end(row: &[Cell], start: usize) -> Option<usize> {
    let (mut parens, mut brackets) = (0usize, 0usize);
    let mut in_path = false;
    let mut end = start + scheme_len(row, start)?;
    while end < row.len() {
        match row[end].ch {
            '/' => in_path = true,
            '(' => parens += 1,
            '[' => brackets += 1,
            ')' if parens == 0 => break,
            ')' => parens -= 1,
            ']' if brackets == 0 => break,
            ']' => brackets -= 1,
            c if !is_url_char(c) || is_fullwidth_stop(c) || (!in_path && c >= FIRST_CJK) => break,
            _ => {}
        }
        end += 1;
    }
    Some(trim_end(row, start, end, ".,;:!?'"))
}

fn trim_end(row: &[Cell], start: usize, mut end: usize, marks: &str) -> usize {
    while end > start && marks.contains(row[end - 1].ch) {
        end -= 1;
    }
    end
}

/// 程序把正文里的裸网址标成 OSC 8 时，结尾是它猜的：Claude Code 会把紧跟着的「。」乃至
/// 后半句一起标进去。可见文字就是地址本身、又夹着非 ASCII 字符的，按 [`url_end`] 重定结尾；
/// 带标题的链接由程序明确给出范围，不动。
pub(crate) fn trim_autolinks(rows: &mut [Vec<Cell>]) {
    let suspects: Vec<(usize, usize, Arc<str>)> = rows
        .iter()
        .enumerate()
        .flat_map(|(r, row)| row.iter().enumerate().map(move |(c, cell)| (r, c, cell)))
        .filter_map(|(r, c, cell)| {
            let uri = cell.link.as_ref()?;
            (!uri.is_ascii()).then(|| (r, c, uri.clone()))
        })
        .collect();
    // 同一目标的格子连着取：被程序折成几行的网址就此接上，重复出现的在下面逐个认。
    for run in suspects.chunk_by(|a, b| a.2 == b.2) {
        let cells: Vec<Cell> = run.iter().map(|&(r, c, _)| rows[r][c].clone()).collect();
        let mut start = 0;
        while start < cells.len() {
            let spelled = spelled_len(&cells[start..], &run[0].2);
            let (Some(len), Some(end)) = (spelled, url_end(&cells, start)) else {
                start += 1;
                continue;
            };
            let url: Arc<str> = cells_to_token(&cells, start, end).into();
            for (i, &(r, c, _)) in run.iter().enumerate().skip(start).take(len) {
                rows[r][c].link = (i < end).then(|| url.clone());
            }
            start += len;
        }
    }
}

/// `cells` 开头恰好写着 `text` 时，它占几格（含末尾宽字符的占位格）。
fn spelled_len(cells: &[Cell], text: &str) -> Option<usize> {
    let mut rest = text;
    for (i, cell) in cells.iter().enumerate() {
        if cell.ch == '\0' {
            continue;
        }
        if rest.is_empty() {
            return Some(i);
        }
        rest = rest.strip_prefix(cell.ch)?;
        for &zw in cell.zw.as_deref().unwrap_or_default() {
            rest = rest.strip_prefix(zw)?;
        }
    }
    rest.is_empty().then_some(cells.len())
}

/// OSC 8 的目标点开是什么；本机不存在的文件和认不出的写法不可点。
///
/// 协议要求目标是完整 URI，但 Claude Code 会把 Markdown 里的相对路径原样写进来，
/// 所以按对话里文件链接的同一套规则补全。
pub(crate) fn osc8_target(uri: &str, at: LinkContext) -> Option<LinkTarget> {
    if let Some(file) = parse_file_link(uri, at.cwd, at.path_style) {
        let line = file.line();
        return (!at.local || std::path::Path::new(&file.path).exists()).then_some(
            LinkTarget::File {
                path: file.path,
                line,
            },
        );
    }
    let is_url = uri.starts_with("mailto:")
        || uri
            .split_once("://")
            .is_some_and(|(scheme, _)| !scheme.eq_ignore_ascii_case("file"));
    is_url.then(|| LinkTarget::Url(uri.to_string()))
}

/// 合并 URL + 本地文件路径的可点链接，供悬停高亮和点击共用。
///
/// 路径只在本机终端里认：正文里带斜杠的不一定是路径，远程的又没法查在不在。
pub(crate) fn find_links(row: &[Cell], local: bool) -> Vec<(usize, usize, LinkTarget)> {
    let urls = find_urls(row)
        .into_iter()
        .map(|(a, b, url)| (a, b, LinkTarget::Url(url)));
    let paths = if local { find_paths(row) } else { Vec::new() };
    let files = paths
        .into_iter()
        .map(|(a, b, path)| (a, b, LinkTarget::File { path, line: None }));
    urls.chain(files).collect()
}

/// 在一行里找出所有本地文件路径（绝对路径 / `~/` 开头），返回 (起列, 止列含, 展开后的
/// 绝对路径)。跟 URL 一样按「连续非空白 token」扫描，但额外要求磁盘上真实存在——否则
/// 随便一段带斜杠的文本（命令参数、注释里的 a/b/c）都会被当成可点链接，误判太多。
fn find_paths(row: &[Cell]) -> Vec<(usize, usize, String)> {
    let n = row.len();
    let mut out = Vec::new();
    let mut i = 0;
    while i < n {
        let starts = row[i].ch == '/' || (row[i].ch == '~' && i + 1 < n && row[i + 1].ch == '/');
        if !starts {
            i += 1;
            continue;
        }
        let len = row[i..].iter().take_while(|c| is_url_char(c.ch)).count();
        let stops: Vec<usize> = (i + 1..i + len)
            .filter(|&c| is_fullwidth_stop(row[c].ch))
            .chain([i + len])
            .collect();
        // 全角标点可能是文件名的一部分，也可能是后面的句子：取磁盘上存在的最长一段。
        let hit = stops.iter().rev().find_map(|&stop| {
            let end = trim_end(row, i, stop, ".,;:!?)]'");
            let token = cells_to_token(row, i, end);
            // 单独一个斜杠是「在建 / 规划」这种分隔符，不是根目录。
            let path = (token != "/").then(|| expand_existing_path(&token))??;
            Some((end, path))
        });
        i = match hit {
            Some((end, path)) => {
                out.push((i, end - 1, path));
                end
            }
            None => stops[0],
        };
    }
    out
}

/// 把 `[start, end)` 列上的可见字符拼成字符串：跳过宽字符占位 `'\0'`，并带上基字符
/// 上的零宽字符（变体选择器等）。列范围本身仍含占位格，悬停高亮才能盖满两格。
pub(crate) fn cells_to_token(row: &[Cell], start: usize, end: usize) -> String {
    let mut s = String::new();
    for c in row.iter().take(end.min(row.len())).skip(start) {
        if c.ch == '\0' {
            continue;
        }
        s.push(c.ch);
        if let Some(zw) = c.zw.as_deref() {
            s.extend(zw.iter().copied());
        }
    }
    s
}

/// `~` 展开成 home 目录，并确认路径在磁盘上真实存在（文件或目录）；不存在则不认为
/// 是可点路径，避免误判。
pub(crate) fn expand_existing_path(token: &str) -> Option<String> {
    let expanded = match token.strip_prefix('~') {
        Some(rest) => dirs::home_dir()?
            .join(rest.trim_start_matches('/'))
            .to_string_lossy()
            .into_owned(),
        None => token.to_string(),
    };
    std::path::Path::new(&expanded).exists().then_some(expanded)
}

fn scheme_len(row: &[Cell], i: usize) -> Option<usize> {
    ["https://", "http://"].into_iter().find_map(|scheme| {
        let written = row[i..].iter().map(|cell| cell.ch).take(scheme.len());
        written.eq(scheme.chars()).then_some(scheme.len())
    })
}

fn is_url_char(c: char) -> bool {
    // `'\0'` = 宽字符占位格：扫描 token 时要当成「继续」而不是断点，否则
    // `/Users/中文/x` 会在「中」后被截断。真正拼字符串时再跳过（见 cells_to_token）。
    c == '\0' || (!c.is_whitespace() && !matches!(c, '<' | '>' | '"' | '`' | '|' | '{' | '}' | '^'))
}
