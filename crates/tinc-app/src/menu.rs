//! 菜单命令定义（跨平台，供顶部菜单栏与右键菜单共用）。

/// Tinc 菜单栏与右键菜单可触发的命令。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum MenuCommand {
    /// 打开设置浮层（`⌘,`）。
    Settings,
    /// 打开设置的「快捷键」页。
    Shortcuts,
    /// 打开设置的「关于」页。
    About,
    /// 新建终端标签（`⌘T`）。
    NewTab,
    /// 新建独立终端窗口（`⌘N`）。
    NewWindow,
    /// 向右拆分当前终端（`⌘D`）。
    SplitRight,
    /// 向下拆分当前终端（`⇧⌘D`）。
    SplitDown,
    /// 临时放大或还原当前分屏窗格（`⇧⌘↩`）。
    ToggleZoomPane,
    /// 开关当前标签的广播输入（`⌥⌘I`）。
    ToggleBroadcastInput,
    /// 显示或隐藏全局下拉终端。
    ToggleQuickTerminal,
    /// 打开或关闭 Agent 状态总览与快速回复面板（`⇧⌘A`）。
    ToggleAgentPanel,
    /// 切换当前窗格的外部写入锁定保护（`⇧⌘L`）。
    ToggleLockPane,
    /// 将当前选区或最近失败命令发送给 Agent 窗格（`⇧⌘E`）。
    SendToAgent,
    /// 关闭当前窗格或标签（`⌘W`）。
    ClosePane,
    /// 关闭当前窗口（`⇧⌘W`）。
    CloseWindow,
    /// 复制（`⌘C`）。
    Copy,
    /// 粘贴（`⌘V`）。
    Paste,
    /// 全选（`⌘A`）。
    SelectAll,
    /// 打开查找条（`⌘F`）。
    Find,
    /// 清屏与回滚（`⌘K`）。
    Clear,
    /// 放大窗口缩放（`⌘+`）。
    ZoomIn,
    /// 缩小窗口缩放（`⌘-`）。
    ZoomOut,
    /// 恢复窗口实际大小（`⌘0`）。
    ZoomReset,
    /// 切换到上一个标签（`⇧⌘[`）。
    PrevTab,
    /// 切换到下一个标签（`⇧⌘]`）。
    NextTab,
    /// 切换到上一个拆分窗格（`⌘[`）。
    PrevPane,
    /// 切换到下一个拆分窗格（`⌘]`）。
    NextPane,
    /// 切换到左侧拆分窗格（`⌥⌘←`）。
    FocusPaneLeft,
    /// 切换到右侧拆分窗格（`⌥⌘→`）。
    FocusPaneRight,
    /// 切换到上方拆分窗格（`⌥⌘↑`）。
    FocusPaneUp,
    /// 切换到下方拆分窗格（`⌥⌘↓`）。
    FocusPaneDown,
    /// 跳转到上一个命令块（`⌘↑`）。
    PrevBlock,
    /// 跳转到下一个命令块（`⌘↓`）。
    NextBlock,
    /// 折叠当前或最近命令块的输出（`⌥⌘[`）。
    FoldOutput,
    /// 展开当前或最近命令块的输出（`⌥⌘]`）。
    UnfoldOutput,
    /// 跳转到下一个需要关注的终端窗格（`⇧⌘.`）。
    NextAttention,
    /// 重命名指定下标的标签。
    RenameTab(usize),
    /// 固定或取消固定指定下标的标签。
    TogglePinTab(usize),
    /// 关闭指定下标的标签。
    CloseTab(usize),
    /// 关闭除指定下标及已固定标签外的所有其他标签。
    CloseOtherTabs(usize),
    /// 使用指定下标的本地 Shell 新建标签。
    NewTabWithShell(usize),
    /// 复制指定命令块 ID 的命令文本。
    CopyCommand(u32),
    /// 复制指定命令块 ID 的输出文本。
    CopyOutput(u32),
    /// 重新运行指定命令块 ID 的命令。
    RerunCommand(u32),
    /// 将指定命令块 ID 的命令与输出发给 Agent 窗格。
    SendBlockToAgent(u32),
    /// 将界面字体恢复为系统默认。
    UiFontDefault,
    /// 将界面主字体设为 [`cpui_render::installed_fonts`] 中的指定下标。
    UiFont(usize),
    /// 切换界面后备字体（[`cpui_render::installed_fonts`] 中的指定下标）。
    UiFallbackFont(usize),
    /// 将终端字体恢复为系统默认。
    TermFontDefault,
    /// 将终端主字体设为 [`cpui_render::installed_fonts`] 中的指定下标。
    TermFont(usize),
    /// 切换终端后备字体（[`cpui_render::installed_fonts`] 中的指定下标）。
    TermFallbackFont(usize),
    /// 将默认 Shell 恢复为系统默认。
    DefaultShellSystem,
    /// 将默认 Shell 设为已检测列表中的指定下标。
    DefaultShell(usize),
    /// 将终端启动目录恢复为主目录。
    StartFolderDefault,
    /// 弹出系统目录选择器以设置终端启动目录。
    StartFolderChoose,
    /// 弹出可附加的运行中 `herdr-core` 终端列表菜单。
    AttachHcMenu,
    /// 附加到最近一次列表缓存中指定下标的 `herdr-core` 终端。
    AttachHcTerminal(usize),
    /// 复制指定下标标签当前窗格的 `herdr-core` 终端地址。
    CopyHcAddress(usize),
    /// 弹出已配置的远程 `herdr-core` 机器列表菜单。
    RemoteHcMachinesMenu,
    /// 在最近一次远程机器列表缓存中指定下标的机器上新建终端。
    NewHcTabOnMachine(usize),
    /// 连接到本机 SSH 配置缓存中指定下标的主机。
    ConnectSshHost(usize),
}

