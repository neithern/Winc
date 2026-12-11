//! 原生菜单栏、右键上下文菜单及字体/Shell/SSH 弹出菜单处理。

use super::*;

impl TincApp {
    /// 执行顶部菜单栏或右键菜单触发的命令。
    pub fn execute_menu_command(&mut self, cmd: MenuCommand) {
        match cmd {
            MenuCommand::Settings => {
                if self.settings.open {
                    self.close_settings();
                } else {
                    self.dismiss_tooltip();
                    self.settings.open(&self.hc_config);
                    self.hc_available = self.settings.hc_bin_path.is_some();
                }
                self.request_redraw();
            }
            MenuCommand::Shortcuts => {
                self.dismiss_tooltip();
                self.settings.page = settings::Page::Shortcuts;
                self.settings.open(&self.hc_config);
                self.hc_available = self.settings.hc_bin_path.is_some();
                self.request_redraw();
            }
            MenuCommand::About => {
                self.dismiss_tooltip();
                self.settings.search.set_text("");
                self.settings.page = settings::Page::About;
                self.settings.open(&self.hc_config);
                self.hc_available = self.settings.hc_bin_path.is_some();
                self.request_redraw();
            }
            MenuCommand::NewTab => self.new_tab(self.active_cwd()),
            MenuCommand::NewTabWithShell(idx) => {
                if let Some(choice) = self.shells.get(idx).cloned() {
                    let cwd = self.active_cwd();
                    self.new_tab_with_shell(cwd, Some((choice.program, choice.args)));
                }
            }
            MenuCommand::NewWindow => (self.open_window)(),
            MenuCommand::SplitRight => self.split_active_tab(),
            MenuCommand::SplitDown => self.split_active_tab_down(),
            MenuCommand::ToggleZoomPane => self.toggle_zoom_pane(),
            MenuCommand::ToggleBroadcastInput => self.toggle_broadcast_input(),
            MenuCommand::ToggleQuickTerminal => {}
            MenuCommand::ToggleAgentPanel => self.toggle_agent_panel(),
            MenuCommand::ToggleLockPane => self.toggle_lock_active_pane(),
            MenuCommand::SendToAgent => self.send_to_agent_auto(),
            MenuCommand::ClosePane => self.close_active_pane(),
            MenuCommand::CloseWindow => self.request_close_window(),
            MenuCommand::Copy => match self.focus {
                Focus::SettingsSearch => {
                    if let Some(cb) = &mut self.clipboard
                        && !self.settings.search.selected_text().is_empty()
                    {
                        let _ = cb.set_text(self.settings.search.selected_text().to_owned());
                    }
                }
                Focus::Rename => {
                    if let (Some((_, field)), Some(cb)) = (&self.rename, &mut self.clipboard)
                        && !field.selected_text().is_empty()
                    {
                        let _ = cb.set_text(field.selected_text().to_owned());
                    }
                }
                Focus::Find => {
                    if let (Some(find), Some(cb)) = (&self.find, &mut self.clipboard)
                        && !find.field.selected_text().is_empty()
                    {
                        let _ = cb.set_text(find.field.selected_text().to_owned());
                    }
                }
                Focus::AgentPanel => {
                    if let Some(cb) = &mut self.clipboard
                        && !self.agent_panel.reply.selected_text().is_empty()
                    {
                        let _ = cb.set_text(self.agent_panel.reply.selected_text().to_owned());
                    }
                }
                Focus::Terminal => self.copy_selection(),
            },
            MenuCommand::Paste => match self.focus {
                Focus::SettingsSearch => {
                    if let Some(text) = self.clipboard.as_mut().and_then(|cb| cb.get_text().ok()) {
                        self.settings.search.insert(&text);
                        self.settings.scroll = 0.0;
                        self.request_redraw();
                    }
                }
                Focus::Rename => {
                    if let (Some((_, field)), Some(text)) = (
                        &mut self.rename,
                        self.clipboard.as_mut().and_then(|cb| cb.get_text().ok()),
                    ) {
                        field.insert(&text);
                        self.request_redraw();
                    }
                }
                Focus::Find => {
                    let mut changed = false;
                    if let (Some(find), Some(text)) = (
                        &mut self.find,
                        self.clipboard.as_mut().and_then(|cb| cb.get_text().ok()),
                    ) {
                        find.field.insert(&text);
                        changed = true;
                    }
                    if changed {
                        self.recompute_find();
                        self.request_redraw();
                    }
                }
                Focus::AgentPanel => {
                    if let Some(text) = self.clipboard.as_mut().and_then(|cb| cb.get_text().ok()) {
                        self.agent_panel.reply.insert(&text);
                        self.request_redraw();
                    }
                }
                Focus::Terminal => self.paste_clipboard(),
            },
            MenuCommand::SelectAll => match self.focus {
                Focus::SettingsSearch => {
                    self.settings.search.select_all();
                    self.request_redraw();
                }
                Focus::Rename => {
                    if let Some((_, field)) = &mut self.rename {
                        field.select_all();
                        self.request_redraw();
                    }
                }
                Focus::Find => {
                    if let Some(find) = &mut self.find {
                        find.field.select_all();
                        self.request_redraw();
                    }
                }
                Focus::AgentPanel => {
                    self.agent_panel.reply.select_all();
                    self.request_redraw();
                }
                Focus::Terminal => {
                    self.rect_select = None;
                    if let Some(tab) = self.tabs.get_mut(self.active) {
                        tab.select_all();
                        self.request_redraw();
                    }
                }
            },
            MenuCommand::Find => self.open_find(),
            MenuCommand::Clear => {
                if let (Some(client), Some(tab)) = (&self.client, self.tabs.get(self.active)) {
                    client.send(&ToHelper::Clear { tab: tab.id });
                }
            }
            MenuCommand::ZoomIn => self.step_zoom(Some(true)),
            MenuCommand::ZoomOut => self.step_zoom(Some(false)),
            MenuCommand::ZoomReset => self.step_zoom(None),
            MenuCommand::PrevTab => self.cycle_tab(false),
            MenuCommand::NextTab => self.cycle_tab(true),
            MenuCommand::PrevPane => self.cycle_pane(false),
            MenuCommand::NextPane => self.cycle_pane(true),
            MenuCommand::FocusPaneLeft => self.focus_pane_dir(PaneDir::Left),
            MenuCommand::FocusPaneRight => self.focus_pane_dir(PaneDir::Right),
            MenuCommand::FocusPaneUp => self.focus_pane_dir(PaneDir::Up),
            MenuCommand::FocusPaneDown => self.focus_pane_dir(PaneDir::Down),
            MenuCommand::NextAttention => {
                let _ = self.jump_next_attention();
            }
            MenuCommand::PrevBlock => self.jump_block(true),
            MenuCommand::NextBlock => self.jump_block(false),
            MenuCommand::FoldOutput => self.fold_active_block(true),
            MenuCommand::UnfoldOutput => self.fold_active_block(false),
            MenuCommand::RenameTab(i) => self.start_rename(i),
            MenuCommand::CloseTab(i) => self.close_tab(i),
            MenuCommand::CopyCommand(id) => self.copy_block_command(id),
            MenuCommand::CopyOutput(id) => self.copy_block_output(id),
            MenuCommand::RerunCommand(id) => self.rerun_block_command(id),
            MenuCommand::SendBlockToAgent(id) => self.send_block_to_agent(id),
            MenuCommand::UiFontDefault => self.apply_ui_font(None),
            MenuCommand::UiFont(i) => {
                if let Some(family) = cpui_render::installed_fonts().get(i) {
                    let next = settings::choose_primary_font(
                        self.config.ui_font.as_deref(),
                        &family.name,
                    );
                    self.apply_ui_font(Some(next));
                }
            }
            MenuCommand::UiFallbackFont(i) => {
                if let Some(family) = cpui_render::installed_fonts().get(i)
                    && let Some(next) = settings::toggle_fallback_font(
                        self.config.ui_font.as_deref(),
                        &family.name,
                    )
                {
                    self.apply_ui_font(Some(next));
                }
            }
            MenuCommand::TermFontDefault => self.apply_term_font(None),
            MenuCommand::TermFont(i) => {
                if let Some(family) = cpui_render::installed_fonts().get(i) {
                    let next = settings::choose_primary_font(
                        self.config.terminal_font.as_deref(),
                        &family.name,
                    );
                    self.apply_term_font(Some(next));
                }
            }
            MenuCommand::TermFallbackFont(i) => {
                if let Some(family) = cpui_render::installed_fonts().get(i)
                    && let Some(next) = settings::toggle_fallback_font(
                        self.config.terminal_font.as_deref(),
                        &family.name,
                    )
                {
                    self.apply_term_font(Some(next));
                }
            }
            MenuCommand::DefaultShellSystem => {
                self.config.terminal_shell = None;
                self.save_config();
            }
            MenuCommand::DefaultShell(i) => {
                if let Some(choice) = self.shells.get(i) {
                    self.config.terminal_shell = Some(settings::format_shell_command(choice));
                    self.save_config();
                }
            }
            MenuCommand::StartFolderDefault => {
                self.config.terminal_start_folder = None;
                self.save_config();
            }
            MenuCommand::StartFolderChoose => self.choose_start_folder(),
            MenuCommand::AttachHcMenu => self.open_hc_attach_picker(None),
            MenuCommand::AttachHcTerminal(i) => {
                if let Some(item) = self.hc_live_cache.get(i).cloned() {
                    self.attach_hc_terminal(item.address, item.cwd);
                }
            }
            MenuCommand::CopyHcAddress(i) => self.copy_tab_hc_address(i),
            MenuCommand::RemoteHcMachinesMenu => self.open_hc_machines_picker(None),
            MenuCommand::NewHcTabOnMachine(i) => {
                if let Some(machine) = self.hc_machines_cache.get(i).cloned() {
                    self.new_hc_tab_on_machine(machine.name);
                }
            }
            MenuCommand::ConnectSshHost(i) => {
                if let Some(host) = self.ssh_hosts_cache.get(i).cloned() {
                    self.connect_ssh_host(host);
                }
            }
        }
    }

