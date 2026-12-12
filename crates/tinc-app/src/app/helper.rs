//! `winc-pty` 辅助进程生命周期、事件轮询、环境变量与终端主题同步。

use crate::i18n::{is_en, tr};
use super::*;

impl TincApp {
    /// 启动 `winc-pty` 辅助进程。
    pub fn start_helper(&mut self) {
        if self.client.is_some() {
            return;
        }
        let Some(path) = helper_path() else {
            self.error = Some(
                tr("未找到 winc-pty（请先构建 winc-pty 或设置环境变量 WINC_PTY）", "winc-pty not found (build winc-pty or set WINC_PTY)").to_owned(),
            );
            return;
        };
        let wake = Arc::clone(&self.wake);
        match Client::start(&path, move || wake()) {
            Ok(client) => {
                client.send(&ToHelper::Theme(pty_theme(&self.palette)));
                self.client = Some(client);
                self.crashed = false;
                self.error = None;
            }
            Err(err) => {
                self.error = Some(if is_en() { format!("Failed to launch winc-pty: {err}") } else { format!("启动 winc-pty 失败：{err}") });
            }
        }
    }

    /// 收取辅助进程发来的全部待处理消息。
    pub fn poll_terminal(&mut self) {
        let mut changed = false;
        loop {
            let Some(client) = &self.client else {
                break;
            };
            match client.poll() {
                Poll::Message(msg) => {
                    if self.perf.is_some()
                        && let Some((tab_id, is_frame)) = pty_msg_meta(&msg)
                    {
                        let is_active = self.is_pane_in_active_tab(tab_id);
                        if let Some(perf) = &mut self.perf {
                            perf.record_pty_msg(is_frame, is_active);
                        }
                    }
                    if self.handle_message(msg) {
                        changed = true;
                    }
                }
                Poll::Empty => break,
                Poll::Closed => {
                    self.client = None;
                    self.ready = false;
                    self.crashed = true;
                    changed = true;
                    break;
                }
            }
        }
        if self.poll_hc_events() {
            changed = true;
        }
        if self.poll_paste_events() {
            changed = true;
        }
        if changed {
            self.schedule_pty_redraw();
        }
    }

