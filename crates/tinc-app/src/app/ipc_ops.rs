//! 本地 IPC 窗格查询、控制、等待器及状态序列化辅助函数。

use crate::i18n::{is_en, tr};
use super::*;

impl TincApp {
    /// 检查本窗口是否包含指定窗格编号（供本地 IPC 路由使用）。
    pub(crate) fn ipc_has_pane(&self, pane: u16) -> bool {
        self.tabs
            .iter()
            .any(|tab| tab.panes().any(|p| p.id == pane))
    }

    /// 按语义标签在本窗口内查找窗格编号。
    pub(crate) fn ipc_find_pane_by_tag(&self, tag: &str) -> Option<u16> {
        let needle = tag.trim();
        if needle.is_empty() {
            return None;
        }
        self.tabs
            .iter()
            .flat_map(|t| t.panes())
            .find(|p| self.pane_tags.get(&p.id).is_some_and(|t| t == needle))
            .map(|p| p.id)
    }

    /// 为指定窗格（或活动窗格）设置或清除语义标签。
    pub(crate) fn ipc_set_tag(&mut self, pane: Option<u16>, tag: &str) -> Result<u16, String> {
        let target_id = if let Some(id) = pane {
            if !self.ipc_has_pane(id) {
                return Err(if is_en() { format!("Pane {id} not found") } else { format!("未找到窗格 {id}") });
            }
            id
        } else if let Some(tab) = self.tabs.get(self.active) {
            tab.id
        } else {
            return Err(tr("当前窗口没有可用窗格", "No available pane in current window").to_owned());
        };
        let cleaned = tag.trim();
        if cleaned.is_empty() {
            self.pane_tags.remove(&target_id);
        } else {
            self.pane_tags.insert(target_id, cleaned.to_owned());
        }
        self.request_redraw();
        Ok(target_id)
    }

    /// 通过 IPC 关闭指定窗格（或活动窗格），不弹出交互确认框。
    pub(crate) fn ipc_close_pane(&mut self, pane: Option<u16>) -> Result<u16, String> {
        let target_id = if let Some(id) = pane {
            if !self.ipc_has_pane(id) {
                return Err(if is_en() { format!("Pane {id} not found") } else { format!("未找到窗格 {id}") });
            }
            id
        } else if let Some(tab) = self.tabs.get(self.active) {
            tab.id
        } else {
            return Err(tr("当前窗口没有可用窗格", "No available pane in current window").to_owned());
        };
        self.close_pane_by_id(target_id);
        Ok(target_id)
    }