    /// 在新标签中连接到本机 `~/.ssh/config` 中的指定 SSH 主机。
    pub(super) fn connect_ssh_host(&mut self, host: String) {
        if self.use_hc_backend() {
            self.open_hc_ssh_url(SshUrlSpec {
                target: host.clone(),
                host_name: host.clone(),
                cwd: String::new(),
                ssh_args: vec![host],
            });
        } else {
            self.new_tab_with_shell(Vec::new(), Some(("ssh".to_owned(), vec![host])));
        }
    }

    pub(super) fn apply_ui_font(&mut self, value: Option<String>) {
        if configured_fonts(&value)
            .into_iter()
            .any(|spec| spec.check().is_err())
        {
            return;
        }
        self.config.ui_font = value;
        self.save_config();
    }

    pub(super) fn apply_term_font(&mut self, value: Option<String>) {
        if configured_fonts(&value)
            .into_iter()
            .any(|spec| spec.check().is_err())
        {
            return;
        }
        self.config.terminal_font = value;
        self.save_config();
    }

    #[cfg(target_os = "macos")]
    pub(super) fn choose_start_folder(&mut self) {
        let current = self
            .config
            .terminal_start_folder
            .as_deref()
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .map(PathBuf::from);
        if let Some(path) = crate::macos::pick_folder(current.as_deref()) {
            self.config.terminal_start_folder = Some(path.to_string_lossy().into_owned());
            self.save_config();
        }
    }

