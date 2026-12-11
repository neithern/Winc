//! `herdr-core`（`hc`）后端接入、远端机器/会话选择器与 `ssh://` 打开逻辑。

use crate::i18n::{is_en, tr};
use super::*;

impl TincApp {
    /// 判断新建终端是否应走 `herdr-core` 后端。
    pub(super) fn use_hc_backend(&mut self) -> bool {
        if self.hc_config.backend != hc::TerminalBackend::HerdrCore {
            return false;
        }
        self.hc_available = hc::is_available(&self.hc_config);
        self.hc_available
    }

    /// 在现有窗格内通过 `winc-pty` 启动 `hc attach`。
    pub(super) fn spawn_hc_attach(&mut self, pane_id: u16, addr: &str, with_history: bool) -> bool {
        let Some(hc_bin) = hc::resolve_hc_bin(&self.hc_config) else {
            return false;
        };
        if self.client.is_none() {
            return false;
        }
        let scrollback = self.config.terminal_scrollback.unwrap_or(SCROLLBACK);
        let size = self
            .pane_by_id(pane_id)
            .map_or_else(|| self.default_grid_size(), |p| p.size);
        let mut env = local_env(&self.config, self.window_key, pane_id);
        for kv in &self.hc_config.env {
            if let Some((k, v)) = kv.split_once('=') {
                env.push((k.as_bytes().to_vec(), v.as_bytes().to_vec()));
            }
        }
        let args: Vec<Vec<u8>> = hc::attach_args(addr, with_history)
            .into_iter()
            .map(String::into_bytes)
            .collect();
        let replay = self.take_welcome_replay_for(pane_id);
        if let Some(client) = &self.client {
            client.send(&ToHelper::Spawn {
                tab: pane_id,
                program: Some(hc_bin.into_bytes()),
                args,
                login: false,
                cwd: Vec::new(),
                env,
                scrollback,
                size,
                integration: None,
                banner: Vec::new(),
                replay,
                record: None,
            });
        }
        true
    }

    /// 当 `herdr-core` 启动或恢复失败时，在原窗格平滑回退为本地 Shell。
    pub(super) fn spawn_local_fallback(&mut self, pane_id: u16, cwd: Vec<u8>) {
        let scrollback = self.config.terminal_scrollback.unwrap_or(SCROLLBACK);
        let integration = integration_dir(&self.config);
        let (program, args) = self.spawn_shell(None);
        let env = local_env(&self.config, self.window_key, pane_id);
        let size = self
            .pane_by_id(pane_id)
            .map_or_else(|| self.default_grid_size(), |p| p.size);
        let replay = self.take_welcome_replay_for(pane_id);
        if let Some(client) = &self.client {
            client.send(&ToHelper::Spawn {
                tab: pane_id,
                program,
                args,
                login: !cfg!(windows),
                cwd,
                env,
                scrollback,
                size,
                integration,
                banner: Vec::new(),
                replay,
                record: None,
            });
        }
    }