    /// 序列化本窗口内所有标签与窗格的 JSON 对象列表（含 OSC 7501 状态、语义标签与启发式 Agent 识别）。
    pub(crate) fn ipc_panes_json(&self, window_key: u32, window_focused: bool) -> Vec<String> {
        use crate::ipc::json_string;
        let mut out = Vec::new();
        for (tab_idx, tab) in self.tabs.iter().enumerate() {
            let tab_active = tab_idx == self.active;
            let active_pane_id = tab.id;
            for pane in tab.split_order() {
                let is_active = tab_active && pane.id == active_pane_id;
                let cwd = String::from_utf8_lossy(&pane.cwd);
                let mut obj = format!(
                    r#"{{"window":{window_key},"tab":{tab_idx},"pane":{},"active":{},"focused":{},"title":{},"label":{},"cwd":{},"process":{},"cols":{},"rows":{},"ended":{}"#,
                    pane.id,
                    if is_active { "true" } else { "false" },
                    if window_focused && is_active { "true" } else { "false" },
                    json_string(&pane.title),
                    json_string(pane.label()),
                    json_string(&cwd),
                    json_string(&pane.process),
                    pane.size.cols,
                    pane.size.rows,
                    if pane.ended.is_some() { "true" } else { "false" },
                );
                obj.push_str(if self.locked_panes.contains(&pane.id) {
                    r#","locked":true"#
                } else {
                    r#","locked":false"#
                });
                if let Some(tag) = self.pane_tags.get(&pane.id) {
                    obj.push_str(&format!(r#","tag":{}"#, json_string(tag)));
                }
                if let Some(agent) = detect_agent_name(pane) {
                    obj.push_str(&format!(r#","agent":"{agent}""#));
                }
                if let Some((status, inferred)) = effective_status(pane) {
                    obj.push_str(&format!(r#","status":{}"#, status_to_json(&status, inferred)));
                }
                obj.push('}');
                out.push(obj);
            }
        }
        out
    }

    /// 通过 IPC 新建一个终端标签，返回新分配的窗格编号。
    pub(crate) fn ipc_new_tab(
        &mut self,
        cwd: Option<&str>,
        cmd: Option<&str>,
        tag: Option<&str>,
    ) -> u16 {
        let cwd_bytes = cwd
            .filter(|s| !s.is_empty())
            .map(|s| s.as_bytes().to_vec())
            .unwrap_or_default();
        let shell = cmd.filter(|s| !s.is_empty()).map(ipc_cmd_shell);
        let cleaned_tag = tag.map(str::trim).filter(|s| !s.is_empty()).map(str::to_owned);
        self.finish_rename(true);
        self.pending_spawns.push(PendingSpawn {
            cwd: cwd_bytes,
            split_into: None,
            shell,
            tag: cleaned_tag,
            ssh_session: None,
        });
        self.start_helper();
        self.flush_spawns();
        self.request_redraw();
        self.tabs.get(self.active).map_or(self.next_id, |t| t.id)
    }

    /// 通过 IPC 拆分指定窗格（或当前活动窗格），支持左右/上下方向与语义标签，返回新分配的窗格编号。
    pub(crate) fn ipc_split_pane(
        &mut self,
        pane: Option<u16>,
        direction: crate::ipc::SplitDirection,
        cwd: Option<&str>,
        cmd: Option<&str>,
        tag: Option<&str>,
    ) -> Result<u16, String> {
        let (target_id, fallback_cwd) = if let Some(id) = pane {
            let Some(p) = self.pane_by_id_mut(id) else {
                return Err(if is_en() { format!("Pane {id} not found") } else { format!("未找到窗格 {id}") });
            };
            (id, p.cwd.clone())
        } else if let Some(tab) = self.tabs.get(self.active) {
            (tab.id, tab.cwd.clone())
        } else {
            return Ok(self.ipc_new_tab(cwd, cmd, tag));
        };
        let axis = match direction {
            crate::ipc::SplitDirection::Horizontal => SplitAxis::Horizontal,
            crate::ipc::SplitDirection::Vertical => SplitAxis::Vertical,
        };
        let cwd_bytes = cwd
            .filter(|s| !s.is_empty())
            .map(|s| s.as_bytes().to_vec())
            .unwrap_or(fallback_cwd);
        let shell = cmd.filter(|s| !s.is_empty()).map(ipc_cmd_shell);
        let cleaned_tag = tag.map(str::trim).filter(|s| !s.is_empty()).map(str::to_owned);
        self.finish_rename(true);
        self.pending_spawns.push(PendingSpawn {
            cwd: cwd_bytes,
            split_into: Some((target_id, axis)),
            shell,
            tag: cleaned_tag,
            ssh_session: None,
        });
        self.start_helper();
        self.flush_spawns();
        self.request_redraw();
        Ok(self.tabs.get(self.active).map_or(self.next_id, |t| t.id))
    }

    /// 通过 IPC 向指定窗格（或当前活动窗格）发送文本输入。
    pub(crate) fn ipc_send_input(
        &mut self,
        pane: Option<u16>,
        text: &str,
        enter: bool,
    ) -> Result<u16, String> {
        let target_id = if let Some(id) = pane {
            id
        } else if let Some(tab) = self.tabs.get(self.active) {
            tab.id
        } else {
            return Err(tr("当前窗口没有可用窗格", "No available pane in current window").to_owned());
        };
        if self.locked_panes.contains(&target_id) {
            return Err(if is_en() { format!("pane_locked: pane {target_id} is locked; external write rejected") } else { format!("pane_locked: 窗格 {target_id} 已锁定，拒绝外部写入") });
        }
        let mut bytes = text.as_bytes().to_vec();
        if enter {
            bytes.push(b'\r');
        }
        let ended = self
            .pane_by_id_mut(target_id)
            .ok_or_else(|| if is_en() { format!("Pane {target_id} not found") } else { format!("未找到窗格 {target_id}") })?
            .ended
            .is_some();
        if ended {
            return Err(if is_en() { format!("Pane {target_id} process has exited") } else { format!("窗格 {target_id} 进程已退出") });
        }
        let Some(client) = &self.client else {
            return Err(tr("终端辅助进程未连接", "Terminal helper not connected").to_owned());
        };
        if !bytes.is_empty() {
            let mut rest = bytes.len() as u64;
            for chunk in bytes.chunks(INPUT_CHUNK) {
                rest -= chunk.len() as u64;
                client.send(&ToHelper::Input {
                    tab: target_id,
                    bytes: chunk.to_vec(),
                    rest,
                });
            }
            self.external_writes.insert(target_id, Instant::now());
        }
        self.request_redraw();
        Ok(target_id)
    }

    /// 通过 IPC 抓取指定窗格（或当前活动窗格）最近的已缓存回滚与屏幕文本。
    pub(crate) fn ipc_capture(
        &self,
        pane: Option<u16>,
        max_lines: usize,
    ) -> Result<(u16, String), String> {
        let target = if let Some(id) = pane {
            self.tabs
                .iter()
                .flat_map(|t| t.panes())
                .find(|p| p.id == id)
                .ok_or_else(|| if is_en() { format!("Pane {id} not found") } else { format!("未找到窗格 {id}") })?
        } else {
            self.tabs
                .get(self.active)
                .ok_or_else(|| tr("当前窗口没有可用窗格", "No available pane in current window").to_owned())?
        };
        let limit = max_lines.clamp(1, 5000) as u64;
        let end = target.history.1 + target.rows.len() as u64;
        let start = end.saturating_sub(limit).max(target.history.0);
        let mut lines: Vec<&str> = Vec::new();
        for l in start..end {
            if let Some(line) = target.line(l) {
                lines.push(line.trimmed());
            }
        }
        while lines.last().is_some_and(|s| s.is_empty()) {
            lines.pop();
        }
        Ok((target.id, lines.join("\n")))
    }

    /// 按 OSC 133 命令块结构化抓取指定窗格最近一条命令的文本、退出码、耗时与纯文本输出。
    pub(crate) fn ipc_capture_last_command(
        &self,
        pane: Option<u16>,
        max_lines: usize,
    ) -> Result<String, String> {
        use crate::ipc::json_string;
        let target = if let Some(id) = pane {
            self.tabs
                .iter()
                .flat_map(|t| t.panes())
                .find(|p| p.id == id)
                .ok_or_else(|| if is_en() { format!("Pane {id} not found") } else { format!("未找到窗格 {id}") })?
        } else {
            self.tabs
                .get(self.active)
                .ok_or_else(|| tr("当前窗口没有可用窗格", "No available pane in current window").to_owned())?
        };
        let block = target
            .blocks
            .iter()
            .rev()
            .find(|b| b.exit.is_some())
            .or_else(|| target.blocks.iter().rev().find(|b| b.output.is_some()));
        let Some(block) = block else {
            let (id, fallback) = self.ipc_capture(Some(target.id), max_lines)?;
            return Ok(format!(
                r#"{{"ok":true,"pane":{id},"has_block":false,"text":{}}}"#,
                json_string(&fallback)
            ));
        };
        let limit = max_lines.clamp(1, 5000) as u64;
        let screen_end = target.history.1 + target.rows.len() as u64;
        let out_start = block.output.unwrap_or(block.command);
        let out_end = block.end.unwrap_or(screen_end).min(screen_end);
        let start = out_end
            .saturating_sub(limit)
            .max(out_start)
            .max(target.history.0);
        let mut lines: Vec<String> = Vec::new();
        for l in start..out_end {
            if let Some(line) = target.line(l) {
                lines.push(winc_pty::strip_ansi(line.trimmed()).into_owned());
            }
        }
        while lines.last().is_some_and(|s| s.is_empty()) {
            lines.pop();
        }
        let command = if !block.text.is_empty() {
            block.text.clone()
        } else {
            target
                .line(block.command)
                .map(|l| winc_pty::strip_ansi(l.trimmed()).into_owned())
                .unwrap_or_default()
        };
        let cwd = if !block.cwd.is_empty() {
            String::from_utf8_lossy(&block.cwd).into_owned()
        } else {
            String::from_utf8_lossy(&target.cwd).into_owned()
        };
        let exit_json = match block.exit {
            Some(code) => code.to_string(),
            None => "null".to_owned(),
        };
        let dur_json = match block.duration {
            Some(ms) => ms.to_string(),
            None => "null".to_owned(),
        };
        Ok(format!(
            r#"{{"ok":true,"pane":{},"has_block":true,"block_id":{},"command":{},"cwd":{},"exit_code":{exit_json},"duration_ms":{dur_json},"running":{},"text":{}}}"#,
            target.id,
            block.id,
            json_string(&command),
            json_string(&cwd),
            if block.running() { "true" } else { "false" },
            json_string(&lines.join("\n")),
        ))
    }

    /// 通过 IPC 切换到并聚焦指定窗格。
    pub(crate) fn ipc_focus_pane(&mut self, pane: u16) -> Result<(), String> {
        let Some(tab_idx) = self
            .tabs
            .iter()
            .position(|t| t.panes().any(|p| p.id == pane))
        else {
            return Err(if is_en() { format!("Pane {pane} not found") } else { format!("未找到窗格 {pane}") });
        };
        self.activate_tab(tab_idx);
        if let Some(at) = self.tabs[tab_idx]
            .split_order()
            .iter()
            .position(|p| p.id == pane)
        {
            self.focus_pane(at);
        }
        if let Some(window) = &self.window {
            window.focus_window();
        }
        self.request_redraw();
        Ok(())
    }

    /// 通过 IPC 事件驱动等待指定窗格达到目标状态。
    pub(crate) fn ipc_wait_pane(
        &mut self,
        pane: Option<u16>,
        until: crate::ipc::WaitCondition,
        timeout_ms: Option<u64>,
        reply: std::sync::mpsc::Sender<String>,
    ) {
        let target_id = match pane {
            Some(id) => id,
            None => match self.tabs.get(self.active) {
                Some(t) => t.id,
                None => {
                    let _ = reply.send(crate::ipc::json_error(tr("当前窗口没有可用窗格", "No available pane in current window")));
                    return;
                }
            },
        };
        let Some(target) = self.pane_by_id(target_id) else {
            let _ = reply.send(crate::ipc::json_error(&if is_en() { format!("Pane {target_id} not found") } else { format!("未找到窗格 {target_id}") }));
            return;
        };
        if let Some(reason) = wait_condition_satisfied_now(target, until) {
            let _ = reply.send(wait_response_json(target, reason));
            return;
        }
        let baseline_block_id = last_finished_block_id(target);
        let ms = timeout_ms
            .unwrap_or(crate::ipc::DEFAULT_WAIT_TIMEOUT_MS)
            .clamp(100, crate::ipc::MAX_WAIT_TIMEOUT_MS);
        self.ipc_waiters.push(IpcWaiter {
            pane: target_id,
            until,
            baseline_block_id,
            deadline: Instant::now() + Duration::from_millis(ms),
            reply,
        });
    }

    /// 原子化发送输入并等待窗格完成/阻塞/出错（若目标已处于 `blocked` 则拒绝发送）。
    pub(crate) fn ipc_send_and_wait(
        &mut self,
        pane: Option<u16>,
        text: &str,
        enter: bool,
        until: crate::ipc::WaitCondition,
        timeout_ms: Option<u64>,
        reply: std::sync::mpsc::Sender<String>,
    ) {
        let target_id = match pane {
            Some(id) => id,
            None => match self.tabs.get(self.active) {
                Some(t) => t.id,
                None => {
                    let _ = reply.send(crate::ipc::json_error(tr("当前窗口没有可用窗格", "No available pane in current window")));
                    return;
                }
            },
        };
        if self.locked_panes.contains(&target_id) {
            let _ = reply.send(crate::ipc::json_error(&format!(
                "pane_locked: 窗格 {target_id} 已锁定，拒绝外部写入"
            )));
            return;
        }
        let Some(target) = self.pane_by_id(target_id) else {
            let _ = reply.send(crate::ipc::json_error(&if is_en() { format!("Pane {target_id} not found") } else { format!("未找到窗格 {target_id}") }));
            return;
        };
        if effective_status(target).is_some_and(|(s, _)| s.state == StatusState::Blocked) {
            let _ = reply.send(crate::ipc::json_error(
                tr("agent_blocked: 目标窗格当前处于等待处理状态，已取消发送", "agent_blocked: target pane is currently blocked; send cancelled"),
            ));
            return;
        }
        let baseline_block_id = last_finished_block_id(target);
        if let Err(err) = self.ipc_send_input(Some(target_id), text, enter) {
            let _ = reply.send(crate::ipc::json_error(&err));
            return;
        }
        let ms = timeout_ms
            .unwrap_or(crate::ipc::DEFAULT_WAIT_TIMEOUT_MS)
            .clamp(100, crate::ipc::MAX_WAIT_TIMEOUT_MS);
        self.ipc_waiters.push(IpcWaiter {
            pane: target_id,
            until,
            baseline_block_id,
            deadline: Instant::now() + Duration::from_millis(ms),
            reply,
        });
    }

    /// 当指定窗格发生状态、命令块或退出变化时，唤醒所有满足条件的等待者。
    pub(super) fn notify_ipc_waiters(&mut self, pane_id: u16, event: WaitEvent) {
        if self.ipc_waiters.is_empty() {
            return;
        }
        let mut remaining = Vec::with_capacity(self.ipc_waiters.len());
        let waiters = std::mem::take(&mut self.ipc_waiters);
        for waiter in waiters {
            if waiter.pane != pane_id {
                remaining.push(waiter);
                continue;
            }
            if matches!(event, WaitEvent::Closed) {
                let _ = waiter.reply.send(crate::ipc::json_error("pane_closed"));
                continue;
            }
            let Some(target) = self.pane_by_id(pane_id) else {
                let _ = waiter.reply.send(crate::ipc::json_error("pane_closed"));
                continue;
            };
            if let Some(reason) =
                wait_condition_matched_event(target, waiter.until, waiter.baseline_block_id, event)
            {
                let _ = waiter.reply.send(wait_response_json(target, reason));
            } else {
                remaining.push(waiter);
            }
        }
        self.ipc_waiters = remaining;
    }
}

fn ipc_cmd_shell(cmd: &str) -> (String, Vec<String>) {
    let prog = std::env::var("SHELL").unwrap_or_else(|_| "/bin/sh".to_owned());
    (prog, vec!["-lc".to_owned(), cmd.to_owned()])
}

/// 根据前台进程名或窗口标题轻量识别常见 AI Agent CLI（按词边界匹配，避免 `pi`/`amp` 等短名误判）。
pub(super) fn detect_agent_name(tab: &TermTab) -> Option<&'static str> {
    const AGENTS: &[&str] = &[
        "claude",
        "codex",
        "agy",
        "gemini",
        "opencode",
        "copilot",
        "cursor-agent",
        "qwen",
        "kimi",
        "aider",
        "goose",
        "amp",
        "crush",
        "droid",
        "cline",
        "kiro-cli",
        "kiro",
        "openhands",
        "antigravity",
        "deepseek",
        "dsh",
        "pig",
        "pi",
    ];
    let match_text = |text: &str| -> Option<&'static str> {
        let lower = text.to_ascii_lowercase();
        for &agent in AGENTS {
            if agent.contains('-') {
                if lower.contains(agent) {
                    return Some(agent);
                }
            } else if lower
                .split(|c: char| !c.is_ascii_alphanumeric())
                .any(|tok| tok == agent)
            {
                return Some(agent);
            }
        }
        None
    };
    match_text(&tab.process).or_else(|| match_text(&tab.title))
}

/// 返回窗格当前有效状态 `(status, inferred)`：优先原生 OSC 7501，缺失时对已识别 Agent 做轻量屏幕启发式回退。
pub(super) fn effective_status(tab: &TermTab) -> Option<(ProgramStatus, bool)> {
    if let Some(status) = &tab.status {
        return Some((status.clone(), false));
    }
    let agent = detect_agent_name(tab)?;
    let tail: Vec<String> = tab
        .rows
        .iter()
        .rev()
        .map(|row| logical_text(row).trim())
        .filter(|s| !s.is_empty())
        .take(8)
        .map(|s| s.to_ascii_lowercase())
        .collect();
    let is_blocked = tail.iter().any(|line| {
        line.contains("[y/n]")
            || line.contains("(y/n)")
            || line.contains("allow once")
            || line.contains("allow always")
            || line.contains("do you want to")
            || line.contains("approve")
            || line.contains("permission")
            || line.contains("press enter")
            || line.contains("confirm")
            || line.contains("yes / no")
    });
    let is_working = !is_blocked
        && tail.iter().any(|line| {
            line.chars().any(|c| {
                matches!(
                    c,
                    '⠋' | '⠙' | '⠹' | '⠸' | '⠼' | '⠴' | '⠦' | '⠧' | '⠇' | '⠏'
                )
            }) || line.contains("esc to interrupt")
                || line.contains("thinking")
                || line.contains("working")
                || line.contains("running")
                || line.contains("searching")
                || line.contains("reading")
                || line.contains("writing")
                || line.contains("editing")
                || line.contains("generating")
        });
    let (state, kind) = if is_blocked {
        (StatusState::Blocked, Some(StatusKind::Permission))
    } else if is_working {
        (StatusState::Working, None)
    } else {
        (StatusState::Idle, None)
    };
    Some((
        ProgramStatus {
            state,
            kind,
            progress: None,
            app: Some(agent.to_owned()),
            title: None,
            msg: None,
        },
        true,
    ))
}

fn status_to_json(status: &ProgramStatus, inferred: bool) -> String {
    use crate::ipc::json_string;
    let state_str = match status.state {
        StatusState::Idle => "idle",
        StatusState::Done => "done",
        StatusState::Working => "working",
        StatusState::Error => "error",
        StatusState::Blocked => "blocked",
    };
    let mut out = format!("{{\"state\":\"{state_str}\"");
    if let Some(kind) = status.kind {
        let kind_str = match kind {
            StatusKind::Permission => "permission",
            StatusKind::Question => "question",
            StatusKind::Auth => "auth",
        };
        out.push_str(&format!(",\"kind\":\"{kind_str}\""));
    }
    if let Some(progress) = status.progress {
        out.push_str(&format!(",\"progress\":{progress}"));
    }
    if let Some(app) = status.app.as_deref().filter(|s| !s.is_empty()) {
        out.push_str(&format!(",\"app\":{}", json_string(app)));
    }
    if let Some(title) = status.title.as_deref().filter(|s| !s.is_empty()) {
        out.push_str(&format!(",\"title\":{}", json_string(title)));
    }
    if let Some(msg) = status.msg.as_deref().filter(|s| !s.is_empty()) {
        out.push_str(&format!(",\"msg\":{}", json_string(msg)));
    }
    if inferred {
        out.push_str(",\"inferred\":true");
    }
    out.push('}');
    out
}

fn last_finished_block_id(tab: &TermTab) -> Option<u32> {
    tab.blocks
        .iter()
        .rev()
        .find(|b| b.exit.is_some())
        .map(|b| b.id)
}

fn match_status_condition(
    until: crate::ipc::WaitCondition,
    state: StatusState,
) -> Option<&'static str> {
    use crate::ipc::WaitCondition;
    match (until, state) {
        (WaitCondition::Done, StatusState::Done) => Some("done"),
        (WaitCondition::Done, StatusState::Idle) => Some("idle"),
        (WaitCondition::Done, StatusState::Blocked) => Some("blocked"),
        (WaitCondition::Done, StatusState::Error) => Some("error"),
        (WaitCondition::Blocked, StatusState::Blocked) => Some("blocked"),
        (WaitCondition::Error, StatusState::Error) => Some("error"),
        (WaitCondition::Idle, StatusState::Idle) => Some("idle"),
        (WaitCondition::Idle, StatusState::Done) => Some("done"),
        (WaitCondition::Any, StatusState::Blocked) => Some("blocked"),
        (WaitCondition::Any, StatusState::Error) => Some("error"),
        (WaitCondition::Any, StatusState::Done) => Some("done"),
        (WaitCondition::Any, StatusState::Idle) => Some("idle"),
        _ => None,
    }
}

fn wait_condition_satisfied_now(
    tab: &TermTab,
    until: crate::ipc::WaitCondition,
) -> Option<&'static str> {
    if tab.ended.is_some() {
        return Some("exited");
    }
    let (status, _) = effective_status(tab)?;
    match_status_condition(until, status.state)
}

fn wait_condition_matched_event(
    tab: &TermTab,
    until: crate::ipc::WaitCondition,
    baseline_block_id: Option<u32>,
    event: WaitEvent,
) -> Option<&'static str> {
    use crate::ipc::WaitCondition;
    match event {
        WaitEvent::Exited => Some("exited"),
        WaitEvent::Disconnected => Some("disconnected"),
        WaitEvent::Closed => None,
        WaitEvent::Blocks => {
            let block = tab.blocks.iter().rev().find(|b| b.exit.is_some())?;
            if Some(block.id) == baseline_block_id {
                return None;
            }
            let failed = block.exit != Some(0);
            match until {
                WaitCondition::Done | WaitCondition::Idle | WaitCondition::Any => {
                    Some(if failed { "command_error" } else { "command_done" })
                }
                WaitCondition::Error if failed => Some("command_error"),
                _ => None,
            }
        }
        WaitEvent::Status | WaitEvent::Frame => {
            let (status, inferred) = effective_status(tab)?;
            if matches!(event, WaitEvent::Frame) && !inferred {
                return None;
            }
            match_status_condition(until, status.state)
        }
    }
}

fn wait_response_json(tab: &TermTab, event: &str) -> String {
    let mut out = format!(
        "{{\"ok\":true,\"pane\":{},\"event\":{},\"ended\":{}",
        tab.id,
        crate::ipc::json_string(event),
        if tab.ended.is_some() { "true" } else { "false" },
    );
    if let Some(agent) = detect_agent_name(tab) {
        out.push_str(&format!(",\"agent\":\"{agent}\""));
    }
    if let Some((status, inferred)) = effective_status(tab) {
        out.push_str(&format!(
            ",\"status\":{}",
            status_to_json(&status, inferred)
        ));
    }
    out.push('}');
    out
}
