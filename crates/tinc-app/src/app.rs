//! Tinc 单窗口应用状态与完整终端交互逻辑（渲染已拆分至 `crate::view`）。

/// `herdr-core`（`hc`）终端后端集成。
pub mod hc;
/// 轻量级渲染性能采样（由 `TINC_PERF` 环境变量启用）。
mod perf;
mod confirm;
pub(crate) use confirm::{ConfirmAction, ConfirmDialog, ConfirmHit};
mod find;
mod geometry;
mod render_loop;
mod tabs;
mod hc_ops;
mod helper;
use helper::{integration_dir, local_env, os_bytes, pty_theme};
mod keyboard;
mod links;
pub(crate) use links::open_paths_with_system;
mod ssh_config;
use ssh_config::{SshUrlSpec, local_ssh_hosts, parse_ssh_url_spec};
pub(crate) mod agent_panel;
mod ipc_ops;
use ipc_ops::effective_status;
/// 嵌套二叉分屏布局树与单窗格最大化。
pub(crate) mod layout;
use layout::{PaneDir, SplitAxis, SplitDivider, TabLayout};
mod menu_ops;
mod mouse;
pub(crate) mod output;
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

use winc_pty::client::{Client, Poll};
use winc_pty::input::{self, Button as TermButton, Key as TermKey, Mods, MouseAction};
use winc_pty::protocol::{
    Event, FromHelper, MAGIC, Modes, ProgramStatus, Size, StatusKind, StatusState,
    Theme as PtyTheme, ToHelper, VERSION,
};
use winit::dpi::{LogicalPosition, LogicalSize};
use winit::event::{ElementState, KeyEvent, MouseButton, MouseScrollDelta, TouchPhase};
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
    /// 第 `usize` 个已固定标签的取消固定按钮。
    Unpin(usize),
    /// 新建标签按钮 `+`。
    New,
    /// 顶栏右侧「连接至…」SSH 目标下拉按钮。
    ConnectMenu,
    /// 顶栏右侧 Agent 状态总览面板按钮。
    AgentPanel,
    /// 窗格右上角的锁定状态指示点（点击解锁指定窗格）。
    LockPane(u16),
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
    /// 拖动左侧 Agent 总览边栏右边缘调整宽度（参考 Winc `Drag::Panel`）。
    AgentSidebar {
        /// 按下鼠标时的水平坐标。
        start_x: f32,
        /// 开始拖动时的边栏宽度。
        start_width: f32,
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
    /// 按当前字号与渲染缩放比例计算字体度量；终端字符格宽对齐到整数物理像素（[`Metrics::on_pixel_grid`]）。
    pub(crate) fn of(fonts: &FontSystem, sizes: &ViewFonts, scale: f32) -> Self {
        let terminal = fonts
            .metrics(Font::new(TERMINAL_FONT, sizes.terminal))
            .on_pixel_grid(scale);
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
    /// 左键按在顶栏/浮层一次性动作按钮上时记录的目标（松开仍在同一按钮才触发）。
    deferred_header_hit: Option<HeaderHit>,
    /// 左键按在确认弹窗按钮上时记录的目标（松开仍在同一按钮才触发）。
    deferred_confirm_hit: Option<ConfirmHit>,
    /// `⌘/Ctrl+滚轮` 缩放字号的累积量。
    wheel_zoom_acc: f32,
    /// 当前触控板手势是否从开始即处于字号缩放模式。
    wheel_zooming: bool,
    /// 双指捏合缩放字号的累积相对缩放量。
    pinch_acc: f32,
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
    /// 启动待恢复的单窗口会话（握手完成后应用）。
    restore_state: Option<state::SavedWindow>,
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
    /// 通知外壳汇总所有窗口状态并写回 `state.json`。
    save_state_cb: Arc<dyn Fn() + Send + Sync>,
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
        save_state_cb: Arc<dyn Fn() + Send + Sync>,
        #[cfg(target_os = "macos")] notify_shell_command: Arc<
            dyn Fn(crate::shell_command::Done) + Send + Sync,
        >,
        restore_state: Option<state::SavedWindow>,
    ) -> Self {
        let fonts = ViewFonts::of(&config);
        let metrics = TextMetrics::of(&font_system, &fonts, 1.0);
        #[cfg(target_os = "macos")]
        let system_dark = crate::macos::system_is_dark();
        #[cfg(not(target_os = "macos"))]
        let system_dark = true;
        let dark = match config.theme.unwrap_or(ThemeChoice::Auto) {
            ThemeChoice::Dark => true,
            ThemeChoice::Light => false,
            ThemeChoice::Auto => system_dark,
        };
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
            system_dark,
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
            deferred_header_hit: None,
            deferred_confirm_hit: None,
            wheel_zoom_acc: 0.0,
            wheel_zooming: false,
            pinch_acc: 0.0,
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
            save_state_cb,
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
                self.measure_fonts();
            }
            Err(err) => {
                self.error = Some(if crate::i18n::is_en() {
                    format!("Failed to initialize renderer: {err}")
                } else {
                    format!("渲染器初始化失败：{err}")
                });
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
        let stale = match self.focus {
            Focus::Terminal => false,
            Focus::Rename => self.rename.is_none(),
            Focus::Find => self.find.is_none(),
            Focus::SettingsSearch => !self.settings.open,
            Focus::AgentPanel => !self.agent_panel.open,
        };
        if stale {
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
        self.refresh_palette_with(false);
    }

    fn refresh_palette(&mut self) {
        self.refresh_palette_with(true);
    }

    fn refresh_palette_with(&mut self, query_system: bool) {
        let choice = self.config.theme.unwrap_or(ThemeChoice::Auto);
        #[cfg(target_os = "macos")]
        if query_system && choice == ThemeChoice::Auto {
            self.system_dark = crate::macos::system_is_dark();
        }
        let _ = query_system;
        let dark = match choice {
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
        // 即使色板碰巧未变（如系统本身为深色时从固定「深色」切回「跟随系统」），也要同步释放或锁定窗口外观。
        self.apply_window_appearance();
        self.place_traffic_lights();
    }

    /// 按当前配置重新加载字体系统（有渲染器时就地更新，共用字体的窗口同步生效）。
    fn apply_fonts(&mut self) -> Result<(), String> {
        let fonts = build_font_set(&self.config);
        let err_msg = |err| {
            if crate::i18n::is_en() {
                format!("Failed to load fonts: {err}")
            } else {
                format!("加载字体失败：{err}")
            }
        };
        match &mut self.renderer {
            Some(renderer) => renderer.set_fonts(&fonts).map_err(err_msg)?,
            None => {
                self.font_system = FontSystem::new(&fonts).map_err(err_msg)?;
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
        let turned_off_restore_output = self.config.terminal_restore_output != Some(false)
            && config.terminal_restore_output == Some(false);
        crate::i18n::apply_choice(config.language);
        self.config = config;
        if turned_off_restore_output {
            self.stop_terminal_outputs();
        }
        if fonts_changed {
            let _ = self.apply_fonts();
        }
        self.fonts = ViewFonts::of(&self.config);
        if let Some(renderer) = &mut self.renderer {
            let zoom = f32::from(self.config.ui_zoom.unwrap_or(100)) / 100.0;
            renderer.set_zoom(zoom);
            self.window_size = renderer.logical_size();
        }
        self.measure_fonts();
        self.place_traffic_lights();
        self.refresh_palette();
        self.sync_terminal_sizes();
        self.request_redraw();
    }

    /// 应用当前窗口的透明度、外观模式与 macOS 毛玻璃效果。
    pub(crate) fn apply_window_appearance(&self) {
        #[cfg(target_os = "macos")]
        if let Some(window) = &self.window {
            let follow_system = self.config.theme.unwrap_or(ThemeChoice::Auto) == ThemeChoice::Auto;
            crate::macos::apply_window_appearance(
                window,
                self.prefs.window_opacity,
                self.prefs.window_vibrancy,
                follow_system,
                self.palette.dark,
            );
        }
    }

    /// 采用同步过来的 Tinc 独立偏好并刷新窗口外观。
    pub(crate) fn adopt_prefs(&mut self, prefs: settings::TincPrefs) {
        self.prefs = prefs;
        self.apply_window_appearance();
        self.place_traffic_lights();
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

    /// 按当前字号与渲染缩放比例重新测量字体度量；字号、字体或缩放比例变化后调用。
    fn measure_fonts(&mut self) {
        let scale = self.renderer.as_ref().map_or(1.0, |renderer| renderer.scale());
        self.metrics = TextMetrics::of(&self.font_system, &self.fonts, scale);
    }

    /// 窗口尺寸变化处理。
    pub fn on_resized(&mut self) {
        if self.is_minimized() {
            self.set_display_link_running(false);
        }
        self.window_frame_changed();
        self.place_traffic_lights();
        let rescaled = self.renderer.as_mut().is_some_and(|renderer| {
            let before = renderer.scale();
            renderer.resize();
            self.window_size = renderer.logical_size();
            renderer.scale() != before
        });
        if rescaled {
            self.measure_fonts();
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

    /// 按 1pt 步进放大或缩小终端字号（范围 `8..=32`），改动立即生效并写回配置。
    pub(super) fn step_terminal_font_size(&mut self, up: bool) {
        let current = self.config.terminal_size.unwrap_or(crate::theme::CODE_FONT);
        let next = if up {
            (current + 1.0).min(32.0)
        } else {
            (current - 1.0).max(8.0)
        };
        if (next - current).abs() < 0.01 {
            return;
        }
        self.config.terminal_size = Some(next);
        self.save_config();
    }

    /// 处理窗口焦点变化。
    pub fn on_focus(&mut self, focused: bool) {
        self.focused = focused;
        if !focused {
            self.option_side = (false, false);
            self.deferred_header_hit = None;
            self.deferred_confirm_hit = None;
            self.wheel_zoom_acc = 0.0;
            self.wheel_zooming = false;
            self.pinch_acc = 0.0;
        }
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

fn configured_fonts(configured: &Option<String>) -> Vec<FontSpec> {
    resolve_font_list(configured.as_deref())
        .into_iter()
        .map(|req| match req {
            winc_config::FontRequest::Name(name) => FontSpec::Name(name),
            winc_config::FontRequest::Path(path) => FontSpec::Path(path),
        })
        .collect()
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

