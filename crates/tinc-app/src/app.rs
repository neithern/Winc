//! Tinc 单窗口应用状态与完整终端交互逻辑（渲染已拆分至 `crate::view`）。

/// `herdr-core`（`hc`）终端后端集成。
pub mod hc;
/// 轻量级渲染性能采样（由 `TINC_PERF` 环境变量启用）。
mod perf;
mod hc_ops;
mod keyboard;
pub(crate) mod agent_panel;
mod ipc_ops;
use ipc_ops::effective_status;
/// 嵌套二叉分屏布局树与单窗格最大化。
pub(crate) mod layout;
use layout::{PaneDir, SplitAxis, SplitDivider, TabLayout};
mod menu_ops;
mod mouse;
pub(crate) mod paste;
/// 设置浮层状态与动作（外观、终端、快捷键、关于）。
pub mod settings;
/// 独立会话状态持久化（`state.json`）。
pub mod state;
/// 终端会话、光标规则与拆分管理。
pub mod terminal;

use std::borrow::Cow;
use std::collections::{HashMap, HashSet};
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
    /// 确认运行通过 `⌘+点击` 触发的可执行文件。
    OpenExecutable(PathBuf),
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


/// 待新建的终端会话请求。
#[derive(Debug, Clone)]
pub(crate) struct PendingSpawn {
    pub cwd: Vec<u8>,
    pub split_into: Option<(u16, SplitAxis)>,
    pub shell: Option<(String, Vec<String>)>,
    pub tag: Option<String>,
    pub ssh_session: Option<paste::SshSession>,
}

/// 终端网格左右与底部留白（逻辑像素）。
const PAD: f32 = 8.0;
/// 网格左侧留给命令块色带的留白（逻辑像素）。
const GUTTER: f32 = 14.0;
/// 分隔线两侧可拖动热区（逻辑像素）。
const SPLIT_GRIP: f32 = 4.0;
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
/// 首次查找的时间片预算（3 ms，保证按键输入零卡顿）。
const FIRST_FIND_SLICE: Duration = Duration::from_millis(3);
/// 后续每帧增量查找的时间片预算（8 ms）。
const FIND_SLICE: Duration = Duration::from_millis(8);
/// 终端新输出触发查找刷新的防抖间隔（250 ms）。
const FIND_REFRESH: Duration = Duration::from_millis(250);
/// 光标闪烁半周期（与 Winc 一致）。
const BLINK: Duration = Duration::from_millis(530);
/// 窗口大小或位置变化后延迟记录的时长（与 Winc `FRAME_SETTLE` 一致，避开 macOS 缩放动画中间帧）。
const FRAME_SETTLE: Duration = Duration::from_millis(500);
/// 会话状态变更后延迟防抖写回 `state.json` 的时长（防强杀/断电丢失工作区）。
const STATE_SAVE_DELAY: Duration = Duration::from_millis(1500);
/// 按钮悬停工具提示延迟显示时长（与 Winc 一致）。
pub(crate) const TOOLTIP_DELAY: Duration = Duration::from_millis(500);
/// 按钮悬停工具提示淡入淡出时长（与 Winc 一致）。
pub(crate) const TOOLTIP_FADE: Duration = Duration::from_millis(120);
/// 外部 Agent 写入窗格后的边框与角标高亮持续时长。
pub(crate) const EXTERNAL_WRITE_FLASH: Duration = Duration::from_millis(1400);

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
    /// Agent 状态总览面板底部快速回复框。
    AgentPanel,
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
    /// 顶栏右侧 Agent 状态总览面板按钮。
    AgentPanel,
    /// 顶栏「已锁定」状态胶囊按钮（点击解锁当前窗格）。
    LockPane,
    /// 拆分终端按钮。
    Split,
    /// 顶栏单窗格放大还原胶囊按钮。
    ZoomPane,
    /// 顶栏广播输入状态胶囊按钮。
    BroadcastInput,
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
    /// 取消正在进行的 SSH 远端文件上传。
    CancelUpload,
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

/// 终端 `⌘+点击` 链接的打开目标（URL 或本地文件/目录路径）。
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) enum LinkTarget {
    /// OSC 8 或纯文本 URL。
    Url(String),
    /// 本地文件或目录路径，可附带 `:行[:列]` 定位信息。
    LocalPath {
        path: PathBuf,
        line: Option<u32>,
        col: Option<u32>,
    },
}