    /// 处理单条辅助进程消息；仅当消息影响当前可见界面或顶栏展示时返回 `true`。
    fn handle_message(&mut self, msg: FromHelper) -> bool {
        match msg {
            FromHelper::Hello { magic, version, .. } => {
                if magic == MAGIC && version == VERSION {
                    self.ready = true;
                    self.crashed = false;
                    self.restore_session_tabs();
                    self.flush_spawns();
                } else {
                    self.client = None;
                    self.error = Some(tr("winc-pty 协议版本不匹配", "winc-pty protocol version mismatch").to_owned());
                }
                true
            }
            FromHelper::Frame { tab: id, frame } => {
                let active = self.is_pane_in_active_tab(id);
                if let Some(tab) = self.pane_by_id_mut(id) {
                    tab.apply(frame);
                    if let Some(blocks) = tab.early_blocks.take() {
                        tab.set_blocks(blocks);
                    }
                    tab.credit_due = true;
                }
                if let Some(find) = &mut self.find
                    && find.tab == id
                    && find.matcher.is_some()
                {
                    find.stale = true;
                }
                if active {
                    self.fetch_missing_history_for(id);
                }
                self.notify_ipc_waiters(id, WaitEvent::Frame);
                active
            }
            FromHelper::History {
                tab: id,
                id: req_id,
                start,
                lines,
                more,
            } => {
                let kind = self
                    .requests
                    .iter()
                    .position(|&(r, _, _)| r == req_id)
                    .map(|pos| {
                        if more {
                            self.requests[pos].2
                        } else {
                            self.requests.remove(pos).2
                        }
                    });
                match kind {
                    Some(ReqKind::Find) => {
                        if let Some(find) = self.find.as_mut().filter(|f| f.tab == id) {
                            let chunk: Vec<(String, bool)> = lines
                                .iter()
                                .map(|l| (logical_text(l).to_owned(), l.wrapped))
                                .collect();
                            find.chunks.push((start, chunk));
                            if !more {
                                find.loaded = true;
                                self.recompute_find();
                                return true;
                            }
                        }
                        false
                    }
                    Some(ReqKind::Copy) => {
                        if let Some(tab) = self.pane_by_id_mut(id) {
                            tab.store_history(start, lines);
                        }
                        let still_waiting = self
                            .requests
                            .iter()
                            .any(|&(_, t, k)| t == id && k == ReqKind::Copy);
                        let mut cleared = false;
                        if !still_waiting {
                            if let Some(text) = self
                                .pane_by_id(id)
                                .and_then(|tab| self.selected_text_for(tab, true).ok().flatten())
                                && let Some(cb) = &mut self.clipboard
                            {
                                let _ = cb.set_text(text);
                            }
                            if let Some(tab) = self.pane_by_id_mut(id)
                                && tab.clear_after_copy
                            {
                                tab.clear_after_copy = false;
                                tab.selection = None;
                                cleared = true;
                            }
                            if cleared && self.rect_select == Some(id) {
                                self.rect_select = None;
                            }
                        }
                        cleared
                    }
                    Some(ReqKind::CopyBlockOutput(block_id)) => {
                        if let Some(tab) = self.pane_by_id_mut(id) {
                            tab.store_history(start, lines);
                        }
                        let still_waiting = self.requests.iter().any(|&(_, t, k)| {
                            t == id && k == ReqKind::CopyBlockOutput(block_id)
                        });
                        if !still_waiting {
                            self.finish_copy_block_output(id, block_id);
                        }
                        false
                    }
                    _ => {
                        if let Some(tab) = self.pane_by_id_mut(id) {
                            tab.store_history(start, lines);
                        }
                        self.is_pane_in_active_tab(id)
                    }
                }
            }
            FromHelper::Event { tab: id, event } => match event {
                Event::Title(title) => {
                    if let Some(tab) = self.pane_by_id_mut(id)
                        && tab.title != title
                    {
                        tab.title = title;
                        true
                    } else {
                        false
                    }
                }
                Event::Cwd(path) => {
                    let mut changed = false;
                    let mut redraw_tab = false;
                    if let Some(tab) = self.pane_by_id_mut(id)
                        && tab.cwd != path
                    {
                        tab.cwd = path;
                        changed = true;
                        redraw_tab = tab.name.is_empty() && tab.title.is_empty();
                    }
                    if changed {
                        self.mark_state_dirty();
                    }
                    redraw_tab
                }
                // 仅允许当前可见窗格通过 OSC 52 写入系统剪贴板，避免后台标签静默覆盖剪贴板（对齐 Winc）。
                Event::Clipboard(text) => {
                    if self.is_pane_viewed(id)
                        && let Some(cb) = &mut self.clipboard
                    {
                        let _ = cb.set_text(text);
                    }
                    false
                }
                Event::Link(link, uri) => {
                    if let Some(tab) = self.pane_by_id_mut(id) {
                        tab.set_link(link, uri);
                    }
                    false
                }
                Event::Status(status) => {
                    let is_viewed = self.is_pane_viewed(id);
                    let notify = status.as_ref().is_some_and(|s| {
                        matches!(
                            s.state,
                            StatusState::Blocked | StatusState::Error | StatusState::Done
                        )
                    });
                    let mut changed = false;
                    let mut tab_label = String::new();
                    if let Some(tab) = self.pane_by_id_mut(id) {
                        changed = tab.status != status;
                        tab.status = status.clone();
                        tab_label = tab.label().to_owned();
                        if notify && !is_viewed {
                            tab.status_seen = false;
                        }
                    }
                    if notify && !self.focused {
                        self.request_attention();
                    }
                    #[cfg(target_os = "macos")]
                    if notify
                        && changed
                        && (!self.focused || !is_viewed)
                        && let Some(s) = status.as_ref()
                    {
                        match self.prefs.agent_notify {
                            settings::AgentNotifyMode::Off => {}
                            settings::AgentNotifyMode::Sound => {
                                crate::macos::play_notification_sound();
                            }
                            settings::AgentNotifyMode::System => {
                                let title = s
                                    .app
                                    .as_deref()
                                    .filter(|v| !v.is_empty())
                                    .unwrap_or(if tab_label.is_empty() { "Tinc" } else { &tab_label });
                                let subtitle = s.title.as_deref().unwrap_or("");
                                let default_body = match (s.state, s.kind) {
                                    (StatusState::Blocked, Some(StatusKind::Permission)) => tr("等待你批准操作", "Waiting for your approval"),
                                    (StatusState::Blocked, Some(StatusKind::Question)) => tr("等待你回答问题", "Waiting for your answer"),
                                    (StatusState::Blocked, Some(StatusKind::Auth)) => tr("需要登录或验证凭据", "Login or authentication required"),
                                    (StatusState::Blocked, None) => tr("等待你的处理", "Waiting for your action"),
                                    (StatusState::Error, _) => tr("任务执行出错", "Task failed with error"),
                                    (StatusState::Done, _) => tr("任务已完成", "Task completed"),
                                    _ => "",
                                };
                                let body = s
                                    .msg
                                    .as_deref()
                                    .filter(|v| !v.is_empty())
                                    .unwrap_or(default_body);
                                crate::macos::post_notification(title, subtitle, body);
                            }
                        }
                    }
                    self.notify_ipc_waiters(id, WaitEvent::Status);
                    changed
                }
                Event::Bell => {
                    if !self.focused {
                        self.request_attention();
                    }
                    false
                }
                Event::Notify { title, body } => {
                    if !self.focused {
                        self.request_attention();
                    }
                    #[cfg(target_os = "macos")]
                    if !self.focused || !self.is_pane_viewed(id) {
                        match self.prefs.agent_notify {
                            settings::AgentNotifyMode::Off => {}
                            settings::AgentNotifyMode::Sound => {
                                crate::macos::play_notification_sound();
                            }
                            settings::AgentNotifyMode::System => {
                                let fallback = self
                                    .pane_by_id_mut(id)
                                    .map(|t| t.label().to_owned())
                                    .unwrap_or_else(|| "Tinc".to_owned());
                                let display_title = if title.is_empty() {
                                    fallback.as_str()
                                } else {
                                    title.as_str()
                                };
                                crate::macos::post_notification(display_title, "", &body);
                            }
                        }
                    }
                    false
                }
                Event::Open { .. } | Event::Command(_) => false,
            },
            FromHelper::Blocks {
                tab: id,
                blocks,
                early,
            } => {
                if early {
                    if let Some(tab) = self.pane_by_id_mut(id) {
                        tab.early_blocks = Some(blocks);
                    }
                    return false;
                }
                let is_active = self.is_pane_in_active_tab(id);
                let is_viewed = self.is_pane_viewed(id);
                let mut notify_attention = false;
                let mut unseen_changed = false;
                if let Some(tab) = self.pane_by_id_mut(id) {
                    let prev_last = tab.blocks.last().map(|b| (b.id, b.exit));
                    let new_done = blocks.last().and_then(|b| {
                        let exit = b.exit?;
                        if prev_last == Some((b.id, Some(exit))) {
                            return None;
                        }
                        let long_or_failed = exit != 0 || b.duration.is_some_and(|ms| ms >= 10_000);
                        long_or_failed.then_some(exit != 0)
                    });
                    tab.set_blocks(blocks);
                    if let Some(failed) = new_done {
                        if !is_viewed {
                            tab.unseen = Some(failed);
                            unseen_changed = true;
                        }
                        if !self.focused {
                            notify_attention = true;
                        }
                    }
                }
                if notify_attention {
                    self.request_attention();
                }
                self.notify_ipc_waiters(id, WaitEvent::Blocks);
                is_active || unseen_changed
            }
            FromHelper::Process { tab: id, name } => {
                if let Some(tab) = self.pane_by_id_mut(id)
                    && tab.process != name
                {
                    tab.process = name;
                    true
                } else {
                    false
                }
            }
            FromHelper::Exited { tab: id, code } => {
                if self
                    .hc_panes
                    .get(&id)
                    .is_some_and(|hp| !hp.starting && !hp.addr.is_empty())
                {
                    self.on_hc_attach_exited(id);
                    return false;
                }
                if let Some(tab) = self.pane_by_id_mut(id) {
                    tab.ended = Some(TabEnd::Exited(code));
                }
                self.notify_ipc_waiters(id, WaitEvent::Exited);
                if code == 0 {
                    self.close_pane_by_id(id);
                }
                true
            }
            FromHelper::Disconnected { tab: id } => {
                if let Some(tab) = self.pane_by_id_mut(id) {
                    tab.ended = Some(TabEnd::Disconnected);
                }
                self.notify_ipc_waiters(id, WaitEvent::Disconnected);
                true
            }
            FromHelper::Failed {
                tab: id,
                program,
                error,
                ..
            } => {
                self.close_pane_by_id(id);
                self.error = Some(if is_en() { format!("Failed to start {program}: {error}") } else { format!("启动 {program} 失败：{error}") });
                true
            }
        }
    }

