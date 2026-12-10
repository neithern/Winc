//! Tinc 单窗口应用状态与完整终端交互逻辑（渲染已拆分至 `crate::view`）。

/// `herdr-core`（`hc`）终端后端集成。
pub mod hc;
/// 轻量级渲染性能采样（由 `TINC_PERF` 环境变量启用）。
mod perf;
/// 旁路高清图片预览浮层状态与解码缓存。
pub mod preview;
/// 设置浮层状态与动作（外观、终端、快捷键、关于）。
pub mod settings;
/// 独立会话状态持久化（`state.json`）。
pub mod state;
/// 终端会话、光标规则与拆分管理。
pub mod terminal;

use std::borrow::Cow;
use std::collections::HashMap;
use std::path::{Path, PathBuf};
use std::sync::{Arc, mpsc};
use std::time::{Duration, Instant};

use cpui_render::{
    Color, Font, FontSet, FontSpec, FontStack, FontSystem, FontWeight, Metrics, Rect, Renderer,
};
use winc_config::{
    Config, OptionAsMeta, TerminalRightClick, ThemeChoice, WindowFrame, resolve_font_list,
};
use winc_editor::TextSearch;
use winc_i18n::t;

/// 窗口内非阻塞确认浮层点确认后要执行的动作。
#[derive(Debug, Clone)]
pub(crate) enum ConfirmAction {
    /// 关闭指定编号的单个终端窗格。
    ClosePane(u16),
    /// 关闭包含指定窗格编号列表的整个标签。
    ClosePanes(Vec<u16>),
    /// 关闭当前窗口。
    CloseWindow,
    /// 确认粘贴多行文本到指定窗格。
    Paste { pane: u16, text: String },
}

/// 确认浮层内可点击的按钮。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum ConfirmHit {
    /// 确认按钮。
    Confirm,
    /// 取消按钮。
    Cancel,
}

/// 窗口内非阻塞确认浮层状态（替代 `NSAlert::runModal`，避免 `winit` 回调重入）。
#[derive(Debug, Clone)]
pub(crate) struct ConfirmDialog {
    /// 标题主句。
    pub title: String,
    /// 辅助说明。
    pub detail: String,
    /// 确认按钮文案。
    pub action_label: String,
    /// 是否为危险操作（关闭运行中终端时用错误色突出）。
    pub destructive: bool,
    /// 确认后执行的动作。
    pub action: ConfirmAction,
    /// 当前悬停按钮。
    pub hover: Option<ConfirmHit>,
    /// 本帧绘制的确认按钮区域。
    pub confirm_rect: Rect,
    /// 本帧绘制的取消按钮区域。
    pub cancel_rect: Rect,
}

impl ConfirmDialog {
    /// 命中测试确认浮层内的按钮。
    pub(crate) fn hit_at(&self, x: f32, y: f32) -> Option<ConfirmHit> {
        if self.confirm_rect.contains(x, y) {
            Some(ConfirmHit::Confirm)
        } else if self.cancel_rect.contains(x, y) {
            Some(ConfirmHit::Cancel)
        } else {
            None
        }
    }
}
use winc_pty::client::{Client, Poll};
use winc_pty::input::{self, Button as TermButton, Key as TermKey, Mods, MouseAction};
use winc_pty::protocol::{
    Event, FromHelper, MAGIC, Modes, ProgramStatus, Size, StatusKind, StatusState,
    Theme as PtyTheme, ToHelper, VERSION,
};
use winit::dpi::{LogicalPosition, LogicalSize};
use winit::event::{ElementState, KeyEvent, MouseButton, MouseScrollDelta};
use winit::keyboard::{Key, KeyCode, ModifiersState, NamedKey, PhysicalKey};
use winit::platform::modifier_supplement::KeyEventExtModifierSupplement;
use winit::window::{CursorIcon, Theme, UserAttentionType, Window};

use crate::field::{TextField, Unit as FieldUnit};
use crate::menu::MenuCommand;
use crate::theme::{
    Palette, TAB_HEIGHT, TERMINAL_FONT, TOP_BAR, TRAFFIC_LIGHTS_END, Themes, ViewFonts,
};
use terminal::{
    Point, SETTLE, Selection, ShellChoice, TabEnd, TermTab, Unit, ViewRow, col_at, insert_pane,
    logical_text, put_group, take_group,
};

/// 供零拷贝挂载的 `winc-app` 子模块（如 `app/terminal/cursor.rs`）和 `crate::view` 统一引用的别名。
pub(crate) type App = TincApp;

/// 供零拷贝挂载的 `winc-app/src/macos/text_input.rs` 派发原生文字事件的最小事件类型。
#[cfg(target_os = "macos")]
pub(crate) enum UserEvent {
    /// 字符面板或输入法在按键外直接插入的文字。
    NativeText(String),
}

/// 系统交由 Tinc 打开的外部目标（本地文件/目录或 `ssh://` 链接）。
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum OpenTarget {
    /// 本地目录、脚本或可执行文件。
    Path(PathBuf),
    /// `ssh://[user@]host[:port]` 远程会话链接。
    SshUrl(String),
}

/// 滚动条状态占位类型（满足 `tab.rs` 字段签名）。
#[derive(Debug, Default)]
pub(crate) struct Scrollbars;

/// 光标闪烁状态（字段名对齐 `winc-app` 供零拷贝挂载的 `grid.rs` 直接访问）。
#[derive(Debug, Clone, Copy)]
pub(crate) struct Blink {
    /// 当前周期内光标是否可见。
    pub(crate) visible: bool,
}

/// 输入法单行输入框组字状态（字段名对齐 `winc-app` 供零拷贝挂载的 `view/fields.rs` 直接访问）。
#[derive(Debug, Default)]
pub(crate) struct ImeState {
    /// 单行输入框（查找、重命名、设置搜索）输入法组字文本。
    pub(crate) field_preedit: String,
}

/// 最近按下的 Option 键侧别（用于 `option_as_meta` 的左右键区分）。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum OptionSide {
    Left,
    Right,
}

/// 待新建的终端会话请求。
#[derive(Debug, Clone)]
pub(crate) struct PendingSpawn {
    pub cwd: Vec<u8>,
    pub split_into: Option<u16>,
    pub shell: Option<(String, Vec<String>)>,
}

/// 终端网格左右与底部留白（逻辑像素）。
const PAD: f32 = 8.0;
/// 网格左侧留给命令块色带的留白（逻辑像素）。
const GUTTER: f32 = 14.0;
/// 拆分窗格之间的分隔线宽度（逻辑像素）。
const DIVIDER: f32 = 1.0;
/// 分隔线两侧可拖动热区（逻辑像素）。
const SPLIT_GRIP: f32 = 4.0;
/// 拆分窗格最小宽度（逻辑像素）。
const PANE_MIN: f32 = 80.0;
/// 默认回滚缓冲行数。
const SCROLLBACK: u32 = 10_000;
/// 单次输入消息上限（1 MiB）。
const INPUT_CHUNK: usize = 1 << 20;
/// 默认最低对比度保护。
const MINIMUM_CONTRAST: f32 = 3.0;
/// 一次最多向辅助进程请求的历史行数。
const REQUEST_LINES: u64 = 10_000;
/// 双击/三击判定最大间隔。
const MULTI_CLICK: Duration = Duration::from_millis(400);
/// 查找条宽度（逻辑像素）。
const FIND_W: f32 = 360.0;
/// 光标闪烁半周期（与 Winc 一致）。
const BLINK: Duration = Duration::from_millis(530);
/// 窗口大小或位置变化后延迟记录的时长（与 Winc `FRAME_SETTLE` 一致，避开 macOS 缩放动画中间帧）。
const FRAME_SETTLE: Duration = Duration::from_millis(500);
/// 按钮悬停工具提示延迟显示时长（与 Winc 一致）。
pub(crate) const TOOLTIP_DELAY: Duration = Duration::from_millis(500);
/// 按钮悬停工具提示淡入淡出时长（与 Winc 一致）。
pub(crate) const TOOLTIP_FADE: Duration = Duration::from_millis(120);

/// 按钮悬停工具提示状态（延迟显示、淡入与离开淡出，与 Winc 一致）。
#[derive(Debug, Default)]
pub(crate) struct TooltipState {
    /// 当前悬停在可提示按钮上的开始时刻。
    pub(crate) since: Option<Instant>,
    /// 是否已越过延迟并进入显示状态。
    pub(crate) shown: bool,
    /// 上一帧记录的正在显示的提示 `(按钮矩形, 文案, 快捷键)`，用于离开时淡出。
    pub(crate) last: Option<(Rect, &'static str, Option<&'static str>)>,
    /// 离开后正在淡出的提示 `(按钮矩形, 文案, 快捷键, 开始淡出时刻)`。
    pub(crate) leaving: Option<(Rect, &'static str, Option<&'static str>, Instant)>,
}

/// 键盘焦点位置。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum Focus {
    /// 终端网格。
    Terminal,
    /// 右上角查找条输入框。
    Find,
    /// 顶栏标签重命名输入框。
    Rename,
    /// 设置浮层左侧搜索框。
    SettingsSearch,
}

/// 顶栏或终端浮层可点击命中项。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum HeaderHit {
    /// 第 `usize` 个标签。
    Tab(usize),
    /// 第 `usize` 个标签的关闭按钮。
    Close(usize),
    /// 新建标签按钮 `+`。
    New,
    /// 顶栏右侧「连接至…」SSH 目标下拉按钮。
    ConnectMenu,
    /// 拆分终端按钮。
    Split,
    /// 查找按钮（放大镜）。
    Find,
    /// 终端退出后的「重新启动」按钮。
    Restart,
    /// 查找条上一处。
    FindPrev,
    /// 查找条下一处。
    FindNext,
    /// 关闭查找条。
    FindClose,
    /// 查找选项：区分大小写 `Aa`。
    FindCase,
    /// 查找选项：全字匹配 `ab`。
    FindWord,
    /// 查找选项：正则表达式 `.*`。
    FindRegex,
    /// 查找条主体。
    FindBar,
    /// 关闭底部浮动错误提示条的按钮。
    DismissError,
}

/// 正在进行的鼠标拖动。
#[derive(Debug, Clone, Copy, PartialEq)]
pub(crate) enum Drag {
    None,
    /// 在终端内拖选文字。
    Select,
    /// 拖动第 `usize` 条拆分分隔线。
    Split(usize),
    /// 拖动右侧滚动条滑块。
    Scrollbar,
    /// 拖动顶栏标签交换顺序。
    Tab {
        /// 当前正在拖动的标签下标。
        index: usize,
        /// 按下鼠标时的水平坐标（用于区分点击与拖动）。
        origin_x: f32,
        /// 鼠标按下位置距标签左沿的偏移。
        grab_offset: f32,
        /// 是否已越过拖动阈值进入拖动状态。
        active: bool,
    },
    /// 终端程序开启了鼠标上报，按住按钮拖动。
    TermMouse(TermButton),
}

/// 向辅助进程请求历史行的用途。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum ReqKind {
    View,
    Copy,
    Find,
    CopyBlockOutput(u32),
}

/// 正在通过 IPC 事件驱动等待窗格状态变化的请求。
struct IpcWaiter {
    pane: u16,
    until: crate::ipc::WaitCondition,
    baseline_block_id: Option<u32>,
    deadline: Instant,
    reply: std::sync::mpsc::Sender<String>,
}

/// 触发 IPC 等待者唤醒的窗格事件类型。
#[derive(Debug, Clone, Copy)]
enum WaitEvent {
    Status,
    Frame,
    Blocks,
    Exited,
    Disconnected,
    Closed,
}

/// 连击状态记录。
#[derive(Debug, Clone, Copy)]
struct Click {
    at: Instant,
    x: f32,
    y: f32,
    count: u8,
}

/// 鼠标按住 `⌘` 悬停的 OSC 8 或纯文本网址链接信息（支持折行多段）。
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct HoveredLink {
    pub tab: u16,
    pub spans: Vec<(u64, usize, usize)>,
    pub uri: String,
}

/// 终端回滚查找状态。
pub(crate) struct TermFind {
    pub tab: u16,
    pub field: TextField,
    pub chunks: Vec<(u64, Vec<(String, bool)>)>,
    pub loaded: bool,
    pub case_sensitive: bool,
    pub whole_word: bool,
    pub regex: bool,
    pub invalid: bool,
    pub matches: Vec<(Point, Point)>,
    pub current: Option<usize>,
}

/// 字体度量缓存。
pub(crate) struct TextMetrics {
    /// 界面字体度量。
    pub ui: Metrics,
    /// 终端等宽字体度量。
    pub terminal: Metrics,
    /// 终端单格宽度（逻辑像素）。
    pub terminal_cell: f32,
}

impl TextMetrics {
    /// 按当前字号计算字体度量。
    pub(crate) fn of(fonts: &FontSystem, sizes: &ViewFonts) -> Self {
        let terminal = fonts.metrics(Font::new(TERMINAL_FONT, sizes.terminal));
        Self {
            ui: fonts.metrics(Font::ui(sizes.ui)),
            terminal,
            terminal_cell: terminal.cell.max(1.0),
        }
    }
}

/// Tinc 单窗口状态：只保留终端主窗口必需字段。
pub struct TincApp {
    /// 窗口编号（由外壳分配，用于 `TINC_WINDOW` 环境变量与 IPC 标识）。
    pub(crate) window_key: u32,
    /// CPUI 渲染器（声明在 `window` 之前，确保析构时先释放渲染层再释放系统窗口）。
    pub renderer: Option<Renderer>,
    /// 系统窗口句柄。
    pub window: Option<Arc<Window>>,
    /// 窗口内非阻塞确认浮层（关闭运行中终端、多行粘贴确认）。
    pub(crate) confirm: Option<ConfirmDialog>,
    /// 字体系统与字形缓存。
    pub font_system: FontSystem,
    /// Tinc 独立用户配置（`config.json`）。
    pub config: Config,
    /// 上次从文件读写时的配置快照（用于增量写回 `config.json`）。
    saved_config: Config,
    /// 共享主题列表（内置 + 用户主题）。
    pub(crate) themes: Arc<Themes>,
    /// 当前系统外观是否为深色。
    system_dark: bool,
    /// 当前配色。
    pub palette: Arc<Palette>,
    /// 字号与行高。
    pub fonts: ViewFonts,
    /// 字体度量。
    pub(crate) metrics: TextMetrics,
    /// 是否需要重绘。
    pub dirty: bool,
    /// 窗口是否持有焦点。
    pub focused: bool,
    /// 窗口渲染逻辑尺寸（已除以 `ui_zoom`，用于界面布局）。
    pub window_size: (f32, f32),
    /// 最近一次稳定记录的窗口逻辑尺寸与位置（不含 `ui_zoom`，对齐 Winc `WindowFrame`）。
    window_frame: Option<WindowFrame>,
    /// 等待窗口大小/位置动画稳定后再记录的截止时刻。
    frame_due: Option<Instant>,
    /// 当前鼠标位置（逻辑像素）。
    pub mouse: (f32, f32),
    /// 当前键盘修饰键状态。
    pub modifiers: ModifiersState,
    /// 最近按下的 Option 键侧别（左/右）。
    option_side: Option<OptionSide>,
    /// 本机探测到的可用 Shell 列表。
    pub(crate) shells: Vec<ShellChoice>,
    /// 当前键盘焦点。
    pub(crate) focus: Focus,
    /// 光标闪烁可见状态。
    pub(crate) blink: Blink,
    /// 下次光标翻转时刻。
    blink_at: Instant,
    /// 拖选超出视口上下边界时的下次自动滚动时刻。
    auto_scroll_at: Option<Instant>,
    /// 终端输入法组字文本。
    pub(crate) preedit: String,
    /// 单行输入框输入法组字状态。
    pub(crate) ime: ImeState,
    /// 输入法组字内光标字节范围。
    pub(crate) preedit_cursor: Option<(usize, usize)>,
    /// 上一帧记录的输入法候选框锚点矩形。
    pub(crate) ime_cursor: Option<Rect>,
    /// 上次提交给系统的候选框锚点。
    last_ime_cursor: Option<Rect>,
    /// 设置浮层状态。
    pub(crate) settings: settings::SettingsUi,
    /// 高清图片预览浮层状态（`tinc preview` 或 `⌘+点击` 本地图片时打开）。
    pub(crate) preview: Option<preview::PreviewUi>,
    /// 顶栏及查找条命中缓存。
    pub(crate) header_hits: Vec<(Rect, HeaderHit)>,
    /// 当前鼠标悬停的顶栏按钮/标签。
    pub(crate) hover: Option<HeaderHit>,
    /// 按钮悬停工具提示状态。
    pub(crate) tooltip: TooltipState,
    /// 当前鼠标悬停的拆分分隔线序号。
    pub(crate) hover_split: Option<usize>,
    /// 当前鼠标悬停的命令块色带序号。
    pub(crate) hover_band: Option<usize>,
    /// 当前鼠标是否悬停在吸顶命令行上。
    pub(crate) hover_sticky: bool,
    /// 当前按住 `⌘` 悬停的链接（OSC 8 或纯文本网址）。
    pub(crate) hover_link: Option<HoveredLink>,
    /// 当前正在进行的拖动。
    pub(crate) drag: Drag,
    /// 标签栏横向滚动量（逻辑像素）。
    pub(crate) tab_scroll: f32,
    /// 标签栏最大横向滚动量（逻辑像素）。
    pub(crate) tab_max_scroll: f32,
    /// 上一帧标签栏可见区域。
    pub(crate) tab_area: Rect,
    /// 上一帧各顶栏标签的绘制矩形（用于拖动排序）。
    pub(crate) tab_rects: Vec<Rect>,
    /// 上次鼠标上报的格子坐标。
    last_mouse_cell: Option<(u16, u16)>,
    /// 连击判定记录。
    last_click: Option<Click>,
    /// 顶栏空白处连击记录（双击缩放）。
    title_click: Option<Instant>,
    /// `winc-pty` 客户端连接。
    pub client: Option<Client>,
    /// `winc-pty` 握手是否完成。
    pub ready: bool,
    /// 辅助进程是否意外退出（展示重启按钮）。
    pub(crate) crashed: bool,
    /// 已打开的终端标签。
    pub(crate) tabs: Vec<TermTab>,
    /// 当前活动标签下标。
    pub active: usize,
    /// 待新建的终端队列。
    pub(crate) pending_spawns: Vec<PendingSpawn>,
    /// 启动待恢复的会话（握手完成后应用）。
    restore_state: Option<state::TincState>,
    /// 正在重命名的标签 `(tab_id, field)`。
    pub(crate) rename: Option<(u16, TextField)>,
    /// 查找条状态。
    pub(crate) find: Option<TermFind>,
    /// 下一个终端编号。
    next_id: u16,
    /// 下一个历史行请求编号。
    next_request: u32,
    /// 尚未返回的历史行请求：`(req_id, tab_id, kind)`。
    requests: Vec<(u32, u16, ReqKind)>,
    /// 正在等待窗格状态/命令完成的事件驱动 IPC 请求。
    ipc_waiters: Vec<IpcWaiter>,
    /// Tinc 独立 `herdr-core` 后端配置（`hc.json`）。
    pub(crate) hc_config: hc::HcConfig,
    /// Tinc 独立交互偏好（`prefs.json`）。
    pub(crate) prefs: settings::TincPrefs,
    /// 待确认的普通左键原地单击位置（用于松开时无拖动则移动命令行光标）。
    pending_click_move: Option<Point>,
    /// 当前环境是否检测到可用的 `hc` 可执行文件。
    pub(crate) hc_available: bool,
    /// 由 `herdr-core` 托管的窗格旁路状态表（按窗格编号索引）。
    hc_panes: HashMap<u16, hc::HcPane>,
    /// 后台 `hc` 任务事件发送端。
    hc_tx: mpsc::Sender<hc::HcEvent>,
    /// 后台 `hc` 任务事件接收端。
    hc_rx: mpsc::Receiver<hc::HcEvent>,
    /// 最近一次 `hc ls --json` 缓存的运行中终端列表，供附加菜单点击索引。
    hc_live_cache: Vec<hc::HcLiveItem>,
    /// 最近一次 `hc machine ls --json` 缓存的远程机器列表，供远端新建菜单点击索引。
    hc_machines_cache: Vec<hc::HcMachine>,
    /// 最近一次从本机 `~/.ssh/config` 扫描出的 SSH 主机缓存，供「连接至…」菜单点击索引。
    ssh_hosts_cache: Vec<String>,
    /// 启动或运行期错误信息。
    pub error: Option<String>,
    /// 非致命错误提示浮条的自动消失时刻。
    error_until: Option<Instant>,
    /// 剪贴板句柄。
    clipboard: Option<arboard::Clipboard>,
    /// 是否已请求关闭窗口。
    pub should_close: bool,
    /// 唤醒辅助进程消息处理的回调。
    wake: Arc<dyn Fn() + Send + Sync>,
    /// 请求外壳新建窗口的回调。
    open_window: Arc<dyn Fn() + Send + Sync>,
    /// 通知外壳配置已变更（广播给其他窗口）。
    notify_config: Arc<dyn Fn() + Send + Sync>,
    /// 通知外壳命令行入口授权安装/卸载已完成。
    #[cfg(target_os = "macos")]
    notify_shell_command: Arc<dyn Fn(crate::shell_command::Done) + Send + Sync>,
    /// 上一次执行 `redraw` 的时刻（用于按显示器刷新率合并连续 PTY 输出帧）。
    last_draw: Option<Instant>,
    /// 延迟到下一个刷新周期触发的 PTY 重绘时刻。
    pty_redraw_at: Option<Instant>,
    /// 按需启用的渲染性能采样器（`TINC_PERF`）。
    perf: Option<perf::PerfStats>,
}

impl TincApp {
    /// 创建一个新的 Tinc 窗口状态。
    #[allow(clippy::too_many_arguments)]
    pub(crate) fn new(
        window_key: u32,
        config: Config,
        themes: Arc<Themes>,
        font_system: FontSystem,
        wake: Arc<dyn Fn() + Send + Sync>,
        open_window: Arc<dyn Fn() + Send + Sync>,
        notify_config: Arc<dyn Fn() + Send + Sync>,
        #[cfg(target_os = "macos")] notify_shell_command: Arc<
            dyn Fn(crate::shell_command::Done) + Send + Sync,
        >,
        restore_state: Option<state::TincState>,
    ) -> Self {
        let fonts = ViewFonts::of(&config);
        let metrics = TextMetrics::of(&font_system, &fonts);
        let dark = config.theme.unwrap_or(ThemeChoice::Auto) != ThemeChoice::Light;
        let palette = palette_for(&config, &themes, dark);
        let window_frame = restore_state.as_ref().and_then(|s| s.window);
        let has_restore = restore_state.as_ref().is_some_and(|s| !s.tabs.is_empty());
        let pending_spawns = if has_restore {
            Vec::new()
        } else {
            vec![PendingSpawn {
                cwd: Vec::new(),
                split_into: None,
                shell: None,
            }]
        };
        let saved_config = config.clone();
        let shells = terminal::detect_local_shells();
        let hc_config = hc::HcConfig::load();
        let hc_available = hc::is_available(&hc_config);
        let (hc_tx, hc_rx) = mpsc::channel();
        Self {
            window_key,
            renderer: None,
            window: None,
            confirm: None,
            font_system,
            config,
            saved_config,
            themes,
            system_dark: true,
            palette,
            fonts,
            metrics,
            dirty: true,
            focused: true,
            window_size: (1024.0, 768.0),
            window_frame,
            frame_due: None,
            mouse: (0.0, 0.0),
            modifiers: ModifiersState::empty(),
            option_side: None,
            shells,
            focus: Focus::Terminal,
            blink: Blink { visible: true },
            blink_at: Instant::now() + BLINK,
            auto_scroll_at: None,
            preedit: String::new(),
            ime: ImeState::default(),
            preedit_cursor: None,
            ime_cursor: None,
            last_ime_cursor: None,
            settings: settings::SettingsUi::default(),
            preview: None,
            header_hits: Vec::new(),
            hover: None,
            tooltip: TooltipState::default(),
            hover_split: None,
            hover_band: None,
            hover_sticky: false,
            hover_link: None,
            drag: Drag::None,
            tab_scroll: 0.0,
            tab_max_scroll: 0.0,
            tab_area: Rect::new(0.0, 0.0, 0.0, 0.0),
            tab_rects: Vec::new(),
            last_mouse_cell: None,
            last_click: None,
            title_click: None,
            client: None,
            ready: false,
            crashed: false,
            tabs: Vec::new(),
            active: 0,
            pending_spawns,
            restore_state,
            rename: None,
            find: None,
            next_id: 0,
            next_request: 0,
            requests: Vec::new(),
            ipc_waiters: Vec::new(),
            hc_config,
            prefs: settings::TincPrefs::load(),
            pending_click_move: None,
            hc_available,
            hc_panes: HashMap::new(),
            hc_tx,
            hc_rx,
            hc_live_cache: Vec::new(),
            hc_machines_cache: Vec::new(),
            ssh_hosts_cache: Vec::new(),
            error: None,
            error_until: None,
            clipboard: arboard::Clipboard::new().ok(),
            should_close: false,
            wake,
            open_window,
            notify_config,
            #[cfg(target_os = "macos")]
            notify_shell_command,
            last_draw: None,
            pty_redraw_at: None,
            perf: perf::PerfStats::from_env(window_key),
        }
    }

    /// 绑定系统窗口并初始化渲染器与 `winc-pty`。
    pub fn attach_window(&mut self, window: Arc<Window>) {
        if let Some(theme) = window.theme() {
            self.apply_system_theme(theme);
        }
        match Renderer::with_font_system(
            window.clone(),
            self.palette.editor_bg,
            self.font_system.clone(),
        ) {
            Ok(mut renderer) => {
                let zoom = f32::from(self.config.ui_zoom.unwrap_or(100)) / 100.0;
                renderer.set_zoom(zoom);
                self.window_size = renderer.logical_size();
                self.renderer = Some(renderer);
            }
            Err(err) => {
                self.error = Some(format!("渲染器初始化失败：{err}"));
            }
        }
        self.window = Some(window);
        self.note_window_frame();
        self.start_helper();
        self.request_redraw();
    }

    /// 窗口移动或改变大小后调用（对齐 Winc `window_frame_changed`）。
    pub fn window_frame_changed(&mut self) {
        if cfg!(windows) {
            self.note_window_frame();
        } else {
            self.frame_due = Some(Instant::now() + FRAME_SETTLE);
        }
    }

    /// 窗口位置变化处理。
    pub fn on_moved(&mut self) {
        self.title_click = None;
        self.window_frame_changed();
    }

    /// 记录窗口当前实际逻辑大小和位置（对齐 Winc `note_window_frame`，不受 `ui_zoom` 影响）。
    fn note_window_frame(&mut self) {
        let Some(window) = &self.window else {
            return;
        };
        if window.is_minimized() == Some(true)
            || window.is_maximized()
            || window.fullscreen().is_some()
        {
            return;
        }
        let inner = window.inner_size();
        let scale = window.scale_factor();
        if f64::from(inner.width) + 1.0 < state::MIN_WIDTH * scale
            || f64::from(inner.height) + 1.0 < state::MIN_HEIGHT * scale
        {
            return;
        }
        let size = inner.to_logical::<f64>(scale);
        let at = window.outer_position().ok();
        self.window_frame = Some(WindowFrame {
            position: at.map(|p| (f64::from(p.x), f64::from(p.y))),
            width: size.width,
            height: size.height,
            scale,
            maximized: false,
        });
    }

    /// 返回窗口此刻应保存的大小、位置与最大化状态（对齐 Winc `window_frame_now`）。
    fn window_frame_now(&mut self) -> Option<WindowFrame> {
        if self.config.restore_window == Some(false) {
            return None;
        }
        if self.frame_due.take().is_some() || self.window_frame.is_none() {
            self.note_window_frame();
        }
        let (window, frame) = (self.window.as_ref()?, self.window_frame?);
        Some(WindowFrame {
            maximized: window.is_maximized(),
            ..frame
        })
    }

    /// 返回当前焦点的输入法组字文本（供零拷贝挂载的 `view/terminal/grid.rs` 使用）。
    pub(crate) fn preedit_at(&self, target: Focus) -> &str {
        if self.focus == target {
            match target {
                Focus::Terminal => self.preedit.as_str(),
                _ => self.ime.field_preedit.as_str(),
            }
        } else {
            ""
        }
    }

    /// 供 `view::editor::preedit_cursor_x` 调用的组字光标字节位置。
    pub(crate) fn preedit_cursor(&self, preedit: &str) -> Option<usize> {
        self.preedit_cursor_byte(preedit)
    }

    /// 返回组字文本内光标所在的有效 UTF-8 字节位置。
    pub(crate) fn preedit_cursor_byte(&self, preedit: &str) -> Option<usize> {
        let (_, end) = self.preedit_cursor?;
        let mut at = end.min(preedit.len());
        while at > 0 && !preedit.is_char_boundary(at) {
            at -= 1;
        }
        Some(at)
    }

    /// 重置光标闪烁周期，使光标立即可见。
    fn reset_blink(&mut self) {
        self.blink.visible = true;
        self.blink_at = Instant::now() + BLINK;
    }

