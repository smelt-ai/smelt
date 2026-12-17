//! 内嵌终端前端：连接 smeltd 守护进程拿字节流 + alacritty_terminal 做终端状态机。
//!
//! PTY 与 shell 活在 smeltd 里（GUI 退出不杀会话，重开按 id 重连并重放恢复画面，
//! 类 tmux；协议见 crates/smeltd/src/main.rs 头注释）。数据流：后台线程读守护 socket →
//! vte 解析器 advance → 更新共享的 Term 网格；UI 线程定时对网格做快照并重绘。

use std::io::{BufRead, BufReader, Read, Write};
use std::net::Shutdown;
use std::sync::atomic::{AtomicBool, AtomicU64, AtomicUsize, Ordering};
use std::sync::{Arc, Mutex};
use std::thread;
use std::time::{Duration, Instant};

use alacritty_terminal::event::{Event, EventListener, WindowSize};
use alacritty_terminal::grid::{Dimensions, Scroll};
use alacritty_terminal::index::{Column, Direction, Line, Point, Side};
use alacritty_terminal::selection::{Selection, SelectionType};
use alacritty_terminal::term::cell::{Cell as GridCell, Flags};
use alacritty_terminal::term::color::Colors;
use alacritty_terminal::term::search::{RegexIter, RegexSearch};
use alacritty_terminal::term::{
    Config, Osc52, SEMANTIC_ESCAPE_CHARS, Term, TermDamage, TermMode, point_to_viewport,
    viewport_to_point,
};
use alacritty_terminal::vte::ansi::{Color, CursorShape, NamedColor, Processor, Rgb};
use gpui::RenderImage;
use smelt_plugin_api::client::protocol::daemon::{DaemonOperation, TerminalOpenErrorCode};
use smelt_plugin_api::client::{Connector, RuntimeStream};
use smelt_plugin_api::model::kitty_graphics::{
    GraphicsSplitter, Layout, PLACEHOLDER, Piece, PlaceholderCell, Relay, anchors_in,
    placeholder_marks, resolve_placeholder, without_anchors, without_graphics,
};

use crate::links::trim_autolinks;
use crate::redraw::{self, RedrawReceiver};

type SearchMatch = (Point, Point);
type SearchResult = (u64, String, i32, Vec<SearchMatch>);
type HandshakeResult = (
    BufReader<RuntimeStream>,
    TermSize,
    usize,
    Option<String>,
    DaemonAnswers,
);

/// 守护替桌面答了哪些程序查询，打开会话时守护声明。没声明的由桌面的终端自己答：远程机器
/// 上的守护可能是旧版。新版守护全答，桌面开几个都只答一次。
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
struct DaemonAnswers {
    /// 颜色查询（OSC 4 / 10 / 11 …）。
    colors: bool,
    /// 其余查询：设备属性、光标位置、键盘和模式状态、尺寸。
    queries: bool,
}

impl DaemonAnswers {
    fn from_handshake(v: &serde_json::Value) -> Self {
        let queries = v["daemon_answers_queries"].as_bool().unwrap_or(false);
        Self {
            colors: queries
                || v["daemon_handles_color_requests"]
                    .as_bool()
                    .unwrap_or(false),
            queries,
        }
    }
}

/// 深浅色跟着当前主题：主题装上时组件库记下它的明暗（`ui_theme::is_light`），终端不另存
/// 一份。下面的 `default_fg`/`default_bg`/`palette` 都按它取。
pub fn is_dark() -> bool {
    !smelt_plugin_api::ui::ui_theme::is_light()
}

/// 测试用：深浅色模式和用户自选底色都是进程级全局态，同一个测试二进制里的用例
/// 并行跑会互相踩。凡是要定住这些全局态的用例统一在这把锁上排队。
#[cfg(test)]
pub(crate) fn lock_theme_globals() -> std::sync::MutexGuard<'static, ()> {
    static LOCK: Mutex<()> = Mutex::new(());
    LOCK.lock().unwrap_or_else(|poisoned| poisoned.into_inner())
}

/// 默认前景色：深色取 iTerm2 风格灰白正文，浅色取近白底 + 深灰正文。
const DEFAULT_FG_DARK: u32 = 0x00d8_d8d8;
const DEFAULT_FG_LIGHT: u32 = 0x0024_292e;

pub fn default_fg() -> u32 {
    if is_dark() {
        DEFAULT_FG_DARK
    } else {
        DEFAULT_FG_LIGHT
    }
}

/// 默认背景色：主题的窗口底（`ui_theme::bg`），终端的「默认底色」格子不铺色，透出窗口那一层
/// （有材质时是毛玻璃），这个值是它代表的颜色。OSC 11 应答和下发给手机的配色快照取它，TUI
/// 按查到的底色挑灰度。ANSI 16 色板（下面 PALETTE_DARK/LIGHT）仍是 Tokyo Night 配色（语法
/// 高亮，不是界面皮）。
pub fn default_bg() -> u32 {
    smelt_plugin_api::ui::ui_theme::bg()
}

/// 16 色 ANSI 调色板：深色沿用 Tokyo Night（白/亮白改为灰白/纯白，iTerm2 风格）；
/// 浅色是同色相压深/加饱和的对应版本，保证在浅底上仍有足够对比度。
const PALETTE_DARK: [u32; 16] = [
    0x0015_161e,
    0x00f7_768e,
    0x009e_ce6a,
    0x00e0_af68,
    0x007a_a2f7,
    0x00bb_9af7,
    0x007d_cfff,
    0x00c7_c7c7,
    0x002c_3149,
    0x00f7_768e,
    0x009e_ce6a,
    0x00e0_af68,
    0x007a_a2f7,
    0x00bb_9af7,
    0x007d_cfff,
    0x00ff_ffff,
];
const PALETTE_LIGHT: [u32; 16] = [
    // 显式 ANSI black 常被 TUI 用来画分隔线；浅底上用深灰，避免比正文还抢眼。
    0x003f_4654,
    0x00c0_324a,
    0x004e_8a2f,
    0x00a1_690f,
    0x0037_60bf,
    0x0078_47bd,
    0x000f_7b9e,
    0x004a_4a4a,
    0x006b_7089,
    0x00d7_495f,
    0x005f_ae3f,
    0x00c4_8511,
    0x002e_6fe0,
    0x0091_61d9,
    0x0010_93c2,
    0x001a_1b26,
];

fn palette() -> &'static [u32; 16] {
    if is_dark() {
        &PALETTE_DARK
    } else {
        &PALETTE_LIGHT
    }
}

/// 当前 ANSI 16 色板（发给运行时的配色快照用，见 [`crate::theme`]）。
pub fn ansi_palette() -> &'static [u32; 16] {
    palette()
}

/// 一个渲染用的终端单元：字符 + 前景/背景 rgb + 字形修饰 + 是否在选区内。
///
/// 需要 Clone：跨物理行拼接链接文本（见 terminal_view.rs 的 `wrapped_line_range` /
/// 软换行拼接逻辑）要把若干行的 cell 拷进一个临时缓冲区再整体扫描。
#[derive(Clone)]
pub struct Cell {
    pub ch: char,
    pub fg: u32,
    pub bg: u32,
    pub bold: bool,
    /// SGR 3。bat / delta 的注释、agent 输出的强调文本都在用。
    pub italic: bool,
    /// SGR 2（faint）。CLI 里做视觉层级的主力——git 的次要信息、`ls` 的元数据、
    /// agent 的灰色提示行。渲染侧把前景色的 alpha 乘 0.7（跟 Zed / alacritty 一致）。
    pub dim: bool,
    /// 任意一种下划线（SGR 4 及其变体，alacritty 的 `ALL_UNDERLINES` 聚合位）。
    pub underline: bool,
    /// 下划线是波浪线（SGR 4:3）。编译器诊断、`rg --hyperlink`、TUI 的错误标注在用。
    pub undercurl: bool,
    /// SGR 9 删除线。
    pub strikeout: bool,
    /// 挂在这一格上的**零宽字符**（alacritty 的 `cell.zerowidth()`）：变体选择器
    /// （`⚠` + U+FE0F 才是彩色 emoji ⚠️）、组合变音符（`e` + U+0301 = é）、ZWJ 等。
    ///
    /// 它们必须跟着基字符一起交给排版器，但**不占格子**。丢掉的话：emoji 掉成黑白字形，
    /// 带声调的文字直接掉音标——而 alacritty 复制时是带上它们的，于是「看到的 ≠ 复制到的」。
    /// 绝大多数格子没有零宽字符，用 Option 免掉每格一次分配。
    pub zw: Option<Box<[char]>>,
    /// OSC 8 超链接（`ESC]8;;uri ST`）的目标 URI。`eza` / `gh` / `npm` / `cargo` 和各家
    /// agent 都在用它——**可见文本是标题、URL 藏在协议里**，所以光靠正则扫可见文本
    /// （见 find_urls）是找不到的。这是终端协议层的东西，不绑定任何一家 agent。
    pub link: Option<Arc<str>>,
    /// 这一格的底色是不是「终端默认底色」。**必须按颜色枚举判**（`Color::Named(Background)`，
    /// 跟 Zed 的 `is_default_background_color` 一致），不能拿解析出来的 RGB 去比：应用完全
    /// 可以显式设一个恰好等于默认底色的 RGB（`\e[48;2;…m`），那时它是「真的画了一块底色」，
    /// 而我们开着背景图 / 透明度时，默认底色的格子是**留空让背景透出来**的——判错就会在
    /// 本该是纯色块的地方漏出背景图。
    pub bg_default: bool,
    pub selected: bool,
}

/// 选区类型（对 terminal_view 屏蔽 alacritty 的 SelectionType）：
/// Simple=普通拖选，Word=双击选词（语义边界），Line=三击选整行。
#[derive(Clone, Copy)]
pub enum SelectionKind {
    Simple,
    Word,
    Line,
}

/// 光标形状（对 terminal_view 屏蔽 alacritty 的 CursorShape）。应用用 DECSCUSR
/// （`CSI Ps SP q`）切换——zsh 的 vi-mode 用它在插入态显竖线、普通态显方块。
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum CursorKind {
    /// 实心方块（默认）
    Block,
    /// 下划线
    Underline,
    /// 竖线
    Bar,
    /// 空心方块
    Hollow,
}

/// 一帧终端快照：网格行 + 光标。
pub struct Frame {
    pub rows: Vec<Vec<Cell>>,
    /// **可见**光标 (行, 列, 形状)。None = 已上滚离开可视区，或应用用 `CSI ?25l`
    /// 隐藏了光标——全屏 TUI（Cursor CLI / Claude Code 等）常隐藏真实光标、在自己的
    /// 输入框里画反色假光标，这时真实光标往往停在角落，照画会多出一个孤立色块。
    pub cursor: Option<(usize, usize, CursorKind)>,
    /// 光标**位置** (行, 列)，含被隐藏的情况；None 仅表示不在可视区内。
    /// IME 候选窗 / 预编辑串定位用——光标藏没藏，输入法都得知道往哪落。
    pub cursor_pos: Option<(usize, usize)>,
    /// `wrapped[i] == true` 表示第 i 行是**软换行**——内容本来更长，只是屏幕宽度不够
    /// 被截到下一行，并不是应用真的输出了换行符（alacritty 的 `Flags::WRAPLINE`，打在
    /// 该行最后一格上）。终端里打印的长链接常常正好卡在这种断点上：链接识别
    /// （见 links.rs 的 `find_links`）按整行扫描的话会在断点处把 URL 切成两截，
    /// 点击只拿到前/后半截、打开错误地址（#21）。用这个数组把同一条软换行链串起来的
    /// 物理行拼成一行再扫描，就不会切错。长度与 `rows` 一致。
    pub wrapped: Vec<bool>,
    /// 这一帧要画的 kitty 图形，按层级从低到高。见 [`ImagePaint`]。
    pub images: Vec<ImagePaint>,
}

/// 这一帧要画的一块 kitty 图形。坐标以格为单位、相对可视区左上角：锚点可能在可视区上方
/// （行号为负），图片从那里伸进来。
pub struct ImagePaint {
    pub image: Arc<RenderImage>,
    /// 原始像素尺寸，源图裁剪按它算。
    pub image_size: (u32, u32),
    pub layout: Layout,
    /// 放置区域左上角那一格 (行, 列)。
    pub anchor: (i32, i32),
    /// 只画这一块格子 (起始行, 起始列, 行数, 列数)：直接放置是整个放置区域，占位符是同一行里
    /// 连续的一段。
    pub clip: (i32, i32, u32, u32),
}

/// 一次 `snapshot()` 调用期间固定的配色表，避免每格重读全局状态。
#[derive(Clone, Copy)]
struct SnapshotPalette {
    default_fg: u32,
    default_bg: u32,
    ansi: &'static [u32; 16],
}

impl SnapshotPalette {
    fn current() -> Self {
        Self {
            default_fg: default_fg(),
            default_bg: default_bg(),
            ansi: palette(),
        }
    }

    #[inline]
    fn resolve(self, color: Color, is_fg: bool, overrides: &Colors) -> u32 {
        match color {
            Color::Spec(rgb) => rgb_u32(rgb),
            Color::Indexed(i) => {
                overrides[i as usize].map_or_else(|| indexed_rgb_with(i, self.ansi), rgb_u32)
            }
            Color::Named(n) => overrides[n].map_or_else(|| named_rgb_with(n, is_fg, self), rgb_u32),
        }
    }
}

/// 把 alacritty 的 Color 解析成 0xRRGGBB。is_fg 决定「默认色」取前景还是背景。
/// 程序用 OSC 4 / 10 / 11 改过的颜色（alacritty 记在 `overrides` 里）优先于主题色，
/// 跟主流终端一致：base16-shell 这类主题脚本、TUI 自己换底色都靠它。
#[cfg(test)]
fn resolve(color: Color, is_fg: bool, overrides: &Colors) -> u32 {
    SnapshotPalette::current().resolve(color, is_fg, overrides)
}

/// kitty 占位符把图片 id 记在前景色、放置 id 记在下划线颜色里：真彩是 24 位整数，256 色是下标。
fn graphics_id(color: Color) -> u32 {
    match color {
        Color::Spec(rgb) => rgb_u32(rgb),
        Color::Indexed(index) => u32::from(index),
        Color::Named(_) => 0,
    }
}

/// 一帧要画的 kitty 图形：可视区里的锚点、可视区上方还伸得进来的锚点，以及占位符格子
/// （同一行里连续、属于同一放置的并成一段）。找不到图的跳过，格子本来就是空白。
fn image_paints<T: EventListener>(
    images: &crate::terminal_images::TerminalImages,
    term: &Term<T>,
    display_offset: usize,
    cols: usize,
    mut anchors_seen: Vec<(i32, i32, u64)>,
    placeholders: &[(usize, usize, PlaceholderCell)],
) -> Vec<ImagePaint> {
    let reach = images.tallest_anchored_rows();
    if reach > 1 {
        let top = -(display_offset as i32);
        let first = (top - (reach as i32 - 1)).max(term.topmost_line().0);
        for line in first..top {
            let grid_row = &term.grid()[Line(line)];
            for column in 0..cols.min(term.columns()) {
                if let Some(zw) = grid_row[Column(column)].zerowidth() {
                    for anchor in anchors_in(zw) {
                        anchors_seen.push((line - top, column as i32, anchor));
                    }
                }
            }
        }
    }

    let mut paints = Vec::new();
    for (row, column, anchor) in anchors_seen {
        if let Some((image, layout)) = images.anchored(anchor) {
            paints.push(ImagePaint {
                image: Arc::clone(&image.render),
                image_size: image.size,
                layout: *layout,
                anchor: (row, column),
                clip: (row, column, layout.rows, layout.columns),
            });
        }
    }

    let mut i = 0;
    while let Some(&(row, column, first)) = placeholders.get(i) {
        let mut len = 1;
        while placeholders
            .get(i + len)
            .is_some_and(|&(next_row, next_column, next)| {
                next_row == row
                    && next_column == column + len
                    && next.image == first.image
                    && next.placement == first.placement
                    && next.row == first.row
                    && next.column == first.column + len as u32
            })
        {
            len += 1;
        }
        if let Some((image, layout)) = images.virtual_placement(first.image, first.placement) {
            paints.push(ImagePaint {
                image: Arc::clone(&image.render),
                image_size: image.size,
                layout: *layout,
                anchor: (
                    row as i32 - first.row as i32,
                    column as i32 - first.column as i32,
                ),
                clip: (row as i32, column as i32, 1, len as u32),
            });
        }
        i += len;
    }
    paints.sort_by_key(|paint| paint.layout.z);
    paints
}

fn rgb_u32(rgb: Rgb) -> u32 {
    ((rgb.r as u32) << 16) | ((rgb.g as u32) << 8) | rgb.b as u32
}

#[inline]
fn named_rgb_with(n: NamedColor, is_fg: bool, pal: SnapshotPalette) -> u32 {
    use NamedColor::*;
    let p = pal.ansi;
    match n {
        Black => p[0],
        Red => p[1],
        Green => p[2],
        Yellow => p[3],
        Blue => p[4],
        Magenta => p[5],
        Cyan => p[6],
        White => p[7],
        BrightBlack => p[8],
        BrightRed => p[9],
        BrightGreen => p[10],
        BrightYellow => p[11],
        BrightBlue => p[12],
        BrightMagenta => p[13],
        BrightCyan => p[14],
        BrightWhite => p[15],
        Background => pal.default_bg,
        // Foreground / Cursor / Dim* / 未来新增变体统一回落到默认色
        _ => {
            if is_fg {
                pal.default_fg
            } else {
                pal.default_bg
            }
        }
    }
}

/// xterm 256 色索引 → rgb：0-15 用调色板，16-231 为 6×6×6 色立方，232-255 为灰阶。
#[inline]
fn indexed_rgb_with(i: u8, ansi: &[u32; 16]) -> u32 {
    match i {
        0..=15 => ansi[i as usize],
        16..=231 => {
            let i = i - 16;
            let step = |v: u8| -> u32 { if v == 0 { 0 } else { 55 + v as u32 * 40 } };
            (step(i / 36) << 16) | (step((i % 36) / 6) << 8) | step(i % 6)
        }
        232..=255 => {
            let v = 8 + (i as u32 - 232) * 10;
            (v << 16) | (v << 8) | v
        }
    }
}

/// 终端尺寸，实现 alacritty 的 Dimensions（先固定行列，resize 留到下一步）。
#[derive(Clone, Copy)]
pub struct TermSize {
    pub rows: usize,
    pub cols: usize,
}

impl Dimensions for TermSize {
    fn total_lines(&self) -> usize {
        self.rows
    }
    fn screen_lines(&self) -> usize {
        self.rows
    }
    fn columns(&self) -> usize {
        self.cols
    }
}

/// 网格行列 + 单元格像素尺寸，给 OSC/CSI 查询（TextAreaSizeRequest）和 PTY resize 用。
#[derive(Clone, Copy)]
struct TermMetrics {
    rows: u16,
    cols: u16,
    /// 单格宽/高（像素）。0 = 未知（首帧量字宽之前）。
    cell_w: u16,
    cell_h: u16,
}

#[derive(Default)]
struct DaemonGeometrySignal {
    generation: u64,
    geometry: Option<smelt_plugin_api::model::osc::TerminalGeometryOsc>,
}

/// smeltd 对单帧的硬上限；大输入由 writer 线程按这个值流式切分后再写 socket。
const TERMINAL_FRAME_MAX_BYTES: usize = 1 << 20;
const TERMINAL_WRITE_QUEUE_CAPACITY: usize = 256;
/// 输入请求本身可以大于帧队列预算，但仍要有独立上限，避免用户连续粘贴把内存吃满。
const TERMINAL_PENDING_INPUT_MAX_BYTES: usize = 64 * 1024 * 1024;
const TERMINAL_WRITE_QUEUE_MAX_BYTES: usize = 4 * 1024 * 1024;

enum TerminalWrite {
    /// 已经是单帧的控制/resize 写入。
    Frame { ty: u8, payload: Vec<u8> },
    /// 用户/终端输入；writer 线程消费时再按单帧上限切分，保持请求内顺序。
    Input(Vec<u8>),
    /// 输出确认。不带数值：writer 发的时候读最新的累计字节数，排队期间的多次确认
    /// 自然合并成一帧，读线程每批都确认也不会把写队列塞满。
    Ack,
}