    pub(super) fn is_pane_viewed(&self, id: u16) -> bool {
        self.focused
            && self
                .tabs
                .get(self.active)
                .is_some_and(|t| t.panes().any(|p| p.id == id))
    }

    fn request_attention(&self) {
        if !self.focused
            && let Some(window) = &self.window
        {
            window.request_user_attention(Some(UserAttentionType::Informational));
        }
    }

    /// 解析启动新终端时使用的 `(program, args)`（优先显式选择，其次 `config.terminal_shell`）。
    pub(super) fn spawn_shell(
        &self,
        explicit: Option<(String, Vec<String>)>,
    ) -> (Option<Vec<u8>>, Vec<Vec<u8>>) {
        if let Some((prog, args)) = explicit {
            return (
                Some(prog.into_bytes()),
                args.into_iter().map(String::into_bytes).collect(),
            );
        }
        if let Some(cmd) = self.config.terminal_shell.as_deref()
            && let Some((prog, args)) = terminal::command_words(cmd)
        {
            return (
                Some(prog.into_bytes()),
                args.into_iter().map(String::into_bytes).collect(),
            );
        }
        (None, Vec::new())
    }
}

fn pty_msg_meta(msg: &FromHelper) -> Option<(u16, bool)> {
    match msg {
        FromHelper::Frame { tab, .. } => Some((*tab, true)),
        FromHelper::History { tab, .. }
        | FromHelper::Event { tab, .. }
        | FromHelper::Blocks { tab, .. }
        | FromHelper::Process { tab, .. }
        | FromHelper::Exited { tab, .. }
        | FromHelper::Disconnected { tab, .. }
        | FromHelper::Failed { tab, .. } => Some((*tab, false)),
        FromHelper::Hello { .. } => None,
    }
}