    /// 跟随系统深浅色切换主题。
    pub fn apply_system_theme(&mut self, theme: Theme) {
        self.system_dark = theme == Theme::Dark;
        self.refresh_palette();
    }

    fn refresh_palette(&mut self) {
        let dark = match self.config.theme.unwrap_or(ThemeChoice::Auto) {
            ThemeChoice::Dark => true,
            ThemeChoice::Light => false,
            ThemeChoice::Auto => self.system_dark,
        };
        let next = palette_for(&self.config, &self.themes, dark);
        if self.palette != next {
            self.palette = next;
            if let Some(renderer) = &mut self.renderer {
                renderer.set_background(self.palette.editor_bg);
            }
            if let Some(client) = &self.client {
                client.send(&ToHelper::Theme(pty_theme(&self.palette)));
            }
            self.request_redraw();
        }
    }

    /// 按当前配置重新加载字体系统（有渲染器时就地更新，共用字体的窗口同步生效）。
    fn apply_fonts(&mut self) -> Result<(), String> {
        let fonts = build_font_set(&self.config);
        match &mut self.renderer {
            Some(renderer) => renderer
                .set_fonts(&fonts)
                .map_err(|err| format!("加载字体失败：{err}"))?,
            None => {
                self.font_system =
                    FontSystem::new(&fonts).map_err(|err| format!("加载字体失败：{err}"))?;
            }
        }
        Ok(())
    }

    /// 采用新配置（本窗口修改或从其他窗口同步）。
    pub fn adopt_config(&mut self, config: Config) {
        let fonts_changed = self.config.ui_font != config.ui_font
            || self.config.ui_font_weight != config.ui_font_weight
            || self.config.terminal_font != config.terminal_font
            || self.config.terminal_font_weight != config.terminal_font_weight
            || self.config.editor_font != config.editor_font
            || self.config.editor_font_weight != config.editor_font_weight;
        self.config = config;
        if fonts_changed {
            let _ = self.apply_fonts();
        }
        self.fonts = ViewFonts::of(&self.config);
        self.metrics = TextMetrics::of(&self.font_system, &self.fonts);
        if let Some(renderer) = &mut self.renderer {
            let zoom = f32::from(self.config.ui_zoom.unwrap_or(100)) / 100.0;
            renderer.set_zoom(zoom);
            self.window_size = renderer.logical_size();
        }
        self.refresh_palette();
        self.sync_terminal_sizes();
        self.request_redraw();
    }

    /// 将本窗口的配置变更增量写回 Tinc 独立的 `config.json` 并广播给其他窗口。
    fn save_config(&mut self) {
        if let Some(path) = crate::paths::config_path()
            && let Ok(saved) = self.config.save_to(&path, &self.saved_config)
        {
            self.saved_config = saved.config.clone();
            self.config = saved.config;
        }
        let cfg = self.config.clone();
        self.adopt_config(cfg);
        (self.notify_config)();
    }

    /// 将当前窗口大小/位置、多标签与拆分状态保存到 `state.json`。
    pub fn save_state(&mut self) {
        let window = self.window_frame_now();
        let mut saved_tabs = Vec::new();
        for tab in &self.tabs {
            let panes = tab
                .split_order()
                .into_iter()
                .map(|p| {
                    let hp = self.hc_panes.get(&p.id);
                    let hc_addr = hp.filter(|h| !h.addr.is_empty()).map(|h| h.addr.clone());
                    let hc_attached = hp.is_some_and(|h| h.mode == hc::HcMode::Attached);
                    state::SavedPane {
                        cwd: String::from_utf8_lossy(&p.cwd).into_owned(),
                        share: p.share,
                        hc: hc_addr,
                        hc_attached,
                    }
                })
                .collect();
            saved_tabs.push(state::SavedTab {
                name: tab.name.clone(),
                panes,
                pane_at: tab.pane_at(),
            });
        }
        let snapshot = state::TincState {
            window,
            active: self.active.min(saved_tabs.len().saturating_sub(1)),
            tabs: saved_tabs,
        };
        snapshot.save();
    }

    /// 标记需要重绘并唤醒系统窗口。
    pub fn request_redraw(&mut self) {
        self.request_redraw_with(perf::RedrawCause::Other);
    }

    fn request_redraw_with(&mut self, cause: perf::RedrawCause) {
        let was_dirty = self.dirty;
        if let Some(perf) = &mut self.perf {
            perf.record_request(was_dirty, cause);
        }
        if !matches!(cause, perf::RedrawCause::Pty) {
            self.pty_redraw_at = None;
        }
        if was_dirty {
            return;
        }
        self.dirty = true;
        if let Some(window) = &self.window {
            window.request_redraw();
        }
    }

    /// 按当前显示器刷新率计算目标帧间隔（30–120Hz，未检测到时默认 60Hz）。
    fn frame_interval(&self) -> Duration {
        let mhz = self
            .window
            .as_ref()
            .and_then(|w| w.current_monitor())
            .and_then(|m| m.refresh_rate_millihertz())
            .map(|v| v.clamp(30_000, 120_000));
        match mhz {
            Some(rate) => Duration::from_nanos(1_000_000_000_000 / u64::from(rate)),
            None => Duration::from_micros(16_667),
        }
    }

    /// 按刷新率合并高频 PTY 输出重绘；空闲首帧立即绘制以保持输入零延迟。
    fn schedule_pty_redraw(&mut self) {
        if self.dirty {
            return;
        }
        let now = Instant::now();
        if let Some(last) = self.last_draw {
            let next = last + self.frame_interval();
            if now < next {
                self.pty_redraw_at = Some(self.pty_redraw_at.map_or(next, |cur| cur.min(next)));
                return;
            }
        }
        self.pty_redraw_at = None;
        self.request_redraw_with(perf::RedrawCause::Pty);
    }

    fn is_pane_in_active_tab(&self, id: u16) -> bool {
        self.tabs
            .get(self.active)
            .is_some_and(|t| t.panes().any(|p| p.id == id))
    }

    /// 窗口尺寸变化处理。
    pub fn on_resized(&mut self) {
        self.window_frame_changed();
        if let Some(renderer) = &mut self.renderer {
            renderer.resize();
            self.window_size = renderer.logical_size();
        }
        self.sync_terminal_sizes();
        self.request_redraw();
    }

    /// 按档位（[`settings::ZOOM_STEPS`]）放大或缩小整个窗口（`up` 为 `Some(true)` 时放大，
    /// `Some(false)` 时缩小，`None` 时还原为 100%），改动立即生效并写回配置。
    fn step_zoom(&mut self, up: Option<bool>) {
        let current = self.config.ui_zoom.unwrap_or(100);
        let next = match up {
            Some(true) => settings::ZOOM_STEPS.into_iter().find(|&zoom| zoom > current),
            Some(false) => settings::ZOOM_STEPS
                .into_iter()
                .rev()
                .find(|&zoom| zoom < current),
            None => Some(100),
        };
        let Some(next) = next else {
            return;
        };
        if next == current {
            return;
        }
        self.config.ui_zoom = (next != 100).then_some(next);
        self.save_config();
    }

    /// 启动 `winc-pty` 辅助进程。
    pub fn start_helper(&mut self) {
        if self.client.is_some() {
            return;
        }
        let Some(path) = helper_path() else {
            self.error = Some(
                "未找到 winc-pty（请先构建 winc-pty 或设置环境变量 WINC_PTY）".to_owned(),
            );
            return;
        };
        let wake = Arc::clone(&self.wake);
        match Client::start(&path, move || wake()) {
            Ok(client) => {
                client.send(&ToHelper::Theme(pty_theme(&self.palette)));
                self.client = Some(client);
                self.crashed = false;
                self.error = None;
            }
            Err(err) => {
                self.error = Some(format!("启动 winc-pty 失败：{err}"));
            }
        }
    }

    /// 收取辅助进程发来的全部待处理消息。
    pub fn poll_terminal(&mut self) {
        let mut changed = false;
        loop {
            let Some(client) = &self.client else {
                break;
            };
            match client.poll() {
                Poll::Message(msg) => {
                    if self.perf.is_some()
                        && let Some((tab_id, is_frame)) = pty_msg_meta(&msg)
                    {
                        let is_active = self.is_pane_in_active_tab(tab_id);
                        if let Some(perf) = &mut self.perf {
                            perf.record_pty_msg(is_frame, is_active);
                        }
                    }
                    if self.handle_message(msg) {
                        changed = true;
                    }
                }
                Poll::Empty => break,
                Poll::Closed => {
                    self.client = None;
                    self.ready = false;
                    self.crashed = true;
                    changed = true;
                    break;
                }
            }
        }
        if self.poll_hc_events() {
            changed = true;
        }
        if changed {
            self.schedule_pty_redraw();
        }
    }

    /// 处理单条辅助进程消息；仅当消息影响当前可见界面或顶栏展示时返回 `true`。
    fn handle_message(&mut self, msg: FromHelper) -> bool {
        match msg {
            FromHelper::Hello { magic, version, .. } => {
                if magic == MAGIC && version == VERSION {
                    self.ready = true;
                    self.crashed = false;
                    self.restore_session_tabs();
                    self.flush_spawns();
                } else {
                    self.client = None;
                    self.error = Some("winc-pty 协议版本不匹配".to_owned());
                }
                true
            }
            FromHelper::Frame { tab: id, frame } => {
                let active = self.is_pane_in_active_tab(id);
                if let Some(tab) = self.pane_by_id_mut(id) {
                    tab.apply(frame);
                    if let Some(blocks) = tab.early_blocks.take() {
                        tab.set_blocks(blocks);
                    }
                    tab.credit_due = true;
                }
                if active {
                    self.fetch_missing_history();
                }
                self.notify_ipc_waiters(id, WaitEvent::Frame);
                active
            }
            FromHelper::History {
                tab: id,
                id: req_id,
                start,
                lines,
                more,
            } => {
                let kind = self
                    .requests
                    .iter()
                    .position(|&(r, _, _)| r == req_id)
                    .map(|pos| {
                        if more {
                            self.requests[pos].2
                        } else {
                            self.requests.remove(pos).2
                        }
                    });
                match kind {
                    Some(ReqKind::Find) => {
                        if let Some(find) = self.find.as_mut().filter(|f| f.tab == id) {
                            let chunk: Vec<(String, bool)> = lines
                                .iter()
                                .map(|l| (logical_text(l).to_owned(), l.wrapped))
                                .collect();
                            find.chunks.push((start, chunk));
                            if !more {
                                find.loaded = true;
                                self.recompute_find();
                                return true;
                            }
                        }
                        false
                    }
                    Some(ReqKind::Copy) => {
                        if let Some(tab) = self.pane_by_id_mut(id) {
                            tab.store_history(start, lines);
                        }
                        let still_waiting = self
                            .requests
                            .iter()
                            .any(|&(_, t, k)| t == id && k == ReqKind::Copy);
                        if !still_waiting
                            && let Some(text) = self
                                .pane_by_id_mut(id)
                                .and_then(|tab| tab.selected_text_lossy())
                            && let Some(cb) = &mut self.clipboard
                        {
                            let _ = cb.set_text(text);
                        }
                        false
                    }
                    Some(ReqKind::CopyBlockOutput(block_id)) => {
                        if let Some(tab) = self.pane_by_id_mut(id) {
                            tab.store_history(start, lines);
                        }
                        let still_waiting = self.requests.iter().any(|&(_, t, k)| {
                            t == id && k == ReqKind::CopyBlockOutput(block_id)
                        });
                        if !still_waiting {
                            self.finish_copy_block_output(id, block_id);
                        }
                        false
                    }
                    _ => {
                        if let Some(tab) = self.pane_by_id_mut(id) {
                            tab.store_history(start, lines);
                        }
                        self.is_pane_in_active_tab(id)
                    }
                }
            }
            FromHelper::Event { tab: id, event } => match event {
                Event::Title(title) => {
                    if let Some(tab) = self.pane_by_id_mut(id)
                        && tab.title != title
                    {
                        tab.title = title;
                        true
                    } else {
                        false
                    }
                }
                Event::Cwd(path) => {
                    if let Some(tab) = self.pane_by_id_mut(id)
                        && tab.cwd != path
                    {
                        tab.cwd = path;
                        tab.name.is_empty() && tab.title.is_empty()
                    } else {
                        false
                    }
                }
                Event::Clipboard(text) => {
                    if let Some(cb) = &mut self.clipboard {
                        let _ = cb.set_text(text);
                    }
                    false
                }
                Event::Link(link, uri) => {
                    if let Some(tab) = self.pane_by_id_mut(id) {
                        tab.set_link(link, uri);
                    }
                    false
                }
                Event::Status(status) => {
                    let is_viewed = self.is_pane_viewed(id);
                    let notify = status.as_ref().is_some_and(|s| {
                        matches!(
                            s.state,
                            StatusState::Blocked | StatusState::Error | StatusState::Done
                        )
                    });
                    let mut changed = false;
                    let mut tab_label = String::new();
                    if let Some(tab) = self.pane_by_id_mut(id) {
                        changed = tab.status != status;
                        tab.status = status.clone();
                        tab_label = tab.label().to_owned();
                        if notify && !is_viewed {
                            tab.status_seen = false;
                        }
                    }
                    if notify && !self.focused {
                        self.request_attention();
                    }
                    #[cfg(target_os = "macos")]
                    if notify
                        && changed
                        && (!self.focused || !is_viewed)
                        && let Some(s) = status.as_ref()
                    {
                        let title = s
                            .app
                            .as_deref()
                            .filter(|v| !v.is_empty())
                            .unwrap_or(if tab_label.is_empty() { "Tinc" } else { &tab_label });
                        let subtitle = s.title.as_deref().unwrap_or("");
                        let default_body = match (s.state, s.kind) {
                            (StatusState::Blocked, Some(StatusKind::Permission)) => "等待你批准操作",
                            (StatusState::Blocked, Some(StatusKind::Question)) => "等待你回答问题",
                            (StatusState::Blocked, Some(StatusKind::Auth)) => "需要登录或验证凭据",
                            (StatusState::Blocked, None) => "等待你的处理",
                            (StatusState::Error, _) => "任务执行出错",
                            (StatusState::Done, _) => "任务已完成",
                            _ => "",
                        };
                        let body = s
                            .msg
                            .as_deref()
                            .filter(|v| !v.is_empty())
                            .unwrap_or(default_body);
                        crate::macos::post_notification(title, subtitle, body);
                    }
                    self.notify_ipc_waiters(id, WaitEvent::Status);
                    changed
                }
                Event::Bell => {
                    if !self.focused {
                        self.request_attention();
                    }
                    false
                }
                Event::Notify { title, body } => {
                    if !self.focused {
                        self.request_attention();
                    }
                    #[cfg(target_os = "macos")]
                    if !self.focused || !self.is_pane_viewed(id) {
                        let fallback = self
                            .pane_by_id_mut(id)
                            .map(|t| t.label().to_owned())
                            .unwrap_or_else(|| "Tinc".to_owned());
                        let display_title = if title.is_empty() {
                            fallback.as_str()
                        } else {
                            title.as_str()
                        };
                        crate::macos::post_notification(display_title, "", &body);
                    }
                    false
                }
                Event::Open { .. } | Event::Command(_) => false,
            },
            FromHelper::Blocks {
                tab: id,
                blocks,
                early,
            } => {
                if early {
                    if let Some(tab) = self.pane_by_id_mut(id) {
                        tab.early_blocks = Some(blocks);
                    }
                    return false;
                }
                let is_active = self.is_pane_in_active_tab(id);
                let is_viewed = self.is_pane_viewed(id);
                let mut notify_attention = false;
                let mut unseen_changed = false;
                if let Some(tab) = self.pane_by_id_mut(id) {
                    let prev_last = tab.blocks.last().map(|b| (b.id, b.exit));
                    let new_done = blocks.last().and_then(|b| {
                        let exit = b.exit?;
                        if prev_last == Some((b.id, Some(exit))) {
                            return None;
                        }
                        let long_or_failed = exit != 0 || b.duration.is_some_and(|ms| ms >= 10_000);
                        long_or_failed.then_some(exit != 0)
                    });
                    tab.set_blocks(blocks);
                    if let Some(failed) = new_done {
                        if !is_viewed {
                            tab.unseen = Some(failed);
                            unseen_changed = true;
                        }
                        if !self.focused {
                            notify_attention = true;
                        }
                    }
                }
                if notify_attention {
                    self.request_attention();
                }
                self.notify_ipc_waiters(id, WaitEvent::Blocks);
                is_active || unseen_changed
            }
            FromHelper::Process { tab: id, name } => {
                if let Some(tab) = self.pane_by_id_mut(id)
                    && tab.process != name
                {
                    tab.process = name;
                    true
                } else {
                    false
                }
            }
            FromHelper::Exited { tab: id, code } => {
                if self
                    .hc_panes
                    .get(&id)
                    .is_some_and(|hp| !hp.starting && !hp.addr.is_empty())
                {
                    self.on_hc_attach_exited(id);
                    return false;
                }
                if let Some(tab) = self.pane_by_id_mut(id) {
                    tab.ended = Some(TabEnd::Exited(code));
                }
                self.notify_ipc_waiters(id, WaitEvent::Exited);
                if code == 0 {
                    self.close_pane_by_id(id);
                }
                true
            }
            FromHelper::Disconnected { tab: id } => {
                if let Some(tab) = self.pane_by_id_mut(id) {
                    tab.ended = Some(TabEnd::Disconnected);
                }
                self.notify_ipc_waiters(id, WaitEvent::Disconnected);
                true
            }
            FromHelper::Failed {
                tab: id,
                program,
                error,
                ..
            } => {
                self.close_pane_by_id(id);
                self.error = Some(format!("启动 {program} 失败：{error}"));
                true
            }
        }
    }

    fn is_pane_viewed(&self, id: u16) -> bool {
        self.focused
            && self
                .tabs
                .get(self.active)
                .is_some_and(|t| t.panes().any(|p| p.id == id))
    }

    fn request_attention(&self) {
        if !self.focused
            && let Some(window) = &self.window
        {
            window.request_user_attention(Some(UserAttentionType::Informational));
        }
    }

    /// 解析启动新终端时使用的 `(program, args)`（优先显式选择，其次 `config.terminal_shell`）。
    fn spawn_shell(
        &self,
        explicit: Option<(String, Vec<String>)>,
    ) -> (Option<Vec<u8>>, Vec<Vec<u8>>) {
        if let Some((prog, args)) = explicit {
            return (
                Some(prog.into_bytes()),
                args.into_iter().map(String::into_bytes).collect(),
            );
        }
        if let Some(cmd) = self.config.terminal_shell.as_deref()
            && let Some((prog, args)) = terminal::command_words(cmd)
        {
            return (
                Some(prog.into_bytes()),
                args.into_iter().map(String::into_bytes).collect(),
            );
        }
        (None, Vec::new())
    }

    /// 重新启动当前已退出或断开的终端窗格（或重启已退出的辅助进程）。
    pub fn restart_active_tab(&mut self) {
        if self.crashed {
            let cwd = self
                .tabs
                .get(self.active)
                .map(|t| t.cwd.clone())
                .unwrap_or_default();
            self.tabs.clear();
            self.active = 0;
            self.pending_spawns.push(PendingSpawn {
                cwd,
                split_into: None,
                shell: None,
            });
            self.start_helper();
            self.flush_spawns();
            self.request_redraw();
            return;
        }
        let Some(tab) = self.tabs.get(self.active) else {
            return;
        };
        if tab.ended.is_none() {
            return;
        }
        let old_id = tab.id;
        let cwd = tab.cwd.clone();
        let name = tab.name.clone();
        let saved_shell = tab.shell.clone();
        let size = tab.size;
        let scrollback = self.config.terminal_scrollback.unwrap_or(SCROLLBACK);
        let integration = integration_dir(&self.config);
        let explicit = saved_shell.as_deref().and_then(terminal::command_words);
        let (program, args) = self.spawn_shell(explicit);
        self.next_id = self.next_id.wrapping_add(1);
        let new_id = self.next_id;
        let env = local_env(&self.config, self.window_key, new_id);
        if let Some(client) = &self.client {
            client.send(&ToHelper::Close { tab: old_id });
            client.send(&ToHelper::Spawn {
                tab: new_id,
                program,
                args,
                login: !cfg!(windows),
                cwd: cwd.clone(),
                env,
                scrollback,
                size,
                integration,
                banner: Vec::new(),
                replay: Vec::new(),
                record: None,
            });
        }
        let mut fresh = TermTab::new(new_id, size);
        fresh.cwd = cwd;
        fresh.name = name;
        fresh.shell = saved_shell;
        let (mut all, at) = take_group(&mut self.tabs, self.active);
        if let Some(slot) = all.get_mut(at) {
            fresh.share = slot.share;
            *slot = fresh;
        }
        put_group(&mut self.tabs, self.active, all, at);
        self.requests.retain(|&(_, tid, _)| tid != old_id);
        self.request_redraw();
    }

    /// 新建一个终端标签。
    pub fn new_tab(&mut self, cwd: Vec<u8>) {
        self.new_tab_with_shell(cwd, None);
    }

    /// 使用指定 Shell 新建一个终端标签。
    pub fn new_tab_with_shell(&mut self, cwd: Vec<u8>, shell: Option<(String, Vec<String>)>) {
        self.finish_rename(true);
        self.pending_spawns.push(PendingSpawn {
            cwd,
            split_into: None,
            shell,
        });
        self.start_helper();
        self.flush_spawns();
        self.request_redraw();
    }

    /// 打开系统转交的目录、脚本或 `ssh://` 链接（访达「打开方式」、拖到程序坞或「在 Tinc 中打开」服务）。
    ///
    /// - 目录：在该目录打开新终端标签；
    /// - 可执行文件或脚本：在其所在目录直接运行（不可执行文件则在其所在目录打开默认 Shell）；
    /// - `ssh://` 链接：解析主机、用户名与端口后在新标签启动 `ssh` 会话。
    pub fn open_targets(&mut self, targets: &[OpenTarget]) {
        for target in targets {
            match target {
                OpenTarget::Path(path) => {
                    if path.is_dir() {
                        self.new_tab(os_bytes(path.as_os_str()));
                        continue;
                    }
                    if path.is_file() {
                        let cwd = path
                            .parent()
                            .map(|dir| os_bytes(dir.as_os_str()))
                            .unwrap_or_default();
                        let is_exec = {
                            #[cfg(unix)]
                            {
                                use std::os::unix::fs::PermissionsExt;
                                path.metadata()
                                    .is_ok_and(|m| m.permissions().mode() & 0o111 != 0)
                            }
                            #[cfg(not(unix))]
                            {
                                false
                            }
                        };
                        if is_exec {
                            self.new_tab_with_shell(
                                cwd,
                                Some((path.to_string_lossy().into_owned(), Vec::new())),
                            );
                        } else {
                            self.new_tab(cwd);
                        }
                    }
                }
                OpenTarget::SshUrl(url) => {
                    if let Some(spec) = parse_ssh_url_spec(url) {
                        if self.use_hc_backend() {
                            self.open_hc_ssh_url(spec);
                        } else {
                            self.new_tab_with_shell(
                                Vec::new(),
                                Some(("ssh".to_owned(), spec.ssh_args)),
                            );
                        }
                    }
                }
            }
        }
        if let Some(window) = &self.window {
            window.focus_window();
        }
    }

    /// 拆分当前标签（左右分屏）。
    pub fn split_active_tab(&mut self) {
        self.finish_rename(true);
        let Some(tab) = self.tabs.get(self.active) else {
            self.new_tab(Vec::new());
            return;
        };
        let (id, cwd) = (tab.id, tab.cwd.clone());
        self.pending_spawns.push(PendingSpawn {
            cwd,
            split_into: Some(id),
            shell: None,
        });
        self.start_helper();
        self.flush_spawns();
        self.request_redraw();
    }

    /// 打开窗口内非阻塞确认浮层（替代 `NSAlert::runModal`，避免 `winit` 回调重入）。
    fn open_confirm(
        &mut self,
        title: String,
        detail: String,
        action_label: String,
        destructive: bool,
        action: ConfirmAction,
    ) {
        self.dismiss_tooltip();
        self.confirm = Some(ConfirmDialog {
            title,
            detail,
            action_label,
            destructive,
            action,
            hover: None,
            confirm_rect: Rect::new(0.0, 0.0, 0.0, 0.0),
            cancel_rect: Rect::new(0.0, 0.0, 0.0, 0.0),
        });
        self.update_cursor_icon();
        self.request_redraw();
    }

    /// 取消并关闭当前确认浮层。
    fn dismiss_confirm(&mut self) {
        if self.confirm.take().is_some() {
            self.update_cursor_icon();
            self.request_redraw();
        }
    }

    /// 确认并执行当前确认浮层挂起的动作。
    fn accept_confirm(&mut self) {
        let Some(dialog) = self.confirm.take() else {
            return;
        };
        self.update_cursor_icon();
        self.request_redraw();
        match dialog.action {
            ConfirmAction::ClosePane(id) => self.close_pane_by_id(id),
            ConfirmAction::ClosePanes(ids) => {
                for id in ids {
                    self.close_pane_by_id(id);
                }
            }
            ConfirmAction::CloseWindow => {
                self.save_state();
                self.should_close = true;
            }
            ConfirmAction::Paste { pane, text } => {
                if let Some(modes) = self
                    .tabs
                    .iter()
                    .flat_map(|t| t.panes())
                    .find(|p| p.id == pane)
                    .map(|p| p.modes)
                {
                    let mut bytes = Vec::new();
                    input::paste(&text, modes, &mut bytes);
                    if !bytes.is_empty()
                        && let Some(client) = &self.client
                    {
                        let mut rest = bytes.len() as u64;
                        for chunk in bytes.chunks(INPUT_CHUNK) {
                            rest -= chunk.len() as u64;
                            client.send(&ToHelper::Input {
                                tab: pane,
                                bytes: chunk.to_vec(),
                                rest,
                            });
                        }
                    }
                }
            }
        }
    }

    /// 请求关闭当前窗口；若仍有程序在运行且启用了关闭前确认，则弹出窗口内确认浮层。
    pub fn request_close_window(&mut self) {
        // `herdr-core` 托管的窗格在关闭窗口时仅断开 `hc attach`，进程会在后台继续运行，
        // 因此关闭窗口时不需要对这类窗格弹出强杀确认。
        let busy: Vec<&str> = self
            .tabs
            .iter()
            .flat_map(|t| t.panes())
            .filter(|p| !self.hc_panes.contains_key(&p.id))
            .filter_map(|p| p.busy())
            .collect();
        if !busy.is_empty() && self.config.terminal_confirm_close != Some(false) {
            let title = if busy.len() == 1 {
                t!("terminal-close-window-confirm-one", name = busy[0])
            } else {
                t!("terminal-close-window-confirm-many", count = busy.len())
            };
            self.open_confirm(
                title,
                t!("terminal-close-window-confirm-detail").to_owned(),
                t!("cmd-close-window").to_owned(),
                true,
                ConfirmAction::CloseWindow,
            );
            return;
        }
        self.save_state();
        self.should_close = true;
    }

    /// 关闭当前活动终端窗格；若为标签内最后一个窗格则关闭整个标签。
    pub fn close_active_pane(&mut self) {
        let Some(tab) = self.tabs.get(self.active) else {
            self.should_close = true;
            return;
        };
        let id = tab.id;
        if self.config.terminal_confirm_close != Some(false)
            && let Some(name) = tab.busy()
        {
            let title = t!("terminal-close-confirm", name = name);
            self.open_confirm(
                title,
                t!("terminal-close-confirm-detail").to_owned(),
                t!("common-close").to_owned(),
                true,
                ConfirmAction::ClosePane(id),
            );
            return;
        }
        self.close_pane_by_id(id);
    }

    /// 关闭第 `index` 个标签及其所有拆分窗格。
    pub fn close_tab(&mut self, index: usize) {
        let Some(tab) = self.tabs.get(index) else {
            return;
        };
        let ids: Vec<u16> = tab.panes().map(|p| p.id).collect();
        let busy: Vec<&str> = tab.panes().filter_map(|p| p.busy()).collect();
        if !busy.is_empty() && self.config.terminal_confirm_close != Some(false) {
            let title = t!("terminal-close-confirm", name = busy.join(", "));
            self.open_confirm(
                title,
                t!("terminal-close-confirm-detail").to_owned(),
                t!("common-close").to_owned(),
                true,
                ConfirmAction::ClosePanes(ids),
            );
            return;
        }
        for id in ids {
            self.close_pane_by_id(id);
        }
    }