/// GUI / PTY 读线程到 smeltd attachment 的单写端。
///
/// 所有实际 socket 写入都在专属线程里执行；调用方只做有界 `try_send`，因此守护停止
/// 消费时不能把 GPUI 主线程睡在内核的 `send`/`write` 里。队列满或写线程失败则主动
/// 断开 attachment，复用既有的自动 reattach；输入请求另有 64 MiB 上限，避免把
/// 单次大粘贴误当成 4 MiB 的帧队列上限。
#[derive(Clone)]
struct TerminalWriter {
    tx: smol::channel::Sender<TerminalWrite>,
    queued_bytes: Arc<AtomicUsize>,
    pending_input_bytes: Arc<AtomicUsize>,
    /// 读线程已处理的累计输出字节数（从快照第一个字节算起），守护按它做流控。
    consumed: Arc<AtomicU64>,
    /// 已经有一个 `Ack` 在写队列里，后来的确认只需更新 `consumed`。
    ack_queued: Arc<AtomicBool>,
    shutdown: Arc<RuntimeStream>,
    closed: Arc<AtomicBool>,
}

impl TerminalWriter {
    fn start(mut stream: RuntimeStream) -> std::io::Result<Self> {
        stream.set_write_timeout(Some(WRITE_TIMEOUT))?;
        let shutdown = Arc::new(stream.try_clone()?);
        let (tx, rx) = smol::channel::bounded(TERMINAL_WRITE_QUEUE_CAPACITY);
        let writer = Self {
            tx,
            queued_bytes: Arc::new(AtomicUsize::new(0)),
            pending_input_bytes: Arc::new(AtomicUsize::new(0)),
            consumed: Arc::new(AtomicU64::new(0)),
            ack_queued: Arc::new(AtomicBool::new(false)),
            shutdown,
            closed: Arc::new(AtomicBool::new(false)),
        };
        let worker = writer.clone();
        std::thread::Builder::new()
            .name("smelt-terminal-writer".into())
            .spawn(move || {
                while let Ok(write) = rx.recv_blocking() {
                    let result = match write {
                        TerminalWrite::Frame { ty, payload } => {
                            debug_assert!(payload.len() <= TERMINAL_FRAME_MAX_BYTES);
                            let byte_len = payload.len();
                            let result = write_frame(&mut stream, ty, &payload);
                            worker.queued_bytes.fetch_sub(byte_len, Ordering::AcqRel);
                            result
                        }
                        TerminalWrite::Input(bytes) => {
                            let byte_len = bytes.len();
                            let mut result = Ok(());
                            for payload in bytes.chunks(TERMINAL_FRAME_MAX_BYTES) {
                                if let Err(error) = write_frame(&mut stream, 0, payload) {
                                    result = Err(error);
                                    break;
                                }
                            }
                            worker
                                .pending_input_bytes
                                .fetch_sub(byte_len, Ordering::AcqRel);
                            result
                        }
                        TerminalWrite::Ack => {
                            // 先清标记再读数：读之后才到的确认会再排一帧，不会漏。
                            worker.ack_queued.store(false, Ordering::Release);
                            let consumed = worker.consumed.load(Ordering::Acquire);
                            write_frame(&mut stream, 2, &consumed.to_be_bytes())
                        }
                    };
                    if result.is_err() {
                        worker.close();
                        return;
                    }
                }
            })?;
        Ok(writer)
    }

    fn reserve_bytes(&self, byte_len: usize) -> bool {
        if byte_len == 0 || byte_len > TERMINAL_WRITE_QUEUE_MAX_BYTES {
            return byte_len == 0;
        }
        let mut queued = self.queued_bytes.load(Ordering::Acquire);
        loop {
            if self.closed.load(Ordering::Acquire)
                || queued > TERMINAL_WRITE_QUEUE_MAX_BYTES.saturating_sub(byte_len)
            {
                return false;
            }
            match self.queued_bytes.compare_exchange_weak(
                queued,
                queued + byte_len,
                Ordering::AcqRel,
                Ordering::Acquire,
            ) {
                Ok(_) => return true,
                Err(current) => queued = current,
            }
        }
    }

    /// 按帧占用控制帧队列预算。`TERMINAL_WRITE_QUEUE_MAX_BYTES` 限制的是同时等待
    /// writer 消费的帧，而不是一次输入请求的总长度。
    fn enqueue_frames<'a, I>(&self, ty: u8, payloads: I) -> bool
    where
        I: IntoIterator<Item = &'a [u8]>,
    {
        for payload in payloads {
            debug_assert!(payload.len() <= TERMINAL_FRAME_MAX_BYTES);
            let payload_len = payload.len();
            if !self.reserve_bytes(payload_len) {
                self.close();
                return false;
            }
            match self.tx.try_send(TerminalWrite::Frame {
                ty,
                payload: payload.to_vec(),
            }) {
                Ok(()) => {}
                Err(_) => {
                    self.queued_bytes.fetch_sub(payload_len, Ordering::AcqRel);
                    self.close();
                    return false;
                }
            }
        }
        true
    }

    /// 确认已处理到第 `consumed` 个输出字节。不确认，守护就会认为这个客户端跟不上，
    /// 把后续输出合并成关键帧。
    fn acknowledge(&self, consumed: u64) {
        self.consumed.store(consumed, Ordering::Release);
        if self.ack_queued.swap(true, Ordering::AcqRel) {
            return;
        }
        if self.tx.try_send(TerminalWrite::Ack).is_err() {
            // 写队列满说明 writer 已经卡死，和输入排不进去同样处理：断开走重连。
            self.close();
        }
    }

    fn send_input(&self, bytes: &[u8]) -> bool {
        if bytes.is_empty() {
            return true;
        }
        if bytes.len() > TERMINAL_PENDING_INPUT_MAX_BYTES {
            // `false` 的语义必须是「这一整段输入没有进入旧 attachment」。
            // 否则上层在 reattach 后无法安全补发，用户就会在断线窗口里丢键。
            self.close();
            return false;
        }
        let mut pending = self.pending_input_bytes.load(Ordering::Acquire);
        loop {
            if self.closed.load(Ordering::Acquire) {
                return false;
            }
            if pending > TERMINAL_PENDING_INPUT_MAX_BYTES.saturating_sub(bytes.len()) {
                // 不把新输入塞到一个已经无法及时排空的旧连接后面。关闭 attachment
                // 让上层走同一条 reattach + 保序补发路径，避免新旧两条流乱序。
                self.close();
                return false;
            }
            match self.pending_input_bytes.compare_exchange_weak(
                pending,
                pending + bytes.len(),
                Ordering::AcqRel,
                Ordering::Acquire,
            ) {
                Ok(_) => break,
                Err(current) => pending = current,
            }
        }
        if self
            .tx
            .try_send(TerminalWrite::Input(bytes.to_vec()))
            .is_err()
        {
            self.pending_input_bytes
                .fetch_sub(bytes.len(), Ordering::AcqRel);
            self.close();
            return false;
        }
        true
    }

    fn send_resize(&self, payload: &[u8]) -> bool {
        if payload.len() > TERMINAL_FRAME_MAX_BYTES {
            self.close();
            return false;
        }
        self.enqueue_frames(1, std::iter::once(payload))
    }

    fn close(&self) {
        if !self.closed.swap(true, Ordering::AcqRel) {
            self.tx.close();
            // `shutdown` 也是系统调用。这里可能由 GPUI 回调（队列满 / 视图销毁）触发，
            // 所以同样交给后台，不能为了打断一个卡住的 writer 又把 UI 拖进内核。
            let shutdown = Arc::clone(&self.shutdown);
            let _ = std::thread::Builder::new()
                .name("smelt-terminal-close".into())
                .spawn(move || {
                    let _ = shutdown.shutdown(Shutdown::Both);
                });
        }
    }
}

/// 事件代理：alacritty 的 EventListener。BEL 不管：响铃提醒由运行时扫输出时判定。
/// OSC 0/2 标题直接忽略：它不是会话名，这里也不保存。
/// PtyWrite / ClipboardStore / TextAreaSizeRequest → 写回 PTY 或系统剪贴板。程序的查询由新守护
/// 答，旧守护没声明的那类才由客户端兜底（见 [`DaemonAnswers`]）。
/// 其余事件仍忽略（重绘走 UI 定时快照）。
#[derive(Clone)]
struct EventProxy {
    /// 守护连接写队列，跟 [`Terminal`] 自己发键盘输入共用同一个单消费者，保证帧不会
    /// 交叉，同时调用方不直接执行 socket I/O。
    writer: TerminalWriter,
    /// 当前网格/单元格尺寸（TextAreaSizeRequest 应答用）。
    metrics: Arc<Mutex<TermMetrics>>,
    /// 守护替桌面答了哪些查询。
    daemon_answers: DaemonAnswers,
}

impl EventProxy {
    /// 把响应字节当作「PTY 输入」帧写回守护——对 shell/CLI 来说，终端主动应答的
    /// 查询（光标位置、颜色）和用户敲键盘没有区别，都是它 stdin 收到的字节。
    fn write_pty(&self, bytes: &[u8]) {
        let _ = self.writer.send_input(bytes);
    }

    /// alacritty 自己不记「当前实际渲染色」，查询颜色时要由我们把 RGB 值喂回去。
    /// smelt 没有运行时改色的路径（无 OSC 4/10/11 set-color 场景），直接用当前主题的
    /// 默认前景 / 背景 / 16 色板作答，覆盖 CLI 常见的「查一下背景色决定用什么灰」——
    /// 取的是 `palette()`/`default_fg`/`default_bg`，跟着当前主题的明暗一起切换。
    fn resolve_color(index: usize) -> Rgb {
        let to_rgb = |hex: u32| Rgb {
            r: ((hex >> 16) & 0xff) as u8,
            g: ((hex >> 8) & 0xff) as u8,
            b: (hex & 0xff) as u8,
        };
        let p = palette();
        if index < p.len() {
            to_rgb(p[index])
        } else if index == NamedColor::Background as usize {
            to_rgb(default_bg())
        } else {
            to_rgb(default_fg())
        }
    }
}

impl EventListener for EventProxy {
    fn send_event(&self, event: Event) {
        match event {
            // 光标位置 / 设备属性等查询-应答协议：不回应会让依赖精确光标位置渲染
            // 的 TUI（如 Claude Code 的输入框 ghost-text 补全）拿不到定位信息。
            Event::PtyWrite(text) if !self.daemon_answers.queries => {
                self.write_pty(text.as_bytes())
            }
            Event::ColorRequest(index, format) if !self.daemon_answers.colors => {
                self.write_pty(format(Self::resolve_color(index)).as_bytes())
            }
            // OSC 52：应用把文本写到系统剪贴板。远程会话、嵌套 tmux、部分 CLI 复制都靠
            // 它。走系统工具，不必绕到 UI 线程——EventProxy 跑在 PTY 读线程上。读剪贴板
            // 在 `term_config` 里关掉了，alacritty 不会发 ClipboardLoad。
            Event::ClipboardStore(_ty, data) => os_clipboard_write(&data),
            Event::TextAreaSizeRequest(format) if !self.daemon_answers.queries => {
                let m = self.metrics.lock().ok().map(|g| *g).unwrap_or(TermMetrics {
                    rows: 24,
                    cols: 80,
                    cell_w: 0,
                    cell_h: 0,
                });
                let ws = WindowSize {
                    num_lines: m.rows,
                    num_cols: m.cols,
                    cell_width: m.cell_w,
                    cell_height: m.cell_h,
                };
                self.write_pty(format(ws).as_bytes());
            }
            _ => {}
        }
    }
}

/// OSC 52 写系统剪贴板。macOS 用 `pbcopy`（任意线程可调）；其它平台静默忽略。
fn os_clipboard_write(text: &str) {
    #[cfg(target_os = "macos")]
    {
        use std::io::Write;
        use std::process::{Command, Stdio};
        if let Ok(mut child) = Command::new("pbcopy").stdin(Stdio::piped()).spawn() {
            if let Some(mut stdin) = child.stdin.take() {
                let _ = stdin.write_all(text.as_bytes());
            }
            let _ = child.wait();
        }
    }
    #[cfg(not(target_os = "macos"))]
    {
        let _ = text;
    }
}

// OSC 9/99/777 通知由 smeltd 在 PTY 输出泵里扫，走事件总线推来，客户端不扫。

/// alacritty Term 的统一配置（生产 spawn 与测试共用，防两边漂移）：
/// - 解析语义（kitty_keyboard 等）来自 `smelt_plugin_api::model::term_config`，与 smeltd 的权威
///   Term 同源；GUI 不得在这里单独改解析语义。
/// - semantic_escape_chars：双击选词的断词字符。默认集合只有半角标点，中文场景下
///   全角标点也该断词（双击「数据层：字段」不该整段连选），追加常用全角标点。
fn term_config() -> Config {
    Config {
        semantic_escape_chars: format!(
            "{SEMANTIC_ESCAPE_CHARS}：，。；！？、（）「」『』【】《》“”‘’"
        ),
        // OSC 52 只许写、不许读：终端里任何程序（包括远程运行时上的）都能发读请求，
        // 放开就等于让它们静默读走本机剪贴板。主流终端默认也是关着或逐次询问。
        osc52: Osc52::OnlyCopy,
        ..smelt_plugin_api::model::term_config::emulation_config()
    }
}

/// 客户端 → 守护的帧：`[type:u8][len:u32 BE][payload]`。type 0=输入，1=resize，
/// 2=输出确认（已处理的累计字节数，u64 BE）。
fn write_frame(w: &mut RuntimeStream, ty: u8, payload: &[u8]) -> std::io::Result<()> {
    let mut frame = Vec::with_capacity(5 + payload.len());
    frame.push(ty);
    frame.extend_from_slice(&(payload.len() as u32).to_be_bytes());
    frame.extend_from_slice(payload);
    w.write_all(&frame)
}

/// 编码一帧鼠标事件。`button`：0=左键、3=X10 松开、32=左键拖动等（xterm 约定）。
/// `pressed` 只对 SGR 有意义（`M` vs `m`）；X10 松开时调用方应传 button=3。
fn encode_mouse(mode: TermMode, button: u8, pressed: bool, row: usize, col: usize) -> Vec<u8> {
    let cx = col.saturating_add(1);
    let cy = row.saturating_add(1);
    if mode.contains(TermMode::SGR_MOUSE) {
        format!(
            "\x1b[<{button};{cx};{cy}{}",
            if pressed { 'M' } else { 'm' }
        )
        .into_bytes()
    } else {
        // X10：各值偏移 32，坐标裁到 223。
        let cb = button.min(223);
        let bx = 32u8.saturating_add(cx.min(223) as u8);
        let by = 32u8.saturating_add(cy.min(223) as u8);
        vec![0x1b, b'[', b'M', 32 + cb, bx, by]
    }
}

/// `scroll_wheel` 的分流结果：要么把字节喂给应用，要么滚本地 history。
#[derive(Debug, PartialEq, Eq)]
pub(crate) enum ScrollWheelPlan {
    Send(Vec<u8>),
    LocalHistory(i32),
}

/// 编码滚轮 SGR 事件（button 64/65，坐标 1 基）。
fn encode_wheel_sgr(up: bool, count: usize, row: usize, col: usize) -> Vec<u8> {
    let cb: u8 = if up { 64 } else { 65 };
    let cx = col.saturating_add(1);
    let cy = row.saturating_add(1);
    let one = format!("\x1b[<{cb};{cx};{cy}M");
    one.repeat(count).into_bytes()
}

/// 编码滚轮 X10 事件。
fn encode_wheel_x10(up: bool, count: usize, row: usize, col: usize) -> Vec<u8> {
    let cb: u8 = if up { 64 } else { 65 };
    let cx = col.saturating_add(1);
    let cy = row.saturating_add(1);
    let bx = 32u8.saturating_add(cx.min(223) as u8);
    let by = 32u8.saturating_add(cy.min(223) as u8);
    let mut buf = Vec::with_capacity(6 * count);
    for _ in 0..count {
        buf.extend_from_slice(&[0x1b, b'[', b'M', 32 + cb, bx, by]);
    }
    buf
}

/// 纯函数：按 TermMode 决定滚轮是转发应用还是滚本地 history。
///
/// **回归点**：alacritty 默认 `TermMode` 含 `ALTERNATE_SCROLL`。主屏上绝不能把它
/// 当成「发方向键」——否则 shell / `make dev` 会打印 `^[[A`，滚动条却仍正常
/// （滚动条走 `set_scroll_offset`，不经过这里）。
///
/// **备用屏（Grok/Claude）**：始终发 SGR 滚轮给进程。本地 `MOUSE_MODE` 位 reattach
/// 后常丢，但进程侧鼠标跟踪通常仍开着；方向键多数 chat TUI 用来改输入/历史，
/// **不**滚 transcript。主屏无 mouse → 本地 history。
pub(crate) fn scroll_wheel_plan(
    mode: TermMode,
    lines: i32,
    row: usize,
    col: usize,
) -> ScrollWheelPlan {
    let count = (lines.unsigned_abs() as usize).clamp(1, 8);
    let up = lines > 0;
    // intersects：很多 TUI 只开 MOUSE_MOTION 一位，contains(MOUSE_MODE) 会漏。
    let mouse_on = mode.intersects(TermMode::MOUSE_MODE);
    let alt_screen = mode.contains(TermMode::ALT_SCREEN);

    if alt_screen || mouse_on {
        // 备用屏即使本地丢了 SGR_MOUSE 位也用 SGR 编码（进程侧常见 1006）。
        if alt_screen || mode.contains(TermMode::SGR_MOUSE) {
            ScrollWheelPlan::Send(encode_wheel_sgr(up, count, row, col))
        } else {
            ScrollWheelPlan::Send(encode_wheel_x10(up, count, row, col))
        }
    } else {
        // 主屏：本地 history。不要用 ALTERNATE_SCROLL 发方向键（默认位常开）。
        ScrollWheelPlan::LocalHistory(lines)
    }
}

/// 把用户输入当成字面量塞进 RegexSearch：转义正则元字符，避免 `foo.bar` 误匹配。
pub(crate) fn escape_regex_literal(s: &str) -> String {
    let mut out = String::with_capacity(s.len() * 2);
    for c in s.chars() {
        if matches!(
            c,
            '\\' | '.' | '+' | '*' | '?' | '(' | ')' | '[' | ']' | '{' | '}' | '|' | '^' | '$'
        ) {
            out.push('\\');
        }
        out.push(c);
    }
    out
}

/// 收集 buffer 内全部命中（上限 `SEARCH_MATCH_CAP`）。
fn collect_search_matches<T>(term: &Term<T>, query: &str) -> Vec<SearchMatch> {
    let pattern = escape_regex_literal(query);
    let Ok(mut regex) = RegexSearch::new(&pattern) else {
        return Vec::new();
    };
    let start = Point::new(term.topmost_line(), Column(0));
    let end = Point::new(term.bottommost_line(), term.last_column());
    RegexIter::new(start, end, Direction::Right, term, &mut regex)
        .take(SEARCH_MATCH_CAP)
        .map(|m| (*m.start(), *m.end()))
        .collect()
}

/// 绝对坐标命中 → 可视区 SearchHit；不在可视区则 None。
pub(crate) fn match_to_viewport_hit(
    start: Point,
    end: Point,
    display_offset: usize,
    cols: usize,
    active: bool,
) -> Option<SearchHit> {
    let vp = point_to_viewport(display_offset, start)?;
    let col_start = vp.column.0;
    let col_end = if end.line == start.line {
        end.column.0
    } else {
        cols.saturating_sub(1)
    };
    Some(SearchHit {
        row: vp.line,
        col_start,
        col_end,
        active,
    })
}

/// 把剪贴板文本编码成写入 PTY 的字节（见 [`Terminal::paste`]）。
/// 抽成纯函数方便单测，不依赖真 PTY。
pub(crate) fn encode_paste(text: &str, bracketed: bool) -> Vec<u8> {
    if bracketed {
        // 剥 ESC：bracketed 内容里若夹着转义序列，会被应用当控制命令执行。
        let cleaned = text.replace('\x1b', "");
        let mut out = Vec::with_capacity(cleaned.len() + 12);
        out.extend_from_slice(b"\x1b[200~");
        out.extend_from_slice(cleaned.as_bytes());
        out.extend_from_slice(b"\x1b[201~");
        out
    } else {
        text.replace("\r\n", "\r").replace('\n', "\r").into_bytes()
    }
}

/// 从访达拖进终端的文件：每个路径按 POSIX shell 的规矩引起来，空格隔开，末尾留一个空格，
/// 接着能打下一个参数（和系统终端一样）。只含安全字符的路径原样放，其余用单引号包，
/// 路径里的单引号写成 `'\''`。
pub(crate) fn dropped_paths_text(paths: &[std::path::PathBuf]) -> String {
    let mut out = String::new();
    for path in paths {
        let path = path.to_string_lossy();
        let safe = !path.is_empty()
            && path
                .chars()
                .all(|c| c.is_ascii_alphanumeric() || "_@%+=:,./-".contains(c));
        if safe {
            out.push_str(&path);
        } else {
            out.push('\'');
            out.push_str(&path.replace('\'', "'\\''"));
            out.push('\'');
        }
        out.push(' ');
    }
    out
}

