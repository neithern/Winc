//! Agent 状态总览左侧边栏（参考 Winc 左侧边栏交互）：
//! 支持折叠/展开、平滑滑动、拖拽调宽、按紧急度排序、一键批准与防外部写入锁定。

use crate::i18n::{is_en, tr};
use super::*;

/// 左侧 Agent 总览边栏默认宽度（逻辑像素）。
pub(crate) const DEFAULT_SIDEBAR_WIDTH: f32 = 260.0;
/// 左侧 Agent 总览边栏展开/收起滑动动画时长。
pub(crate) const SIDEBAR_ANIM: Duration = Duration::from_millis(160);

/// Agent 状态总览边栏内的可点击命中项。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum AgentPanelHit {
    /// 右边缘分隔线拖拽热区（调整宽度 / 双击重置）。
    Resize,
    /// 切换「仅 Agent / 全部」筛选按钮。
    FilterAgents,
    /// 关闭边栏按钮（选目标模式下取消发送）。
    Close,
    /// 选中并聚焦指定窗格行（选目标模式下直接发送载荷）。
    Row(u16),
    /// 选目标模式下行右侧发送图标按钮。
    SendTarget(u16),
    /// 快捷发送 `y` 回车以批准 `blocked` 窗格。
    Approve(u16),
    /// 切换指定窗格的防外部写入锁。
    ToggleLock(u16),
    /// 边栏空白主体（阻止点击穿透到终端）。
    Sidebar,
}

/// 总览边栏中展示的单条窗格快照。
#[derive(Debug, Clone)]
pub(crate) struct AgentPanelEntry {
    pub pane_id: u16,
    pub tab_idx: usize,
    pub is_active: bool,
    pub agent_kind: Option<crate::agent_setup::AgentKind>,
    pub agent: Option<String>,
    pub tag: Option<String>,
    pub label: String,
    pub cwd: String,
    pub state: Option<StatusState>,
    pub kind: Option<StatusKind>,
    pub progress: Option<u8>,
    pub summary: String,
    pub locked: bool,
    pub ended: bool,
    pub priority: u8,
}

/// Agent 状态总览左侧边栏状态。
pub(crate) struct AgentPanelUi {
    /// 边栏是否展开。
    pub open: bool,
    /// 边栏宽度（逻辑像素）。
    pub width: f32,
    /// 是否仅显示检测到 Agent 的窗格。
    pub agents_only: bool,
    /// 是否因「发送给 Agent」多目标选择而临时自动展开（发送或取消后自动收起）。
    pub auto_opened_for_pick: bool,
    /// 展开/收起滑动动画 `(起始比例, 开始时刻)`。
    pub motion: Option<(f32, Instant)>,
    /// 当前键盘/鼠标选中的列表下标（选目标模式下用于键盘导航）。
    pub selected: usize,
    /// 列表纵向滚动偏移（逻辑像素）。
    pub scroll: f32,
    /// 最大滚动距离（绘制时更新）。
    pub max_scroll: f32,
    /// 若由「发送给 Agent」在多 Agent 场景下打开，则暂存待注入文本。
    pub pending_payload: Option<String>,
    /// 当前鼠标悬停命中项。
    pub hover: Option<AgentPanelHit>,
    /// 本帧绘制的命中区域列表（先加入的优先命中）。
    pub hits: Vec<(Rect, AgentPanelHit)>,
}

impl Default for AgentPanelUi {
    fn default() -> Self {
        Self {
            open: false,
            width: DEFAULT_SIDEBAR_WIDTH,
            agents_only: false,
            auto_opened_for_pick: false,
            motion: None,
            selected: 0,
            scroll: 0.0,
            max_scroll: 0.0,
            pending_payload: None,
            hover: None,
            hits: Vec::new(),
        }
    }
}

impl AgentPanelUi {
    /// 命中测试边栏内坐标。
    pub(crate) fn hit_at(&self, x: f32, y: f32) -> Option<AgentPanelHit> {
        self.hits
            .iter()
            .find(|(rect, _)| rect.contains(x, y))
            .map(|&(_, hit)| hit)
    }

    /// 返回指定命中项的绘制区域，用于悬停工具提示锚点定位。
    pub(crate) fn rect_of(&self, target: AgentPanelHit) -> Option<Rect> {
        self.hits
            .iter()
            .find(|&&(_, hit)| hit == target)
            .map(|&(rect, _)| rect)
    }