    #[cfg(not(target_os = "macos"))]
    pub(super) fn choose_start_folder(&mut self) {}

    #[cfg(target_os = "macos")]
    pub(super) fn show_ui_font_menu(&mut self) {
        let Some(window) = self.window.clone() else {
            return;
        };
        let Some(rect) = self.settings.rect_of(settings::Hit::UiFontMenu) else {
            return;
        };
        let entries = settings::ui_font_menu_entries(self.config.ui_font.as_deref());
        crate::macos::popup_menu(&window, rect.x, rect.bottom() + 9.0, &entries);
    }

    #[cfg(not(target_os = "macos"))]
    pub(super) fn show_ui_font_menu(&mut self) {}

    #[cfg(target_os = "macos")]
    pub(super) fn show_term_font_menu(&mut self) {
        let Some(window) = self.window.clone() else {
            return;
        };
        let Some(rect) = self.settings.rect_of(settings::Hit::TermFontMenu) else {
            return;
        };
        let entries = settings::term_font_menu_entries(self.config.terminal_font.as_deref());
        crate::macos::popup_menu(&window, rect.x, rect.bottom() + 9.0, &entries);
    }

    #[cfg(not(target_os = "macos"))]
    pub(super) fn show_term_font_menu(&mut self) {}

    #[cfg(target_os = "macos")]
    pub(super) fn show_default_shell_menu(&mut self) {
        let Some(window) = self.window.clone() else {
            return;
        };
        let Some(rect) = self.settings.rect_of(settings::Hit::DefaultShellMenu) else {
            return;
        };
        let entries =
            settings::default_shell_menu_entries(&self.shells, self.config.terminal_shell.as_deref());
        crate::macos::popup_menu(&window, rect.x, rect.bottom() + 9.0, &entries);
    }

