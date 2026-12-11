//! 鼠标悬停提示、指针图标、点击/拖选/分屏拖拽与滚轮/捏合缩放处理。

use crate::i18n::{is_en, tr};
use super::*;

/// 触控板按住主修饰键调整字号时，每调整一档所需的滚动距离（逻辑像素，对齐 Winc）。
const ZOOM_WHEEL_PIXELS: f32 = 48.0;

/// 双指捏合调整字号时，每调整一档所需的相对缩放量（对齐 Winc）。
const FONT_PINCH_STEP: f32 = 0.1;

impl TincApp {
    /// 返回顶栏或查找条按钮对应的工具提示文案与快捷键（与 Winc 保持一致）。
    pub(crate) fn tooltip_spec(hit: HeaderHit) -> Option<(&'static str, Option<&'static str>)> {
        let mac = cfg!(target_os = "macos");
        Some(match hit {
            HeaderHit::New => (tr("新建终端", "New Terminal"), Some(if mac { "⌘T" } else { "Ctrl+Shift+T" })),
            HeaderHit::ConnectMenu => (tr("连接到 SSH 主机", "Connect to SSH Host"), None),
            HeaderHit::AgentPanel => (tr("Agent 面板", "Agent Panel"), Some(if mac { "⇧⌘A" } else { "Ctrl+Shift+A" })),
            HeaderHit::Split => (tr("向右拆分终端（⇧⌘D 向下拆分）", "Split Right (⇧⌘D to Split Down)"), Some(if mac { "⌘D" } else { "Ctrl+Shift+D" })),
            HeaderHit::ZoomPane => (tr("还原分屏布局", "Restore Split Layout"), Some(if mac { "⇧⌘↩" } else { "Ctrl+Shift+Enter" })),
            HeaderHit::BroadcastInput => (tr("关闭广播输入", "Stop Broadcasting Input"), Some(if mac { "⌥⌘I" } else { "Alt+Ctrl+Shift+I" })),
            HeaderHit::LockPane => (tr("点击解锁窗格（允许外部写入）", "Click to unlock pane (allow external writes)"), Some(if mac { "⇧⌘L" } else { "Ctrl+Shift+L" })),
            HeaderHit::Find => (tr("查找", "Find"), Some(if mac { "⌘F" } else { "Ctrl+Shift+F" })),
            HeaderHit::Close(_) => (tr("关闭标签", "Close Tab"), Some(if mac { "⌘W" } else { "Ctrl+Shift+W" })),
            HeaderHit::Unpin(_) => (tr("取消固定", "Unpin"), None),
            HeaderHit::FindPrev => (tr("上一处", "Previous Match"), Some("⇧↩")),
            HeaderHit::FindNext => (tr("下一处", "Next Match"), Some("↩")),
            HeaderHit::FindClose => (tr("关闭", "Close"), Some("Esc")),
            HeaderHit::FindCase => (tr("区分大小写", "Match Case"), None),
            HeaderHit::FindWord => (tr("全字匹配", "Whole Word"), None),
            HeaderHit::FindRegex => (tr("使用正则表达式", "Use Regular Expression"), None),
            HeaderHit::DismissError => (tr("关闭提示", "Dismiss"), None),
            HeaderHit::CancelUpload => (tr("取消上传", "Cancel Upload"), None),
            HeaderHit::Tab(_) | HeaderHit::Restart | HeaderHit::FindBar => return None,
        })
    }

    /// 返回设置页按钮对应的工具提示文案与快捷键（与 Winc 保持一致）。
    pub(crate) fn settings_tooltip_spec(
        hit: settings::Hit,
    ) -> Option<(&'static str, Option<&'static str>)> {
        Some(match hit {
            settings::Hit::RefreshAgents => (tr("重新检测", "Refresh"), None),
            _ => return None,
        })
    }