    fn close_pane_by_id(&mut self, id: u16) {
        let Some(index) = self
            .tabs
            .iter()
            .position(|t| t.panes().any(|pane| pane.id == id))
        else {
            return;
        };
        if let Some(hp) = self.hc_panes.remove(&id)
            && hp.mode == hc::HcMode::Owned
            && !hp.addr.is_empty()
        {
            hc::spawn_kill(self.hc_config.clone(), hp.addr);
        }
        if let Some(client) = &self.client {
            client.send(&ToHelper::Close { tab: id });
        }
        let (mut all, at) = take_group(&mut self.tabs, index);
        if let Some(pos) = all.iter().position(|t| t.id == id) {
            all.remove(pos);
            if all.is_empty() {
                if self.active >= self.tabs.len() {
                    self.active = self.tabs.len().saturating_sub(1);
                }
            } else {
                let next_at = if pos < at {
                    at - 1
                } else {
                    at.min(all.len() - 1)
                };
                put_group(&mut self.tabs, index, all, next_at);
            }
        }
        self.requests.retain(|&(_, tab_id, _)| tab_id != id);
        self.notify_ipc_waiters(id, WaitEvent::Closed);
        if self.find.as_ref().is_some_and(|f| f.tab == id) {
            self.close_find();
        }
        if self.rename.as_ref().is_some_and(|(tid, _)| *tid == id) {
            self.rename = None;
            if self.focus == Focus::Rename {
                self.focus = Focus::Terminal;
            }
        }
        if self.tabs.is_empty() && self.pending_spawns.is_empty() {
            self.client = None;
            self.ready = false;
            self.should_close = true;
        } else {
            self.sync_terminal_sizes();
        }
        self.request_redraw();
    }

    /// 切换活动标签。
    pub fn activate_tab(&mut self, index: usize) {
        if index < self.tabs.len() {
            self.finish_rename(true);
            self.active = index;
            self.tabs[index].mark_seen();
            if self
                .find
                .as_ref()
                .is_some_and(|f| f.tab != self.tabs[index].id)
            {
                self.close_find();
            }
            self.sync_terminal_sizes();
            self.send_visible_credits();
            self.request_redraw();
        }
    }

    /// 循环切换标签。
    pub fn cycle_tab(&mut self, forward: bool) {
        let n = self.tabs.len();
        if n > 1 {
            let next = if forward {
                (self.active + 1) % n
            } else {
                (self.active + n - 1) % n
            };
            self.activate_tab(next);
        }
    }

    /// 在当前标签的拆分窗格间切换焦点。
    pub fn cycle_pane(&mut self, forward: bool) {
        let Some(tab) = self.tabs.get(self.active) else {
            return;
        };
        let n = tab.pane_count();
        if n < 2 {
            return;
        }
        let at = tab.pane_at();
        let next = if forward {
            (at + 1) % n
        } else {
            (at + n - 1) % n
        };
        self.focus_pane(next);
    }

    /// 将当前标签的第 `at` 个窗格切为前台。
    pub fn focus_pane(&mut self, at: usize) {
        let Some(tab) = self.tabs.get(self.active) else {
            return;
        };
        if at >= tab.pane_count() || at == tab.pane_at() {
            return;
        }
        let (all, _) = take_group(&mut self.tabs, self.active);
        put_group(&mut self.tabs, self.active, all, at);
        self.request_redraw();
    }

    /// 开始重命名第 `index` 个标签。
    fn start_rename(&mut self, index: usize) {
        let Some(tab) = self.tabs.get(index) else {
            return;
        };
        let mut field = TextField::default();
        field.set_text(tab.label());
        field.select_all();
        self.rename = Some((tab.id, field));
        self.ime.field_preedit.clear();
        self.focus = Focus::Rename;
        self.reset_blink();
        self.request_redraw();
    }

    /// 结束标签重命名（`commit` 为真时应用新名字）。
    fn finish_rename(&mut self, commit: bool) {
        let Some((id, field)) = self.rename.take() else {
            return;
        };
        if commit && let Some(tab) = self.pane_by_id_mut(id) {
            let name = field.text().trim();
            if !tab.name.is_empty() || name != tab.label() {
                tab.name = name.to_owned();
            }
        }
        self.ime.field_preedit.clear();
        if self.focus == Focus::Rename {
            self.focus = Focus::Terminal;
        }
        self.request_redraw();
    }

    /// 打开查找条（`⌘F`）。
    fn open_find(&mut self) {
        let Some(tab) = self.tabs.get(self.active) else {
            return;
        };
        let (id, history) = (tab.id, tab.history);
        if self.find.as_ref().is_none_or(|f| f.tab != id) {
            let loaded = history.0 >= history.1;
            self.find = Some(TermFind {
                tab: id,
                field: TextField::default(),
                chunks: Vec::new(),
                loaded,
                case_sensitive: false,
                whole_word: false,
                regex: false,
                invalid: false,
                matches: Vec::new(),
                current: None,
            });
            if !loaded {
                self.request_history(id, history, ReqKind::Find);
            }
        }
        if let Some(find) = &mut self.find {
            find.field.select_all();
        }
        self.ime.field_preedit.clear();
        self.focus = Focus::Find;
        self.reset_blink();
        self.recompute_find();
        self.request_redraw();
    }

    /// 关闭查找条。
    fn close_find(&mut self) {
        self.find = None;
        self.ime.field_preedit.clear();
        self.requests.retain(|r| r.2 != ReqKind::Find);
        if self.focus == Focus::Find {
            self.focus = Focus::Terminal;
        }
        self.request_redraw();
    }

    /// 重新计算查找条的全部匹配。
    fn recompute_find(&mut self) {
        let Some(find) = &mut self.find else {
            return;
        };
        let query = find.field.text();
        find.matches.clear();
        find.current = None;
        find.invalid = false;
        if query.is_empty() {
            return;
        }
        let matcher = match TextSearch::new(
            query,
            find.case_sensitive,
            find.whole_word,
            find.regex,
        ) {
            Ok(m) => m,
            Err(_) => {
                find.invalid = true;
                return;
            }
        };
        let Some(tab) = self.tabs.iter().find(|t| t.id == find.tab) else {
            return;
        };
        for (start, chunk) in &find.chunks {
            for (offset, (text, _)) in chunk.iter().enumerate() {
                let line = start + offset as u64;
                if line < tab.history.0 || line >= tab.history.1 {
                    continue;
                }
                for (a, b) in matcher.find_all(text) {
                    find.matches.push((
                        Point {
                            line,
                            col: col_at(text, a),
                        },
                        Point {
                            line,
                            col: col_at(text, b),
                        },
                    ));
                }
            }
        }
        for (r, row) in tab.rows.iter().enumerate() {
            let line = tab.history.1 + r as u64;
            let text = logical_text(row);
            for (a, b) in matcher.find_all(text) {
                find.matches.push((
                    Point {
                        line,
                        col: col_at(text, a),
                    },
                    Point {
                        line,
                        col: col_at(text, b),
                    },
                ));
            }
        }
        if !find.matches.is_empty() {
            find.current = Some(find.matches.len() - 1);
            self.reveal_find_match();
        }
    }

    /// 切换上一处（`older`）或下一处匹配。
    fn step_find(&mut self, older: bool) {
        let Some(find) = &mut self.find else {
            return;
        };
        let n = find.matches.len();
        if n == 0 {
            return;
        }
        find.current = Some(match find.current {
            Some(i) if older => (i + n - 1) % n,
            Some(i) => (i + 1) % n,
            None => n - 1,
        });
        self.reveal_find_match();
    }

    fn reveal_find_match(&mut self) {
        let Some((tab_id, start, end)) = self.find.as_ref().and_then(|f| {
            let (s, e) = f.current.and_then(|i| f.matches.get(i)).copied()?;
            Some((f.tab, s, e))
        }) else {
            return;
        };
        if let Some(tab) = self.pane_by_id_mut(tab_id) {
            tab.selection = Some(Selection {
                anchor: start,
                head: end,
                unit: Unit::Char,
            });
            tab.reveal(start.line);
        }
        self.fetch_missing_history();
        self.request_redraw();
    }

    /// 在命令块之间跳转（`⌘↑` / `⌘↓`）。
    fn jump_block(&mut self, older: bool) {
        let Some(tab) = self.tabs.get_mut(self.active) else {
            return;
        };
        if tab.blocks.is_empty() {
            return;
        }
        let target = if let Some(cur) = tab.jump
            && let Some(pos) = tab.blocks.iter().position(|b| b.id == cur)
        {
            if older {
                pos.checked_sub(1)
            } else if pos + 1 < tab.blocks.len() {
                Some(pos + 1)
            } else {
                None
            }
        } else if older {
            tab.blocks.len().checked_sub(1)
        } else {
            Some(0)
        };
        if let Some(idx) = target {
            let block = &tab.blocks[idx];
            tab.jump = Some(block.id);
            tab.reveal(block.command);
            self.fetch_missing_history();
            self.request_redraw();
        }
    }

    fn restore_session_tabs(&mut self) {
        let Some(saved) = self.restore_state.take() else {
            return;
        };
        if saved.tabs.is_empty() || !self.ready || self.client.is_none() {
            return;
        }
        let scrollback = self.config.terminal_scrollback.unwrap_or(SCROLLBACK);
        let integration = integration_dir(&self.config);
        let (program, args) = self.spawn_shell(None);
        let size = self.default_grid_size();
        let hc_ready = hc::is_available(&self.hc_config);
        self.hc_available = hc_ready;
        for saved_tab in saved.tabs {
            let mut panes = Vec::new();
            for saved_pane in saved_tab.panes {
                self.next_id = self.next_id.wrapping_add(1);
                let id = self.next_id;
                let cwd_str = saved_pane.cwd;
                let cwd = cwd_str.clone().into_bytes();
                if let Some(addr) = saved_pane.hc
                    && hc_ready
                {
                    let mode = if saved_pane.hc_attached {
                        hc::HcMode::Attached
                    } else {
                        hc::HcMode::Owned
                    };
                    self.hc_panes
                        .insert(id, hc::HcPane::restoring(addr.clone(), mode));
                    hc::spawn_restore_check(
                        self.hc_config.clone(),
                        id,
                        addr,
                        cwd_str,
                        self.hc_tx.clone(),
                        Arc::clone(&self.wake),
                    );
                } else {
                    let env = local_env(&self.config, self.window_key, id);
                    if let Some(client) = &self.client {
                        client.send(&ToHelper::Spawn {
                            tab: id,
                            program: program.clone(),
                            args: args.clone(),
                            login: !cfg!(windows),
                            cwd: cwd.clone(),
                            env,
                            scrollback,
                            size,
                            integration: integration.clone(),
                            banner: Vec::new(),
                            replay: Vec::new(),
                            record: None,
                        });
                    }
                }
                let mut pane = TermTab::new(id, size);
                pane.cwd = cwd;
                pane.share = saved_pane.share;
                pane.name = saved_tab.name.clone();
                panes.push(pane);
            }
            if !panes.is_empty() {
                let index = self.tabs.len();
                put_group(&mut self.tabs, index, panes, saved_tab.pane_at);
            }
        }
        if !self.tabs.is_empty() {
            self.active = saved.active.min(self.tabs.len() - 1);
            self.sync_terminal_sizes();
        }
    }

    /// 解析 `terminal.start_folder` 配置的默认启动目录（无效或不存在时返回空，回退为主目录）。
    fn terminal_start_dir(&self) -> Vec<u8> {
        let Some(raw) = self
            .config
            .terminal_start_folder
            .as_deref()
            .map(str::trim)
            .filter(|s| !s.is_empty())
        else {
            return Vec::new();
        };
        let expanded = if raw == "~" {
            std::env::var_os("HOME").map(PathBuf::from)
        } else if let Some(rest) = raw.strip_prefix("~/") {
            std::env::var_os("HOME").map(|h| PathBuf::from(h).join(rest))
        } else {
            Some(PathBuf::from(raw))
        };
        let Some(path) = expanded.filter(|p| p.is_dir()) else {
            return Vec::new();
        };
        path.into_os_string().into_encoded_bytes()
    }

    fn flush_spawns(&mut self) {
        if !self.ready || self.client.is_none() || self.pending_spawns.is_empty() {
            return;
        }
        let scrollback = self.config.terminal_scrollback.unwrap_or(SCROLLBACK);
        let integration = integration_dir(&self.config);
        let pending = std::mem::take(&mut self.pending_spawns);
        for req in pending {
            self.next_id = self.next_id.wrapping_add(1);
            let id = self.next_id;
            let size = self.default_grid_size();
            let cwd = if req.cwd.is_empty() {
                self.terminal_start_dir()
            } else {
                req.cwd
            };
            let use_hc = req.shell.is_none() && self.use_hc_backend();
            let explicit_label = req.shell.as_ref().map(|(p, _)| p.clone());
            if use_hc {
                self.hc_panes
                    .insert(id, hc::HcPane::starting(hc::HcMode::Owned));
                hc::spawn_start(
                    self.hc_config.clone(),
                    id,
                    String::from_utf8_lossy(&cwd).into_owned(),
                    None,
                    self.window_key,
                    self.hc_tx.clone(),
                    Arc::clone(&self.wake),
                );
            } else {
                let env = local_env(&self.config, self.window_key, id);
                let (program, args) = self.spawn_shell(req.shell);
                if let Some(client) = &self.client {
                    client.send(&ToHelper::Spawn {
                        tab: id,
                        program,
                        args,
                        login: !cfg!(windows),
                        cwd: cwd.clone(),
                        env,
                        scrollback,
                        size,
                        integration: integration.clone(),
                        banner: Vec::new(),
                        replay: Vec::new(),
                        record: None,
                    });
                }
            }
            let mut tab = TermTab::new(id, size);
            tab.cwd = cwd;
            tab.shell = explicit_label;
            if let Some(parent_id) = req.split_into
                && let Some(index) = self
                    .tabs
                    .iter()
                    .position(|t| t.panes().any(|pane| pane.id == parent_id))
            {
                insert_pane(&mut self.tabs, index, tab);
                self.active = index;
            } else {
                self.tabs.push(tab);
                self.active = self.tabs.len() - 1;
            }
        }
        self.sync_terminal_sizes();
    }

    /// 判断新建终端是否应走 `herdr-core` 后端。
    fn use_hc_backend(&mut self) -> bool {
        if self.hc_config.backend != hc::TerminalBackend::HerdrCore {
            return false;
        }
        self.hc_available = hc::is_available(&self.hc_config);
        self.hc_available
    }

    /// 在现有窗格内通过 `winc-pty` 启动 `hc attach`。
    fn spawn_hc_attach(&mut self, pane_id: u16, addr: &str, with_history: bool) -> bool {
        let Some(hc_bin) = hc::resolve_hc_bin(&self.hc_config) else {
            return false;
        };
        let Some(client) = &self.client else {
            return false;
        };
        let scrollback = self.config.terminal_scrollback.unwrap_or(SCROLLBACK);
        let size = self
            .pane_by_id(pane_id)
            .map_or_else(|| self.default_grid_size(), |p| p.size);
        let mut env = local_env(&self.config, self.window_key, pane_id);
        for kv in &self.hc_config.env {
            if let Some((k, v)) = kv.split_once('=') {
                env.push((k.as_bytes().to_vec(), v.as_bytes().to_vec()));
            }
        }
        let args: Vec<Vec<u8>> = hc::attach_args(addr, with_history)
            .into_iter()
            .map(String::into_bytes)
            .collect();
        client.send(&ToHelper::Spawn {
            tab: pane_id,
            program: Some(hc_bin.into_bytes()),
            args,
            login: false,
            cwd: Vec::new(),
            env,
            scrollback,
            size,
            integration: None,
            banner: Vec::new(),
            replay: Vec::new(),
            record: None,
        });
        true
    }

    /// 当 `herdr-core` 启动或恢复失败时，在原窗格平滑回退为本地 Shell。
    fn spawn_local_fallback(&mut self, pane_id: u16, cwd: Vec<u8>) {
        let scrollback = self.config.terminal_scrollback.unwrap_or(SCROLLBACK);
        let integration = integration_dir(&self.config);
        let (program, args) = self.spawn_shell(None);
        let env = local_env(&self.config, self.window_key, pane_id);
        let size = self
            .pane_by_id(pane_id)
            .map_or_else(|| self.default_grid_size(), |p| p.size);
        if let Some(client) = &self.client {
            client.send(&ToHelper::Spawn {
                tab: pane_id,
                program,
                args,
                login: !cfg!(windows),
                cwd,
                env,
                scrollback,
                size,
                integration,
                banner: Vec::new(),
                replay: Vec::new(),
                record: None,
            });
        }
    }

    /// 消费后台 `hc` 线程回传的事件，完成 attach、恢复、重连或回退。
    fn poll_hc_events(&mut self) -> bool {
        let mut changed = false;
        while let Ok(ev) = self.hc_rx.try_recv() {
            changed = true;
            match ev {
                hc::HcEvent::Started { pane_id, result } => {
                    if !self.ipc_has_pane(pane_id) {
                        if let Ok(addr) = result {
                            hc::spawn_kill(self.hc_config.clone(), addr);
                        }
                        self.hc_panes.remove(&pane_id);
                        continue;
                    }
                    match result {
                        Ok(addr) => {
                            let pending = if let Some(hp) = self.hc_panes.get_mut(&pane_id) {
                                hp.addr = addr.clone();
                                hp.starting = false;
                                hp.lost = false;
                                hp.attached_at = Instant::now();
                                std::mem::take(&mut hp.pending_input)
                            } else {
                                Vec::new()
                            };
                            if !self.spawn_hc_attach(pane_id, &addr, false) {
                                self.hc_panes.remove(&pane_id);
                                let cwd = self
                                    .pane_by_id(pane_id)
                                    .map(|p| p.cwd.clone())
                                    .unwrap_or_default();
                                self.spawn_local_fallback(pane_id, cwd);
                            } else if !pending.is_empty() {
                                self.send_input_to_pane(pane_id, pending);
                            }
                            self.sync_terminal_sizes();
                        }
                        Err(msg) => {
                            let removed = self.hc_panes.remove(&pane_id);
                            let pending = removed
                                .as_ref()
                                .map(|hp| hp.pending_input.clone())
                                .unwrap_or_default();
                            let fallback_ssh = removed.and_then(|hp| hp.fallback_ssh);
                            if let Some(ssh_args) = fallback_ssh {
                                self.error = Some(format!(
                                    "herdr-core 远端启动失败，已回退本地 ssh：{msg}"
                                ));
                                let scrollback =
                                    self.config.terminal_scrollback.unwrap_or(SCROLLBACK);
                                let size = self
                                    .pane_by_id(pane_id)
                                    .map_or_else(|| self.default_grid_size(), |p| p.size);
                                let env = local_env(&self.config, self.window_key, pane_id);
                                let args =
                                    ssh_args.into_iter().map(String::into_bytes).collect();
                                if let Some(client) = &self.client {
                                    client.send(&ToHelper::Spawn {
                                        tab: pane_id,
                                        program: Some(b"ssh".to_vec()),
                                        args,
                                        login: false,
                                        cwd: Vec::new(),
                                        env,
                                        scrollback,
                                        size,
                                        integration: None,
                                        banner: Vec::new(),
                                        replay: Vec::new(),
                                        record: None,
                                    });
                                }
                            } else {
                                self.error = Some(format!(
                                    "herdr-core 启动失败，已回退本地终端：{msg}"
                                ));
                                let cwd = self
                                    .pane_by_id(pane_id)
                                    .map(|p| p.cwd.clone())
                                    .unwrap_or_default();
                                self.spawn_local_fallback(pane_id, cwd);
                            }
                            if !pending.is_empty() {
                                self.send_input_to_pane(pane_id, pending);
                            }
                        }
                    }
                }
                hc::HcEvent::Restored {
                    pane_id,
                    addr,
                    cwd,
                    alive,
                    missing_space,
                } => {
                    if !self.ipc_has_pane(pane_id) {
                        self.hc_panes.remove(&pane_id);
                        continue;
                    }
                    if let Some(pane) = self.pane_by_id_mut(pane_id) {
                        pane.cwd = cwd.clone().into_bytes();
                    }
                    if alive {
                        if missing_space && self.hc_config.show_in_herdr {
                            hc::spawn_ensure_space_label(
                                self.hc_config.clone(),
                                addr.clone(),
                                cwd.clone(),
                            );
                        }
                        let pending = if let Some(hp) = self.hc_panes.get_mut(&pane_id) {
                            hp.starting = false;
                            hp.lost = false;
                            hp.attached_at = Instant::now();
                            std::mem::take(&mut hp.pending_input)
                        } else {
                            Vec::new()
                        };
                        if !self.spawn_hc_attach(pane_id, &addr, true) {
                            self.hc_panes.remove(&pane_id);
                            self.spawn_local_fallback(pane_id, cwd.into_bytes());
                        } else if !pending.is_empty() {
                            self.send_input_to_pane(pane_id, pending);
                        }
                        self.sync_terminal_sizes();
                    } else {
                        // 原终端已结束：若仍启用 hc 则新起一个，否则回退本地 shell。
                        let pending = self
                            .hc_panes
                            .remove(&pane_id)
                            .map(|hp| hp.pending_input)
                            .unwrap_or_default();
                        if self.use_hc_backend() {
                            let mut hp = hc::HcPane::starting(hc::HcMode::Owned);
                            hp.pending_input = pending;
                            self.hc_panes.insert(pane_id, hp);
                            hc::spawn_start(
                                self.hc_config.clone(),
                                pane_id,
                                cwd,
                                None,
                                self.window_key,
                                self.hc_tx.clone(),
                                Arc::clone(&self.wake),
                            );
                        } else {
                            self.spawn_local_fallback(pane_id, cwd.into_bytes());
                            if !pending.is_empty() {
                                self.send_input_to_pane(pane_id, pending);
                            }
                        }
                    }
                }
                hc::HcEvent::ExitChecked { pane_id, check } => {
                    let Some((addr, quick)) = self
                        .hc_panes
                        .get(&pane_id)
                        .map(|hp| (hp.addr.clone(), hp.attached_at.elapsed() < hc::QUICK_EXIT_GUARD))
                    else {
                        continue;
                    };
                    if !self.ipc_has_pane(pane_id) {
                        self.hc_panes.remove(&pane_id);
                        continue;
                    }
                    match check {
                        hc::HcExitCheck::Live if quick => {
                            self.error = Some(format!("重新附加 herdr-core 终端 {addr} 失败"));
                            self.hc_panes.remove(&pane_id);
                            self.close_pane_by_id(pane_id);
                        }
                        hc::HcExitCheck::Live => {
                            if let Some(hp) = self.hc_panes.get_mut(&pane_id) {
                                hp.lost = false;
                                hp.attached_at = Instant::now();
                            }
                            if let Some(tab) = self.pane_by_id_mut(pane_id) {
                                tab.ended = None;
                            }
                            if let Some(client) = &self.client {
                                client.send(&ToHelper::Close { tab: pane_id });
                            }
                            let _ = self.spawn_hc_attach(pane_id, &addr, true);
                            self.sync_terminal_sizes();
                        }
                        hc::HcExitCheck::Unreachable(msg) => {
                            if let Some(hp) = self.hc_panes.get_mut(&pane_id) {
                                hp.lost = true;
                            }
                            self.error = Some(format!("等待 herdr-core 重连（{addr}）：{msg}"));
                            hc::spawn_check_exit(
                                self.hc_config.clone(),
                                pane_id,
                                addr,
                                Some(hc::RETRY_INTERVAL),
                                self.hc_tx.clone(),
                                Arc::clone(&self.wake),
                            );
                        }
                        hc::HcExitCheck::Gone => {
                            self.hc_panes.remove(&pane_id);
                            self.close_pane_by_id(pane_id);
                        }
                    }
                }
                hc::HcEvent::LiveListed { anchor, result } => match result {
                    Ok(items) => {
                        self.hc_live_cache = items;
                        self.show_hc_attach_menu(anchor);
                    }
                    Err(msg) => {
                        self.error = Some(format!("获取 herdr-core 终端列表失败：{msg}"));
                    }
                },
                hc::HcEvent::MachinesListed { anchor, result } => match result {
                    Ok(machines) => {
                        self.hc_machines_cache = machines;
                        self.show_hc_machines_menu(anchor);
                    }
                    Err(msg) => {
                        self.error = Some(format!("获取 herdr-core 远程机器列表失败：{msg}"));
                    }
                },
                hc::HcEvent::Installed { result } => {
                    self.settings.hc_installing = false;
                    self.settings.refresh_hc_status(&self.hc_config, false);
                    self.hc_available = self.settings.hc_bin_path.is_some();
                    self.settings.hc_install_notice = Some(match result {
                        Ok(dir) => (format!("已安装至 {dir}，新建终端将自动生效"), false),
                        Err(err) => (format!("安装失败：{err}"), true),
                    });
                }
            }
        }
        changed
    }

    /// 处理 `hc attach` 子进程退出：后台复查目标终端存活状态决定重连或关闭。
    fn on_hc_attach_exited(&mut self, pane_id: u16) {
        let Some(addr) = self.hc_panes.get(&pane_id).map(|hp| hp.addr.clone()) else {
            return;
        };
        hc::spawn_check_exit(
            self.hc_config.clone(),
            pane_id,
            addr,
            None,
            self.hc_tx.clone(),
            Arc::clone(&self.wake),
        );
    }

    /// 向指定窗格发送原始输入字节（用于重放 `hc` 启动期缓存的抢跑输入）。
    fn send_input_to_pane(&mut self, pane_id: u16, bytes: Vec<u8>) {
        let Some(client) = &self.client else {
            return;
        };
        if bytes.is_empty() {
            return;
        }
        let mut rest = bytes.len() as u64;
        for chunk in bytes.chunks(INPUT_CHUNK) {
            rest -= chunk.len() as u64;
            client.send(&ToHelper::Input {
                tab: pane_id,
                bytes: chunk.to_vec(),
                rest,
            });
        }
    }

    /// 返回标签页内最紧要的 `herdr-core` 状态徽章（优先级：断线 > 启动中 > 外部附加 > 保活托管）。
    pub(crate) fn tab_hc_badge(&self, tab: &TermTab) -> Option<hc::HcBadge> {
        let mut best: Option<hc::HcBadge> = None;
        let rank = |b: hc::HcBadge| match b {
            hc::HcBadge::Lost => 4u8,
            hc::HcBadge::Starting => 3,
            hc::HcBadge::Attached => 2,
            hc::HcBadge::Kept => 1,
        };
        for pane in tab.panes() {
            let Some(hp) = self.hc_panes.get(&pane.id) else {
                continue;
            };
            let badge = if hp.lost {
                hc::HcBadge::Lost
            } else if hp.starting {
                hc::HcBadge::Starting
            } else if hp.mode == hc::HcMode::Attached {
                hc::HcBadge::Attached
            } else {
                hc::HcBadge::Kept
            };
            if best.is_none_or(|cur| rank(badge) > rank(cur)) {
                best = Some(badge);
            }
        }
        best
    }

    /// 返回指定标签当前窗格（或首个托管窗格）的非空 `herdr-core` 地址。
    fn tab_hc_address(&self, tab: &TermTab) -> Option<&str> {
        if let Some(hp) = self.hc_panes.get(&tab.id)
            && !hp.addr.is_empty()
        {
            return Some(hp.addr.as_str());
        }
        tab.panes().find_map(|p| {
            self.hc_panes
                .get(&p.id)
                .map(|hp| hp.addr.as_str())
                .filter(|a| !a.is_empty())
        })
    }

    /// 复制指定标签的 `herdr-core` 终端地址到系统剪贴板。
    fn copy_tab_hc_address(&mut self, tab_idx: usize) {
        let Some(addr) = self
            .tabs
            .get(tab_idx)
            .and_then(|tab| self.tab_hc_address(tab))
            .map(str::to_owned)
        else {
            return;
        };
        if let Some(cb) = &mut self.clipboard {
            let _ = cb.set_text(addr);
        }
    }

    /// 异步查询 `hc ls --json` 并在完成后弹出可附加终端菜单。
    fn open_hc_attach_picker(&mut self, anchor: Option<(f32, f32)>) {
        self.hc_available = hc::is_available(&self.hc_config);
        if !self.hc_available {
            self.error = Some(
                "未找到 hc（herdr-core）可执行文件，请先安装或在 hc.json 中配置路径".to_owned(),
            );
            self.request_redraw();
            return;
        }
        hc::spawn_list_live(
            self.hc_config.clone(),
            anchor,
            self.hc_tx.clone(),
            Arc::clone(&self.wake),
        );
    }

    #[cfg(target_os = "macos")]
    fn show_hc_attach_menu(&mut self, anchor: Option<(f32, f32)>) {
        use crate::menu::PopupEntry;
        let Some(window) = self.window.clone() else {
            return;
        };
        let (x, y) = anchor.unwrap_or_else(|| {
            let (mx, my) = self.mouse;
            if mx > 0.0 && my > 0.0 && mx < self.window_size.0 && my < self.window_size.1 {
                (mx, my)
            } else {
                (self.tab_left_inset().max(16.0), TOP_BAR)
            }
        });
        let home = std::env::var("HOME").ok().filter(|h| !h.is_empty());
        let short_cwd = |cwd: &str| -> String {
            if let Some(h) = home.as_deref()
                && let Some(rest) = cwd.strip_prefix(h)
            {
                if rest.is_empty() {
                    return "~".to_owned();
                }
                if rest.starts_with('/') {
                    return format!("~{rest}");
                }
            }
            cwd.to_owned()
        };
        let mut entries: Vec<PopupEntry> = Vec::new();
        if self.hc_live_cache.is_empty() {
            entries.push(PopupEntry::Item {
                title: Cow::Borrowed("当前没有运行中的 herdr-core 终端"),
                command: MenuCommand::AttachHcMenu,
                enabled: false,
                checked: false,
            });
        } else {
            for (i, item) in self.hc_live_cache.iter().enumerate() {
                let attached = self.hc_panes.values().any(|hp| hp.addr == item.address);
                let label = match (item.name.is_empty(), item.cwd.is_empty()) {
                    (false, false) => {
                        format!("{} · {} ({})", item.address, item.name, short_cwd(&item.cwd))
                    }
                    (false, true) => format!("{} · {}", item.address, item.name),
                    (true, false) => format!("{} · {}", item.address, short_cwd(&item.cwd)),
                    (true, true) => item.address.clone(),
                };
                entries.push(PopupEntry::Item {
                    title: Cow::Owned(label),
                    command: MenuCommand::AttachHcTerminal(i),
                    enabled: true,
                    checked: attached,
                });
            }
        }
        crate::macos::popup_menu(&window, x, y, &entries);
    }

