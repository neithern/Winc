//! Tinc 设置浮层状态与动作（镜像 `winc-app/src/app/settings` 逻辑，只保留终端必要设置项）。
//!
//! 视图绘制位于 `crate::view::settings`；改动即时生效并增量写回 Tinc 独立的 `config.json`。

#[cfg(target_os = "macos")]
use std::borrow::Cow;
use std::time::Instant;

use cpui_render::Rect;
use winc_config::{Config, CursorStyle, OptionAsMeta, TerminalRightClick, ThemeChoice};
use winc_i18n::{LocaleChoice, t};

use crate::i18n::tr;

use crate::app::hc::{HcConfig, TerminalBackend};
use crate::app::terminal::ShellChoice;
#[cfg(target_os = "macos")]
use crate::app::terminal::command_words;
use crate::field::TextField;
#[cfg(target_os = "macos")]
use crate::menu::{MenuCommand, PopupEntry};
use crate::theme::{CODE_FONT, Themes, UI_FONT};


/// 界面缩放档位（百分比）。
pub(crate) const ZOOM_STEPS: [u16; 9] = [70, 80, 90, 100, 110, 125, 150, 175, 200];

/// Tinc 界面与终端的默认字重。
pub(crate) const DEFAULT_FONT_WEIGHT: u16 = 450;

/// 界面字重步进值（可调范围为 `Config::FONT_WEIGHT_RANGE`）。
pub(crate) const FONT_WEIGHT_STEP: u16 = 50;

/// 界面字体菜单中直接列出的常用界面字体（与 Winc `COMMON_UI_FONTS` 一致）。
#[cfg(target_os = "macos")]
const COMMON_UI_FONTS: &[&str] = &[
    "Cantarell",
    "DejaVu Sans",
    "Helvetica Neue",
    "Hiragino Sans GB",
    "Inter",
    "Microsoft YaHei",
    "Noto Sans",
    "Noto Sans SC",
    "PingFang SC",
    "Roboto",
    "SF Pro",
    "Segoe UI",
    "Source Han Sans SC",
    "Ubuntu",
];

/// 终端字体菜单中直接列出的常用等宽字体（与 Winc `COMMON_FONTS` 一致）。
#[cfg(target_os = "macos")]
const COMMON_MONO_FONTS: &[&str] = &[
    "Cascadia Code",
    "Cascadia Mono",
    "Consolas",
    "Courier New",
    "DejaVu Sans Mono",
    "Fira Code",
    "Hack",
    "IBM Plex Mono",
    "Iosevka",
    "JetBrains Mono",
    "Liberation Mono",
    "Menlo",
    "Monaco",
    "Roboto Mono",
    "SF Mono",
    "Source Code Pro",
    "Ubuntu Mono",
];

/// 设置页分类（只保留终端应用必要的五页）。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum Page {
    /// 外观与配色主题。
    Appearance,
    /// 终端字号、光标、显示与行为。
    Terminal,
    /// Shell 集成与 `herdr-core` 后端。
    Integration,
    /// 常用快捷键一览。
    Shortcuts,
    /// 版本与关于信息。
    About,
}

impl Page {
    /// 全部设置分类页（按左侧栏顺序）。
    pub(crate) const ALL: [Page; 5] = [
        Page::Appearance,
        Page::Terminal,
        Page::Integration,
        Page::Shortcuts,
        Page::About,
    ];

    /// 页面标题。
    pub(crate) fn title(self) -> &'static str {
        match self {
            Page::Appearance => tr("外观", "Appearance"),
            Page::Terminal => tr("终端", "Terminal"),
            Page::Integration => tr("集成", "Integration"),
            Page::Shortcuts => tr("快捷键", "Shortcuts"),
            Page::About => tr("关于", "About"),
        }
    }

    /// 返回当前设置页的声明式分组结构（对齐 Winc `b3fcb30` 分组粒度）。
    pub(crate) fn sections(self) -> Vec<SettingSection> {
        use SettingKey as K;
        let group = |title: &'static str, items: Vec<SettingKey>| SettingSection { title, items };
        match self {
            Page::Appearance => {
                let mut ui_items = vec![K::Language, K::ThemeMode, K::Zoom, K::WindowOpacity];
                if cfg!(target_os = "macos") {
                    ui_items.push(K::WindowVibrancy);
                }
                vec![
                    group(tr("界面", "Interface"), ui_items),
                    group(tr("界面字体", "UI Font"), vec![K::UiFont, K::UiSize, K::UiFontWeight]),
                    group(tr("终端字体", "Terminal Font"), vec![K::TermFont, K::TermSize, K::TermFontWeight]),
                    group(
                        t!("settings-group-cursor"),
                        vec![K::CursorStyle, K::CursorBlinking],
                    ),
                ]
            }
            Page::Terminal => {
                let mut behavior = vec![
                    K::RightClick,
                    K::CopyOnSelect,
                    K::ClickToMoveCursor,
                    K::WheelZoom,
                    K::RestoreOutput,
                    K::ConfirmClose,
                ];
                if cfg!(target_os = "macos") {
                    behavior.insert(0, K::OptionAsMeta);
                }
                let mut groups = vec![
                    group(
                        t!("settings-group-shell"),
                        vec![K::DefaultShell, K::StartFolder],
                    ),
                    group(tr("显示与缓冲", "Display & Buffer"), vec![K::Scrollback, K::Contrast, K::BoldBright]),
                    group(t!("settings-group-behavior"), behavior),
                ];
                if cfg!(target_os = "macos") {
                    groups.push(group(
                        tr("下拉终端", "Quick Terminal"),
                        vec![
                            K::QuickTerminalHotkey,
                            K::QuickTerminalHeight,
                            K::QuickTerminalHideOnBlur,
                        ],
                    ));
                }
                groups
            }
            Page::Integration => vec![
                group("Shell", vec![K::Prompt, K::ShellIntegration]),
                group(tr("后端", "Backend"), vec![K::TerminalBackend, K::HcShowInHerdr]),
            ],
            Page::Shortcuts | Page::About => Vec::new(),
        }
    }
}

/// 设置页内的一组设置项（标题 + 组内按顺序排列的设置项）。
#[derive(Debug, Clone)]
pub(crate) struct SettingSection {
    /// 分组标题。
    pub title: &'static str,
    /// 组内设置项列表。
    pub items: Vec<SettingKey>,
}

/// 单个设置项的声明式元数据（分组页面、搜索过滤、标题/说明与重置按钮的单一数据源）。
#[derive(Debug, Clone, Copy)]
pub(crate) struct SettingSpec {
    /// 所属设置页。
    pub page: Page,
    /// 显示名称。
    pub title: &'static str,
    /// 可选的下方一行说明文字。
    pub desc: Option<&'static str>,
    /// 搜索匹配关键词（中英文同义词）。
    pub keywords: &'static str,
}