    /// 滚动列表。
    pub(crate) fn scroll_by(&mut self, dy: f32) {
        self.scroll = (self.scroll - dy).clamp(0.0, self.max_scroll);
    }
}

impl TincApp {
    /// 构建按紧急度排序的窗格总览列表（Blocked > Error > Working > Done > Agent Idle > 普通 Shell）。
    pub(crate) fn agent_panel_entries(&self) -> Vec<AgentPanelEntry> {
        let mut out = Vec::new();
        for (tab_idx, tab) in self.tabs.iter().enumerate() {
            let active_pane_id = tab.id;
            for pane in tab.split_order() {
                let is_active = tab_idx == self.active && pane.id == active_pane_id;
                let eff = effective_status(pane);
                let status = eff.as_ref().map(|(s, _)| s);
                let raw_agent = status
                    .and_then(|s| s.app.as_deref())
                    .filter(|s| !s.is_empty())
                    .or_else(|| ipc_ops::detect_agent_name(pane));
                let agent_kind = raw_agent.and_then(crate::agent_setup::AgentKind::from_name);
                let agent = agent_kind
                    .map(|k| k.display_name().to_owned())
                    .or_else(|| raw_agent.map(str::to_owned));
                let state = status.map(|s| s.state);
                let kind = status.and_then(|s| s.kind);
                let progress = status.and_then(|s| s.progress);
                let priority = match state {
                    Some(StatusState::Blocked) => 5,
                    Some(StatusState::Error) => 4,
                    Some(StatusState::Working) => 3,
                    Some(StatusState::Done) => 2,
                    Some(StatusState::Idle) if agent.is_some() => 1,
                    _ if agent.is_some() => 1,
                    _ => 0,
                };
                let summary = status
                    .and_then(|s| {
                        let parts: Vec<&str> = [s.title.as_deref(), s.msg.as_deref()]
                            .into_iter()
                            .flatten()
                            .map(str::trim)
                            .filter(|v| !v.is_empty())
                            .collect();
                        (!parts.is_empty()).then(|| parts.join(" · "))
                    })
                    .unwrap_or_else(|| last_nonempty_line(pane));
                let cwd = shorten_home_path(&String::from_utf8_lossy(&pane.cwd));
                out.push(AgentPanelEntry {
                    pane_id: pane.id,
                    tab_idx,
                    is_active,
                    agent_kind,
                    agent,
                    tag: self.pane_tags.get(&pane.id).cloned(),
                    label: pane.label().to_owned(),
                    cwd,
                    state,
                    kind,
                    progress,
                    summary,
                    locked: self.locked_panes.contains(&pane.id),
                    ended: pane.ended.is_some(),
                    priority,
                });
            }
        }
        // 在「选择目标 Agent 发送」模式下优先只展示其他运行中的 Agent 窗格。
        if self.agent_panel.pending_payload.is_some() {
            let active_id = self.tabs.get(self.active).map(|t| t.id);
            let agents_only: Vec<AgentPanelEntry> = out
                .iter()
                .filter(|e| !e.ended && e.agent.is_some() && Some(e.pane_id) != active_id)
                .cloned()
                .collect();
            if !agents_only.is_empty() {
                out = agents_only;
            }
        } else if self.agent_panel.agents_only {
            out.retain(|e| e.agent.is_some());
        }
        out.sort_by(|a, b| {
            b.priority
                .cmp(&a.priority)
                .then_with(|| a.ended.cmp(&b.ended))
                .then_with(|| a.tab_idx.cmp(&b.tab_idx))
                .then_with(|| a.pane_id.cmp(&b.pane_id))
        });
        out
    }

    /// 返回当前窗口内最紧急的 Agent 状态，用于顶栏边栏开关按钮的状态指示点。
    pub(crate) fn agent_panel_attention_level(&self) -> Option<StatusState> {
        let mut best: Option<(u8, StatusState)> = None;
        for tab in &self.tabs {
            for pane in tab.panes() {
                let Some((status, _)) = effective_status(pane) else {
                    continue;
                };
                let rank = match status.state {
                    StatusState::Blocked => 3,
                    StatusState::Error => 2,
                    StatusState::Working => 1,
                    _ => 0,
                };
                if rank > 0 && best.is_none_or(|(r, _)| rank > r) {
                    best = Some((rank, status.state));
                }
            }
        }
        best.map(|(_, s)| s)
    }