    #[cfg(not(target_os = "macos"))]
    pub(super) fn show_default_shell_menu(&mut self) {}

    #[cfg(target_os = "macos")]
    pub(super) fn show_start_folder_menu(&mut self) {
        let Some(window) = self.window.clone() else {
            return;
        };
        let Some(rect) = self.settings.rect_of(settings::Hit::StartFolderMenu) else {
            return;
        };
        let entries =
            settings::start_folder_menu_entries(self.config.terminal_start_folder.as_deref());
        crate::macos::popup_menu(&window, rect.x, rect.bottom() + 9.0, &entries);
    }

    #[cfg(not(target_os = "macos"))]
    pub(super) fn show_start_folder_menu(&mut self) {}

    #[cfg(target_os = "macos")]
    pub(super) fn show_connect_menu(&mut self, x: f32, y: f32) {
        use crate::menu::ContextItem;
        let Some(window) = self.window.clone() else {
            return;
        };
        self.ssh_hosts_cache = local_ssh_hosts();
        let mut items: Vec<Option<ContextItem>> = self
            .ssh_hosts_cache
            .iter()
            .enumerate()
            .map(|(i, host)| {
                Some(ContextItem {
                    title: Cow::Owned(host.clone()),
                    command: MenuCommand::ConnectSshHost(i),
                    enabled: true,
                })
            })
            .collect();
        if items.is_empty() {
            items.push(Some(ContextItem {
                title: Cow::Borrowed("未在 ~/.ssh/config 中找到 SSH 主机"),
                command: MenuCommand::NewTab,
                enabled: false,
            }));
        }
        if self.hc_available {
            items.push(None);
            items.push(Some(ContextItem {
                title: Cow::Borrowed("附加 herdr-core 终端…"),
                command: MenuCommand::AttachHcMenu,
                enabled: true,
            }));
            items.push(Some(ContextItem {
                title: Cow::Borrowed("远程 herdr-core 机器…"),
                command: MenuCommand::RemoteHcMachinesMenu,
                enabled: true,
            }));
        }
        crate::macos::popup_context_menu(&window, x, y, &items);
    }

    #[cfg(not(target_os = "macos"))]
    pub(super) fn show_connect_menu(&mut self, _x: f32, _y: f32) {}