/// 可恢复默认值的设置项标识。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum SettingKey {
    /// 界面语言。
    Language,
    /// 外观颜色模式。
    ThemeMode,
    /// 界面缩放。
    Zoom,
    /// 界面字体。
    UiFont,
    /// 界面字号。
    UiSize,
    /// 界面字重。
    UiFontWeight,
    /// 终端字体。
    TermFont,
    /// 终端字号。
    TermSize,
    /// 终端字重。
    TermFontWeight,
    /// 终端光标形状。
    CursorStyle,
    /// 终端光标闪烁。
    CursorBlinking,
    /// 回滚缓冲行数。
    Scrollback,
    /// 最低对比度保护。
    Contrast,
    /// 默认 Shell。
    DefaultShell,
    /// 终端启动目录。
    StartFolder,
    /// Option 键作为 Meta 键。
    OptionAsMeta,
    /// 终端右键单击行为。
    RightClick,
    /// 选中即复制。
    CopyOnSelect,
    /// 在命令行内直接单击移动光标。
    ClickToMoveCursor,
    /// 按住 ⌘/Ctrl 滚轮缩放终端字号。
    WheelZoom,
    /// 粗体显示为亮色。
    BoldBright,
    /// Shell 集成。
    ShellIntegration,
    /// 内置提示符样式。
    Prompt,
    /// 恢复终端上次输出。
    RestoreOutput,
    /// 关闭忙碌终端前确认。
    ConfirmClose,
    /// 终端后端（内置 PTY 或 herdr-core）。
    TerminalBackend,
    /// 是否将 herdr-core 终端同步显示在 Herdr App 中。
    HcShowInHerdr,
    /// 窗口背景不透明度（40%–100%）。
    WindowOpacity,
    /// macOS 毛玻璃背景（Vibrancy）。
    WindowVibrancy,
    /// 全局下拉终端热键。
    QuickTerminalHotkey,
    /// 下拉终端占屏幕高度比例（30%–80%）。
    QuickTerminalHeight,
    /// 下拉终端失焦时自动隐藏。
    QuickTerminalHideOnBlur,
    /// Agent 任务完成或需要关注时的通知方式。
    AgentNotify,
}

/// 全部可搜索与可配置的设置项列表（按展示顺序排列）。
pub(crate) const ALL_SETTINGS: [SettingKey; 33] = [
    SettingKey::Language,
    SettingKey::ThemeMode,
    SettingKey::Zoom,
    SettingKey::WindowOpacity,
    SettingKey::WindowVibrancy,
    SettingKey::UiFont,
    SettingKey::UiSize,
    SettingKey::UiFontWeight,
    SettingKey::DefaultShell,
    SettingKey::StartFolder,
    SettingKey::Prompt,
    SettingKey::ShellIntegration,
    SettingKey::TerminalBackend,
    SettingKey::HcShowInHerdr,
    SettingKey::TermFont,
    SettingKey::TermSize,
    SettingKey::TermFontWeight,
    SettingKey::CursorStyle,
    SettingKey::CursorBlinking,
    SettingKey::Scrollback,
    SettingKey::Contrast,
    SettingKey::BoldBright,
    SettingKey::OptionAsMeta,
    SettingKey::RightClick,
    SettingKey::CopyOnSelect,
    SettingKey::ClickToMoveCursor,
    SettingKey::WheelZoom,
    SettingKey::RestoreOutput,
    SettingKey::ConfirmClose,
    SettingKey::QuickTerminalHotkey,
    SettingKey::QuickTerminalHeight,
    SettingKey::QuickTerminalHideOnBlur,
    SettingKey::AgentNotify,
];

impl SettingKey {
    /// 返回设置项的声明式元数据（标题、说明与搜索关键词对齐 Winc `b3fcb30`）。
    pub(crate) fn spec(self) -> SettingSpec {
        let (page, title, desc, keywords) = match self {
            SettingKey::Language => (
                Page::Appearance,
                tr("语言", "Language"),
                None,
                "language locale i18n chinese english 语言 中文 英文 跟随系统",
            ),
            SettingKey::ThemeMode => (
                Page::Appearance,
                t!("settings-theme"),
                None,
                "appearance theme dark light auto 模式 颜色模式 外观 浅色 深色 跟随系统",
            ),
            SettingKey::Zoom => (
                Page::Appearance,
                t!("settings-ui-zoom"),
                Some(t!("settings-ui-zoom-desc")),
                "zoom scale 界面 缩放 比例",
            ),
            SettingKey::UiFont => (
                Page::Appearance,
                t!("settings-ui-font"),
                None,
                "ui font family appearance 界面 字体 后备",
            ),
            SettingKey::UiSize => (
                Page::Appearance,
                t!("settings-ui-size"),
                None,
                "ui font size appearance 界面 字体 大小 字号",
            ),
            SettingKey::UiFontWeight => (
                Page::Appearance,
                t!("settings-font-weight"),
                None,
                "ui font weight appearance 界面 字体 粗细 字重",
            ),
            SettingKey::TermFont => (
                Page::Appearance,
                t!("settings-terminal-font"),
                None,
                "terminal font family mono 终端 字体 等宽 后备",
            ),
            SettingKey::TermSize => (
                Page::Appearance,
                t!("settings-terminal-size"),
                None,
                "font size terminal 终端 字体 大小 字号",
            ),
            SettingKey::TermFontWeight => (
                Page::Appearance,
                t!("settings-terminal-font-weight"),
                None,
                "terminal font weight 终端 字体 粗细 字重",
            ),
            SettingKey::CursorStyle => (
                Page::Appearance,
                t!("settings-cursor-style"),
                Some(t!("settings-terminal-cursor-style-desc")),
                "cursor style block line underline 形状 方块 竖线 下划线",
            ),
            SettingKey::CursorBlinking => (
                Page::Appearance,
                t!("settings-terminal-cursor-blinking"),
                Some(t!("settings-terminal-cursor-blinking-desc")),
                "cursor blinking 闪烁",
            ),
            SettingKey::Scrollback => (
                Page::Terminal,
                tr("回滚行数", "Scrollback Lines"),
                Some(tr("终端保留的历史输出行数", "Number of history lines kept in scrollback")),
                "scrollback history 缓冲 历史 回滚",
            ),
            SettingKey::Contrast => (
                Page::Terminal,
                tr("最低对比度", "Minimum Contrast"),
                Some(tr("自动调整文字颜色以保证可读性", "Automatically adjust text colors for readability")),
                "contrast minimum 保护 对比度 可读性",
            ),
            SettingKey::BoldBright => (
                Page::Terminal,
                tr("粗体显示为亮色", "Bold as Bright"),
                Some(tr("粗体文字同时使用高亮色", "Render bold text using bright ANSI colors")),
                "bold bright ansi 粗体 亮色",
            ),
            SettingKey::DefaultShell => (
                Page::Terminal,
                t!("settings-terminal-shell"),
                Some(t!("settings-terminal-shell-desc")),
                "shell zsh bash fish 默认 shell 终端",
            ),
            SettingKey::StartFolder => (
                Page::Terminal,
                t!("settings-terminal-start-folder"),
                Some(t!("settings-terminal-start-folder-desc")),
                "start folder cwd directory 启动 目录 工作目录",
            ),
            SettingKey::OptionAsMeta => (
                Page::Terminal,
                t!("settings-terminal-option-as-meta"),
                Some(t!("settings-terminal-option-as-meta-desc")),
                "option alt meta key esc 键 左侧 右侧",
            ),
            SettingKey::RightClick => (
                Page::Terminal,
                t!("settings-terminal-right-click"),
                Some(t!("settings-terminal-right-click-desc")),
                "right click menu copy paste 右键 菜单 复制 粘贴",
            ),
            SettingKey::CopyOnSelect => (
                Page::Terminal,
                t!("settings-terminal-copy-on-select"),
                Some(t!("settings-terminal-copy-on-select-desc")),
                "copy select clipboard 选中即复制 复制 剪贴板",
            ),
            SettingKey::ShellIntegration => (
                Page::Integration,
                t!("settings-terminal-shell-integration"),
                Some(tr("按命令分块显示输出，追踪当前目录", "Group output by command block and track working directory")),
                "shell integration block 命令块 目录 集成",
            ),
            SettingKey::Prompt => (
                Page::Integration,
                tr("提示符", "Prompt"),
                Some(t!("settings-terminal-prompt-desc")),
                "prompt 内置 提示符 tinc",
            ),
            SettingKey::ClickToMoveCursor => (
                Page::Terminal,
                tr("单击移动光标", "Click to Move Cursor"),
                Some(tr("在命令行内直接单击移动光标，不影响拖动选字（关闭后仍可 ⌥+单击）", "Click in the command line to move cursor without affecting drag selection (⌥+Click still works when off)")),
                "click cursor move prompt mouse 单击 光标 鼠标 命令行",
            ),
            SettingKey::WheelZoom => (
                Page::Terminal,
                t!("settings-wheel-zoom"),
                Some(tr("按住 ⌘（非 macOS 为 Ctrl）滚动滚轮以缩放终端字号", "Hold ⌘ (Ctrl on non-macOS) and scroll to zoom terminal font size")),
                "wheel zoom scroll font size pinch 滚轮 缩放 字号 触控板",
            ),
            SettingKey::RestoreOutput => (
                Page::Terminal,
                t!("settings-terminal-restore-output"),
                Some(t!("settings-terminal-restore-output-desc")),
                "restore output history restart crash 恢复 输出 重启 崩溃 会话",
            ),
            SettingKey::ConfirmClose => (
                Page::Terminal,
                t!("settings-terminal-confirm-close"),
                Some(t!("settings-terminal-confirm-close-desc")),
                "confirm close 关闭 确认",
            ),
            SettingKey::TerminalBackend => (
                Page::Integration,
                tr("终端后端", "Terminal Backend"),
                Some(tr("使用 herdr-core 托管新终端，支持关窗保活与手机端接入", "Host new terminals via herdr-core for persistence and remote access")),
                "backend herdr core hc pty 后端 保活 远程 集成",
            ),
            SettingKey::HcShowInHerdr => (
                Page::Integration,
                tr("在 Herdr 中显示", "Show in Herdr"),
                Some(tr("为新建的 herdr-core 终端添加空间标签以同步到 Herdr", "Tag new herdr-core terminals so they appear in Herdr")),
                "herdr space app sync 同步 显示 集成",
            ),
            SettingKey::WindowOpacity => (
                Page::Appearance,
                tr("背景不透明度", "Background Opacity"),
                Some(tr("调节窗口整体不透明度，配合毛玻璃使用效果更佳", "Adjust window opacity; works best with vibrancy enabled")),
                "opacity transparent alpha 透明 不透明度 背景 窗口",
            ),
            SettingKey::WindowVibrancy => (
                Page::Appearance,
                tr("毛玻璃背景", "Background Vibrancy"),
                Some(tr("启用 macOS 系统毛玻璃模糊（不透明度为 100% 时自动按 85% 透出）", "Enable macOS vibrancy blur (uses 85% translucency when opacity is 100%)")),
                "vibrancy blur glass frosted 毛玻璃 模糊 透明 背景 macos",
            ),
            SettingKey::QuickTerminalHotkey => (
                Page::Terminal,
                tr("全局下拉终端热键", "Quick Terminal Hotkey"),
                Some(tr("在任意应用中按下全局热键从屏幕顶部快速呼出或隐藏下拉终端", "Press a global hotkey anywhere to toggle the drop-down terminal")),
                "quick terminal quake dropdown hotkey 下拉 终端 全局 热键 快捷键",
            ),
            SettingKey::QuickTerminalHeight => (
                Page::Terminal,
                tr("下拉终端高度", "Quick Terminal Height"),
                Some(tr("下拉终端展开时占当前屏幕可用高度的百分比", "Percentage of available screen height when expanded")),
                "quick terminal height size 下拉 终端 高度 比例",
            ),
            SettingKey::QuickTerminalHideOnBlur => (
                Page::Terminal,
                tr("失焦自动隐藏", "Hide on Blur"),
                Some(tr("切换到其他应用或窗口时自动收起下拉终端并保持会话运行", "Automatically hide Quick Terminal when switching apps while keeping sessions alive")),
                "quick terminal blur hide focus 下拉 终端 失焦 自动 隐藏",
            ),
            SettingKey::AgentNotify => (
                Page::Integration,
                tr("Agent 通知", "Agent Notifications"),
                Some(tr("Agent 任务完成、出错或等待确认时的提醒方式", "How to alert when an Agent finishes, errors, or needs input")),
                "agent notify notification sound alert 通知 提醒 提示音 系统通知 不通知",
            ),
        };
        SettingSpec {
            page,
            title,
            desc,
            keywords,
        }
    }
}