    /// 展开左侧 Agent 总览边栏（可选附带待发送给目标 Agent 的载荷）。
    pub(crate) fn open_agent_panel(&mut self, pending_payload: Option<String>) {
        if self.settings.open {
            self.close_settings();
        }
        let was_open = self.agent_panel.open;
        let from = self.agent_sidebar_shown();
        self.agent_panel.open = true;
        self.agent_panel.hover = None;
        if !was_open {
            self.agent_panel.selected = 0;
            self.agent_panel.scroll = 0.0;
            self.agent_panel.motion = self
                .animations_enabled()
                .then(|| (from, Instant::now()));
        }
        if let Some(payload) = pending_payload {
            self.agent_panel.auto_opened_for_pick = !was_open;
            self.agent_panel.pending_payload = Some(payload);
            self.agent_panel.selected = 0;
            self.set_focus(Focus::AgentPanel);
            self.reset_blink();
        }
        self.sync_terminal_sizes();
        self.mark_state_dirty();
        self.update_cursor_icon();
        self.request_redraw();
    }

    /// 收起左侧 Agent 总览边栏。
    pub(crate) fn close_agent_panel(&mut self) {
        if !self.agent_panel.open {
            return;
        }
        let from = self.agent_sidebar_shown();
        self.agent_panel.open = false;
        self.agent_panel.auto_opened_for_pick = false;
        self.agent_panel.hover = None;
        self.agent_panel.pending_payload = None;
        self.agent_panel.motion = self
            .animations_enabled()
            .then(|| (from, Instant::now()));
        self.settle_focus();
        self.sync_terminal_sizes();
        self.mark_state_dirty();
        self.update_cursor_icon();
        self.request_redraw();
    }

    /// 切换左侧 Agent 总览边栏开关（`⇧⌘A`）。
    pub(crate) fn toggle_agent_panel(&mut self) {
        if self.agent_panel.open {
            self.close_agent_panel();
        } else {
            self.open_agent_panel(None);
        }
    }

    /// 在边栏中点击或回车聚焦指定窗格（不关闭边栏，且保持键盘焦点在终端）。
    pub(crate) fn jump_to_pane(&mut self, pane_id: u16) {
        let _ = self.ipc_focus_pane(pane_id);
        if let Some(pane) = self.pane_by_id_mut(pane_id) {
            pane.mark_seen();
        }
        self.set_focus(Focus::Terminal);
        self.request_redraw();
    }

    /// 取消「选择目标 Agent 发送」模式；若边栏是为此临时展开的则自动收起。
    pub(crate) fn cancel_agent_pick(&mut self) {
        self.agent_panel.pending_payload = None;
        if self.agent_panel.auto_opened_for_pick {
            self.close_agent_panel();
        } else {
            self.set_focus(Focus::Terminal);
            self.request_redraw();
        }
    }

    /// 在面板内向指定窗格发送快捷回复文本（追加回车，人工操作不受外部写入锁限制）。
    pub(crate) fn send_quick_reply(&mut self, pane_id: u16, text: &str) {
        let mut bytes = text.as_bytes().to_vec();
        bytes.push(b'\r');
        self.send_bytes_to_pane(pane_id, bytes);
        self.request_redraw();
    }

    /// 将格式化载荷通过括号粘贴注入到指定目标 Agent 窗格，并聚焦该窗格。
    pub(crate) fn send_payload_to_pane(&mut self, target_pane: u16, payload: &str) {
        let Some(modes) = self
            .pane_by_id(target_pane)
            .filter(|p| p.ended.is_none())
            .map(|p| p.modes)
        else {
            self.error = Some(if is_en() { format!("Target pane {target_pane} is unavailable or exited") } else { format!("目标窗格 {target_pane} 不可用或已退出") });
            self.request_redraw();
            return;
        };
        let mut bytes = Vec::new();
        input::paste(payload, modes, &mut bytes);
        if !bytes.is_empty() {
            self.send_bytes_to_pane(target_pane, bytes);
            self.external_writes.insert(target_pane, Instant::now());
        }
        self.agent_panel.pending_payload = None;
        if self.agent_panel.auto_opened_for_pick {
            self.close_agent_panel();
        } else {
            self.set_focus(Focus::Terminal);
        }
        let _ = self.ipc_focus_pane(target_pane);
        self.request_redraw();
    }

