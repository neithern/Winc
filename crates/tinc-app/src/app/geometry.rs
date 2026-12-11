//! 窗格几何布局、网格尺寸同步、鼠标命中换算与矩形/流式选区提取。

use super::*;

impl TincApp {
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


    /// 顶栏左侧固定边栏开关按钮矩形（参考 Winc `layout.rs` 的 `sidebar_button`）。
    pub(crate) fn sidebar_button_rect(&self) -> Rect {
        use crate::theme::{BUTTON, LEFT_BUTTONS_GAP};
        let fullscreen = self
            .window
            .as_ref()
            .is_some_and(|w| w.fullscreen().is_some());
        let x = if cfg!(target_os = "macos") && !fullscreen && self.traffic_lights_end > 0.0 {
            self.traffic_lights_end + LEFT_BUTTONS_GAP - (BUTTON - crate::icons::SIDEBAR_WIDTH) / 2.0
        } else {
            8.0
        };
        Rect::new(x, (TOP_BAR - BUTTON) / 2.0, BUTTON, BUTTON)
    }

    /// 左侧 Agent 总览边栏当前展开比例 `0.0..=1.0`（含平滑滑动动画）。
    pub(crate) fn agent_sidebar_shown(&self) -> f32 {
        let target = if self.agent_panel.open { 1.0 } else { 0.0 };
        let Some((from, started)) = self.agent_panel.motion else {
            return target;
        };
        if !self.animations_enabled() {
            return target;
        }
        let t = (started.elapsed().as_secs_f32() / agent_panel::SIDEBAR_ANIM.as_secs_f32())
            .clamp(0.0, 1.0);
        // ease-out cubic，对齐 Winc 面板滑动手感。
        let eased = 1.0 - (1.0 - t).powi(3);
        (from + (target - from) * eased).clamp(0.0, 1.0)
    }

    /// 左侧 Agent 总览边栏展开时的目标宽度（受窗口最小终端宽度约束）。
    pub(crate) fn agent_sidebar_full_w(&self) -> f32 {
        let min_w = crate::theme::MIN_PANEL_WIDTH;
        let max_w = (self.window_size.0 - 320.0).max(min_w);
        self.agent_panel.width.clamp(min_w, max_w).round()
    }

    /// 左侧 Agent 总览边栏当前实际占据的可见宽度（逻辑像素）。
    pub(crate) fn agent_sidebar_visible_w(&self) -> f32 {
        let shown = self.agent_sidebar_shown();
        if shown <= 0.001 {
            return 0.0;
        }
        (self.agent_sidebar_full_w() * shown).round()
    }

    /// 左侧 Agent 总览边栏当前可视裁剪矩形（关闭且动画结束时为 `None`）。
    pub(crate) fn agent_sidebar_rect(&self) -> Option<Rect> {
        let visible_w = self.agent_sidebar_visible_w();
        if visible_w <= 0.0 {
            return None;
        }
        Some(Rect::new(0.0, 0.0, visible_w, self.window_size.1.max(0.0)))
    }

    /// 左侧 Agent 总览边栏右边缘分隔线拖拽热区（6px 宽，对齐 Winc `splitter`）。
    pub(crate) fn agent_sidebar_splitter(&self) -> Option<Rect> {
        if !self.agent_panel.open || self.agent_sidebar_shown() < 0.99 {
            return None;
        }
        let visible_w = self.agent_sidebar_visible_w();
        Some(Rect::new(
            (visible_w - 3.0).max(0.0),
            0.0,
            6.0,
            self.window_size.1.max(0.0),
        ))
    }

    /// 判断窗口坐标是否落在左侧 Agent 总览边栏（或右边缘拖动手柄）区域内。
    pub(crate) fn in_agent_sidebar(&self, x: f32, y: f32) -> bool {
        self.agent_sidebar_rect().is_some_and(|r| r.contains(x, y))
            || self.agent_sidebar_splitter().is_some_and(|r| r.contains(x, y))
    }

    /// 顶栏左侧留白（无边栏展开时从边栏切换按钮右侧起步）。
    pub(crate) fn tab_left_inset(&self) -> f32 {
        self.sidebar_button_rect().right() + crate::theme::TAB_GAP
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
        let left = self.agent_sidebar_visible_w();
        Rect::new(left, TOP_BAR, (w - left).max(0.0), (h - TOP_BAR).max(0.0))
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

    pub(super) fn split_dividers(&self) -> Vec<SplitDivider> {
        self.active_pane_layout().1
    }

    /// 返回第 `index` 条分隔线的方向轴，用于切换左右/上下调整光标。
    pub(super) fn split_divider_axis(&self, index: usize) -> Option<SplitAxis> {
        self.split_dividers().get(index).map(|d| d.axis)
    }

    pub(super) fn split_at(&self, x: f32, y: f32) -> Option<usize> {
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

    pub(super) fn drag_split(&mut self, index: usize, x: f32, y: f32) {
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

    pub(super) fn reset_split(&mut self, index: usize) {
        let Some(layout) = self.split_layouts.get_mut(self.active) else {
            return;
        };
        if layout.reset_divider(index) {
            self.sync_terminal_sizes();
            self.mark_state_dirty();
            self.request_redraw();
        }
    }

    pub(super) fn active_pane_rect(&self) -> Rect {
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

    pub(super) fn grid_size_for(&self, rect: Rect) -> Size {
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

    pub(super) fn default_grid_size(&self) -> Size {
        self.grid_size_for(self.body_rect())
    }

    pub(super) fn sync_terminal_sizes(&mut self) {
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

    /// 把窗口坐标 `(x, y)` 换算成当前前台窗格内的绝对行列 `Point`（按宽字符边界对齐）。
    pub(super) fn point_at(&self, x: f32, y: f32) -> Option<Point> {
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
    pub(super) fn screen_cell_at(&self, x: f32, y: f32) -> Option<(u16, u16)> {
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
    pub(super) fn band_at(&self, x: f32, y: f32) -> Option<usize> {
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
    pub(super) fn sticky_at(&self, x: f32, y: f32) -> bool {
        let Some(tab) = self.tabs.get(self.active) else {
            return false;
        };
        if tab.sticky().is_none() {
            return false;
        }
        let pane_rect = self.active_pane_rect();
        self.sticky_band_for(pane_rect).contains(x, y)
    }

}