    /// 消费后台 `hc` 线程回传的事件，完成 attach、恢复、重连或回退。
    pub(super) fn poll_hc_events(&mut self) -> bool {
        let mut changed = false;
        while let Ok(ev) = self.hc_rx.try_recv() {
            changed = true;
            match ev {
                hc::HcEvent::Started { pane_id, result } => {
                    if !self.ipc_has_pane(pane_id) {
                        if let Ok(addr) = result {
                            hc::spawn_kill(self.hc_config.clone(), addr);
                        }
                        self.hc_panes.remove(&pane_id);
                        continue;
                    }
                    match result {
                        Ok(addr) => {
                            let pending = if let Some(hp) = self.hc_panes.get_mut(&pane_id) {
                                hp.addr = addr.clone();
                                hp.starting = false;
                                hp.lost = false;
                                hp.attached_at = Instant::now();
                                std::mem::take(&mut hp.pending_input)
                            } else {
                                Vec::new()
                            };
                            if !self.spawn_hc_attach(pane_id, &addr, false) {
                                self.hc_panes.remove(&pane_id);
                                let cwd = self
                                    .pane_by_id(pane_id)
                                    .map(|p| p.cwd.clone())
                                    .unwrap_or_default();
                                self.spawn_local_fallback(pane_id, cwd);
                            } else if !pending.is_empty() {
                                self.send_input_to_pane(pane_id, pending);
                            }
                            self.sync_terminal_sizes();
                        }
                        Err(msg) => {
                            let removed = self.hc_panes.remove(&pane_id);
                            let pending = removed
                                .as_ref()
                                .map(|hp| hp.pending_input.clone())
                                .unwrap_or_default();
                            let fallback_ssh = removed.and_then(|hp| hp.fallback_ssh);
                            if let Some(ssh_args) = fallback_ssh {
                                self.error = Some(if is_en() { format!("herdr-core remote launch failed; fell back to local ssh: {msg}") } else { format!("herdr-core 远端启动失败，已回退本地 ssh：{msg}") });
                                let (launch_args, control_path) =
                                    paste::ssh_args_with_control(&ssh_args);
                                let display_host = ssh_args
                                    .iter()
                                    .rev()
                                    .find(|a| !a.starts_with('-'))
                                    .cloned()
                                    .unwrap_or_else(|| "remote".to_owned());
                                self.pane_ssh.insert(
                                    pane_id,
                                    paste::SshSession {
                                        ssh_args,
                                        display_host,
                                        control_path,
                                    },
                                );
                                let scrollback =
                                    self.config.terminal_scrollback.unwrap_or(SCROLLBACK);
                                let size = self
                                    .pane_by_id(pane_id)
                                    .map_or_else(|| self.default_grid_size(), |p| p.size);
                                let env = local_env(&self.config, self.window_key, pane_id);
                                let args =
                                    launch_args.into_iter().map(String::into_bytes).collect();
                                if let Some(client) = &self.client {
                                    client.send(&ToHelper::Spawn {
                                        tab: pane_id,
                                        program: Some(b"ssh".to_vec()),
                                        args,
                                        login: false,
                                        cwd: Vec::new(),
                                        env,
                                        scrollback,
                                        size,
                                        integration: None,
                                        banner: Vec::new(),
                                        replay: Vec::new(),
                                        record: None,
                                    });
                                }
                            } else {
                                self.error = Some(if is_en() { format!("herdr-core launch failed; fell back to local terminal: {msg}") } else { format!("herdr-core 启动失败，已回退本地终端：{msg}") });
                                let cwd = self
                                    .pane_by_id(pane_id)
                                    .map(|p| p.cwd.clone())
                                    .unwrap_or_default();
                                self.spawn_local_fallback(pane_id, cwd);
                            }
                            if !pending.is_empty() {
                                self.send_input_to_pane(pane_id, pending);
                            }
                        }
                    }
                }
                hc::HcEvent::Restored {
                    pane_id,
                    addr,
                    cwd,
                    alive,
                    missing_space,
                } => {
                    if !self.ipc_has_pane(pane_id) {
                        self.hc_panes.remove(&pane_id);
                        continue;
                    }
                    if let Some(pane) = self.pane_by_id_mut(pane_id) {
                        pane.cwd = cwd.clone().into_bytes();
                    }
                    if alive {
                        if missing_space && self.hc_config.show_in_herdr {
                            hc::spawn_ensure_space_label(
                                self.hc_config.clone(),
                                addr.clone(),
                                cwd.clone(),
                            );
                        }
                        let pending = if let Some(hp) = self.hc_panes.get_mut(&pane_id) {
                            hp.starting = false;
                            hp.lost = false;
                            hp.attached_at = Instant::now();
                            std::mem::take(&mut hp.pending_input)
                        } else {
                            Vec::new()
                        };
                        if !self.spawn_hc_attach(pane_id, &addr, true) {
                            self.hc_panes.remove(&pane_id);
                            self.spawn_local_fallback(pane_id, cwd.into_bytes());
                        } else if !pending.is_empty() {
                            self.send_input_to_pane(pane_id, pending);
                        }
                        self.sync_terminal_sizes();
                    } else {
                        // 原终端已结束：若仍启用 hc 则新起一个，否则回退本地 shell。
                        let pending = self
                            .hc_panes
                            .remove(&pane_id)
                            .map(|hp| hp.pending_input)
                            .unwrap_or_default();
                        if self.use_hc_backend() {
                            let mut hp = hc::HcPane::starting(hc::HcMode::Owned);
                            hp.pending_input = pending;
                            self.hc_panes.insert(pane_id, hp);
                            hc::spawn_start(
                                self.hc_config.clone(),
                                pane_id,
                                cwd,
                                None,
                                self.window_key,
                                self.hc_tx.clone(),
                                Arc::clone(&self.wake),
                            );
                        } else {
                            self.spawn_local_fallback(pane_id, cwd.into_bytes());
                            if !pending.is_empty() {
                                self.send_input_to_pane(pane_id, pending);
                            }
                        }
                    }
                }
                hc::HcEvent::ExitChecked { pane_id, check } => {
                    let Some((addr, quick)) = self
                        .hc_panes
                        .get(&pane_id)
                        .map(|hp| (hp.addr.clone(), hp.attached_at.elapsed() < hc::QUICK_EXIT_GUARD))
                    else {
                        continue;
                    };
                    if !self.ipc_has_pane(pane_id) {
                        self.hc_panes.remove(&pane_id);
                        continue;
                    }
                    match check {
                        hc::HcExitCheck::Live if quick => {
                            self.error = Some(if is_en() { format!("Failed to reattach herdr-core terminal {addr}") } else { format!("重新附加 herdr-core 终端 {addr} 失败") });
                            self.hc_panes.remove(&pane_id);
                            self.close_pane_by_id(pane_id);
                        }
                        hc::HcExitCheck::Live => {
                            if let Some(hp) = self.hc_panes.get_mut(&pane_id) {
                                hp.lost = false;
                                hp.attached_at = Instant::now();
                            }
                            if let Some(tab) = self.pane_by_id_mut(pane_id) {
                                tab.ended = None;
                            }
                            if let Some(client) = &self.client {
                                client.send(&ToHelper::Close { tab: pane_id });
                            }
                            let _ = self.spawn_hc_attach(pane_id, &addr, true);
                            self.sync_terminal_sizes();
                        }
                        hc::HcExitCheck::Unreachable(msg) => {
                            if let Some(hp) = self.hc_panes.get_mut(&pane_id) {
                                hp.lost = true;
                            }
                            self.error = Some(if is_en() { format!("Waiting for herdr-core reconnect ({addr}): {msg}") } else { format!("等待 herdr-core 重连（{addr}）：{msg}") });
                            hc::spawn_check_exit(
                                self.hc_config.clone(),
                                pane_id,
                                addr,
                                Some(hc::RETRY_INTERVAL),
                                self.hc_tx.clone(),
                                Arc::clone(&self.wake),
                            );
                        }
                        hc::HcExitCheck::Gone => {
                            self.hc_panes.remove(&pane_id);
                            self.close_pane_by_id(pane_id);
                        }
                    }
                }
                hc::HcEvent::LiveListed { anchor, result } => match result {
                    Ok(items) => {
                        self.hc_live_cache = items;
                        self.show_hc_attach_menu(anchor);
                    }
                    Err(msg) => {
                        self.error = Some(if is_en() { format!("Failed to list herdr-core terminals: {msg}") } else { format!("获取 herdr-core 终端列表失败：{msg}") });
                    }
                },
                hc::HcEvent::MachinesListed { anchor, result } => match result {
                    Ok(machines) => {
                        self.hc_machines_cache = machines;
                        self.show_hc_machines_menu(anchor);
                    }
                    Err(msg) => {
                        self.error = Some(if is_en() { format!("Failed to list herdr-core remote machines: {msg}") } else { format!("获取 herdr-core 远程机器列表失败：{msg}") });
                    }
                },
                hc::HcEvent::Installed { result } => {
                    self.settings.hc_installing = false;
                    self.settings.refresh_hc_status(&self.hc_config, false);
                    self.hc_available = self.settings.hc_bin_path.is_some();
                    self.settings.hc_install_notice = Some(match result {
                        Ok(dir) => (if is_en() { format!("Installed to {dir}; applies to new terminals") } else { format!("已安装至 {dir}，新建终端将自动生效") }, false),
                        Err(err) => (if is_en() { format!("Installation failed: {err}") } else { format!("安装失败：{err}") }, true),
                    });
                }
            }
        }
        changed
    }