    /// 列出当前窗口内可作为发送目标的运行中 Agent 窗格（排除当前来源窗格）。
    pub(crate) fn agent_target_panes(&self, exclude_pane: u16) -> Vec<(u16, String)> {
        let mut out = Vec::new();
        for tab in &self.tabs {
            for pane in tab.split_order() {
                if pane.id == exclude_pane || pane.ended.is_some() {
                    continue;
                }
                let raw_agent = pane
                    .status
                    .as_ref()
                    .and_then(|s| s.app.as_deref())
                    .filter(|s| !s.is_empty())
                    .or_else(|| ipc_ops::detect_agent_name(pane));
                let agent = raw_agent.map(|name| {
                    crate::agent_setup::AgentKind::from_name(name)
                        .map(|k| k.display_name().to_owned())
                        .unwrap_or_else(|| name.to_owned())
                });
                if let Some(agent) = agent {
                    let tag = self
                        .pane_tags
                        .get(&pane.id)
                        .map(|t| format!(" #{t}"))
                        .unwrap_or_default();
                    out.push((pane.id, if is_en() { format!("{agent} · Pane {}{tag}", pane.id) } else { format!("{agent} · 窗格 {}{tag}", pane.id) }));
                }
            }
        }
        out
    }

    /// 路由载荷到目标 Agent 窗格：单个目标直接注入；多个目标打开总览边栏选择；无目标弹出提示。
    fn route_payload_to_agent(&mut self, source_pane: u16, payload: String) {
        let targets = self.agent_target_panes(source_pane);
        match targets.as_slice() {
            [] => {
                self.error = Some(
                    tr("未检测到其他运行中的 Agent 窗格：请先在另一标签或分屏启动 Claude / Antigravity / Codex 等 CLI Agent", "No other running Agent pane detected: start a CLI Agent (Claude / Antigravity / Codex) in another tab or split first")
                        .to_owned(),
                );
                self.request_redraw();
            }
            [(only_id, _)] => {
                self.send_payload_to_pane(*only_id, &payload);
            }
            _ => {
                self.open_agent_panel(Some(payload));
            }
        }
    }

    /// 快捷键 `⇧⌘E`：优先发送当前选区给 Agent，无选区时发送最近一条失败（或已完成）命令块。
    pub(crate) fn send_to_agent_auto(&mut self) {
        let Some(tab) = self.tabs.get(self.active) else {
            return;
        };
        if self.has_selection_for(tab) {
            self.send_selection_to_agent();
            return;
        }
        let block_id = tab
            .blocks
            .iter()
            .rev()
            .find(|b| b.exit.is_some_and(|c| c != 0))
            .or_else(|| tab.blocks.iter().rev().find(|b| b.exit.is_some()))
            .or_else(|| tab.blocks.iter().rev().find(|b| b.output.is_some()))
            .map(|b| b.id);
        if let Some(id) = block_id {
            self.send_block_to_agent(id);
        } else {
            self.error = Some(tr("当前窗格没有选区或可发送的命令输出", "No selection or command output to send in this pane").to_owned());
            self.request_redraw();
        }
    }

    /// 将当前活动窗格的选中文本格式化并发送给 Agent 窗格。
    pub(crate) fn send_selection_to_agent(&mut self) {
        let Some((source_id, cwd, text)) = self.tabs.get(self.active).and_then(|tab| {
            let text = self.selected_text_for(tab, true).ok().flatten()?;
            let trimmed = text.trim();
            if trimmed.is_empty() {
                return None;
            }
            let cwd = String::from_utf8_lossy(&tab.cwd).into_owned();
            Some((tab.id, cwd, trimmed.to_owned()))
        }) else {
            self.error = Some(tr("当前没有选中的终端文本", "No terminal text selected").to_owned());
            self.request_redraw();
            return;
        };
        let payload = if cwd.is_empty() {
            if is_en() { format!("From terminal pane:\n```\n{text}\n```\n") } else { format!("以下来自终端窗格：\n```\n{text}\n```\n") }
        } else {
            if is_en() { format!("From terminal pane (cwd: {cwd}):\n```\n{text}\n```\n") } else { format!("以下来自终端窗格（目录：{cwd}）：\n```\n{text}\n```\n") }
        };
        self.route_payload_to_agent(source_id, payload);
    }