    #[cfg(not(target_os = "macos"))]
    fn show_hc_attach_menu(&mut self, _anchor: Option<(f32, f32)>) {}

    /// 附加到一个已存在的 `herdr-core` 终端（若本窗口已打开则直接切换焦点；关闭仅 detach 不 kill）。
    fn attach_hc_terminal(&mut self, addr: String, cwd: String) {
        for (tab_idx, tab) in self.tabs.iter().enumerate() {
            for (pane_at, pane) in tab.split_order().into_iter().enumerate() {
                if self
                    .hc_panes
                    .get(&pane.id)
                    .is_some_and(|hp| hp.addr == addr)
                {
                    self.activate_tab(tab_idx);
                    self.focus_pane(pane_at);
                    self.request_redraw();
                    return;
                }
            }
        }
        self.finish_rename(true);
        self.start_helper();
        self.next_id = self.next_id.wrapping_add(1);
        let id = self.next_id;
        let size = self.default_grid_size();
        let mut tab = TermTab::new(id, size);
        tab.cwd = cwd.into_bytes();
        self.tabs.push(tab);
        self.active = self.tabs.len() - 1;
        self.focus = Focus::Terminal;
        self.hc_panes.insert(
            id,
            hc::HcPane {
                addr: addr.clone(),
                mode: hc::HcMode::Attached,
                starting: false,
                lost: false,
                attached_at: Instant::now(),
                pending_input: Vec::new(),
                fallback_ssh: None,
            },
        );
        if !self.spawn_hc_attach(id, &addr, true) {
            self.hc_panes.remove(&id);
            self.tabs.pop();
            if self.active >= self.tabs.len() {
                self.active = self.tabs.len().saturating_sub(1);
            }
            self.error = Some(format!("附加 herdr-core 终端 {addr} 失败"));
        }
        self.sync_terminal_sizes();
        self.save_state();
        self.request_redraw();
    }

    /// 异步查询 `hc machine ls --json` 并在完成后弹出远程机器菜单。
    fn open_hc_machines_picker(&mut self, anchor: Option<(f32, f32)>) {
        self.hc_available = hc::is_available(&self.hc_config);
        if !self.hc_available {
            self.error = Some(
                "未找到 hc（herdr-core）可执行文件，请先安装或在 hc.json 中配置路径".to_owned(),
            );
            self.request_redraw();
            return;
        }
        hc::spawn_list_machines(
            self.hc_config.clone(),
            anchor,
            self.hc_tx.clone(),
            Arc::clone(&self.wake),
        );
    }

    #[cfg(target_os = "macos")]
    fn show_hc_machines_menu(&mut self, anchor: Option<(f32, f32)>) {
        use crate::menu::PopupEntry;
        let Some(window) = self.window.clone() else {
            return;
        };
        let (x, y) = anchor.unwrap_or_else(|| {
            let (mx, my) = self.mouse;
            if mx > 0.0 && my > 0.0 && mx < self.window_size.0 && my < self.window_size.1 {
                (mx, my)
            } else {
                (self.tab_left_inset().max(16.0), TOP_BAR)
            }
        });
        let mut entries: Vec<PopupEntry> = Vec::new();
        if self.hc_machines_cache.is_empty() {
            entries.push(PopupEntry::Item {
                title: Cow::Borrowed("尚未添加远程机器（可在终端运行 hc machine add <host>）"),
                command: MenuCommand::RemoteHcMachinesMenu,
                enabled: false,
                checked: false,
            });
        } else {
            for (i, m) in self.hc_machines_cache.iter().enumerate() {
                let state_text = match m.state.as_str() {
                    "connected" => "已连接",
                    "connecting" => "连接中",
                    "" => "",
                    other => other,
                };
                let mut label = m.name.clone();
                if !m.target.is_empty() && m.target != m.name {
                    label.push_str(&format!(" · {}", m.target));
                }
                if !state_text.is_empty() {
                    label.push_str(&format!(" ({state_text})"));
                }
                entries.push(PopupEntry::Item {
                    title: Cow::Owned(label),
                    command: MenuCommand::NewHcTabOnMachine(i),
                    enabled: true,
                    checked: m.state == "connected",
                });
            }
        }
        crate::macos::popup_menu(&window, x, y, &entries);
    }

    #[cfg(not(target_os = "macos"))]
    fn show_hc_machines_menu(&mut self, _anchor: Option<(f32, f32)>) {}

    /// 在指定的远程 `herdr-core` 机器上新建一个持久化托管终端标签。
    fn new_hc_tab_on_machine(&mut self, machine: String) {
        self.finish_rename(true);
        self.start_helper();
        self.next_id = self.next_id.wrapping_add(1);
        let id = self.next_id;
        let size = self.default_grid_size();
        let tab = TermTab::new(id, size);
        self.tabs.push(tab);
        self.active = self.tabs.len() - 1;
        self.focus = Focus::Terminal;
        self.hc_panes
            .insert(id, hc::HcPane::starting(hc::HcMode::Owned));
        hc::spawn_start(
            self.hc_config.clone(),
            id,
            String::new(),
            Some(machine),
            self.window_key,
            self.hc_tx.clone(),
            Arc::clone(&self.wake),
        );
        self.sync_terminal_sizes();
        self.request_redraw();
    }

    /// 通过 `herdr-core` 打开 `ssh://` 链接：自动确保远端机器已注册并在其上创建持久化终端，失败时回退本地 `ssh`。
    fn open_hc_ssh_url(&mut self, spec: SshUrlSpec) {
        self.finish_rename(true);
        self.start_helper();
        self.next_id = self.next_id.wrapping_add(1);
        let id = self.next_id;
        let size = self.default_grid_size();
        let mut tab = TermTab::new(id, size);
        if !spec.cwd.is_empty() {
            tab.cwd = spec.cwd.as_bytes().to_vec();
        }
        self.tabs.push(tab);
        self.active = self.tabs.len() - 1;
        self.focus = Focus::Terminal;
        let mut hp = hc::HcPane::starting(hc::HcMode::Owned);
        hp.fallback_ssh = Some(spec.ssh_args);
        self.hc_panes.insert(id, hp);
        hc::spawn_start_ssh(
            self.hc_config.clone(),
            id,
            spec.target,
            spec.host_name,
            spec.cwd,
            self.window_key,
            self.hc_tx.clone(),
            Arc::clone(&self.wake),
        );
        self.sync_terminal_sizes();
        self.request_redraw();
    }

    /// 检查本窗口是否包含指定窗格编号（供本地 IPC 路由使用）。
    pub(crate) fn ipc_has_pane(&self, pane: u16) -> bool {
        self.tabs
            .iter()
            .any(|tab| tab.panes().any(|p| p.id == pane))
    }

