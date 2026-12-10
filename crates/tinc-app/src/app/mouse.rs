//! 鼠标悬停提示、指针图标、点击/拖选/分屏拖拽与滚轮滚动处理。

use super::*;

impl TincApp {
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

    pub(super) fn update_tooltip_hover(&mut self, next: Option<HeaderHit>) {
        if next.and_then(Self::tooltip_spec).is_none() {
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

    pub(super) fn dismiss_tooltip(&mut self) {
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

}