/// 设置浮层内可点击部件。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum Hit {
    /// 关闭浮层按钮或外部遮罩。
    Close,
    /// 左侧顶部搜索框。
    Search,
    /// 左侧分类栏切换页。
    Page(Page),
    /// 切换界面语言。
    Language(LocaleChoice),
    /// 切换外观模式（跟随系统 / 浅色 / 深色）。
    ThemeMode(ThemeChoice),
    /// 选择指定深浅色主题下标。
    NamedTheme(bool, usize),
    /// 界面缩放 `-` / `+`。
    Zoom(bool),
    /// 打开界面字体选择菜单。
    UiFontMenu,
    /// 界面字号 `-` / `+`。
    UiSize(bool),
    /// 界面字重 `-` / `+`。
    UiFontWeight(bool),
    /// 打开终端字体选择菜单。
    TermFontMenu,
    /// 终端字号 `-` / `+`。
    TermSize(bool),
    /// 终端字重 `-` / `+`。
    TermFontWeight(bool),
    /// 切换终端光标形状（循环或点击分段）。
    CursorStyle(CursorStyle),
    /// 终端光标闪烁开关。
    CursorBlinking,
    /// 回滚行数 `-` / `+`。
    Scrollback(bool),
    /// 最低对比度 `-` / `+`。
    Contrast(bool),
    /// 打开默认 Shell 选择菜单。
    DefaultShellMenu,
    /// 打开启动目录选择菜单。
    StartFolderMenu,
    /// 切换 Option 键作为 Meta 键的行为。
    OptionAsMeta(OptionAsMeta),
    /// 切换终端右键单击行为。
    RightClick(TerminalRightClick),
    /// 选中即复制开关。
    CopyOnSelect,
    /// 命令行单击移动光标开关。
    ClickToMoveCursor,
    /// 滚轮缩放终端字号开关。
    WheelZoom,
    /// 粗体显示为亮色开关。
    BoldBright,
    /// Shell 集成开关。
    ShellIntegration,
    /// 自定义提示符开关。
    Prompt,
    /// 恢复终端输出开关。
    RestoreOutput,
    /// 关闭忙碌终端确认开关。
    ConfirmClose,
    /// 切换终端后端（内置 PTY 或 herdr-core）。
    TerminalBackend(TerminalBackend),
    /// 切换是否在 Herdr App 中显示。
    HcShowInHerdr,
    /// 调节窗口背景不透明度 `-` / `+`。
    WindowOpacity(bool),
    /// 切换 macOS 毛玻璃背景。
    WindowVibrancy,
    /// 选择全局下拉终端热键。
    QuickTerminalHotkey(QuickTerminalHotkey),
    /// 调节下拉终端高度 `-` / `+`。
    QuickTerminalHeight(bool),
    /// 切换下拉终端失焦自动隐藏。
    QuickTerminalHideOnBlur,
    /// 选择 Agent 任务完成时的通知方式。
    AgentNotify(AgentNotifyMode),
    /// 将某项设置恢复默认。
    Reset(SettingKey),
    /// 切换是否将 Tinc 设为 macOS 默认终端。
    #[cfg(target_os = "macos")]
    ToggleDefaultTerminal,
    /// 安装、更新或卸载 `/usr/local/bin/tinc` 命令行入口。
    #[cfg(target_os = "macos")]
    ToggleShellCommand,
    /// 安装或更新 `herdr-core`（`hc`）命令行工具。
    InstallHerdrCore,
    /// 一键安装或更新指定 AI Agent 的 Skill 与 Hooks。
    InstallAgent(crate::agent_setup::AgentKind),
    /// 重新检测本机已安装的 AI Agent 及其集成状态。
    RefreshAgents,
    /// 复制内置 MCP Server JSON 配置到剪贴板。
    CopyMcpConfig,
    /// 「关于」页点击版本号复制到剪贴板。
    CopyVersion,
    /// 卡片主体（吞掉点击避免穿透关闭）。
    Card,
}