/// 终端内搜索的一条命中（可视区坐标，0 基；跨行时只标首行起止列）。
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct SearchHit {
    pub row: usize,
    pub col_start: usize,
    pub col_end: usize, // 含
    /// 是否为「当前」命中（下/上一个跳到的那条，画得更醒目）。
    pub active: bool,
}

/// 一次搜索操作的汇总：给搜索条显示「3/12」。
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct SearchStatus {
    /// 当前命中序号（1 基）；0 表示没有命中。
    pub current: usize,
    pub total: usize,
}

/// 滚动条用：`display_offset` 越大越往历史上看；0 = 贴底。
#[derive(Clone, Copy, Debug, Default)]
pub struct ScrollInfo {
    pub offset: usize,
    /// 最大可滚 offset（= history_size）。0 表示没有 scrollback，不必画条。
    pub max_offset: usize,
    pub viewport_rows: usize,
}

/// 单次搜索最多收集的命中数，避免超大缓冲卡顿。
const SEARCH_MATCH_CAP: usize = 2000;
/// 内容变化触发的搜索重扫节流：agent 流式输出时每帧都会触发 `refresh_search_highlights`，
/// 不加节流会每帧 spawn 一个搜索线程。查询串本身变了不受此限制。
const SEARCH_RESCAN_THROTTLE: Duration = Duration::from_millis(200);

/// 读线程每解析完一批、还拿着网格锁时，用它判定网格内容是否真的变了（读并清 alacritty
/// 自带的 damage tracking）。涵盖：PTY 写入的字符/颜色、光标移动、翻滚历史、进出备用
/// 屏幕（vim/less 等全屏 TUI）、resize 等——这些都由 alacritty 自动判定。
///
/// alacritty 的 damage_cursor() 每次都会无条件把**当前**光标格标脏（为闪烁动画设计）。
/// smelt 没有闪烁，这一格本身不算变化：不然只改标题、响铃也会整帧重画。
///
/// 但有些真变化留下的脏区也只有这一格，甚至根本不标：写字和组合字符（`Term::input` 只靠
/// 光标移动带出脏区）、光标显隐和形状、光标移动（旧格可能不在脏区里）。这些只会落在光标
/// 和它所在的那一行，所以另记上一批结束时的这两样，变了就算有变化。
#[derive(Default)]
struct DamageFilter {
    /// 光标的位置和画出来的形状（藏着是 `Hidden`）。
    last_cursor: Option<(Point, CursorShape)>,
    last_row: Vec<GridCell>,
}

impl DamageFilter {
    fn take<T: EventListener>(&mut self, term: &mut Term<T>) -> bool {
        let point = term.grid().cursor.point;
        // 不问 renderable_content()：光标停在第 0 列的宽字符后半格时，它算列号会溢出。
        let shape = if term.mode().contains(TermMode::SHOW_CURSOR) {
            term.cursor_style().shape
        } else {
            CursorShape::Hidden
        };
        let cursor = (point, shape);
        let mut cursor_changed = self.last_cursor.replace(cursor) != Some(cursor);
        let row = &term.grid()[point.line][..];
        if self.last_row != row {
            self.last_row.clear();
            self.last_row.extend_from_slice(row);
            cursor_changed = true;
        }
        // 脏区用的是画面上的行：往上滚了几行，光标就低几行，可能已经不在画面里。
        let viewport_line = point.line.0 as usize + term.grid().display_offset();
        let cursor_in_view = viewport_line < term.screen_lines();
        let idle_cursor = (viewport_line, point.column.0, point.column.0);
        let damaged = match term.damage() {
            TermDamage::Full => true,
            TermDamage::Partial(mut lines) => {
                (cursor_in_view && cursor_changed)
                    || lines.any(|l| (l.line, l.left, l.right) != idle_cursor)
            }
        };
        term.reset_damage();
        damaged
    }
}

/// 一个内嵌终端：alacritty 的 Term（后台线程写、UI 线程读）+ 守护连接写队列。
pub struct Terminal {
    term: Arc<Mutex<Term<EventProxy>>>,
    /// 单一后台写端。UI 只向有界队列投递帧，绝不直接等 socket 变为可写。
    writer: TerminalWriter,
    size: TermSize,
    /// 与 EventProxy 共享的行列/单元格像素（resize 与 TextAreaSizeRequest 共用）。
    metrics: Arc<Mutex<TermMetrics>>,
    /// Geometry updates injected by smeltd into the output stream. The read
    /// thread publishes them here; the UI thread applies them to the local VT
    /// without echoing a resize frame back to the daemon.
    daemon_geometry: Arc<Mutex<DaemonGeometrySignal>>,
    daemon_geometry_generation: u64,
    remote_geometry_locked: bool,
    /// 读线程算好的「网格变过」，[`Self::take_damage`] 取走并清掉。
    damaged: Arc<AtomicBool>,
    /// 当前搜索查询串；变了就重建 `search_matches`。
    search_query: Mutex<String>,
    /// 全部命中（缓冲绝对坐标 start..=end），按阅读顺序。
    search_matches: Mutex<Vec<SearchMatch>>,
    /// 当前命中在 `search_matches` 里的下标。
    search_index: Mutex<usize>,
    /// 后台搜索任务结果回传通道（UI 侧 `poll_search_results` 消费）。
    /// 元组：(代数, 查询串, 收集时的 scrollback 顶部行号, 命中)。
    /// 代数/查询串与当前不符的结果直接丢弃。
    search_result_tx: smol::channel::Sender<SearchResult>,
    search_result_rx: smol::channel::Receiver<SearchResult>,
    /// 搜索代数：每次发起重建 +1，回传结果带代数，过期结果丢弃。
    search_generation: Mutex<u64>,
    /// 缓存命中收集时的 scrollback 顶部行号（grid 坐标）。新输出推入时 grid 坐标系
    /// 整体平移（活动区顶部行进 scrollback，所有绝对坐标 -1），`viewport_search_hits`
    /// 用当前 topmost_line 与它的差值平移缓存坐标，避免每帧全量重扫。
    search_matches_top: Mutex<i32>,
    /// 上次发起重建的时间（内容变化触发的重扫节流，见 `set_search_query`）。
    last_search_rescan: Mutex<Instant>,
    /// 查询变了时记录待步进方向（后台结果落地后执行），None = 无待步进。
    pending_step: Mutex<Option<bool>>,
    /// 连接是否已断（读线程 EOF/IO 错误后置位）。守护 exec 交接、被 SIGKILL、
    /// 或 shell 退出都会走到这里——UI 侧据此决定是否自动重连（重连前还会再查
    /// 一次守护里会话还在不在，区分「守护换血」和「shell 真的退了」）。
    dead: Arc<AtomicBool>,
    /// 重绘唤醒（Zed 式事件驱动）：读线程每喂完一批字节就 `send()`，UI 侧一个
    /// `cx.spawn` 任务 `recv().await` 后 `cx.notify()`。这样「喂内容」与「触发
    /// 重绘」是同一个动作，不再依赖 30ms 轮询去 `take_damage()` 事后发现——reattach
    /// 后 agent 空闲、只有唯一一次输出时，轮询的时序/过滤一旦漏掉就永久停帧，正是
    /// 那个「底部画不出来、一敲键盘/框选才好」的 bug。突发合并成一次：空闲无输出＝
    /// 无唤醒（保住 P0 那条空闲不重绘的优化），有输出才唤醒。只有一个任务等它，等的
    /// 那个用 [`Self::take_redraw_channel`] 拿走。
    redraw_rx: Option<RedrawReceiver>,
    /// smeltd 转发来的 kitty 图形（读线程写、渲染读）。见 terminal_images。
    images: Arc<Mutex<crate::terminal_images::TerminalImages>>,
}

impl Drop for Terminal {
    fn drop(&mut self) {
        // 写线程和读线程各自持有 socket clone；仅 drop 队列不能让阻塞读立刻退出。
        // shutdown 会同时唤醒两边并让守护摘掉 attachment，但不杀远端 PTY 会话。
        self.writer.close();
    }
}

/// 守护回 daemon_stopping 之后等旧进程走掉的上限。停机回执前要收割子进程、checkpoint
/// 状态库，smelt-client 等停机回执给的是 20s，回执后旧进程立刻 exec 或退出；超过这么久
/// 还没断，按守护卡住处理。
const DAEMON_STOPPING_WAIT_TIMEOUT: Duration = Duration::from_secs(20);
/// 握手回执的读超时。正常守护毫秒级就回；僵死/半退出的守护可能接受连接却永不回话，
/// 而握手在 GUI 主线程同步跑——没有这个超时就是无限 beachball（真实发生过：启动
/// 恢复会话时主线程卡死，强杀重开又 abort）。取值对齐 probe_daemon 的 5s。
const HANDSHAKE_READ_TIMEOUT: Duration = Duration::from_secs(5);
/// 后台终端 writer 的单帧写超时。UI 从不直接执行这次 `write_all`；守护停止消费时，
/// 最多让 writer 线程等约一秒，随后断开 attachment 并由 UI 的重连路径恢复。
const WRITE_TIMEOUT: Duration = Duration::from_millis(500);

/// 一次握手的结果。真出错走 `Err`；这里的另外两种都是「对面的旧守护要走了」。
enum HandshakeReply {
    Opened(HandshakeResult),
    /// 守护在停机，回了 daemon_stopping。连接还开着，读到 EOF 就是旧守护已经走了。
    DaemonStopping(BufReader<RuntimeStream>),
    /// 一个字节都没回连接就断了：接了这条连接的进程已经不在了。老守护停机 exec 或退出时
    /// 就是这样无声断开的，守护崩了也是。
    Closed,
}

/// 握手回执的头一行分到哪一类。
#[derive(Debug)]
enum HandshakeLine {
    Opened(serde_json::Value),
    DaemonStopping,
    Closed,
}

/// `line` 是 `read_line` 读到的头一行，连接在回执前断开时为空串。
fn classify_handshake_line(line: &str) -> anyhow::Result<HandshakeLine> {
    if line.is_empty() {
        return Ok(HandshakeLine::Closed);
    }
    let v: serde_json::Value = serde_json::from_str(line.trim())?;
    if v["ok"].as_bool() == Some(false) {
        let code = v
            .get("code")
            .and_then(|code| serde_json::from_value::<TerminalOpenErrorCode>(code.clone()).ok());
        if code == Some(TerminalOpenErrorCode::DaemonStopping) {
            return Ok(HandshakeLine::DaemonStopping);
        }
        match v["err"].as_str() {
            Some(error) => anyhow::bail!("{error}"),
            None => anyhow::bail!("Couldn't reattach the terminal"),
        }
    }
    Ok(HandshakeLine::Opened(v))
}

/// 守护回了 daemon_stopping 之后，等同一条连接断开：那就是旧守护已经 exec 或退出。
/// 回执后面还跟着给直接画字节流的客户端看的红字，读掉丢弃。
fn wait_daemon_gone(mut reader: BufReader<RuntimeStream>) -> anyhow::Result<()> {
    use std::io::ErrorKind;
    // 设不上就沿用握手时的读超时，上限还在。macOS 上对端已经关掉时 setsockopt 会报
    // EINVAL，那时下面一读就是 EOF。
    let _ = reader
        .get_ref()
        .set_read_timeout(Some(DAEMON_STOPPING_WAIT_TIMEOUT));
    match std::io::copy(&mut reader, &mut std::io::sink()) {
        // 读超时：Unix 报 WouldBlock，Windows 报 TimedOut。
        Err(error) if matches!(error.kind(), ErrorKind::WouldBlock | ErrorKind::TimedOut) => {
            anyhow::bail!(
                "The daemon is shutting down and didn't exit within {}s",
                DAEMON_STOPPING_WAIT_TIMEOUT.as_secs()
            )
        }
        // 读到 EOF，或连接被重置：对面都已经走了。
        _ => Ok(()),
    }
}

pub fn open_request(
    rows: usize,
    cols: usize,
    cwd: Option<&str>,
    id: &str,
    launch: Option<&str>,
    create_if_missing: bool,
) -> serde_json::Value {
    serde_json::json!({
        "op": DaemonOperation::Open,
        "id": id,
        "cwd": cwd,
        "cols": cols,
        "rows": rows,
        "initial_launch": launch,
        "create_if_missing": create_if_missing,
        // 桌面能画 kitty 图形：smeltd 据此转发图片，否则给去掉图片的版本。
        "graphics": "kitty",
    })
}

/// reattach 快照整段灌进客户端 Term 之后：贴底，避免停在 history 中间。
///
/// 只动视口，**不改任何解析状态**：keyframe 是守护权威 Term 的完整状态（模式、当前
/// SGR、光标），实时字节是对它的增量；本地再补 `\x1b[0m` 或伪造模式位都会让副本
/// 偏离真相（以前清 SGR，紧随其后的彩色输出就按默认色画）。
fn finalize_reattach_term(term: &mut Term<EventProxy>) {
    term.scroll_display(Scroll::Bottom);
}

impl Terminal {
    /// 打开（或重连）守护里 id 对应的会话：shell 环境由 smeltd 负责（-l / TERM /
    /// 自报 Ghostty / LANG 兜底，见 smeltd）。id 已存在 → attach，守护先重放输出
    /// 缓冲恢复画面，再实时转发。`launch`：新建会话时要先跑的命令（编进 shell 启动
    /// 命令行，见 `smeltd::terminal_registry`），只在新建时生效，reattach 会被忽略。
    ///
    /// `connector` 是那台机器的长连接连接器（[`smelt_plugin_api::Host::connector`]）。阻塞，
    /// 只在后台线程调。
    pub fn spawn(
        connector: &dyn Connector,
        rows: usize,
        cols: usize,
        cwd: Option<&str>,
        id: &str,
        launch: Option<&str>,
    ) -> anyhow::Result<Self> {
        Self::spawn_inner(connector, rows, cols, cwd, id, launch, true)
    }

    /// 只重新附着守护中仍存在的 PTY。用于实时流异常断开后的自动恢复；会话已经
    /// 正常退出时返回错误，绝不创建一个同 id 的新 shell 冒充原会话。
    pub fn reattach(
        connector: &dyn Connector,
        rows: usize,
        cols: usize,
        cwd: Option<&str>,
        id: &str,
    ) -> anyhow::Result<Self> {
        Self::spawn_inner(connector, rows, cols, cwd, id, None, false)
    }

    fn spawn_inner(
        connector: &dyn Connector,
        rows: usize,
        cols: usize,
        cwd: Option<&str>,
        id: &str,
        launch: Option<&str>,
        create_if_missing: bool,
    ) -> anyhow::Result<Self> {
        let started = Instant::now();
        // 1) 连守护（不在则自动拉起）并声明要打开的会话。
        //
        // 守护停机（升级换映像，或退出）期间来的请求，新守护立刻回 daemon_stopping，并把
        // 连接留到旧进程 exec 或退出才断；老守护不回这个码，请求卡到旧进程走掉时连接被
        // 无声关掉。两种都等到「旧守护已经走了」这个事件（同一条连接读到 EOF）再连一次：
        // 本机的连接器连不上会拉起守护、等它的就绪管道；远程重新拨号。只再连
        // 这一次，第二次不管什么失败都交给调用方。其它失败（守护明确回错、读超时、
        // connect 失败即自动拉起守护都没就绪）立即返回，不重试。
        let handshake = |writer: RuntimeStream| {
            Self::handshake_on(writer, rows, cols, cwd, id, launch, create_if_missing)
        };
        let (buffered, size, replay_len, geometry_token, daemon_answers) =
            match handshake(connector.connect()?)? {
                HandshakeReply::Opened(opened) => opened,
                stopping_or_closed => {
                    if let HandshakeReply::DaemonStopping(reader) = stopping_or_closed {
                        wait_daemon_gone(reader)?;
                    }
                    match handshake(connector.connect()?)? {
                        HandshakeReply::Opened(opened) => opened,
                        HandshakeReply::DaemonStopping(_) => {
                            anyhow::bail!(
                                "The daemon is shutting down and its replacement hasn't started yet"
                            )
                        }
                        HandshakeReply::Closed => {
                            anyhow::bail!("The daemon disconnected without answering the handshake")
                        }
                    }
                }
            };
        // 带启动命令的新会话（如 Claude 终端）记一行多久出字，对照守护的「网格第一次有字」：
        // 守护早有字而这里晚，就是慢在连接或显示。恢复、重连不带命令，不记。
        let mut first_text_timer = launch.map(|_| (id.to_string(), started.elapsed()));
        let writer = TerminalWriter::start(buffered.get_ref().try_clone()?)?;

        // 2) alacritty 终端状态机。EventProxy 把 PTY 自动应答写回共享写端。
        //    OSC 0/2 不保存。
        let metrics = Arc::new(Mutex::new(TermMetrics {
            rows: size.rows as u16,
            cols: size.cols as u16,
            cell_w: 0,
            cell_h: 0,
        }));
        let daemon_geometry = Arc::new(Mutex::new(DaemonGeometrySignal::default()));
        let term = Term::new(
            term_config(),
            &size,
            EventProxy {
                writer: writer.clone(),
                metrics: metrics.clone(),
                daemon_answers,
            },
        );
        let term = Arc::new(Mutex::new(term));
        let images = Arc::new(Mutex::new(crate::terminal_images::TerminalImages::default()));

        // 3) 后台读线程：守护转发的 PTY 字节 → vte 解析更新 Term 网格 + 扫几何标记。
        //    EOF = shell 退出或守护离线（网格冻结，重开会话即恢复）。
        //    复用尺寸行的 BufReader：重放字节可能已在其内部缓冲里。
        // 重绘唤醒：读线程 → UI。见 Terminal::redraw_rx 字段注释。
        let (redraw_tx, redraw_rx) = redraw::channel();
        let damaged = Arc::new(AtomicBool::new(false));
        let dead: Arc<AtomicBool> = Arc::new(AtomicBool::new(false));

        let mut reader = buffered;
        let term_reader = Arc::clone(&term);
        let metrics_reader = Arc::clone(&metrics);
        let daemon_geometry_reader = Arc::clone(&daemon_geometry);
        let dead_reader = Arc::clone(&dead);
        let ack_writer = writer.clone();
        let images_reader = Arc::clone(&images);
        let damaged_reader = Arc::clone(&damaged);
        thread::spawn(move || {
            // Processor<T = StdSyncHandler>：默认类型参数不参与 ::new() 推断，需显式标注。
            let mut parser: Processor = Processor::new();
            // smeltd 的 kitty 图形转发命令（APC，vte 本来就忽略）。只用来挑命令，字节照常交给
            // vte；命令可能被 read 切断，状态跨 read 保持。
            let mut graphics_scan = GraphicsSplitter::default();
            let mut geometry_osc = geometry_token
                .map(smelt_plugin_api::model::osc::TerminalGeometryOscScan::new)
                .unwrap_or_default();
            let mut buf = [0u8; 4096];
            let mut bytes_seen: usize = 0;
            let mut damage = DamageFilter::default();
            // reattach 快照是否已整段喂完；越过边界时贴底一次。
            let mut replay_finalized = replay_len == 0;
            loop {
                match reader.read(&mut buf) {
                    Ok(0) => break, // EOF：shell 退出
                    Ok(n) => {
                        // 图片先在锁外解码好，再进 store：这一批的网格画出来时图已经在了。
                        let mut relays = Vec::new();
                        graphics_scan.feed(&buf[..n], |piece| {
                            if let Piece::Command(body) = piece
                                && let Some(relay) = Relay::parse(body)
                            {
                                relays.push(crate::terminal_images::PreparedRelay::prepare(relay));
                            }
                        });
                        if !relays.is_empty()
                            && let Ok(mut images) = images_reader.lock()
                        {
                            for relay in relays {
                                images.apply(relay);
                            }
                        }
                        let mut geometry_updates = Vec::new();
                        for (i, &b) in buf[..n].iter().enumerate() {
                            if let Some(geometry) = geometry_osc.feed(b)
                                && let Ok(mut signal) = daemon_geometry_reader.lock()
                            {
                                signal.generation = signal.generation.wrapping_add(1);
                                signal.geometry = Some(geometry);
                                geometry_updates.push((i + 1, geometry));
                            }
                        }
                        bytes_seen += n;
                        let mut first_text_at = None;
                        // 锁中毒时保守起见当作有变化，避免画面从此卡死不再刷新。
                        let mut changed = true;
                        if let Ok(mut term) = term_reader.lock() {
                            // A geometry marker is serialized before PTY
                            // output at the new size. Split this read at each
                            // marker so cursor-addressed bytes after it are
                            // never parsed against the previous grid.
                            let mut start = 0;
                            for (end, geometry) in geometry_updates {
                                parser.advance(&mut *term, &buf[start..end]);
                                if let Ok(mut metrics) = metrics_reader.lock() {
                                    metrics.rows = geometry.rows;
                                    metrics.cols = geometry.cols;
                                    if geometry.cell_width > 0 {
                                        metrics.cell_w = geometry.cell_width;
                                    }
                                    if geometry.cell_height > 0 {
                                        metrics.cell_h = geometry.cell_height;
                                    }
                                }
                                term.resize(TermSize {
                                    rows: usize::from(geometry.rows),
                                    cols: usize::from(geometry.cols),
                                });
                                start = end;
                            }
                            parser.advance(&mut *term, &buf[start..n]);
                            // 快照刚灌完：贴底。不再为「jolt 半屏」再贴一次。
                            if !replay_finalized && bytes_seen >= replay_len {
                                replay_finalized = true;
                                finalize_reattach_term(&mut term);
                            }
                            changed = damage.take(&mut term);
                            if first_text_timer.is_some()
                                && term
                                    .renderable_content()
                                    .display_iter
                                    .any(|indexed| !matches!(indexed.cell.c, ' ' | '\0'))
                            {
                                first_text_at = first_text_timer.take();
                            }
                        }
                        // 放开网格锁再写日志。
                        if let Some((id, handshake)) = first_text_at {
                            eprintln!(
                                "[terminal] 会话 {id} 距发起 {}ms 网格第一次有字（握手 {}ms，重放 {replay_len} 字节）",
                                started.elapsed().as_millis(),
                                handshake.as_millis()
                            );
                        }
                        // 喂完这批立刻请求一次重绘（Zed 式：内容生产者驱动重绘）。
                        // 已有待处理唤醒就合并进那一次。
                        // 关键性质：最后一批喂完后必有一次待处理唤醒 → UI 必定再画一帧，
                        // 与 reattach 快照喂完这个场景精确对应。
                        if changed {
                            damaged_reader.store(true, Ordering::Release);
                        }
                        redraw_tx.send();
                        // 解析完才确认：守护按它判断我们跟不跟得上。每批都确认，最后一批
                        // 一定会被确认到，合并才结束得了；多次确认在写端合并成一帧。
                        ack_writer.acknowledge(bytes_seen as u64);
                    }
                    Err(_) => break,
                }
            }
            // 读线程退出（EOF/守护离线）：标记连接已断，并主动关掉发送端，让 UI 侧
            // 的 recv 任务收到 None 而退出——UI 侧据此触发自动重连（见 terminal_view.rs
            // 的 schedule_auto_reconnect）。adopt_terminal 换上新连接后 dead 归零，
            // 旧通道的关闭不会再误触发重连。
            dead_reader.store(true, Ordering::Relaxed);
            drop(redraw_tx);
        });

        let (search_result_tx, search_result_rx) = smol::channel::unbounded();

        Ok(Self {
            term,
            writer,
            size,
            metrics,
            daemon_geometry,
            daemon_geometry_generation: 0,
            remote_geometry_locked: false,
            damaged,
            search_query: Mutex::new(String::new()),
            search_matches: Mutex::new(Vec::new()),
            search_index: Mutex::new(0),
            search_result_tx,
            search_result_rx,
            search_generation: Mutex::new(0),
            search_matches_top: Mutex::new(0),
            last_search_rescan: Mutex::new(Instant::now()),
            pending_step: Mutex::new(None),
            dead,
            redraw_rx: Some(redraw_rx),
            images,
        })
    }