    /// 处理 `hc attach` 子进程退出：后台复查目标终端存活状态决定重连或关闭。
    pub(super) fn on_hc_attach_exited(&mut self, pane_id: u16) {
        let Some(addr) = self.hc_panes.get(&pane_id).map(|hp| hp.addr.clone()) else {
            return;
        };
        hc::spawn_check_exit(
            self.hc_config.clone(),
            pane_id,
            addr,
            None,
            self.hc_tx.clone(),
            Arc::clone(&self.wake),
        );
    }

    /// 向指定窗格发送原始输入字节（用于重放 `hc` 启动期缓存的抢跑输入）。
    pub(super) fn send_input_to_pane(&mut self, pane_id: u16, bytes: Vec<u8>) {
        let Some(client) = &self.client else {
            return;
        };
        if bytes.is_empty() {
            return;
        }
        let mut rest = bytes.len() as u64;
        for chunk in bytes.chunks(INPUT_CHUNK) {
            rest -= chunk.len() as u64;
            client.send(&ToHelper::Input {
                tab: pane_id,
                bytes: chunk.to_vec(),
                rest,
            });
        }
    }

    /// 返回标签页内最紧要的 `herdr-core` 状态徽章（优先级：断线 > 启动中 > 外部附加 > 保活托管）。
    pub(crate) fn tab_hc_badge(&self, tab: &TermTab) -> Option<hc::HcBadge> {
        let mut best: Option<hc::HcBadge> = None;
        let rank = |b: hc::HcBadge| match b {
            hc::HcBadge::Lost => 4u8,
            hc::HcBadge::Starting => 3,
            hc::HcBadge::Attached => 2,
            hc::HcBadge::Kept => 1,
        };
        for pane in tab.panes() {
            let Some(hp) = self.hc_panes.get(&pane.id) else {
                continue;
            };
            let badge = if hp.lost {
                hc::HcBadge::Lost
            } else if hp.starting {
                hc::HcBadge::Starting
            } else if hp.mode == hc::HcMode::Attached {
                hc::HcBadge::Attached
            } else {
                hc::HcBadge::Kept
            };
            if best.is_none_or(|cur| rank(badge) > rank(cur)) {
                best = Some(badge);
            }
        }
        best
    }