const RENAME_BASE: isize = 10_000;
const CLOSE_BASE: isize = 20_000;
const SHELL_BASE: isize = 30_000;
const DEFAULT_SHELL_BASE: isize = 40_000;
const COPY_CMD_BASE: isize = 100_000;
const COPY_OUT_BASE: isize = 200_000;
const RERUN_CMD_BASE: isize = 300_000;
const UI_FONT_BASE: isize = 400_000;
const UI_FALLBACK_FONT_BASE: isize = 500_000;
const TERM_FONT_BASE: isize = 600_000;
const TERM_FALLBACK_FONT_BASE: isize = 700_000;
const ATTACH_HC_BASE: isize = 800_000;
const COPY_HC_ADDR_BASE: isize = 900_000;
const REMOTE_HC_MACHINE_BASE: isize = 1_000_000;
const CONNECT_SSH_BASE: isize = 1_100_000;
const SEND_BLOCK_AGENT_BASE: isize = 1_200_000;
const PIN_TAB_BASE: isize = 1_300_000;
const CLOSE_OTHER_TABS_BASE: isize = 1_400_000;

impl MenuCommand {
    /// 编码为 `NSMenuItem.tag` 使用的整数编号。
    pub fn to_tag(self) -> isize {
        match self {
            Self::Settings => 1,
            Self::Shortcuts => 2,
            Self::About => 3,
            Self::NewTab => 4,
            Self::NewWindow => 5,
            Self::SplitRight => 6,
            Self::SplitDown => 33,
            Self::ToggleZoomPane => 34,
            Self::ToggleBroadcastInput => 39,
            Self::ToggleQuickTerminal => 40,
            Self::ToggleAgentPanel => 41,
            Self::ToggleLockPane => 42,
            Self::SendToAgent => 43,
            Self::ClosePane => 7,
            Self::CloseWindow => 8,
            Self::Copy => 9,
            Self::Paste => 10,
            Self::SelectAll => 11,
            Self::Find => 12,
            Self::Clear => 13,
            Self::ZoomIn => 14,
            Self::ZoomOut => 15,
            Self::ZoomReset => 16,
            Self::PrevTab => 17,
            Self::NextTab => 18,
            Self::PrevPane => 19,
            Self::NextPane => 20,
            Self::FocusPaneLeft => 35,
            Self::FocusPaneRight => 36,
            Self::FocusPaneUp => 37,
            Self::FocusPaneDown => 38,
            Self::PrevBlock => 21,
            Self::NextBlock => 22,
            Self::FoldOutput => 23,
            Self::UnfoldOutput => 24,
            Self::NextAttention => 25,
            Self::UiFontDefault => 26,
            Self::TermFontDefault => 27,
            Self::DefaultShellSystem => 28,
            Self::StartFolderDefault => 29,
            Self::StartFolderChoose => 30,
            Self::AttachHcMenu => 31,
            Self::RemoteHcMachinesMenu => 32,
            Self::RenameTab(i) => RENAME_BASE + i as isize,
            Self::CloseTab(i) => CLOSE_BASE + i as isize,
            Self::NewTabWithShell(i) => SHELL_BASE + i as isize,
            Self::DefaultShell(i) => DEFAULT_SHELL_BASE + i as isize,
            Self::CopyCommand(id) => COPY_CMD_BASE + id as isize,
            Self::CopyOutput(id) => COPY_OUT_BASE + id as isize,
            Self::RerunCommand(id) => RERUN_CMD_BASE + id as isize,
            Self::UiFont(i) => UI_FONT_BASE + i as isize,
            Self::UiFallbackFont(i) => UI_FALLBACK_FONT_BASE + i as isize,
            Self::TermFont(i) => TERM_FONT_BASE + i as isize,
            Self::TermFallbackFont(i) => TERM_FALLBACK_FONT_BASE + i as isize,
            Self::AttachHcTerminal(i) => ATTACH_HC_BASE + i as isize,
            Self::CopyHcAddress(i) => COPY_HC_ADDR_BASE + i as isize,
            Self::NewHcTabOnMachine(i) => REMOTE_HC_MACHINE_BASE + i as isize,
            Self::ConnectSshHost(i) => CONNECT_SSH_BASE + i as isize,
            Self::SendBlockToAgent(id) => SEND_BLOCK_AGENT_BASE + id as isize,
            Self::TogglePinTab(i) => PIN_TAB_BASE + i as isize,
            Self::CloseOtherTabs(i) => CLOSE_OTHER_TABS_BASE + i as isize,
        }
    }