    /// 换下来、等前台 `drop_image` 的图片。
    pub fn take_released_images(&self) -> Vec<Arc<RenderImage>> {
        self.images
            .lock()
            .map(|mut images| images.take_released())
            .unwrap_or_default()
    }

    /// 连接要换掉了：所有图片交给前台释放。
    pub fn release_all_images(&self) -> Vec<Arc<RenderImage>> {
        self.images
            .lock()
            .map(|mut images| {
                images.release_all();
                images.take_released()
            })
            .unwrap_or_default()
    }

    /// 重绘唤醒的接收端，只交一次，给 UI 侧的 `cx.spawn` 任务 await。见 `redraw_rx` 字段。
    pub(crate) fn take_redraw_channel(&mut self) -> Option<RedrawReceiver> {
        self.redraw_rx.take()
    }

    /// 连接是否已断（读线程退出后为 true）。UI 侧拿它判断要不要自动重连；
    /// `adopt_terminal` 换上重连好的新 Terminal 后自然归 false。
    pub fn is_dead(&self) -> bool {
        self.dead.load(Ordering::Relaxed)
    }

    /// 一次性握手：在已连上的 stream 上声明会话 + 读首行尺寸 + 重放字节数，不重试
    /// （连接与重试策略都在 `spawn` 里）。replay_len 是 reattach 时守护即将吐给我们
    /// 的历史字节数（新建会话是 0），供 spawn() 的读线程划一条"重放 / 实时"边界，
    /// 见那边的用法。拆成独立函数是为了测试能注入假守护。
    fn handshake_on(
        mut writer: RuntimeStream,
        rows: usize,
        cols: usize,
        cwd: Option<&str>,
        id: &str,
        launch: Option<&str>,
        create_if_missing: bool,
    ) -> anyhow::Result<HandshakeReply> {
        // 只在等回执这一段设读超时；同文件 probe/remote/subscribe 都设了，唯独
        // 这条最要命的主线程路径曾经漏掉。
        writer.set_read_timeout(Some(HANDSHAKE_READ_TIMEOUT))?;
        writeln!(
            writer,
            "{}",
            open_request(rows, cols, cwd, id, launch, create_if_missing)
        )?;
        let mut buffered = BufReader::new(writer);
        let mut line = String::new();
        buffered.read_line(&mut line)?;
        let v = match classify_handshake_line(&line)? {
            HandshakeLine::Opened(v) => v,
            HandshakeLine::DaemonStopping => return Ok(HandshakeReply::DaemonStopping(buffered)),
            HandshakeLine::Closed => return Ok(HandshakeReply::Closed),
        };
        let size = TermSize {
            rows: v["rows"].as_u64().unwrap_or(rows as u64) as usize,
            cols: v["cols"].as_u64().unwrap_or(cols as u64) as usize,
        };
        let replay_len = v["replay_len"].as_u64().unwrap_or(0) as usize;
        let geometry_token = v["geometry_token"].as_str().map(str::to_owned);
        let daemon_answers = DaemonAnswers::from_handshake(&v);
        // 握手完必须清掉超时：这条 stream 接下来交给读线程长期读 PTY 输出（见
        // spawn 里 `let mut reader = buffered`），空闲终端半天没输出是常态，读循环
        // 对任何 Err 一律 break 当 EOF——超时留着就等于给每个安静的终端定时断线。
        buffered.get_ref().set_read_timeout(None)?;
        Ok(HandshakeReply::Opened((
            buffered,
            size,
            replay_len,
            geometry_token,
            daemon_answers,
        )))
    }

    /// 自上次调用以来，读线程写进来的内容是否真的让网格变了（判定见 [`DamageFilter`]）。
    /// **不**涵盖用户自己的操作：滚动、拖选、Cmd 悬停链接高亮在 TerminalView 各自的
    /// 事件处理里已经各自调用 cx.notify()，不依赖这里。
    ///
    /// 在主线程上、每次唤醒都调，所以只取标记，不碰 `term` 锁：输出密时读线程几乎一直
    /// 攥着它解析。
    pub fn take_damage(&self) -> bool {
        self.damaged.swap(false, Ordering::AcqRel)
    }

    /// Apply the daemon's canonical grid without writing a resize frame back.
    /// A remote renderer holds the geometry lease while
    /// `remote_geometry_locked` is true; local viewport changes must wait.
    pub fn sync_daemon_geometry(&mut self) -> bool {
        let update = {
            let Ok(signal) = self.daemon_geometry.lock() else {
                return false;
            };
            if signal.generation == self.daemon_geometry_generation {
                return false;
            }
            signal
                .geometry
                .map(|geometry| (signal.generation, geometry))
        };
        let Some((generation, geometry)) = update else {
            return false;
        };
        self.daemon_geometry_generation = generation;
        self.remote_geometry_locked = geometry.remote_controlled;

        let rows = usize::from(geometry.rows);
        let cols = usize::from(geometry.cols);
        let grid_changed = self.size.rows != rows || self.size.cols != cols;
        self.size = TermSize { rows, cols };
        if let Ok(mut metrics) = self.metrics.lock() {
            metrics.rows = geometry.rows;
            metrics.cols = geometry.cols;
            if geometry.cell_width > 0 {
                metrics.cell_w = geometry.cell_width;
            }
            if geometry.cell_height > 0 {
                metrics.cell_h = geometry.cell_height;
            }
        }
        if grid_changed && let Ok(mut term) = self.term.lock() {
            term.resize(self.size);
        }
        true
    }

    pub fn remote_geometry_locked(&self) -> bool {
        self.remote_geometry_locked
    }

    /// 按新行列 + 单元格像素 resize：同步 alacritty 网格，并发帧让守护 ioctl
    /// TIOCSWINSZ（含 ws_xpixel/ws_ypixel）。`cell_w_px` / `cell_h_px` 为 0 时只更新
    /// 行列（兼容老路径）。无变化则跳过。
    ///
    /// reattach 后请再调一次 [`Self::force_resize`]：本函数 same_size 早退会挡掉同尺寸帧；
    /// 守护 jolt 用 cell=0，需要 GUI 首帧量到真实 cell 像素后再强制同步一次。
    pub fn resize(&mut self, rows: usize, cols: usize, cell_w_px: u16, cell_h_px: u16) {
        if rows == 0 || cols == 0 {
            return;
        }
        let same_grid = rows == self.size.rows && cols == self.size.cols;
        let same_cell = self
            .metrics
            .lock()
            .ok()
            .is_some_and(|m| m.cell_w == cell_w_px && m.cell_h == cell_h_px);
        if same_grid && same_cell {
            return;
        }
        self.apply_resize(rows, cols, cell_w_px, cell_h_px, same_grid);
    }

    /// 无条件向守护发 type-1 resize 帧（行列/cell 相同也发）。
    /// 首帧布局、reattach 后补真实 cell 像素时用——避免 `resize` 早退导致 PTY
    /// 一直停在守护默认/零像素尺寸，Claude/Grok TUI 排版错位。
    pub fn force_resize(&mut self, rows: usize, cols: usize, cell_w_px: u16, cell_h_px: u16) {
        if rows == 0 || cols == 0 {
            return;
        }
        let same_grid = rows == self.size.rows && cols == self.size.cols;
        self.apply_resize(rows, cols, cell_w_px, cell_h_px, same_grid);
    }

    fn apply_resize(
        &mut self,
        rows: usize,
        cols: usize,
        cell_w_px: u16,
        cell_h_px: u16,
        same_grid: bool,
    ) {
        self.size = TermSize { rows, cols };
        if let Ok(mut m) = self.metrics.lock() {
            m.rows = rows as u16;
            m.cols = cols as u16;
            if cell_w_px > 0 {
                m.cell_w = cell_w_px;
            }
            if cell_h_px > 0 {
                m.cell_h = cell_h_px;
            }
        }
        if !same_grid && let Ok(mut term) = self.term.lock() {
            term.resize(self.size);
        }
        // type 1 帧：cols + rows + cell_w + cell_h（各 u32 BE）。老 smeltd 只认 8 字节，
        // 新守护认 16 字节并把 cell 像素乘到 ws_xpixel/ws_ypixel。
        let (cw, ch) = self
            .metrics
            .lock()
            .ok()
            .map(|m| (m.cell_w, m.cell_h))
            .unwrap_or((cell_w_px, cell_h_px));
        let mut payload = [0u8; 16];
        payload[0..4].copy_from_slice(&(cols as u32).to_be_bytes());
        payload[4..8].copy_from_slice(&(rows as u32).to_be_bytes());
        payload[8..12].copy_from_slice(&(cw as u32).to_be_bytes());
        payload[12..16].copy_from_slice(&(ch as u32).to_be_bytes());
        let _ = self.writer.send_resize(&payload);
    }

    /// 向 shell 写入字节（键盘输入用）：帧转发给守护。
    ///
    /// `false` 表示这次输入没有完整入队；调用方可以据此向用户反馈，而不是把
    /// 队列背压/连接断开静默吞掉。
    pub fn send_input(&mut self, bytes: &[u8]) -> bool {
        self.writer.send_input(bytes)
    }

    /// 粘贴文本到 PTY。对端开了 bracketed paste（`CSI ?2004h`）时包
    /// `\x1b[200~…\x1b[201~`，并剥掉内容里的 ESC（防注入序列）；否则只把 `\r\n`/`\n`
    /// 规范成 `\r`——shell 行编辑器认的是 CR，原样喂 LF 会在 zsh/bash 里被当成提交
    /// 多次。跟 Zed `Terminal::paste` / iTerm 行为一致。
    pub fn paste(&mut self, text: &str) -> bool {
        if text.is_empty() {
            return true;
        }
        let bracketed = match self.term.lock() {
            Ok(term) => term.mode().contains(TermMode::BRACKETED_PASTE),
            Err(_) => false,
        };
        self.send_input(&encode_paste(text, bracketed))
    }

    /// 是否处于「应用光标键」模式（DECCKM）。像 Claude Code 里那种上下选列表的全屏
    /// TUI，进入时会开这个模式，把方向键约定成 SS3（`ESC O A/B/C/D`）而非默认的
    /// CSI（`ESC [ A/B/C/D`）——发错一种应用收不到方向键，见 keystroke_to_bytes。
    pub fn app_cursor_mode(&self) -> bool {
        match self.term.lock() {
            Ok(term) => term.mode().contains(TermMode::APP_CURSOR),
            Err(_) => false,
        }
    }

    /// 对端有没有开 kitty keyboard protocol 的「消歧」层（进入时发 `CSI > 1 u`）。
    /// 传统终端编码里 Shift+Enter 跟裸 Enter 撞车（都是 `\r`），修饰键信息丢了；开了这个
    /// 模式后带修饰键的按键改用 CSI u 编码上报，两者才能分开。Claude Code 从 v2.1 起
    /// 启动时会主动开——不开的程序（bash/zsh）就得继续收遗留编码，见 keystroke_to_bytes。
    pub fn kitty_keyboard_mode(&self) -> bool {
        match self.term.lock() {
            Ok(term) => term.mode().contains(TermMode::DISAMBIGUATE_ESC_CODES),
            Err(_) => false,
        }
    }

    /// 焦点变化上报（DEC 1004，`CSI ?1004h` 打开）：应用开了这个模式时，终端在获得 / 失去
    /// 焦点时要发 `ESC[I` / `ESC[O`。vim、部分 TUI 靠它决定要不要暂停动画、要不要重绘成
    /// 「未聚焦」的样子。没开这个模式的应用绝不能收到这两个序列——否则会被当成普通输入。
    pub fn report_focus(&mut self, focused: bool) {
        let enabled = match self.term.lock() {
            Ok(term) => term.mode().contains(TermMode::FOCUS_IN_OUT),
            Err(_) => false,
        };
        if enabled {
            self.send_input(if focused { b"\x1b[I" } else { b"\x1b[O" });
        }
    }

    /// 快照当前可视网格 + 光标。用 renderable_content：尊重滚动偏移、带光标，
    /// 并处理反色（INVERSE）/粗体/下划线属性。
    pub fn snapshot(&self) -> Frame {
        let term = match self.term.lock() {
            Ok(t) => t,
            Err(_) => {
                return Frame {
                    rows: Vec::new(),
                    cursor: None,
                    cursor_pos: None,
                    wrapped: Vec::new(),
                    images: Vec::new(),
                };
            }
        };
        let content = term.renderable_content();
        let cursor_pt = content.cursor.point;
        let display_offset = content.display_offset;
        let overrides = content.colors;
        // 选区范围由 alacritty 维护（滚动跟随、新输出漂移、宽字符边界都是它处理），
        // 这里只做逐 cell 的 contains 判定——indexed.point 与 SelectionRange 坐标同源，直接比。
        let sel_range = content.selection;

        let cols = self.size.cols;
        let pal = SnapshotPalette::current();
        let mut rows: Vec<Vec<Cell>> = Vec::with_capacity(self.size.rows);
        let mut wrapped: Vec<bool> = Vec::with_capacity(self.size.rows);
        let mut row: Vec<Cell> = Vec::with_capacity(cols);
        let mut count = 0usize;
        // 当前行最后一格是不是 WRAPLINE——每格都刷新，行满时刚好是最后一格的值。
        let mut row_wraps;
        // kitty 图形：可视区里挂锚点的格子 (行, 列, 锚点号) 和占位符格子。锁在网格锁之后拿，
        // 读线程不会同时拿两把。
        let images = self.images.lock().ok();
        let graphics_live = images
            .as_ref()
            .is_some_and(|images| images.has_placements());
        let mut anchors_seen: Vec<(i32, i32, u64)> = Vec::new();
        let mut placeholders: Vec<(usize, usize, PlaceholderCell)> = Vec::new();
        let mut left_placeholder: Option<PlaceholderCell> = None;
        for indexed in content.display_iter {
            let cell = indexed.cell;
            let (row_index, column_index) = (rows.len(), row.len());
            let zerowidth = cell.zerowidth().filter(|z| !z.is_empty());
            let is_placeholder = cell.c == PLACEHOLDER;
            if is_placeholder {
                // 占位符按 kitty 的规则补全编号：省略的沿用同一行左边那格。
                let left = left_placeholder.filter(|_| column_index > 0);
                let resolved = resolve_placeholder(
                    graphics_id(cell.fg),
                    cell.underline_color().map_or(0, graphics_id),
                    placeholder_marks(zerowidth.unwrap_or_default()),
                    left.as_ref(),
                );
                left_placeholder = Some(resolved);
                placeholders.push((row_index, column_index, resolved));
            } else {
                left_placeholder = None;
                if graphics_live && let Some(zw) = zerowidth {
                    for anchor in anchors_in(zw) {
                        anchors_seen.push((row_index as i32, column_index as i32, anchor));
                    }
                }
            }
            let selected = sel_range
                .as_ref()
                .is_some_and(|r| r.contains(indexed.point));
            let flags = cell.flags;
            row_wraps = flags.contains(Flags::WRAPLINE);
            let inverse = flags.contains(Flags::INVERSE);
            // 反色（SGR 7）后真正当底色用的是**前景那个颜色**，默认底色的判定也得跟着换。
            // 程序用 OSC 11 改过底色时，默认底色的格子也要画成它改的颜色，不再留空。
            let fg_color = if inverse { cell.bg } else { cell.fg };
            let bg_color = if inverse { cell.fg } else { cell.bg };
            let bg_default = matches!(bg_color, Color::Named(NamedColor::Background))
                && overrides[NamedColor::Background].is_none();
            let fg = pal.resolve(fg_color, !inverse, overrides);
            let bg = if bg_default {
                pal.default_bg
            } else {
                pal.resolve(bg_color, inverse, overrides)
            };
            // 宽字符占两格，第二格是 WIDE_CHAR_SPACER 占位：一律记成 '\0'。
            // 渲染侧（render_row）据此跳过该格但让列号照常前进，于是宽字符后面的内容
            // 列号不再连续 → 自动断成新的一批、按 grid 列重新定位。字形本身宽窄不影响
            // 后续字符的位置，所以这里不必再区分「字形正好两格的 CJK」和「宽度不足的
            // emoji」——那个区分只在「靠字形宽度自然占位」的旧渲染下才有意义。
            let ch = if flags.contains(Flags::WIDE_CHAR_SPACER) {
                '\0'
            } else if is_placeholder {
                // 占位符格子画图不画字，图片缺了就是空白。
                ' '
            } else {
                cell.c
            };
            row.push(Cell {
                ch,
                fg,
                bg,
                bold: flags.contains(Flags::BOLD),
                italic: flags.contains(Flags::ITALIC),
                dim: flags.contains(Flags::DIM),
                // 下划线有 5 种（普通/双线/波浪/点/虚线），`ALL_UNDERLINES` 是它们的聚合位；
                // 只认 UNDERLINE 那一位的话，编译器诊断的波浪线之类会整个不显示。
                underline: flags.intersects(Flags::ALL_UNDERLINES),
                undercurl: flags.contains(Flags::UNDERCURL),
                strikeout: flags.contains(Flags::STRIKEOUT),
                // 锚点标记和占位符的行列编号不交给排版器。
                zw: zerowidth
                    .filter(|_| !is_placeholder)
                    .map(without_anchors)
                    .filter(|z| !z.is_empty())
                    .map(|z| z.into_owned().into_boxed_slice()),
                link: cell.hyperlink().map(|h| Arc::from(h.uri())),
                bg_default,
                selected,
            });
            count += 1;
            if count.is_multiple_of(cols) {
                let next_cap = if rows.len() + 1 < self.size.rows {
                    cols
                } else {
                    0
                };
                rows.push(std::mem::replace(&mut row, Vec::with_capacity(next_cap)));
                wrapped.push(row_wraps);
            }
        }
        if !row.is_empty() {
            rows.push(row);
            wrapped.push(false);
        }
        trim_autolinks(&mut rows);

        // 光标位置：alacritty 的 cursor.point 是**活动区**坐标（不含滚动偏移），加上
        // display_offset 才是屏幕上的行——上滚 N 行看历史时，内容整体下移 N 行，光标也
        // 跟着往下走（iTerm2 行为）。只有滚到光标离开可视区才没有位置。
        // 之前是「一上滚就直接 None」：滚一行光标就消失，IME 候选窗也跟着跳回左上角。
        let cursor_pos = {
            let r = cursor_pt.line.0 + display_offset as i32;
            if r >= 0 && (r as usize) < rows.len() {
                Some((r as usize, cursor_pt.column.0))
            } else {
                None
            }
        };
        // 可见光标：应用没用 CSI ?25l 隐藏时才交给渲染层画（见 Frame 字段注释）。
        // 形状随 DECSCUSR 走（zsh vi-mode 会在插入/普通态之间切竖线和方块）。
        let cursor = match content.cursor.shape {
            CursorShape::Hidden => None,
            shape => cursor_pos.map(|(r, c)| {
                let kind = match shape {
                    CursorShape::Underline => CursorKind::Underline,
                    CursorShape::Beam => CursorKind::Bar,
                    CursorShape::HollowBlock => CursorKind::Hollow,
                    _ => CursorKind::Block,
                };
                (r, c, kind)
            }),
        };

        let images = match images.as_ref().filter(|images| images.has_placements()) {
            Some(images) => image_paints(
                images,
                &*term,
                display_offset,
                cols,
                anchors_seen,
                &placeholders,
            ),
            None => Vec::new(),
        };

        Frame {
            rows,
            cursor,
            cursor_pos,
            wrapped,
            images,
        }
    }