/// 设置浮层点击结果。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum HitEffect {
    /// 无配置变化。
    None,
    /// 配置已修改，需要保存并广播。
    ConfigChanged,
    /// `herdr-core` 独立配置已修改，需要写回 `hc.json`。
    HcConfigChanged,
    /// Tinc 独立偏好已修改，需要写回 `prefs.json`。
    PrefsChanged,
    /// 点击了左侧搜索框，需要将焦点切到 `Focus::SettingsSearch`。
    FocusSearch,
    /// 点击了「界面字体」选择框，需要弹出原生字体菜单。
    OpenUiFontMenu,
    /// 点击了「终端字体」选择框，需要弹出原生字体菜单。
    OpenTermFontMenu,
    /// 点击了「默认 Shell」选择框，需要弹出原生菜单。
    OpenDefaultShellMenu,
    /// 点击了「启动目录」选择框，需要弹出原生菜单。
    OpenStartFolderMenu,
    /// 点击了「设为默认终端 / 恢复系统终端」。
    #[cfg(target_os = "macos")]
    ToggleDefaultTerminal,
    /// 点击了「安装 / 更新 / 卸载 tinc 命令」。
    #[cfg(target_os = "macos")]
    ToggleShellCommand,
    /// 点击了「安装 / 更新 herdr-core」。
    InstallHerdrCore,
    /// 点击了「一键配置 / 更新配置」安装指定 AI Agent 集成。
    InstallAgent(crate::agent_setup::AgentKind),
    /// 点击了「复制配置」复制 MCP Server JSON 配置。
    CopyMcpConfig,
    /// 点击了版本号，需要复制版本信息到剪贴板。
    CopyVersion,
}

/// 设置浮层状态。
#[derive(Debug)]
pub(crate) struct SettingsUi {
    /// 是否打开。
    pub open: bool,
    /// 当前选中页面。
    pub page: Page,
    /// 左侧顶部的设置搜索输入框。
    pub search: TextField,
    /// 右侧内容滚动偏移（逻辑像素）。
    pub scroll: f32,
    /// 上次绘制计算出的最大滚动量。
    pub max_scroll: f32,
    /// 鼠标悬停的部件。
    pub hover: Option<Hit>,
    /// 本帧命中列表（由前到后匹配）。
    pub hits: Vec<(Rect, Hit)>,
    /// 版本号刚被复制的反馈提示。
    pub version_copied: bool,
    /// 「关于」页图标逐层出现动画的起始时刻。
    pub about_logo_at: Option<Instant>,
    /// Tinc 当前是否为 macOS 系统默认终端。
    #[cfg(target_os = "macos")]
    pub default_terminal: bool,
    /// `/usr/local/bin/tinc` 当前的安装状态。
    #[cfg(target_os = "macos")]
    pub shell_command_status: crate::shell_command::InstallStatus,
    /// 是否正在等待 macOS 管理员授权完成安装或卸载。
    #[cfg(target_os = "macos")]
    pub shell_command_busy: bool,
    /// 最近一次安装或卸载命令行入口的简短提示（文案，是否错误）。
    #[cfg(target_os = "macos")]
    pub shell_command_notice: Option<(String, bool)>,
    /// 当前探测到的 `herdr-core`（`hc`）可执行文件路径；未安装时为 `None`。
    pub hc_bin_path: Option<String>,
    /// 是否正在后台下载并安装 `herdr-core`。
    pub hc_installing: bool,
    /// 最近一次安装 `herdr-core` 的结果提示（文案，是否错误）。
    pub hc_install_notice: Option<(String, bool)>,
    /// 本机已检测到的 AI Coding Agent（Claude / Codex / Antigravity / OpenCode）及其本地集成状态。
    pub installed_agents: Vec<(crate::agent_setup::AgentKind, crate::agent_setup::AgentStatus)>,
    /// 最近一次点击安装某个 AI Agent 的简短反馈（目标 Agent，文案，是否错误）。
    pub agent_notice: Option<(crate::agent_setup::AgentKind, String, bool)>,
    /// MCP Server JSON 配置刚被复制的反馈提示。
    pub mcp_copied: bool,
}

impl Default for SettingsUi {
    fn default() -> Self {
        Self {
            open: false,
            page: Page::Appearance,
            search: TextField::default(),
            scroll: 0.0,
            max_scroll: 0.0,
            hover: None,
            hits: Vec::new(),
            version_copied: false,
            about_logo_at: None,
            #[cfg(target_os = "macos")]
            default_terminal: false,
            #[cfg(target_os = "macos")]
            shell_command_status: crate::shell_command::InstallStatus::NotInstalled,
            #[cfg(target_os = "macos")]
            shell_command_busy: false,
            #[cfg(target_os = "macos")]
            shell_command_notice: None,
            hc_bin_path: None,
            hc_installing: false,
            hc_install_notice: None,
            installed_agents: Vec::new(),
            agent_notice: None,
            mcp_copied: false,
        }
    }
}

impl SettingsUi {
    /// 打开设置浮层，并刷新系统集成与 `herdr-core` 安装状态。
    pub(crate) fn open(&mut self, hc: &HcConfig) {
        self.open = true;
        self.scroll = 0.0;
        self.hover = None;
        self.version_copied = false;
        self.mcp_copied = false;
        self.agent_notice = None;
        self.about_logo_at = (self.page == Page::About).then(Instant::now);
        // 后台预热已安装字体列表，避免首次打开「界面字体」菜单时卡顿。
        std::thread::spawn(cpui_render::installed_fonts);
        self.refresh_hc_status(hc, true);
        self.refresh_agent_statuses();
        #[cfg(target_os = "macos")]
        {
            self.default_terminal = crate::macos::is_default_terminal();
            self.shell_command_status = crate::shell_command::current_status();
            if !self.shell_command_busy {
                self.shell_command_notice = None;
            }
        }
    }

    /// 刷新本机已安装的 AI Agent 及其 Hooks/Skill 本地集成状态。
    pub(crate) fn refresh_agent_statuses(&mut self) {
        self.installed_agents = crate::agent_setup::detect_installed_agents();
    }

    /// 刷新 `herdr-core` 本地探测路径。
    pub(crate) fn refresh_hc_status(&mut self, hc: &HcConfig, clear_notice: bool) {
        self.hc_bin_path = crate::app::hc::resolve_hc_bin(hc);
        if clear_notice && !self.hc_installing {
            self.hc_install_notice = None;
        }
    }

    /// 关闭设置浮层。
    pub(crate) fn close(&mut self) {
        self.open = false;
        self.hover = None;
        self.hits.clear();
        self.search.set_text("");
        self.version_copied = false;
        self.about_logo_at = None;
    }

    /// 返回「关于」页图标循环变形动画已播放的毫秒数；未在关于页、正在搜索或未启动时返回 `None`。
    pub(crate) fn about_logo_build(&self) -> Option<f32> {
        if self.page != Page::About || self.searching() {
            return None;
        }
        let start = self.about_logo_at?;
        Some(start.elapsed().as_secs_f32() * 1000.0)
    }

    /// 当前是否处于搜索过滤状态。
    pub(crate) fn searching(&self) -> bool {
        !self.search.text().trim().is_empty()
    }

    /// 滚动内容区。
    pub(crate) fn scroll_by(&mut self, dy: f32) {
        self.scroll = (self.scroll - dy).clamp(0.0, self.max_scroll);
    }

    /// 命中测试。
    pub(crate) fn hit_at(&self, x: f32, y: f32) -> Option<Hit> {
        self.hits
            .iter()
            .find(|(r, _)| r.contains(x, y))
            .map(|&(_, h)| h)
    }