    /// 返回指定标签当前窗格（或首个托管窗格）的非空 `herdr-core` 地址。
    pub(super) fn tab_hc_address(&self, tab: &TermTab) -> Option<&str> {
        if let Some(hp) = self.hc_panes.get(&tab.id)
            && !hp.addr.is_empty()
        {
            return Some(hp.addr.as_str());
        }
        tab.panes().find_map(|p| {
            self.hc_panes
                .get(&p.id)
                .map(|hp| hp.addr.as_str())
                .filter(|a| !a.is_empty())
        })
    }

    /// 复制指定标签的 `herdr-core` 终端地址到系统剪贴板。
    pub(super) fn copy_tab_hc_address(&mut self, tab_idx: usize) {
        let Some(addr) = self
            .tabs
            .get(tab_idx)
            .and_then(|tab| self.tab_hc_address(tab))
            .map(str::to_owned)
        else {
            return;
        };
        if let Some(cb) = &mut self.clipboard {
            let _ = cb.set_text(addr);
        }
    }

    /// 异步查询 `hc ls --json` 并在完成后弹出可附加终端菜单。
    pub(super) fn open_hc_attach_picker(&mut self, anchor: Option<(f32, f32)>) {
        self.hc_available = hc::is_available(&self.hc_config);
        if !self.hc_available {
            self.error = Some(
                tr("未找到 hc（herdr-core）可执行文件，请先安装或在 hc.json 中配置路径", "hc (herdr-core) binary not found; install it or set its path in hc.json").to_owned(),
            );
            self.request_redraw();
            return;
        }
        hc::spawn_list_live(
            self.hc_config.clone(),
            anchor,
            self.hc_tx.clone(),
            Arc::clone(&self.wake),
        );
    }