    /// 序列化本窗口内所有标签与窗格的 JSON 对象列表（含 OSC 7501 状态与启发式 Agent 识别）。
    pub(crate) fn ipc_panes_json(&self, window_key: u32, window_focused: bool) -> Vec<String> {
        use crate::ipc::json_string;
        let mut out = Vec::new();
        for (tab_idx, tab) in self.tabs.iter().enumerate() {
            let tab_active = tab_idx == self.active;
            let active_pane_id = tab.id;
            for pane in tab.split_order() {
                let is_active = tab_active && pane.id == active_pane_id;
                let cwd = String::from_utf8_lossy(&pane.cwd);
                let mut obj = format!(
                    r#"{{"window":{window_key},"tab":{tab_idx},"pane":{},"active":{},"focused":{},"title":{},"label":{},"cwd":{},"process":{},"cols":{},"rows":{},"ended":{}"#,
                    pane.id,
                    if is_active { "true" } else { "false" },
                    if window_focused && is_active { "true" } else { "false" },
                    json_string(&pane.title),
                    json_string(pane.label()),
                    json_string(&cwd),
                    json_string(&pane.process),
                    pane.size.cols,
                    pane.size.rows,
                    if pane.ended.is_some() { "true" } else { "false" },
                );
                if let Some(agent) = detect_agent_name(pane) {
                    obj.push_str(&format!(r#","agent":"{agent}""#));
                }
                if let Some((status, inferred)) = effective_status(pane) {
                    obj.push_str(&format!(r#","status":{}"#, status_to_json(&status, inferred)));
                }
                obj.push('}');
                out.push(obj);
            }
        }
        out
    }

    /// 通过 IPC 新建一个终端标签，返回新分配的窗格编号。
    pub(crate) fn ipc_new_tab(&mut self, cwd: Option<&str>, cmd: Option<&str>) -> u16 {
        let cwd_bytes = cwd
            .filter(|s| !s.is_empty())
            .map(|s| s.as_bytes().to_vec())
            .unwrap_or_default();
        let shell = cmd.filter(|s| !s.is_empty()).map(ipc_cmd_shell);
        self.new_tab_with_shell(cwd_bytes, shell);
        self.tabs.get(self.active).map_or(self.next_id, |t| t.id)
    }

    /// 通过 IPC 拆分指定窗格（或当前活动窗格），返回新分配的窗格编号。
    pub(crate) fn ipc_split_pane(
        &mut self,
        pane: Option<u16>,
        cwd: Option<&str>,
        cmd: Option<&str>,
    ) -> Result<u16, String> {
        let (target_id, fallback_cwd) = if let Some(id) = pane {
            let Some(p) = self.pane_by_id_mut(id) else {
                return Err(format!("未找到窗格 {id}"));
            };
            (id, p.cwd.clone())
        } else if let Some(tab) = self.tabs.get(self.active) {
            (tab.id, tab.cwd.clone())
        } else {
            return Ok(self.ipc_new_tab(cwd, cmd));
        };
        let cwd_bytes = cwd
            .filter(|s| !s.is_empty())
            .map(|s| s.as_bytes().to_vec())
            .unwrap_or(fallback_cwd);
        let shell = cmd.filter(|s| !s.is_empty()).map(ipc_cmd_shell);
        self.finish_rename(true);
        self.pending_spawns.push(PendingSpawn {
            cwd: cwd_bytes,
            split_into: Some(target_id),
            shell,
        });
        self.start_helper();
        self.flush_spawns();
        self.request_redraw();
        Ok(self.tabs.get(self.active).map_or(self.next_id, |t| t.id))
    }

    /// 通过 IPC 向指定窗格（或当前活动窗格）发送文本输入。
    pub(crate) fn ipc_send_input(
        &mut self,
        pane: Option<u16>,
        text: &str,
        enter: bool,
    ) -> Result<u16, String> {
        let target_id = if let Some(id) = pane {
            id
        } else if let Some(tab) = self.tabs.get(self.active) {
            tab.id
        } else {
            return Err("当前窗口没有可用窗格".to_owned());
        };
        let mut bytes = text.as_bytes().to_vec();
        if enter {
            bytes.push(b'\r');
        }
        let ended = self
            .pane_by_id_mut(target_id)
            .ok_or_else(|| format!("未找到窗格 {target_id}"))?
            .ended
            .is_some();
        if ended {
            return Err(format!("窗格 {target_id} 进程已退出"));
        }
        let Some(client) = &self.client else {
            return Err("终端辅助进程未连接".to_owned());
        };
        if !bytes.is_empty() {
            let mut rest = bytes.len() as u64;
            for chunk in bytes.chunks(INPUT_CHUNK) {
                rest -= chunk.len() as u64;
                client.send(&ToHelper::Input {
                    tab: target_id,
                    bytes: chunk.to_vec(),
                    rest,
                });
            }
        }
        self.request_redraw();
        Ok(target_id)
    }

    /// 通过 IPC 抓取指定窗格（或当前活动窗格）最近的已缓存回滚与屏幕文本。
    pub(crate) fn ipc_capture(
        &self,
        pane: Option<u16>,
        max_lines: usize,
    ) -> Result<(u16, String), String> {
        let target = if let Some(id) = pane {
            self.tabs
                .iter()
                .flat_map(|t| t.panes())
                .find(|p| p.id == id)
                .ok_or_else(|| format!("未找到窗格 {id}"))?
        } else {
            self.tabs
                .get(self.active)
                .ok_or_else(|| "当前窗口没有可用窗格".to_owned())?
        };
        let limit = max_lines.clamp(1, 5000) as u64;
        let end = target.history.1 + target.rows.len() as u64;
        let start = end.saturating_sub(limit).max(target.history.0);
        let mut lines: Vec<&str> = Vec::new();
        for l in start..end {
            if let Some(line) = target.line(l) {
                lines.push(line.trimmed());
            }
        }
        while lines.last().is_some_and(|s| s.is_empty()) {
            lines.pop();
        }
        Ok((target.id, lines.join("\n")))
    }

    /// 通过 IPC 切换到并聚焦指定窗格。
    pub(crate) fn ipc_focus_pane(&mut self, pane: u16) -> Result<(), String> {
        let Some(tab_idx) = self
            .tabs
            .iter()
            .position(|t| t.panes().any(|p| p.id == pane))
        else {
            return Err(format!("未找到窗格 {pane}"));
        };
        self.activate_tab(tab_idx);
        if let Some(at) = self.tabs[tab_idx]
            .split_order()
            .iter()
            .position(|p| p.id == pane)
        {
            self.focus_pane(at);
        }
        if let Some(window) = &self.window {
            window.focus_window();
        }
        self.request_redraw();
        Ok(())
    }

    /// 通过 IPC 事件驱动等待指定窗格达到目标状态。
    pub(crate) fn ipc_wait_pane(
        &mut self,
        pane: Option<u16>,
        until: crate::ipc::WaitCondition,
        timeout_ms: Option<u64>,
        reply: std::sync::mpsc::Sender<String>,
    ) {
        let target_id = match pane {
            Some(id) => id,
            None => match self.tabs.get(self.active) {
                Some(t) => t.id,
                None => {
                    let _ = reply.send(crate::ipc::json_error("当前窗口没有可用窗格"));
                    return;
                }
            },
        };
        let Some(target) = self.pane_by_id(target_id) else {
            let _ = reply.send(crate::ipc::json_error(&format!("未找到窗格 {target_id}")));
            return;
        };
        if let Some(reason) = wait_condition_satisfied_now(target, until) {
            let _ = reply.send(wait_response_json(target, reason));
            return;
        }
        let baseline_block_id = last_finished_block_id(target);
        let ms = timeout_ms
            .unwrap_or(crate::ipc::DEFAULT_WAIT_TIMEOUT_MS)
            .clamp(100, crate::ipc::MAX_WAIT_TIMEOUT_MS);
        self.ipc_waiters.push(IpcWaiter {
            pane: target_id,
            until,
            baseline_block_id,
            deadline: Instant::now() + Duration::from_millis(ms),
            reply,
        });
    }

    /// 原子化发送输入并等待窗格完成/阻塞/出错（若目标已处于 `blocked` 则拒绝发送）。
    pub(crate) fn ipc_send_and_wait(
        &mut self,
        pane: Option<u16>,
        text: &str,
        enter: bool,
        until: crate::ipc::WaitCondition,
        timeout_ms: Option<u64>,
        reply: std::sync::mpsc::Sender<String>,
    ) {
        let target_id = match pane {
            Some(id) => id,
            None => match self.tabs.get(self.active) {
                Some(t) => t.id,
                None => {
                    let _ = reply.send(crate::ipc::json_error("当前窗口没有可用窗格"));
                    return;
                }
            },
        };
        let Some(target) = self.pane_by_id(target_id) else {
            let _ = reply.send(crate::ipc::json_error(&format!("未找到窗格 {target_id}")));
            return;
        };
        if effective_status(target).is_some_and(|(s, _)| s.state == StatusState::Blocked) {
            let _ = reply.send(crate::ipc::json_error(
                "agent_blocked: 目标窗格当前处于等待处理状态，已取消发送",
            ));
            return;
        }
        let baseline_block_id = last_finished_block_id(target);
        if let Err(err) = self.ipc_send_input(Some(target_id), text, enter) {
            let _ = reply.send(crate::ipc::json_error(&err));
            return;
        }
        let ms = timeout_ms
            .unwrap_or(crate::ipc::DEFAULT_WAIT_TIMEOUT_MS)
            .clamp(100, crate::ipc::MAX_WAIT_TIMEOUT_MS);
        self.ipc_waiters.push(IpcWaiter {
            pane: target_id,
            until,
            baseline_block_id,
            deadline: Instant::now() + Duration::from_millis(ms),
            reply,
        });
    }

    /// 当指定窗格发生状态、命令块或退出变化时，唤醒所有满足条件的等待者。
    fn notify_ipc_waiters(&mut self, pane_id: u16, event: WaitEvent) {
        if self.ipc_waiters.is_empty() {
            return;
        }
        let mut remaining = Vec::with_capacity(self.ipc_waiters.len());
        let waiters = std::mem::take(&mut self.ipc_waiters);
        for waiter in waiters {
            if waiter.pane != pane_id {
                remaining.push(waiter);
                continue;
            }
            if matches!(event, WaitEvent::Closed) {
                let _ = waiter.reply.send(crate::ipc::json_error("pane_closed"));
                continue;
            }
            let Some(target) = self.pane_by_id(pane_id) else {
                let _ = waiter.reply.send(crate::ipc::json_error("pane_closed"));
                continue;
            };
            if let Some(reason) =
                wait_condition_matched_event(target, waiter.until, waiter.baseline_block_id, event)
            {
                let _ = waiter.reply.send(wait_response_json(target, reason));
            } else {
                remaining.push(waiter);
            }
        }
        self.ipc_waiters = remaining;
    }

    fn pane_by_id(&self, id: u16) -> Option<&TermTab> {
        self.tabs
            .iter()
            .flat_map(|t| t.panes())
            .find(|p| p.id == id)
    }

    /// 返回本窗口内需要关注的窗格候选 `(优先级, tab_idx, pane_id)`：
    /// 3 = Blocked，2 = Error / 失败命令未读，1 = 完成未读。
    fn attention_candidates(&self) -> Vec<(u8, usize, u16)> {
        let mut out = Vec::new();
        for (tab_idx, tab) in self.tabs.iter().enumerate() {
            for pane in tab.split_order() {
                let prio = match effective_status(pane).map(|(s, _)| s.state) {
                    Some(StatusState::Blocked) => 3,
                    Some(StatusState::Error) => 2,
                    Some(StatusState::Done) if !pane.status_seen => 1,
                    _ => match pane.unseen {
                        Some(true) => 2,
                        Some(false) => 1,
                        None => 0,
                    },
                };
                if prio > 0 {
                    out.push((prio, tab_idx, pane.id));
                }
            }
        }
        out
    }

    /// 返回本窗口内最高需关注优先级（供多窗口外壳选择最紧急的窗口）。
    pub(crate) fn top_attention_priority(&self) -> Option<u8> {
        self.attention_candidates()
            .into_iter()
            .map(|(p, _, _)| p)
            .max()
    }

    /// 跳转到本窗口下一个需要关注的窗格（优先级：Blocked > Error > 未读 Done）。
    pub fn jump_next_attention(&mut self) -> bool {
        let mut candidates = self.attention_candidates();
        if candidates.is_empty() {
            return false;
        }
        let max_prio = candidates.iter().map(|(p, _, _)| *p).max().unwrap_or(0);
        candidates.retain(|(p, _, _)| *p == max_prio);
        let cur_pane = self.tabs.get(self.active).map(|t| t.id);
        let chosen = if let Some(cur) = cur_pane
            && let Some(pos) = candidates.iter().position(|&(_, _, id)| id == cur)
            && candidates.len() > 1
        {
            candidates[(pos + 1) % candidates.len()]
        } else {
            candidates[0]
        };
        let (_, tab_idx, pane_id) = chosen;
        self.activate_tab(tab_idx);
        if let Some(at) = self.tabs[tab_idx]
            .split_order()
            .iter()
            .position(|p| p.id == pane_id)
        {
            self.focus_pane(at);
        }
        if let Some(pane) = self.pane_by_id_mut(pane_id) {
            pane.mark_seen();
        }
        if let Some(window) = &self.window {
            window.focus_window();
        }
        self.request_redraw();
        true
    }

    /// 顶栏左侧留白（macOS 非全屏时避开交通灯按钮）。
    pub(crate) fn tab_left_inset(&self) -> f32 {
        let fullscreen = self
            .window
            .as_ref()
            .is_some_and(|w| w.fullscreen().is_some());
        if cfg!(target_os = "macos") && !fullscreen {
            TRAFFIC_LIGHTS_END + 10.0
        } else {
            10.0
        }
    }

    /// 最低对比度保护设置值。
    pub(crate) fn terminal_contrast(&self) -> f32 {
        self.config
            .terminal_minimum_contrast
            .unwrap_or(MINIMUM_CONTRAST)
    }

    /// 当前悬停或拖动中的拆分分隔线序号。
    pub(crate) fn active_split(&self) -> Option<usize> {
        match self.drag {
            Drag::Split(i) => Some(i),
            _ => self.hover_split,
        }
    }

    pub(crate) fn body_rect(&self) -> Rect {
        let (w, h) = self.window_size;
        Rect::new(0.0, TOP_BAR, w.max(0.0), (h - TOP_BAR).max(0.0))
    }

    pub(crate) fn pane_rects(&self, tab: &TermTab) -> Vec<Rect> {
        let body = self.body_rect();
        let shares = tab.pane_shares();
        let n = shares.len().max(1);
        let gaps = DIVIDER * (n - 1) as f32;
        let room = (body.w - gaps).max(0.0);
        let total: f32 = shares.iter().sum();
        let mut x = body.x;
        (0..n)
            .map(|i| {
                let last = i + 1 == n;
                let w = if last {
                    (body.right() - x).max(0.0)
                } else {
                    let frac = if total > 0.0 {
                        shares[i] / total
                    } else {
                        1.0 / n as f32
                    };
                    (room * frac).floor()
                };
                let rect = Rect::new(x, body.y, w, body.h);
                x += w + DIVIDER;
                rect
            })
            .collect()
    }

    /// 吸顶命令行条的位置（紧贴窗格顶部，与 Winc `terminal_sticky_band` 一致）。
    pub(crate) fn sticky_band_for(&self, card: Rect) -> Rect {
        let lh = self.fonts.terminal_line_height;
        Rect::new(card.x, card.y, card.w, PAD + lh)
    }

    /// 右上角查找条位置。
    pub(crate) fn find_bar_rect(&self) -> Option<Rect> {
        self.find.as_ref()?;
        let body = self.body_rect();
        let w = FIND_W.min((body.w - 24.0).max(0.0));
        if w < 140.0 {
            return None;
        }
        Some(Rect::new(
            body.right() - 12.0 - w,
            body.y + 6.0,
            w,
            TAB_HEIGHT + 4.0,
        ))
    }

    /// 窗格右侧滚动条滑块矩形（无回滚历史时返回 `None`）。
    pub(crate) fn scrollbar_thumb_for(&self, tab: &TermTab, card: Rect) -> Option<Rect> {
        let max_scroll = tab.max_scroll();
        if max_scroll == 0 {
            return None;
        }
        let view = Self::grid_rect_for(card);
        let total = (max_scroll + tab.grid_rows()) as f32;
        let thumb_h = ((tab.grid_rows() as f32 / total) * view.h).clamp(24.0, view.h);
        let frac = 1.0 - (tab.scroll as f32 / max_scroll as f32).clamp(0.0, 1.0);
        let thumb_y = view.y + frac * (view.h - thumb_h);
        Some(Rect::new(card.right() - 6.0, thumb_y, 4.0, thumb_h))
    }

    fn split_dividers(&self) -> Vec<Rect> {
        let Some(tab) = self.tabs.get(self.active).filter(|t| t.pane_count() > 1) else {
            return Vec::new();
        };
        let body = self.body_rect();
        let rects = self.pane_rects(tab);
        rects
            .windows(2)
            .map(|pair| Rect::new(pair[0].right(), body.y, DIVIDER, body.h))
            .collect()
    }

    fn split_at(&self, x: f32, y: f32) -> Option<usize> {
        self.split_dividers().iter().position(|line| {
            Rect::new(line.x - SPLIT_GRIP, line.y, line.w + 2.0 * SPLIT_GRIP, line.h)
                .contains(x, y)
        })
    }

    fn drag_split(&mut self, index: usize, x: f32) {
        let Some(tab) = self.tabs.get(self.active) else {
            return;
        };
        let mut shares = tab.pane_shares();
        if index + 1 >= shares.len() {
            return;
        }
        let rects = self.pane_rects(tab);
        let start = rects[index].x;
        let end = rects[index + 1].right();
        let total_w = end - start - DIVIDER;
        if total_w < PANE_MIN * 2.0 {
            return;
        }
        let first = (x - start).clamp(PANE_MIN, total_w - PANE_MIN);
        let pair = shares[index] + shares[index + 1];
        shares[index] = pair * first / total_w;
        shares[index + 1] = pair - shares[index];
        self.apply_pane_shares(&shares);
    }

    fn reset_split(&mut self, index: usize) {
        let Some(tab) = self.tabs.get(self.active) else {
            return;
        };
        let mut shares = tab.pane_shares();
        if index + 1 >= shares.len() {
            return;
        }
        let half = (shares[index] + shares[index + 1]) / 2.0;
        shares[index] = half;
        shares[index + 1] = half;
        self.apply_pane_shares(&shares);
    }

    fn apply_pane_shares(&mut self, shares: &[f32]) {
        if self.active >= self.tabs.len() {
            return;
        }
        let (mut all, at) = take_group(&mut self.tabs, self.active);
        for (pane, &share) in all.iter_mut().zip(shares) {
            pane.share = share;
        }
        put_group(&mut self.tabs, self.active, all, at);
        self.sync_terminal_sizes();
        self.request_redraw();
    }

    fn active_pane_rect(&self) -> Rect {
        let body = self.body_rect();
        let Some(tab) = self.tabs.get(self.active) else {
            return body;
        };
        self.pane_rects(tab)
            .get(tab.pane_at())
            .copied()
            .unwrap_or(body)
    }

    pub(crate) fn grid_rect_for(pane_rect: Rect) -> Rect {
        Rect::new(
            pane_rect.x + GUTTER,
            pane_rect.y + PAD,
            (pane_rect.w - GUTTER - PAD).max(0.0),
            (pane_rect.h - PAD * 2.0).max(0.0),
        )
    }

    fn grid_size_for(&self, rect: Rect) -> Size {
        let scale = self.renderer.as_ref().map_or(1.0, |r| r.scale());
        let grid = Self::grid_rect_for(rect);
        let cols = (grid.w / self.metrics.terminal_cell).floor().max(2.0) as u16;
        let rows = (grid.h / self.fonts.terminal_line_height).floor().max(1.0) as u16;
        let width = (grid.w * scale).round().clamp(0.0, f32::from(u16::MAX)) as u16;
        let height = (grid.h * scale).round().clamp(0.0, f32::from(u16::MAX)) as u16;
        Size {
            cols,
            rows,
            width,
            height,
        }
    }

    fn default_grid_size(&self) -> Size {
        self.grid_size_for(self.body_rect())
    }

    fn sync_terminal_sizes(&mut self) {
        if !self.ready {
            return;
        }
        let Some(tab) = self.tabs.get(self.active) else {
            return;
        };
        let rects = self.pane_rects(tab);
        let order: Vec<(u16, Size)> = tab
            .split_order()
            .into_iter()
            .enumerate()
            .map(|(i, pane)| {
                let rect = rects.get(i).copied().unwrap_or_else(|| self.body_rect());
                (pane.id, self.grid_size_for(rect))
            })
            .collect();
        for (id, size) in order {
            let needs_resize = self.pane_by_id_mut(id).is_some_and(|pane| {
                pane.set_view_size(usize::from(size.rows), 0.0);
                if pane.size != size && pane.ended.is_none() {
                    pane.size = size;
                    true
                } else {
                    false
                }
            });
            if needs_resize
                && let Some(client) = &self.client
            {
                client.send(&ToHelper::Resize { tab: id, size });
            }
        }
    }

    fn request_history(&mut self, tab_id: u16, (mut from, end): (u64, u64), kind: ReqKind) {
        let Some(client) = &self.client else {
            return;
        };
        while from < end {
            let to = end.min(from + REQUEST_LINES);
            self.next_request = self.next_request.wrapping_add(1);
            let req_id = self.next_request;
            self.requests.push((req_id, tab_id, kind));
            client.send(&ToHelper::History {
                tab: tab_id,
                id: req_id,
                start: from,
                end: to,
            });
            from = to;
        }
    }

    fn fetch_missing_history(&mut self) {
        let Some((tab_id, range)) = self.tabs.get_mut(self.active).and_then(|tab| {
            let range = tab.missing()?;
            if tab.requested == Some(range) {
                return None;
            }
            tab.requested = Some(range);
            Some((tab.id, range))
        }) else {
            return;
        };
        self.request_history(tab_id, range, ReqKind::View);
    }

    fn send_visible_credits(&mut self) {
        let (Some(client), Some(tab)) = (&self.client, self.tabs.get_mut(self.active)) else {
            return;
        };
        let send = |pane: &mut TermTab| {
            if std::mem::take(&mut pane.credit_due) {
                client.send(&ToHelper::Credit { tab: pane.id });
            }
        };
        send(tab);
        if let Some(split) = &mut tab.split {
            for other in &mut split.others {
                send(other);
            }
        }
    }

    fn pane_by_id_mut(&mut self, id: u16) -> Option<&mut TermTab> {
        for tab in &mut self.tabs {
            if tab.id == id {
                return Some(tab);
            }
            if let Some(split) = &mut tab.split
                && let Some(other) = split.others.iter_mut().find(|p| p.id == id)
            {
                return Some(other);
            }
        }
        None
    }

    fn send_input(&mut self, bytes: Vec<u8>) {
        self.reset_blink();
        if bytes.is_empty() {
            return;
        }
        if let Some(tab) = self.tabs.get(self.active)
            && let Some(hp) = self.hc_panes.get_mut(&tab.id)
            && hp.starting
        {
            hp.buffer_input(&bytes);
            return;
        }
        let (Some(client), Some(tab)) = (&self.client, self.tabs.get_mut(self.active)) else {
            return;
        };
        if tab.ended.is_some() {
            return;
        }
        tab.scroll = 0;
        tab.scroll_frac = 0.0;
        tab.jump = None;
        let mut rest = bytes.len() as u64;
        for chunk in bytes.chunks(INPUT_CHUNK) {
            rest -= chunk.len() as u64;
            client.send(&ToHelper::Input {
                tab: tab.id,
                bytes: chunk.to_vec(),
                rest,
            });
        }
        if std::mem::take(&mut tab.credit_due) {
            client.send(&ToHelper::Credit { tab: tab.id });
        }
        self.request_redraw_with(perf::RedrawCause::Input);
    }

    /// 把窗口坐标 `(x, y)` 换算成当前前台窗格内的绝对行列 `Point`（按宽字符边界对齐）。
    fn point_at(&self, x: f32, y: f32) -> Option<Point> {
        let tab = self.tabs.get(self.active)?;
        let grid = Self::grid_rect_for(self.active_pane_rect());
        let lh = self.fonts.terminal_line_height;
        let (first, cut) = tab.viewport();
        let origin = grid.y - cut * lh;
        let row_offset = ((y - origin) / lh).floor().max(0.0) as u64;
        let display_row = first + row_offset;
        let line = match tab.row_at(display_row) {
            Some(view_row) => view_row.line(tab),
            None => tab.history.1 + tab.rows.len().saturating_sub(1) as u64,
        };
        let at = ((x - grid.x) / self.metrics.terminal_cell).max(0.0);
        let col = terminal::char_boundary(tab, line, at);
        Some(Point { line, col })
    }

    /// 把窗口坐标换算成屏幕相对格 `(col, row)`（用于终端鼠标上报）。
    fn screen_cell_at(&self, x: f32, y: f32) -> Option<(u16, u16)> {
        let tab = self.tabs.get(self.active)?;
        let grid = Self::grid_rect_for(self.active_pane_rect());
        if !grid.contains(x, y) {
            return None;
        }
        let col = ((x - grid.x) / self.metrics.terminal_cell)
            .floor()
            .clamp(0.0, f32::from(tab.size.cols.saturating_sub(1))) as u16;
        let row = ((y - grid.y) / self.fonts.terminal_line_height)
            .floor()
            .clamp(0.0, f32::from(tab.size.rows.saturating_sub(1))) as u16;
        Some((col, row))
    }

    /// 检测鼠标是否在当前前台窗格的命令块色带或折叠行上，返回块下标。
    fn band_at(&self, x: f32, y: f32) -> Option<usize> {
        let tab = self.tabs.get(self.active)?;
        let pane_rect = self.active_pane_rect();
        if !pane_rect.contains(x, y) {
            return None;
        }
        let grid = Self::grid_rect_for(pane_rect);
        let lh = self.fonts.terminal_line_height;
        let (first, cut) = tab.viewport();
        let origin = grid.y - cut * lh;
        if y < grid.y || y >= grid.bottom() {
            return None;
        }
        let row_offset = ((y - origin) / lh).floor().max(0.0) as u64;
        let view_row = tab.row_at(first + row_offset)?;
        match view_row {
            ViewRow::Fold(block, _) => Some(block),
            ViewRow::Line(line) if x < grid.x => tab.block_at(line),
            ViewRow::Line(_) => None,
        }
    }

    /// 检测鼠标是否在吸顶命令行上。
    fn sticky_at(&self, x: f32, y: f32) -> bool {
        let Some(tab) = self.tabs.get(self.active) else {
            return false;
        };
        if tab.sticky().is_none() {
            return false;
        }
        let pane_rect = self.active_pane_rect();
        self.sticky_band_for(pane_rect).contains(x, y)
    }

    /// 检测按住 `⌘` 时鼠标位置是否命中 OSC 8 超链接或纯文本网址（支持折行多段）。
    fn link_at(&self, x: f32, y: f32) -> Option<HoveredLink> {
        let link_mod = if cfg!(target_os = "macos") {
            self.modifiers.super_key()
        } else {
            self.modifiers.control_key()
        };
        if !link_mod {
            return None;
        }
        let tab = self.tabs.get(self.active)?;
        let grid = Self::grid_rect_for(self.active_pane_rect());
        if !grid.contains(x, y) {
            return None;
        }
        let lh = self.fonts.terminal_line_height;
        let (first, cut) = tab.viewport();
        let origin = grid.y - cut * lh;
        let row_offset = ((y - origin) / lh).floor().max(0.0) as u64;
        let ViewRow::Line(line_no) = tab.row_at(first + row_offset)? else {
            return None;
        };
        let col = ((x - grid.x) / self.metrics.terminal_cell).floor().max(0.0) as usize;
        let line = tab.line(line_no)?;

        // 1. 优先匹配 OSC 8 超链接。
        let mut link_id = 0u16;
        for (i, run) in line.runs.iter().enumerate() {
            let run_start = usize::from(run.start);
            let run_end = line
                .runs
                .get(i + 1)
                .map_or(usize::from(tab.size.cols), |next| usize::from(next.start));
            if col >= run_start && col < run_end {
                link_id = run.style.link;
                break;
            }
        }
        let (first_line, last_line) = tab.logical_rows(line_no);
        if link_id != 0
            && let Some(uri) = tab.link(link_id).cloned()
        {
            let mut spans = Vec::new();
            for l in first_line..=last_line {
                let Some(row) = tab.line(l) else { continue };
                let mut s = usize::MAX;
                let mut e = 0usize;
                for (i, run) in row.runs.iter().enumerate() {
                    if run.style.link == link_id {
                        s = s.min(usize::from(run.start));
                        let next = row
                            .runs
                            .get(i + 1)
                            .map_or(usize::from(tab.size.cols), |n| usize::from(n.start));
                        e = e.max(next);
                    }
                }
                if s < e {
                    spans.push((l, s, e));
                }
            }
            if !spans.is_empty() {
                return Some(HoveredLink {
                    tab: tab.id,
                    spans,
                    uri,
                });
            }
        }

        // 2. 回退到纯文本网址识别（支持跨软换行折行）。
        let mut group_lines = Vec::new();
        let mut group_nos = Vec::new();
        let mut hit_idx = None;
        for l in first_line..=last_line {
            if let Some(row) = tab.line(l) {
                if l == line_no {
                    hit_idx = Some(group_lines.len());
                }
                group_lines.push(row);
                group_nos.push(l);
            }
        }
        let hit_idx = hit_idx?;
        if let Some((_, _, uri)) = terminal::locate::url_across(&group_lines, hit_idx, col) {
            let mut spans = Vec::new();
            for (idx, &l) in group_nos.iter().enumerate() {
                let row_cols = usize::from(tab.size.cols);
                for probe in 0..row_cols {
                    if let Some((s, e, u)) = terminal::locate::url_across(&group_lines, idx, probe)
                        && u == uri
                    {
                        spans.push((l, s, e));
                        break;
                    }
                }
            }
            if !spans.is_empty() {
                return Some(HoveredLink {
                    tab: tab.id,
                    spans,
                    uri,
                });
            }
        }

        // 3. 识别本地图片路径（支持绝对路径、~/ 与相对当前窗格 cwd 路径），点击直接在 Tinc 内预览。
        if let Some((s, e, path)) = local_image_at_col(logical_text(line), col, &tab.cwd) {
            return Some(HoveredLink {
                tab: tab.id,
                spans: vec![(line_no, s, e)],
                uri: format!("tinc-preview://{}", path.to_string_lossy()),
            });
        }
        None
    }

    /// 处理从 Finder 拖入的文件或目录路径：Shell 转义并追加空格后粘贴到当前终端。
    pub fn on_dropped_file(&mut self, path: &Path) {
        if self.settings.open {
            return;
        }
        let Some(modes) = self.tabs.get(self.active).map(|t| t.modes) else {
            return;
        };
        let quoted = format!("{} ", shell_quote_path(path));
        let mut bytes = Vec::new();
        input::paste(&quoted, modes, &mut bytes);
        self.send_input(bytes);
    }

    /// 处理修饰键状态变化：更新 `hover_link` 与 `option_side`。
    pub fn on_modifiers_changed(&mut self, state: ModifiersState) {
        self.modifiers = state;
        if !state.alt_key() {
            self.option_side = None;
        }
        if !self.settings.open && matches!(self.drag, Drag::None) {
            let link = if self.hover.is_none()
                && self.hover_split.is_none()
                && !self.hover_sticky
                && self.hover_band.is_none()
            {
                self.link_at(self.mouse.0, self.mouse.1)
            } else {
                None
            };
            if link != self.hover_link {
                self.hover_link = link;
                self.update_cursor_icon();
                self.request_redraw();
            }
        }
    }

    /// 在按键事件到达时记录最近按下的左右 Option 键。
    pub fn track_option_side(&mut self, event: &KeyEvent) {
        if event.state == ElementState::Pressed {
            match event.physical_key {
                PhysicalKey::Code(KeyCode::AltLeft) => self.option_side = Some(OptionSide::Left),
                PhysicalKey::Code(KeyCode::AltRight) => self.option_side = Some(OptionSide::Right),
                _ => {}
            }
        }
    }

    /// 判断当前按下的 Option 键是否应作为 Meta（ESC 前缀）发送。
    fn option_is_meta(&self) -> bool {
        if !cfg!(target_os = "macos") {
            return true;
        }
        match self.config.option_as_meta.unwrap_or(OptionAsMeta::Both) {
            OptionAsMeta::Both => true,
            OptionAsMeta::None => false,
            OptionAsMeta::Left => self.option_side != Some(OptionSide::Right),
            OptionAsMeta::Right => self.option_side == Some(OptionSide::Right),
        }
    }

    /// 折叠或展开当前命令块（优先选区/跳转定位所在块，否则取最后一个带输出的块）。
    fn fold_active_block(&mut self, folded: bool) {
        let Some(tab) = self.tabs.get_mut(self.active) else {
            return;
        };
        let target_id = tab
            .jump
            .or_else(|| {
                tab.selection
                    .and_then(|s| tab.block_at(s.anchor.line))
                    .and_then(|i| tab.blocks.get(i).map(|b| b.id))
            })
            .or_else(|| {
                tab.blocks
                    .iter()
                    .rev()
                    .find(|b| b.output.is_some())
                    .map(|b| b.id)
            });
        if let Some(id) = target_id {
            tab.set_folded(id, folded);
            self.fetch_missing_history();
            self.request_redraw();
        }
    }

    /// 复制指定命令块的命令行文本。
    fn copy_block_command(&mut self, block_id: u32) {
        let Some(text) = self.tabs.get(self.active).and_then(|tab| {
            let b = tab.blocks.iter().find(|b| b.id == block_id)?;
            let trimmed = b.text.trim();
            if !trimmed.is_empty() {
                return Some(trimmed.to_owned());
            }
            tab.line(b.command).map(|l| l.trimmed().to_owned())
        }) else {
            return;
        };
        if let Some(cb) = &mut self.clipboard {
            let _ = cb.set_text(text);
        }
    }

    /// 复制指定命令块的输出内容（如历史行未缓存则先向辅助进程请求）。
    fn copy_block_output(&mut self, block_id: u32) {
        let Some((tab_id, missing)) = self.tabs.get(self.active).and_then(|tab| {
            let b = tab.blocks.iter().find(|b| b.id == block_id)?;
            let start = b.output?.max(tab.history.0);
            let end = tab.block_end(b);
            if end <= start {
                return None;
            }
            let mut miss = (start..end).filter(|&l| tab.line(l).is_none());
            let missing = miss.next().map(|first| {
                let last = miss.next_back().unwrap_or(first);
                (first, last + 1)
            });
            Some((tab.id, missing))
        }) else {
            return;
        };
        if let Some(miss) = missing {
            self.request_history(tab_id, miss, ReqKind::CopyBlockOutput(block_id));
            return;
        }
        self.finish_copy_block_output(tab_id, block_id);
    }

    fn finish_copy_block_output(&mut self, tab_id: u16, block_id: u32) {
        let Some(text) = self.pane_by_id_mut(tab_id).and_then(|tab| {
            let b = tab.blocks.iter().find(|b| b.id == block_id)?;
            let start = b.output?.max(tab.history.0);
            let end = tab.block_end(b);
            if end <= start {
                return None;
            }
            let mut out = String::new();
            for l in start..end {
                let Some(line) = tab.line(l) else { continue };
                if line.wrapped && l + 1 < end {
                    out.push_str(logical_text(line));
                } else {
                    out.push_str(line.trimmed());
                    if l + 1 < end {
                        out.push('\n');
                    }
                }
            }
            Some(out)
        }) else {
            return;
        };
        if let Some(cb) = &mut self.clipboard {
            let _ = cb.set_text(text);
        }
    }

    /// 重新运行指定命令块中的命令。
    fn rerun_block_command(&mut self, block_id: u32) {
        let Some(cmd) = self.tabs.get(self.active).and_then(|tab| {
            let b = tab.blocks.iter().find(|b| b.id == block_id)?;
            let trimmed = b.text.trim();
            (!trimmed.is_empty()).then(|| trimmed.to_owned())
        }) else {
            return;
        };
        let mut bytes = cmd.into_bytes();
        bytes.push(b'\r');
        self.send_input(bytes);
    }

    fn scroll_from_thumb(&mut self, y: f32) {
        let pane_rect = self.active_pane_rect();
        let view = Self::grid_rect_for(pane_rect);
        if let Some(tab) = self.tabs.get_mut(self.active) {
            let max_scroll = tab.max_scroll();
            if max_scroll == 0 || view.h <= 1.0 {
                return;
            }
            let frac = ((y - view.y) / view.h).clamp(0.0, 1.0);
            tab.scroll = ((1.0 - frac) * max_scroll as f32).round() as usize;
            tab.scroll_frac = 0.0;
            tab.clamp_scroll();
        }
        self.fetch_missing_history();
        self.request_redraw();
    }

    fn report_mouse(&mut self, button: TermButton, action: MouseAction, cell: (u16, u16)) -> bool {
        let Some(tab) = self.tabs.get(self.active) else {
            return false;
        };
        let mods = Mods {
            shift: self.modifiers.shift_key(),
            alt: self.modifiers.alt_key(),
            ctrl: self.modifiers.control_key(),
        };
        let mut bytes = Vec::new();
        if input::mouse(button, action, cell, mods, tab.modes, &mut bytes) {
            self.send_input(bytes);
            true
        } else {
            false
        }
    }

    /// 将当前普通 Shell 命令行（含软折行多行命令）内的光标移动到点击位置 `point`。
    ///
    /// 在替代屏幕、进程已退出、程序已开启鼠标上报，或 OSC 133 显示命令正在运行/点击在命令行之前时跳过。
    fn move_shell_cursor_to(&mut self, point: Point) -> bool {
        let bytes = self.tabs.get(self.active).and_then(|tab| {
            if tab.modes.has(Modes::ALT_SCREEN)
                || tab.ended.is_some()
                || input::wants_mouse(tab.modes)
            {
                return None;
            }
            let min_line = if let Some(last) = tab.blocks.last() {
                if last.running() || point.line < last.command {
                    return None;
                }
                last.command
            } else {
                0
            };
            let cursor_line = tab.history.1 + u64::from(tab.cursor.row);
            let mut logical_start = cursor_line;
            while logical_start > min_line
                && tab.line(logical_start - 1).is_some_and(|l| l.wrapped)
            {
                logical_start -= 1;
            }
            let mut logical_end = cursor_line;
            while tab.line(logical_end).is_some_and(|l| l.wrapped)
                && tab.line(logical_end + 1).is_some()
            {
                logical_end += 1;
            }
            if point.line < logical_start || point.line > logical_end {
                return None;
            }
            let (key, steps) = if point.line == cursor_line {
                let line = tab.line(cursor_line)?;
                input::cursor_steps(&line.text, usize::from(tab.cursor.col), point.col)
            } else {
                let offset = |target_line: u64, target_col: usize| -> Option<usize> {
                    let mut chars = 0usize;
                    for lno in logical_start..target_line {
                        let line = tab.line(lno)?;
                        chars += input::cursor_steps(&line.text, 0, usize::MAX).1;
                    }
                    let line = tab.line(target_line)?;
                    chars += input::cursor_steps(&line.text, 0, target_col).1;
                    Some(chars)
                };
                let from = offset(cursor_line, usize::from(tab.cursor.col))?;
                let to = offset(point.line, point.col)?;
                if to > from {
                    (TermKey::Right, to - from)
                } else {
                    (TermKey::Left, from - to)
                }
            };
            if steps == 0 {
                return None;
            }
            let mut out = Vec::new();
            for _ in 0..steps {
                input::encode(key, Mods::default(), tab.modes, tab.keyboard, &mut out);
            }
            (!out.is_empty()).then_some(out)
        });
        let Some(bytes) = bytes else {
            return false;
        };
        self.send_input(bytes);
        true
    }

    /// 处理键盘事件。
    pub fn on_key(&mut self, event: &KeyEvent) {
        if event.state != ElementState::Pressed {
            return;
        }
        let m = self.modifiers;
        let cmd = if cfg!(target_os = "macos") {
            m.super_key()
        } else {
            m.control_key() && m.shift_key()
        };

        if self.confirm.is_some() {
            match event.logical_key {
                Key::Named(NamedKey::Enter) => self.accept_confirm(),
                Key::Named(NamedKey::Escape) => self.dismiss_confirm(),
                _ => {}
            }
            return;
        }
        if self.preview.is_some() {
            self.on_key_preview(event, cmd);
            return;
        }
        if cmd && matches!(event.key_without_modifiers(), Key::Character(c) if c.as_str() == ",") {
            if self.settings.open {
                self.close_settings();
            } else {
                self.dismiss_tooltip();
                self.settings.open(&self.hc_config);
                self.hc_available = self.settings.hc_bin_path.is_some();
            }
            self.request_redraw();
            return;
        }
        if self.settings.open {
            if event.logical_key == Key::Named(NamedKey::Escape) {
                if self.settings.searching() {
                    self.settings.search.set_text("");
                    self.settings.scroll = 0.0;
                } else {
                    self.close_settings();
                }
                self.request_redraw();
                return;
            }
            if self.focus == Focus::SettingsSearch {
                let clip = self.clipboard.as_mut();
                handle_field_key(&mut self.settings.search, event, self.modifiers, cmd, clip);
                self.settings.scroll = 0.0;
                self.reset_blink();
                self.request_redraw();
            }
            return;
        }
        if self.focus == Focus::Rename {
            self.on_key_rename(event, cmd);
            return;
        }
        if self.focus == Focus::Find {
            self.on_key_find(event, cmd);
            return;
        }

        // 终端已退出或崩溃时，按 Enter 重新启动（与 Winc 一致）。
        if event.logical_key == Key::Named(NamedKey::Enter)
            && (self.crashed
                || self
                    .tabs
                    .get(self.active)
                    .is_some_and(|t| t.ended.is_some()))
        {
            self.restart_active_tab();
            return;
        }

        // Shift+PageUp / Shift+PageDown 翻页回滚历史。
        if m.shift_key() && !cmd && !m.control_key() && !m.alt_key() {
            let page_dir = match &event.logical_key {
                Key::Named(NamedKey::PageUp) => Some(1.0),
                Key::Named(NamedKey::PageDown) => Some(-1.0),
                _ => None,
            };
            if let Some(dir) = page_dir {
                if let Some(tab) = self.tabs.get_mut(self.active) {
                    let step = f64::from(tab.grid_rows().saturating_sub(1).max(1) as u32);
                    let (pos, _) = tab.scroll_position();
                    tab.set_scroll_position(pos + dir * step);
                }
                self.fetch_missing_history();
                self.request_redraw();
                return;
            }
        }

        if cmd {
            match event.key_without_modifiers() {
                Key::Named(NamedKey::ArrowUp) => {
                    self.jump_block(true);
                    return;
                }
                Key::Named(NamedKey::ArrowDown) => {
                    self.jump_block(false);
                    return;
                }
                Key::Character(c) => match c.to_ascii_lowercase().as_str() {
                    "n" => {
                        (self.open_window)();
                        return;
                    }
                    "t" => {
                        self.new_tab(Vec::new());
                        return;
                    }
                    "w" if m.shift_key() => {
                        self.request_close_window();
                        return;
                    }
                    "w" => {
                        self.close_active_pane();
                        return;
                    }
                    "d" => {
                        self.split_active_tab();
                        return;
                    }
                    "f" => {
                        self.open_find();
                        return;
                    }
                    "a" => {
                        if let Some(tab) = self.tabs.get_mut(self.active) {
                            tab.select_all();
                            self.request_redraw();
                        }
                        return;
                    }
                    "v" => {
                        self.paste_clipboard();
                        return;
                    }
                    "c" => {
                        self.copy_selection();
                        return;
                    }
                    "k" => {
                        if let (Some(client), Some(tab)) =
                            (&self.client, self.tabs.get(self.active))
                        {
                            client.send(&ToHelper::Clear { tab: tab.id });
                        }
                        return;
                    }
                    "=" | "+" => {
                        self.step_zoom(Some(true));
                        return;
                    }
                    "-" => {
                        self.step_zoom(Some(false));
                        return;
                    }
                    "0" => {
                        self.step_zoom(None);
                        return;
                    }
                    "1" | "2" | "3" | "4" | "5" | "6" | "7" | "8" | "9" if !m.alt_key() => {
                        if let Ok(digit) = c.parse::<usize>()
                            && !self.tabs.is_empty()
                        {
                            let idx = if digit == 9 && self.tabs.len() >= 9 {
                                self.tabs.len() - 1
                            } else {
                                digit - 1
                            };
                            self.activate_tab(idx);
                        }
                        return;
                    }
                    "[" if m.alt_key() => {
                        self.fold_active_block(true);
                        return;
                    }
                    "]" if m.alt_key() => {
                        self.fold_active_block(false);
                        return;
                    }
                    "[" if m.shift_key() => {
                        self.cycle_tab(false);
                        return;
                    }
                    "]" if m.shift_key() => {
                        self.cycle_tab(true);
                        return;
                    }
                    "." if m.shift_key() => {
                        let _ = self.jump_next_attention();
                        return;
                    }
                    "[" => {
                        self.cycle_pane(false);
                        return;
                    }
                    "]" => {
                        self.cycle_pane(true);
                        return;
                    }
                    _ => {}
                },
                _ => {}
            }
        }

        let Some(tab) = self.tabs.get(self.active) else {
            return;
        };
        // 拦截 `Ctrl+\`：避免 `hc attach` 将其解释为 detach，改用 `hc keys` 透传给目标终端。
        if m.control_key()
            && !m.super_key()
            && !m.alt_key()
            && !m.shift_key()
            && matches!(&event.logical_key, Key::Character(c) if c.as_str() == "\\")
            && let Some(hp) = self.hc_panes.get(&tab.id)
            && !hp.addr.is_empty()
        {
            hc::spawn_send_ctrl_backslash(self.hc_config.clone(), hp.addr.clone());
            return;
        }
        let (modes, keyboard) = (tab.modes, tab.keyboard);
        let option_meta = self.option_is_meta();
        if let Some(bytes) = encode_key(event, m, option_meta, modes, keyboard) {
            if let Some(tab) = self.tabs.get_mut(self.active) {
                tab.selection = None;
            }
            self.send_input(bytes);
        }
    }

    fn close_settings(&mut self) {
        self.settings.close();
        self.ime.field_preedit.clear();
        if self.focus == Focus::SettingsSearch {
            self.focus = Focus::Terminal;
        }
    }

    /// 安装、更新或卸载 `/usr/local/bin/tinc` 命令行入口；权限不足时自动弹出 macOS 系统授权对话框。
    #[cfg(target_os = "macos")]
    fn toggle_shell_command(&mut self) {
        use crate::shell_command::{self, Done, InstallStatus, Outcome};

        if self.settings.shell_command_busy {
            return;
        }
        let Some(placement) = shell_command::placement() else {
            return;
        };
        let installing = self.settings.shell_command_status != InstallStatus::Installed;
        let outcome = if installing {
            shell_command::install(&placement)
        } else {
            shell_command::uninstall(&placement)
        };
        if outcome == Outcome::Denied {
            self.settings.shell_command_busy = true;
            self.settings.shell_command_notice = None;
            let notify = Arc::clone(&self.notify_shell_command);
            let _ = std::thread::Builder::new()
                .name("tinc-shell-cmd".to_owned())
                .spawn(move || {
                    let outcome = shell_command::run_authorized(&placement, installing);
                    notify(Done { outcome });
                });
            self.request_redraw();
            return;
        }
        self.on_shell_command_done(Done { outcome: Some(outcome) });
    }

    /// 处理 `/usr/local/bin/tinc` 安装或卸载结果并刷新「关于」页状态与提示。
    #[cfg(target_os = "macos")]
    pub(crate) fn on_shell_command_done(&mut self, done: crate::shell_command::Done) {
        use crate::shell_command::{self, Outcome};

        self.settings.shell_command_busy = false;
        self.settings.shell_command_status = shell_command::current_status();
        self.settings.shell_command_notice = done.outcome.map(|outcome| match outcome {
            Outcome::Installed => ("已安装至 /usr/local/bin/tinc".to_owned(), false),
            Outcome::Uninstalled => ("已卸载 /usr/local/bin/tinc".to_owned(), false),
            Outcome::NotInstalled => ("尚未安装 tinc 命令".to_owned(), false),
            Outcome::Occupied => ("/usr/local/bin/tinc 已被其他程序占用".to_owned(), true),
            Outcome::Denied => ("权限不足，未能写入 /usr/local/bin".to_owned(), true),
            Outcome::Failed(err) => (format!("操作失败：{err}"), true),
        });
        self.request_redraw();
    }

    /// 在后台下载并安装（或更新）`herdr-core` 到 `~/.local/bin`。
    fn install_herdr_core(&mut self) {
        if self.settings.hc_installing || !hc::can_install() {
            return;
        }
        self.settings.hc_installing = true;
        self.settings.hc_install_notice = None;
        hc::spawn_install(self.hc_tx.clone(), Arc::clone(&self.wake));
        self.request_redraw();
    }

    /// 打开高清图片预览浮层（可预览单张或多张本地图片）。
    pub fn open_preview(&mut self, paths: Vec<PathBuf>, title: Option<String>) {
        if paths.is_empty() {
            return;
        }
        self.dismiss_tooltip();
        self.finish_rename(true);
        self.preview = Some(preview::PreviewUi::new(paths, title));
        if let Some(window) = &self.window {
            window.focus_window();
        }
        self.update_cursor_icon();
        self.request_redraw();
    }

    /// 关闭高清图片预览浮层。
    pub fn close_preview(&mut self) {
        if self.preview.take().is_some() {
            self.update_cursor_icon();
            self.request_redraw();
        }
    }

    fn on_key_preview(&mut self, event: &KeyEvent, cmd: bool) {
        if cmd && matches!(event.key_without_modifiers(), Key::Character(c) if c.eq_ignore_ascii_case("c")) {
            if let Some(preview) = &mut self.preview {
                preview.copy_to_clipboard();
                self.request_redraw();
            }
            return;
        }
        match &event.logical_key {
            Key::Named(NamedKey::Escape | NamedKey::Space) => {
                self.close_preview();
            }
            Key::Named(NamedKey::ArrowLeft) => {
                if let Some(preview) = &mut self.preview {
                    preview.step(-1);
                    self.request_redraw();
                }
            }
            Key::Named(NamedKey::ArrowRight) => {
                if let Some(preview) = &mut self.preview {
                    preview.step(1);
                    self.request_redraw();
                }
            }
            _ => {
                if let Key::Character(c) = event.key_without_modifiers() {
                    match c.as_str() {
                        "=" | "+" => {
                            if let Some(preview) = &mut self.preview {
                                preview.zoom_by(1.25);
                                self.request_redraw();
                            }
                        }
                        "-" => {
                            if let Some(preview) = &mut self.preview {
                                preview.zoom_by(0.8);
                                self.request_redraw();
                            }
                        }
                        "0" => {
                            if let Some(preview) = &mut self.preview {
                                preview.reset_view();
                                self.request_redraw();
                            }
                        }
                        _ => {}
                    }
                }
            }
        }
    }

    fn on_key_rename(&mut self, event: &KeyEvent, cmd: bool) {
        match &event.logical_key {
            Key::Named(NamedKey::Enter) => self.finish_rename(true),
            Key::Named(NamedKey::Escape) => self.finish_rename(false),
            _ => {
                if let Some((_, field)) = &mut self.rename {
                    let clip = self.clipboard.as_mut();
                    handle_field_key(field, event, self.modifiers, cmd, clip);
                    self.reset_blink();
                    self.request_redraw();
                }
            }
        }
    }

    fn on_key_find(&mut self, event: &KeyEvent, cmd: bool) {
        match &event.logical_key {
            Key::Named(NamedKey::Escape) => self.close_find(),
            Key::Named(NamedKey::Enter) => {
                self.step_find(!self.modifiers.shift_key());
            }
            _ => {
                let mut changed = false;
                if let Some(find) = &mut self.find {
                    let before = find.field.text().to_owned();
                    let clip = self.clipboard.as_mut();
                    handle_field_key(&mut find.field, event, self.modifiers, cmd, clip);
                    changed = find.field.text() != before;
                }
                if changed {
                    self.recompute_find();
                }
                self.reset_blink();
                self.request_redraw();
            }
        }
    }

    fn paste_clipboard(&mut self) {
        let Some(cb) = self.clipboard.as_mut() else {
            return;
        };
        let Some((pane, modes)) = self.tabs.get(self.active).map(|t| (t.id, t.modes)) else {
            return;
        };
        // 剪贴板里没有文字时（比如刚截的图）仍然走粘贴编码：开了括号粘贴的程序会收到空括号
        // 粘贴，借此知道用户按了粘贴并自己读系统剪贴板（如 Claude Code、Codex）；未开括号粘贴
        // 时编码为空，不会往终端写任何字节。
        let text = cb.get_text().unwrap_or_default();
        if input::paste_needs_confirm(&text, modes) {
            let lines = text.lines().count().max(2);
            self.open_confirm(
                "确认粘贴多行内容？".to_owned(),
                format!("剪贴板内容包含 {lines} 行，直接粘贴到终端可能会立即执行其中的命令。"),
                "粘贴".to_owned(),
                false,
                ConfirmAction::Paste { pane, text },
            );
            return;
        }
        let mut bytes = Vec::new();
        input::paste(&text, modes, &mut bytes);
        self.send_input(bytes);
    }

    fn copy_selection(&mut self) {
        let Some(tab) = self.tabs.get(self.active) else {
            return;
        };
        let tab_id = tab.id;
        match tab.selected_text() {
            Ok(Some(text)) => {
                if let Some(cb) = &mut self.clipboard {
                    let _ = cb.set_text(text);
                }
            }
            Ok(None) => {}
            Err(range) => {
                self.request_history(tab_id, range, ReqKind::Copy);
            }
        }
    }

    /// 处理输入法组字更新（`Ime::Preedit`）。
    pub fn on_ime_preedit(&mut self, text: &str, cursor: Option<(usize, usize)>) {
        self.preedit_cursor = cursor;
        match self.focus {
            Focus::Terminal => {
                self.preedit.clear();
                self.preedit.push_str(text);
            }
            Focus::Find | Focus::Rename | Focus::SettingsSearch => {
                self.ime.field_preedit.clear();
                self.ime.field_preedit.push_str(text);
            }
        }
        self.reset_blink();
        self.request_redraw();
    }

    /// 处理输入法提交的文字（`Ime::Commit`）。
    pub fn on_ime_commit(&mut self, text: &str) {
        self.preedit.clear();
        self.ime.field_preedit.clear();
        self.preedit_cursor = None;
        match self.focus {
            Focus::SettingsSearch => {
                self.settings.search.insert(text);
                self.settings.scroll = 0.0;
                self.reset_blink();
                self.request_redraw();
            }
            Focus::Rename => {
                if let Some((_, field)) = &mut self.rename {
                    field.insert(text);
                    self.reset_blink();
                    self.request_redraw();
                }
            }
            Focus::Find => {
                if let Some(find) = &mut self.find {
                    find.field.insert(text);
                    self.recompute_find();
                    self.reset_blink();
                    self.request_redraw();
                }
            }
            Focus::Terminal => {
                if !self.settings.open {
                    if let Some(tab) = self.tabs.get_mut(self.active) {
                        tab.selection = None;
                    }
                    self.send_input(text.as_bytes().to_vec());
                }
            }
        }
    }

    /// 返回顶栏或查找条按钮对应的工具提示文案与快捷键（与 Winc 保持一致）。
    pub(crate) fn tooltip_spec(hit: HeaderHit) -> Option<(&'static str, Option<&'static str>)> {
        let mac = cfg!(target_os = "macos");
        Some(match hit {
            HeaderHit::New => ("新建终端", Some(if mac { "⌘T" } else { "Ctrl+Shift+T" })),
            HeaderHit::ConnectMenu => ("连接到 SSH 主机", None),
            HeaderHit::Split => ("拆分终端", Some(if mac { "⌘D" } else { "Ctrl+Shift+D" })),
            HeaderHit::Find => ("查找", Some(if mac { "⌘F" } else { "Ctrl+Shift+F" })),
            HeaderHit::Close(_) => ("关闭标签", Some(if mac { "⌘W" } else { "Ctrl+Shift+W" })),
            HeaderHit::FindPrev => ("上一处", Some("⇧↩")),
            HeaderHit::FindNext => ("下一处", Some("↩")),
            HeaderHit::FindClose => ("关闭", Some("Esc")),
            HeaderHit::FindCase => ("区分大小写", None),
            HeaderHit::FindWord => ("全字匹配", None),
            HeaderHit::FindRegex => ("使用正则表达式", None),
            HeaderHit::DismissError => ("关闭提示", None),
            HeaderHit::Tab(_) | HeaderHit::Restart | HeaderHit::FindBar => return None,
        })
    }

    /// 当前工具提示的淡入不透明度（0–1，与 Winc 一致）。
    pub(crate) fn tooltip_opacity(&self) -> f32 {
        let Some(since) = self.tooltip.since else {
            return 0.0;
        };
        let elapsed = since.elapsed();
        if elapsed < TOOLTIP_DELAY {
            return 0.0;
        }
        if self.config.ui_animations == Some(false) {
            return 1.0;
        }
        ((elapsed - TOOLTIP_DELAY).as_secs_f32() / TOOLTIP_FADE.as_secs_f32()).min(1.0)
    }

    /// 工具提示离开时的平滑淡出不透明度（smoothstep，与 Winc 一致）。
    pub(crate) fn tooltip_fade_out(&self, at: Instant) -> f32 {
        if self.config.ui_animations == Some(false) {
            return 0.0;
        }
        let t = (at.elapsed().as_secs_f32() / TOOLTIP_FADE.as_secs_f32()).min(1.0);
        1.0 - t * t * (3.0 - 2.0 * t)
    }

    fn update_tooltip_hover(&mut self, next: Option<HeaderHit>) {
        if next.and_then(Self::tooltip_spec).is_none() {
            if self.tooltip.shown
                && let Some((rect, label, shortcut)) = self.tooltip.last.take()
                && self.config.ui_animations != Some(false)
            {
                self.tooltip.leaving = Some((rect, label, shortcut, Instant::now()));
            }
            self.tooltip.since = None;
            self.tooltip.shown = false;
            return;
        }
        self.tooltip.leaving = None;
        if !self.tooltip.shown {
            self.tooltip.since = Some(Instant::now());
        }
    }

    fn dismiss_tooltip(&mut self) {
        self.tooltip.since = None;
        self.tooltip.shown = false;
        self.tooltip.last = None;
        self.tooltip.leaving = None;
    }

    /// 处理鼠标离开窗口。
    pub fn on_cursor_left(&mut self) {
        if self.hover.is_some()
            || self.hover_split.is_some()
            || self.hover_band.is_some()
            || self.hover_sticky
            || self.hover_link.is_some()
            || self.tooltip.since.is_some()
        {
            self.hover = None;
            self.hover_split = None;
            self.hover_band = None;
            self.hover_sticky = false;
            self.hover_link = None;
            self.update_tooltip_hover(None);
            self.update_cursor_icon();
            self.request_redraw();
        }
    }

    fn update_cursor_icon(&self) {
        let Some(window) = &self.window else {
            return;
        };
        let icon = if let Some(confirm) = &self.confirm {
            if confirm.hover.is_some() {
                CursorIcon::Pointer
            } else {
                CursorIcon::Default
            }
        } else if let Some(preview) = &self.preview {
            if preview.dragging {
                CursorIcon::Grabbing
            } else {
                match preview.hover {
                    Some(preview::PreviewHit::Canvas) if preview.zoom > 1.0 => CursorIcon::Grab,
                    Some(preview::PreviewHit::Canvas | preview::PreviewHit::Card) | None => {
                        CursorIcon::Default
                    }
                    Some(_) => CursorIcon::Pointer,
                }
            }
        } else if self.settings.open {
            match self.settings.hover {
                Some(settings::Hit::Search) => CursorIcon::Text,
                Some(settings::Hit::Card) | None => CursorIcon::Default,
                Some(_) => CursorIcon::Pointer,
            }
        } else if matches!(self.drag, Drag::Tab { active: true, .. }) {
            CursorIcon::Grabbing
        } else if self.hover_split.is_some() || matches!(self.drag, Drag::Split(_)) {
            CursorIcon::ColResize
        } else if self.hover.is_some()
            || self.hover_band.is_some()
            || self.hover_sticky
            || self.hover_link.is_some()
        {
            CursorIcon::Pointer
        } else if self.mouse.1 >= TOP_BAR {
            CursorIcon::Text
        } else {
            CursorIcon::Default
        };
        window.set_cursor(icon);
    }

    /// 处理鼠标移动。
    pub fn on_cursor_moved(&mut self, x: f32, y: f32) {
        self.mouse = (x, y);
        if let Some(confirm) = &mut self.confirm {
            let hit = confirm.hit_at(x, y);
            if hit != confirm.hover {
                confirm.hover = hit;
                self.update_cursor_icon();
                self.request_redraw();
            }
            return;
        }
        if let Some(preview) = &mut self.preview {
            if preview.dragging {
                let dx = x - preview.drag_origin.0;
                let dy = y - preview.drag_origin.1;
                preview.pan = (preview.pan_origin.0 + dx, preview.pan_origin.1 + dy);
                self.request_redraw();
                return;
            }
            let hit = preview.hit_at(x, y);
            if hit != preview.hover {
                preview.hover = hit;
                self.update_cursor_icon();
                self.request_redraw();
            }
            return;
        }
        if self.settings.open {
            let hit = self.settings.hit_at(x, y);
            if hit != self.settings.hover {
                self.settings.hover = hit;
                self.update_cursor_icon();
                self.request_redraw();
            }
            return;
        }
        match self.drag {
            Drag::Split(index) => {
                self.drag_split(index, x);
                return;
            }
            Drag::Scrollbar => {
                self.scroll_from_thumb(y);
                return;
            }
            Drag::Tab {
                mut index,
                origin_x,
                grab_offset,
                mut active,
            } => {
                if !active && (x - origin_x).abs() >= 6.0 {
                    active = true;
                    self.dismiss_tooltip();
                    self.update_cursor_icon();
                }
                if active {
                    if index > 0
                        && let Some(prev) = self.tab_rects.get(index - 1)
                        && x < prev.x + prev.w * 0.5
                    {
                        self.tabs.swap(index, index - 1);
                        index -= 1;
                        self.active = index;
                    } else if index + 1 < self.tabs.len()
                        && let Some(next) = self.tab_rects.get(index + 1)
                        && x > next.x + next.w * 0.5
                    {
                        self.tabs.swap(index, index + 1);
                        index += 1;
                        self.active = index;
                    }
                }
                self.drag = Drag::Tab {
                    index,
                    origin_x,
                    grab_offset,
                    active,
                };
                if active {
                    self.request_redraw();
                }
                return;
            }
            Drag::Select => {
                let grid = Self::grid_rect_for(self.active_pane_rect());
                if y < grid.y || y > grid.bottom() {
                    if self.auto_scroll_at.is_none() {
                        self.auto_scroll_at = Some(Instant::now() + Duration::from_millis(40));
                    }
                } else {
                    self.auto_scroll_at = None;
                }
                if let Some(point) = self.point_at(x, y)
                    && let Some(tab) = self.tabs.get_mut(self.active)
                    && let Some(sel) = &mut tab.selection
                    && sel.head != point
                {
                    sel.head = point;
                    self.request_redraw_with(perf::RedrawCause::MouseMove);
                }
                return;
            }
            Drag::TermMouse(button) => {
                if let Some(cell) = self.screen_cell_at(x, y)
                    && self.last_mouse_cell != Some(cell)
                {
                    self.last_mouse_cell = Some(cell);
                    self.report_mouse(button, MouseAction::Motion, cell);
                }
                return;
            }
            Drag::None => {}
        }

        let hit = self
            .header_hits
            .iter()
            .find(|(rect, _)| rect.contains(x, y))
            .map(|&(_, hit)| hit);
        let split = if hit.is_none() {
            self.split_at(x, y)
        } else {
            None
        };
        let sticky = hit.is_none() && split.is_none() && self.sticky_at(x, y);
        let band = if hit.is_none() && split.is_none() && !sticky {
            self.band_at(x, y)
        } else {
            None
        };
        let link = if hit.is_none() && split.is_none() && !sticky && band.is_none() {
            self.link_at(x, y)
        } else {
            None
        };
        if hit != self.hover
            || split != self.hover_split
            || band != self.hover_band
            || sticky != self.hover_sticky
            || link != self.hover_link
        {
            if hit != self.hover {
                self.update_tooltip_hover(hit);
            }
            self.hover = hit;
            self.hover_split = split;
            self.hover_band = band;
            self.hover_sticky = sticky;
            self.hover_link = link;
            self.update_cursor_icon();
            self.request_redraw_with(perf::RedrawCause::MouseMove);
        }
        if hit.is_none()
            && split.is_none()
            && self
                .tabs
                .get(self.active)
                .is_some_and(|t| t.modes.has(Modes::MOUSE_MOTION))
            && let Some(cell) = self.screen_cell_at(x, y)
            && self.last_mouse_cell != Some(cell)
        {
            self.last_mouse_cell = Some(cell);
            self.report_mouse(TermButton::None, MouseAction::Motion, cell);
        }
    }

    /// 处理鼠标按键。
    pub fn on_mouse_input(&mut self, state: ElementState, button: MouseButton) {
        let (x, y) = self.mouse;
        if self.confirm.is_some() {
            if state == ElementState::Pressed && button == MouseButton::Left {
                match self.confirm.as_ref().and_then(|c| c.hit_at(x, y)) {
                    Some(ConfirmHit::Confirm) => self.accept_confirm(),
                    Some(ConfirmHit::Cancel) => self.dismiss_confirm(),
                    None => {}
                }
            }
            return;
        }
        if self.preview.is_some() {
            if state == ElementState::Released {
                if let Some(preview) = &mut self.preview
                    && preview.dragging
                {
                    preview.dragging = false;
                    self.update_cursor_icon();
                    self.request_redraw();
                }
                return;
            }
            if button == MouseButton::Left {
                let hit = self.preview.as_ref().and_then(|p| p.hit_at(x, y));
                match hit {
                    Some(preview::PreviewHit::Close | preview::PreviewHit::Backdrop) => {
                        self.close_preview();
                    }
                    Some(preview::PreviewHit::Prev) => {
                        if let Some(preview) = &mut self.preview {
                            preview.step(-1);
                            self.request_redraw();
                        }
                    }
                    Some(preview::PreviewHit::Next) => {
                        if let Some(preview) = &mut self.preview {
                            preview.step(1);
                            self.request_redraw();
                        }
                    }
                    Some(preview::PreviewHit::ZoomOut) => {
                        if let Some(preview) = &mut self.preview {
                            preview.zoom_by(0.8);
                            self.request_redraw();
                        }
                    }
                    Some(preview::PreviewHit::ZoomReset) => {
                        if let Some(preview) = &mut self.preview {
                            preview.reset_view();
                            self.request_redraw();
                        }
                    }
                    Some(preview::PreviewHit::ZoomIn) => {
                        if let Some(preview) = &mut self.preview {
                            preview.zoom_by(1.25);
                            self.request_redraw();
                        }
                    }
                    Some(preview::PreviewHit::CopyImage) => {
                        if let Some(preview) = &mut self.preview {
                            preview.copy_to_clipboard();
                            self.request_redraw();
                        }
                    }
                    Some(preview::PreviewHit::RevealFinder) => {
                        if let Some(preview) = &self.preview {
                            preview.reveal_in_finder();
                        }
                    }
                    Some(preview::PreviewHit::Canvas) => {
                        if let Some(preview) = &mut self.preview
                            && preview.zoom > 1.0
                        {
                            preview.dragging = true;
                            preview.drag_origin = (x, y);
                            preview.pan_origin = preview.pan;
                            self.update_cursor_icon();
                        }
                    }
                    Some(preview::PreviewHit::Card) | None => {}
                }
            }
            return;
        }
        if self.settings.open {
            if state == ElementState::Pressed && button == MouseButton::Left {
                if let Some(hit) = self.settings.hit_at(x, y) {
                    let effect = settings::apply_hit(
                        &mut self.settings,
                        hit,
                        &mut self.config,
                        &mut self.hc_config,
                        &mut self.prefs,
                        &self.themes,
                    );
                    match effect {
                        settings::HitEffect::ConfigChanged => {
                            if self.focus == Focus::SettingsSearch {
                                self.focus = Focus::Terminal;
                            }
                            self.save_config();
                        }
                        settings::HitEffect::HcConfigChanged => {
                            if self.focus == Focus::SettingsSearch {
                                self.focus = Focus::Terminal;
                            }
                            self.hc_config.save();
                            self.hc_available = hc::is_available(&self.hc_config);
                            self.request_redraw();
                        }
                        settings::HitEffect::PrefsChanged => {
                            if self.focus == Focus::SettingsSearch {
                                self.focus = Focus::Terminal;
                            }
                            self.prefs.save();
                            self.request_redraw();
                        }
                        settings::HitEffect::FocusSearch => {
                            self.focus = Focus::SettingsSearch;
                            self.reset_blink();
                            self.request_redraw();
                        }
                        settings::HitEffect::OpenUiFontMenu => {
                            if self.focus == Focus::SettingsSearch {
                                self.focus = Focus::Terminal;
                            }
                            self.show_ui_font_menu();
                        }
                        settings::HitEffect::OpenTermFontMenu => {
                            if self.focus == Focus::SettingsSearch {
                                self.focus = Focus::Terminal;
                            }
                            self.show_term_font_menu();
                        }
                        settings::HitEffect::OpenDefaultShellMenu => {
                            if self.focus == Focus::SettingsSearch {
                                self.focus = Focus::Terminal;
                            }
                            self.show_default_shell_menu();
                        }
                        settings::HitEffect::OpenStartFolderMenu => {
                            if self.focus == Focus::SettingsSearch {
                                self.focus = Focus::Terminal;
                            }
                            self.show_start_folder_menu();
                        }
                        #[cfg(target_os = "macos")]
                        settings::HitEffect::ToggleDefaultTerminal => {
                            let next = !self.settings.default_terminal;
                            let _ = crate::macos::set_default_terminal(next);
                            self.settings.default_terminal = crate::macos::is_default_terminal();
                            self.request_redraw();
                        }
                        #[cfg(target_os = "macos")]
                        settings::HitEffect::ToggleShellCommand => {
                            self.toggle_shell_command();
                        }
                        settings::HitEffect::InstallHerdrCore => {
                            self.install_herdr_core();
                        }
                        settings::HitEffect::CopyVersion => {
                            if let Some(cb) = &mut self.clipboard {
                                let _ = cb.set_text(format!("Tinc {}", winc_version::VERSION));
                            }
                            self.request_redraw();
                        }
                        settings::HitEffect::None => {
                            if !self.settings.open && self.focus == Focus::SettingsSearch {
                                self.focus = Focus::Terminal;
                            } else if hit != settings::Hit::Search
                                && self.focus == Focus::SettingsSearch
                            {
                                self.focus = Focus::Terminal;
                            }
                            self.request_redraw();
                        }
                    }
                }
            }
            return;
        }
        if state == ElementState::Released {
            self.auto_scroll_at = None;
            match std::mem::replace(&mut self.drag, Drag::None) {
                Drag::Select => {
                    if let Some(point) = self.pending_click_move.take() {
                        let is_plain_click = self.tabs.get(self.active).is_some_and(|tab| {
                            tab.selection.as_ref().is_some_and(|sel| {
                                sel.unit == Unit::Char && sel.anchor == point && sel.head == point
                            })
                        });
                        if is_plain_click && self.move_shell_cursor_to(point) {
                            if let Some(tab) = self.tabs.get_mut(self.active) {
                                tab.selection = None;
                            }
                            self.request_redraw();
                        }
                    }
                    if self.config.terminal_copy_on_select == Some(true) {
                        self.copy_selection();
                    }
                }
                Drag::TermMouse(btn) => {
                    if let Some(cell) = self.screen_cell_at(x, y) {
                        self.report_mouse(btn, MouseAction::Release, cell);
                    }
                }
                Drag::Tab { active: true, .. } => {
                    self.request_redraw();
                }
                Drag::Tab { .. } | Drag::Split(_) | Drag::Scrollbar | Drag::None => {}
            }
            self.update_cursor_icon();
            return;
        }

        self.pending_click_move = None;
        self.dismiss_tooltip();
        let now = Instant::now();
        let count = match self.last_click {
            Some(prev)
                if now.duration_since(prev.at) <= MULTI_CLICK
                    && (prev.x - x).hypot(prev.y - y) <= 6.0 =>
            {
                (prev.count % 3) + 1
            }
            _ => 1,
        };
        self.last_click = Some(Click { at: now, x, y, count });

        if button == MouseButton::Middle
            && let Some(&(_, HeaderHit::Tab(i))) =
                self.header_hits.iter().find(|(r, _)| r.contains(x, y))
        {
            self.close_tab(i);
            return;
        }

        if button == MouseButton::Left {
            if let Some(&(rect, hit)) = self.header_hits.iter().find(|(r, _)| r.contains(x, y)) {
                match hit {
                    HeaderHit::Tab(i) => {
                        self.activate_tab(i);
                        if count == 2 {
                            self.start_rename(i);
                        } else if self.tabs.len() > 1 {
                            let grab_offset = self
                                .tab_rects
                                .get(i)
                                .map_or(0.0, |r| (x - r.x).clamp(0.0, r.w));
                            self.drag = Drag::Tab {
                                index: i,
                                origin_x: x,
                                grab_offset,
                                active: false,
                            };
                        }
                    }
                    HeaderHit::Close(i) => self.close_tab(i),
                    HeaderHit::New => self.new_tab(Vec::new()),
                    HeaderHit::ConnectMenu => self.show_connect_menu(rect.x, rect.bottom() + 2.0),
                    HeaderHit::Split => self.split_active_tab(),
                    HeaderHit::Find => {
                        if self.find.is_some() {
                            self.close_find();
                        } else {
                            self.open_find();
                        }
                    }
                    HeaderHit::Restart => self.restart_active_tab(),
                    HeaderHit::FindPrev => self.step_find(true),
                    HeaderHit::FindNext => self.step_find(false),
                    HeaderHit::FindClose => self.close_find(),
                    HeaderHit::FindCase => {
                        if let Some(find) = &mut self.find {
                            find.case_sensitive = !find.case_sensitive;
                        }
                        self.recompute_find();
                        self.request_redraw();
                    }
                    HeaderHit::FindWord => {
                        if let Some(find) = &mut self.find {
                            find.whole_word = !find.whole_word;
                        }
                        self.recompute_find();
                        self.request_redraw();
                    }
                    HeaderHit::FindRegex => {
                        if let Some(find) = &mut self.find {
                            find.regex = !find.regex;
                        }
                        self.recompute_find();
                        self.request_redraw();
                    }
                    HeaderHit::FindBar => {
                        self.focus = Focus::Find;
                        self.reset_blink();
                        self.request_redraw();
                    }
                    HeaderHit::DismissError => {
                        self.error = None;
                        self.error_until = None;
                        self.request_redraw();
                    }
                }
                return;
            }
            if y < TOP_BAR {
                self.finish_rename(true);
                let is_double = self
                    .title_click
                    .is_some_and(|at| now.duration_since(at) <= MULTI_CLICK);
                self.title_click = if is_double { None } else { Some(now) };
                if let Some(window) = &self.window {
                    if is_double {
                        window.set_maximized(!window.is_maximized());
                    } else {
                        let _ = window.drag_window();
                    }
                }
                return;
            }
            self.finish_rename(true);
            if self.focus == Focus::Find {
                self.focus = Focus::Terminal;
            }
            if let Some(idx) = self.split_at(x, y) {
                if count == 2 {
                    self.reset_split(idx);
                } else {
                    self.drag = Drag::Split(idx);
                }
                self.update_cursor_icon();
                return;
            }
            if let Some(tab) = self.tabs.get(self.active) {
                let rects = self.pane_rects(tab);
                if let Some(at) = rects.iter().position(|r| r.contains(x, y))
                    && at != tab.pane_at()
                {
                    self.focus_pane(at);
                }
            }
            // 点击吸顶命令行：跳回该命令开头。
            if self.sticky_at(x, y) {
                if let Some(tab) = self.tabs.get_mut(self.active)
                    && let Some(idx) = tab.sticky()
                    && let Some(block) = tab.blocks.get(idx)
                {
                    let cmd_line = block.command;
                    tab.reveal(cmd_line);
                }
                self.fetch_missing_history();
                self.request_redraw();
                return;
            }
            // 按住 ⌘ 点击 OSC 8、纯文本链接或本地图片路径：图片在 Tinc 内置浮层预览，其他链接由系统打开。
            if let Some(link) = self.link_at(x, y) {
                if let Some(path) = link.uri.strip_prefix("tinc-preview://") {
                    self.open_preview(vec![PathBuf::from(path)], None);
                } else if let Some(path) = link.uri.strip_prefix("file://")
                    && preview::is_image_path(Path::new(path))
                    && Path::new(path).is_file()
                {
                    self.open_preview(vec![PathBuf::from(path)], None);
                } else {
                    open_url(&link.uri);
                }
                return;
            }
            // 点击右侧滚动条轨道或滑块：开始拖动。
            let pane_rect = self.active_pane_rect();
            if self
                .tabs
                .get(self.active)
                .and_then(|t| self.scrollbar_thumb_for(t, pane_rect))
                .is_some()
                && x >= pane_rect.right() - 10.0
                && y >= pane_rect.y
                && y <= pane_rect.bottom()
            {
                self.drag = Drag::Scrollbar;
                self.scroll_from_thumb(y);
                return;
            }
            if let Some(block_idx) = self.band_at(x, y) {
                if let Some(tab) = self.tabs.get_mut(self.active) {
                    if self.modifiers.shift_key() {
                        if tab.select_output(block_idx) {
                            self.request_redraw();
                        }
                    } else if let Some(block) = tab.blocks.get(block_idx) {
                        let id = block.id;
                        let folded = !tab.folded.contains(&id);
                        tab.set_folded(id, folded);
                        self.request_redraw();
                    }
                }
                return;
            }
            let wants_mouse = self
                .tabs
                .get(self.active)
                .is_some_and(|t| input::wants_mouse(t.modes))
                && !self.modifiers.shift_key();
            if wants_mouse && let Some(cell) = self.screen_cell_at(x, y) {
                self.last_mouse_cell = Some(cell);
                self.report_mouse(TermButton::Left, MouseAction::Press, cell);
                self.drag = Drag::TermMouse(TermButton::Left);
                return;
            }
            // ⌥+单击命令行：始终允许在当前逻辑命令行（含折行）内把 Shell 光标移到点击位置。
            if self.modifiers.alt_key()
                && !self.modifiers.super_key()
                && !self.modifiers.control_key()
                && let Some(point) = self.point_at(x, y)
                && self.move_shell_cursor_to(point)
            {
                return;
            }
            if let Some(point) = self.point_at(x, y)
                && let Some(tab) = self.tabs.get_mut(self.active)
            {
                if self.modifiers.shift_key()
                    && let Some(sel) = &mut tab.selection
                {
                    sel.head = point;
                    sel.unit = Unit::Char;
                } else {
                    let unit = match count {
                        2 => Unit::Word,
                        3 => Unit::Line,
                        _ => Unit::Char,
                    };
                    tab.selection = Some(Selection {
                        anchor: point,
                        head: point,
                        unit,
                    });
                    if self.prefs.click_to_move_cursor
                        && count == 1
                        && !self.modifiers.shift_key()
                        && !self.modifiers.alt_key()
                        && !self.modifiers.super_key()
                        && !self.modifiers.control_key()
                    {
                        self.pending_click_move = Some(point);
                    }
                }
                self.drag = Drag::Select;
                self.request_redraw();
            }
        } else if matches!(button, MouseButton::Right | MouseButton::Middle) {
            let term_btn = if button == MouseButton::Right {
                TermButton::Right
            } else {
                TermButton::Middle
            };
            let wants_mouse = self
                .tabs
                .get(self.active)
                .is_some_and(|t| input::wants_mouse(t.modes))
                && !self.modifiers.shift_key();
            if wants_mouse && let Some(cell) = self.screen_cell_at(x, y) {
                self.last_mouse_cell = Some(cell);
                self.report_mouse(term_btn, MouseAction::Press, cell);
                self.drag = Drag::TermMouse(term_btn);
                return;
            }
            if button == MouseButton::Right {
                if y >= TOP_BAR
                    && self.config.terminal_right_click == Some(TerminalRightClick::CopyOrPaste)
                    && !self.modifiers.alt_key()
                {
                    let has_sel = self
                        .tabs
                        .get(self.active)
                        .is_some_and(|t| t.selection_range().is_some());
                    if self.config.terminal_copy_on_select != Some(true) && has_sel {
                        self.copy_selection();
                        if let Some(tab) = self.tabs.get_mut(self.active) {
                            tab.selection = None;
                        }
                        self.request_redraw();
                    } else {
                        self.paste_clipboard();
                    }
                    return;
                }
                self.show_context_menu(x, y);
            }
        }
    }

    /// 执行顶部菜单栏或右键菜单触发的命令。
    pub fn execute_menu_command(&mut self, cmd: MenuCommand) {
        match cmd {
            MenuCommand::Settings => {
                if self.settings.open {
                    self.close_settings();
                } else {
                    self.dismiss_tooltip();
                    self.settings.open(&self.hc_config);
                    self.hc_available = self.settings.hc_bin_path.is_some();
                }
                self.request_redraw();
            }
            MenuCommand::Shortcuts => {
                self.dismiss_tooltip();
                self.settings.page = settings::Page::Shortcuts;
                self.settings.open(&self.hc_config);
                self.hc_available = self.settings.hc_bin_path.is_some();
                self.request_redraw();
            }
            MenuCommand::About => {
                self.dismiss_tooltip();
                self.settings.page = settings::Page::About;
                self.settings.open(&self.hc_config);
                self.hc_available = self.settings.hc_bin_path.is_some();
                self.request_redraw();
            }
            MenuCommand::NewTab => self.new_tab(Vec::new()),
            MenuCommand::NewTabWithShell(idx) => {
                if let Some(choice) = self.shells.get(idx).cloned() {
                    let cwd = self
                        .tabs
                        .get(self.active)
                        .map(|t| t.cwd.clone())
                        .unwrap_or_default();
                    self.new_tab_with_shell(cwd, Some((choice.program, choice.args)));
                }
            }
            MenuCommand::NewWindow => (self.open_window)(),
            MenuCommand::SplitRight => self.split_active_tab(),
            MenuCommand::ClosePane => self.close_active_pane(),
            MenuCommand::CloseWindow => self.request_close_window(),
            MenuCommand::Copy => match self.focus {
                Focus::SettingsSearch => {
                    if let Some(cb) = &mut self.clipboard
                        && !self.settings.search.selected_text().is_empty()
                    {
                        let _ = cb.set_text(self.settings.search.selected_text().to_owned());
                    }
                }
                Focus::Rename => {
                    if let (Some((_, field)), Some(cb)) = (&self.rename, &mut self.clipboard)
                        && !field.selected_text().is_empty()
                    {
                        let _ = cb.set_text(field.selected_text().to_owned());
                    }
                }
                Focus::Find => {
                    if let (Some(find), Some(cb)) = (&self.find, &mut self.clipboard)
                        && !find.field.selected_text().is_empty()
                    {
                        let _ = cb.set_text(find.field.selected_text().to_owned());
                    }
                }
                Focus::Terminal => self.copy_selection(),
            },
            MenuCommand::Paste => match self.focus {
                Focus::SettingsSearch => {
                    if let Some(text) = self.clipboard.as_mut().and_then(|cb| cb.get_text().ok()) {
                        self.settings.search.insert(&text);
                        self.settings.scroll = 0.0;
                        self.request_redraw();
                    }
                }
                Focus::Rename => {
                    if let (Some((_, field)), Some(text)) = (
                        &mut self.rename,
                        self.clipboard.as_mut().and_then(|cb| cb.get_text().ok()),
                    ) {
                        field.insert(&text);
                        self.request_redraw();
                    }
                }
                Focus::Find => {
                    let mut changed = false;
                    if let (Some(find), Some(text)) = (
                        &mut self.find,
                        self.clipboard.as_mut().and_then(|cb| cb.get_text().ok()),
                    ) {
                        find.field.insert(&text);
                        changed = true;
                    }
                    if changed {
                        self.recompute_find();
                        self.request_redraw();
                    }
                }
                Focus::Terminal => self.paste_clipboard(),
            },
            MenuCommand::SelectAll => match self.focus {
                Focus::SettingsSearch => {
                    self.settings.search.select_all();
                    self.request_redraw();
                }
                Focus::Rename => {
                    if let Some((_, field)) = &mut self.rename {
                        field.select_all();
                        self.request_redraw();
                    }
                }
                Focus::Find => {
                    if let Some(find) = &mut self.find {
                        find.field.select_all();
                        self.request_redraw();
                    }
                }
                Focus::Terminal => {
                    if let Some(tab) = self.tabs.get_mut(self.active) {
                        tab.select_all();
                        self.request_redraw();
                    }
                }
            },
            MenuCommand::Find => self.open_find(),
            MenuCommand::Clear => {
                if let (Some(client), Some(tab)) = (&self.client, self.tabs.get(self.active)) {
                    client.send(&ToHelper::Clear { tab: tab.id });
                }
            }
            MenuCommand::ZoomIn => self.step_zoom(Some(true)),
            MenuCommand::ZoomOut => self.step_zoom(Some(false)),
            MenuCommand::ZoomReset => self.step_zoom(None),
            MenuCommand::PrevTab => self.cycle_tab(false),
            MenuCommand::NextTab => self.cycle_tab(true),
            MenuCommand::PrevPane => self.cycle_pane(false),
            MenuCommand::NextPane => self.cycle_pane(true),
            MenuCommand::NextAttention => {
                let _ = self.jump_next_attention();
            }
            MenuCommand::PrevBlock => self.jump_block(true),
            MenuCommand::NextBlock => self.jump_block(false),
            MenuCommand::FoldOutput => self.fold_active_block(true),
            MenuCommand::UnfoldOutput => self.fold_active_block(false),
            MenuCommand::RenameTab(i) => self.start_rename(i),
            MenuCommand::CloseTab(i) => self.close_tab(i),
            MenuCommand::CopyCommand(id) => self.copy_block_command(id),
            MenuCommand::CopyOutput(id) => self.copy_block_output(id),
            MenuCommand::RerunCommand(id) => self.rerun_block_command(id),
            MenuCommand::UiFontDefault => self.apply_ui_font(None),
            MenuCommand::UiFont(i) => {
                if let Some(family) = cpui_render::installed_fonts().get(i) {
                    let next = settings::choose_primary_font(
                        self.config.ui_font.as_deref(),
                        &family.name,
                    );
                    self.apply_ui_font(Some(next));
                }
            }
            MenuCommand::UiFallbackFont(i) => {
                if let Some(family) = cpui_render::installed_fonts().get(i)
                    && let Some(next) = settings::toggle_fallback_font(
                        self.config.ui_font.as_deref(),
                        &family.name,
                    )
                {
                    self.apply_ui_font(Some(next));
                }
            }
            MenuCommand::TermFontDefault => self.apply_term_font(None),
            MenuCommand::TermFont(i) => {
                if let Some(family) = cpui_render::installed_fonts().get(i) {
                    let next = settings::choose_primary_font(
                        self.config.terminal_font.as_deref(),
                        &family.name,
                    );
                    self.apply_term_font(Some(next));
                }
            }
            MenuCommand::TermFallbackFont(i) => {
                if let Some(family) = cpui_render::installed_fonts().get(i)
                    && let Some(next) = settings::toggle_fallback_font(
                        self.config.terminal_font.as_deref(),
                        &family.name,
                    )
                {
                    self.apply_term_font(Some(next));
                }
            }
            MenuCommand::DefaultShellSystem => {
                self.config.terminal_shell = None;
                self.save_config();
            }
            MenuCommand::DefaultShell(i) => {
                if let Some(choice) = self.shells.get(i) {
                    self.config.terminal_shell = Some(settings::format_shell_command(choice));
                    self.save_config();
                }
            }
            MenuCommand::StartFolderDefault => {
                self.config.terminal_start_folder = None;
                self.save_config();
            }
            MenuCommand::StartFolderChoose => self.choose_start_folder(),
            MenuCommand::AttachHcMenu => self.open_hc_attach_picker(None),
            MenuCommand::AttachHcTerminal(i) => {
                if let Some(item) = self.hc_live_cache.get(i).cloned() {
                    self.attach_hc_terminal(item.address, item.cwd);
                }
            }
            MenuCommand::CopyHcAddress(i) => self.copy_tab_hc_address(i),
            MenuCommand::RemoteHcMachinesMenu => self.open_hc_machines_picker(None),
            MenuCommand::NewHcTabOnMachine(i) => {
                if let Some(machine) = self.hc_machines_cache.get(i).cloned() {
                    self.new_hc_tab_on_machine(machine.name);
                }
            }
            MenuCommand::ConnectSshHost(i) => {
                if let Some(host) = self.ssh_hosts_cache.get(i).cloned() {
                    self.connect_ssh_host(host);
                }
            }
        }
    }

    /// 在新标签中连接到本机 `~/.ssh/config` 中的指定 SSH 主机。
    fn connect_ssh_host(&mut self, host: String) {
        if self.use_hc_backend() {
            self.open_hc_ssh_url(SshUrlSpec {
                target: host.clone(),
                host_name: host.clone(),
                cwd: String::new(),
                ssh_args: vec![host],
            });
        } else {
            self.new_tab_with_shell(Vec::new(), Some(("ssh".to_owned(), vec![host])));
        }
    }

    fn apply_ui_font(&mut self, value: Option<String>) {
        if configured_fonts(&value)
            .into_iter()
            .any(|spec| spec.check().is_err())
        {
            return;
        }
        self.config.ui_font = value;
        self.save_config();
    }

    fn apply_term_font(&mut self, value: Option<String>) {
        if configured_fonts(&value)
            .into_iter()
            .any(|spec| spec.check().is_err())
        {
            return;
        }
        self.config.terminal_font = value;
        self.save_config();
    }

    #[cfg(target_os = "macos")]
    fn choose_start_folder(&mut self) {
        let current = self
            .config
            .terminal_start_folder
            .as_deref()
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .map(PathBuf::from);
        if let Some(path) = crate::macos::pick_folder(current.as_deref()) {
            self.config.terminal_start_folder = Some(path.to_string_lossy().into_owned());
            self.save_config();
        }
    }

    #[cfg(not(target_os = "macos"))]
    fn choose_start_folder(&mut self) {}

    #[cfg(target_os = "macos")]
    fn show_ui_font_menu(&mut self) {
        let Some(window) = self.window.clone() else {
            return;
        };
        let Some(rect) = self.settings.rect_of(settings::Hit::UiFontMenu) else {
            return;
        };
        let entries = settings::ui_font_menu_entries(self.config.ui_font.as_deref());
        crate::macos::popup_menu(&window, rect.x, rect.bottom() + 9.0, &entries);
    }

    #[cfg(not(target_os = "macos"))]
    fn show_ui_font_menu(&mut self) {}

    #[cfg(target_os = "macos")]
    fn show_term_font_menu(&mut self) {
        let Some(window) = self.window.clone() else {
            return;
        };
        let Some(rect) = self.settings.rect_of(settings::Hit::TermFontMenu) else {
            return;
        };
        let entries = settings::term_font_menu_entries(self.config.terminal_font.as_deref());
        crate::macos::popup_menu(&window, rect.x, rect.bottom() + 9.0, &entries);
    }

    #[cfg(not(target_os = "macos"))]
    fn show_term_font_menu(&mut self) {}

    #[cfg(target_os = "macos")]
    fn show_default_shell_menu(&mut self) {
        let Some(window) = self.window.clone() else {
            return;
        };
        let Some(rect) = self.settings.rect_of(settings::Hit::DefaultShellMenu) else {
            return;
        };
        let entries =
            settings::default_shell_menu_entries(&self.shells, self.config.terminal_shell.as_deref());
        crate::macos::popup_menu(&window, rect.x, rect.bottom() + 9.0, &entries);
    }

    #[cfg(not(target_os = "macos"))]
    fn show_default_shell_menu(&mut self) {}

    #[cfg(target_os = "macos")]
    fn show_start_folder_menu(&mut self) {
        let Some(window) = self.window.clone() else {
            return;
        };
        let Some(rect) = self.settings.rect_of(settings::Hit::StartFolderMenu) else {
            return;
        };
        let entries =
            settings::start_folder_menu_entries(self.config.terminal_start_folder.as_deref());
        crate::macos::popup_menu(&window, rect.x, rect.bottom() + 9.0, &entries);
    }

    #[cfg(not(target_os = "macos"))]
    fn show_start_folder_menu(&mut self) {}

    #[cfg(target_os = "macos")]
    fn show_connect_menu(&mut self, x: f32, y: f32) {
        use crate::menu::ContextItem;
        let Some(window) = self.window.clone() else {
            return;
        };
        self.ssh_hosts_cache = local_ssh_hosts();
        let mut items: Vec<Option<ContextItem>> = self
            .ssh_hosts_cache
            .iter()
            .enumerate()
            .map(|(i, host)| {
                Some(ContextItem {
                    title: Cow::Owned(host.clone()),
                    command: MenuCommand::ConnectSshHost(i),
                    enabled: true,
                })
            })
            .collect();
        if items.is_empty() {
            items.push(Some(ContextItem {
                title: Cow::Borrowed("未在 ~/.ssh/config 中找到 SSH 主机"),
                command: MenuCommand::NewTab,
                enabled: false,
            }));
        }
        if self.hc_available {
            items.push(None);
            items.push(Some(ContextItem {
                title: Cow::Borrowed("附加 herdr-core 终端…"),
                command: MenuCommand::AttachHcMenu,
                enabled: true,
            }));
            items.push(Some(ContextItem {
                title: Cow::Borrowed("远程 herdr-core 机器…"),
                command: MenuCommand::RemoteHcMachinesMenu,
                enabled: true,
            }));
        }
        crate::macos::popup_context_menu(&window, x, y, &items);
    }

    #[cfg(not(target_os = "macos"))]
    fn show_connect_menu(&mut self, _x: f32, _y: f32) {}

    #[cfg(target_os = "macos")]
    fn show_context_menu(&mut self, x: f32, y: f32) {
        use crate::menu::ContextItem;
        let Some(window) = self.window.clone() else {
            return;
        };
        if let Some(&(_, HeaderHit::Tab(i))) =
            self.header_hits.iter().find(|(r, _)| r.contains(x, y))
        {
            self.activate_tab(i);
            let has_hc_addr = self
                .tabs
                .get(i)
                .and_then(|t| self.tab_hc_address(t))
                .is_some();
            let mut items = vec![
                Some(ContextItem {
                    title: Cow::Borrowed("重命名标签"),
                    command: MenuCommand::RenameTab(i),
                    enabled: true,
                }),
                Some(ContextItem {
                    title: Cow::Borrowed("拆分"),
                    command: MenuCommand::SplitRight,
                    enabled: true,
                }),
            ];
            if has_hc_addr {
                items.push(Some(ContextItem {
                    title: Cow::Borrowed("复制 herdr-core 地址"),
                    command: MenuCommand::CopyHcAddress(i),
                    enabled: true,
                }));
            }
            items.push(None);
            items.push(Some(ContextItem {
                title: Cow::Borrowed("关闭标签"),
                command: MenuCommand::CloseTab(i),
                enabled: true,
            }));
            crate::macos::popup_context_menu(&window, x, y, &items);
            return;
        }
        if y < TOP_BAR {
            return;
        }
        if let Some(tab) = self.tabs.get(self.active) {
            let rects = self.pane_rects(tab);
            if let Some(at) = rects.iter().position(|r| r.contains(x, y))
                && at != tab.pane_at()
            {
                self.focus_pane(at);
            }
        }
        let has_selection = self
            .tabs
            .get(self.active)
            .is_some_and(|t| t.selection.is_some());
        let block_info = self.point_at(x, y).and_then(|pt| {
            let tab = self.tabs.get(self.active)?;
            let idx = tab.block_at(pt.line)?;
            let b = tab.blocks.get(idx)?;
            let has_cmd = !b.text.trim().is_empty();
            let has_out = b.output.is_some_and(|o| tab.block_end(b) > o);
            Some((b.id, has_cmd, has_out))
        });
        let mut items: Vec<Option<ContextItem>> = vec![
            Some(ContextItem {
                title: Cow::Borrowed("复制"),
                command: MenuCommand::Copy,
                enabled: has_selection,
            }),
            Some(ContextItem {
                title: Cow::Borrowed("粘贴"),
                command: MenuCommand::Paste,
                enabled: true,
            }),
            Some(ContextItem {
                title: Cow::Borrowed("全选"),
                command: MenuCommand::SelectAll,
                enabled: true,
            }),
        ];
        if let Some((block_id, has_cmd, has_out)) = block_info {
            items.push(None);
            items.push(Some(ContextItem {
                title: Cow::Borrowed("复制命令"),
                command: MenuCommand::CopyCommand(block_id),
                enabled: has_cmd,
            }));
            items.push(Some(ContextItem {
                title: Cow::Borrowed("复制输出"),
                command: MenuCommand::CopyOutput(block_id),
                enabled: has_out,
            }));
            items.push(Some(ContextItem {
                title: Cow::Borrowed("重新运行"),
                command: MenuCommand::RerunCommand(block_id),
                enabled: has_cmd,
            }));
        }
        items.extend([
            None,
            Some(ContextItem {
                title: Cow::Borrowed("拆分"),
                command: MenuCommand::SplitRight,
                enabled: true,
            }),
            Some(ContextItem {
                title: Cow::Borrowed("查找…"),
                command: MenuCommand::Find,
                enabled: true,
            }),
            Some(ContextItem {
                title: Cow::Borrowed("清屏"),
                command: MenuCommand::Clear,
                enabled: true,
            }),
        ]);
        crate::macos::popup_context_menu(&window, x, y, &items);
    }

    #[cfg(not(target_os = "macos"))]
    fn show_context_menu(&mut self, _x: f32, _y: f32) {}

    /// 处理滚轮事件（设置页滚动、标签栏横向滚动、备用屏鼠标/方向键上报或终端平滑回滚）。
    pub fn on_wheel(&mut self, delta: MouseScrollDelta) {
        if self.confirm.is_some() {
            return;
        }
        if let Some(preview) = &mut self.preview {
            let dy = match delta {
                MouseScrollDelta::LineDelta(_, y) => y * 0.15,
                MouseScrollDelta::PixelDelta(pos) => (pos.y as f32) * 0.004,
            };
            if dy.abs() > 1e-4 {
                let factor = (1.0 + dy).clamp(0.75, 1.35);
                preview.zoom_by(factor);
                self.update_cursor_icon();
                self.request_redraw();
            }
            return;
        }
        if self.settings.open {
            let dy = match delta {
                MouseScrollDelta::LineDelta(_, y) => y * 36.0,
                MouseScrollDelta::PixelDelta(pos) => pos.y as f32,
            };
            self.settings.scroll_by(dy);
            self.request_redraw();
            return;
        }
        // 鼠标在顶栏标签区上滚轮时横向滚动标签栏。
        if self.tab_max_scroll > 0.0 && self.tab_area.contains(self.mouse.0, self.mouse.1) {
            let dx = match delta {
                MouseScrollDelta::LineDelta(x, y) => {
                    if x.abs() > y.abs() {
                        x * 36.0
                    } else {
                        y * 36.0
                    }
                }
                MouseScrollDelta::PixelDelta(pos) => {
                    if pos.x.abs() > pos.y.abs() {
                        pos.x as f32
                    } else {
                        pos.y as f32
                    }
                }
            };
            self.tab_scroll = (self.tab_scroll - dx).clamp(0.0, self.tab_max_scroll);
            self.request_redraw();
            return;
        }
        let delta_lines = match delta {
            MouseScrollDelta::LineDelta(_, y) => y * 3.0,
            MouseScrollDelta::PixelDelta(pos) => {
                pos.y as f32 / self.fonts.terminal_line_height.max(1.0)
            }
        };
        if delta_lines.abs() < 1e-4 {
            return;
        }
        let wants_mouse = self
            .tabs
            .get(self.active)
            .is_some_and(|t| input::wants_mouse(t.modes))
            && !self.modifiers.shift_key();
        if wants_mouse && let Some(cell) = self.screen_cell_at(self.mouse.0, self.mouse.1) {
            let steps = if let Some(tab) = self.tabs.get_mut(self.active) {
                tab.scroll_rest += delta_lines;
                let whole = tab.scroll_rest.trunc() as isize;
                tab.scroll_rest -= whole as f32;
                whole
            } else {
                0
            };
            if steps != 0 {
                let btn = if steps > 0 {
                    TermButton::WheelUp
                } else {
                    TermButton::WheelDown
                };
                for _ in 0..steps.unsigned_abs().min(5) {
                    self.report_mouse(btn, MouseAction::Press, cell);
                }
            }
            return;
        }
        // 备用屏开启 ALT_SCROLL 时（如 less/man/git diff），把滚轮转成 Up/Down 方向键。
        let alt_scroll = self
            .tabs
            .get(self.active)
            .is_some_and(|t| t.modes.has(Modes::ALT_SCREEN) && t.modes.has(Modes::ALT_SCROLL));
        if alt_scroll {
            let (steps, modes, keyboard) = if let Some(tab) = self.tabs.get_mut(self.active) {
                tab.scroll_rest += delta_lines;
                let whole = tab.scroll_rest.trunc() as isize;
                tab.scroll_rest -= whole as f32;
                (whole, tab.modes, tab.keyboard)
            } else {
                return;
            };
            if steps != 0 {
                let key = if steps > 0 {
                    TermKey::Up
                } else {
                    TermKey::Down
                };
                let mut bytes = Vec::new();
                for _ in 0..steps.unsigned_abs().min(8) {
                    input::encode(key, Mods::default(), modes, keyboard, &mut bytes);
                }
                self.send_input(bytes);
            }
            return;
        }
        if let Some(tab) = self.tabs.get_mut(self.active) {
            let (pos, _) = tab.scroll_position();
            tab.set_scroll_position(pos + f64::from(delta_lines));
        }
        self.fetch_missing_history();
        self.request_redraw_with(perf::RedrawCause::Wheel);
    }

    /// 处理窗口焦点变化。
    pub fn on_focus(&mut self, focused: bool) {
        self.focused = focused;
        self.reset_blink();
        if focused && let Some(tab) = self.tabs.get_mut(self.active) {
            tab.mark_seen();
        }
        if let (Some(client), Some(tab)) = (&self.client, self.tabs.get(self.active)) {
            let mut bytes = Vec::new();
            input::focus(focused, tab.modes, &mut bytes);
            if !bytes.is_empty() {
                client.send(&ToHelper::Input {
                    tab: tab.id,
                    bytes,
                    rest: 0,
                });
            }
        }
        self.request_redraw();
    }

    /// 绘制当前帧（委托 `crate::view::draw`）。
    pub fn redraw(&mut self) {
        let frame_start = Instant::now();
        let t_redraw = self.perf.is_some().then_some(frame_start);
        self.dirty = false;
        self.pty_redraw_at = None;
        self.last_draw = Some(frame_start);
        let Some(mut renderer) = self.renderer.take() else {
            return;
        };
        self.window_size = renderer.logical_size();
        let t_draw = t_redraw.map(|_| Instant::now());
        let _ = renderer.draw(|frame| {
            crate::view::draw(self, frame);
        });
        let draw_us = t_draw.map_or(0, |t| t.elapsed().as_micros() as u64);
        self.renderer = Some(renderer);
        if self.ime_cursor != self.last_ime_cursor {
            self.last_ime_cursor = self.ime_cursor;
            if let (Some(window), Some(rect)) = (&self.window, self.ime_cursor) {
                window.set_ime_cursor_area(
                    LogicalPosition::new(f64::from(rect.x), f64::from(rect.y)),
                    LogicalSize::new(f64::from(rect.w.max(1.0)), f64::from(rect.h.max(1.0))),
                );
            }
        }
        self.send_visible_credits();
        if let Some(start) = t_redraw {
            let redraw_us = start.elapsed().as_micros() as u64;
            let (panes, rows) = self.tabs.get(self.active).map_or((0, 0), |tab| {
                (tab.pane_count(), tab.panes().map(|p| p.grid_rows()).sum())
            });
            if let Some(perf) = &mut self.perf {
                perf.record_frame(draw_us, redraw_us, panes, rows);
            }
        }
    }

    /// 返回下次需要唤醒的时刻（光标闪烁、光标沉降、拖选自动滚动、IPC 等待超时等）。
    pub fn next_wake(&mut self) -> Option<Instant> {
        let now = Instant::now();
        let mut due: Option<Instant> = None;
        let mut redraw = false;

        if !self.ipc_waiters.is_empty() {
            let mut remaining = Vec::with_capacity(self.ipc_waiters.len());
            for waiter in std::mem::take(&mut self.ipc_waiters) {
                if now >= waiter.deadline {
                    let _ = waiter.reply.send(crate::ipc::json_error("wait_timeout"));
                } else {
                    due = Some(due.map_or(waiter.deadline, |d| d.min(waiter.deadline)));
                    remaining.push(waiter);
                }
            }
            self.ipc_waiters = remaining;
        }

        if self.error.is_some() && !self.tabs.is_empty() {
            let until = *self
                .error_until
                .get_or_insert_with(|| now + Duration::from_secs(6));
            if now >= until {
                self.error = None;
                self.error_until = None;
                redraw = true;
            } else {
                due = Some(due.map_or(until, |d| d.min(until)));
            }
        } else if self.error.is_none() {
            self.error_until = None;
        }

        if let Some(at) = self.frame_due {
            if now >= at {
                self.frame_due = None;
                self.note_window_frame();
            } else {
                due = Some(due.map_or(at, |d| d.min(at)));
            }
        }

        if matches!(self.drag, Drag::Select)
            && let Some(at) = self.auto_scroll_at
        {
            if now >= at {
                let grid = Self::grid_rect_for(self.active_pane_rect());
                let (mx, my) = self.mouse;
                let delta = if my < grid.y {
                    ((grid.y - my) / self.fonts.terminal_line_height.max(1.0))
                        .clamp(1.0, 5.0)
                } else if my > grid.bottom() {
                    -((my - grid.bottom()) / self.fonts.terminal_line_height.max(1.0))
                        .clamp(1.0, 5.0)
                } else {
                    0.0
                };
                if delta.abs() > 0.0 {
                    if let Some(tab) = self.tabs.get_mut(self.active) {
                        let (pos, _) = tab.scroll_position();
                        tab.set_scroll_position(pos + f64::from(delta));
                    }
                    if let Some(point) = self.point_at(mx, my.clamp(grid.y, grid.bottom()))
                        && let Some(tab) = self.tabs.get_mut(self.active)
                        && let Some(sel) = &mut tab.selection
                    {
                        sel.head = point;
                    }
                    self.fetch_missing_history();
                    let next = now + Duration::from_millis(40);
                    self.auto_scroll_at = Some(next);
                    due = Some(due.map_or(next, |d| d.min(next)));
                    redraw = true;
                } else {
                    self.auto_scroll_at = None;
                }
            } else {
                due = Some(due.map_or(at, |d| d.min(at)));
            }
        }

        if self.settings.open && self.settings.about_logo_at.is_some() {
            if self.settings.about_logo_build().is_some() {
                let next = now + Duration::from_millis(16);
                due = Some(due.map_or(next, |d| d.min(next)));
                redraw = true;
            } else {
                self.settings.about_logo_at = None;
                redraw = true;
            }
        }

        if !self.settings.open && matches!(self.drag, Drag::None) {
            if let Some(since) = self.tooltip.since {
                let show_at = since + TOOLTIP_DELAY;
                if now < show_at {
                    due = Some(due.map_or(show_at, |d| d.min(show_at)));
                } else {
                    if !self.tooltip.shown {
                        self.tooltip.shown = true;
                        redraw = true;
                    }
                    if self.tooltip_opacity() < 1.0 {
                        let next = now + Duration::from_millis(16);
                        due = Some(due.map_or(next, |d| d.min(next)));
                        redraw = true;
                    }
                }
            }
            if let Some((_, _, _, at)) = self.tooltip.leaving {
                if now.duration_since(at) >= TOOLTIP_FADE {
                    self.tooltip.leaving = None;
                    redraw = true;
                } else {
                    let next = now + Duration::from_millis(16);
                    due = Some(due.map_or(next, |d| d.min(next)));
                    redraw = true;
                }
            }
        }

        for tab in &mut self.tabs {
            if let Some(at) = tab.settle.map(|t| t + SETTLE) {
                if now >= at {
                    tab.settle = None;
                    redraw = true;
                } else {
                    due = Some(due.map_or(at, |d| d.min(at)));
                }
            }
        }

        let mut redraw_pty = false;
        if let Some(at) = self.pty_redraw_at {
            if now >= at {
                self.pty_redraw_at = None;
                redraw_pty = true;
            } else {
                due = Some(due.map_or(at, |d| d.min(at)));
            }
        }

        let minimized = self
            .window
            .as_ref()
            .is_some_and(|w| w.is_minimized() == Some(true));
        let needs_blink = self.focused
            && !minimized
            && match self.focus {
                Focus::Terminal => {
                    !self.settings.open
                        && self.tabs.get(self.active).is_some_and(|t| {
                            t.cursor.visible
                                && t.ended.is_none()
                                && self.terminal_cursor(t.cursor).1
                        })
                }
                Focus::Find | Focus::Rename | Focus::SettingsSearch => true,
            };
        if needs_blink {
            if now >= self.blink_at {
                self.blink.visible = !self.blink.visible;
                self.blink_at = now + BLINK;
                redraw = true;
            }
            due = Some(due.map_or(self.blink_at, |d| d.min(self.blink_at)));
        } else if !self.blink.visible {
            self.blink.visible = true;
            redraw = true;
        }

        if let Some(perf) = &mut self.perf {
            perf.maybe_report(now);
        }
        if redraw_pty {
            self.request_redraw_with(perf::RedrawCause::Pty);
        } else if redraw {
            self.request_redraw_with(perf::RedrawCause::Timer);
        }
        due
    }
}

fn pty_msg_meta(msg: &FromHelper) -> Option<(u16, bool)> {
    match msg {
        FromHelper::Frame { tab, .. } => Some((*tab, true)),
        FromHelper::History { tab, .. }
        | FromHelper::Event { tab, .. }
        | FromHelper::Blocks { tab, .. }
        | FromHelper::Process { tab, .. }
        | FromHelper::Exited { tab, .. }
        | FromHelper::Disconnected { tab, .. }
        | FromHelper::Failed { tab, .. } => Some((*tab, false)),
        FromHelper::Hello { .. } => None,
    }
}

/// 构造 `tinc-app` 所用的字体集合。
pub fn build_font_set(config: &Config) -> FontSet {
    let mono = configured_fonts(&config.editor_font);
    let ui = configured_fonts(&config.ui_font);
    let terminal = configured_fonts(&config.terminal_font);
    let mut fonts = FontSet::default();
    fonts.mono = mono;
    fonts.ui = ui;
    fonts.weights.ui = FontWeight(
        config
            .ui_font_weight
            .unwrap_or(settings::DEFAULT_FONT_WEIGHT),
    );
    fonts.weights.mono = FontWeight(
        config
            .editor_font_weight
            .unwrap_or(settings::DEFAULT_FONT_WEIGHT),
    );
    let weight = config
        .terminal_font_weight
        .or(config.editor_font_weight)
        .unwrap_or(settings::DEFAULT_FONT_WEIGHT);
    let stack = FontStack::monospaced(terminal).weight(FontWeight(weight));
    let _ = fonts.add(stack);
    fonts
}

fn open_url(uri: &str) {
    #[cfg(target_os = "macos")]
    let _ = std::process::Command::new("open").arg(uri).spawn();
    #[cfg(target_os = "linux")]
    let _ = std::process::Command::new("xdg-open").arg(uri).spawn();
    #[cfg(windows)]
    let _ = std::process::Command::new("cmd")
        .args(["/C", "start", "", uri])
        .spawn();
}

fn handle_field_key(
    field: &mut TextField,
    event: &KeyEvent,
    m: ModifiersState,
    cmd: bool,
    clip: Option<&mut arboard::Clipboard>,
) {
    if cmd && let Key::Character(c) = event.key_without_modifiers() {
        match c.to_ascii_lowercase().as_str() {
            "a" => {
                field.select_all();
                return;
            }
            "c" => {
                if let Some(cb) = clip
                    && !field.selected_text().is_empty()
                {
                    let _ = cb.set_text(field.selected_text().to_owned());
                }
                return;
            }
            "v" => {
                if let Some(text) = clip.and_then(|cb| cb.get_text().ok()) {
                    field.insert(&text);
                }
                return;
            }
            "z" if m.shift_key() => {
                field.redo();
                return;
            }
            "z" => {
                field.undo();
                return;
            }
            _ => {}
        }
    }
    let shift = m.shift_key();
    let unit = if m.alt_key() {
        FieldUnit::Word
    } else if cmd {
        FieldUnit::Line
    } else {
        FieldUnit::Char
    };
    match &event.logical_key {
        Key::Named(NamedKey::Backspace) => {
            field.delete(unit, false);
        }
        Key::Named(NamedKey::Delete) => {
            field.delete(unit, true);
        }
        Key::Named(NamedKey::ArrowLeft) => {
            field.move_caret(unit, false, shift);
        }
        Key::Named(NamedKey::ArrowRight) => {
            field.move_caret(unit, true, shift);
        }
        Key::Named(NamedKey::Home) => {
            field.move_to_edge(false, shift);
        }
        Key::Named(NamedKey::End) => {
            field.move_to_edge(true, shift);
        }
        _ => {
            if !cmd
                && !m.control_key()
                && let Some(text) = event.text.as_deref()
            {
                field.insert(text);
            }
        }
    }
}

fn configured_fonts(configured: &Option<String>) -> Vec<FontSpec> {
    resolve_font_list(configured.as_deref())
        .into_iter()
        .map(|req| match req {
            winc_config::FontRequest::Name(name) => FontSpec::Name(name),
            winc_config::FontRequest::Path(path) => FontSpec::Path(path),
        })
        .collect()
}

fn helper_path() -> Option<PathBuf> {
    if let Some(path) = std::env::var_os("WINC_PTY") {
        return Some(path.into());
    }
    let exe = std::env::current_exe().ok()?;
    let real = std::fs::canonicalize(&exe).unwrap_or(exe);
    let path = real
        .parent()?
        .join(format!("winc-pty{}", std::env::consts::EXE_SUFFIX));
    path.exists().then_some(path)
}

fn integration_dir(config: &Config) -> Option<Vec<u8>> {
    if config.terminal_shell_integration == Some(false) {
        return None;
    }
    let path = crate::paths::shell_dir()?;
    Some(os_bytes(path.as_os_str()))
}

fn local_env(config: &Config, window_key: u32, pane_id: u16) -> Vec<(Vec<u8>, Vec<u8>)> {
    let mut env: Vec<(Vec<u8>, Vec<u8>)> = std::env::vars_os()
        .filter(|(k, _)| {
            !matches!(
                k.to_str(),
                Some("TERM_PROGRAM" | "TINC_WINDOW" | "TINC_PANE" | "TINC_SOCKET")
            )
        })
        .map(|(k, v)| (os_bytes(&k), os_bytes(&v)))
        .collect();
    if config.terminal_prompt == Some(false) {
        env.push((b"WINC_PROMPT".to_vec(), b"0".to_vec()));
    }
    env.push((b"TERM_PROGRAM".to_vec(), b"tinc".to_vec()));
    env.push((b"TINC_WINDOW".to_vec(), window_key.to_string().into_bytes()));
    env.push((b"TINC_PANE".to_vec(), pane_id.to_string().into_bytes()));
    if let Some(sock) = crate::ipc::current_socket_path() {
        env.push((b"TINC_SOCKET".to_vec(), os_bytes(sock.as_os_str())));
    }
    env
}

fn ipc_cmd_shell(cmd: &str) -> (String, Vec<String>) {
    let prog = std::env::var("SHELL").unwrap_or_else(|_| "/bin/sh".to_owned());
    (prog, vec!["-lc".to_owned(), cmd.to_owned()])
}

/// 根据前台进程名或窗口标题轻量识别常见 AI Agent CLI。
fn detect_agent_name(tab: &TermTab) -> Option<&'static str> {
    const AGENTS: &[&str] = &["claude", "codex", "gemini", "opencode", "aider", "copilot"];
    let proc_lower = tab.process.to_ascii_lowercase();
    for &agent in AGENTS {
        if proc_lower.contains(agent) {
            return Some(agent);
        }
    }
    let title_lower = tab.title.to_ascii_lowercase();
    for &agent in AGENTS {
        if title_lower.contains(agent) {
            return Some(agent);
        }
    }
    None
}

/// 返回窗格当前有效状态 `(status, inferred)`：优先原生 OSC 7501，缺失时对已识别 Agent 做轻量屏幕启发式回退。
fn effective_status(tab: &TermTab) -> Option<(ProgramStatus, bool)> {
    if let Some(status) = &tab.status {
        return Some((status.clone(), false));
    }
    let agent = detect_agent_name(tab)?;
    let tail: Vec<String> = tab
        .rows
        .iter()
        .rev()
        .map(|row| logical_text(row).trim())
        .filter(|s| !s.is_empty())
        .take(8)
        .map(|s| s.to_ascii_lowercase())
        .collect();
    let is_blocked = tail.iter().any(|line| {
        line.contains("[y/n]")
            || line.contains("(y/n)")
            || line.contains("allow once")
            || line.contains("allow always")
            || line.contains("do you want to")
            || line.contains("approve")
            || line.contains("permission")
            || line.contains("press enter")
            || line.contains("confirm")
            || line.contains("yes / no")
    });
    let is_working = !is_blocked
        && tail.iter().any(|line| {
            line.chars().any(|c| {
                matches!(
                    c,
                    '⠋' | '⠙' | '⠹' | '⠸' | '⠼' | '⠴' | '⠦' | '⠧' | '⠇' | '⠏'
                )
            }) || line.contains("esc to interrupt")
                || line.contains("thinking")
                || line.contains("working")
                || line.contains("running")
                || line.contains("searching")
                || line.contains("reading")
                || line.contains("writing")
                || line.contains("editing")
                || line.contains("generating")
        });
    let (state, kind) = if is_blocked {
        (StatusState::Blocked, Some(StatusKind::Permission))
    } else if is_working {
        (StatusState::Working, None)
    } else {
        (StatusState::Idle, None)
    };
    Some((
        ProgramStatus {
            state,
            kind,
            progress: None,
            app: Some(agent.to_owned()),
            title: None,
            msg: None,
        },
        true,
    ))
}

fn status_to_json(status: &ProgramStatus, inferred: bool) -> String {
    use crate::ipc::json_string;
    let state_str = match status.state {
        StatusState::Idle => "idle",
        StatusState::Done => "done",
        StatusState::Working => "working",
        StatusState::Error => "error",
        StatusState::Blocked => "blocked",
    };
    let mut out = format!("{{\"state\":\"{state_str}\"");
    if let Some(kind) = status.kind {
        let kind_str = match kind {
            StatusKind::Permission => "permission",
            StatusKind::Question => "question",
            StatusKind::Auth => "auth",
        };
        out.push_str(&format!(",\"kind\":\"{kind_str}\""));
    }
    if let Some(progress) = status.progress {
        out.push_str(&format!(",\"progress\":{progress}"));
    }
    if let Some(app) = status.app.as_deref().filter(|s| !s.is_empty()) {
        out.push_str(&format!(",\"app\":{}", json_string(app)));
    }
    if let Some(title) = status.title.as_deref().filter(|s| !s.is_empty()) {
        out.push_str(&format!(",\"title\":{}", json_string(title)));
    }
    if let Some(msg) = status.msg.as_deref().filter(|s| !s.is_empty()) {
        out.push_str(&format!(",\"msg\":{}", json_string(msg)));
    }
    if inferred {
        out.push_str(",\"inferred\":true");
    }
    out.push('}');
    out
}

fn last_finished_block_id(tab: &TermTab) -> Option<u32> {
    tab.blocks
        .iter()
        .rev()
        .find(|b| b.exit.is_some())
        .map(|b| b.id)
}

fn match_status_condition(
    until: crate::ipc::WaitCondition,
    state: StatusState,
) -> Option<&'static str> {
    use crate::ipc::WaitCondition;
    match (until, state) {
        (WaitCondition::Done, StatusState::Done) => Some("done"),
        (WaitCondition::Done, StatusState::Idle) => Some("idle"),
        (WaitCondition::Done, StatusState::Blocked) => Some("blocked"),
        (WaitCondition::Done, StatusState::Error) => Some("error"),
        (WaitCondition::Blocked, StatusState::Blocked) => Some("blocked"),
        (WaitCondition::Error, StatusState::Error) => Some("error"),
        (WaitCondition::Idle, StatusState::Idle) => Some("idle"),
        (WaitCondition::Idle, StatusState::Done) => Some("done"),
        (WaitCondition::Any, StatusState::Blocked) => Some("blocked"),
        (WaitCondition::Any, StatusState::Error) => Some("error"),
        (WaitCondition::Any, StatusState::Done) => Some("done"),
        (WaitCondition::Any, StatusState::Idle) => Some("idle"),
        _ => None,
    }
}

fn wait_condition_satisfied_now(
    tab: &TermTab,
    until: crate::ipc::WaitCondition,
) -> Option<&'static str> {
    if tab.ended.is_some() {
        return Some("exited");
    }
    let (status, _) = effective_status(tab)?;
    match_status_condition(until, status.state)
}

fn wait_condition_matched_event(
    tab: &TermTab,
    until: crate::ipc::WaitCondition,
    baseline_block_id: Option<u32>,
    event: WaitEvent,
) -> Option<&'static str> {
    use crate::ipc::WaitCondition;
    match event {
        WaitEvent::Exited => Some("exited"),
        WaitEvent::Disconnected => Some("disconnected"),
        WaitEvent::Closed => None,
        WaitEvent::Blocks => {
            let block = tab.blocks.iter().rev().find(|b| b.exit.is_some())?;
            if Some(block.id) == baseline_block_id {
                return None;
            }
            let failed = block.exit != Some(0);
            match until {
                WaitCondition::Done | WaitCondition::Idle | WaitCondition::Any => {
                    Some(if failed { "command_error" } else { "command_done" })
                }
                WaitCondition::Error if failed => Some("command_error"),
                _ => None,
            }
        }
        WaitEvent::Status | WaitEvent::Frame => {
            let (status, inferred) = effective_status(tab)?;
            if matches!(event, WaitEvent::Frame) && !inferred {
                return None;
            }
            match_status_condition(until, status.state)
        }
    }
}