    /// 从 `NSMenuItem.tag` 解码命令。
    pub fn from_tag(tag: isize) -> Option<Self> {
        if tag >= CLOSE_OTHER_TABS_BASE {
            return Some(Self::CloseOtherTabs((tag - CLOSE_OTHER_TABS_BASE) as usize));
        }
        if tag >= PIN_TAB_BASE {
            return Some(Self::TogglePinTab((tag - PIN_TAB_BASE) as usize));
        }
        if tag >= SEND_BLOCK_AGENT_BASE {
            return Some(Self::SendBlockToAgent((tag - SEND_BLOCK_AGENT_BASE) as u32));
        }
        if tag >= CONNECT_SSH_BASE {
            return Some(Self::ConnectSshHost((tag - CONNECT_SSH_BASE) as usize));
        }
        if tag >= REMOTE_HC_MACHINE_BASE {
            return Some(Self::NewHcTabOnMachine(
                (tag - REMOTE_HC_MACHINE_BASE) as usize,
            ));
        }
        if tag >= COPY_HC_ADDR_BASE {
            return Some(Self::CopyHcAddress((tag - COPY_HC_ADDR_BASE) as usize));
        }
        if tag >= ATTACH_HC_BASE {
            return Some(Self::AttachHcTerminal((tag - ATTACH_HC_BASE) as usize));
        }
        if tag >= TERM_FALLBACK_FONT_BASE {
            return Some(Self::TermFallbackFont(
                (tag - TERM_FALLBACK_FONT_BASE) as usize,
            ));
        }
        if tag >= TERM_FONT_BASE {
            return Some(Self::TermFont((tag - TERM_FONT_BASE) as usize));
        }
        if tag >= UI_FALLBACK_FONT_BASE {
            return Some(Self::UiFallbackFont((tag - UI_FALLBACK_FONT_BASE) as usize));
        }
        if tag >= UI_FONT_BASE {
            return Some(Self::UiFont((tag - UI_FONT_BASE) as usize));
        }
        if tag >= RERUN_CMD_BASE {
            return Some(Self::RerunCommand((tag - RERUN_CMD_BASE) as u32));
        }
        if tag >= COPY_OUT_BASE {
            return Some(Self::CopyOutput((tag - COPY_OUT_BASE) as u32));
        }
        if tag >= COPY_CMD_BASE {
            return Some(Self::CopyCommand((tag - COPY_CMD_BASE) as u32));
        }
        if tag >= DEFAULT_SHELL_BASE {
            return Some(Self::DefaultShell((tag - DEFAULT_SHELL_BASE) as usize));
        }
        if tag >= SHELL_BASE {
            return Some(Self::NewTabWithShell((tag - SHELL_BASE) as usize));
        }
        if tag >= CLOSE_BASE {
            return Some(Self::CloseTab((tag - CLOSE_BASE) as usize));
        }
        if tag >= RENAME_BASE {
            return Some(Self::RenameTab((tag - RENAME_BASE) as usize));
        }
        Some(match tag {
            1 => Self::Settings,
            2 => Self::Shortcuts,
            3 => Self::About,
            4 => Self::NewTab,
            5 => Self::NewWindow,
            6 => Self::SplitRight,
            7 => Self::ClosePane,
            8 => Self::CloseWindow,
            9 => Self::Copy,
            10 => Self::Paste,
            11 => Self::SelectAll,
            12 => Self::Find,
            13 => Self::Clear,
            14 => Self::ZoomIn,
            15 => Self::ZoomOut,
            16 => Self::ZoomReset,
            17 => Self::PrevTab,
            18 => Self::NextTab,
            19 => Self::PrevPane,
            20 => Self::NextPane,
            21 => Self::PrevBlock,
            22 => Self::NextBlock,
            23 => Self::FoldOutput,
            24 => Self::UnfoldOutput,
            25 => Self::NextAttention,
            26 => Self::UiFontDefault,
            27 => Self::TermFontDefault,
            28 => Self::DefaultShellSystem,
            29 => Self::StartFolderDefault,
            30 => Self::StartFolderChoose,
            31 => Self::AttachHcMenu,
            32 => Self::RemoteHcMachinesMenu,
            33 => Self::SplitDown,
            34 => Self::ToggleZoomPane,
            35 => Self::FocusPaneLeft,
            36 => Self::FocusPaneRight,
            37 => Self::FocusPaneUp,
            38 => Self::FocusPaneDown,
            39 => Self::ToggleBroadcastInput,
            40 => Self::ToggleQuickTerminal,
            41 => Self::ToggleAgentPanel,
            42 => Self::ToggleLockPane,
            43 => Self::SendToAgent,
            _ => return None,
        })
    }
}