fn helper_path() -> Option<PathBuf> {
    if let Some(path) = std::env::var_os("WINC_PTY") {
        return Some(path.into());
    }
    let exe = std::env::current_exe().ok()?;
    let real = std::fs::canonicalize(&exe).unwrap_or(exe);
    let path = real
        .parent()?
        .join(format!("winc-pty{}", std::env::consts::EXE_SUFFIX));
    path.exists().then_some(path)
}

pub(super) fn integration_dir(config: &Config) -> Option<Vec<u8>> {
    if config.terminal_shell_integration == Some(false) {
        return None;
    }
    let path = crate::paths::shell_dir()?;
    Some(os_bytes(path.as_os_str()))
}

pub(super) fn local_env(config: &Config, window_key: u32, pane_id: u16) -> Vec<(Vec<u8>, Vec<u8>)> {
    let mut env: Vec<(Vec<u8>, Vec<u8>)> = std::env::vars_os()
        .filter(|(k, _)| {
            !matches!(
                k.to_str(),
                Some("TERM_PROGRAM" | "TINC_WINDOW" | "TINC_PANE" | "TINC_SOCKET")
            )
        })
        .map(|(k, v)| (os_bytes(&k), os_bytes(&v)))
        .collect();
    if config.terminal_prompt == Some(false) {
        env.push((b"WINC_PROMPT".to_vec(), b"0".to_vec()));
    }
    env.push((b"TERM_PROGRAM".to_vec(), b"tinc".to_vec()));
    env.push((b"TINC_WINDOW".to_vec(), window_key.to_string().into_bytes()));
    env.push((b"TINC_PANE".to_vec(), pane_id.to_string().into_bytes()));
    if let Some(sock) = crate::ipc::current_socket_path() {
        env.push((b"TINC_SOCKET".to_vec(), os_bytes(sock.as_os_str())));
    }
    #[cfg(target_os = "macos")]
    {
        // 剔除 macOS 独有的 `LC_CTYPE=UTF-8`（以及空的区域变量）：macOS `ssh` 默认
        // `SendEnv LANG LC_*` 会将其透传至远端 Linux，导致远端 `setlocale` 失败并退回
        // `C` locale，引起 SSH 终端输入 CJK 后光标移动/退格错位。
        env.retain(|(k, v)| {
            !(k.as_slice() == b"LC_CTYPE" && v.as_slice() == b"UTF-8")
                && !(matches!(k.as_slice(), b"LANG" | b"LC_ALL" | b"LC_CTYPE") && v.is_empty())
        });
        // 从图形界面启动（或清除 `LC_CTYPE=UTF-8`）后若无有效区域设置，补跨平台通用的
        // UTF-8 `LANG`，防止 `winc-pty` 辅助进程兜底再次注入 macOS 专用的 `LC_CTYPE=UTF-8`。
        if !env
            .iter()
            .any(|(k, _)| matches!(k.as_slice(), b"LANG" | b"LC_ALL" | b"LC_CTYPE"))
        {
            let locale: &[u8] = if std::path::Path::new("/usr/share/locale/C.UTF-8").is_dir() {
                b"C.UTF-8"
            } else {
                b"en_US.UTF-8"
            };
            env.push((b"LANG".to_vec(), locale.to_vec()));
        }
    }
    env
}