fn wait_response_json(tab: &TermTab, event: &str) -> String {
    let mut out = format!(
        "{{\"ok\":true,\"pane\":{},\"event\":{},\"ended\":{}",
        tab.id,
        crate::ipc::json_string(event),
        if tab.ended.is_some() { "true" } else { "false" },
    );
    if let Some(agent) = detect_agent_name(tab) {
        out.push_str(&format!(",\"agent\":\"{agent}\""));
    }
    if let Some((status, inferred)) = effective_status(tab) {
        out.push_str(&format!(
            ",\"status\":{}",
            status_to_json(&status, inferred)
        ));
    }
    out.push('}');
    out
}

#[cfg(unix)]
fn os_bytes(s: &std::ffi::OsStr) -> Vec<u8> {
    use std::os::unix::ffi::OsStrExt;
    s.as_bytes().to_vec()
}

#[cfg(not(unix))]
fn os_bytes(s: &std::ffi::OsStr) -> Vec<u8> {
    s.to_string_lossy().into_owned().into_bytes()
}

fn rgb_bytes(c: Color) -> [u8; 3] {
    let b = |v: f32| (v.clamp(0.0, 1.0) * 255.0).round() as u8;
    [b(c.r), b(c.g), b(c.b)]
}

fn pty_theme(p: &Palette) -> PtyTheme {
    let mut palette = [[0; 3]; 16];
    for (slot, &color) in palette.iter_mut().zip(&p.ansi) {
        *slot = rgb_bytes(color);
    }
    PtyTheme {
        fg: rgb_bytes(p.syntax_text),
        bg: rgb_bytes(p.editor_bg),
        cursor: rgb_bytes(p.caret),
        palette,
    }
}

