//! Tinc 设置浮层状态与动作（镜像 `winc-app/src/app/settings` 逻辑，只保留终端必要设置项）。
//!
//! 视图绘制位于 `crate::view::settings`；改动即时生效并增量写回与 Winc 共用的 `config.json`。

use std::time::{Duration, Instant};

use cpui_render::Rect;
use winc_config::{Config, CursorStyle, ThemeChoice};

use crate::field::TextField;
use crate::theme::{CODE_FONT, Themes};

/// 「关于」页应用图标逐层出现的时长（与 Winc `LOGO_BUILD` 一致）。
pub(crate) const LOGO_BUILD: Duration = Duration::from_millis(1100);

/// 界面缩放档位（百分比）。
pub(crate) const ZOOM_STEPS: [u16; 9] = [70, 80, 90, 100, 110, 125, 150, 175, 200];

/// 设置页分类（只保留终端应用必要的四页）。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum Page {
    /// 外观与配色主题。
    Appearance,
    /// 终端字号、光标、回滚与行为。
    Terminal,
    /// 常用快捷键一览。
    Shortcuts,
    /// 版本与关于信息。
    About,
}

impl Page {
    /// 全部设置分类页（按左侧栏顺序）。
    pub(crate) const ALL: [Page; 4] = [Page::Appearance, Page::Terminal, Page::Shortcuts, Page::About];

    /// 页面中文标题。
    pub(crate) fn title(self) -> &'static str {
        match self {
            Page::Appearance => "外观",
            Page::Terminal => "终端",
            Page::Shortcuts => "快捷键",
            Page::About => "关于",
        }
    }
}

/// 可恢复默认值的设置项标识。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum SettingKey {
    /// 外观模式。
    ThemeMode,
    /// 界面缩放。
    Zoom,
    /// 终端字号。
    TermSize,
    /// 终端光标形状。
    CursorStyle,
    /// 终端光标闪烁。
    CursorBlinking,
    /// 回滚缓冲行数。
    Scrollback,
    /// 最低对比度保护。
    Contrast,
    /// 选中即复制。
    CopyOnSelect,
    /// 粗体显示为亮色。
    BoldBright,
    /// Shell 集成。
    ShellIntegration,
    /// 内置提示符样式。
    Prompt,
    /// 关闭忙碌终端前确认。
    ConfirmClose,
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
    /// 切换外观模式（跟随系统 / 浅色 / 深色）。
    ThemeMode(ThemeChoice),
    /// 选择指定深浅色主题下标。
    NamedTheme(bool, usize),
    /// 界面缩放 `-` / `+`。
    Zoom(bool),
    /// 终端字号 `-` / `+`。
    TermSize(bool),
    /// 切换终端光标形状（循环或点击分段）。
    CursorStyle(CursorStyle),
    /// 终端光标闪烁开关。
    CursorBlinking,
    /// 回滚行数 `-` / `+`。
    Scrollback(bool),
    /// 最低对比度 `-` / `+`。
    Contrast(bool),
    /// 选中即复制开关。
    CopyOnSelect,
    /// 粗体显示为亮色开关。
    BoldBright,
    /// Shell 集成开关。
    ShellIntegration,
    /// 自定义提示符开关。
    Prompt,
    /// 关闭忙碌终端确认开关。
    ConfirmClose,
    /// 将某项设置恢复默认。
    Reset(SettingKey),
    /// 切换是否将 Tinc 设为 macOS 默认终端。
    #[cfg(target_os = "macos")]
    ToggleDefaultTerminal,
    /// 安装、更新或卸载 `/usr/local/bin/tinc` 命令行入口。
    #[cfg(target_os = "macos")]
    ToggleShellCommand,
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
    /// 点击了左侧搜索框，需要将焦点切到 `Focus::SettingsSearch`。
    FocusSearch,
    /// 点击了「设为默认终端 / 恢复系统终端」。
    #[cfg(target_os = "macos")]
    ToggleDefaultTerminal,
    /// 点击了「安装 / 更新 / 卸载 tinc 命令」。
    #[cfg(target_os = "macos")]
    ToggleShellCommand,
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
        }
    }
}

