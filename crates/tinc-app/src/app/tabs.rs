//! 标签与分屏窗格生命周期、会话恢复/保存、焦点与需关注窗格跳转。

use super::*;

impl TincApp {
    /// 标记会话状态已变更，延迟防抖后自动写回 `state.json`（防强杀/断电丢失工作区）。
    pub(crate) fn mark_state_dirty(&mut self) {
        if self.is_quick_terminal || self.tabs.is_empty() {
            return;
        }
        self.state_save_due = Some(Instant::now() + STATE_SAVE_DELAY);
    }

    /// 采集当前窗口的会话快照（供多窗口外壳汇总写入 `state.json`）。
    pub(crate) fn snapshot_state(&mut self) -> Option<state::SavedWindow> {
        self.state_save_due = None;
        if self.is_quick_terminal {
            return None;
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
                        output: p.output.clone(),
                    }
                })
                .collect();
            let (layout, pinned) = self
                .split_layouts
                .get(ti)
                .map(|l| (l.root.to_saved(&pane_ids), l.pinned))
                .unwrap_or((None, false));
            saved_tabs.push(state::SavedTab {
                name: tab.name.clone(),
                panes,
                pane_at: tab.pane_at(),
                layout,
                pinned,
            });
        }
        let agent_sidebar_width = ((self.agent_panel.width - agent_panel::DEFAULT_SIDEBAR_WIDTH).abs() > 0.5)
            .then_some(self.agent_panel.width);
        Some(state::SavedWindow {
            window,
            active: self.active.min(saved_tabs.len().saturating_sub(1)),
            agent_sidebar_open: self.agent_panel.open,
            agent_sidebar_width,
            tabs: saved_tabs,
        })
    }

    /// 通知外壳汇总所有窗口状态并写回 `state.json`。
    pub fn save_state(&mut self) {
        self.state_save_due = None;
        if self.is_quick_terminal {
            return;
        }
        (self.save_state_cb)();
    }

    /// 判断第 `index` 个标签是否已固定。
    pub(crate) fn is_tab_pinned(&self, index: usize) -> bool {
        self.split_layouts.get(index).is_some_and(|l| l.pinned)
    }

    /// 返回当前窗口已固定的标签数量（均位于标签栏最左侧）。
    pub(crate) fn pinned_tab_count(&self) -> usize {
        self.split_layouts.iter().filter(|l| l.pinned).count()
    }

    /// 固定或取消固定第 `index` 个标签，并自动归位到固定区/普通区边界（对齐 Winc `03f03ec2`）。
    pub(crate) fn toggle_pin_tab(&mut self, index: usize) {
        if index >= self.tabs.len() || index >= self.split_layouts.len() {
            return;
        }
        let was_pinned = self.split_layouts[index].pinned;
        if !was_pinned {
            let dest = self.pinned_tab_count();
            self.split_layouts[index].pinned = true;
            if dest < index {
                let tab = self.tabs.remove(index);
                self.tabs.insert(dest, tab);
                let layout = self.split_layouts.remove(index);
                self.split_layouts.insert(dest, layout);
                if self.active == index {
                    self.active = dest;
                } else if self.active >= dest && self.active < index {
                    self.active += 1;
                }
            }
        } else {
            let dest = self.pinned_tab_count().saturating_sub(1);
            self.split_layouts[index].pinned = false;
            if index < dest {
                let tab = self.tabs.remove(index);
                self.tabs.insert(dest, tab);
                let layout = self.split_layouts.remove(index);
                self.split_layouts.insert(dest, layout);
                if self.active == index {
                    self.active = dest;
                } else if self.active > index && self.active <= dest {
                    self.active -= 1;
                }
            }
        }
        self.mark_state_dirty();
        self.request_redraw();
    }

    /// 关闭除 `keep_index` 与已固定标签外的所有其他标签。
    pub(crate) fn close_other_tabs(&mut self, keep_index: usize) {
        let mut ids = Vec::new();
        let mut busy = Vec::new();
        for (i, tab) in self.tabs.iter().enumerate() {
            if i == keep_index || self.is_tab_pinned(i) {
                continue;
            }
            ids.extend(tab.panes().map(|p| p.id));
            busy.extend(tab.panes().filter_map(|p| p.busy()));
        }
        if ids.is_empty() {
            return;
        }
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


    pub(super) fn is_pane_in_active_tab(&self, id: u16) -> bool {
        self.tabs
            .get(self.active)
            .is_some_and(|t| t.panes().any(|p| p.id == id))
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
        let had_output = tab.output.is_some();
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
        let output = self.start_pane_output(None);
        let (output_name, record) = match output {
            Some(out) => (Some(out.name), Some(out.record)),
            None => (None, None),
        };
        if let Some(client) = &self.client {
            if had_output {
                client.send(&ToHelper::Record {
                    tab: old_id,
                    save: false,
                });
            }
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
                record,
            });
        }
        let mut fresh = TermTab::new(new_id, size);
        fresh.cwd = cwd;
        fresh.name = name;
        fresh.shell = saved_shell;
        fresh.output = output_name;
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
        self.mark_state_dirty();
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

    pub(super) fn close_pane_by_id(&mut self, id: u16) {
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
        let had_output = self.pane_by_id(id).is_some_and(|p| p.output.is_some());
        if let Some(client) = &self.client {
            if had_output {
                client.send(&ToHelper::Record {
                    tab: id,
                    save: false,
                });
            }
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
    pub(super) fn start_rename(&mut self, index: usize) {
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
    pub(super) fn finish_rename(&mut self, commit: bool) {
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

    /// 在命令块之间跳转（`⌘↑` / `⌘↓`）。
    pub(super) fn jump_block(&mut self, older: bool) {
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

    pub(super) fn restore_session_tabs(&mut self) {
        let Some(saved) = self.restore_state.take() else {
            return;
        };
        if saved.tabs.is_empty() || !self.ready || self.client.is_none() {
            return;
        }
        if !self.is_quick_terminal {
            self.agent_panel.open = saved.agent_sidebar_open;
            if let Some(w) = saved.agent_sidebar_width {
                self.agent_panel.width = w.max(crate::theme::MIN_PANEL_WIDTH);
            }
            self.agent_panel.motion = None;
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
                    let output = self.start_pane_output(saved_pane.output.as_deref());
                    let (output_name, mut replay, record) = match output {
                        Some(out) => (Some(out.name), out.replay, Some(out.record)),
                        None => (None, Vec::new(), None),
                    };
                    if is_active_pane {
                        replay.extend_from_slice(&self.take_welcome_replay_for(id));
                    }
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
                            record,
                        });
                    }
                    let mut pane = TermTab::new(id, size);
                    pane.cwd = cwd;
                    pane.share = saved_pane.share;
                    pane.name = saved_tab.name.clone();
                    pane.output = output_name;
                    panes.push(pane);
                    continue;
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
                let mut layout = saved_tab
                    .layout
                    .as_ref()
                    .and_then(|saved| layout::SplitNode::from_saved(saved, &pane_ids))
                    .map(|root| TabLayout {
                        root,
                        zoomed: None,
                        broadcast: false,
                        pinned: false,
                    })
                    .unwrap_or_else(|| TabLayout::from_horizontal_panes(&shares));
                layout.pinned = saved_tab.pinned;
                let index = self.tabs.len();
                put_group(&mut self.tabs, index, panes, saved_tab.pane_at);
                self.split_layouts.push(layout);
            }
        }
        if !self.tabs.is_empty() {
            self.active = saved.active.min(self.tabs.len() - 1);
            self.sync_terminal_sizes();
            self.mark_state_dirty();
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

    pub(super) fn flush_spawns(&mut self) {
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
                let output = self.start_pane_output(None);
                let (output_name, mut replay, record) = match output {
                    Some(out) => (Some(out.name), out.replay, Some(out.record)),
                    None => (None, Vec::new(), None),
                };
                replay.extend_from_slice(&self.take_welcome_replay_for(id));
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
                        record,
                    });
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
                tab.output = output_name;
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
                continue;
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

    pub(super) fn pane_by_id(&self, id: u16) -> Option<&TermTab> {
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


    pub(super) fn pane_by_id_mut(&mut self, id: u16) -> Option<&mut TermTab> {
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
}