    #[cfg(target_os = "macos")]
    pub(super) fn show_hc_attach_menu(&mut self, anchor: Option<(f32, f32)>) {
        use crate::menu::PopupEntry;
        let Some(window) = self.window.clone() else {
            return;
        };
        let (x, y) = anchor.unwrap_or_else(|| {
            let (mx, my) = self.mouse;
            if mx > 0.0 && my > 0.0 && mx < self.window_size.0 && my < self.window_size.1 {
                (mx, my)
            } else {
                (self.tab_left_inset().max(16.0), TOP_BAR)
            }
        });
        let home = std::env::var("HOME").ok().filter(|h| !h.is_empty());
        let short_cwd = |cwd: &str| -> String {
            if let Some(h) = home.as_deref()
                && let Some(rest) = cwd.strip_prefix(h)
            {
                if rest.is_empty() {
                    return "~".to_owned();
                }
                if rest.starts_with('/') {
                    return format!("~{rest}");
                }
            }
            cwd.to_owned()
        };
        let mut entries: Vec<PopupEntry> = Vec::new();
        if self.hc_live_cache.is_empty() {
            entries.push(PopupEntry::Item {
                title: Cow::Borrowed(tr("当前没有运行中的 herdr-core 终端", "No running herdr-core terminals")),
                command: MenuCommand::AttachHcMenu,
                enabled: false,
                checked: false,
            });
        } else {
            for (i, item) in self.hc_live_cache.iter().enumerate() {
                let attached = self.hc_panes.values().any(|hp| hp.addr == item.address);
                let label = match (item.name.is_empty(), item.cwd.is_empty()) {
                    (false, false) => {
                        format!("{} · {} ({})", item.address, item.name, short_cwd(&item.cwd))
                    }
                    (false, true) => format!("{} · {}", item.address, item.name),
                    (true, false) => format!("{} · {}", item.address, short_cwd(&item.cwd)),
                    (true, true) => item.address.clone(),
                };
                entries.push(PopupEntry::Item {
                    title: Cow::Owned(label),
                    command: MenuCommand::AttachHcTerminal(i),
                    enabled: true,
                    checked: attached,
                });
            }
        }
        crate::macos::popup_menu(&window, x, y, &entries);
    }

    #[cfg(not(target_os = "macos"))]
    pub(super) fn show_hc_attach_menu(&mut self, _anchor: Option<(f32, f32)>) {}

    /// 附加到一个已存在的 `herdr-core` 终端（若本窗口已打开则直接切换焦点；关闭仅 detach 不 kill）。
    pub(super) fn attach_hc_terminal(&mut self, addr: String, cwd: String) {
        for (tab_idx, tab) in self.tabs.iter().enumerate() {
            for (pane_at, pane) in tab.split_order().into_iter().enumerate() {
                if self
                    .hc_panes
                    .get(&pane.id)
                    .is_some_and(|hp| hp.addr == addr)
                {
                    self.activate_tab(tab_idx);
                    self.focus_pane(pane_at);
                    self.request_redraw();
                    return;
                }
            }
        }
        self.finish_rename(true);
        self.start_helper();
        self.next_id = self.next_id.wrapping_add(1);
        let id = self.next_id;
        let size = self.default_grid_size();
        let mut tab = TermTab::new(id, size);
        tab.cwd = cwd.into_bytes();
        self.tabs.push(tab);
        self.split_layouts.push(TabLayout::single(id));
        self.active = self.tabs.len() - 1;
        self.set_focus(Focus::Terminal);
        self.hc_panes.insert(
            id,
            hc::HcPane {
                addr: addr.clone(),
                mode: hc::HcMode::Attached,
                starting: false,
                lost: false,
                attached_at: Instant::now(),
                pending_input: Vec::new(),
                fallback_ssh: None,
            },
        );
        if !self.spawn_hc_attach(id, &addr, true) {
            self.hc_panes.remove(&id);
            self.tabs.pop();
            self.split_layouts.pop();
            if self.active >= self.tabs.len() {
                self.active = self.tabs.len().saturating_sub(1);
            }
            self.error = Some(if is_en() { format!("Failed to attach herdr-core terminal {addr}") } else { format!("附加 herdr-core 终端 {addr} 失败") });
        }
        self.sync_terminal_sizes();
        self.save_state();
        self.request_redraw();
    }

    /// 异步查询 `hc machine ls --json` 并在完成后弹出远程机器菜单。
    pub(super) fn open_hc_machines_picker(&mut self, anchor: Option<(f32, f32)>) {
        self.hc_available = hc::is_available(&self.hc_config);
        if !self.hc_available {
            self.error = Some(
                tr("未找到 hc（herdr-core）可执行文件，请先安装或在 hc.json 中配置路径", "hc (herdr-core) binary not found; install it or set its path in hc.json").to_owned(),
            );
            self.request_redraw();
            return;
        }
        hc::spawn_list_machines(
            self.hc_config.clone(),
            anchor,
            self.hc_tx.clone(),
            Arc::clone(&self.wake),
        );
    }