impl SettingsUi {
    /// 打开设置浮层。
    pub(crate) fn open(&mut self) {
        self.open = true;
        self.scroll = 0.0;
        self.hover = None;
        self.version_copied = false;
        self.about_logo_at = (self.page == Page::About).then(Instant::now);
        #[cfg(target_os = "macos")]
        {
            self.default_terminal = crate::macos::is_default_terminal();
            self.shell_command_status = crate::shell_command::current_status();
            if !self.shell_command_busy {
                self.shell_command_notice = None;
            }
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

    /// 返回「关于」页图标逐层出现动画的当前进度（`0.0..1.0`）；未在播放或已播完时返回 `None`。
    pub(crate) fn about_logo_build(&self) -> Option<f32> {
        let start = self.about_logo_at?;
        let elapsed = start.elapsed();
        if elapsed >= LOGO_BUILD {
            None
        } else {
            Some((elapsed.as_secs_f32() / LOGO_BUILD.as_secs_f32()).clamp(0.0, 1.0))
        }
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
}

/// 判断某项设置是否偏离默认值（用于显示「恢复默认」链接）。
pub(crate) fn is_changed(config: &Config, key: SettingKey) -> bool {
    match key {
        SettingKey::ThemeMode => config.theme.is_some_and(|v| v != ThemeChoice::Auto),
        SettingKey::Zoom => config.ui_zoom.is_some_and(|v| v != 100),
        SettingKey::TermSize => config
            .terminal_size
            .is_some_and(|v| (v - CODE_FONT).abs() > 0.01),
        SettingKey::CursorStyle => config
            .terminal_cursor_style
            .is_some_and(|v| v != CursorStyle::Block),
        SettingKey::CursorBlinking => config.terminal_cursor_blinking == Some(false),
        SettingKey::Scrollback => config.terminal_scrollback.is_some_and(|v| v != 10_000),
        SettingKey::Contrast => config
            .terminal_minimum_contrast
            .is_some_and(|v| (v - 3.0).abs() > 0.01),
        SettingKey::CopyOnSelect => config.terminal_copy_on_select == Some(true),
        SettingKey::BoldBright => config.terminal_bold_is_bright == Some(true),
        SettingKey::ShellIntegration => config.terminal_shell_integration == Some(false),
        SettingKey::Prompt => config.terminal_prompt == Some(false),
        SettingKey::ConfirmClose => config.terminal_confirm_close == Some(false),
    }
}

/// 应用设置点击动作，返回结果供 `TincApp` 同步配置或焦点。
pub(crate) fn apply_hit(
    ui: &mut SettingsUi,
    hit: Hit,
    config: &mut Config,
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
                #[cfg(target_os = "macos")]
                if page == Page::About {
                    ui.default_terminal = crate::macos::is_default_terminal();
                    ui.shell_command_status = crate::shell_command::current_status();
                    if !ui.shell_command_busy {
                        ui.shell_command_notice = None;
                    }
                }
            }
            HitEffect::None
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
            config.ui_zoom = Some(ZOOM_STEPS[next]);
            HitEffect::ConfigChanged
        }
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
        Hit::CopyOnSelect => {
            config.terminal_copy_on_select = Some(config.terminal_copy_on_select != Some(true));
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
        Hit::ConfirmClose => {
            let on = config.terminal_confirm_close != Some(false);
            config.terminal_confirm_close = Some(!on);
            HitEffect::ConfigChanged
        }
        Hit::Reset(key) => {
            match key {
                SettingKey::ThemeMode => config.theme = None,
                SettingKey::Zoom => config.ui_zoom = None,
                SettingKey::TermSize => config.terminal_size = None,
                SettingKey::CursorStyle => config.terminal_cursor_style = None,
                SettingKey::CursorBlinking => config.terminal_cursor_blinking = None,
                SettingKey::Scrollback => config.terminal_scrollback = None,
                SettingKey::Contrast => config.terminal_minimum_contrast = None,
                SettingKey::CopyOnSelect => config.terminal_copy_on_select = None,
                SettingKey::BoldBright => config.terminal_bold_is_bright = None,
                SettingKey::ShellIntegration => config.terminal_shell_integration = None,
                SettingKey::Prompt => config.terminal_prompt = None,
                SettingKey::ConfirmClose => config.terminal_confirm_close = None,
            }
            HitEffect::ConfigChanged
        }
        #[cfg(target_os = "macos")]
        Hit::ToggleDefaultTerminal => HitEffect::ToggleDefaultTerminal,
        #[cfg(target_os = "macos")]
        Hit::ToggleShellCommand => HitEffect::ToggleShellCommand,
        Hit::CopyVersion => {
            ui.version_copied = true;
            HitEffect::CopyVersion
        }
        Hit::Card => HitEffect::None,
    }
}