fn palette_for(config: &Config, themes: &Themes, dark: bool) -> Arc<Palette> {
    let id = if dark {
        config.dark_theme.as_deref()
    } else {
        config.light_theme.as_deref()
    };
    let idx = themes.index(dark, id);
    Arc::clone(&themes.list(dark)[idx].palette)
}

fn encode_key(
    event: &KeyEvent,
    m: ModifiersState,
    option_meta: bool,
    modes: Modes,
    keyboard: u8,
) -> Option<Vec<u8>> {
    let alt_meta = m.alt_key() && option_meta;
    let mods = Mods {
        shift: m.shift_key(),
        alt: alt_meta,
        ctrl: m.control_key(),
    };
    let editing = !modes.has(Modes::ALT_SCREEN) && keyboard == 0;
    if cfg!(target_os = "macos") && m.super_key() {
        return match &event.logical_key {
            Key::Named(NamedKey::ArrowLeft) if editing => Some(vec![0x01]),
            Key::Named(NamedKey::ArrowRight) if editing => Some(vec![0x05]),
            Key::Named(NamedKey::Backspace) if editing => Some(vec![0x15]),
            _ => None,
        };
    }
    if alt_meta && !mods.ctrl && editing {
        match &event.logical_key {
            Key::Named(NamedKey::ArrowLeft) => return Some(b"\x1bb".to_vec()),
            Key::Named(NamedKey::ArrowRight) => return Some(b"\x1bf".to_vec()),
            Key::Named(NamedKey::Backspace) => return Some(b"\x1b\x7f".to_vec()),
            _ => {}
        }
    }
    let key = match &event.logical_key {
        Key::Named(named) => match named {
            NamedKey::Enter => TermKey::Enter,
            NamedKey::Tab => TermKey::Tab,
            NamedKey::Backspace => TermKey::Backspace,
            NamedKey::Escape => TermKey::Escape,
            NamedKey::ArrowUp => TermKey::Up,
            NamedKey::ArrowDown => TermKey::Down,
            NamedKey::ArrowLeft => TermKey::Left,
            NamedKey::ArrowRight => TermKey::Right,
            NamedKey::Home => TermKey::Home,
            NamedKey::End => TermKey::End,
            NamedKey::PageUp => TermKey::PageUp,
            NamedKey::PageDown => TermKey::PageDown,
            NamedKey::Insert => TermKey::Insert,
            NamedKey::Delete => TermKey::Delete,
            NamedKey::Space if mods.ctrl || mods.alt => TermKey::Char(' '),
            NamedKey::Space => TermKey::Text(" "),
            NamedKey::F1 => TermKey::F(1),
            NamedKey::F2 => TermKey::F(2),
            NamedKey::F3 => TermKey::F(3),
            NamedKey::F4 => TermKey::F(4),
            NamedKey::F5 => TermKey::F(5),
            NamedKey::F6 => TermKey::F(6),
            NamedKey::F7 => TermKey::F(7),
            NamedKey::F8 => TermKey::F(8),
            NamedKey::F9 => TermKey::F(9),
            NamedKey::F10 => TermKey::F(10),
            NamedKey::F11 => TermKey::F(11),
            NamedKey::F12 => TermKey::F(12),
            _ => return None,
        },
        _ if mods.ctrl || mods.alt => {
            let Key::Character(base) = event.key_without_modifiers() else {
                return None;
            };
            let c = base.chars().next()?;
            let c = if mods.shift && keyboard == 0 {
                shifted(c)
            } else {
                c
            };
            TermKey::Char(c)
        }
        _ => {
            let text = event.text.as_deref()?;
            if text.chars().any(char::is_control) {
                return None;
            }
            let mut bytes = Vec::new();
            input::encode(TermKey::Text(text), mods, modes, keyboard, &mut bytes);
            return Some(bytes);
        }
    };
    let mut bytes = Vec::new();
    input::encode(key, mods, modes, keyboard, &mut bytes).then_some(bytes)
}