    /// 返回本帧中指定部件的绘制区域。
    pub(crate) fn rect_of(&self, target: Hit) -> Option<Rect> {
        self.hits
            .iter()
            .find(|(_, hit)| *hit == target)
            .map(|&(rect, _)| rect)
    }
}

/// 全局下拉终端热键选项。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum QuickTerminalHotkey {
    /// 关闭全局热键。
    Off,
    /// `⌃\``（Control + 反引号）。
    CtrlGrave,
    /// `⌥Space`（Option + 空格）。
    OptionSpace,
    /// `⌃Space`（Control + 空格）。
    CtrlSpace,
}

impl QuickTerminalHotkey {
    /// 序列化键值。
    pub(crate) fn as_str(self) -> &'static str {
        match self {
            Self::Off => "off",
            Self::CtrlGrave => "ctrl_grave",
            Self::OptionSpace => "option_space",
            Self::CtrlSpace => "ctrl_space",
        }
    }

    /// 从字符串反序列化。
    pub(crate) fn parse(s: &str) -> Self {
        match s {
            "off" => Self::Off,
            "option_space" => Self::OptionSpace,
            "ctrl_space" => Self::CtrlSpace,
            _ => Self::CtrlGrave,
        }
    }

    /// 平台默认热键。
    pub(crate) fn platform_default() -> Self {
        if cfg!(target_os = "macos") {
            Self::CtrlGrave
        } else {
            Self::Off
        }
    }
}

/// Agent 任务完成或需要关注时的通知方式。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum AgentNotifyMode {
    /// 不通知。
    Off,
    /// 弹出系统通知。
    System,
    /// 仅播放提示音（默认）。
    Sound,
}

impl AgentNotifyMode {
    /// 序列化键值。
    pub(crate) fn as_str(self) -> &'static str {
        match self {
            Self::Off => "off",
            Self::System => "system",
            Self::Sound => "sound",
        }
    }

    /// 从字符串反序列化。
    pub(crate) fn parse(s: &str) -> Self {
        match s {
            "off" => Self::Off,
            "system" => Self::System,
            _ => Self::Sound,
        }
    }
}

/// Tinc 独立交互与窗口偏好（持久化在 `prefs.json`，不侵入 `winc-config`）。
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct TincPrefs {
    /// 是否允许在普通 Shell 命令行内直接左键单击移动光标（默认开启）。
    pub click_to_move_cursor: bool,
    /// 窗口背景不透明度（百分比 `40..=100`，默认 `90`）。
    pub window_opacity: u8,
    /// 是否启用 macOS 毛玻璃背景（默认开启）。
    pub window_vibrancy: bool,
    /// 全局下拉终端热键（macOS 默认 `⌃\``）。
    pub quick_terminal_hotkey: QuickTerminalHotkey,
    /// 下拉终端占屏幕高度百分比（`30..=80`，默认 `45`）。
    pub quick_terminal_height: u8,
    /// 下拉终端失焦时自动隐藏（默认开启）。
    pub quick_terminal_hide_on_blur: bool,
    /// Agent 任务完成或需要关注时的通知方式（默认仅提示音）。
    pub agent_notify: AgentNotifyMode,
}

impl Default for TincPrefs {
    fn default() -> Self {
        Self {
            click_to_move_cursor: true,
            window_opacity: 90,
            window_vibrancy: true,
            quick_terminal_hotkey: QuickTerminalHotkey::platform_default(),
            quick_terminal_height: 45,
            quick_terminal_hide_on_blur: true,
            agent_notify: AgentNotifyMode::Sound,
        }
    }
}

impl TincPrefs {
    /// 从 `prefs.json` 加载偏好；文件不存在或格式损坏时返回默认值。
    pub(crate) fn load() -> Self {
        let Some(path) = crate::paths::prefs_path() else {
            return Self::default();
        };
        let Ok(text) = std::fs::read_to_string(&path) else {
            return Self::default();
        };
        let Some(json) = winc_config::Json::parse(&text) else {
            return Self::default();
        };
        let Some(obj) = json.as_object() else {
            return Self::default();
        };
        let click_to_move_cursor = obj
            .get("clickToMoveCursor")
            .and_then(winc_config::Json::as_bool)
            .unwrap_or(true);
        let window_opacity = obj
            .get("windowOpacity")
            .and_then(winc_config::Json::as_number)
            .map_or(90, |v| (v.round() as i64).clamp(40, 100) as u8);
        let window_vibrancy = obj
            .get("windowVibrancy")
            .and_then(winc_config::Json::as_bool)
            .unwrap_or(true);
        let quick_terminal_hotkey = obj
            .get("quickTerminalHotkey")
            .and_then(winc_config::Json::as_str)
            .map(QuickTerminalHotkey::parse)
            .unwrap_or_else(QuickTerminalHotkey::platform_default);
        let quick_terminal_height = obj
            .get("quickTerminalHeight")
            .and_then(winc_config::Json::as_number)
            .map_or(45, |v| (v.round() as i64).clamp(30, 80) as u8);
        let quick_terminal_hide_on_blur = obj
            .get("quickTerminalHideOnBlur")
            .and_then(winc_config::Json::as_bool)
            .unwrap_or(true);
        let agent_notify = obj
            .get("agentNotify")
            .and_then(winc_config::Json::as_str)
            .map(AgentNotifyMode::parse)
            .unwrap_or(AgentNotifyMode::Sound);
        Self {
            click_to_move_cursor,
            window_opacity,
            window_vibrancy,
            quick_terminal_hotkey,
            quick_terminal_height,
            quick_terminal_hide_on_blur,
            agent_notify,
        }
    }

    /// 将当前偏好写回 `prefs.json`。
    pub(crate) fn save(&self) {
        let Some(path) = crate::paths::prefs_path() else {
            return;
        };
        if let Some(parent) = path.parent() {
            let _ = std::fs::create_dir_all(parent);
        }
        let out = format!(
            "{{\n  \"clickToMoveCursor\": {},\n  \"windowOpacity\": {},\n  \"windowVibrancy\": {},\n  \"quickTerminalHotkey\": \"{}\",\n  \"quickTerminalHeight\": {},\n  \"quickTerminalHideOnBlur\": {},\n  \"agentNotify\": \"{}\"\n}}\n",
            self.click_to_move_cursor,
            self.window_opacity,
            self.window_vibrancy,
            self.quick_terminal_hotkey.as_str(),
            self.quick_terminal_height,
            self.quick_terminal_hide_on_blur,
            self.agent_notify.as_str(),
        );
        let _ = crate::paths::write_atomic(&path, &out, false);
    }
}