#[cfg(unix)]
pub(super) fn os_bytes(s: &std::ffi::OsStr) -> Vec<u8> {
    use std::os::unix::ffi::OsStrExt;
    s.as_bytes().to_vec()
}

#[cfg(not(unix))]
pub(super) fn os_bytes(s: &std::ffi::OsStr) -> Vec<u8> {
    s.to_string_lossy().into_owned().into_bytes()
}

fn rgb_bytes(c: Color) -> [u8; 3] {
    let b = |v: f32| (v.clamp(0.0, 1.0) * 255.0).round() as u8;
    [b(c.r), b(c.g), b(c.b)]
}

pub(super) fn pty_theme(p: &Palette) -> PtyTheme {
    let mut palette = [[0; 3]; 16];
    for (slot, &color) in palette.iter_mut().zip(&p.ansi) {
        *slot = rgb_bytes(color);
    }
    PtyTheme {
        fg: rgb_bytes(p.syntax_text),
        bg: rgb_bytes(p.editor_bg),
        cursor: rgb_bytes(p.caret),
        palette,
    }
}

impl TincApp {
    pub(super) fn request_history(&mut self, tab_id: u16, (mut from, end): (u64, u64), kind: ReqKind) {
        let Some(client) = &self.client else {
            return;
        };
        while from < end {
            let to = end.min(from + REQUEST_LINES);
            self.next_request = self.next_request.wrapping_add(1);
            let req_id = self.next_request;
            self.requests.push((req_id, tab_id, kind));
            client.send(&ToHelper::History {
                tab: tab_id,
                id: req_id,
                start: from,
                end: to,
            });
            from = to;
        }
    }