    /// 上下滚动历史缓冲：正数向上翻看历史，负数向下。（Shift+PageUp 用，强制本地历史。）
    pub fn scroll(&mut self, lines: i32) {
        if let Ok(mut term) = self.term.lock() {
            term.scroll_display(Scroll::Delta(lines));
        }
    }

    /// 滚回底部：真实终端的通行做法——手滑滚了一下历史后忘了滚回去，键盘一敲就该
    /// 跟手回到最新输出，不然新内容（比如 Claude Code 退出时打的那行提示）默默追加
    /// 到当前视野之外，用户会误以为「没打印」。
    pub fn scroll_to_bottom(&mut self) {
        if let Ok(mut term) = self.term.lock() {
            term.scroll_display(Scroll::Bottom);
        }
    }

    /// 滚轮：按终端当前模式分流，`lines` 正数向上、负数向下，`(row,col)` 为 0 基单元格。
    ///
    /// - **备用屏**（Claude/Grok）→ 始终 SGR 滚轮给进程（本地 mouse 位 reattach 会丢）。
    /// - 主屏 + 应用开了鼠标 → SGR/X10。
    /// - **主屏无鼠标** → 本地 history。注意默认 `ALTERNATE_SCROLL` 绝不能在主屏发方向键。
    pub fn scroll_wheel(&mut self, lines: i32, row: usize, col: usize) {
        let mode = match self.term.lock() {
            Ok(term) => *term.mode(),
            Err(_) => return,
        };
        match scroll_wheel_plan(mode, lines, row, col) {
            ScrollWheelPlan::Send(bytes) => {
                let _ = self.send_input(&bytes);
            }
            ScrollWheelPlan::LocalHistory(delta) => {
                let Ok(mut term) = self.term.lock() else {
                    return;
                };
                term.scroll_display(Scroll::Delta(delta));
            }
        }
    }

    /// 应用是否开了任意鼠标上报（click / drag / motion 之一）。UI 用来在
    /// 「本地框选」和「转发给 TUI」之间分流；按住 Shift 时调用方应强制走本地选区
    /// （xterm 约定：Shift 旁路应用鼠标）。
    pub fn mouse_mode(&self) -> bool {
        match self.term.lock() {
            Ok(term) => term.mode().intersects(TermMode::MOUSE_MODE),
            Err(_) => false,
        }
    }

    /// 鼠标按下/松开上报。`button`：0=左、1=中、2=右（xterm 约定）。
    /// 应用开了 `MOUSE_MODE` 时才编码转发，否则返回 false。
    pub fn mouse_button(&mut self, button: u8, pressed: bool, row: usize, col: usize) -> bool {
        let mode = match self.term.lock() {
            Ok(term) => *term.mode(),
            Err(_) => return false,
        };
        if !mode.intersects(TermMode::MOUSE_MODE) {
            return false;
        }
        // SGR：button + pressed 决定 M/m；X10：松开固定 button 3。
        let code = if !pressed && !mode.contains(TermMode::SGR_MOUSE) {
            3
        } else {
            button.min(2)
        };
        self.send_input(&encode_mouse(mode, code, pressed, row, col));
        true
    }

    /// 按住某键拖动上报（button = 32+btn）。仅在 `MOUSE_DRAG` 或 `MOUSE_MOTION` 时转发。
    pub fn mouse_drag(&mut self, button: u8, row: usize, col: usize) -> bool {
        let mode = match self.term.lock() {
            Ok(term) => *term.mode(),
            Err(_) => return false,
        };
        if !mode.intersects(TermMode::MOUSE_DRAG | TermMode::MOUSE_MOTION) {
            return false;
        }
        // 32 = motion 标志；+0/1/2 = 左/中/右。
        self.send_input(&encode_mouse(mode, 32 + button.min(2), true, row, col));
        true
    }

    /// 无按键悬停 motion（button = 35）。仅 `MOUSE_MOTION` 全开时 TUI 才关心。
    pub fn mouse_motion(&mut self, row: usize, col: usize) -> bool {
        let mode = match self.term.lock() {
            Ok(term) => *term.mode(),
            Err(_) => return false,
        };
        if !mode.contains(TermMode::MOUSE_MOTION) {
            return false;
        }
        self.send_input(&encode_mouse(mode, 35, true, row, col));
        true
    }

    /// 重建搜索命中列表（查询变了或内容大变时）。不滚动、不改当前序号（夹到合法范围）。
    ///
    /// 全量扫描在后台线程执行（`collect_search_matches` 遍历整个 scrollback，大缓冲下
    /// 同步跑会卡 UI）；结果经 channel 回传，UI 侧 `poll_search_results` 消费后更新。
    /// 返回的状态基于当前缓存——新结果落地前可能短暂显示旧值。
    pub fn set_search_query(&mut self, query: &str) -> SearchStatus {
        let q = query.trim().to_string();
        if q.is_empty() {
            self.clear_search();
            return SearchStatus::default();
        }
        // 查询没变且刚重扫过（内容变化触发的重扫）：节流跳过，避免搜索线程风暴。
        let query_changed = self.search_query.lock().ok().is_none_or(|g| *g != q);
        if !query_changed {
            let now = Instant::now();
            let last = self.last_search_rescan.lock().map(|g| *g).unwrap_or(now);
            if now.duration_since(last) < SEARCH_RESCAN_THROTTLE {
                return self.search_status();
            }
        }
        if let Ok(mut g) = self.search_query.lock() {
            *g = q.clone();
        }
        let generation = {
            let mut g = self
                .search_generation
                .lock()
                .unwrap_or_else(|p| p.into_inner());
            *g += 1;
            *g
        };
        if let Ok(mut g) = self.last_search_rescan.lock() {
            *g = Instant::now();
        }
        // 后台扫：锁 term 只发生在任务线程内，UI 线程不被阻塞。
        let term = Arc::clone(&self.term);
        let tx = self.search_result_tx.clone();
        thread::spawn(move || {
            let (top, matches) = match term.lock() {
                Ok(t) => (t.topmost_line().0, collect_search_matches(&t, &q)),
                Err(_) => (0, Vec::new()),
            };
            let _ = tx.try_send((generation, q, top, matches));
        });
        self.search_status()
    }

    /// 消费后台搜索任务的结果；返回是否有新结果落地（UI 据此决定是否重绘）。
    ///
    /// 过期结果（代数或查询串与当前不符）直接丢弃——用户快速改查询时，旧任务
    /// 晚到不能覆盖新查询的结果。查询变了时 `find_next` 记下的待步进方向也在这里执行。
    pub fn poll_search_results(&mut self) -> bool {
        let mut updated = false;
        while let Ok((generation, q, top, matches)) = self.search_result_rx.try_recv() {
            let current_gen = self.search_generation.lock().map(|g| *g).unwrap_or(0);
            let current_q = self
                .search_query
                .lock()
                .map(|g| g.clone())
                .unwrap_or_default();
            if generation != current_gen || q != current_q {
                continue;
            }
            let total = matches.len();
            if let Ok(mut g) = self.search_matches.lock() {
                *g = matches;
            }
            if let Ok(mut g) = self.search_matches_top.lock() {
                *g = top;
            }
            if let Ok(mut g) = self.search_index.lock() {
                if total == 0 {
                    *g = 0;
                } else {
                    *g = (*g).min(total - 1);
                }
            }
            updated = true;
        }
        // 查询变了时 find_next 记下的待步进方向：新结果落地后执行。
        if updated {
            let backward = self
                .pending_step
                .lock()
                .map(|mut g| g.take())
                .unwrap_or(None);
            if let Some(backward) = backward {
                let total = self.search_matches.lock().map(|m| m.len()).unwrap_or(0);
                if total > 0 {
                    if let Ok(mut g) = self.search_index.lock() {
                        *g = if backward { total - 1 } else { 0 };
                    }
                    self.scroll_to_active_match();
                }
            }
        }
        updated
    }

    /// 当前搜索查询串（搜索条打开且非空时返回）。
    pub fn current_search_query(&self) -> Option<String> {
        self.search_query
            .lock()
            .ok()
            .map(|g| g.clone())
            .filter(|q| !q.is_empty())
    }

    /// 跳到下一处 / 上一处命中并滚动到可视区。查询串变了会先异步重建列表，
    /// 步进在结果落地后执行（见 `poll_search_results` 的 pending_step）。
    pub fn find_next(&mut self, query: &str, backward: bool) -> SearchStatus {
        let q = query.trim().to_string();
        if q.is_empty() {
            self.clear_search();
            return SearchStatus::default();
        }
        let query_changed = self.search_query.lock().ok().is_none_or(|g| *g != q);
        if query_changed {
            // 新查询：异步重建，记下步进方向，结果回来后从首/末条起跳。
            let _ = self.set_search_query(&q);
            if let Ok(mut g) = self.pending_step.lock() {
                *g = Some(backward);
            }
            return self.search_status();
        }
        // 查询没变：基于当前缓存步进（内容变化的重扫由 refresh_search_highlights 负责）。
        let total = self.search_matches.lock().map(|m| m.len()).unwrap_or(0);
        if total == 0 {
            return SearchStatus::default();
        }
        if let Ok(mut g) = self.search_index.lock() {
            *g = if backward {
                if *g == 0 { total - 1 } else { *g - 1 }
            } else {
                (*g + 1) % total
            };
        }
        self.scroll_to_active_match();
        self.search_status()
    }

    /// 当前搜索序号汇总。
    pub fn search_status(&self) -> SearchStatus {
        let total = self.search_matches.lock().map(|m| m.len()).unwrap_or(0);
        if total == 0 {
            return SearchStatus::default();
        }
        let current = self
            .search_index
            .lock()
            .map(|g| (*g + 1).min(total))
            .unwrap_or(1);
        SearchStatus { current, total }
    }

    /// 当前可视区内所有命中（含 active 标记），供 paint 高亮。
    ///
    /// 只做「缓存命中 → 可视区」的映射，不再全量重扫：新输出推入时 grid 坐标系整体
    /// 平移，用当前 topmost_line 与收集时的差值平移缓存坐标（见 `search_matches_top`）；
    /// 滚动（display_offset 变化）时 scrollback 内容没变，映射随 offset 正确平移。
    /// 内容变化后的重扫由 `refresh_search_highlights` 异步触发（见 `set_search_query`），
    /// 重扫完成前高亮可能短暂滞后一帧。本方法只在搜索条打开时被调用，命中数有
    /// SEARCH_MATCH_CAP 兜底。
    pub fn viewport_search_hits(&self) -> Vec<SearchHit> {
        let Ok(term) = self.term.lock() else {
            return Vec::new();
        };
        let offset = term.grid().display_offset();
        let top = term.topmost_line().0;
        let matches = match self.search_matches.lock() {
            Ok(m) => m.clone(),
            Err(_) => return Vec::new(),
        };
        let cached_top = self.search_matches_top.lock().map(|g| *g).unwrap_or(top);
        let delta = top - cached_top;
        let active_idx = self.search_index.lock().map(|g| *g).unwrap_or(0);
        let mut out = Vec::new();
        for (i, (start, end)) in matches.iter().enumerate() {
            let start = Point::new(start.line + delta, start.column);
            let end = Point::new(end.line + delta, end.column);
            if let Some(hit) =
                match_to_viewport_hit(start, end, offset, self.size.cols, i == active_idx)
            {
                out.push(hit);
            }
        }
        out
    }

    fn scroll_to_active_match(&mut self) {
        let Ok(mut term) = self.term.lock() else {
            return;
        };
        let Ok(matches) = self.search_matches.lock() else {
            return;
        };
        let idx = self.search_index.lock().map(|g| *g).unwrap_or(0);
        if let Some((start, _)) = matches.get(idx) {
            // 缓存坐标可能因新输出推入而过期：按 topmost_line 差值平移后再滚动。
            let top = term.topmost_line().0;
            let cached_top = self.search_matches_top.lock().map(|g| *g).unwrap_or(top);
            let delta = top - cached_top;
            term.scroll_to_point(Point::new(start.line + delta, start.column));
        }
    }

    /// 清空搜索状态（关搜索条时）。
    pub fn clear_search(&mut self) {
        if let Ok(mut g) = self.search_query.lock() {
            g.clear();
        }
        if let Ok(mut g) = self.search_matches.lock() {
            g.clear();
        }
        if let Ok(mut g) = self.search_matches_top.lock() {
            *g = 0;
        }
        if let Ok(mut g) = self.search_index.lock() {
            *g = 0;
        }
        if let Ok(mut g) = self.pending_step.lock() {
            *g = None;
        }
        // 代数 +1：进行中的后台任务结果到达时会被判过期丢弃。
        if let Ok(mut g) = self.search_generation.lock() {
            *g += 1;
        }
    }

    /// 滚动条用的 offset / 上限 / 可视行数。
    pub fn scroll_info(&self) -> ScrollInfo {
        let Ok(term) = self.term.lock() else {
            return ScrollInfo {
                offset: 0,
                max_offset: 0,
                viewport_rows: self.size.rows,
            };
        };
        ScrollInfo {
            offset: term.grid().display_offset(),
            max_offset: term.history_size(),
            viewport_rows: self.size.rows,
        }
    }

    /// 把 display_offset 设到目标值（夹到 `[0, history_size]`）。
    pub fn set_scroll_offset(&mut self, offset: usize) {
        let Ok(mut term) = self.term.lock() else {
            return;
        };
        let max = term.history_size();
        let target = offset.min(max);
        let cur = term.grid().display_offset();
        let delta = target as i32 - cur as i32;
        if delta != 0 {
            // 正数 = 向上看历史（增大 offset）
            term.scroll_display(Scroll::Delta(delta));
        }
    }

    /// 可视区 (行, 列) → 缓冲区绝对坐标：行列先夹进可视范围，再按**当前**
    /// display_offset 换算。选区跟随滚动的关键就是每次都用当前偏移重算。
    fn grid_point(&self, term: &Term<EventProxy>, row: usize, col: usize) -> Point {
        let row = row.min(self.size.rows.saturating_sub(1));
        let col = col.min(self.size.cols.saturating_sub(1));
        viewport_to_point(term.grid().display_offset(), Point::new(row, Column(col)))
    }

    /// 开始一段选区。`left_side`：起点落在单元格左半还是右半（alacritty 用它决定
    /// 该格是否纳入选区——同格同侧的空 Simple 选区不产出内容，单击/微抖不会误选）。
    pub fn selection_start(
        &mut self,
        row: usize,
        col: usize,
        left_side: bool,
        kind: SelectionKind,
    ) {
        let Ok(mut term) = self.term.lock() else {
            return;
        };
        let ty = match kind {
            SelectionKind::Simple => SelectionType::Simple,
            SelectionKind::Word => SelectionType::Semantic,
            SelectionKind::Line => SelectionType::Lines,
        };
        let point = self.grid_point(&term, row, col);
        let side = if left_side { Side::Left } else { Side::Right };
        term.selection = Some(Selection::new(ty, point, side));
    }

    /// 拖动更新选区活动端。坐标按当前 display_offset 重算，所以滚动后再拖、
    /// 或拖着不动光滚动（拖边缘自动滚动）都落在正确的缓冲区行上。
    pub fn selection_update(&mut self, row: usize, col: usize, left_side: bool) {
        let Ok(mut term) = self.term.lock() else {
            return;
        };
        let point = self.grid_point(&term, row, col);
        let side = if left_side { Side::Left } else { Side::Right };
        if let Some(sel) = term.selection.as_mut() {
            sel.update(point, side);
        }
    }

    /// 清除选区。
    pub fn selection_clear(&mut self) {
        if let Ok(mut term) = self.term.lock() {
            term.selection = None;
        }
    }

    /// 当前选区文本：委托 alacritty 按缓冲区绝对行遍历（含已滚出可视区的
    /// scrollback），宽字符占位/软换行由它处理。空选区（单击未拖动）返回 None。
    pub fn selection_text(&self) -> Option<String> {
        let term = self.term.lock().ok()?;
        term.selection_to_string()
            .map(|text| without_graphics(&text).into_owned())
            .filter(|s| !s.is_empty())
    }
}

#[cfg(all(test, unix))]
mod damage_gate_tests {
    use super::*;

    /// 测试用的连接器：只开本机守护的连接，守护没在跑就拉起构建目录里的 smeltd。
    fn test_connect() -> std::io::Result<RuntimeStream> {
        // 并行的用例同时发现守护没在跑时只拉起一份。
        static SPAWN: Mutex<()> = Mutex::new(());
        let runtime = smelt_plugin_api::Runtime::local();
        if let Ok(stream) = runtime.client().connect() {
            return Ok(stream);
        }
        let _spawning = SPAWN
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        if let Ok(stream) = runtime.client().connect() {
            return Ok(stream);
        }
        spawn_test_daemon()?;
        runtime.client().connect()
    }

    /// 构建目录里的 smeltd：在测试二进制所属的 profile 目录。
    fn test_daemon_path() -> Option<std::path::PathBuf> {
        let path = smelt_plugin_api::paths::test_profile_dir()?.join("smeltd");
        path.is_file().then_some(path)
    }

    /// 拉起构建目录里的 smeltd（数据目录随测试沙箱），阻塞到它报就绪或退出。就绪信号同
    /// 宿主拉起守护的协议：管道写端的 fd 经 `SMELT_READY_PIPE` 递给它，绑好 socket 写一个
    /// 字节；没就绪就退出时读到 EOF，交给调用方再连一次见分晓（可能别的测试进程先起好了）。
    fn spawn_test_daemon() -> std::io::Result<()> {
        use std::os::fd::AsRawFd as _;
        use std::os::unix::process::CommandExt as _;
        use std::process::{Command, Stdio};

        let daemon = test_daemon_path().ok_or_else(|| {
            std::io::Error::new(std::io::ErrorKind::NotFound, "缺少构建目录里的 smeltd")
        })?;
        let (mut ready, writer) = std::io::pipe()?;
        let fd = writer.as_raw_fd();
        let mut cmd = Command::new(&daemon);
        smelt_plugin_api::paths::export_to(&mut cmd);
        cmd.env("SMELT_READY_PIPE", fd.to_string())
            .stdin(Stdio::null())
            .stdout(Stdio::null())
            .stderr(Stdio::null());
        // SAFETY: 闭包在 fork 之后、exec 之前的子进程里跑，只调异步信号安全的 fcntl；
        // 父进程里的这个 fd 仍带 CLOEXEC。
        unsafe {
            cmd.pre_exec(move || {
                let flags = libc::fcntl(fd, libc::F_GETFD);
                if flags < 0 || libc::fcntl(fd, libc::F_SETFD, flags & !libc::FD_CLOEXEC) < 0 {
                    return Err(std::io::Error::last_os_error());
                }
                Ok(())
            });
        }
        let mut child = cmd.spawn()?;
        drop(writer);
        // 守护是测试进程的子进程，没人 wait 就成僵尸。
        thread::spawn(move || {
            let _ = child.wait();
        });
        let mut byte = [0u8; 1];
        let _ = ready.read(&mut byte);
        Ok(())
    }