/// 右键弹出菜单中的一项（`None` 表示分隔线）。
#[derive(Debug, Clone)]
pub struct ContextItem {
    /// 菜单标题。
    pub title: std::borrow::Cow<'static, str>,
    /// 可选的第二行小字说明（macOS 14.4+ 原生 `NSMenuItem.subtitle`）。
    pub subtitle: Option<std::borrow::Cow<'static, str>>,
    /// 点击后触发的命令。
    pub command: MenuCommand,
    /// 是否可点击。
    pub enabled: bool,
}

impl ContextItem {
    /// 创建一个不带副标题的右键菜单项。
    pub fn new(
        title: impl Into<std::borrow::Cow<'static, str>>,
        command: MenuCommand,
        enabled: bool,
    ) -> Self {
        Self {
            title: title.into(),
            subtitle: None,
            command,
            enabled,
        }
    }

    /// 为菜单项附加标准第二行小字说明。
    pub fn with_subtitle(mut self, subtitle: impl Into<std::borrow::Cow<'static, str>>) -> Self {
        self.subtitle = Some(subtitle.into());
        self
    }
}

/// 支持勾选状态与子菜单的原生弹出菜单条目。
#[derive(Debug, Clone)]
pub enum PopupEntry {
    /// 可点击菜单项。
    Item {
        /// 菜单标题。
        title: std::borrow::Cow<'static, str>,
        /// 点击后触发的命令。
        command: MenuCommand,
        /// 是否可点击。
        enabled: bool,
        /// 是否显示勾选标记。
        checked: bool,
    },
    /// 分隔线。
    Separator,
    /// 子菜单。
    Submenu {
        /// 子菜单标题。
        title: std::borrow::Cow<'static, str>,
        /// 子菜单条目。
        items: Vec<PopupEntry>,
    },
}