    #[cfg(target_os = "macos")]
    pub(super) fn show_hc_machines_menu(&mut self, anchor: Option<(f32, f32)>) {
        use crate::menu::PopupEntry;
        let Some(window) = self.window.clone() else {
            return;
        };
        let (x, y) = anchor.unwrap_or_else(|| {
            let (mx, my) = self.mouse;
            if mx > 0.0 && my > 0.0 && mx < self.window_size.0 && my < self.window_size.1 {
                (mx, my)
            } else {
                (self.tab_left_inset().max(16.0), TOP_BAR)
            }
        });
        let mut entries: Vec<PopupEntry> = Vec::new();
        if self.hc_machines_cache.is_empty() {
            entries.push(PopupEntry::Item {
                title: Cow::Borrowed(tr("尚未添加远程机器（可在终端运行 hc machine add <host>）", "No remote machines added (run hc machine add <host>)")),
                command: MenuCommand::RemoteHcMachinesMenu,
                enabled: false,
                checked: false,
            });
        } else {
            for (i, m) in self.hc_machines_cache.iter().enumerate() {
                let state_text = match m.state.as_str() {
                    "connected" => tr("已连接", "connected"),
                    "connecting" => tr("连接中", "connecting"),
                    "" => "",
                    other => other,
                };
                let mut label = m.name.clone();
                if !m.target.is_empty() && m.target != m.name {
                    label.push_str(&format!(" · {}", m.target));
                }
                if !state_text.is_empty() {
                    label.push_str(&format!(" ({state_text})"));
                }
                entries.push(PopupEntry::Item {
                    title: Cow::Owned(label),
                    command: MenuCommand::NewHcTabOnMachine(i),
                    enabled: true,
                    checked: m.state == "connected",
                });
            }
        }
        crate::macos::popup_menu(&window, x, y, &entries);
    }

    #[cfg(not(target_os = "macos"))]
    pub(super) fn show_hc_machines_menu(&mut self, _anchor: Option<(f32, f32)>) {}

    /// 在指定的远程 `herdr-core` 机器上新建一个持久化托管终端标签。
    pub(super) fn new_hc_tab_on_machine(&mut self, machine: String) {
        self.finish_rename(true);
        self.start_helper();
        self.next_id = self.next_id.wrapping_add(1);
        let id = self.next_id;
        let size = self.default_grid_size();
        let tab = TermTab::new(id, size);
        self.tabs.push(tab);
        self.split_layouts.push(TabLayout::single(id));
        self.active = self.tabs.len() - 1;
        self.set_focus(Focus::Terminal);
        self.hc_panes
            .insert(id, hc::HcPane::starting(hc::HcMode::Owned));
        hc::spawn_start(
            self.hc_config.clone(),
            id,
            String::new(),
            Some(machine),
            self.window_key,
            self.hc_tx.clone(),
            Arc::clone(&self.wake),
        );
        self.sync_terminal_sizes();
        self.request_redraw();
    }

    /// 通过 `herdr-core` 打开 `ssh://` 链接：自动确保远端机器已注册并在其上创建持久化终端，失败时回退本地 `ssh`。
    pub(super) fn open_hc_ssh_url(&mut self, spec: SshUrlSpec) {
        self.finish_rename(true);
        self.start_helper();
        self.next_id = self.next_id.wrapping_add(1);
        let id = self.next_id;
        let size = self.default_grid_size();
        let mut tab = TermTab::new(id, size);
        if !spec.cwd.is_empty() {
            tab.cwd = spec.cwd.as_bytes().to_vec();
        }
        self.tabs.push(tab);
        self.split_layouts.push(TabLayout::single(id));
        self.active = self.tabs.len() - 1;
        self.set_focus(Focus::Terminal);
        let mut hp = hc::HcPane::starting(hc::HcMode::Owned);
        hp.fallback_ssh = Some(spec.ssh_args);
        self.hc_panes.insert(id, hp);
        hc::spawn_start_ssh(
            self.hc_config.clone(),
            id,
            spec.target,
            spec.host_name,
            spec.cwd,
            self.window_key,
            self.hc_tx.clone(),
            Arc::clone(&self.wake),
        );
        self.sync_terminal_sizes();
        self.request_redraw();
    }
}