    /// 这组测试连真实守护进程：测试进程在沙箱 home 里，只能用构建目录里的 smeltd
    /// （`target/<profile>/smeltd`）。单独 `cargo test -p smelt-terminal` 不会构建它，缺了就
    /// 说清楚怎么补，别让人去查 `~/.smelt/bin`。
    fn spawn_test_terminal(dir: &std::path::Path, id: &str) -> Terminal {
        if test_daemon_path().is_none() {
            panic!(
                "缺少构建目录里的 smeltd：这组测试要连真实守护进程，请先 `cargo build -p smeltd`\
                 （`make test` 会一并构建）"
            );
        }
        Terminal::spawn(&test_connect, 24, 80, dir.to_str(), id, None).expect("spawn 失败")
    }

    /// 一次性测试会话的自动清理：Drop 无论函数正常返回还是中途 panic（assert
    /// 失败）都会执行，不像原来手写在函数末尾的 `kill_session(&id)`——那种写法
    /// 一旦前面某个 assert 炸了就会被 unwind 跳过，永远执行不到。
    ///
    /// 真实教训：这几个测试连的是真实 smeltd 守护进程（不是 mock），而它们本身
    /// 是有记录的 flaky（全量并行跑时偶发超时失败，见 flaky-damage-gate-tests 记
    /// 忆）——每 flaky 失败一次就跳过一次手写清理，泄漏一个游离会话会话；开发机上
    /// 长期攒了一堆 `smelt-kitty-test-*`/`smelt-damage-test-*`，跟真实项目会话
    /// 混在守护进程的会话计数里，「侧栏会话数」和「守护进程会话数」对不上正是
    /// 这个原因。
    struct TestSessionGuard(String);
    impl Drop for TestSessionGuard {
        fn drop(&mut self) {
            kill_session(&self.0);
        }
    }

    /// 让本机守护杀掉测试会话。关会话归会话插件（它发运行时的删除操作），终端插件不提供。
    fn kill_session(id: &str) {
        let _ = smelt_plugin_api::Runtime::local().client().request(
            &serde_json::json!({ "op": DaemonOperation::Kill, "id": id }),
            smelt_plugin_api::client::DEFAULT_REQUEST_TIMEOUT,
        );
    }

    /// 自动重连的触发前提：连接断开后 `is_dead()` 必须置位。模拟守护侧杀掉会话
    /// （= 连接被断，与 exec 交接断开连接同一条路径），读线程应读到 EOF 并标记
    /// dead——UI 侧（terminal_view 的 schedule_auto_reconnect）据此启动自动重连。
    /// 若这个不置位，exec 断线后终端就永远静默冻结，正是本次「终端全卡、只能
    /// 重启 GUI」bug 的根因之一。
    #[test]
    fn killed_session_marks_terminal_dead() {
        let dir = std::env::temp_dir().join(format!("smelt-dead-test-{}", std::process::id()));
        let _ = std::fs::create_dir_all(&dir);
        let id = format!("dead-test-{}", uuid_like());
        // 不持 guard：会话由下面的 kill_session 主动清理。
        let term = spawn_test_terminal(&dir, &id);
        assert!(!term.is_dead(), "刚连上不该是断的");

        // 等 shell 起来（读线程确实在跑），再杀掉会话模拟连接断开。
        thread::sleep(Duration::from_millis(500));
        kill_session(&id);

        // 守护 remove 会话并 shutdown client → 读线程 EOF → dead 置位。
        let deadline = std::time::Instant::now() + Duration::from_secs(5);
        loop {
            if term.is_dead() {
                break;
            }
            assert!(
                std::time::Instant::now() < deadline,
                "kill 会话后读线程应在超时窗口内标记 dead"
            );
            thread::sleep(Duration::from_millis(50));
        }
    }

    /// 验证上面这个修复模式本身是对的：手写清理语句会被 panic 跳过，Drop 不会
    /// ——这正是要堵的洞，不是走个形式验证 Rust 语言特性。
    #[test]
    fn guard_cleans_up_even_when_body_panics() {
        use std::sync::Arc;
        use std::sync::atomic::{AtomicBool, Ordering};

        struct Guard(Arc<AtomicBool>);
        impl Drop for Guard {
            fn drop(&mut self) {
                self.0.store(true, Ordering::SeqCst);
            }
        }

        let cleaned = Arc::new(AtomicBool::new(false));
        let cleaned2 = cleaned.clone();
        let result = std::panic::catch_unwind(std::panic::AssertUnwindSafe(move || {
            let _guard = Guard(cleaned2);
            panic!("模拟测试中途 assert 失败");
        }));
        assert!(result.is_err(), "闭包应该 panic 了");
        assert!(
            cleaned.load(Ordering::SeqCst),
            "即使 panic，Drop 也该执行清理，不能被跳过"
        );
    }

    /// P0 性能修复的验证：真空闲时 take_damage() 应稳定为 false（跳过重画），
    /// 写入字节后应变 true（真实变化不会被吞掉）。用全新一次性 session id +
    /// 空临时目录，不碰任何真实/持久化会话。
    ///
    /// 交互 shell 会间歇吐 PROMPT / OSC 标题，不能当「真空闲」基线。先跑 `cat`
    /// 堵住前台（不再画 prompt），再测门控；有输入时 cat 回显触发真实 damage。
    #[test]
    fn idle_then_input_toggles_damage() {
        let dir = std::env::temp_dir().join(format!("smelt-damage-test-{}", std::process::id()));
        let _ = std::fs::create_dir_all(&dir);
        let id = format!("damage-test-{}", uuid_like());
        let _guard = TestSessionGuard(id.clone());

        let mut term = spawn_test_terminal(&dir, &id);

        // 等 shell 起来后进入 cat：前台进程阻塞读，不再周期性画 prompt。
        thread::sleep(Duration::from_millis(500));
        term.send_input(b"cat\n");
        thread::sleep(Duration::from_millis(300));

        // 排掉 cat 启动 + 命令回显带来的 damage，直到连续安静。
        let mut quiet_streak = 0usize;
        for _ in 0..80 {
            thread::sleep(Duration::from_millis(50));
            if term.take_damage() {
                quiet_streak = 0;
            } else {
                quiet_streak += 1;
                if quiet_streak >= 10 {
                    break;
                }
            }
        }
        assert!(
            quiet_streak >= 10,
            "cat 阻塞后未能进入真空闲（quiet_streak={quiet_streak}），无法测 damage 门控"
        );

        // 真空闲：take_damage() 应稳定为 false。shell 输出由 pump 线程异步解析，
        // 高负载下偶有迟到一帧——按「连续 10 次全 false」断言，容忍孤立迟到帧，
        // 同时要求真实连续安静（门控坏了就凑不齐连续安静）。
        let mut quiet_streak = 0usize;
        for _ in 0..60 {
            thread::sleep(Duration::from_millis(100));
            if term.take_damage() {
                quiet_streak = 0;
            } else {
                quiet_streak += 1;
                if quiet_streak >= 10 {
                    break;
                }
            }
        }
        assert!(
            quiet_streak >= 10,
            "真空闲时 take_damage() 不该返回 true（连续安静 {quiet_streak}/10）"
        );

        // 写入真实字节：cat 回显，应被判定为变化。轮询等待，避免固定 sleep 在高
        // 负载下不够 cat 回传。
        term.send_input(b"hi\n");
        let mut saw_damage = false;
        for _ in 0..20 {
            thread::sleep(Duration::from_millis(50));
            if term.take_damage() {
                saw_damage = true;
                break;
            }
        }
        assert!(saw_damage, "写入字节后 take_damage() 应返回 true");
        // 清理交给 _guard 的 Drop（含 panic 路径），不再手写。
    }

    /// 走完整生产路径（Terminal::spawn 的真 PTY + 真 shell + alacritty 解析）验证
    /// kitty keyboard protocol 能被识别——上面 event_proxy 那个测试是手搭 Config 的，
    /// 万一 spawn 里忘了开 kitty_keyboard 它照样绿，这里才防得住。
    #[test]
    fn spawned_terminal_honors_kitty_keyboard_protocol() {
        let dir = std::env::temp_dir().join(format!("smelt-kitty-test-{}", std::process::id()));
        let _ = std::fs::create_dir_all(&dir);
        let id = format!("kitty-test-{}", uuid_like());
        let _guard = TestSessionGuard(id.clone());

        let term = spawn_test_terminal(&dir, &id);
        thread::sleep(Duration::from_millis(800)); // 等 shell 起来

        assert!(!term.kitty_keyboard_mode(), "shell 刚起来时不该开着");

        // 让 shell 真的把 `CSI > 1 u` 吐到 PTY 上（Claude Code v2.1+ 启动时干的事）。
        let mut term = term;
        term.send_input(b"printf '\\033[>1u'\n");
        // 解析由 pump 线程异步进行，高负载下 shell 执行 + 回传可能超过固定 sleep；
        // 轮询等待置位（上限 3s），避免时序 flaky。
        let mut kitty_on = false;
        for _ in 0..30 {
            thread::sleep(Duration::from_millis(100));
            if term.kitty_keyboard_mode() {
                kitty_on = true;
                break;
            }
        }
        assert!(
            kitty_on,
            "真实 PTY 上收到 CSI > 1 u 后应置位——没置位说明 spawn 的 Config 没开 kitty_keyboard"
        );
        // 清理交给 _guard 的 Drop（含 panic 路径），不再手写。
    }

    /// 全屏 TUI（Cursor CLI / Claude Code）用 `CSI ?25l` 藏真实光标、在输入框自画
    /// 假光标，真实光标常停在屏幕角落——snapshot 照画就会多出一个孤立反色块。
    /// 隐藏时 cursor（渲染用）必须为 None，cursor_pos（IME 定位用）必须保留。
    /// 直接往 Term 注入序列（不经 shell），避免时序 flaky；注入前等启动输出沉淀。
    #[test]
    fn hidden_cursor_not_rendered_but_position_kept() {
        let dir = std::env::temp_dir().join(format!("smelt-cursor-test-{}", std::process::id()));
        let _ = std::fs::create_dir_all(&dir);
        let id = format!("cursor-test-{}", uuid_like());
        let _guard = TestSessionGuard(id.clone());

        let term = spawn_test_terminal(&dir, &id);
        thread::sleep(Duration::from_millis(800)); // 等 shell 启动输出沉淀，避免并发 advance 干扰

        let frame = term.snapshot();
        let (row, col, kind) = frame.cursor.expect("shell 正常状态光标应可见");
        assert_eq!(
            Some((row, col)),
            frame.cursor_pos,
            "光标可见时位置应与 cursor_pos 一致"
        );
        assert_eq!(kind, CursorKind::Block, "没发过 DECSCUSR 时是默认的实心块");

        let inject = |bytes: &[u8]| {
            let mut parser: Processor = Processor::new();
            let mut t = term.term.lock().unwrap();
            parser.advance(&mut *t, bytes);
        };

        inject(b"\x1b[?25l");
        let frame = term.snapshot();
        assert!(
            frame.cursor.is_none(),
            "CSI ?25l 隐藏后不该再交给渲染层画反色块"
        );
        assert!(
            frame.cursor_pos.is_some(),
            "隐藏光标的位置（IME 定位用）不该丢"
        );

        inject(b"\x1b[?25h");
        assert!(
            term.snapshot().cursor.is_some(),
            "CSI ?25h 后光标应恢复可见"
        );

        // DECSCUSR：zsh vi-mode 靠它在插入态切竖线、普通态切回方块。形状必须带到渲染层，
        // 不能一律画成块。
        inject(b"\x1b[5 q"); // 5/6 = 竖线（闪烁/稳定）
        let (.., kind) = term.snapshot().cursor.expect("竖线光标仍是可见光标");
        assert_eq!(kind, CursorKind::Bar, "CSI 5 SP q 应切成竖线");

        inject(b"\x1b[3 q"); // 3/4 = 下划线
        let (.., kind) = term.snapshot().cursor.expect("下划线光标仍是可见光标");
        assert_eq!(kind, CursorKind::Underline, "CSI 3 SP q 应切成下划线");
        // 清理交给 _guard 的 Drop（含 panic 路径），不再手写。
    }

    /// Claude Code 把正文里的裸网址标成 OSC 8 时会带上后面的中文标点，序列照它的真实输出。
    #[test]
    fn snapshot_trims_autolinked_osc8() {
        let dir = std::env::temp_dir().join(format!("smelt-osc8-test-{}", std::process::id()));
        let _ = std::fs::create_dir_all(&dir);
        let id = format!("osc8-test-{}", uuid_like());
        let _guard = TestSessionGuard(id.clone());

        let term = spawn_test_terminal(&dir, &id);
        {
            let mut parser: Processor = Processor::new();
            let mut t = term.term.lock().unwrap();
            parser.advance(
                &mut *t,
                "\x1b[?1049h\x1b[H\x1b]8;id=c6fhat;https://example.com。\x07\x1b[94mhttps://example.com。\x1b]8;;\x07"
                    .as_bytes(),
            );
        }

        let frame = term.snapshot();
        let linked: String = frame
            .rows
            .iter()
            .flatten()
            .filter(|c| c.link.as_deref() == Some("https://example.com"))
            .map(|c| c.ch)
            .collect();
        assert_eq!(linked, "https://example.com");
    }

    /// 用户报告：框选后滚动，选区高亮消失。选区跟随滚动是本次重构的核心目标——
    /// 选区存缓冲区绝对坐标，滚动只改 display_offset，snapshot 的逐 cell contains
    /// 判定应该继续命中。直接注入内容+滚动（不经 shell 时序），确定性复现。
    #[test]
    fn selection_survives_scrolling() {
        let dir = std::env::temp_dir().join(format!("smelt-selscroll-test-{}", std::process::id()));
        let _ = std::fs::create_dir_all(&dir);
        let id = format!("selscroll-test-{}", uuid_like());
        let _guard = TestSessionGuard(id.clone());

        let mut term = spawn_test_terminal(&dir, &id);
        thread::sleep(Duration::from_millis(800)); // 等 shell 启动输出沉淀

        // 注入 40 行，把内容顶进 scrollback（24 行屏高）。
        {
            let mut parser: Processor = Processor::new();
            let mut t = term.term.lock().unwrap();
            for i in 0..40 {
                parser.advance(&mut *t, format!("content-{i}\r\n").as_bytes());
            }
        }

        // 在可视区第 5 行选中前 9 列（"content-N" 长度 9）。
        term.selection_start(5, 0, true, SelectionKind::Simple);
        term.selection_update(5, 8, false);
        let text_before = term.selection_text().expect("建完选区应有文本");
        assert!(
            text_before.starts_with("content-"),
            "选到的应是注入的内容行，实际: {text_before:?}"
        );
        let frame = term.snapshot();
        let sel_row_before = frame.rows.iter().position(|r| r.iter().any(|c| c.selected));
        assert_eq!(sel_row_before, Some(5), "选区高亮应画在第 5 行");

        // 向上滚 3 行：高亮应跟着内容下移到第 8 行，文本不变。
        term.scroll(3);
        let frame = term.snapshot();
        let sel_row_after = frame.rows.iter().position(|r| r.iter().any(|c| c.selected));
        assert_eq!(
            sel_row_after,
            Some(8),
            "滚动 3 行后选区高亮应跟随内容移到第 8 行"
        );
        assert_eq!(
            term.selection_text().as_deref(),
            Some(text_before.as_str()),
            "滚动不该改变选区文本"
        );
        // 清理交给 _guard 的 Drop（含 panic 路径），不再手写。
    }

    /// 不依赖 uuid crate（terminal.rs 本身不需要它），用 pid+时间戳拼一个够唯一的 id。
    fn uuid_like() -> String {
        use std::time::{SystemTime, UNIX_EPOCH};
        let nanos = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .unwrap()
            .as_nanos();
        format!("{}-{nanos}", std::process::id())
    }
}

/// 验证 EventProxy 会把 PtyWrite / ColorRequest 这类「终端该怎么回应」的事件真的
/// 写回去，不用起真实 shell/PTY——直接喂原始转义序列给 alacritty 的 Processor，
/// 用 RuntimeStream::pair() 在另一头当"假守护"读回应帧即可，快且不 flaky。
#[cfg(test)]
mod open_request_tests {
    use super::open_request;

    #[test]
    fn open_request_serializes_initial_launch() {
        let value = open_request(24, 80, Some("/tmp/project"), "sid-1", Some("claude"), true);
        assert_eq!(value["initial_launch"], "claude");
        assert_eq!(value["create_if_missing"], true);
        assert!(value.get("launch").is_none());
        assert!(value.get("missing").is_none());
    }

    #[test]
    fn reattach_request_does_not_allow_session_creation() {
        let value = open_request(24, 80, None, "sid-1", None, false);
        assert_eq!(value["create_if_missing"], false);
    }
}

#[cfg(test)]
mod handshake_timeout_tests {
    use super::*;

    /// 复现启动卡死/崩溃链的第一环：守护接受了连接但一字不回（僵死、半退出、
    /// upgrade 交接卡住都会这样）。握手在 GUI 主线程同步跑，read_line 没有超时
    /// 就是永久 beachball。修复后应在 HANDSHAKE_READ_TIMEOUT 内返回 Err。
    /// 用 RuntimeStream::pair 当假守护：对端只收不回，且保持存活（drop 会变成 EOF，
    /// 测的就不是"不回话"了）。
    #[test]
    fn handshake_times_out_against_mute_daemon() {
        let (ours, theirs) = RuntimeStream::pair().expect("pair 失败");
        let (tx, rx) = std::sync::mpsc::channel();
        thread::spawn(move || {
            let r = Terminal::handshake_on(ours, 24, 80, None, "mute-daemon-test", None, true);
            let _ = tx.send(r.is_err());
        });
        match rx.recv_timeout(HANDSHAKE_READ_TIMEOUT + Duration::from_secs(2)) {
            Ok(is_err) => assert!(is_err, "不回话的守护应让握手失败，而不是握手成功"),
            Err(_) => panic!("握手对不回话的守护没有在超时窗口内返回——主线程会被永久卡死"),
        }
        drop(theirs); // 撑到断言之后才放，确保对端全程存活
    }

    #[test]
    fn handshake_rejects_attach_only_missing_session_response() {
        let (ours, mut theirs) = RuntimeStream::pair().expect("pair 失败");
        thread::spawn(move || {
            let mut request = String::new();
            BufReader::new(theirs.try_clone().unwrap())
                .read_line(&mut request)
                .unwrap();
            assert_eq!(
                serde_json::from_str::<serde_json::Value>(&request).unwrap()["create_if_missing"],
                false
            );
            writeln!(
                theirs,
                "{}",
                serde_json::json!({
                    "ok": false,
                    "err": "The terminal session doesn't exist",
                    "rows": 24,
                    "cols": 80,
                    "replay_len": 0,
                })
            )
            .unwrap();
        });

        let error = match Terminal::handshake_on(ours, 24, 80, None, "missing", None, false) {
            Ok(_) => panic!("attach-only 缺失会话必须失败"),
            Err(error) => error,
        };
        assert!(error.to_string().contains("doesn't exist"));
    }

    #[test]
    fn handshake_reads_daemon_color_request_capability() {
        let (ours, mut theirs) = RuntimeStream::pair().expect("pair 失败");
        let (release_tx, release_rx) = std::sync::mpsc::channel();
        thread::spawn(move || {
            let mut request = String::new();
            BufReader::new(theirs.try_clone().unwrap())
                .read_line(&mut request)
                .unwrap();
            assert!(request.contains("\"op\":\"open\""));
            writeln!(
                theirs,
                "{}",
                serde_json::json!({
                    "rows": 24,
                    "cols": 80,
                    "replay_len": 0,
                    "daemon_handles_color_requests": true,
                    "daemon_answers_queries": true,
                })
            )
            .unwrap();
            // `handshake_on` 成功前会清掉读超时；macOS 上若这里先关 socket，那个
            // setsockopt 可能报 EINVAL，测到的是夹具断链而不是能力位解析。
            let _ = release_rx.recv_timeout(Duration::from_secs(1));
        });

        let result = Terminal::handshake_on(ours, 24, 80, None, "color-capability", None, true);
        let _ = release_tx.send(());
        let Ok(HandshakeReply::Opened(opened)) = result else {
            panic!("能力位握手应成功");
        };
        let (_buffered, _size, _replay, _geometry_token, daemon_answers) = opened;
        assert_eq!(
            daemon_answers,
            DaemonAnswers {
                colors: true,
                queries: true,
            }
        );
    }