/// 鼠标按住 `⌘` 悬停的链接信息（支持折行多段）。
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct HoveredLink {
    pub tab: u16,
    pub spans: Vec<(u64, usize, usize)>,
    pub label: String,
    pub target: LinkTarget,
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
    pub matcher: Option<TextSearch>,
    pub scan: Option<u64>,
    pub stale: bool,
    pub refreshed: Option<Instant>,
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
    /// 会话状态变更后的防抖自动保存截止时刻。
    state_save_due: Option<Instant>,
    /// 当前鼠标位置（逻辑像素）。
    pub mouse: (f32, f32),
    /// 当前键盘修饰键状态。
    pub modifiers: ModifiersState,
    /// 当前按住的左/右 Option 键状态（与 Winc 保持一致）。
    option_side: (bool, bool),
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
    /// 与 `tabs` 平行维护的嵌套分屏布局树与单窗格最大化状态。
    pub(crate) split_layouts: Vec<TabLayout>,
    /// 当前活动标签下标。
    pub active: usize,
    /// 待新建的终端队列。
    pub(crate) pending_spawns: Vec<PendingSpawn>,
    /// 启动待恢复的会话（握手完成后应用）。
    restore_state: Option<state::TincState>,
    /// 新版本首次启动时待写入首个活动终端窗格的 `--help` 欢迎字节流（可选绑定目标窗格 ID）。
    welcome_replay: Option<(Option<u16>, Vec<u8>)>,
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
    /// 窗格语义标签映射表（`pane_id -> tag`，供 Agent 按角色/任务名定位窗格）。
    pub(crate) pane_tags: HashMap<u16, String>,
    /// 已锁定的窗格编号集合（锁定后拒绝外部 IPC 写入）。
    pub(crate) locked_panes: HashSet<u16>,
    /// 外部写入高亮记录（`pane_id -> 写入时刻`，用于边框与角标淡出提示）。
    pub(crate) external_writes: HashMap<u16, Instant>,
    /// Agent 状态总览面板状态。
    pub(crate) agent_panel: agent_panel::AgentPanelUi,
    /// Tinc 独立 `herdr-core` 后端配置（`hc.json`）。
    pub(crate) hc_config: hc::HcConfig,
    /// Tinc 独立交互偏好（`prefs.json`）。
    pub(crate) prefs: settings::TincPrefs,
    /// 待确认的普通左键原地单击位置（用于松开时无拖动则移动命令行光标）。
    pending_click_move: Option<Point>,
    /// 当前正在进行矩形（列）选择的窗格编号。
    pub(crate) rect_select: Option<u16>,
    /// 当前窗口是否为全局下拉终端（Quick Terminal）。
    pub(crate) is_quick_terminal: bool,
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
    /// Tinc 主动发起的 SSH 窗格会话信息（用于连接复用与文件远端上传）。
    pane_ssh: HashMap<u16, paste::SshSession>,
    /// 后台远端文件上传事件发送端。
    paste_tx: mpsc::Sender<paste::PasteEvent>,
    /// 后台远端文件上传事件接收端。
    paste_rx: mpsc::Receiver<paste::PasteEvent>,
    /// 当前正在进行的 SSH 远端文件上传进度（由右上角 Toast 显示）。
    pub(crate) upload_progress: Option<paste::UploadProgress>,
    /// 远端上传任务递增序号（用于丢弃旧任务的延迟进度事件）。
    upload_seq: u64,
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
    /// 延迟到下一个刷新周期触发的 PTY 重绘时刻（无 `DisplayLink` 时的退回路径）。
    pty_redraw_at: Option<Instant>,
    /// 按需启用的渲染性能采样器（`TINC_PERF`）。
    perf: Option<perf::PerfStats>,
    /// macOS 14+ 显示器刷新同步链接（VSync 60–120Hz，用于合并高频 PTY 输出与平滑 UI 动画）。
    #[cfg(target_os = "macos")]
    display_link: Option<crate::macos::DisplayLink>,
    /// 显示链接当前是否处于运行状态（空闲时自动暂停，零后台开销）。
    #[cfg(target_os = "macos")]
    display_link_running: bool,
    /// 是否有尚未在下一 VSync 帧绘制的 PTY 输出变更。
    pty_pending_redraw: bool,
    /// macOS 窗口模式下红绿灯按钮右边缘距窗口左边缘的逻辑像素距离（全屏时为 0）。
    traffic_lights_end: f32,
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
                tag: None,
                ssh_session: None,
            }]
        };
        let saved_config = config.clone();
        let shells = terminal::detect_local_shells();
        let hc_config = hc::HcConfig::load();
        let hc_available = hc::is_available(&hc_config);
        let (hc_tx, hc_rx) = mpsc::channel();
        let (paste_tx, paste_rx) = mpsc::channel();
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
            dirty: false,
            focused: true,
            window_size: (1024.0, 768.0),
            window_frame,
            frame_due: None,
            state_save_due: None,
            mouse: (0.0, 0.0),
            modifiers: ModifiersState::empty(),
            option_side: (false, false),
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
            split_layouts: Vec::new(),
            active: 0,
            pending_spawns,
            restore_state,
            welcome_replay: None,
            rename: None,
            find: None,
            next_id: 0,
            next_request: 0,
            requests: Vec::new(),
            ipc_waiters: Vec::new(),
            pane_tags: HashMap::new(),
            locked_panes: HashSet::new(),
            external_writes: HashMap::new(),
            agent_panel: agent_panel::AgentPanelUi::default(),
            hc_config,
            prefs: settings::TincPrefs::load(),
            pending_click_move: None,
            rect_select: None,
            is_quick_terminal: false,
            hc_available,
            hc_panes: HashMap::new(),
            hc_tx,
            hc_rx,
            hc_live_cache: Vec::new(),
            hc_machines_cache: Vec::new(),
            ssh_hosts_cache: Vec::new(),
            pane_ssh: HashMap::new(),
            paste_tx,
            paste_rx,
            upload_progress: None,
            upload_seq: 0,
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
            #[cfg(target_os = "macos")]
            display_link: None,
            #[cfg(target_os = "macos")]
            display_link_running: false,
            pty_pending_redraw: false,
            traffic_lights_end: TRAFFIC_LIGHTS_END,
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
        self.window = Some(window.clone());
        self.apply_window_appearance();
        self.place_traffic_lights();
        self.note_window_frame();
        self.start_helper();
        // 先在窗口显示前绘制首帧再显示，避免最大化启动或首帧丢失导致白屏/全空（对齐 Winc）。
        self.redraw();
        if !self.is_quick_terminal {
            window.set_visible(true);
        }
        #[cfg(target_os = "macos")]
        {
            let redraw_win = Arc::clone(&window);
            self.display_link = crate::macos::DisplayLink::new(&window, move || {
                redraw_win.request_redraw();
            });
            self.display_link_running = false;
        }
        self.request_redraw();
    }

    /// 窗口移动或改变大小后调用（对齐 Winc `window_frame_changed`）。
    pub fn window_frame_changed(&mut self) {
        if cfg!(windows) {
            self.note_window_frame();
            self.mark_state_dirty();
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

    /// 统一变更焦点并核对输入框状态，避免焦点与打开的输入框失步（对齐 Winc `a0dc982f`）。
    pub(crate) fn set_focus(&mut self, focus: Focus) {
        if self.focus != focus {
            self.focus = focus;
            self.ime.field_preedit.clear();
        }
        self.settle_focus();
    }

    /// 核对焦点与输入框的一致性：焦点移走时收尾标签改名框，输入框已关闭时把焦点交还终端。
    pub(crate) fn settle_focus(&mut self) {
        if self.rename.is_some() && self.focus != Focus::Rename {
            self.finish_rename(true);
        }
        if self.focus == Focus::Rename && self.rename.is_none() {
            self.focus = Focus::Terminal;
            self.ime.field_preedit.clear();
        }
        if self.focus == Focus::Find && self.find.is_none() {
            self.focus = Focus::Terminal;
            self.ime.field_preedit.clear();
        }
        if self.focus == Focus::SettingsSearch && !self.settings.open {
            self.focus = Focus::Terminal;
            self.ime.field_preedit.clear();
        }
        if self.focus == Focus::AgentPanel && !self.agent_panel.open {
            self.focus = Focus::Terminal;
            self.ime.field_preedit.clear();
        }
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
            self.apply_window_appearance();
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
        self.place_traffic_lights();
        self.refresh_palette();
        self.sync_terminal_sizes();
        self.request_redraw();
    }

    /// 应用当前窗口的透明度与 macOS 毛玻璃效果。
    pub(crate) fn apply_window_appearance(&self) {
        #[cfg(target_os = "macos")]
        if let Some(window) = &self.window {
            crate::macos::apply_window_appearance(
                window,
                self.prefs.window_opacity,
                self.prefs.window_vibrancy,
                self.palette.dark,
            );
        }
    }

    /// 采用同步过来的 Tinc 独立偏好并刷新窗口外观。
    pub(crate) fn adopt_prefs(&mut self, prefs: settings::TincPrefs) {
        self.prefs = prefs;
        self.apply_window_appearance();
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

    /// 设置新版本首次启动时待写入活动终端窗格的帮助输出。
    pub(crate) fn set_welcome_help_replay(&mut self, bytes: Vec<u8>) {
        if !bytes.is_empty() {
            self.welcome_replay = Some((None, bytes));
        }
    }

    /// 取出待写入指定窗格的新版本欢迎帮助输出（若绑定了其他窗格则保留不消费）。
    pub(super) fn take_welcome_replay_for(&mut self, pane_id: u16) -> Vec<u8> {
        let matches = self
            .welcome_replay
            .as_ref()
            .is_some_and(|(target, _)| target.is_none_or(|id| id == pane_id));
        if matches {
            self.welcome_replay
                .take()
                .map_or_else(Vec::new, |(_, bytes)| bytes)
        } else {
            Vec::new()
        }
    }

    /// 标记会话状态已变更，延迟防抖后自动写回 `state.json`（防强杀/断电丢失工作区）。
    pub(crate) fn mark_state_dirty(&mut self) {
        if self.is_quick_terminal || self.tabs.is_empty() {
            return;
        }
        self.state_save_due = Some(Instant::now() + STATE_SAVE_DELAY);
    }

    /// 将当前窗口大小/位置、多标签与拆分状态保存到 `state.json`。
    pub fn save_state(&mut self) {
        self.state_save_due = None;
        if self.is_quick_terminal {
            return;
        }
        let window = self.window_frame_now();
        let mut saved_tabs = Vec::new();
        for (ti, tab) in self.tabs.iter().enumerate() {
            let ordered = tab.split_order();
            let pane_ids: Vec<u16> = ordered.iter().map(|p| p.id).collect();
            let panes = ordered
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
            let layout = self
                .split_layouts
                .get(ti)
                .and_then(|l| l.root.to_saved(&pane_ids));
            saved_tabs.push(state::SavedTab {
                name: tab.name.clone(),
                panes,
                pane_at: tab.pane_at(),
                layout,
            });
        }
        let snapshot = state::TincState {
            last_version: Some(winc_version::VERSION.to_owned()),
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
        let Some(window) = &self.window else {
            return;
        };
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
        window.request_redraw();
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

    /// 是否启用界面动画（同时尊重应用配置与 macOS 系统「减弱动态效果」）。
    pub(crate) fn animations_enabled(&self) -> bool {
        if self.config.ui_animations == Some(false) {
            return false;
        }
        #[cfg(target_os = "macos")]
        if crate::macos::reduce_motion() {
            return false;
        }
        true
    }

    /// 是否存在可用的硬件 VSync 显示链接。
    fn has_display_link(&self) -> bool {
        #[cfg(target_os = "macos")]
        {
            self.display_link.is_some()
        }
        #[cfg(not(target_os = "macos"))]
        {
            false
        }
    }

    /// 启停 macOS `CADisplayLink`（无变动时自动暂停）。
    fn is_minimized(&self) -> bool {
        self.window
            .as_ref()
            .is_some_and(|w| w.is_minimized() == Some(true))
    }

    fn set_display_link_running(&mut self, running: bool) {
        #[cfg(target_os = "macos")]
        if self.display_link_running != running {
            self.display_link_running = running;
            if let Some(link) = &mut self.display_link {
                link.set_running(running);
            }
        }
        #[cfg(not(target_os = "macos"))]
        let _ = running;
    }

    /// 当前是否有需要逐帧推进的 UI 动画（用于决定是否保持 `DisplayLink` 运行）。
    fn has_active_animation(&self) -> bool {
        if !self.animations_enabled() {
            return false;
        }
        if self.settings.open
            && self.settings.about_logo_at.is_some()
            && self.settings.about_logo_build().is_some()
        {
            return true;
        }
        if matches!(self.drag, Drag::None) {
            if self
                .tooltip
                .leaving
                .is_some_and(|(_, _, _, at)| at.elapsed() < TOOLTIP_FADE)
            {
                return true;
            }
            if self
                .tooltip
                .since
                .is_some_and(|s| s.elapsed() >= TOOLTIP_DELAY && self.tooltip_opacity() < 1.0)
            {
                return true;
            }
        }
        if self
            .external_writes
            .values()
            .any(|at| at.elapsed() < EXTERNAL_WRITE_FLASH)
        {
            return true;
        }
        false
    }

    /// 调整 macOS 红绿灯按钮位置使其在顶栏中垂直居中，并同步顶栏左侧避让宽度。
    fn place_traffic_lights(&mut self) {
        #[cfg(target_os = "macos")]
        if let Some(window) = &self.window {
            let zoom = f64::from(self.config.ui_zoom.unwrap_or(100)) / 100.0;
            if let Some(end) =
                crate::macos::place_traffic_lights(window, f64::from(TOP_BAR), 14.0, zoom)
            {
                self.traffic_lights_end = end;
            }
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
                if self.has_display_link() {
                    self.pty_pending_redraw = true;
                    self.set_display_link_running(true);
                } else {
                    self.pty_redraw_at =
                        Some(self.pty_redraw_at.map_or(next, |cur| cur.min(next)));
                }
                return;
            }
        }
        self.pty_redraw_at = None;
        self.pty_pending_redraw = false;
        self.request_redraw_with(perf::RedrawCause::Pty);
    }

    fn is_pane_in_active_tab(&self, id: u16) -> bool {
        self.tabs
            .get(self.active)
            .is_some_and(|t| t.panes().any(|p| p.id == id))
    }

    /// 窗口尺寸变化处理。
    pub fn on_resized(&mut self) {
        if self.is_minimized() {
            self.set_display_link_running(false);
        }
        self.window_frame_changed();
        self.place_traffic_lights();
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
        if self.poll_paste_events() {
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
                if let Some(find) = &mut self.find
                    && find.tab == id
                    && find.matcher.is_some()
                {
                    find.stale = true;
                }
                if active {
                    self.fetch_missing_history_for(id);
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
                        let mut cleared = false;
                        if !still_waiting {
                            if let Some(text) = self
                                .pane_by_id(id)
                                .and_then(|tab| self.selected_text_for(tab, true).ok().flatten())
                                && let Some(cb) = &mut self.clipboard
                            {
                                let _ = cb.set_text(text);
                            }
                            if let Some(tab) = self.pane_by_id_mut(id)
                                && tab.clear_after_copy
                            {
                                tab.clear_after_copy = false;
                                tab.selection = None;
                                cleared = true;
                            }
                            if cleared && self.rect_select == Some(id) {
                                self.rect_select = None;
                            }
                        }
                        cleared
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
                    let mut changed = false;
                    let mut redraw_tab = false;
                    if let Some(tab) = self.pane_by_id_mut(id)
                        && tab.cwd != path
                    {
                        tab.cwd = path;
                        changed = true;
                        redraw_tab = tab.name.is_empty() && tab.title.is_empty();
                    }
                    if changed {
                        self.mark_state_dirty();
                    }
                    redraw_tab
                }
                // 仅允许当前可见窗格通过 OSC 52 写入系统剪贴板，避免后台标签静默覆盖剪贴板（对齐 Winc）。
                Event::Clipboard(text) => {
                    if self.is_pane_viewed(id)
                        && let Some(cb) = &mut self.clipboard
                    {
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
            self.split_layouts.clear();
            self.pane_ssh.clear();
            self.active = 0;
            self.pending_spawns.push(PendingSpawn {
                cwd,
                split_into: None,
                shell: None,
                tag: None,
                ssh_session: None,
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
        if let Some(layout) = self.split_layouts.get_mut(self.active) {
            layout.replace_pane(old_id, new_id);
        }
        if let Some(tag) = self.pane_tags.remove(&old_id) {
            self.pane_tags.insert(new_id, tag);
        }
        if self.locked_panes.remove(&old_id) {
            self.locked_panes.insert(new_id);
        }
        self.pane_ssh.remove(&old_id);
        self.external_writes.remove(&old_id);
        self.requests.retain(|&(_, tid, _)| tid != old_id);
        self.request_redraw();
    }

    /// 返回当前活动标签（当前焦点窗格）的工作目录；无活动标签或未上报时返回空（由启动逻辑回退默认目录）。
    pub(crate) fn active_cwd(&self) -> Vec<u8> {
        self.tabs
            .get(self.active)
            .map(|t| t.cwd.clone())
            .unwrap_or_default()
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
            tag: None,
            ssh_session: None,
        });
        self.start_helper();
        self.flush_spawns();
        self.request_redraw();
    }

    /// 在新标签中启动 SSH 会话并注入 OpenSSH ControlMaster 复用参数，供后续拖入/粘贴文件免密上传。
    pub(super) fn new_tab_with_ssh(&mut self, base_args: Vec<String>, display_host: String) {
        let (launch_args, control_path) = paste::ssh_args_with_control(&base_args);
        let session = paste::SshSession {
            ssh_args: base_args,
            display_host,
            control_path,
        };
        self.finish_rename(true);
        self.pending_spawns.push(PendingSpawn {
            cwd: Vec::new(),
            split_into: None,
            shell: Some(("ssh".to_owned(), launch_args)),
            tag: None,
            ssh_session: Some(session),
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
                            self.new_tab_with_ssh(spec.ssh_args, spec.host_name);
                        }
                    }
                }
            }
        }
        if let Some(window) = &self.window {
            window.focus_window();
        }
    }

    /// 拆分当前标签（左右分屏，`⌘D`）。
    pub fn split_active_tab(&mut self) {
        self.split_active_tab_axis(SplitAxis::Horizontal);
    }

    /// 拆分当前标签（上下分屏，`⇧⌘D`）。
    pub fn split_active_tab_down(&mut self) {
        self.split_active_tab_axis(SplitAxis::Vertical);
    }

    fn split_active_tab_axis(&mut self, axis: SplitAxis) {
        self.finish_rename(true);
        let Some(tab) = self.tabs.get(self.active) else {
            self.new_tab(Vec::new());
            return;
        };
        let (id, cwd) = (tab.id, tab.cwd.clone());
        self.pending_spawns.push(PendingSpawn {
            cwd,
            split_into: Some((id, axis)),
            shell: None,
            tag: None,
            ssh_session: None,
        });
        self.start_helper();
        self.flush_spawns();
        self.request_redraw();
    }

    /// 临时最大化当前活动窗格，或从最大化状态还原分屏布局（`⇧⌘↩`）。
    pub fn toggle_zoom_pane(&mut self) {
        let Some(tab) = self.tabs.get(self.active) else {
            return;
        };
        if tab.pane_count() < 2 {
            return;
        }
        let active_id = tab.id;
        let Some(layout) = self.split_layouts.get_mut(self.active) else {
            return;
        };
        if layout.zoomed == Some(active_id) {
            layout.zoomed = None;
        } else {
            layout.zoomed = Some(active_id);
        }
        if self.focus == Focus::Find && self.find_bar_rect().is_none() {
            self.set_focus(Focus::Terminal);
        }
        self.sync_terminal_sizes();
        self.request_redraw();
    }

    /// 按屏幕几何方向（`⌥⌘←/→/↑/↓`）在当前标签的拆分窗格间移动焦点。
    pub(crate) fn focus_pane_dir(&mut self, dir: PaneDir) {
        let Some(tab) = self.tabs.get(self.active) else {
            return;
        };
        if tab.pane_count() < 2 {
            return;
        }
        let pane_order: Vec<u16> = tab.split_order().into_iter().map(|p| p.id).collect();
        let current_id = tab.id;
        let body = self.body_rect();
        let next = self
            .split_layouts
            .get(self.active)
            .and_then(|l| l.neighbor_in_dir(body, &pane_order, current_id, dir));
        if let Some(at) = next {
            self.focus_pane(at);
        }
    }

    /// 若当前活动标签正处于单窗格放大状态，返回 `(当前窗格序号从1起, 总窗格数)`。
    pub(crate) fn active_tab_zoomed(&self) -> Option<(usize, usize)> {
        let tab = self.tabs.get(self.active)?;
        let total = tab.pane_count();
        let layout = self.split_layouts.get(self.active)?;
        if layout.is_zoomed(total) {
            Some((tab.pane_at() + 1, total))
        } else {
            None
        }
    }

    /// 切换当前活动标签的广播输入状态（`⌥⌘I`，至少 2 个窗格时可用）。
    pub fn toggle_broadcast_input(&mut self) {
        let Some(tab) = self.tabs.get(self.active) else {
            return;
        };
        if tab.pane_count() < 2 {
            return;
        }
        if let Some(layout) = self.split_layouts.get_mut(self.active) {
            layout.broadcast = !layout.broadcast;
            self.request_redraw();
        }
    }

    /// 若当前活动标签正开启广播输入，返回参与广播的窗格总数。
    pub(crate) fn active_tab_broadcast(&self) -> Option<usize> {
        let tab = self.tabs.get(self.active)?;
        let total = tab.pane_count();
        let layout = self.split_layouts.get(self.active)?;
        (total > 1 && layout.broadcast).then_some(total)
    }

    /// 判断指定窗格是否处于锁定保护状态（拒绝外部 IPC 写入）。
    pub(crate) fn is_pane_locked(&self, id: u16) -> bool {
        self.locked_panes.contains(&id)
    }

    /// 判断当前活动窗格是否已锁定。
    pub(crate) fn active_pane_locked(&self) -> bool {
        self.tabs
            .get(self.active)
            .is_some_and(|t| self.locked_panes.contains(&t.id))
    }

    /// 切换指定窗格的锁定保护状态。
    pub(crate) fn toggle_lock_pane(&mut self, id: u16) {
        if !self.locked_panes.remove(&id) {
            self.locked_panes.insert(id);
        }
        self.request_redraw();
    }

    /// 切换当前活动窗格的锁定保护状态（`⇧⌘L`）。
    pub(crate) fn toggle_lock_active_pane(&mut self) {
        if let Some(id) = self.tabs.get(self.active).map(|t| t.id) {
            self.toggle_lock_pane(id);
        }
    }

    /// 返回指定窗格外部写入高亮的当前不透明度（0.0–1.0）。
    pub(crate) fn external_write_alpha(&self, id: u16) -> f32 {
        let Some(at) = self.external_writes.get(&id) else {
            return 0.0;
        };
        let elapsed = at.elapsed();
        if elapsed >= EXTERNAL_WRITE_FLASH {
            return 0.0;
        }
        (1.0 - elapsed.as_secs_f32() / EXTERNAL_WRITE_FLASH.as_secs_f32()).clamp(0.0, 1.0)
    }

    /// 若指定窗格当前处于矩形（列）选择状态，返回 `(起始行, 结束行, 起始列, 结束列)`。
    pub(crate) fn rect_selection_bounds(&self, tab: &TermTab) -> Option<(u64, u64, usize, usize)> {
        if self.rect_select != Some(tab.id) {
            return None;
        }
        let sel = tab.selection?;
        let (l0, l1) = if sel.anchor.line <= sel.head.line {
            (sel.anchor.line, sel.head.line)
        } else {
            (sel.head.line, sel.anchor.line)
        };
        let (c0, c1) = if sel.anchor.col <= sel.head.col {
            (sel.anchor.col, sel.head.col)
        } else {
            (sel.head.col, sel.anchor.col)
        };
        (c0 < c1).then_some((l0, l1, c0, c1))
    }

    /// 返回指定窗格在 `line` 行的选中列范围（兼容矩形列选与普通流式选区）。
    pub(crate) fn selected_cols_for(&self, tab: &TermTab, line: u64) -> Option<(usize, usize)> {
        if let Some((l0, l1, c0, c1)) = self.rect_selection_bounds(tab) {
            return (line >= l0 && line <= l1).then_some((c0, c1));
        }
        tab.selected_cols(line)
    }

    /// 判断指定窗格当前是否存在非空选区（矩形或普通）。
    pub(crate) fn has_selection_for(&self, tab: &TermTab) -> bool {
        self.rect_selection_bounds(tab).is_some() || tab.selection_range().is_some()
    }

    /// 提取指定窗格的选中文本（矩形选择按行截断尾部空格并以换行拼接）。
    pub(super) fn selected_text_for(
        &self,
        tab: &TermTab,
        lossy: bool,
    ) -> Result<Option<String>, (u64, u64)> {
        if let Some((l0, l1, c0, c1)) = self.rect_selection_bounds(tab) {
            let start = l0.max(tab.history.0);
            if start > l1 {
                return Ok(None);
            }
            if !lossy {
                let mut missing = (start..=l1).filter(|&l| tab.line(l).is_none());
                if let Some(first) = missing.next() {
                    let last = missing.next_back().unwrap_or(first);
                    return Err((first, last + 1));
                }
            }
            let mut out = String::new();
            for l in start..=l1 {
                if l > start {
                    out.push('\n');
                }
                if let Some(line) = tab.line(l) {
                    out.push_str(terminal::cells_text(line, c0, c1).trim_end_matches(' '));
                }
            }
            return Ok(Some(out));
        }
        if lossy {
            Ok(tab.selected_text_lossy())
        } else {
            tab.selected_text()
        }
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
                if self.active_tab_broadcast().is_some() && self.is_pane_in_active_tab(pane) {
                    self.paste_text_to_active(&text);
                } else {
                    let modes = self.pane_by_id(pane).map(|p| p.modes);
                    if let Some(modes) = modes {
                        let mut bytes = Vec::new();
                        input::paste(&text, modes, &mut bytes);
                        if !bytes.is_empty() {
                            self.reset_blink();
                            self.send_bytes_to_pane(pane, bytes);
                            self.request_redraw_with(perf::RedrawCause::Input);
                        }
                    }
                }
            }
            ConfirmAction::OpenExecutable(path) => {
                open_paths_with_system(&[path]);
            }
        }
    }

    /// 请求关闭当前窗口；若仍有程序在运行且启用了关闭前确认，则弹出窗口内确认浮层。
    pub fn request_close_window(&mut self) {
        if self.is_quick_terminal {
            #[cfg(target_os = "macos")]
            if let Some(window) = &self.window {
                crate::macos::hide_quick_window(window, false);
            }
            return;
        }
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
        self.pane_ssh.remove(&id);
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
                if index < self.split_layouts.len() {
                    self.split_layouts.remove(index);
                }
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
                if let Some(layout) = self.split_layouts.get_mut(index) {
                    layout.remove_pane(id);
                }
            }
        }
        if self.rect_select == Some(id) {
            self.rect_select = None;
        }
        self.pane_tags.remove(&id);
        self.locked_panes.remove(&id);
        self.external_writes.remove(&id);
        self.requests.retain(|&(_, tab_id, _)| tab_id != id);
        self.notify_ipc_waiters(id, WaitEvent::Closed);
        if self.find.as_ref().is_some_and(|f| f.tab == id) {
            self.close_find();
        }
        if self.rename.as_ref().is_some_and(|(tid, _)| *tid == id) {
            self.rename = None;
            self.settle_focus();
        }
        if self.tabs.is_empty() && self.pending_spawns.is_empty() {
            self.client = None;
            self.ready = false;
            self.should_close = true;
        } else {
            self.sync_terminal_sizes();
            self.mark_state_dirty();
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
            self.mark_state_dirty();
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
        let was_zoomed = self
            .split_layouts
            .get_mut(self.active)
            .and_then(|l| l.zoomed.take())
            .is_some();
        let (all, _) = take_group(&mut self.tabs, self.active);
        put_group(&mut self.tabs, self.active, all, at);
        if self.focus == Focus::Find
            && self
                .find
                .as_ref()
                .is_some_and(|f| self.tabs.get(self.active).is_some_and(|t| t.id != f.tab))
        {
            self.set_focus(Focus::Terminal);
        }
        if was_zoomed {
            self.sync_terminal_sizes();
        }
        self.mark_state_dirty();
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
        self.set_focus(Focus::Rename);
        self.reset_blink();
        self.request_redraw();
    }

    /// 结束标签重命名（`commit` 为真时应用新名字）。
    fn finish_rename(&mut self, commit: bool) {
        let Some((id, field)) = self.rename.take() else {
            return;
        };
        let mut renamed = false;
        if commit && let Some(tab) = self.pane_by_id_mut(id) {
            let name = field.text().trim();
            if !tab.name.is_empty() || name != tab.label() {
                tab.name = name.to_owned();
                renamed = true;
            }
        }
        if renamed {
            self.mark_state_dirty();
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
                matcher: None,
                scan: None,
                stale: false,
                refreshed: None,
            });
            if !loaded {
                self.request_history(id, history, ReqKind::Find);
            }
        }
        if let Some(find) = &mut self.find {
            find.field.select_all();
        }
        self.ime.field_preedit.clear();
        self.set_focus(Focus::Find);
        self.reset_blink();
        self.recompute_find();
        self.request_redraw();
    }

    /// 关闭查找条。
    fn close_find(&mut self) {
        self.find = None;
        self.ime.field_preedit.clear();
        self.requests.retain(|r| r.2 != ReqKind::Find);
        self.settle_focus();
        self.request_redraw();
    }

    /// 重新计算查找条的全部匹配（先跑 3ms 初始时间片，剩余部分在后续帧增量扫描）。
    fn recompute_find(&mut self) {
        self.restart_find();
        if self.continue_find(FIRST_FIND_SLICE) {
            self.request_redraw();
        }
    }

    fn restart_find(&mut self) {
        let Some(find) = &mut self.find else {
            return;
        };
        let query = find.field.text();
        find.matches.clear();
        find.current = None;
        find.invalid = false;
        find.matcher = None;
        find.scan = None;
        find.stale = false;
        find.refreshed = None;
        if query.is_empty() {
            return;
        }
        match TextSearch::new(
            query,
            find.case_sensitive,
            find.whole_word,
            find.regex,
        ) {
            Ok(m) => {
                find.matcher = Some(m);
                find.scan = self
                    .tabs
                    .iter()
                    .flat_map(|t| t.panes())
                    .find(|p| p.id == find.tab)
                    .map(|p| p.history.0);
            }
            Err(_) => {
                find.invalid = true;
            }
        }
    }

    fn continue_find(&mut self, budget: Duration) -> bool {
        let Some(find) = &self.find else {
            return false;
        };
        if find.scan.is_none() || find.matcher.is_none() {
            return false;
        }
        let tab_id = find.tab;
        let Some(tab) = self
            .tabs
            .iter()
            .flat_map(|t| t.panes())
            .find(|p| p.id == tab_id)
        else {
            if let Some(f) = &mut self.find {
                f.scan = None;
            }
            return false;
        };
        let hist_start = tab.history.0;
        let hist_end = tab.history.1;
        let total_end = hist_end + tab.rows.len() as u64;

        let find = self.find.as_mut().expect("checked above");
        let Some(matcher) = &find.matcher else {
            find.scan = None;
            return false;
        };
        let mut cursor = find.scan.unwrap_or(hist_start).max(hist_start);
        let start_time = Instant::now();
        let prev_len = find.matches.len();

        while cursor < hist_end {
            let next_chunk = find
                .chunks
                .iter()
                .filter(|(s, c)| !c.is_empty() && *s + c.len() as u64 > cursor)
                .min_by_key(|(s, _)| *s);
            let Some(&(c_start, ref chunk)) = next_chunk else {
                cursor = hist_end;
                break;
            };
            if cursor < c_start {
                cursor = c_start;
            }
            if cursor >= hist_end {
                cursor = hist_end;
                break;
            }
            let end_in_chunk = (hist_end - c_start).min(chunk.len() as u64) as usize;
            let mut idx = (cursor - c_start) as usize;
            while idx < end_in_chunk {
                let line = c_start + idx as u64;
                let text = &chunk[idx].0;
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
                idx += 1;
                cursor = line + 1;
                if idx & 63 == 0 && start_time.elapsed() >= budget {
                    find.scan = Some(cursor);
                    return true;
                }
            }
        }

        while cursor < total_end {
            let r = (cursor - hist_end) as usize;
            let Some(row) = tab.rows.get(r) else {
                break;
            };
            let text = logical_text(row);
            for (a, b) in matcher.find_all(text) {
                find.matches.push((
                    Point {
                        line: cursor,
                        col: col_at(text, a),
                    },
                    Point {
                        line: cursor,
                        col: col_at(text, b),
                    },
                ));
            }
            cursor += 1;
            if r & 63 == 63 && start_time.elapsed() >= budget {
                find.scan = Some(cursor);
                return true;
            }
        }

        find.scan = None;
        let should_reveal = find.current.is_none() && !find.matches.is_empty();
        if should_reveal {
            find.current = Some(find.matches.len() - 1);
        }
        let changed = find.matches.len() != prev_len || should_reveal;
        if should_reveal {
            self.reveal_find_match();
        }
        changed
    }

    fn find_tick(&mut self) -> bool {
        let Some(find) = &mut self.find else {
            return false;
        };
        if find.scan.is_some() {
            self.continue_find(FIND_SLICE);
            return self.find.as_ref().is_some_and(|f| f.scan.is_some());
        }
        if find.stale && find.refreshed.is_none_or(|t| t.elapsed() >= FIND_REFRESH) {
            find.stale = false;
            find.refreshed = Some(Instant::now());
            self.restart_find();
            self.continue_find(FIND_SLICE);
            return self.find.as_ref().is_some_and(|f| f.scan.is_some());
        }
        false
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
        self.rect_select = None;
        if let Some(tab) = self.pane_by_id_mut(tab_id) {
            tab.selection = Some(Selection {
                anchor: start,
                head: end,
                unit: Unit::Char,
            });
            tab.reveal(start.line);
        }
        self.clear_find_bar(tab_id, start, end);
        self.fetch_missing_history_for(tab_id);
        self.request_redraw();
    }

    /// 若当前高亮命中被窗格右上角查找条遮挡，向下滚动留出空间。
    fn clear_find_bar(&mut self, tab_id: u16, start: Point, end: Point) {
        let Some(bar) = self.find_bar_rect() else {
            return;
        };
        let Some(card) = self.pane_rect_by_id(tab_id) else {
            return;
        };
        let grid = Self::grid_rect_for(card);
        let lh = self.fonts.terminal_line_height;
        let cell = self.metrics.terminal_cell;
        let delta = {
            let Some(tab) = self.pane_by_id(tab_id) else {
                return;
            };
            let (first, cut) = tab.viewport();
            let origin = grid.y - cut * lh;
            let display = tab.display_of(start.line);
            let y = origin + display.saturating_sub(first) as f32 * lh;
            let right = grid.x + end.col as f32 * cell;
            if display >= first && y < bar.bottom() && right > bar.x {
                Some(f64::from(((bar.bottom() - y) / lh.max(1.0)).ceil()))
            } else {
                None
            }
        };
        if let Some(delta) = delta
            && let Some(tab) = self.pane_by_id_mut(tab_id)
        {
            let (pos, _) = tab.scroll_position();
            tab.set_scroll_position(pos + delta);
        }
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
        let active_tab_idx = saved.active.min(saved.tabs.len().saturating_sub(1));
        for (tab_idx, saved_tab) in saved.tabs.into_iter().enumerate() {
            let mut panes = Vec::new();
            let active_pane_idx = saved_tab.pane_at.min(saved_tab.panes.len().saturating_sub(1));
            for (pane_idx, saved_pane) in saved_tab.panes.into_iter().enumerate() {
                self.next_id = self.next_id.wrapping_add(1);
                let id = self.next_id;
                let is_active_pane = tab_idx == active_tab_idx && pane_idx == active_pane_idx;
                let cwd_str = saved_pane.cwd;
                let cwd = cwd_str.clone().into_bytes();
                if let Some(addr) = saved_pane.hc
                    && hc_ready
                {
                    if is_active_pane
                        && let Some((target, _)) = &mut self.welcome_replay
                    {
                        *target = Some(id);
                    }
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
                    let replay = if is_active_pane {
                        self.take_welcome_replay_for(id)
                    } else {
                        Vec::new()
                    };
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
                            replay,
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
                let pane_ids: Vec<u16> = panes.iter().map(|p| p.id).collect();
                let shares: Vec<(u16, f32)> = panes.iter().map(|p| (p.id, p.share)).collect();
                let layout = saved_tab
                    .layout
                    .as_ref()
                    .and_then(|saved| layout::SplitNode::from_saved(saved, &pane_ids))
                    .map(|root| TabLayout {
                        root,
                        zoomed: None,
                        broadcast: false,
                    })
                    .unwrap_or_else(|| TabLayout::from_horizontal_panes(&shares));
                let index = self.tabs.len();
                put_group(&mut self.tabs, index, panes, saved_tab.pane_at);
                self.split_layouts.push(layout);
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
                if let Some((target @ None, _)) = &mut self.welcome_replay {
                    *target = Some(id);
                }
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
                let replay = self.take_welcome_replay_for(id);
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
                        replay,
                        record: None,
                    });
                }
            }
            if let Some(session) = req.ssh_session {
                self.pane_ssh.insert(id, session);
            }
            if let Some(tag) = req.tag.as_deref().map(str::trim).filter(|s| !s.is_empty()) {
                self.pane_tags.insert(id, tag.to_owned());
            }
            let mut tab = TermTab::new(id, size);
            tab.cwd = cwd;
            tab.shell = explicit_label;
            if let Some((parent_id, axis)) = req.split_into
                && let Some(index) = self
                    .tabs
                    .iter()
                    .position(|t| t.panes().any(|pane| pane.id == parent_id))
            {
                insert_pane(&mut self.tabs, index, tab);
                if let Some(layout) = self.split_layouts.get_mut(index) {
                    layout.split_pane(parent_id, id, axis);
                } else {
                    self.split_layouts.push(TabLayout::single(id));
                }
                self.active = index;
            } else {
                self.tabs.push(tab);
                self.split_layouts.push(TabLayout::single(id));
                self.active = self.tabs.len() - 1;
            }
        }
        self.sync_terminal_sizes();
        self.mark_state_dirty();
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
        if cfg!(target_os = "macos") && !fullscreen && self.traffic_lights_end > 0.0 {
            self.traffic_lights_end + 10.0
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

    /// 计算第 `index` 个标签各窗格的可选矩形（放大模式下隐藏窗格为 `None`）。
    pub(crate) fn pane_rects_opt(&self, index: usize, tab: &TermTab) -> Vec<Option<Rect>> {
        let body = self.body_rect();
        let pane_order: Vec<u16> = tab.split_order().into_iter().map(|p| p.id).collect();
        if let Some(layout) = self.split_layouts.get(index) {
            layout.compute(body, &pane_order).0
        } else {
            let shares: Vec<(u16, f32)> = tab
                .split_order()
                .into_iter()
                .map(|p| (p.id, p.share))
                .collect();
            TabLayout::from_horizontal_panes(&shares)
                .compute(body, &pane_order)
                .0
        }
    }

    /// 计算当前活动标签各窗格的可选矩形与所有可交互分隔线。
    pub(crate) fn active_pane_layout(&self) -> (Vec<Option<Rect>>, Vec<SplitDivider>) {
        let body = self.body_rect();
        let Some(tab) = self.tabs.get(self.active) else {
            return (Vec::new(), Vec::new());
        };
        let pane_order: Vec<u16> = tab.split_order().into_iter().map(|p| p.id).collect();
        if let Some(layout) = self.split_layouts.get(self.active) {
            layout.compute(body, &pane_order)
        } else {
            let shares: Vec<(u16, f32)> = tab
                .split_order()
                .into_iter()
                .map(|p| (p.id, p.share))
                .collect();
            TabLayout::from_horizontal_panes(&shares).compute(body, &pane_order)
        }
    }

    /// 吸顶命令行条的位置（紧贴窗格顶部，与 Winc `terminal_sticky_band` 一致）。
    pub(crate) fn sticky_band_for(&self, card: Rect) -> Rect {
        let lh = self.fonts.terminal_line_height;
        Rect::new(card.x, card.y, card.w, PAD + lh)
    }

    /// 当前活动标签中指定窗格的可见卡片矩形（未显示或被放大隐藏时返回 `None`）。
    pub(crate) fn pane_rect_by_id(&self, id: u16) -> Option<Rect> {
        let tab = self.tabs.get(self.active)?;
        let idx = tab.split_order().iter().position(|p| p.id == id)?;
        self.pane_rects_opt(self.active, tab).get(idx).copied().flatten()
    }

    /// 目标窗格右上角查找条位置。
    pub(crate) fn find_bar_rect(&self) -> Option<Rect> {
        let find = self.find.as_ref()?;
        let card = self.pane_rect_by_id(find.tab)?;
        let w = FIND_W.min((card.w - 24.0).max(0.0));
        if w < 140.0 {
            return None;
        }
        Some(Rect::new(
            card.right() - 12.0 - w,
            card.y + 6.0,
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

    fn split_dividers(&self) -> Vec<SplitDivider> {
        self.active_pane_layout().1
    }

    /// 返回第 `index` 条分隔线的方向轴，用于切换左右/上下调整光标。
    pub(super) fn split_divider_axis(&self, index: usize) -> Option<SplitAxis> {
        self.split_dividers().get(index).map(|d| d.axis)
    }

    fn split_at(&self, x: f32, y: f32) -> Option<usize> {
        self.split_dividers().iter().position(|div| {
            let r = div.rect;
            let hit = match div.axis {
                SplitAxis::Horizontal => {
                    Rect::new(r.x - SPLIT_GRIP, r.y, r.w + 2.0 * SPLIT_GRIP, r.h)
                }
                SplitAxis::Vertical => {
                    Rect::new(r.x, r.y - SPLIT_GRIP, r.w, r.h + 2.0 * SPLIT_GRIP)
                }
            };
            hit.contains(x, y)
        })
    }

    fn drag_split(&mut self, index: usize, x: f32, y: f32) {
        let body = self.body_rect();
        let Some(layout) = self.split_layouts.get_mut(self.active) else {
            return;
        };
        if layout.drag_divider(index, x, y, body) {
            self.sync_terminal_sizes();
            self.mark_state_dirty();
            self.request_redraw();
        }
    }

    fn reset_split(&mut self, index: usize) {
        let Some(layout) = self.split_layouts.get_mut(self.active) else {
            return;
        };
        if layout.reset_divider(index) {
            self.sync_terminal_sizes();
            self.mark_state_dirty();
            self.request_redraw();
        }
    }

    fn active_pane_rect(&self) -> Rect {
        let body = self.body_rect();
        let Some(tab) = self.tabs.get(self.active) else {
            return body;
        };
        self.pane_rects_opt(self.active, tab)
            .get(tab.pane_at())
            .and_then(|r| *r)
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
        let rects = self.pane_rects_opt(self.active, tab);
        let order: Vec<(u16, Size)> = tab
            .split_order()
            .into_iter()
            .enumerate()
            .filter_map(|(i, pane)| {
                let rect = rects.get(i).and_then(|r| *r)?;
                Some((pane.id, self.grid_size_for(rect)))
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
        if let Some(id) = self.tabs.get(self.active).map(|t| t.id) {
            self.fetch_missing_history_for(id);
        }
    }

    fn fetch_missing_history_for(&mut self, tab_id: u16) {
        let Some(range) = self.pane_by_id_mut(tab_id).and_then(|tab| {
            let range = tab.missing()?;
            if tab.requested == Some(range) {
                return None;
            }
            tab.requested = Some(range);
            Some(range)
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

    fn send_bytes_to_pane(&mut self, pane_id: u16, bytes: Vec<u8>) {
        if bytes.is_empty() {
            return;
        }
        if let Some(hp) = self.hc_panes.get_mut(&pane_id)
            && hp.starting
        {
            hp.buffer_input(&bytes);
            return;
        }
        if self.client.is_none() {
            return;
        }
        let credit_due = {
            let Some(pane) = self.pane_by_id_mut(pane_id) else {
                return;
            };
            if pane.ended.is_some() {
                return;
            }
            pane.scroll = 0;
            pane.scroll_frac = 0.0;
            pane.jump = None;
            std::mem::take(&mut pane.credit_due)
        };
        let Some(client) = &self.client else {
            return;
        };
        let mut rest = bytes.len() as u64;
        for chunk in bytes.chunks(INPUT_CHUNK) {
            rest -= chunk.len() as u64;
            client.send(&ToHelper::Input {
                tab: pane_id,
                bytes: chunk.to_vec(),
                rest,
            });
        }
        if credit_due {
            client.send(&ToHelper::Credit { tab: pane_id });
        }
    }

    fn send_input(&mut self, bytes: Vec<u8>) {
        self.reset_blink();
        if bytes.is_empty() {
            return;
        }
        if self.active_tab_broadcast().is_some() {
            let pane_ids: Vec<u16> = self
                .tabs
                .get(self.active)
                .map(|t| t.split_order().into_iter().map(|p| p.id).collect())
                .unwrap_or_default();
            for id in pane_ids {
                self.send_bytes_to_pane(id, bytes.clone());
            }
        } else if let Some(active_id) = self.tabs.get(self.active).map(|t| t.id) {
            self.send_bytes_to_pane(active_id, bytes);
        } else {
            return;
        }
        self.request_redraw_with(perf::RedrawCause::Input);
    }

    /// 按各目标窗格各自的括号粘贴模式编码并发送粘贴文本（开启广播输入时同步发送到本标签所有窗格）。
    pub(super) fn paste_text_to_active(&mut self, text: &str) {
        self.reset_blink();
        let targets: Vec<(u16, Modes)> = if self.active_tab_broadcast().is_some() {
            self.tabs
                .get(self.active)
                .map(|t| t.split_order().into_iter().map(|p| (p.id, p.modes)).collect())
                .unwrap_or_default()
        } else {
            self.tabs
                .get(self.active)
                .map(|t| vec![(t.id, t.modes)])
                .unwrap_or_default()
        };
        if targets.is_empty() {
            return;
        }
        let mut sent = false;
        for (pane_id, modes) in targets {
            let mut bytes = Vec::new();
            input::paste(text, modes, &mut bytes);
            if !bytes.is_empty() {
                self.send_bytes_to_pane(pane_id, bytes);
                sent = true;
            }
        }
        if sent {
            self.request_redraw_with(perf::RedrawCause::Input);
        }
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
                    label: uri.clone(),
                    target: LinkTarget::Url(uri),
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
                    label: uri.clone(),
                    target: LinkTarget::Url(uri),
                });
            }
        }

        // 3. 识别任意本地文件/目录路径（支持绝对路径、~/、相对 cwd 与 :行[:列] 后缀）。
        if let Some((s, e, path, target_line, target_col)) =
            local_path_at_col(logical_text(line), col, &tab.cwd)
        {
            let label = format_local_label(&path, target_line, target_col);
            return Some(HoveredLink {
                tab: tab.id,
                spans: vec![(line_no, s, e)],
                label,
                target: LinkTarget::LocalPath {
                    path,
                    line: target_line,
                    col: target_col,
                },
            });
        }
        None
    }

    /// 打开 `⌘+点击` 命中的链接：URL 直接打开；本地路径按默认关联编辑器协议跳转行列号，
    /// 对会被直接执行的可执行文件先弹出内置确认框，其余回退系统默认应用。
    pub(super) fn open_hovered_link(&mut self, link: HoveredLink) {
        match link.target {
            LinkTarget::Url(uri) => open_url(&uri),
            LinkTarget::LocalPath { path, line, col } => {
                #[cfg(target_os = "macos")]
                let bundle_id = crate::macos::default_app_bundle_id(&path);
                #[cfg(not(target_os = "macos"))]
                let bundle_id: Option<String> = None;

                if let (Some(line), Some(id)) = (line, bundle_id.as_deref())
                    && let Some(editor_url) = editor_url_for_bundle_id(id, &path, line, col)
                {
                    open_url(&editor_url);
                    return;
                }

                if should_confirm_executable(&path, bundle_id.as_deref()) {
                    let name = path
                        .file_name()
                        .and_then(|n| n.to_str())
                        .unwrap_or_else(|| path.to_str().unwrap_or("可执行文件"));
                    self.open_confirm(
                        format!("运行可执行文件“{name}”？"),
                        format!("{} 将由系统默认终端执行。", path.display()),
                        "运行".to_owned(),
                        true,
                        ConfirmAction::OpenExecutable(path),
                    );
                    return;
                }

                open_paths_with_system(&[path]);
            }
        }
    }

    /// 处理窗口焦点变化。
    pub fn on_focus(&mut self, focused: bool) {
        self.focused = focused;
        self.reset_blink();
        if focused {
            if let Some(tab) = self.tabs.get_mut(self.active) {
                tab.mark_seen();
            }
            self.mark_state_dirty();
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
        if self.is_minimized() {
            self.set_display_link_running(false);
            self.dirty = false;
            self.pty_redraw_at = None;
            self.pty_pending_redraw = false;
            return;
        }
        #[cfg(target_os = "macos")]
        if self.display_link_running
            && !self.dirty
            && !self.pty_pending_redraw
            && !self.has_active_animation()
        {
            self.set_display_link_running(false);
            return;
        }
        let pty_tick = std::mem::take(&mut self.pty_pending_redraw);
        let frame_start = Instant::now();
        let t_redraw = self.perf.is_some().then_some(frame_start);
        if pty_tick
            && !self.dirty
            && let Some(perf) = &mut self.perf
        {
            perf.record_request(false, perf::RedrawCause::Pty);
        }
        self.dirty = false;
        self.pty_redraw_at = None;
        self.last_draw = Some(frame_start);
        if self.find_tick() {
            self.request_redraw();
        }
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
        #[cfg(target_os = "macos")]
        if self.display_link_running && !pty_tick && !self.has_active_animation() {
            self.set_display_link_running(false);
        }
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
        if let Some(up) = &self.upload_progress
            && !up.visible()
        {
            let show_at = up.started_at + paste::PROGRESS_SHOW_DELAY;
            if now >= show_at {
                redraw = true;
            } else {
                due = Some(due.map_or(show_at, |d| d.min(show_at)));
            }
        }

        if let Some(at) = self.frame_due {
            if now >= at {
                self.frame_due = None;
                self.note_window_frame();
                self.mark_state_dirty();
            } else {
                due = Some(due.map_or(at, |d| d.min(at)));
            }
        }

        if let Some(at) = self.state_save_due {
            if now >= at {
                self.state_save_due = None;
                if !self.tabs.is_empty() {
                    self.save_state();
                }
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

        let animations = self.animations_enabled();
        let use_display_link = self.has_display_link();
        let mut run_display_link = self.pty_pending_redraw;

        if self.settings.open && self.settings.about_logo_at.is_some() {
            if animations && self.settings.about_logo_build().is_some() {
                if use_display_link {
                    run_display_link = true;
                } else {
                    let next = now + Duration::from_millis(16);
                    due = Some(due.map_or(next, |d| d.min(next)));
                    redraw = true;
                }
            } else {
                self.settings.about_logo_at = None;
                redraw = true;
            }
        }

        if matches!(self.drag, Drag::None) {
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
                        if use_display_link {
                            run_display_link = true;
                        } else {
                            let next = now + Duration::from_millis(16);
                            due = Some(due.map_or(next, |d| d.min(next)));
                            redraw = true;
                        }
                    }
                }
            }
            if let Some((_, _, _, at)) = self.tooltip.leaving {
                if !animations || now.duration_since(at) >= TOOLTIP_FADE {
                    self.tooltip.leaving = None;
                    redraw = true;
                } else if use_display_link {
                    run_display_link = true;
                } else {
                    let next = now + Duration::from_millis(16);
                    due = Some(due.map_or(next, |d| d.min(next)));
                    redraw = true;
                }
            }
        }
        if !self.external_writes.is_empty() {
            let before = self.external_writes.len();
            self.external_writes
                .retain(|_, at| now.duration_since(*at) < EXTERNAL_WRITE_FLASH);
            if self.external_writes.len() != before {
                redraw = true;
            }
            if !self.external_writes.is_empty() {
                if animations && use_display_link {
                    run_display_link = true;
                } else {
                    let next = now + Duration::from_millis(16);
                    due = Some(due.map_or(next, |d| d.min(next)));
                    redraw = true;
                }
            }
        }

        let minimized = self.is_minimized();
        if minimized {
            run_display_link = false;
        }
        if use_display_link {
            self.set_display_link_running(run_display_link);
        }

        if let Some(find) = &self.find
            && find.scan.is_none()
            && find.stale
        {
            let at = find.refreshed.map_or(now, |t| t + FIND_REFRESH);
            if now >= at {
                redraw = true;
            } else {
                due = Some(due.map_or(at, |d| d.min(at)));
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

        let needs_blink = self.focused
            && !minimized
            && match self.focus {
                Focus::Terminal => {
                    !self.settings.open
                        && !self.agent_panel.open
                        && self.tabs.get(self.active).is_some_and(|t| {
                            t.cursor.visible
                                && t.ended.is_none()
                                && self.terminal_cursor(t.cursor).1
                        })
                }
                Focus::Find | Focus::Rename | Focus::SettingsSearch | Focus::AgentPanel => true,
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

/// 使用系统默认应用打开一个或多个本地文件（如图片）。
pub(crate) fn open_paths_with_system(paths: &[PathBuf]) {
    if paths.is_empty() {
        return;
    }
    #[cfg(target_os = "macos")]
    {
        let _ = std::process::Command::new("open").args(paths).spawn();
    }
    #[cfg(target_os = "linux")]
    {
        for path in paths {
            let _ = std::process::Command::new("xdg-open").arg(path).spawn();
        }
    }
    #[cfg(windows)]
    {
        for path in paths {
            let _ = std::process::Command::new("cmd")
                .args(["/C", "start", ""])
                .arg(path)
                .spawn();
        }
    }
}

/// 将本地路径与可选行列号格式化为悬停提示文本。
fn format_local_label(path: &Path, line: Option<u32>, col: Option<u32>) -> String {
    match (line, col) {
        (Some(l), Some(c)) => format!("{}:{l}:{c}", path.display()),
        (Some(l), None) => format!("{}:{l}", path.display()),
        _ => path.display().to_string(),
    }
}

/// 若 `bundle_id` 对应的编辑器支持 `<scheme>://file/<绝对路径>:<行>[:<列>]` 协议，返回跳转 URL。
fn editor_url_for_bundle_id(
    bundle_id: &str,
    path: &Path,
    line: u32,
    col: Option<u32>,
) -> Option<String> {
    let scheme = match bundle_id.to_ascii_lowercase().as_str() {
        "com.deeix.winc" => "winc",
        "com.microsoft.vscode" => "vscode",
        "com.microsoft.vscodeinsiders" => "vscode-insiders",
        "com.vscodium" | "com.visualstudio.code.oss" => "vscodium",
        "com.todesktop.230313mzl4w4u92" => "cursor",
        "com.exafunction.windsurf" => "windsurf",
        "com.trae.app" => "trae",
        "dev.zed.zed" | "dev.zed.zed-preview" => "zed",
        _ => return None,
    };
    let encoded = percent_encode_url_path(path);
    let slash = if encoded.starts_with('/') { "" } else { "/" };
    Some(match col {
        Some(c) => format!("{scheme}://file{slash}{encoded}:{line}:{c}"),
        None => format!("{scheme}://file{slash}{encoded}:{line}"),
    })
}

/// 对绝对文件路径做 URL 路径百分号编码（保留 ASCII 字母数字与 `/-._~`，冒号编码为 `%3A`）。
fn percent_encode_url_path(path: &Path) -> String {
    let bytes = os_bytes(path.as_os_str());
    let mut out = String::with_capacity(bytes.len());
    for byte in bytes {
        if byte.is_ascii_alphanumeric() || b"/-._~".contains(&byte) {
            out.push(char::from(byte));
        } else {
            use std::fmt::Write;
            let _ = write!(out, "%{byte:02X}");
        }
    }
    out
}

/// 判断通过系统 `open` 打开 `path` 时是否会被直接作为可执行文件运行，需要弹出确认框。
fn should_confirm_executable(path: &Path, bundle_id: Option<&str>) -> bool {
    if !path.is_file() {
        return false;
    }
    if let Some(ext) = path.extension().and_then(|e| e.to_str())
        && (ext.eq_ignore_ascii_case("command") || ext.eq_ignore_ascii_case("tool"))
    {
        return true;
    }
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        let is_exec = path
            .metadata()
            .is_ok_and(|m| m.permissions().mode() & 0o111 != 0);
        if !is_exec {
            return false;
        }
        if path.extension().is_none() {
            return true;
        }
        if let Some(id) = bundle_id {
            return matches!(
                id.to_ascii_lowercase().as_str(),
                "com.apple.terminal"
                    | "com.deeix.tinc"
                    | "com.googlecode.iterm2"
                    | "dev.warp.warp-stable"
                    | "com.mitchellh.ghostty"
                    | "net.kovidgoyal.kitty"
                    | "org.alacritty"
                    | "com.github.wez.wezterm"
            );
        }
    }
    #[cfg(not(unix))]
    let _ = bundle_id;
    false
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
    #[cfg(target_os = "macos")]
    {
        // 剔除 macOS 独有的 `LC_CTYPE=UTF-8`（以及空的区域变量）：macOS `ssh` 默认
        // `SendEnv LANG LC_*` 会将其透传至远端 Linux，导致远端 `setlocale` 失败并退回
        // `C` locale，引起 SSH 终端输入 CJK 后光标移动/退格错位。
        env.retain(|(k, v)| {
            !(k.as_slice() == b"LC_CTYPE" && v.as_slice() == b"UTF-8")
                && !(matches!(k.as_slice(), b"LANG" | b"LC_ALL" | b"LC_CTYPE") && v.is_empty())
        });
        // 从图形界面启动（或清除 `LC_CTYPE=UTF-8`）后若无有效区域设置，补跨平台通用的
        // UTF-8 `LANG`，防止 `winc-pty` 辅助进程兜底再次注入 macOS 专用的 `LC_CTYPE=UTF-8`。
        if !env
            .iter()
            .any(|(k, _)| matches!(k.as_slice(), b"LANG" | b"LC_ALL" | b"LC_CTYPE"))
        {
            let locale: &[u8] = if std::path::Path::new("/usr/share/locale/C.UTF-8").is_dir() {
                b"C.UTF-8"
            } else {
                b"en_US.UTF-8"
            };
            env.push((b"LANG".to_vec(), locale.to_vec()));
        }
    }
    env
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

/// 在终端行内定位包含 `col` 的本地文件或目录路径（支持绝对路径、`~/`、相对 `cwd` 与 `:行[:列]`）。
fn local_path_at_col(
    text: &str,
    col: usize,
    cwd: &[u8],
) -> Option<(usize, usize, PathBuf, Option<u32>, Option<u32>)> {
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
        if token.contains("://") || matches!(token, "." | "..") {
            return None;
        }
        // 优先尝试完整路径（避免误拆文件名本身含 `:数字` 的文件）。
        if let Some(resolved) = resolve_local_candidate(token, cwd) {
            return Some((start_col, end_col, resolved, None, None));
        }
        // 回退尝试拆分末尾 `:行[:列]`。
        if let Some((path_part, target_line, target_col)) = split_line_col(token)
            && let Some(resolved) = resolve_local_candidate(path_part, cwd)
            && resolved.is_file()
        {
            return Some((start_col, end_col, resolved, Some(target_line), target_col));
        }
        return None;
    }
    None
}

/// 将本地路径片段（支持 `~/`、绝对路径、相对 `cwd` 及 `git diff` 的 `a/` `b/` 前缀）解析为存在的路径。
fn resolve_local_candidate(raw: &str, cwd: &[u8]) -> Option<PathBuf> {
    if raw.is_empty() || matches!(raw, "." | "..") {
        return None;
    }
    let resolve = |s: &str| -> Option<PathBuf> {
        let candidate = if s == "~" {
            std::env::var_os("HOME").map(PathBuf::from)?
        } else if let Some(rest) = s.strip_prefix("~/") {
            std::env::var_os("HOME").map(|h| PathBuf::from(h).join(rest))?
        } else {
            let p = PathBuf::from(s);
            if p.is_absolute() {
                p
            } else {
                let base = std::str::from_utf8(cwd).ok().filter(|d| !d.is_empty())?;
                Path::new(base).join(p)
            }
        };
        candidate
            .exists()
            .then(|| std::fs::canonicalize(&candidate).unwrap_or(candidate))
    };
    if let Some(found) = resolve(raw) {
        return Some(found);
    }
    if let Some(stripped) = raw.strip_prefix("a/").or_else(|| raw.strip_prefix("b/"))
        && let Some(found) = resolve(stripped)
        && found.is_file()
    {
        return Some(found);
    }
    None
}

/// 拆分路径末尾的 `:行` 或 `:行:列`（行号和列号均从 1 起）。
fn split_line_col(token: &str) -> Option<(&str, u32, Option<u32>)> {
    let (head, last) = token.rsplit_once(':')?;
    let last_num = last.parse::<u32>().ok().filter(|&n| n >= 1)?;
    if head.is_empty() {
        return None;
    }
    if let Some((path_part, prev)) = head.rsplit_once(':')
        && !path_part.is_empty()
        && let Ok(line_num) = prev.parse::<u32>()
        && line_num >= 1
    {
        return Some((path_part, line_num, Some(last_num)));
    }
    Some((head, last_num, None))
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