    pub(super) fn fetch_missing_history(&mut self) {
        if let Some(id) = self.tabs.get(self.active).map(|t| t.id) {
            self.fetch_missing_history_for(id);
        }
    }

    pub(super) fn fetch_missing_history_for(&mut self, tab_id: u16) {
        let Some(range) = self.pane_by_id_mut(tab_id).and_then(|tab| {
            let range = tab.missing()?;
            if tab.requested == Some(range) {
                return None;
            }
            tab.requested = Some(range);
            Some(range)
        }) else {
            return;
        };
        self.request_history(tab_id, range, ReqKind::View);
    }

    pub(super) fn send_visible_credits(&mut self) {
        let (Some(client), Some(tab)) = (&self.client, self.tabs.get_mut(self.active)) else {
            return;
        };
        let send = |pane: &mut TermTab| {
            if std::mem::take(&mut pane.credit_due) {
                client.send(&ToHelper::Credit { tab: pane.id });
            }
        };
        send(tab);
        if let Some(split) = &mut tab.split {
            for other in &mut split.others {
                send(other);
            }
        }
    }

    pub(super) fn send_bytes_to_pane(&mut self, pane_id: u16, bytes: Vec<u8>) {
        if bytes.is_empty() {
            return;
        }
        if let Some(hp) = self.hc_panes.get_mut(&pane_id)
            && hp.starting
        {
            hp.buffer_input(&bytes);
            return;
        }
        if self.client.is_none() {
            return;
        }
        let credit_due = {
            let Some(pane) = self.pane_by_id_mut(pane_id) else {
                return;
            };
            if pane.ended.is_some() {
                return;
            }
            pane.scroll = 0;
            pane.scroll_frac = 0.0;
            pane.jump = None;
            std::mem::take(&mut pane.credit_due)
        };
        let Some(client) = &self.client else {
            return;
        };
        let mut rest = bytes.len() as u64;
        for chunk in bytes.chunks(INPUT_CHUNK) {
            rest -= chunk.len() as u64;
            client.send(&ToHelper::Input {
                tab: pane_id,
                bytes: chunk.to_vec(),
                rest,
            });
        }
        if credit_due {
            client.send(&ToHelper::Credit { tab: pane_id });
        }
    }

    pub(super) fn send_input(&mut self, bytes: Vec<u8>) {
        self.reset_blink();
        if bytes.is_empty() {
            return;
        }
        if self.active_tab_broadcast().is_some() {
            let pane_ids: Vec<u16> = self
                .tabs
                .get(self.active)
                .map(|t| t.split_order().into_iter().map(|p| p.id).collect())
                .unwrap_or_default();
            for id in pane_ids {
                self.send_bytes_to_pane(id, bytes.clone());
            }
        } else if let Some(active_id) = self.tabs.get(self.active).map(|t| t.id) {
            self.send_bytes_to_pane(active_id, bytes);
        } else {
            return;
        }
        self.request_redraw_with(perf::RedrawCause::Input);
    }

    /// 按各目标窗格各自的括号粘贴模式编码并发送粘贴文本（开启广播输入时同步发送到本标签所有窗格）。
    pub(super) fn paste_text_to_active(&mut self, text: &str) {
        self.reset_blink();
        let targets: Vec<(u16, Modes)> = if self.active_tab_broadcast().is_some() {
            self.tabs
                .get(self.active)
                .map(|t| t.split_order().into_iter().map(|p| (p.id, p.modes)).collect())
                .unwrap_or_default()
        } else {
            self.tabs
                .get(self.active)
                .map(|t| vec![(t.id, t.modes)])
                .unwrap_or_default()
        };
        if targets.is_empty() {
            return;
        }
        let mut sent = false;
        for (pane_id, modes) in targets {
            let mut bytes = Vec::new();
            input::paste(text, modes, &mut bytes);
            if !bytes.is_empty() {
                self.send_bytes_to_pane(pane_id, bytes);
                sent = true;
            }
        }
        if sent {
            self.request_redraw_with(perf::RedrawCause::Input);
        }
    }

}