    /// 守护停机时回的 daemon_stopping 要认成「等旧守护走了再连」，其它失败照旧报错；
    /// 回执前就断开认成 Closed。
    #[test]
    fn handshake_line_classifies_stopping_closed_and_plain_errors() {
        assert!(matches!(
            classify_handshake_line("").unwrap(),
            HandshakeLine::Closed
        ));
        let stopping = serde_json::json!({
            "ok": false,
            "err": "The runtime is shutting down",
            "code": "daemon_stopping",
            "rows": 24,
            "cols": 80,
            "replay_len": 0,
        });
        assert!(matches!(
            classify_handshake_line(&format!("{stopping}\n")).unwrap(),
            HandshakeLine::DaemonStopping
        ));
        // 不认识的码、没有码：都是普通错误，带守护给的原因。
        for code in [Some("from_the_future"), None] {
            let mut reply =
                serde_json::json!({ "ok": false, "err": "The terminal session doesn't exist" });
            if let Some(code) = code {
                reply["code"] = serde_json::json!(code);
            }
            let error = classify_handshake_line(&format!("{reply}\n")).unwrap_err();
            assert!(error.to_string().contains("doesn't exist"), "{code:?}");
        }
        assert!(matches!(
            classify_handshake_line("{\"rows\":24,\"cols\":80,\"replay_len\":0}\n").unwrap(),
            HandshakeLine::Opened(_)
        ));
        // 半行就断：不是干净的 EOF，是坏回执。
        assert!(classify_handshake_line("{\"rows\":24").is_err());
    }

    /// daemon_stopping 回执之后连接一直开着，客户端读到 EOF 才算旧守护走了。
    #[test]
    fn handshake_hands_back_the_open_connection_on_daemon_stopping() {
        let (ours, mut theirs) = RuntimeStream::pair().expect("pair 失败");
        let (release_tx, release_rx) = std::sync::mpsc::channel::<()>();
        let daemon = thread::spawn(move || {
            let mut request = String::new();
            BufReader::new(theirs.try_clone().unwrap())
                .read_line(&mut request)
                .unwrap();
            let header = serde_json::json!({
                "ok": false,
                "err": "The runtime is shutting down",
                "code": "daemon_stopping",
                "rows": 24,
                "cols": 80,
                "replay_len": 0,
            });
            theirs
                .write_all(
                    format!("{header}\n\r\n\x1b[31mThe runtime is shutting down\x1b[0m\r\n")
                        .as_bytes(),
                )
                .unwrap();
            // 模拟旧进程还在：等测试说放才关，关掉就是 exec / 退出。
            let _ = release_rx.recv();
        });

        let reply = Terminal::handshake_on(ours, 24, 80, None, "stopping", None, true)
            .expect("daemon_stopping 不是握手错误");
        let HandshakeReply::DaemonStopping(reader) = reply else {
            panic!("应认出 daemon_stopping");
        };
        drop(release_tx);
        wait_daemon_gone(reader).expect("对面关掉连接就该返回");
        daemon.join().unwrap();
    }

    /// 复现 2026-08-04 hang 报告（Smelt 0.6.9）的第二环：守护不再消费终端写
    /// socket 时，UI 主线程不能直接进入 `write_all`。假守护在握手后保持连接但
    /// 不再读，验证一次满额输入只入队并立即返回；实际 socket 阻塞仅允许发生在
    /// 专属 writer 线程。
    #[test]
    fn writer_queue_returns_without_waiting_for_mute_daemon() {
        let (mut daemon_side, client_side) = RuntimeStream::pair().expect("pair 失败");

        // 假守护线程不 join：断言窗口（2s）远小于其存活时长，进程退出时兜底清理。
        thread::spawn(move || {
            let mut line = String::new();
            let mut reader = BufReader::new(daemon_side.try_clone().expect("clone 失败"));
            reader.read_line(&mut line).expect("应收到 open 请求行");
            let _ = daemon_side.write_all(b"{\"rows\":24,\"cols\":80,\"replay_len\":0}\n");
            // 之后保持连接打开但不再读：客户端写满发送缓冲后应阻塞（修复前）
            // / 超时返回（修复后）。
            thread::sleep(Duration::from_secs(60));
        });

        let Ok(HandshakeReply::Opened(opened)) =
            Terminal::handshake_on(client_side, 24, 80, None, "write-timeout-test", None, true)
        else {
            panic!("假守护正常回执，握手应成功");
        };
        let (buffered, _size, _replay, _geometry_token, _daemon_answers) = opened;

        // 与 Terminal::spawn 同一条路径：后续写入进入后台单消费者队列。UI 线程只把
        // 4MB 输入请求投进去便返回；假守护不消费时，阻塞最多发生在 writer 线程。
        let writer = TerminalWriter::start(buffered.get_ref().try_clone().expect("clone 失败"))
            .expect("writer 启动失败");
        let payload = vec![0u8; TERMINAL_WRITE_QUEUE_MAX_BYTES];
        let started = std::time::Instant::now();
        assert!(
            writer.send_input(&payload),
            "健康队列应接受上限内的一次输入"
        );
        assert!(
            started.elapsed() < Duration::from_millis(100),
            "UI 投递输入不应等待 daemon 消费 socket"
        );
        writer.close();
    }
}

#[cfg(test)]
mod event_proxy_answers_tests {
    use super::*;

    fn make_proxy() -> (EventProxy, RuntimeStream) {
        let (probe, sock) = RuntimeStream::pair().expect("pair 失败");
        probe
            .set_read_timeout(Some(Duration::from_millis(500)))
            .unwrap();
        let proxy = EventProxy {
            writer: TerminalWriter::start(sock).expect("writer 启动失败"),
            metrics: Arc::new(Mutex::new(TermMetrics {
                rows: 24,
                cols: 80,
                cell_w: 8,
                cell_h: 16,
            })),
            daemon_answers: DaemonAnswers::default(),
        };
        (proxy, probe)
    }

    /// 读一帧 [type:u8][len:u32 BE][payload] 并返回 (type, payload 字符串)。
    fn read_frame(probe: &mut RuntimeStream) -> (u8, String) {
        let mut header = [0u8; 5];
        probe
            .read_exact(&mut header)
            .expect("应该收到回应帧，说明 PtyWrite 被丢了");
        let len = u32::from_be_bytes(header[1..5].try_into().unwrap()) as usize;
        let mut payload = vec![0u8; len];
        probe
            .read_exact(&mut payload)
            .expect("帧头声明的长度和实际 payload 对不上");
        (
            header[0],
            String::from_utf8(payload).expect("回应应该是纯文本转义序列"),
        )
    }

    /// `ESC[6n`（Cursor Position Report 查询）：alacritty 解析后应该通过
    /// Event::PtyWrite 吐出 `ESC[row;colR`，之前这个事件被 `_ => {}` 吞掉，
    /// Claude Code 输入框那类依赖精确光标定位的渲染（ghost-text 补全）就拿不到
    /// 位置信息。
    #[test]
    fn cursor_position_query_gets_answered() {
        let (proxy, mut probe) = make_proxy();
        let size = TermSize { rows: 24, cols: 80 };
        let mut term = Term::new(Config::default(), &size, proxy);
        let mut parser: Processor = Processor::new();

        parser.advance(&mut term, b"\x1b[6n");

        let (ty, resp) = read_frame(&mut probe);
        assert_eq!(ty, 0, "回应要走 type=0（PTY 输入）帧，跟键盘输入同一条路");
        assert!(
            resp.starts_with("\x1b[") && resp.ends_with('R'),
            "应为 ESC[row;colR 格式的光标位置回应，实际收到: {resp:?}"
        );
    }

    /// 兼容旧守护：`OSC 11 ?`（查询当前背景色）仍要由客户端兜底，回应里应带上当前主题的
    /// 默认背景色（`ui_theme::bg()`，窗口底）而不是空/无回应。
    #[test]
    fn background_color_query_gets_answered() {
        let _guard = lock_theme_globals();
        // 全局态，跟其它测试共进程跑，显式定住深色断言的前提
        smelt_plugin_api::ui::ui_theme::set_light(false);
        let (proxy, mut probe) = make_proxy();
        let size = TermSize { rows: 24, cols: 80 };
        let mut term = Term::new(Config::default(), &size, proxy);
        let mut parser: Processor = Processor::new();

        parser.advance(&mut term, b"\x1b]11;?\x07");

        let (ty, resp) = read_frame(&mut probe);
        assert_eq!(ty, 0);
        let bg = smelt_plugin_api::ui::ui_theme::bg();
        let [r, g, b] = [bg >> 16, bg >> 8, bg].map(|channel| channel & 0xff);
        let expected = format!("rgb:{r:02x}{r:02x}/{g:02x}{g:02x}/{b:02x}{b:02x}");
        assert!(
            resp.contains(&expected),
            "应含默认背景色 {expected}，实际: {resp:?}"
        );
    }

    /// 新版守护全答：设备属性、光标位置、尺寸、颜色都不该由客户端再写一份。
    #[test]
    fn daemon_owned_queries_are_not_answered_twice_by_client() {
        let (mut proxy, mut probe) = make_proxy();
        proxy.daemon_answers = DaemonAnswers {
            colors: true,
            queries: true,
        };
        probe.set_nonblocking(true).unwrap();
        let size = TermSize { rows: 24, cols: 80 };
        let mut term = Term::new(Config::default(), &size, proxy);
        let mut parser: Processor = Processor::new();

        parser.advance(&mut term, b"\x1b]11;?\x07\x1b[c\x1b[6n\x1b[14t\x1b[18t");

        let mut byte = [0u8; 1];
        let error = probe
            .read(&mut byte)
            .expect_err("新版守护已应答时客户端不该再写一份");
        assert_eq!(error.kind(), std::io::ErrorKind::WouldBlock);
    }

    /// 只声明颜色的旧守护：设备属性仍要客户端答，颜色不再答。
    #[test]
    fn old_daemon_handshake_keeps_device_queries_on_the_client() {
        assert_eq!(
            DaemonAnswers::from_handshake(&serde_json::json!({
                "daemon_handles_color_requests": true,
            })),
            DaemonAnswers {
                colors: true,
                queries: false,
            }
        );
        assert_eq!(
            DaemonAnswers::from_handshake(&serde_json::json!({})),
            DaemonAnswers::default()
        );
    }

    /// TextAreaSizeRequest：应用查文本区尺寸时必须按当前 metrics 回应，不能吞掉。
    #[test]
    fn text_area_size_request_gets_answered() {
        let (proxy, mut probe) = make_proxy();
        // 直接发事件（不经 parser）：验证 EventProxy 分支真的写帧。
        use alacritty_terminal::event::WindowSize;
        proxy.send_event(Event::TextAreaSizeRequest(std::sync::Arc::new(
            |ws: WindowSize| {
                format!(
                    "{}x{}@{}x{}",
                    ws.num_cols, ws.num_lines, ws.cell_width, ws.cell_height
                )
            },
        )));
        let (ty, resp) = read_frame(&mut probe);
        assert_eq!(ty, 0);
        assert_eq!(resp, "80x24@8x16", "应回 metrics 里的 80×24 格、8×16 像素");
    }

    /// Shift+Enter 能不能换行，全押在这个位上：TUI 进入时发 `CSI > 1 u` 开 kitty keyboard
    /// protocol，alacritty 要把它解析成 TermMode::DISAMBIGUATE_ESC_CODES，keystroke_to_bytes
    /// 才会改发 CSI u 编码。退出时发 `CSI < u` 弹栈还原——还原不掉的话，TUI 退出后普通
    /// shell 里按 Shift+Enter 就会被吐出 `[13;2u` 乱码。
    #[test]
    fn kitty_keyboard_protocol_toggles_disambiguate_mode() {
        let (proxy, _probe) = make_proxy();
        let size = TermSize { rows: 24, cols: 80 };
        // 跟 Terminal::spawn 用同一份 config：kitty_keyboard 关着的话 alacritty 会把
        // CSI u 全静默丢掉，这个测试就成了摆设。
        let mut term = Term::new(term_config(), &size, proxy);
        let mut parser: Processor = Processor::new();

        assert!(
            !term.mode().contains(TermMode::DISAMBIGUATE_ESC_CODES),
            "默认不该开着——普通 shell 不认 CSI u"
        );

        parser.advance(&mut term, b"\x1b[>1u"); // Claude Code v2.1+ 启动时发这个
        assert!(
            term.mode().contains(TermMode::DISAMBIGUATE_ESC_CODES),
            "收到 CSI > 1 u 后应置位，否则 Shift+Enter 永远退化成裸 Enter"
        );

        parser.advance(&mut term, b"\x1b[<u"); // 退出时弹栈
        assert!(
            !term.mode().contains(TermMode::DISAMBIGUATE_ESC_CODES),
            "TUI 退出后应还原，否则 shell 里 Shift+Enter 会吐出 `[13;2u` 乱码"
        );
    }

    /// reattach 时 keyframe 是守护权威 Term 的完整状态（含模式与当前 SGR），实时字节
    /// 是对它的增量。收尾不得再本地改写任何解析状态，否则接下来的输出会按错样式画。
    #[test]
    fn reattach_finalize_keeps_keyframe_state() {
        let (proxy, _probe) = make_proxy();
        let size = TermSize { rows: 4, cols: 20 };
        let mut term = Term::new(term_config(), &size, proxy);
        let mut parser: Processor = Processor::new();
        parser.advance(&mut term, b"\x1b[>1u\x1b[31m");
        let mode_before = *term.mode();
        let template_before = term.grid().cursor.template.clone();

        finalize_reattach_term(&mut term);

        assert_eq!(*term.mode(), mode_before);
        assert_eq!(term.grid().cursor.template.fg, template_before.fg);
    }
}

#[cfg(test)]
mod resize_tests {
    use super::*;
    use std::io::{ErrorKind, Read};

    fn make_terminal_with_peer(rows: usize, cols: usize) -> (Terminal, RuntimeStream) {
        let (peer, sock) = RuntimeStream::pair().expect("pair 失败");
        peer.set_read_timeout(Some(Duration::from_millis(200)))
            .expect("设置读超时失败");
        let writer = TerminalWriter::start(sock).expect("writer 启动失败");
        let metrics = Arc::new(Mutex::new(TermMetrics {
            rows: rows as u16,
            cols: cols as u16,
            cell_w: 8,
            cell_h: 16,
        }));
        let proxy = EventProxy {
            writer: writer.clone(),
            metrics: metrics.clone(),
            daemon_answers: DaemonAnswers::default(),
        };
        let size = TermSize { rows, cols };
        let term = Term::new(term_config(), &size, proxy);
        let (search_result_tx, search_result_rx) = smol::channel::unbounded();
        (
            Terminal {
                term: Arc::new(Mutex::new(term)),
                writer,
                size,
                metrics,
                daemon_geometry: Arc::new(Mutex::new(DaemonGeometrySignal::default())),
                daemon_geometry_generation: 0,
                remote_geometry_locked: false,
                damaged: Arc::default(),
                search_query: Mutex::new(String::new()),
                search_matches: Mutex::new(Vec::new()),
                search_index: Mutex::new(0),
                search_result_tx,
                search_result_rx,
                search_generation: Mutex::new(0),
                search_matches_top: Mutex::new(0),
                last_search_rescan: Mutex::new(Instant::now()),
                pending_step: Mutex::new(None),
                dead: Arc::new(AtomicBool::new(false)),
                redraw_rx: None,
                images: Arc::default(),
            },
            peer,
        )
    }

    fn read_resize(peer: &mut RuntimeStream) -> [u32; 4] {
        let mut header = [0u8; 5];
        peer.read_exact(&mut header).expect("应收到 resize 帧");
        assert_eq!(header[0], 1, "应为 type=1 resize 帧");
        let len = u32::from_be_bytes(header[1..5].try_into().unwrap()) as usize;
        assert_eq!(len, 16, "resize 帧应包含行列和 cell 像素");
        let mut payload = [0u8; 16];
        peer.read_exact(&mut payload)
            .expect("resize payload 不完整");
        std::array::from_fn(|index| {
            u32::from_be_bytes(payload[index * 4..index * 4 + 4].try_into().unwrap())
        })
    }

    fn assert_no_frame(peer: &mut RuntimeStream) {
        let mut byte = [0u8; 1];
        match peer.read(&mut byte) {
            Err(error) if matches!(error.kind(), ErrorKind::TimedOut | ErrorKind::WouldBlock) => {}
            Ok(0) => panic!("对端提前关闭，无法判断是否多发 resize"),
            Ok(_) => panic!("同尺寸 resize 不应再次发送帧"),
            Err(error) => panic!("读取 resize 帧失败: {error}"),
        }
    }

    #[test]
    fn resize_only_sends_when_grid_or_cell_changes() {
        let (mut terminal, mut peer) = make_terminal_with_peer(24, 80);

        terminal.resize(24, 80, 8, 16);
        assert_no_frame(&mut peer);

        terminal.resize(25, 80, 8, 16);
        assert_eq!(read_resize(&mut peer), [80, 25, 8, 16]);

        terminal.resize(25, 80, 8, 16);
        assert_no_frame(&mut peer);

        terminal.resize(25, 80, 9, 16);
        assert_eq!(read_resize(&mut peer), [80, 25, 9, 16]);
    }
}

#[cfg(test)]
mod paste_encode_tests {
    use super::{dropped_paths_text, encode_paste};

    #[test]
    fn plain_paste_normalizes_newlines_to_cr() {
        assert_eq!(encode_paste("a\nb\r\nc", false), b"a\rb\rc");
    }

    #[test]
    fn dropped_paths_are_shell_quoted_and_space_separated() {
        use std::path::PathBuf;
        let paths = [
            PathBuf::from("/tmp/plain-file_1.txt"),
            PathBuf::from("/Users/me/My Files/a.png"),
            PathBuf::from("/tmp/it's"),
            PathBuf::from("/tmp/中文"),
        ];
        assert_eq!(
            dropped_paths_text(&paths),
            "/tmp/plain-file_1.txt '/Users/me/My Files/a.png' '/tmp/it'\\''s' '/tmp/中文' "
        );
        assert_eq!(dropped_paths_text(&[]), "");
    }

    #[test]
    fn bracketed_paste_wraps_and_strips_esc() {
        let out = encode_paste("hi\x1b[31m", true);
        assert_eq!(out, b"\x1b[200~hi[31m\x1b[201~");
    }
}

#[cfg(test)]
mod color_override_tests {
    use super::*;
    use alacritty_terminal::event::VoidListener;

    #[test]
    fn colors_set_by_the_program_win_over_the_theme() {
        let _guard = lock_theme_globals();
        let size = TermSize { rows: 2, cols: 10 };
        let mut term = Term::new(Config::default(), &size, VoidListener);
        assert_eq!(
            resolve(Color::Indexed(1), true, term.colors()),
            palette()[1]
        );

        let mut parser: Processor = Processor::new();
        parser.advance(
            &mut term,
            b"\x1b]4;1;rgb:ff/00/80\x07\x1b]11;rgb:01/02/03\x1b\\",
        );
        let overrides = term.colors();
        assert_eq!(resolve(Color::Indexed(1), true, overrides), 0x00ff_0080);
        assert_eq!(
            resolve(Color::Named(NamedColor::Red), true, overrides),
            0x00ff_0080,
            "OSC 4 改的是 0~15 号槽，具名色也跟着变"
        );
        assert_eq!(
            resolve(Color::Named(NamedColor::Background), false, overrides),
            0x0001_0203
        );
        assert_eq!(
            resolve(
                Color::Spec(Rgb {
                    r: 0,
                    g: 0,
                    b: 0x10
                }),
                true,
                overrides
            ),
            0x10,
            "直接给的 RGB 不受影响"
        );

        parser.advance(&mut term, b"\x1b]104\x07\x1b]111\x07");
        assert_eq!(
            resolve(Color::Indexed(1), true, term.colors()),
            palette()[1]
        );
    }
}

#[cfg(test)]
mod attachment_cleanup_tests {
    use super::TerminalWriter;
    use super::{TERMINAL_FRAME_MAX_BYTES, TERMINAL_WRITE_QUEUE_MAX_BYTES};
    use smelt_plugin_api::client::RuntimeStream;
    use std::io::Read;
    use std::sync::mpsc;
    use std::time::Duration;

    #[test]
    fn closing_writer_closes_peer_stream() {
        let (writer, mut peer) = RuntimeStream::pair().expect("pair 失败");
        peer.set_read_timeout(Some(Duration::from_secs(1)))
            .expect("设置读超时失败");

        let writer = TerminalWriter::start(writer).expect("writer 启动失败");
        writer.close();

        let mut byte = [0; 1];
        assert_eq!(peer.read(&mut byte).expect("peer 读取失败"), 0);
    }

