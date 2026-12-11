//! 帧调度、VSync `DisplayLink`、界面重绘与定时唤醒循环。

use super::*;

impl TincApp {
    /// 标记需要重绘并唤醒系统窗口。
    pub fn request_redraw(&mut self) {
        self.request_redraw_with(perf::RedrawCause::Other);
    }

    pub(super) fn request_redraw_with(&mut self, cause: perf::RedrawCause) {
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
    pub(super) fn is_minimized(&self) -> bool {
        self.window
            .as_ref()
            .is_some_and(|w| w.is_minimized() == Some(true))
    }

    pub(super) fn set_display_link_running(&mut self, running: bool) {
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
            .agent_panel
            .motion
            .is_some_and(|(_, at)| at.elapsed() < agent_panel::SIDEBAR_ANIM)
        {
            return true;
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
    pub(super) fn place_traffic_lights(&mut self) {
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
    pub(super) fn schedule_pty_redraw(&mut self) {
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

        if let Some((_, at)) = self.agent_panel.motion {
            if !animations || now.duration_since(at) >= agent_panel::SIDEBAR_ANIM {
                self.agent_panel.motion = None;
                self.sync_terminal_sizes();
                redraw = true;
            } else if use_display_link {
                run_display_link = true;
            } else {
                let next = now + Duration::from_millis(16);
                due = Some(due.map_or(next, |d| d.min(next)));
                redraw = true;
            }
        }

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
                        && self.tabs.get(self.active).is_some_and(|t| {
                            t.cursor.visible
                                && t.ended.is_none()
                                && self.terminal_cursor(t.cursor).1
                        })
                }
                Focus::Find | Focus::Rename | Focus::SettingsSearch => true,
                Focus::AgentPanel => false,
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