    /// 将指定 OSC 133 命令块（cwd + 命令 + 退出码 + 去 ANSI 输出）格式化并发送给 Agent 窗格。
    pub(crate) fn send_block_to_agent(&mut self, block_id: u32) {
        const MAX_LINES: usize = 120;
        let Some((source_id, payload)) = self.tabs.get(self.active).and_then(|tab| {
            let block = tab.blocks.iter().find(|b| b.id == block_id)?;
            let cmd = if !block.text.trim().is_empty() {
                block.text.trim().to_owned()
            } else {
                tab.line(block.command)
                    .map(|l| winc_pty::strip_ansi(l.trimmed()).into_owned())
                    .unwrap_or_default()
            };
            let cwd = if !block.cwd.is_empty() {
                String::from_utf8_lossy(&block.cwd).into_owned()
            } else {
                String::from_utf8_lossy(&tab.cwd).into_owned()
            };
            let screen_end = tab.history.1 + tab.rows.len() as u64;
            let out_start = block.output.unwrap_or(block.command);
            let out_end = block.end.unwrap_or(screen_end).min(screen_end);
            let start = out_end
                .saturating_sub(MAX_LINES as u64)
                .max(out_start)
                .max(tab.history.0);
            let mut lines = Vec::new();
            for l in start..out_end {
                if let Some(line) = tab.line(l) {
                    lines.push(winc_pty::strip_ansi(line.trimmed()).into_owned());
                }
            }
            while lines.last().is_some_and(|s| s.is_empty()) {
                lines.pop();
            }
            let output = lines.join("\n");
            let header = match block.exit {
                Some(code) if code != 0 => {
                    if is_en() { format!("Command failed (exit code {code}, cwd: {cwd}):") } else { format!("命令执行失败（退出码 {code}，目录：{cwd}）：") }
                }
                _ => if is_en() { format!("Command output (cwd: {cwd}):") } else { format!("命令输出（目录：{cwd}）：") },
            };
            let mut text = format!("{header}\n$ {cmd}\n");
            if !output.is_empty() {
                text.push_str("```\n");
                text.push_str(&output);
                text.push_str("\n```\n");
            }
            if block.exit.is_some_and(|c| c != 0) {
                text.push_str(tr("请帮我排查原因并给出修复方案。", "Please help diagnose the issue and suggest a fix."));
            }
            Some((tab.id, text))
        }) else {
            self.error = Some(tr("未找到可发送的命令块内容", "No command block content found to send").to_owned());
            self.request_redraw();
            return;
        };
        self.route_payload_to_agent(source_id, payload);
    }

    /// 处理焦点位于 Agent 面板（选目标模式）时的键盘导航事件。
    pub(super) fn on_key_agent_panel(&mut self, event: &KeyEvent) {
        let entries = self.agent_panel_entries();
        let count = entries.len();
        if count > 0 && self.agent_panel.selected >= count {
            self.agent_panel.selected = count - 1;
        }
        match &event.logical_key {
            Key::Named(NamedKey::Escape) => {
                if self.agent_panel.pending_payload.is_some() {
                    self.cancel_agent_pick();
                } else {
                    self.set_focus(Focus::Terminal);
                    self.request_redraw();
                }
            }
            Key::Named(NamedKey::ArrowUp) => {
                if count > 0 {
                    self.agent_panel.selected = if self.agent_panel.selected == 0 {
                        count - 1
                    } else {
                        self.agent_panel.selected - 1
                    };
                    self.request_redraw();
                }
            }
            Key::Named(NamedKey::ArrowDown) => {
                if count > 0 {
                    self.agent_panel.selected = (self.agent_panel.selected + 1) % count;
                    self.request_redraw();
                }
            }
            Key::Named(NamedKey::Enter) => {
                let Some(entry) = entries.get(self.agent_panel.selected) else {
                    return;
                };
                let pane_id = entry.pane_id;
                if let Some(payload) = self.agent_panel.pending_payload.clone() {
                    self.send_payload_to_pane(pane_id, &payload);
                } else {
                    self.jump_to_pane(pane_id);
                }
            }
            _ => {}
        }
    }
}

/// 提取窗格可见屏幕最后一条非空文本行作为状态摘要。
fn last_nonempty_line(tab: &TermTab) -> String {
    tab.rows
        .iter()
        .rev()
        .map(|row| logical_text(row).trim())
        .find(|s| !s.is_empty())
        .map(|s| winc_pty::strip_ansi(s).into_owned())
        .unwrap_or_default()
}

/// 将主目录前缀替换为 `~` 以便在紧凑列表行中展示。
fn shorten_home_path(path: &str) -> String {
    if path.is_empty() {
        return String::new();
    }
    if let Ok(home) = std::env::var("HOME")
        && !home.is_empty()
    {
        if path == home {
            return "~".to_owned();
        }
        if let Some(rest) = path.strip_prefix(&home)
            && rest.starts_with('/')
        {
            return format!("~{rest}");
        }
    }
    path.to_owned()
}