    #[test]
    fn large_input_is_chunked_across_queue_budget() {
        let (mut peer, writer_side) = RuntimeStream::pair().expect("pair 失败");
        let writer = TerminalWriter::start(writer_side).expect("writer 启动失败");
        let expected = TERMINAL_WRITE_QUEUE_MAX_BYTES + TERMINAL_FRAME_MAX_BYTES / 2 + 17;
        let payload = vec![0x5a; expected];
        let (done_tx, done_rx) = mpsc::channel();

        std::thread::spawn(move || {
            let mut received = 0usize;
            loop {
                let mut header = [0u8; 5];
                if peer.read_exact(&mut header).is_err() {
                    return;
                }
                let len = u32::from_be_bytes(header[1..5].try_into().unwrap()) as usize;
                assert!(len <= TERMINAL_FRAME_MAX_BYTES, "writer 不得发送超限帧");
                let mut frame = vec![0u8; len];
                if peer.read_exact(&mut frame).is_err() {
                    return;
                }
                received += len;
                if received >= expected {
                    let _ = done_tx.send(received);
                    return;
                }
            }
        });

        assert!(
            writer.send_input(&payload),
            "大粘贴不应因总长度超过队列预算失败"
        );
        assert_eq!(
            done_rx
                .recv_timeout(Duration::from_secs(3))
                .expect("应收到完整的大粘贴"),
            expected
        );
        writer.close();
    }
}

#[cfg(test)]
mod search_resync_tests {
    use super::*;

    /// 搭一个不连守护的 Terminal：假 RuntimeStream 写端 + 直接构造的 Term。
    /// 专测搜索坐标——不 spawn shell，无时序依赖，不 flaky。
    fn make_terminal(rows: usize, cols: usize) -> Terminal {
        let (_probe, sock) = RuntimeStream::pair().expect("pair 失败");
        let writer =
            TerminalWriter::start(sock.try_clone().expect("clone 失败")).expect("writer 启动失败");
        let (search_result_tx, search_result_rx) = smol::channel::unbounded();
        let metrics = Arc::new(Mutex::new(TermMetrics {
            rows: rows as u16,
            cols: cols as u16,
            cell_w: 8,
            cell_h: 16,
        }));
        let proxy = EventProxy {
            writer: writer.clone(),
            metrics: metrics.clone(),
            daemon_answers: DaemonAnswers::default(),
        };
        let term = Term::new(term_config(), &TermSize { rows, cols }, proxy);
        Terminal {
            term: Arc::new(Mutex::new(term)),
            writer,
            size: TermSize { rows, cols },
            metrics,
            daemon_geometry: Arc::new(Mutex::new(DaemonGeometrySignal::default())),
            daemon_geometry_generation: 0,
            remote_geometry_locked: false,
            damaged: Arc::default(),
            search_query: Mutex::new(String::new()),
            search_matches: Mutex::new(Vec::new()),
            search_index: Mutex::new(0),
            search_result_tx,
            search_result_rx,
            search_generation: Mutex::new(0),
            search_matches_top: Mutex::new(0),
            last_search_rescan: Mutex::new(Instant::now()),
            pending_step: Mutex::new(None),
            dead: Arc::new(AtomicBool::new(false)),
            // 测试不驱动 UI 重绘。
            redraw_rx: None,
            images: Arc::default(),
        }
    }

    /// 测试辅助：等后台搜索结果落地（模拟 UI 的 poll 循环）。
    fn wait_search(t: &mut Terminal) {
        let deadline = Instant::now() + Duration::from_secs(5);
        while !t.poll_search_results() {
            assert!(Instant::now() < deadline, "search result timeout");
            std::thread::sleep(Duration::from_millis(1));
        }
    }

    #[test]
    fn daemon_geometry_resizes_local_grid_and_tracks_remote_lease() {
        let mut terminal = make_terminal(59, 181);
        {
            let mut signal = terminal.daemon_geometry.lock().unwrap();
            signal.generation = 1;
            signal.geometry = Some(smelt_plugin_api::model::osc::TerminalGeometryOsc {
                cols: 49,
                rows: 47,
                cell_width: 8,
                cell_height: 15,
                remote_controlled: true,
            });
        }

        assert!(terminal.sync_daemon_geometry());
        assert_eq!((terminal.size.cols, terminal.size.rows), (49, 47));
        assert!(terminal.remote_geometry_locked());
        let metrics = terminal.metrics.lock().unwrap();
        assert_eq!((metrics.cols, metrics.rows), (49, 47));
        assert_eq!((metrics.cell_w, metrics.cell_h), (8, 15));
    }

    /// 直接往 Term 喂字节（等价于读线程收到 PTY 输出）。
    fn feed(t: &Terminal, bytes: &[u8]) {
        let mut parser: Processor = Processor::new();
        if let Ok(mut term) = t.term.lock() {
            parser.advance(&mut *term, bytes);
        }
    }

    /// 取一条命中在当前视口网格上盖住的实际文本——高亮画在哪，就该是什么字。
    fn hit_text(t: &Terminal, hit: &SearchHit) -> String {
        let term = t.term.lock().unwrap();
        let offset = term.grid().display_offset();
        (hit.col_start..=hit.col_end)
            .map(|c| term.grid()[viewport_to_point(offset, Point::new(hit.row, Column(c)))].c)
            .collect()
    }

    /// 截图 bug 复现：搜索后日志继续滚，缓存的命中坐标整体过期（每滚一行
    /// 全部 Line -1），高亮落在无关文本上（搜 schwab 却高亮 HTTP/1）。
    /// 命中行滚出可视区后就不该再画任何高亮。
    #[test]
    fn stale_hits_vanish_after_scroll() {
        let mut t = make_terminal(4, 20);
        feed(&t, b"one needle here\r\nfill-a\r\nfill-b\r\nfill-c");
        t.set_search_query("needle");
        wait_search(&mut t);
        let st = t.search_status();
        assert_eq!((st.current, st.total), (1, 1));
        let hits = t.viewport_search_hits();
        assert_eq!(hits.len(), 1);
        assert_eq!(
            hit_text(&t, &hits[0]),
            "needle",
            "滚动前高亮就该在命中文本上"
        );

        // 新输出滚 2 行：needle 行进 scrollback，贴底视口里已没有命中
        feed(&t, b"\r\nnew-1\r\nnew-2");
        let hits = t.viewport_search_hits();
        assert!(
            hits.is_empty(),
            "命中已滚出可视区，不该再画高亮（旧坐标落在 {:?}）",
            hits.first().map(|h| hit_text(&t, h))
        );
    }

    /// 回看历史时高亮必须跟着内容走：滚动后命中的视口位置变了，重算要对准。
    #[test]
    fn hits_track_content_into_scrollback() {
        let mut t = make_terminal(4, 20);
        feed(&t, b"one needle here\r\nfill-a\r\nfill-b\r\nfill-c");
        t.set_search_query("needle");
        wait_search(&mut t);
        feed(&t, b"\r\nnew-1\r\nnew-2");

        t.set_scroll_offset(2); // 回看到最初 4 行，needle 应在视口第 0 行
        let hits = t.viewport_search_hits();
        assert_eq!(hits.len(), 1, "回看后 needle 回到可视区");
        assert_eq!(hit_text(&t, &hits[0]), "needle", "高亮必须落在命中文本上");
        assert_eq!(hits[0].row, 0);
    }

    /// 同一查询按「下一个」：搜索之后新输出里的命中也要被看见。
    #[test]
    fn find_next_picks_up_new_matches() {
        let mut t = make_terminal(4, 20);
        feed(&t, b"one needle here\r\nfill-a");
        t.find_next("needle", false);
        wait_search(&mut t); // 查询变了：异步重建 + 待步进，结果落地后从首条起跳
        let st = t.search_status();
        assert_eq!((st.current, st.total), (1, 1));

        feed(&t, b"\r\nsecond needle x");
        // 模拟 refresh_search_highlights：内容变化触发重扫（等节流窗口过去）。
        std::thread::sleep(SEARCH_RESCAN_THROTTLE);
        t.set_search_query("needle");
        wait_search(&mut t);
        let st = t.find_next("needle", false);
        assert_eq!(st.total, 2, "新输出里的命中必须被看见");
        assert_eq!(st.current, 2);
    }
}

#[cfg(test)]
mod mouse_encode_tests {
    use super::encode_mouse;
    use alacritty_terminal::term::TermMode;

    #[test]
    fn sgr_press_release_and_drag() {
        let sgr = TermMode::SGR_MOUSE | TermMode::MOUSE_MODE;
        assert_eq!(encode_mouse(sgr, 0, true, 2, 4), b"\x1b[<0;5;3M");
        assert_eq!(encode_mouse(sgr, 0, false, 2, 4), b"\x1b[<0;5;3m");
        assert_eq!(encode_mouse(sgr, 32, true, 2, 4), b"\x1b[<32;5;3M");
    }
}

#[cfg(test)]
mod scroll_wheel_plan_tests {
    use super::{ScrollWheelPlan, scroll_wheel_plan};
    use alacritty_terminal::term::TermMode;

    #[test]
    fn primary_screen_default_modes_scroll_local_history() {
        // 回归：alacritty 默认含 ALTERNATE_SCROLL；主屏滚轮绝不能发 ^[[A 进 shell。
        let mode = TermMode::default();
        assert!(
            mode.contains(TermMode::ALTERNATE_SCROLL),
            "前提：默认应含 ALTERNATE_SCROLL，否则测不到回归点"
        );
        assert!(!mode.contains(TermMode::ALT_SCREEN));
        assert_eq!(
            scroll_wheel_plan(mode, 3, 1, 2),
            ScrollWheelPlan::LocalHistory(3)
        );
        assert_eq!(
            scroll_wheel_plan(mode, -2, 1, 2),
            ScrollWheelPlan::LocalHistory(-2)
        );
    }

    #[test]
    fn mouse_mode_sgr_forwards_wheel_to_app() {
        let mode = TermMode::SGR_MOUSE | TermMode::MOUSE_MOTION | TermMode::ALT_SCREEN;
        match scroll_wheel_plan(mode, 1, 4, 8) {
            ScrollWheelPlan::Send(b) => {
                assert_eq!(b, b"\x1b[<64;9;5M");
            }
            other => panic!("期望 Send SGR 滚轮，got {other:?}"),
        }
        match scroll_wheel_plan(mode, -1, 4, 8) {
            ScrollWheelPlan::Send(b) => assert_eq!(b, b"\x1b[<65;9;5M"),
            other => panic!("期望 Send 下滚，got {other:?}"),
        }
    }

    #[test]
    fn alt_screen_without_local_mouse_still_sends_sgr() {
        // reattach 本地丢 mouse 位：仍发 SGR（进程侧跟踪通常还在）；不滚本地 history。
        let mode = TermMode::ALT_SCREEN | TermMode::ALTERNATE_SCROLL;
        match scroll_wheel_plan(mode, 1, 0, 0) {
            ScrollWheelPlan::Send(b) => assert_eq!(b, b"\x1b[<64;1;1M"),
            other => panic!("备用屏应发 SGR 滚轮，got {other:?}"),
        }
        match scroll_wheel_plan(mode, -1, 3, 5) {
            ScrollWheelPlan::Send(b) => assert_eq!(b, b"\x1b[<65;6;4M"),
            other => panic!("下滚 SGR，got {other:?}"),
        }
    }
}

// OSC 通知解析单测见 smelt_plugin_api::model::osc。

#[cfg(test)]
mod search_literal_tests {
    use super::{SearchHit, escape_regex_literal, match_to_viewport_hit};
    use alacritty_terminal::index::{Column, Line, Point};

    #[test]
    fn escapes_regex_metachars_for_literal_search() {
        assert_eq!(escape_regex_literal("a.b*c"), r"a\.b\*c");
        assert_eq!(escape_regex_literal("plain"), "plain");
    }

    #[test]
    fn match_maps_into_viewport_with_offset() {
        // 缓冲 line=-5，offset=5 → 可视第 0 行
        let start = Point::new(Line(-5), Column(3));
        let end = Point::new(Line(-5), Column(7));
        let hit = match_to_viewport_hit(start, end, 5, 80, true).unwrap();
        assert_eq!(
            hit,
            SearchHit {
                row: 0,
                col_start: 3,
                col_end: 7,
                active: true,
            }
        );
        // offset 不够 → 仍在历史上方，不可见
        assert!(match_to_viewport_hit(start, end, 2, 80, false).is_none());
    }
}

/// 读线程到 UI 的整条重绘通路：用假守护（socketpair）走完整的 `Terminal::spawn`，不连真守护。
#[cfg(all(test, unix))]
mod redraw_pipeline_tests {
    use super::*;
    use std::future::Future;
    use std::sync::mpsc;
    use std::task::{Context, Poll, Wake, Waker};

    const EVENT_TIMEOUT: Duration = Duration::from_secs(5);
    /// 不该等锁的调用最多花这么久，比任何一次调度延迟都宽得多。
    const NO_WAIT: Duration = Duration::from_secs(1);

    /// 连上假守护，返回终端和守护那一头。
    fn connect() -> (Terminal, RedrawReceiver, RuntimeStream) {
        let (mut daemon, client) = RuntimeStream::pair().expect("pair 失败");
        // 回执先放进缓冲，spawn 发完请求一读就有。
        writeln!(
            daemon,
            "{}",
            serde_json::json!({ "ok": true, "rows": 5, "cols": 20 })
        )
        .expect("写回执失败");
        let client = Mutex::new(Some(client));
        let connector = move || -> std::io::Result<RuntimeStream> {
            Ok(client.lock().unwrap().take().expect("只该连一次"))
        };
        let mut terminal =
            Terminal::spawn(&connector, 5, 20, None, "redraw-test", None).expect("spawn 失败");
        let redraws = terminal.take_redraw_channel().expect("新终端该有唤醒通道");
        (terminal, redraws, daemon)
    }

    /// 等下一次唤醒；连接已断是 `false`。
    fn next_wake(redraws: &mut RedrawReceiver) -> bool {
        smol::block_on(smol::future::or(
            async { redraws.recv().await.is_some() },
            async {
                smol::Timer::after(EVENT_TIMEOUT).await;
                panic!("没等到重绘唤醒")
            },
        ))
    }

    fn output(redraws: &mut RedrawReceiver, daemon: &mut RuntimeStream, bytes: &[u8]) {
        daemon.write_all(bytes).expect("写输出失败");
        assert!(next_wake(redraws), "连接不该断");
    }

    #[test]
    fn taking_damage_does_not_wait_for_the_parser() {
        let (terminal, mut redraws, mut daemon) = connect();
        output(&mut redraws, &mut daemon, b"x");

        // 替读线程攥着网格：它解析下一批时就是这样。
        let parsing = terminal.term.lock().unwrap();
        let (done, taken) = mpsc::channel();
        thread::scope(|scope| {
            scope.spawn(|| done.send(terminal.take_damage()).unwrap());
            let result = taken.recv_timeout(NO_WAIT);
            drop(parsing);
            assert_eq!(result, Ok(true), "UI 取脏标记时在等解析用的网格锁");
        });
    }

    /// 唤醒被调用时卡住，直到测试放行：相当于读线程在把任务派给主线程的那一下被抢占。
    struct PausedWake {
        entered: mpsc::Sender<()>,
        resume: Mutex<mpsc::Receiver<()>>,
    }

    impl Wake for PausedWake {
        fn wake(self: Arc<Self>) {
            let _ = self.entered.send(());
            let _ = self.resume.lock().unwrap().recv_timeout(EVENT_TIMEOUT);
        }
    }

    #[test]
    fn waking_the_ui_holds_no_lock_the_ui_needs() {
        let (_terminal, mut redraws, mut daemon) = connect();
        let mut recv = Box::pin(redraws.recv());
        let (entered, woken) = mpsc::channel();
        let (resume, paused) = mpsc::channel();
        let waker = Waker::from(Arc::new(PausedWake {
            entered,
            resume: Mutex::new(paused),
        }));
        assert!(
            recv.as_mut()
                .poll(&mut Context::from_waker(&waker))
                .is_pending()
        );

        daemon.write_all(b"x").expect("写输出失败");
        woken.recv_timeout(EVENT_TIMEOUT).expect("读线程没唤醒");

        // 读线程还停在 wake 里，UI 已经被叫醒、来取这次唤醒。
        let (done, polled) = mpsc::channel();
        thread::scope(|scope| {
            scope.spawn(move || {
                let result = recv.as_mut().poll(&mut Context::from_waker(Waker::noop()));
                // `.await` 拿到结果就丢掉这个 future，这一步也算在取唤醒里。
                drop(recv);
                done.send(matches!(result, Poll::Ready(Some(())))).unwrap();
            });
            let result = polled.recv_timeout(NO_WAIT);
            drop(resume);
            assert_eq!(result, Ok(true), "UI 取唤醒时在等读线程放开通知的锁");
        });
    }

    #[test]
    fn output_without_grid_changes_is_not_damage() {
        let (terminal, mut redraws, mut daemon) = connect();
        output(&mut redraws, &mut daemon, b"x");
        assert!(terminal.take_damage());

        output(&mut redraws, &mut daemon, b"\x1b]0;title\x07");
        assert!(!terminal.take_damage(), "只改标题不该重画");

        output(&mut redraws, &mut daemon, b"\x1b[3;4H");
        assert!(terminal.take_damage(), "只移动光标也要重画");
    }

    #[test]
    fn damage_survives_until_taken() {
        let (terminal, mut redraws, mut daemon) = connect();
        output(&mut redraws, &mut daemon, b"x");
        assert!(terminal.take_damage());

        output(&mut redraws, &mut daemon, b"y");
        output(&mut redraws, &mut daemon, b"\x1b]0;title\x07");
        assert!(terminal.take_damage(), "后一批没变，也不能吞掉前一批的变化");
        assert!(!terminal.take_damage(), "取过一次就清掉");
    }

    #[test]
    fn last_output_is_delivered_before_disconnect() {
        let (terminal, mut redraws, mut daemon) = connect();
        daemon.write_all(b"bye").expect("写输出失败");
        daemon.shutdown(Shutdown::Write).expect("断开失败");

        assert!(next_wake(&mut redraws), "断开前的最后一批要先交出来");
        assert!(terminal.take_damage());
        assert!(!next_wake(&mut redraws), "之后报断开");
        assert!(terminal.is_dead(), "报断开时 dead 已经置位，视图据此重连");
    }
}

/// 只在光标那一行、那一格里的变化：alacritty 标的脏区和「什么都没变」一样，要自己分出来。
#[cfg(test)]
mod damage_filter_tests {
    use super::*;
    use alacritty_terminal::event::VoidListener;

    const ROWS: usize = 4;

    /// 先喂 `before`（滚上去 `scrolled` 行），再喂 `batch`：这一批要不要重画。
    fn redraws(before: &str, scrolled: i32, batch: &str) -> bool {
        let size = TermSize {
            rows: ROWS,
            cols: 8,
        };
        let mut term = Term::new(term_config(), &size, VoidListener);
        let mut parser: Processor = Processor::new();
        let mut filter = DamageFilter::default();
        parser.advance(&mut term, before.as_bytes());
        term.scroll_display(Scroll::Delta(scrolled));
        filter.take(&mut term);
        parser.advance(&mut term, batch.as_bytes());
        filter.take(&mut term)
    }

    #[test]
    fn changes_confined_to_the_cursor_are_damage() {
        for (what, before, batch) in [
            ("藏光标", "ab", "\x1b[?25l"),
            ("显示光标", "ab\x1b[?25l", "\x1b[?25h"),
            ("换光标形状", "ab", "\x1b[6 q"),
            ("最后一列写字", "\x1b[1;8H", "Z"),
            ("最后一列只换颜色", "1234567Z\x1b[1;8H", "\x1b[31mZ"),
            ("最后一列擦到行尾", "1234567Q\x1b[1;8H", "\x1b[K"),
            ("写完退回原格", "ab", "Z\x08"),
            ("组合字符晚一批到", "e", "\u{301}"),
        ] {
            assert!(redraws(before, 0, batch), "{what}：该重画");
        }
    }

    #[test]
    fn batches_that_change_nothing_visible_are_not_damage() {
        let history = "1\r\n2\r\n3\r\n4\r\n5\r\n6\x1b[1;2H";
        let cursor_below_view = "1\r\n2\r\n3\r\n4\r\n5\r\n6";
        for (what, before, scrolled, batch) in [
            ("只改标题", "ab", 0, "\x1b]0;title\x07"),
            ("只换后面的颜色", "ab", 0, "\x1b[31m"),
            ("本来就藏着", "ab\x1b[?25l", 0, "\x1b[?25l"),
            ("原样再写一遍", "1234567Z\x1b[1;8H", 0, "Z"),
            ("上滚时只改标题", history, 1, "\x1b]0;title\x07"),
            ("光标滚出了画面", cursor_below_view, 2, "\x1b[?25l"),
        ] {
            assert!(!redraws(before, scrolled, batch), "{what}：不该重画");
        }
    }

    #[test]
    fn cursor_on_a_wide_spacer_at_column_zero_is_survived() {
        // 删掉宽字符前半格，后半格挪到第 0 列：alacritty 的 renderable_content() 在这里会溢出。
        assert!(redraws("中\x1b[H", 0, "\x1b[P"));
    }
}