    #[cfg(target_os = "macos")]
    pub(super) fn show_context_menu(&mut self, x: f32, y: f32) {
        use crate::menu::ContextItem;
        let Some(window) = self.window.clone() else {
            return;
        };
        if let Some(&(_, HeaderHit::Tab(i))) =
            self.header_hits.iter().find(|(r, _)| r.contains(x, y))
        {
            self.activate_tab(i);
            let has_hc_addr = self
                .tabs
                .get(i)
                .and_then(|t| self.tab_hc_address(t))
                .is_some();
            let mut items = vec![
                Some(ContextItem {
                    title: Cow::Borrowed("重命名标签"),
                    command: MenuCommand::RenameTab(i),
                    enabled: true,
                }),
                Some(ContextItem {
                    title: Cow::Borrowed("向右拆分"),
                    command: MenuCommand::SplitRight,
                    enabled: true,
                }),
                Some(ContextItem {
                    title: Cow::Borrowed("向下拆分"),
                    command: MenuCommand::SplitDown,
                    enabled: true,
                }),
            ];
            if has_hc_addr {
                items.push(Some(ContextItem {
                    title: Cow::Borrowed("复制 herdr-core 地址"),
                    command: MenuCommand::CopyHcAddress(i),
                    enabled: true,
                }));
            }
            items.push(None);
            items.push(Some(ContextItem {
                title: Cow::Borrowed("关闭标签"),
                command: MenuCommand::CloseTab(i),
                enabled: true,
            }));
            crate::macos::popup_context_menu(&window, x, y, &items);
            return;
        }
        if y < TOP_BAR {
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
        let has_selection = self
            .tabs
            .get(self.active)
            .is_some_and(|t| self.has_selection_for(t));
        let block_info = self.point_at(x, y).and_then(|pt| {
            let tab = self.tabs.get(self.active)?;
            let idx = tab.block_at(pt.line)?;
            let b = tab.blocks.get(idx)?;
            let has_cmd = !b.text.trim().is_empty();
            let has_out = b.output.is_some_and(|o| tab.block_end(b) > o);
            Some((b.id, has_cmd, has_out))
        });
        let mut items: Vec<Option<ContextItem>> = vec![
            Some(ContextItem {
                title: Cow::Borrowed("复制"),
                command: MenuCommand::Copy,
                enabled: has_selection,
            }),
            Some(ContextItem {
                title: Cow::Borrowed("粘贴"),
                command: MenuCommand::Paste,
                enabled: true,
            }),
            Some(ContextItem {
                title: Cow::Borrowed("全选"),
                command: MenuCommand::SelectAll,
                enabled: true,
            }),
        ];
        if has_selection {
            items.push(Some(ContextItem {
                title: Cow::Borrowed("发送选区给 Agent"),
                command: MenuCommand::SendToAgent,
                enabled: true,
            }));
        }
        if let Some((block_id, has_cmd, has_out)) = block_info {
            items.push(None);
            items.push(Some(ContextItem {
                title: Cow::Borrowed("复制命令"),
                command: MenuCommand::CopyCommand(block_id),
                enabled: has_cmd,
            }));
            items.push(Some(ContextItem {
                title: Cow::Borrowed("复制输出"),
                command: MenuCommand::CopyOutput(block_id),
                enabled: has_out,
            }));
            items.push(Some(ContextItem {
                title: Cow::Borrowed("重新运行"),
                command: MenuCommand::RerunCommand(block_id),
                enabled: has_cmd,
            }));
            items.push(Some(ContextItem {
                title: Cow::Borrowed("发送命令与输出给 Agent"),
                command: MenuCommand::SendBlockToAgent(block_id),
                enabled: has_cmd || has_out,
            }));
        }
        let pane_count = self.tabs.get(self.active).map_or(0, |t| t.pane_count());
        let zoomed = self.active_tab_zoomed().is_some();
        let broadcasting = self.active_tab_broadcast().is_some();
        items.push(None);
        items.push(Some(ContextItem {
            title: Cow::Borrowed("向右拆分"),
            command: MenuCommand::SplitRight,
            enabled: true,
        }));
        items.push(Some(ContextItem {
            title: Cow::Borrowed("向下拆分"),
            command: MenuCommand::SplitDown,
            enabled: true,
        }));
        if pane_count > 1 {
            items.push(Some(ContextItem {
                title: Cow::Borrowed(if zoomed { "还原窗格" } else { "放大窗格" }),
                command: MenuCommand::ToggleZoomPane,
                enabled: true,
            }));
            items.push(Some(ContextItem {
                title: Cow::Borrowed(if broadcasting {
                    "停止广播输入"
                } else {
                    "广播输入到所有窗格"
                }),
                command: MenuCommand::ToggleBroadcastInput,
                enabled: true,
            }));
        }
        let locked = self.active_pane_locked();
        items.push(Some(ContextItem {
            title: Cow::Borrowed(if locked {
                "解锁窗格（允许外部写入）"
            } else {
                "锁定窗格（拒绝外部写入）"
            }),
            command: MenuCommand::ToggleLockPane,
            enabled: true,
        }));
        items.extend([
            Some(ContextItem {
                title: Cow::Borrowed("查找…"),
                command: MenuCommand::Find,
                enabled: true,
            }),
            Some(ContextItem {
                title: Cow::Borrowed("清屏"),
                command: MenuCommand::Clear,
                enabled: true,
            }),
        ]);
        crate::macos::popup_context_menu(&window, x, y, &items);
    }

    #[cfg(not(target_os = "macos"))]
    pub(super) fn show_context_menu(&mut self, _x: f32, _y: f32) {}
}