/// 判断某项设置是否偏离默认值（用于显示「恢复默认」链接）。
pub(crate) fn is_changed(
    config: &Config,
    hc: &HcConfig,
    prefs: &TincPrefs,
    key: SettingKey,
) -> bool {
    match key {
        SettingKey::Language => config.language.is_some_and(|v| v != LocaleChoice::Auto),
        SettingKey::ThemeMode => config.theme.is_some_and(|v| v != ThemeChoice::Auto),
        SettingKey::Zoom => config.ui_zoom.is_some_and(|v| v != 100),
        SettingKey::UiFont => config.ui_font.is_some(),
        SettingKey::UiSize => config
            .ui_size
            .is_some_and(|v| (v - UI_FONT).abs() > 0.01),
        SettingKey::UiFontWeight => config
            .ui_font_weight
            .is_some_and(|v| v != DEFAULT_FONT_WEIGHT),
        SettingKey::TermFont => config.terminal_font.is_some(),
        SettingKey::TermSize => config
            .terminal_size
            .is_some_and(|v| (v - CODE_FONT).abs() > 0.01),
        SettingKey::TermFontWeight => config
            .terminal_font_weight
            .is_some_and(|v| v != DEFAULT_FONT_WEIGHT),
        SettingKey::CursorStyle => config
            .terminal_cursor_style
            .is_some_and(|v| v != CursorStyle::Block),
        SettingKey::CursorBlinking => config.terminal_cursor_blinking == Some(false),
        SettingKey::Scrollback => config.terminal_scrollback.is_some_and(|v| v != 10_000),
        SettingKey::Contrast => config
            .terminal_minimum_contrast
            .is_some_and(|v| (v - 3.0).abs() > 0.01),
        SettingKey::DefaultShell => config
            .terminal_shell
            .as_deref()
            .is_some_and(|s| !s.trim().is_empty()),
        SettingKey::StartFolder => config
            .terminal_start_folder
            .as_deref()
            .is_some_and(|s| !s.trim().is_empty()),
        SettingKey::OptionAsMeta => config
            .option_as_meta
            .is_some_and(|v| v != OptionAsMeta::Left),
        SettingKey::RightClick => config
            .terminal_right_click
            .is_some_and(|v| v != TerminalRightClick::Menu),
        SettingKey::CopyOnSelect => config.terminal_copy_on_select == Some(true),
        SettingKey::ClickToMoveCursor => !prefs.click_to_move_cursor,
        SettingKey::WheelZoom => config.wheel_zoom == Some(false),
        SettingKey::BoldBright => config.terminal_bold_is_bright == Some(true),
        SettingKey::ShellIntegration => config.terminal_shell_integration == Some(false),
        SettingKey::Prompt => config.terminal_prompt == Some(false),
        SettingKey::RestoreOutput => config.terminal_restore_output == Some(false),
        SettingKey::ConfirmClose => config.terminal_confirm_close == Some(false),
        SettingKey::TerminalBackend => hc.backend != TerminalBackend::Local,
        SettingKey::HcShowInHerdr => !hc.show_in_herdr,
        SettingKey::WindowOpacity => prefs.window_opacity != 90,
        SettingKey::WindowVibrancy => !prefs.window_vibrancy,
        SettingKey::QuickTerminalHotkey => {
            prefs.quick_terminal_hotkey != QuickTerminalHotkey::platform_default()
        }
        SettingKey::QuickTerminalHeight => prefs.quick_terminal_height != 45,
        SettingKey::QuickTerminalHideOnBlur => !prefs.quick_terminal_hide_on_blur,
        SettingKey::AgentNotify => prefs.agent_notify != AgentNotifyMode::Sound,
    }
}

/// 按 [`FONT_WEIGHT_STEP`]（50）步进字重并限制在 [`Config::FONT_WEIGHT_RANGE`] 内。
fn step_weight(current: u16, up: bool) -> u16 {
    let min = *Config::FONT_WEIGHT_RANGE.start() as u16;
    let max = *Config::FONT_WEIGHT_RANGE.end() as u16;
    let rem = current % FONT_WEIGHT_STEP;
    let next = if up {
        current.saturating_add(FONT_WEIGHT_STEP - rem)
    } else if rem == 0 {
        current.saturating_sub(FONT_WEIGHT_STEP)
    } else {
        current - rem
    };
    next.clamp(min, max)
}