    /// 返回 Agent 面板内按钮对应的工具提示文案与快捷键。
    pub(crate) fn agent_panel_tooltip_spec(
        &self,
        hit: agent_panel::AgentPanelHit,
    ) -> Option<(&'static str, Option<&'static str>)> {
        use agent_panel::AgentPanelHit as H;
        Some(match hit {
            H::Approve(_) => (tr("一键允许（发送 y）", "Approve (send y)"), None),
            H::ToggleLock(id) => {
                if self.locked_panes.contains(&id) {
                    (tr("解锁窗格（允许外部写入）", "Unlock pane (allow external writes)"), None)
                } else {
                    (tr("锁定窗格（防止外部写入）", "Lock pane (prevent external writes)"), None)
                }
            }
            H::SendTarget(_) => (tr("发送到此 Agent", "Send to this Agent"), None),
            H::FilterAgents => {
                if self.agent_panel.agents_only {
                    (tr("显示全部终端窗格", "Show all terminal panes"), None)
                } else {
                    (tr("仅显示运行中的 Agent", "Show running Agents only"), None)
                }
            }
            H::Close => (tr("取消发送", "Cancel"), Some("Esc")),
            H::Resize | H::Row(_) | H::Sidebar => return None,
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
        if !self.animations_enabled() {
            return 1.0;
        }
        ((elapsed - TOOLTIP_DELAY).as_secs_f32() / TOOLTIP_FADE.as_secs_f32()).min(1.0)
    }

    /// 工具提示离开时的平滑淡出不透明度（smoothstep，与 Winc 一致）。
    pub(crate) fn tooltip_fade_out(&self, at: Instant) -> f32 {
        if !self.animations_enabled() {
            return 0.0;
        }
        let t = (at.elapsed().as_secs_f32() / TOOLTIP_FADE.as_secs_f32()).min(1.0);
        1.0 - t * t * (3.0 - 2.0 * t)
    }

    fn update_tooltip_active(&mut self, has_tip: bool) {
        if !has_tip {
            if self.tooltip.shown
                && let Some((rect, label, shortcut)) = self.tooltip.last.take()
                && self.animations_enabled()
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

    pub(super) fn update_tooltip_hover(&mut self, next: Option<HeaderHit>) {
        self.update_tooltip_active(next.and_then(Self::tooltip_spec).is_some());
    }

    pub(super) fn update_settings_tooltip_hover(&mut self, next: Option<settings::Hit>) {
        self.update_tooltip_active(next.and_then(Self::settings_tooltip_spec).is_some());
    }

    pub(super) fn update_agent_panel_tooltip_hover(
        &mut self,
        next: Option<agent_panel::AgentPanelHit>,
    ) {
        let has_tip = next.and_then(|h| self.agent_panel_tooltip_spec(h)).is_some();
        self.update_tooltip_active(has_tip);
    }

    pub(super) fn dismiss_tooltip(&mut self) {
        self.tooltip.since = None;
        self.tooltip.shown = false;
        self.tooltip.last = None;
        self.tooltip.leaving = None;
    }

    /// 处理鼠标离开窗口。
    pub fn on_cursor_left(&mut self) {
        if self.hover.is_some()
            || self.settings.hover.is_some()
            || self.agent_panel.hover.is_some()
            || self.hover_split.is_some()
            || self.hover_band.is_some()
            || self.hover_sticky
            || self.hover_link.is_some()
            || self.tooltip.since.is_some()
        {
            self.hover = None;
            self.settings.hover = None;
            self.agent_panel.hover = None;
            self.hover_split = None;
            self.hover_band = None;
            self.hover_sticky = false;
            self.hover_link = None;
            self.update_tooltip_active(false);
            self.update_cursor_icon();
            self.request_redraw();
        }
    }

    pub(super) fn update_cursor_icon(&self) {
        let Some(window) = &self.window else {
            return;
        };
        let icon = if let Some(confirm) = &self.confirm {
            if confirm.hover.is_some() {
                CursorIcon::Pointer
            } else {
                CursorIcon::Default
            }
        } else if self.settings.open {
            match self.settings.hover {
                Some(settings::Hit::Search) => CursorIcon::Text,
                Some(settings::Hit::Card) | None => CursorIcon::Default,
                Some(_) => CursorIcon::Pointer,
            }
        } else if matches!(self.drag, Drag::AgentSidebar { .. }) {
            CursorIcon::ColResize
        } else if matches!(self.drag, Drag::Tab { active: true, .. }) {
            CursorIcon::Grabbing
        } else if let Some(hit) = self.agent_panel.hover {
            match hit {
                agent_panel::AgentPanelHit::Resize => CursorIcon::ColResize,
                agent_panel::AgentPanelHit::Sidebar => CursorIcon::Default,
                _ => CursorIcon::Pointer,
            }
        } else if let Some(idx) = self.active_split() {
            match self.split_divider_axis(idx) {
                Some(SplitAxis::Vertical) => CursorIcon::RowResize,
                _ => CursorIcon::ColResize,
            }
        } else if self.hover.is_some()
            || self.hover_band.is_some()
            || self.hover_sticky
            || self.hover_link.is_some()
        {
            CursorIcon::Pointer
        } else if self.mouse.1 >= TOP_BAR && !self.in_agent_sidebar(self.mouse.0, self.mouse.1) {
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
        if self.settings.open {
            let hit = self.settings.hit_at(x, y);
            if hit != self.settings.hover {
                self.update_settings_tooltip_hover(hit);
                self.settings.hover = hit;
                self.update_cursor_icon();
                self.request_redraw();
            }
            return;
        }
        match self.drag {
            Drag::AgentSidebar {
                start_x,
                start_width,
            } => {
                let min_w = crate::theme::MIN_PANEL_WIDTH;
                let max_w = (self.window_size.0 - 320.0).max(min_w);
                let raw = start_width + x - start_x;
                self.agent_panel.motion = None;
                if raw < min_w / 2.0 {
                    if self.agent_panel.open {
                        self.agent_panel.open = false;
                        self.agent_panel.width = start_width;
                        self.agent_panel.hover = None;
                        self.settle_focus();
                        self.sync_terminal_sizes();
                        self.mark_state_dirty();
                        self.request_redraw();
                    }
                } else {
                    let next = raw.clamp(min_w, max_w).round();
                    let changed =
                        !self.agent_panel.open || (self.agent_panel.width - next).abs() > 0.5;
                    self.agent_panel.open = true;
                    self.agent_panel.width = next;
                    if changed {
                        self.sync_terminal_sizes();
                        self.mark_state_dirty();
                        self.request_redraw();
                    }
                }
                return;
            }
            Drag::Split(index) => {
                self.drag_split(index, x, y);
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
                        && self.is_tab_pinned(index) == self.is_tab_pinned(index - 1)
                        && let Some(prev) = self.tab_rects.get(index - 1)
                        && x < prev.x + prev.w * 0.5
                    {
                        self.tabs.swap(index, index - 1);
                        if index < self.split_layouts.len() {
                            self.split_layouts.swap(index, index - 1);
                        }
                        index -= 1;
                        self.active = index;
                        self.mark_state_dirty();
                    } else if index + 1 < self.tabs.len()
                        && self.is_tab_pinned(index) == self.is_tab_pinned(index + 1)
                        && let Some(next) = self.tab_rects.get(index + 1)
                        && x > next.x + next.w * 0.5
                    {
                        self.tabs.swap(index, index + 1);
                        if index + 1 < self.split_layouts.len() {
                            self.split_layouts.swap(index, index + 1);
                        }
                        index += 1;
                        self.active = index;
                        self.mark_state_dirty();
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

        if !self.sidebar_button_rect().contains(x, y) && self.in_agent_sidebar(x, y) {
            let hit = self.agent_panel.hit_at(x, y);
            let had_other = self.hover.is_some()
                || self.hover_split.is_some()
                || self.hover_band.is_some()
                || self.hover_sticky
                || self.hover_link.is_some();
            if hit != self.agent_panel.hover || had_other {
                self.hover = None;
                self.hover_split = None;
                self.hover_band = None;
                self.hover_sticky = false;
                self.hover_link = None;
                self.agent_panel.hover = hit;
                self.update_agent_panel_tooltip_hover(hit);
                self.update_cursor_icon();
                self.request_redraw_with(perf::RedrawCause::MouseMove);
            }
            return;
        }
        let sidebar_hover_cleared = self.agent_panel.hover.take().is_some();
        if sidebar_hover_cleared {
            self.update_tooltip_active(false);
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
        if sidebar_hover_cleared
            || hit != self.hover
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

    /// 判断顶栏/浮层命中项是否为一次性动作按钮（左键松开且仍在同一按钮上才触发，对齐 Winc `fac48080`）。
    fn is_deferred_header_hit(hit: HeaderHit) -> bool {
        !matches!(
            hit,
            HeaderHit::Tab(_) | HeaderHit::ConnectMenu | HeaderHit::FindBar
        )
    }

    /// 执行顶栏/浮层一次性动作按钮。
    fn execute_header_hit(&mut self, hit: HeaderHit) {
        match hit {
            HeaderHit::Close(i) => self.close_tab(i),
            HeaderHit::Unpin(i) => self.toggle_pin_tab(i),
            HeaderHit::New => self.new_tab(self.active_cwd()),
            HeaderHit::AgentPanel => self.toggle_agent_panel(),
            HeaderHit::Split => self.split_active_tab(),
            HeaderHit::ZoomPane => self.toggle_zoom_pane(),
            HeaderHit::BroadcastInput => self.toggle_broadcast_input(),
            HeaderHit::LockPane => self.toggle_lock_active_pane(),
            HeaderHit::Find => {
                let on_active = self.find.as_ref().is_some_and(|f| {
                    self.tabs.get(self.active).is_some_and(|t| t.id == f.tab)
                });
                if on_active {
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
            HeaderHit::DismissError => {
                self.error = None;
                self.error_until = None;
                self.request_redraw();
            }
            HeaderHit::CancelUpload => {
                self.cancel_upload();
            }
            HeaderHit::Tab(_) | HeaderHit::ConnectMenu | HeaderHit::FindBar => {}
        }
    }

    /// 处理鼠标按键。
    pub fn on_mouse_input(&mut self, state: ElementState, button: MouseButton) {
        let (x, y) = self.mouse;
        if self.confirm.is_some() {
            if button == MouseButton::Left {
                match state {
                    ElementState::Pressed => {
                        self.deferred_confirm_hit = self.confirm.as_ref().and_then(|c| c.hit_at(x, y));
                    }
                    ElementState::Released => {
                        let pressed = self.deferred_confirm_hit.take();
                        let current = self.confirm.as_ref().and_then(|c| c.hit_at(x, y));
                        if pressed.is_some() && pressed == current {
                            match pressed {
                                Some(ConfirmHit::Confirm) => self.accept_confirm(),
                                Some(ConfirmHit::Cancel) => self.dismiss_confirm(),
                                None => {}
                            }
                        }
                    }
                }
            }
            return;
        }
        if self.settings.open {
            if state == ElementState::Pressed && button == MouseButton::Left {
                self.dismiss_tooltip();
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
                                self.set_focus(Focus::Terminal);
                            }
                            self.save_config();
                        }
                        settings::HitEffect::HcConfigChanged => {
                            if self.focus == Focus::SettingsSearch {
                                self.set_focus(Focus::Terminal);
                            }
                            self.hc_config.save();
                            self.hc_available = hc::is_available(&self.hc_config);
                            self.request_redraw();
                        }
                        settings::HitEffect::PrefsChanged => {
                            if self.focus == Focus::SettingsSearch {
                                self.set_focus(Focus::Terminal);
                            }
                            self.prefs.save();
                            self.apply_window_appearance();
                            self.place_traffic_lights();
                            (self.notify_config)();
                            self.request_redraw();
                        }
                        settings::HitEffect::FocusSearch => {
                            self.set_focus(Focus::SettingsSearch);
                            self.reset_blink();
                            self.request_redraw();
                        }
                        settings::HitEffect::OpenUiFontMenu => {
                            if self.focus == Focus::SettingsSearch {
                                self.set_focus(Focus::Terminal);
                            }
                            self.show_ui_font_menu();
                        }
                        settings::HitEffect::OpenTermFontMenu => {
                            if self.focus == Focus::SettingsSearch {
                                self.set_focus(Focus::Terminal);
                            }
                            self.show_term_font_menu();
                        }
                        settings::HitEffect::OpenDefaultShellMenu => {
                            if self.focus == Focus::SettingsSearch {
                                self.set_focus(Focus::Terminal);
                            }
                            self.show_default_shell_menu();
                        }
                        settings::HitEffect::OpenStartFolderMenu => {
                            if self.focus == Focus::SettingsSearch {
                                self.set_focus(Focus::Terminal);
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
                        settings::HitEffect::InstallAgent(kind) => {
                            match crate::agent_setup::install_all_for(kind) {
                                Ok(_) => {
                                    self.settings.refresh_agent_statuses();
                                    let status = self
                                        .settings
                                        .installed_agents
                                        .iter()
                                        .find(|(k, _)| *k == kind)
                                        .map(|(_, s)| s.summary())
                                        .unwrap_or(tr("已配置", "Configured"));
                                    self.settings.agent_notice =
                                        Some((kind, if is_en() { format!("Done ({status})") } else { format!("已完成（{status}）") }, false));
                                }
                                Err(err) => {
                                    self.settings.agent_notice = Some((kind, err, true));
                                }
                            }
                            self.request_redraw();
                        }
                        settings::HitEffect::CopyMcpConfig => {
                            if let Some(cb) = &mut self.clipboard {
                                let _ = cb.set_text(crate::agent_setup::mcp_json_snippet());
                            }
                            self.request_redraw();
                        }
                        settings::HitEffect::CopyVersion => {
                            if let Some(cb) = &mut self.clipboard {
                                let _ = cb.set_text(format!("Tinc {}", winc_version::VERSION));
                            }
                            self.request_redraw();
                        }
                        settings::HitEffect::None => {
                            if !self.settings.open || hit != settings::Hit::Search {
                                if self.focus == Focus::SettingsSearch {
                                    self.set_focus(Focus::Terminal);
                                }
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
            if button == MouseButton::Left
                && let Some(pressed) = self.deferred_header_hit.take()
            {
                let current = self
                    .header_hits
                    .iter()
                    .find(|(r, _)| r.contains(x, y))
                    .map(|&(_, hit)| hit);
                if current == Some(pressed) {
                    self.execute_header_hit(pressed);
                }
                self.update_cursor_icon();
                return;
            }
            match std::mem::replace(&mut self.drag, Drag::None) {
                Drag::Select => {
                    if let Some(point) = self.pending_click_move.take() {
                        let is_plain_click = self.tabs.get(self.active).is_some_and(|tab| {
                            tab.selection.as_ref().is_some_and(|sel| {
                                sel.unit == Unit::Char && sel.anchor == point && sel.head == point
                            })
                        });
                        if is_plain_click && self.move_shell_cursor_to(point) {
                            self.rect_select = None;
                            if let Some(tab) = self.tabs.get_mut(self.active) {
                                tab.selection = None;
                            }
                            self.request_redraw();
                        }
                    }
                    if self.config.terminal_copy_on_select == Some(true) {
                        self.copy_selection(false);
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
                Drag::AgentSidebar { .. } => {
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
            if !self.is_tab_pinned(i) {
                self.close_tab(i);
            }
            return;
        }

        if !self.sidebar_button_rect().contains(x, y) && self.in_agent_sidebar(x, y) {
            if button == MouseButton::Left {
                self.finish_rename(true);
                match self.agent_panel.hit_at(x, y) {
                    Some(agent_panel::AgentPanelHit::Resize) => {
                        if count == 2 {
                            self.agent_panel.width = agent_panel::DEFAULT_SIDEBAR_WIDTH;
                            self.agent_panel.motion = None;
                            self.sync_terminal_sizes();
                            self.mark_state_dirty();
                            self.request_redraw();
                        } else {
                            self.drag = Drag::AgentSidebar {
                                start_x: x,
                                start_width: self.agent_sidebar_full_w(),
                            };
                            self.update_cursor_icon();
                        }
                    }
                    Some(agent_panel::AgentPanelHit::FilterAgents) => {
                        self.agent_panel.agents_only = !self.agent_panel.agents_only;
                        self.agent_panel.scroll = 0.0;
                        self.agent_panel.selected = 0;
                        self.request_redraw();
                    }
                    Some(agent_panel::AgentPanelHit::Close) => {
                        self.cancel_agent_pick();
                    }
                    Some(agent_panel::AgentPanelHit::Row(pane_id))
                    | Some(agent_panel::AgentPanelHit::SendTarget(pane_id)) => {
                        let entries = self.agent_panel_entries();
                        if let Some(idx) = entries.iter().position(|e| e.pane_id == pane_id) {
                            self.agent_panel.selected = idx;
                        }
                        if let Some(payload) = self.agent_panel.pending_payload.clone() {
                            self.send_payload_to_pane(pane_id, &payload);
                        } else {
                            self.jump_to_pane(pane_id);
                        }
                    }
                    Some(agent_panel::AgentPanelHit::Approve(pane_id)) => {
                        self.send_quick_reply(pane_id, "y");
                    }
                    Some(agent_panel::AgentPanelHit::ToggleLock(pane_id)) => {
                        self.toggle_lock_pane(pane_id);
                    }
                    Some(agent_panel::AgentPanelHit::Sidebar) | None => {
                        if y < TOP_BAR {
                            let is_double = self
                                .title_click
                                .is_some_and(|at| now.duration_since(at) <= MULTI_CLICK);
                            self.title_click = if is_double { None } else { Some(now) };
                            if let Some(window) = &self.window {
                                if is_double {
                                    #[cfg(target_os = "macos")]
                                    crate::macos::title_bar_double_click(window);
                                    #[cfg(not(target_os = "macos"))]
                                    window.set_maximized(!window.is_maximized());
                                } else {
                                    let _ = window.drag_window();
                                }
                            }
                        } else if self.focus == Focus::AgentPanel {
                            self.set_focus(Focus::Terminal);
                            self.request_redraw();
                        }
                    }
                }
            }
            return;
        }
        if self.focus == Focus::AgentPanel {
            self.set_focus(Focus::Terminal);
        }

        if button == MouseButton::Left {
            self.deferred_header_hit = None;
            if let Some(&(rect, hit)) = self.header_hits.iter().find(|(r, _)| r.contains(x, y)) {
                if Self::is_deferred_header_hit(hit) {
                    self.deferred_header_hit = Some(hit);
                    return;
                }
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
                    HeaderHit::ConnectMenu => self.show_connect_menu(rect.x, rect.bottom() + 2.0),
                    HeaderHit::FindBar => {
                        self.set_focus(Focus::Find);
                        self.reset_blink();
                        self.request_redraw();
                    }
                    _ => {}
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
                        #[cfg(target_os = "macos")]
                        crate::macos::title_bar_double_click(window);
                        #[cfg(not(target_os = "macos"))]
                        window.set_maximized(!window.is_maximized());
                    } else {
                        let _ = window.drag_window();
                    }
                }
                return;
            }
            self.finish_rename(true);
            if self.focus == Focus::Find {
                self.set_focus(Focus::Terminal);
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
                let rects = self.pane_rects_opt(self.active, tab);
                if let Some(at) = rects.iter().position(|r| r.is_some_and(|r| r.contains(x, y)))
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
            // 按住 ⌘ 点击 OSC 8、纯文本网址或本地文件/目录路径。
            if let Some(link) = self.link_at(x, y) {
                self.open_hovered_link(link);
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
                if self.modifiers.shift_key() {
                    if self
                        .tabs
                        .get_mut(self.active)
                        .is_some_and(|tab| tab.select_output(block_idx))
                    {
                        self.rect_select = None;
                        self.request_redraw();
                    }
                } else if let Some(tab) = self.tabs.get_mut(self.active)
                    && let Some(block) = tab.blocks.get(block_idx)
                {
                    let id = block.id;
                    let folded = !tab.folded.contains(&id);
                    tab.set_folded(id, folded);
                    self.request_redraw();
                }
                return;
            }
            let wants_mouse = self
                .tabs
                .get(self.active)
                .is_some_and(|t| input::wants_mouse(t.modes))
                && !self.modifiers.shift_key()
                && !self.modifiers.alt_key();
            if wants_mouse && let Some(cell) = self.screen_cell_at(x, y) {
                self.last_mouse_cell = Some(cell);
                self.report_mouse(TermButton::Left, MouseAction::Press, cell);
                self.drag = Drag::TermMouse(TermButton::Left);
                return;
            }
            let alt_rect = self.modifiers.alt_key()
                && !self.modifiers.super_key()
                && !self.modifiers.control_key();
            if let Some(point) = self.point_at(x, y)
                && let Some(tab) = self.tabs.get_mut(self.active)
            {
                let tab_id = tab.id;
                if self.modifiers.shift_key()
                    && let Some(sel) = &mut tab.selection
                {
                    sel.head = point;
                    sel.unit = Unit::Char;
                    if self.rect_select != Some(tab_id) {
                        self.rect_select = None;
                    }
                } else if alt_rect && count == 1 {
                    // ⌥+拖动进入矩形/列选择；若原地松开未拖动则回退移动 Shell 光标。
                    tab.selection = Some(Selection {
                        anchor: point,
                        head: point,
                        unit: Unit::Char,
                    });
                    self.rect_select = Some(tab_id);
                    self.pending_click_move = Some(point);
                } else {
                    self.rect_select = None;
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
                        .is_some_and(|t| self.has_selection_for(t));
                    if self.config.terminal_copy_on_select != Some(true) && has_sel {
                        self.copy_selection(true);
                    } else {
                        self.paste_clipboard();
                    }
                    return;
                }
                self.show_context_menu(x, y);
            }
        }
    }

    /// 处理触控板双指捏合手势（放大为正，累积满 [`FONT_PINCH_STEP`] 步进调整终端字号，对齐 Winc `cecad612`）。
    pub fn on_pinch(&mut self, delta: f32) {
        if self.confirm.is_some() || self.settings.open {
            self.pinch_acc = 0.0;
            return;
        }
        if self.mouse.1 < TOP_BAR || self.in_agent_sidebar(self.mouse.0, self.mouse.1) {
            self.pinch_acc = 0.0;
            return;
        }
        self.pinch_acc += delta;
        if self.pinch_acc.abs() >= FONT_PINCH_STEP {
            let up = self.pinch_acc > 0.0;
            self.pinch_acc = 0.0;
            self.dismiss_tooltip();
            self.step_terminal_font_size(up);
        }
    }

    /// 按住主修饰键（macOS 为 `⌘`，其他平台为 `Ctrl`）滚动滚轮时步进缩放终端字号（对齐 Winc `f8b3a72b`）。
    fn try_wheel_zoom(&mut self, delta: MouseScrollDelta, phase: TouchPhase) -> bool {
        let keys = self.modifiers;
        let primary = if cfg!(target_os = "macos") {
            keys.super_key() && !keys.control_key()
        } else {
            keys.control_key() && !keys.super_key()
        };
        let held = self.config.wheel_zoom != Some(false)
            && primary
            && !keys.shift_key()
            && !keys.alt_key();
        let in_terminal = self.mouse.1 >= TOP_BAR && !self.in_agent_sidebar(self.mouse.0, self.mouse.1);
        let amount = match delta {
            MouseScrollDelta::LineDelta(_, y) => {
                if !held || !in_terminal {
                    self.wheel_zoom_acc = 0.0;
                    return false;
                }
                if cfg!(target_os = "macos") {
                    y.signum()
                } else {
                    y
                }
            }
            MouseScrollDelta::PixelDelta(pos) => {
                if matches!(phase, TouchPhase::Started) {
                    self.wheel_zooming = held && in_terminal;
                    self.wheel_zoom_acc = 0.0;
                }
                if matches!(phase, TouchPhase::Ended | TouchPhase::Cancelled) {
                    let was_zooming = self.wheel_zooming;
                    self.wheel_zooming = false;
                    self.wheel_zoom_acc = 0.0;
                    return was_zooming;
                }
                if !self.wheel_zooming {
                    return false;
                }
                if !held {
                    return true;
                }
                let scale = self.renderer.as_ref().map_or(1.0, |r| r.scale());
                pos.y as f32 / scale / ZOOM_WHEEL_PIXELS
            }
        };
        self.wheel_zoom_acc += amount;
        if self.wheel_zoom_acc.abs() >= 1.0 {
            let up = self.wheel_zoom_acc > 0.0;
            self.wheel_zoom_acc = 0.0;
            self.dismiss_tooltip();
            self.step_terminal_font_size(up);
        }
        true
    }

    /// 处理滚轮事件（设置页滚动、标签栏横向滚动、`⌘/Ctrl+滚轮` 缩放、备用屏鼠标/方向键上报或终端平滑回滚）。
    pub fn on_wheel(&mut self, delta: MouseScrollDelta, phase: TouchPhase) {
        if self.confirm.is_some() {
            return;
        }
        if self.settings.open {
            self.dismiss_tooltip();
            let dy = match delta {
                MouseScrollDelta::LineDelta(_, y) => y * 36.0,
                MouseScrollDelta::PixelDelta(pos) => pos.y as f32,
            };
            self.settings.scroll_by(dy);
            self.request_redraw();
            return;
        }
        if self.in_agent_sidebar(self.mouse.0, self.mouse.1) {
            let dy = match delta {
                MouseScrollDelta::LineDelta(_, y) => y * 36.0,
                MouseScrollDelta::PixelDelta(pos) => pos.y as f32,
            };
            self.agent_panel.scroll_by(dy);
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
        if self.try_wheel_zoom(delta, phase) {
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

}