fn shifted(c: char) -> char {
    match c {
        'a'..='z' => c.to_ascii_uppercase(),
        '1' => '!',
        '2' => '@',
        '3' => '#',
        '4' => '$',
        '5' => '%',
        '6' => '^',
        '7' => '&',
        '8' => '*',
        '9' => '(',
        '0' => ')',
        '-' => '_',
        '=' => '+',
        '[' => '{',
        ']' => '}',
        '\\' => '|',
        ';' => ':',
        '\'' => '"',
        ',' => '<',
        '.' => '>',
        '/' => '?',
        '`' => '~',
        _ => c,
    }
}

fn shell_quote_path(path: &Path) -> String {
    let s = path.to_string_lossy();
    if !s.is_empty()
        && s.bytes().all(|b| {
            b.is_ascii_alphanumeric() || matches!(b, b'/' | b'.' | b'_' | b'-' | b'+' | b':' | b'@')
        })
    {
        return s.into_owned();
    }
    let mut out = String::with_capacity(s.len() + 2);
    out.push('\'');
    for ch in s.chars() {
        if ch == '\'' {
            out.push_str("'\\''");
        } else {
            out.push(ch);
        }
    }
    out.push('\'');
    out
}

/// 在终端行内定位包含 `col` 的本地图片路径（支持绝对路径、`~/` 与相对当前 `cwd` 路径）。
fn local_image_at_col(text: &str, col: usize, cwd: &[u8]) -> Option<(usize, usize, PathBuf)> {
    let bytes = text.as_bytes();
    let mut i = 0;
    while i < bytes.len() {
        while i < bytes.len() && bytes[i].is_ascii_whitespace() {
            i += 1;
        }
        let start = i;
        while i < bytes.len() && !bytes[i].is_ascii_whitespace() {
            i += 1;
        }
        if start >= i {
            break;
        }
        let mut s = start;
        let mut e = i;
        while s < e && matches!(bytes[s], b'\'' | b'"' | b'`' | b'(' | b'[' | b'<' | b'{') {
            s += 1;
        }
        while e > s
            && matches!(
                bytes[e - 1],
                b'\'' | b'"' | b'`' | b')' | b']' | b'>' | b'}' | b',' | b';' | b':'
            )
        {
            e -= 1;
        }
        if s >= e {
            continue;
        }
        let start_col = col_at(text, s);
        let end_col = col_at(text, e);
        if col < start_col || col >= end_col {
            continue;
        }
        let token = &text[s..e];
        if !preview::is_image_path(Path::new(token)) {
            return None;
        }
        let candidate = if let Some(rest) = token.strip_prefix("~/") {
            std::env::var_os("HOME").map(|h| PathBuf::from(h).join(rest))?
        } else {
            let p = PathBuf::from(token);
            if p.is_absolute() {
                p
            } else {
                let base = std::str::from_utf8(cwd).ok().filter(|d| !d.is_empty())?;
                Path::new(base).join(p)
            }
        };
        let resolved = std::fs::canonicalize(&candidate).unwrap_or(candidate);
        if resolved.is_file() {
            return Some((start_col, end_col, resolved));
        }
        return None;
    }
    None
}

/// 读取本机 `~/.ssh/config` 及其 `Include` 引入文件中列出的 SSH 主机别名（跳过通配符，按出现顺序去重）。
fn local_ssh_hosts() -> Vec<String> {
    let mut hosts = Vec::new();
    if let Some(path) = ssh_config_path() {
        ssh_hosts_in(&path, 0, &mut hosts);
    }
    hosts
}

fn ssh_config_path() -> Option<PathBuf> {
    let home = std::env::var_os(if cfg!(windows) { "USERPROFILE" } else { "HOME" })?;
    Some(PathBuf::from(home).join(".ssh").join("config"))
}

const SSH_INCLUDE_DEPTH: usize = 16;

fn ssh_hosts_in(path: &Path, depth: usize, hosts: &mut Vec<String>) {
    let Ok(text) = std::fs::read_to_string(path) else {
        return;
    };
    for host in ssh_config_hosts(&text) {
        if !hosts.contains(&host) {
            hosts.push(host);
        }
    }
    if depth == SSH_INCLUDE_DEPTH {
        return;
    }
    let base = ssh_config_path().and_then(|config| config.parent().map(Path::to_path_buf));
    let home = base.as_deref().and_then(Path::parent);
    for included in ssh_arguments(&text, "include") {
        let pattern = match (included.strip_prefix("~/"), home, &base) {
            (Some(rest), Some(home), _) => home.join(rest),
            (None, _, Some(base)) => base.join(&included),
            _ => PathBuf::from(&included),
        };
        for file in ssh_matching_files(&pattern) {
            ssh_hosts_in(&file, depth + 1, hosts);
        }
    }
}

fn ssh_matching_files(pattern: &Path) -> Vec<PathBuf> {
    let name = pattern.file_name().and_then(|name| name.to_str());
    let (Some(name), Some(dir)) = (name, pattern.parent()) else {
        return Vec::new();
    };
    if !name.contains(['*', '?']) {
        return vec![pattern.to_path_buf()];
    }
    let entries = std::fs::read_dir(dir).into_iter().flatten().flatten();
    let mut files: Vec<PathBuf> = entries
        .filter(|entry| {
            entry
                .file_name()
                .to_str()
                .is_some_and(|found| ssh_wild(name, found))
        })
        .map(|entry| entry.path())
        .collect();
    files.sort();
    files
}

fn ssh_wild(pattern: &str, name: &str) -> bool {
    let (pattern, name): (Vec<char>, Vec<char>) = (pattern.chars().collect(), name.chars().collect());
    let mut reach = vec![false; name.len() + 1];
    reach[0] = true;
    for symbol in pattern {
        let mut next = vec![false; name.len() + 1];
        next[0] = reach[0] && symbol == '*';
        for i in 1..=name.len() {
            next[i] = match symbol {
                '*' => reach[i] || next[i - 1],
                '?' => reach[i - 1],
                other => reach[i - 1] && other == name[i - 1],
            };
        }
        reach = next;
    }
    reach[name.len()]
}

fn ssh_arguments(text: &str, keyword: &str) -> Vec<String> {
    let mut found = Vec::new();
    for line in text.lines() {
        let line = line.trim();
        if line.is_empty() || line.starts_with('#') {
            continue;
        }
        let split = line.find(|c: char| c.is_whitespace() || c == '=');
        let (word, rest) = line.split_at(split.unwrap_or(line.len()));
        if !word.eq_ignore_ascii_case(keyword) {
            continue;
        }
        let rest = rest.trim_start().strip_prefix('=').unwrap_or(rest);
        let mut quoted = false;
        let words = rest.split(|c: char| {
            quoted ^= c == '"';
            !quoted && c.is_whitespace()
        });
        found.extend(
            words
                .map(|word| word.trim_matches('"'))
                .filter(|word| !word.is_empty())
                .map(str::to_owned),
        );
    }
    found
}

fn ssh_config_hosts(text: &str) -> Vec<String> {
    let mut hosts = Vec::new();
    for name in ssh_arguments(text, "host") {
        if !name.contains(['*', '?', '!'])
            && !name.chars().any(|c| c.is_whitespace() || c.is_control())
            && !hosts.contains(&name)
        {
            hosts.push(name);
        }
    }
    hosts
}

/// 将 `ssh://` 链接解析为 `ssh` 命令行参数（支持用户名、IPv4/IPv6 主机与端口）。
struct SshUrlSpec {
    target: String,
    host_name: String,
    cwd: String,
    ssh_args: Vec<String>,
}

fn parse_ssh_url_spec(url: &str) -> Option<SshUrlSpec> {
    let prefix = url.get(..6)?;
    if !prefix.eq_ignore_ascii_case("ssh://") {
        return None;
    }
    let rest = &url[6..];
    let authority = rest.split(['/', '?', '#']).next().unwrap_or("").trim();
    if authority.is_empty() || authority.chars().any(|c| c.is_whitespace() || c.is_control()) {
        return None;
    }
    let after_auth = &rest[authority.len()..];
    let raw_path = after_auth
        .split(['?', '#'])
        .next()
        .unwrap_or("")
        .trim();
    let cwd = if raw_path.len() > 1
        && raw_path.starts_with('/')
        && !raw_path.chars().any(char::is_control)
    {
        raw_path.trim_end_matches('/').to_owned()
    } else {
        String::new()
    };

    let (user, host_port) = match authority.rsplit_once('@') {
        Some((userinfo, hp)) => {
            let user = userinfo.split(':').next().unwrap_or("");
            if user.is_empty() || user.starts_with('-') {
                return None;
            }
            (Some(user), hp)
        }
        None => (None, authority),
    };
    let (host, port) = if let Some(inner) = host_port.strip_prefix('[') {
        let (addr, tail) = inner.split_once(']')?;
        let port = if let Some(p) = tail.strip_prefix(':') {
            Some(p.parse::<u16>().ok().filter(|&n| n > 0)?)
        } else if tail.is_empty() {
            None
        } else {
            return None;
        };
        (addr, port)
    } else if let Some((h, p)) = host_port.rsplit_once(':') {
        let port = p.parse::<u16>().ok().filter(|&n| n > 0)?;
        (h, Some(port))
    } else {
        (host_port, None)
    };
    if host.is_empty() || host.starts_with('-') {
        return None;
    }

    let mut ssh_args = Vec::new();
    if let Some(port) = port {
        ssh_args.push("-p".to_owned());
        ssh_args.push(port.to_string());
    }
    ssh_args.push("--".to_owned());
    match user {
        Some(user) => ssh_args.push(format!("{user}@{host}")),
        None => ssh_args.push(host.to_owned()),
    }

    let target = match (user, port) {
        (Some(u), Some(p)) => format!("{u}@{host}:{p}"),
        (Some(u), None) => format!("{u}@{host}"),
        (None, Some(p)) => format!("{host}:{p}"),
        (None, None) => host.to_owned(),
    };

    Some(SshUrlSpec {
        target,
        host_name: host.to_owned(),
        cwd,
        ssh_args,
    })
}