/// 应用设置点击动作，返回结果供 `TincApp` 同步配置或焦点。
pub(crate) fn apply_hit(
    ui: &mut SettingsUi,
    hit: Hit,
    config: &mut Config,
    hc: &mut HcConfig,
    prefs: &mut TincPrefs,
    themes: &Themes,
) -> HitEffect {
    match hit {
        Hit::Close => {
            ui.close();
            HitEffect::None
        }
        Hit::Search => HitEffect::FocusSearch,
        Hit::Page(page) => {
            let was_searching = ui.searching();
            ui.search.set_text("");
            if ui.page != page || was_searching {
                ui.page = page;
                ui.scroll = 0.0;
                ui.version_copied = false;
                ui.about_logo_at = (page == Page::About).then(Instant::now);
                if page == Page::Integration {
                    ui.refresh_hc_status(hc, true);
                    ui.refresh_agent_statuses();
                    ui.agent_notice = None;
                    ui.mcp_copied = false;
                    #[cfg(target_os = "macos")]
                    {
                        ui.default_terminal = crate::macos::is_default_terminal();
                        ui.shell_command_status = crate::shell_command::current_status();
                        if !ui.shell_command_busy {
                            ui.shell_command_notice = None;
                        }
                    }
                }
            }
            HitEffect::None
        }
        Hit::Language(choice) => {
            config.language = (choice != LocaleChoice::Auto).then_some(choice);
            HitEffect::ConfigChanged
        }
        Hit::ThemeMode(choice) => {
            config.theme = Some(choice);
            HitEffect::ConfigChanged
        }
        Hit::NamedTheme(dark, idx) => {
            if let Some(entry) = themes.list(dark).get(idx) {
                if dark {
                    config.dark_theme = Some(entry.id.to_string());
                } else {
                    config.light_theme = Some(entry.id.to_string());
                }
                HitEffect::ConfigChanged
            } else {
                HitEffect::None
            }
        }
        Hit::Zoom(inc) => {
            let cur = config.ui_zoom.unwrap_or(100);
            let idx = ZOOM_STEPS
                .iter()
                .position(|&z| z >= cur)
                .unwrap_or(ZOOM_STEPS.len() - 1);
            let next = if inc {
                (idx + 1).min(ZOOM_STEPS.len() - 1)
            } else {
                idx.saturating_sub(1)
            };
            let zoom = ZOOM_STEPS[next];
            config.ui_zoom = (zoom != 100).then_some(zoom);
            HitEffect::ConfigChanged
        }
        Hit::UiFontMenu => HitEffect::OpenUiFontMenu,
        Hit::UiSize(inc) => {
            let cur = config.ui_size.unwrap_or(UI_FONT);
            let range = Config::UI_SIZE_RANGE;
            let next = (if inc { cur + 1.0 } else { cur - 1.0 }).clamp(*range.start(), *range.end());
            config.ui_size = Some(next);
            HitEffect::ConfigChanged
        }
        Hit::UiFontWeight(inc) => {
            let cur = config.ui_font_weight.unwrap_or(DEFAULT_FONT_WEIGHT);
            let next = step_weight(cur, inc);
            config.ui_font_weight = (next != DEFAULT_FONT_WEIGHT).then_some(next);
            HitEffect::ConfigChanged
        }
        Hit::TermFontMenu => HitEffect::OpenTermFontMenu,
        Hit::TermSize(inc) => {
            let cur = config.terminal_size.unwrap_or(CODE_FONT);
            let next = if inc {
                (cur + 1.0).min(32.0)
            } else {
                (cur - 1.0).max(8.0)
            };
            config.terminal_size = Some(next);
            HitEffect::ConfigChanged
        }
        Hit::TermFontWeight(inc) => {
            let cur = config.terminal_font_weight.unwrap_or(DEFAULT_FONT_WEIGHT);
            let next = step_weight(cur, inc);
            config.terminal_font_weight = (next != DEFAULT_FONT_WEIGHT).then_some(next);
            HitEffect::ConfigChanged
        }
        Hit::CursorStyle(style) => {
            config.terminal_cursor_style = Some(style);
            HitEffect::ConfigChanged
        }
        Hit::CursorBlinking => {
            let on = config.terminal_cursor_blinking != Some(false);
            config.terminal_cursor_blinking = Some(!on);
            HitEffect::ConfigChanged
        }
        Hit::Scrollback(inc) => {
            let cur = config.terminal_scrollback.unwrap_or(10_000);
            let next = if inc {
                cur.saturating_add(5_000).min(100_000)
            } else {
                cur.saturating_sub(5_000).max(1_000)
            };
            config.terminal_scrollback = Some(next);
            HitEffect::ConfigChanged
        }
        Hit::Contrast(inc) => {
            let cur = config.terminal_minimum_contrast.unwrap_or(3.0);
            let next = if inc {
                (cur + 0.5).min(7.0)
            } else {
                (cur - 0.5).max(0.0)
            };
            config.terminal_minimum_contrast = Some((next * 10.0).round() / 10.0);
            HitEffect::ConfigChanged
        }
        Hit::DefaultShellMenu => HitEffect::OpenDefaultShellMenu,
        Hit::StartFolderMenu => HitEffect::OpenStartFolderMenu,
        Hit::OptionAsMeta(choice) => {
            config.option_as_meta = (choice != OptionAsMeta::Left).then_some(choice);
            HitEffect::ConfigChanged
        }
        Hit::RightClick(choice) => {
            config.terminal_right_click = (choice != TerminalRightClick::Menu).then_some(choice);
            HitEffect::ConfigChanged
        }
        Hit::CopyOnSelect => {
            config.terminal_copy_on_select = Some(config.terminal_copy_on_select != Some(true));
            HitEffect::ConfigChanged
        }
        Hit::ClickToMoveCursor => {
            prefs.click_to_move_cursor = !prefs.click_to_move_cursor;
            HitEffect::PrefsChanged
        }
        Hit::WheelZoom => {
            let on = config.wheel_zoom != Some(false);
            config.wheel_zoom = Some(!on);
            HitEffect::ConfigChanged
        }
        Hit::BoldBright => {
            config.terminal_bold_is_bright = Some(config.terminal_bold_is_bright != Some(true));
            HitEffect::ConfigChanged
        }
        Hit::ShellIntegration => {
            let on = config.terminal_shell_integration != Some(false);
            config.terminal_shell_integration = Some(!on);
            HitEffect::ConfigChanged
        }
        Hit::Prompt => {
            let on = config.terminal_prompt != Some(false);
            config.terminal_prompt = Some(!on);
            HitEffect::ConfigChanged
        }
        Hit::RestoreOutput => {
            let on = config.terminal_restore_output != Some(false);
            config.terminal_restore_output = Some(!on);
            HitEffect::ConfigChanged
        }
        Hit::ConfirmClose => {
            let on = config.terminal_confirm_close != Some(false);
            config.terminal_confirm_close = Some(!on);
            HitEffect::ConfigChanged
        }
        Hit::TerminalBackend(choice) => {
            hc.backend = choice;
            ui.refresh_hc_status(hc, true);
            HitEffect::HcConfigChanged
        }
        Hit::HcShowInHerdr => {
            hc.show_in_herdr = !hc.show_in_herdr;
            HitEffect::HcConfigChanged
        }
        Hit::WindowOpacity(inc) => {
            let cur = prefs.window_opacity;
            prefs.window_opacity = if inc {
                cur.saturating_add(5).min(100)
            } else {
                cur.saturating_sub(5).max(40)
            };
            HitEffect::PrefsChanged
        }
        Hit::WindowVibrancy => {
            prefs.window_vibrancy = !prefs.window_vibrancy;
            HitEffect::PrefsChanged
        }
        Hit::QuickTerminalHotkey(choice) => {
            prefs.quick_terminal_hotkey = choice;
            HitEffect::PrefsChanged
        }
        Hit::QuickTerminalHeight(inc) => {
            let cur = prefs.quick_terminal_height;
            prefs.quick_terminal_height = if inc {
                cur.saturating_add(5).min(80)
            } else {
                cur.saturating_sub(5).max(30)
            };
            HitEffect::PrefsChanged
        }
        Hit::QuickTerminalHideOnBlur => {
            prefs.quick_terminal_hide_on_blur = !prefs.quick_terminal_hide_on_blur;
            HitEffect::PrefsChanged
        }
        Hit::AgentNotify(mode) => {
            prefs.agent_notify = mode;
            HitEffect::PrefsChanged
        }
        Hit::Reset(key) => {
            match key {
                SettingKey::Language => config.language = None,
                SettingKey::ThemeMode => config.theme = None,
                SettingKey::Zoom => config.ui_zoom = None,
                SettingKey::UiFont => config.ui_font = None,
                SettingKey::UiSize => config.ui_size = None,
                SettingKey::UiFontWeight => config.ui_font_weight = None,
                SettingKey::TermFont => config.terminal_font = None,
                SettingKey::TermSize => config.terminal_size = None,
                SettingKey::TermFontWeight => config.terminal_font_weight = None,
                SettingKey::CursorStyle => config.terminal_cursor_style = None,
                SettingKey::CursorBlinking => config.terminal_cursor_blinking = None,
                SettingKey::Scrollback => config.terminal_scrollback = None,
                SettingKey::Contrast => config.terminal_minimum_contrast = None,
                SettingKey::DefaultShell => config.terminal_shell = None,
                SettingKey::StartFolder => config.terminal_start_folder = None,
                SettingKey::OptionAsMeta => config.option_as_meta = None,
                SettingKey::RightClick => config.terminal_right_click = None,
                SettingKey::CopyOnSelect => config.terminal_copy_on_select = None,
                SettingKey::ClickToMoveCursor => {
                    prefs.click_to_move_cursor = true;
                    return HitEffect::PrefsChanged;
                }
                SettingKey::WheelZoom => config.wheel_zoom = None,
                SettingKey::BoldBright => config.terminal_bold_is_bright = None,
                SettingKey::ShellIntegration => config.terminal_shell_integration = None,
                SettingKey::Prompt => config.terminal_prompt = None,
                SettingKey::RestoreOutput => config.terminal_restore_output = None,
                SettingKey::ConfirmClose => config.terminal_confirm_close = None,
                SettingKey::TerminalBackend => {
                    hc.backend = TerminalBackend::Local;
                    ui.refresh_hc_status(hc, true);
                    return HitEffect::HcConfigChanged;
                }
                SettingKey::HcShowInHerdr => {
                    hc.show_in_herdr = true;
                    return HitEffect::HcConfigChanged;
                }
                SettingKey::WindowOpacity => {
                    prefs.window_opacity = 90;
                    return HitEffect::PrefsChanged;
                }
                SettingKey::WindowVibrancy => {
                    prefs.window_vibrancy = true;
                    return HitEffect::PrefsChanged;
                }
                SettingKey::QuickTerminalHotkey => {
                    prefs.quick_terminal_hotkey = QuickTerminalHotkey::platform_default();
                    return HitEffect::PrefsChanged;
                }
                SettingKey::QuickTerminalHeight => {
                    prefs.quick_terminal_height = 45;
                    return HitEffect::PrefsChanged;
                }
                SettingKey::QuickTerminalHideOnBlur => {
                    prefs.quick_terminal_hide_on_blur = true;
                    return HitEffect::PrefsChanged;
                }
                SettingKey::AgentNotify => {
                    prefs.agent_notify = AgentNotifyMode::Sound;
                    return HitEffect::PrefsChanged;
                }
            }
            HitEffect::ConfigChanged
        }
        #[cfg(target_os = "macos")]
        Hit::ToggleDefaultTerminal => HitEffect::ToggleDefaultTerminal,
        #[cfg(target_os = "macos")]
        Hit::ToggleShellCommand => HitEffect::ToggleShellCommand,
        Hit::InstallHerdrCore => HitEffect::InstallHerdrCore,
        Hit::InstallAgent(kind) => HitEffect::InstallAgent(kind),
        Hit::RefreshAgents => {
            ui.refresh_agent_statuses();
            ui.agent_notice = None;
            HitEffect::None
        }
        Hit::CopyMcpConfig => {
            ui.mcp_copied = true;
            HitEffect::CopyMcpConfig
        }
        Hit::CopyVersion => {
            ui.version_copied = true;
            HitEffect::CopyVersion
        }
        Hit::Card => HitEffect::None,
    }
}

/// 构造「界面字体」原生弹出菜单（对齐 Winc `font_menu(Setting::UiFont, current)`）。
#[cfg(target_os = "macos")]
pub(crate) fn ui_font_menu_entries(current: Option<&str>) -> Vec<PopupEntry> {
    font_menu_entries(
        current,
        COMMON_UI_FONTS,
        false,
        MenuCommand::UiFontDefault,
        MenuCommand::UiFont,
        MenuCommand::UiFallbackFont,
    )
}

/// 构造「终端字体」原生弹出菜单（对齐 Winc `font_menu(Setting::TerminalFont, current)`）。
#[cfg(target_os = "macos")]
pub(crate) fn term_font_menu_entries(current: Option<&str>) -> Vec<PopupEntry> {
    font_menu_entries(
        current,
        COMMON_MONO_FONTS,
        true,
        MenuCommand::TermFontDefault,
        MenuCommand::TermFont,
        MenuCommand::TermFallbackFont,
    )
}

/// 构造界面或终端字体弹出菜单；`mono_first` 为真时在「其他字体」子菜单中先列其余等宽字体。
#[cfg(target_os = "macos")]
fn font_menu_entries(
    current: Option<&str>,
    common_list: &[&str],
    mono_first: bool,
    default_cmd: MenuCommand,
    font_cmd: fn(usize) -> MenuCommand,
    fallback_cmd: fn(usize) -> MenuCommand,
) -> Vec<PopupEntry> {
    let fonts = cpui_render::installed_fonts();
    let list = winc_config::font_list(current);
    let (primary, fallbacks) = list
        .split_first()
        .map_or((None, &[][..]), |(first, rest)| (Some(*first), rest));

    let (common, rest): (Vec<_>, Vec<_>) = fonts.iter().enumerate().partition(|(_, family)| {
        common_list.contains(&family.name.as_str()) || primary == Some(family.name.as_str())
    });
    let (mono, other): (Vec<_>, Vec<_>) = rest
        .into_iter()
        .partition(|(_, family)| mono_first && family.monospaced);

    let mut menu = vec![PopupEntry::Item {
        title: Cow::Borrowed(t!("settings-font-default")),
        command: default_cmd,
        enabled: true,
        checked: primary.is_none(),
    }];

    if !common.is_empty() {
        menu.push(PopupEntry::Separator);
        menu.extend(common.into_iter().map(|(i, family)| PopupEntry::Item {
            title: Cow::Owned(family.name.clone()),
            command: font_cmd(i),
            enabled: true,
            checked: primary == Some(family.name.as_str()),
        }));
    }

    menu.push(PopupEntry::Separator);
    if !mono.is_empty() || !other.is_empty() {
        let mut items: Vec<PopupEntry> = mono
            .into_iter()
            .map(|(i, family)| PopupEntry::Item {
                title: Cow::Owned(family.name.clone()),
                command: font_cmd(i),
                enabled: true,
                checked: false,
            })
            .collect();
        if !items.is_empty() && !other.is_empty() {
            items.push(PopupEntry::Separator);
        }
        items.extend(other.into_iter().map(|(i, family)| PopupEntry::Item {
            title: Cow::Owned(family.name.clone()),
            command: font_cmd(i),
            enabled: true,
            checked: false,
        }));
        menu.push(PopupEntry::Submenu {
            title: Cow::Borrowed(t!("settings-font-others")),
            items,
        });
    }

    let index_of = |name: &str| fonts.iter().position(|family| family.name == name);
    let chosen: Vec<usize> = fallbacks.iter().filter_map(|&name| index_of(name)).collect();
    let primary_idx = primary.and_then(index_of);
    let mut fallback_items: Vec<PopupEntry> = chosen
        .iter()
        .map(|&i| PopupEntry::Item {
            title: Cow::Owned(fonts[i].name.clone()),
            command: fallback_cmd(i),
            enabled: primary.is_some(),
            checked: true,
        })
        .collect();
    if !fallback_items.is_empty() {
        fallback_items.push(PopupEntry::Separator);
    }
    fallback_items.extend(
        (0..fonts.len())
            .filter(|&i| !chosen.contains(&i) && Some(i) != primary_idx)
            .map(|i| PopupEntry::Item {
                title: Cow::Owned(fonts[i].name.clone()),
                command: fallback_cmd(i),
                enabled: primary.is_some(),
                checked: false,
            }),
    );
    menu.push(PopupEntry::Submenu {
        title: Cow::Borrowed(t!("settings-font-fallbacks")),
        items: fallback_items,
    });
    menu
}

/// 构造「默认 Shell」原生弹出菜单。
#[cfg(target_os = "macos")]
pub(crate) fn default_shell_menu_entries(
    shells: &[ShellChoice],
    current: Option<&str>,
) -> Vec<PopupEntry> {
    let configured = current.map(str::trim).filter(|s| !s.is_empty());
    let parsed = configured.and_then(command_words);
    let mut menu = vec![PopupEntry::Item {
        title: Cow::Borrowed(t!("settings-terminal-shell-default")),
        command: MenuCommand::DefaultShellSystem,
        enabled: true,
        checked: configured.is_none(),
    }];
    if !shells.is_empty() {
        menu.push(PopupEntry::Separator);
        menu.extend(shells.iter().enumerate().map(|(i, choice)| {
            let checked = parsed
                .as_ref()
                .is_some_and(|(prog, args)| prog == &choice.program && args == &choice.args);
            PopupEntry::Item {
                title: Cow::Owned(choice.name.clone()),
                command: MenuCommand::DefaultShell(i),
                enabled: true,
                checked,
            }
        }));
    }
    menu
}

/// 构造「启动目录」原生弹出菜单。
#[cfg(target_os = "macos")]
pub(crate) fn start_folder_menu_entries(current: Option<&str>) -> Vec<PopupEntry> {
    let custom = current.map(str::trim).filter(|s| !s.is_empty());
    vec![
        PopupEntry::Item {
            title: Cow::Borrowed(t!("settings-terminal-start-folder-default")),
            command: MenuCommand::StartFolderDefault,
            enabled: true,
            checked: custom.is_none(),
        },
        PopupEntry::Separator,
        PopupEntry::Item {
            title: Cow::Borrowed(tr("选择目录…", "Choose Folder…")),
            command: MenuCommand::StartFolderChoose,
            enabled: true,
            checked: custom.is_some(),
        },
    ]
}

/// 将 [`ShellChoice`] 格式化为 `terminal.shell` 配置字符串（与 `command_words` 互逆）。
pub(crate) fn format_shell_command(choice: &ShellChoice) -> String {
    let quote = |s: &str| {
        if s.is_empty()
            || s.chars()
                .any(|c| c.is_whitespace() || matches!(c, '\'' | '"' | '\\'))
        {
            let escaped = s.replace('\\', "\\\\").replace('"', "\\\"");
            format!("\"{escaped}\"")
        } else {
            s.to_owned()
        }
    };
    std::iter::once(quote(&choice.program))
        .chain(choice.args.iter().map(|a| quote(a)))
        .collect::<Vec<_>>()
        .join(" ")
}

/// 选中主字体：替换列表首位，保留原有后备字体（若新主字体原本在后备中则移去）。
pub(crate) fn choose_primary_font(current: Option<&str>, name: &str) -> String {
    let list = winc_config::font_list(current);
    let rest = list.into_iter().skip(1).filter(|&n| n != name);
    let combined: Vec<&str> = std::iter::once(name).chain(rest).collect();
    combined.join(", ")
}

/// 切换后备字体：不在列表中时追加到末尾，已在其中时移去；未设置主字体或点中主字体时返回 `None`。
pub(crate) fn toggle_fallback_font(current: Option<&str>, name: &str) -> Option<String> {
    let mut list = winc_config::font_list(current);
    if list.first().is_none_or(|&first| first == name) {
        return None;
    }
    match list.iter().position(|&n| n == name) {
        Some(at) => {
            list.remove(at);
        }
        None => list.push(name),
    }
    Some(list.join(", "))
}
