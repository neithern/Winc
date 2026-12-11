//! 独立多窗口事件循环（基于 `winit` 的 `ApplicationHandler`）。

use std::sync::{Arc, mpsc};

use cpui_render::FontSystem;
use winc_config::{Config, WindowFrame};
use winit::application::ApplicationHandler;
use winit::dpi::{LogicalPosition, LogicalSize, PhysicalPosition, Position};
use winit::event::{Ime, WindowEvent};
use winit::event_loop::{ActiveEventLoop, ControlFlow, EventLoop, EventLoopProxy};
use winit::window::{Window, WindowId};

use crate::app::state::{DEFAULT_HEIGHT, DEFAULT_WIDTH, MIN_HEIGHT, MIN_WIDTH, SavedWindow, TincState};
use crate::app::{OpenTarget, TincApp, build_font_set};
use crate::ipc::IpcRequest;
use crate::menu::MenuCommand;
use crate::theme::Themes;

/// 窗口至少要有该尺寸（逻辑像素）留在显示器内（对齐 Winc `placement::VISIBLE_MARGIN`）。
const VISIBLE_MARGIN: f64 = 128.0;

/// 发往 Tinc 事件循环的自定义事件。
#[derive(Debug)]
pub enum TincEvent {
    /// 指定窗口的终端辅助进程 `winc-pty` 有新消息到达。
    Terminal(u32),
    /// 请求新建一个独立终端窗口（`⌘N`）。
    NewWindow,
    /// 指定窗口修改了配置，需同步到其他窗口。
    ConfigChanged(u32),
    /// 汇总所有普通窗口状态并写回 `state.json`。
    SaveState,
    /// 顶部菜单栏或右键菜单触发的命令。
    MenuCommand(MenuCommand),
    /// 本地 Unix Socket IPC 控制请求（供 `tinc` CLI 与 AI Agent 使用）。
    Ipc(IpcRequest, mpsc::Sender<String>),
    /// macOS 字符面板（表情与符号）等在按键外提交的原生文字。
    #[cfg(target_os = "macos")]
    NativeText(u32, String),
    /// 访达「打开方式」、拖到程序坞、`ssh://` 链接或「服务 → 在 Tinc 中打开」交来的目标。
    #[cfg(target_os = "macos")]
    OpenTargets(Vec<OpenTarget>),
    /// 后台 macOS 管理员授权安装/卸载 `/usr/local/bin/tinc` 完成。
    #[cfg(target_os = "macos")]
    ShellCommandDone(u32, crate::shell_command::Done),
    /// 全局热键或菜单触发显示/隐藏下拉终端。
    #[cfg(target_os = "macos")]
    ToggleQuickTerminal,
    /// 外观切换后在下一轮事件循环重摆红绿灯（AppKit 可能在外观通知返回后重设标题栏高度）。
    #[cfg(target_os = "macos")]
    RepositionTrafficLights(u32),
}

struct WindowSlot {
    key: u32,
    app: TincApp,
}

/// 校验并计算新建窗口的位置与尺寸（对齐 Winc `app/lifecycle/placement.rs`）。
fn place_window(
    frame: Option<WindowFrame>,
    event_loop: &ActiveEventLoop,
) -> (f64, f64, Option<Position>, bool) {
    let monitors: Vec<_> = event_loop
        .available_monitors()
        .map(|m| {
            let (at, size) = (m.position(), m.size());
            (
                f64::from(at.x),
                f64::from(at.y),
                f64::from(size.width),
                f64::from(size.height),
                m.scale_factor(),
            )
        })
        .collect();
    let primary = monitors
        .iter()
        .find(|m| (m.0, m.1) == (0.0, 0.0))
        .or_else(|| monitors.first());

    let Some(frame) = frame else {
        let mut width = DEFAULT_WIDTH;
        let mut height = DEFAULT_HEIGHT;
        if let Some(&(_, _, sw, sh, scale)) = primary {
            width = width.min(sw / scale);
            height = height.min(sh / scale);
        }
        return (width.max(MIN_WIDTH), height.max(MIN_HEIGHT), None, false);
    };

    let margin = VISIBLE_MARGIN * frame.scale;
    let reachable = |&&(sx, sy, sw, sh, _): &&(f64, f64, f64, f64, f64), (x, y): (f64, f64)| {
        let right = x + frame.width * frame.scale;
        let overlap = right.min(sx + sw) - x.max(sx);
        overlap >= margin && y >= sy && y <= sy + sh - margin
    };
    let found = frame
        .position
        .and_then(|at| Some((monitors.iter().find(|m| reachable(m, at))?, at)));
    let screen = found.map(|(m, _)| m).or(primary);

    let mut width = frame.width;
    let mut height = frame.height;
    if let Some(&(_, _, sw, sh, scale)) = screen {
        width = width.min(sw / scale);
        height = height.min(sh / scale);
    }
    let position = found.map(|(_, (x, y))| {
        if cfg!(target_os = "macos") {
            LogicalPosition::new(x / frame.scale, y / frame.scale).into()
        } else {
            PhysicalPosition::new(x, y).into()
        }
    });
    (
        width.max(MIN_WIDTH),
        height.max(MIN_HEIGHT),
        position,
        frame.maximized,
    )
}

/// Tinc 多窗口应用外壳。
pub struct TincShell {
    proxy: EventLoopProxy<TincEvent>,
    windows: Vec<WindowSlot>,
    next_key: u32,
    focused_key: Option<u32>,
    quick_key: Option<u32>,
    menus_installed: bool,
    config: Config,
    prefs: crate::app::settings::TincPrefs,
    themes: Arc<Themes>,
    font_system: Option<FontSystem>,
    pending_windows: Vec<SavedWindow>,
    initial_focused: usize,
    show_welcome_help: bool,
}

impl TincShell {
    fn new(proxy: EventLoopProxy<TincEvent>, config: Config, themes: Arc<Themes>) -> Self {
        let mut state = TincState::load();
        if let Some(dir) = crate::app::state::state_path()
            .as_deref()
            .and_then(winc_config::terminal_outputs_dir)
        {
            let keep = if config.terminal_restore_output == Some(false) {
                std::collections::HashSet::new()
            } else {
                state.output_names()
            };
            crate::app::output::prune_in_background(dir, keep);
        }
        let show_welcome_help = state.last_version.as_deref() != Some(winc_version::VERSION);
        if show_welcome_help {
            state.last_version = Some(winc_version::VERSION.to_owned());
            state.save();
        }
        let initial_focused = state.focused;
        let pending_windows = state.windows;
        Self {
            proxy,
            windows: Vec::new(),
            next_key: 0,
            focused_key: None,
            quick_key: None,
            menus_installed: false,
            config,
            prefs: crate::app::settings::TincPrefs::load(),
            themes,
            font_system: None,
            pending_windows,
            initial_focused,
            show_welcome_help,
        }
    }

    /// 汇总当前所有普通窗口状态与焦点索引并写回 `state.json`（对齐 Winc `b0c9d1c8` / `797b66f6`）。
    fn save_all_windows(&mut self, flush_outputs: bool) {
        let has_open_normal = self
            .windows
            .iter()
            .any(|s| !s.app.is_quick_terminal && !s.app.should_close);
        let mut saved = Vec::new();
        let mut focused = 0usize;
        for slot in &mut self.windows {
            if slot.app.is_quick_terminal {
                continue;
            }
            if has_open_normal && slot.app.should_close {
                continue;
            }
            if flush_outputs {
                slot.app.record_terminal_outputs();
            }
            if let Some(snapshot) = slot.app.snapshot_state() {
                if self.focused_key == Some(slot.key) {
                    focused = saved.len();
                }
                saved.push(snapshot);
            }
        }
        if saved.is_empty() {
            return;
        }
        let state = TincState {
            last_version: Some(winc_version::VERSION.to_owned()),
            focused: focused.min(saved.len().saturating_sub(1)),
            windows: saved,
        };
        state.save();
    }

    fn spawn_window(&mut self, event_loop: &ActiveEventLoop) -> Option<u32> {
        self.spawn_window_inner(event_loop, false, None)
    }

    fn spawn_window_inner(
        &mut self,
        event_loop: &ActiveEventLoop,
        quick: bool,
        restored: Option<SavedWindow>,
    ) -> Option<u32> {
        let font_system = match &self.font_system {
            Some(fs) => fs.clone(),
            None => match FontSystem::new(&build_font_set(&self.config)) {
                Ok(fs) => {
                    self.font_system = Some(fs.clone());
                    fs
                }
                Err(err) => {
                    if crate::i18n::is_en() {
                        eprintln!("tinc: failed to initialize font system: {err}");
                    } else {
                        eprintln!("tinc: 无法初始化字体系统：{err}");
                    }
                    if self.windows.is_empty() {
                        event_loop.exit();
                    }
                    return None;
                }
            },
        };
        let key = self.next_key;
        self.next_key += 1;
        let proxy = self.proxy.clone();
        let wake = Arc::new(move || {
            let _ = proxy.send_event(TincEvent::Terminal(key));
        });
        let new_window_proxy = self.proxy.clone();
        let open_window = Arc::new(move || {
            let _ = new_window_proxy.send_event(TincEvent::NewWindow);
        });
        let cfg_proxy = self.proxy.clone();
        let notify_config = Arc::new(move || {
            let _ = cfg_proxy.send_event(TincEvent::ConfigChanged(key));
        });
        let save_proxy = self.proxy.clone();
        let save_state_cb = Arc::new(move || {
            let _ = save_proxy.send_event(TincEvent::SaveState);
        });
        #[cfg(target_os = "macos")]
        let notify_shell_command = {
            let sc_proxy = self.proxy.clone();
            Arc::new(move |done| {
                let _ = sc_proxy.send_event(TincEvent::ShellCommandDone(key, done));
            })
        };
        let restored = if quick { None } else { restored };
        let frame = if quick || self.config.restore_window == Some(false) {
            None
        } else {
            restored.as_ref().and_then(|s| s.window)
        };
        let (width, height, position, maximized) = place_window(frame, event_loop);
        let mut app = TincApp::new(
            key,
            self.config.clone(),
            Arc::clone(&self.themes),
            font_system,
            wake,
            open_window,
            notify_config,
            save_state_cb,
            #[cfg(target_os = "macos")]
            notify_shell_command,
            restored,
        );
        app.is_quick_terminal = quick;
        app.prefs = self.prefs.clone();
        if !quick && std::mem::take(&mut self.show_welcome_help) {
            app.set_welcome_help_replay(crate::cli::welcome_help_replay());
        }
        #[allow(unused_mut)]
        let mut attrs = Window::default_attributes()
            .with_title("Tinc")
            .with_inner_size(LogicalSize::new(width, height))
            .with_min_inner_size(LogicalSize::new(MIN_WIDTH, MIN_HEIGHT))
            .with_visible(false)
            .with_maximized(maximized && cfg!(not(windows)));
        if let Some(pos) = position {
            attrs = attrs.with_position(pos);
        }
        #[cfg(target_os = "macos")]
        {
            use winit::platform::macos::WindowAttributesExtMacOS;
            attrs = attrs
                .with_titlebar_transparent(true)
                .with_title_hidden(true)
                .with_fullsize_content_view(true);
        }
        match event_loop.create_window(attrs) {
            Ok(window) => {
                let window = Arc::new(window);
                window.set_ime_allowed(true);
                #[cfg(target_os = "macos")]
                {
                    crate::macos::keep_title_bar_drags(&window);
                    if quick {
                        crate::macos::configure_quick_window(&window);
                    }
                    let text_proxy = self.proxy.clone();
                    crate::macos::hook_text_input(&window, move |text| {
                        let _ = text_proxy.send_event(TincEvent::NativeText(key, text));
                    });
                }
                app.attach_window(window);
                self.windows.push(WindowSlot { key, app });
                if quick {
                    self.quick_key = Some(key);
                } else {
                    self.focused_key = Some(key);
                }
                Some(key)
            }
            Err(err) => {
                if crate::i18n::is_en() {
                    eprintln!("tinc: failed to create window: {err}");
                } else {
                    eprintln!("tinc: 无法创建窗口：{err}");
                }
                if self.windows.is_empty() {
                    event_loop.exit();
                }
                None
            }
        }
    }

    fn sync_config_from(&mut self, from_key: u32) {
        let Some((config, prefs)) = self
            .windows
            .iter()
            .find(|s| s.key == from_key)
            .map(|s| (s.app.config.clone(), s.app.prefs.clone()))
        else {
            return;
        };
        let hotkey_changed = self.prefs.quick_terminal_hotkey != prefs.quick_terminal_hotkey;
        let language_changed = self.config.language != config.language;
        self.config = config.clone();
        self.prefs = prefs.clone();
        if language_changed {
            crate::i18n::apply_choice(config.language);
            #[cfg(target_os = "macos")]
            crate::macos::rebuild_menus();
        }
        #[cfg(target_os = "macos")]
        if hotkey_changed {
            crate::macos::update_quick_hotkey(prefs.quick_terminal_hotkey);
        }
        #[cfg(not(target_os = "macos"))]
        let _ = hotkey_changed;
        for slot in &mut self.windows {
            if slot.key != from_key {
                slot.app.adopt_config(config.clone());
                slot.app.adopt_prefs(prefs.clone());
            }
            #[cfg(target_os = "macos")]
            let _ = self.proxy.send_event(TincEvent::RepositionTrafficLights(slot.key));
        }
    }

    #[cfg(target_os = "macos")]
    fn toggle_quick_terminal(&mut self, event_loop: &ActiveEventLoop) {
        if let Some(qkey) = self.quick_key
            && let Some(slot) = self.windows.iter().find(|s| s.key == qkey)
            && let Some(window) = &slot.app.window
            && crate::macos::is_window_visible_and_active(window)
        {
            let other_visible = self.windows.iter().any(|s| {
                s.key != qkey
                    && !s.app.should_close
                    && s.app
                        .window
                        .as_ref()
                        .is_some_and(|w| crate::macos::is_window_visible(w))
            });
            crate::macos::hide_quick_window(window, !other_visible);
            return;
        }
        let qkey = match self.quick_key {
            Some(k) if self.windows.iter().any(|s| s.key == k && !s.app.should_close) => k,
            _ => match self.spawn_window_inner(event_loop, true, None) {
                Some(k) => k,
                None => return,
            },
        };
        if let Some(slot) = self.windows.iter().find(|s| s.key == qkey)
            && let Some(window) = &slot.app.window
        {
            crate::macos::show_quick_window(window, self.prefs.quick_terminal_height);
            self.focused_key = Some(qkey);
        }
    }

    fn target_window_mut(&mut self) -> Option<&mut TincApp> {
        if let Some(key) = self.focused_key
            && let Some(pos) = self.windows.iter().position(|s| s.key == key)
        {
            return Some(&mut self.windows[pos].app);
        }
        self.windows.first_mut().map(|s| &mut s.app)
    }

    fn drop_closed(&mut self, event_loop: &ActiveEventLoop) {
        let any_closing = self.windows.iter().any(|slot| slot.app.should_close);
        if !any_closing {
            return;
        }
        self.save_all_windows(true);
        for slot in &mut self.windows {
            if slot.app.should_close {
                // 先释放挂载在 NSView 上的渲染器，再隐藏窗口，避免析构顺序倒置与
                // `windowShouldClose:` 栈帧内直接释放 NSWindow 触发 NSThemeFrame 崩溃。
                slot.app.renderer = None;
                if let Some(window) = &slot.app.window {
                    window.set_visible(false);
                }
            }
        }
        if self.windows.iter().all(|slot| slot.app.should_close) {
            event_loop.exit();
        }
    }

    fn resolve_ipc_pane(
        &self,
        pane: Option<u16>,
        tag: Option<&str>,
    ) -> Result<Option<u16>, String> {
        if let Some(id) = pane {
            return Ok(Some(id));
        }
        if let Some(tag) = tag.map(str::trim).filter(|s| !s.is_empty()) {
            if let Some(id) = self
                .windows
                .iter()
                .find_map(|s| s.app.ipc_find_pane_by_tag(tag))
            {
                return Ok(Some(id));
            }
            return Err(if crate::i18n::is_en() {
                format!("No pane found with tag '{tag}'")
            } else {
                format!("未找到标签为 '{tag}' 的窗格")
            });
        }
        Ok(None)
    }

    fn handle_ipc(
        &mut self,
        req: IpcRequest,
        reply: mpsc::Sender<String>,
        event_loop: &ActiveEventLoop,
    ) {
        match req {
            IpcRequest::List => {
                let mut panes = Vec::new();
                for slot in &self.windows {
                    let focused = self.focused_key == Some(slot.key);
                    panes.extend(slot.app.ipc_panes_json(slot.key, focused));
                }
                let _ = reply.send(format!(r#"{{"ok":true,"panes":[{}]}}"#, panes.join(",")));
            }
            IpcRequest::New { cwd, cmd, tag } => {
                if self.windows.is_empty() {
                    self.spawn_window(event_loop);
                }
                let Some(app) = self.target_window_mut() else {
                    let _ = reply.send(crate::ipc::json_error(crate::i18n::tr("无可用窗口", "No window available")));
                    return;
                };
                let pane = app.ipc_new_tab(cwd.as_deref(), cmd.as_deref(), tag.as_deref());
                let _ = reply.send(format!(r#"{{"ok":true,"pane":{pane}}}"#));
            }
            IpcRequest::Split {
                pane,
                target_tag,
                direction,
                cwd,
                cmd,
                tag,
            } => {
                let resolved = match self.resolve_ipc_pane(pane, target_tag.as_deref()) {
                    Ok(v) => v,
                    Err(err) => {
                        let _ = reply.send(crate::ipc::json_error(&err));
                        return;
                    }
                };
                let target = if let Some(id) = resolved {
                    self.windows
                        .iter_mut()
                        .find(|s| s.app.ipc_has_pane(id))
                        .map(|s| &mut s.app)
                } else {
                    self.target_window_mut()
                };
                let Some(app) = target else {
                    let _ = reply.send(crate::ipc::json_error(crate::i18n::tr("未找到目标窗格", "Target pane not found")));
                    return;
                };
                let resp = match app.ipc_split_pane(
                    resolved,
                    direction,
                    cwd.as_deref(),
                    cmd.as_deref(),
                    tag.as_deref(),
                ) {
                    Ok(new_id) => format!(r#"{{"ok":true,"pane":{new_id}}}"#),
                    Err(err) => crate::ipc::json_error(&err),
                };
                let _ = reply.send(resp);
            }
            IpcRequest::Send {
                pane,
                tag,
                text,
                enter,
                wait,
                timeout_ms,
            } => {
                let resolved = match self.resolve_ipc_pane(pane, tag.as_deref()) {
                    Ok(v) => v,
                    Err(err) => {
                        let _ = reply.send(crate::ipc::json_error(&err));
                        return;
                    }
                };
                let target = if let Some(id) = resolved {
                    self.windows
                        .iter_mut()
                        .find(|s| s.app.ipc_has_pane(id))
                        .map(|s| &mut s.app)
                } else {
                    self.target_window_mut()
                };
                let Some(app) = target else {
                    let _ = reply.send(crate::ipc::json_error(crate::i18n::tr("未找到目标窗格", "Target pane not found")));
                    return;
                };
                if let Some(cond) = wait {
                    app.ipc_send_and_wait(resolved, &text, enter, cond, timeout_ms, reply);
                } else {
                    let resp = match app.ipc_send_input(resolved, &text, enter) {
                        Ok(id) => format!(r#"{{"ok":true,"pane":{id}}}"#),
                        Err(err) => crate::ipc::json_error(&err),
                    };
                    let _ = reply.send(resp);
                }
            }
            IpcRequest::Wait {
                pane,
                panes,
                tag,
                tags,
                mode,
                until,
                timeout_ms,
            } => {
                let mut resolved_ids: Vec<u16> = Vec::new();
                for id in panes {
                    if !resolved_ids.contains(&id) {
                        resolved_ids.push(id);
                    }
                }
                for t in &tags {
                    match self.resolve_ipc_pane(None, Some(t.as_str())) {
                        Ok(Some(id)) => {
                            if !resolved_ids.contains(&id) {
                                resolved_ids.push(id);
                            }
                        }
                        Ok(None) => {}
                        Err(err) => {
                            let _ = reply.send(crate::ipc::json_error(&err));
                            return;
                        }
                    }
                }
                if resolved_ids.is_empty() {
                    let resolved = match self.resolve_ipc_pane(pane, tag.as_deref()) {
                        Ok(v) => v,
                        Err(err) => {
                            let _ = reply.send(crate::ipc::json_error(&err));
                            return;
                        }
                    };
                    let target = if let Some(id) = resolved {
                        self.windows
                            .iter_mut()
                            .find(|s| s.app.ipc_has_pane(id))
                            .map(|s| &mut s.app)
                    } else {
                        self.target_window_mut()
                    };
                    let Some(app) = target else {
                        let _ = reply.send(crate::ipc::json_error(crate::i18n::tr("未找到目标窗格", "Target pane not found")));
                        return;
                    };
                    app.ipc_wait_pane(resolved, until, timeout_ms, reply);
                    return;
                }
                if resolved_ids.len() == 1 {
                    let id = resolved_ids[0];
                    let Some(app) = self
                        .windows
                        .iter_mut()
                        .find(|s| s.app.ipc_has_pane(id))
                        .map(|s| &mut s.app)
                    else {
                        let _ = reply.send(crate::ipc::json_error(&if crate::i18n::is_en() { format!("Pane {id} not found") } else { format!("未找到窗格 {id}") }));
                        return;
                    };
                    app.ipc_wait_pane(Some(id), until, timeout_ms, reply);
                    return;
                }
                for &id in &resolved_ids {
                    if !self.windows.iter().any(|s| s.app.ipc_has_pane(id)) {
                        let _ = reply.send(crate::ipc::json_error(&if crate::i18n::is_en() { format!("Pane {id} not found") } else { format!("未找到窗格 {id}") }));
                        return;
                    }
                }
                let count = resolved_ids.len();
                let (agg_tx, agg_rx) = mpsc::channel::<String>();
                for id in resolved_ids {
                    if let Some(slot) = self.windows.iter_mut().find(|s| s.app.ipc_has_pane(id)) {
                        slot.app
                            .ipc_wait_pane(Some(id), until, timeout_ms, agg_tx.clone());
                    }
                }
                drop(agg_tx);
                let ms = timeout_ms
                    .unwrap_or(crate::ipc::DEFAULT_WAIT_TIMEOUT_MS)
                    .clamp(100, crate::ipc::MAX_WAIT_TIMEOUT_MS);
                let overall = std::time::Duration::from_millis(ms.saturating_add(1_200));
                let _ = std::thread::Builder::new()
                    .name("tinc-wait-agg".to_owned())
                    .spawn(move || match mode {
                        crate::ipc::WaitMode::Any => {
                            let resp = agg_rx
                                .recv_timeout(overall)
                                .unwrap_or_else(|_| crate::ipc::json_error("wait_timeout"));
                            let _ = reply.send(resp);
                        }
                        crate::ipc::WaitMode::All => {
                            let deadline = std::time::Instant::now() + overall;
                            let mut results = Vec::with_capacity(count);
                            while results.len() < count {
                                let rem = deadline.saturating_duration_since(std::time::Instant::now());
                                if rem.is_zero() {
                                    break;
                                }
                                match agg_rx.recv_timeout(rem) {
                                    Ok(item) => results.push(item),
                                    Err(_) => break,
                                }
                            }
                            let all_ok = results.len() == count
                                && results.iter().all(|r| r.contains(r#""ok":true"#));
                            let _ = reply.send(format!(
                                r#"{{"ok":{},"mode":"all","results":[{}]}}"#,
                                if all_ok { "true" } else { "false" },
                                results.join(",")
                            ));
                        }
                    });
            }
            IpcRequest::Capture {
                pane,
                tag,
                lines,
                last_command,
            } => {
                let resolved = match self.resolve_ipc_pane(pane, tag.as_deref()) {
                    Ok(v) => v,
                    Err(err) => {
                        let _ = reply.send(crate::ipc::json_error(&err));
                        return;
                    }
                };
                let target = if let Some(id) = resolved {
                    self.windows
                        .iter()
                        .find(|s| s.app.ipc_has_pane(id))
                        .map(|s| &s.app)
                } else if let Some(key) = self.focused_key {
                    self.windows
                        .iter()
                        .find(|s| s.key == key)
                        .or_else(|| self.windows.first())
                        .map(|s| &s.app)
                } else {
                    self.windows.first().map(|s| &s.app)
                };
                let Some(app) = target else {
                    let _ = reply.send(crate::ipc::json_error(crate::i18n::tr("未找到目标窗格", "Target pane not found")));
                    return;
                };
                let resp = if last_command {
                    match app.ipc_capture_last_command(resolved, lines) {
                        Ok(json) => json,
                        Err(err) => crate::ipc::json_error(&err),
                    }
                } else {
                    match app.ipc_capture(resolved, lines) {
                        Ok((id, text)) => format!(
                            r#"{{"ok":true,"pane":{id},"text":{}}}"#,
                            crate::ipc::json_string(&text)
                        ),
                        Err(err) => crate::ipc::json_error(&err),
                    }
                };
                let _ = reply.send(resp);
            }
            IpcRequest::Focus { pane, tag } => {
                let resolved = match self.resolve_ipc_pane(pane, tag.as_deref()) {
                    Ok(Some(id)) => id,
                    Ok(None) => {
                        let _ = reply.send(crate::ipc::json_error(crate::i18n::tr("请指定目标窗格或标签", "Please specify a target pane or tag")));
                        return;
                    }
                    Err(err) => {
                        let _ = reply.send(crate::ipc::json_error(&err));
                        return;
                    }
                };
                let Some(pos) = self.windows.iter().position(|s| s.app.ipc_has_pane(resolved))
                else {
                    let _ = reply.send(crate::ipc::json_error(crate::i18n::tr("未找到目标窗格", "Target pane not found")));
                    return;
                };
                let key = self.windows[pos].key;
                self.focused_key = Some(key);
                let resp = match self.windows[pos].app.ipc_focus_pane(resolved) {
                    Ok(()) => format!(r#"{{"ok":true,"pane":{resolved}}}"#),
                    Err(err) => crate::ipc::json_error(&err),
                };
                let _ = reply.send(resp);
            }
            IpcRequest::Close { pane, tag } => {
                let resolved = match self.resolve_ipc_pane(pane, tag.as_deref()) {
                    Ok(v) => v,
                    Err(err) => {
                        let _ = reply.send(crate::ipc::json_error(&err));
                        return;
                    }
                };
                let target = if let Some(id) = resolved {
                    self.windows
                        .iter_mut()
                        .find(|s| s.app.ipc_has_pane(id))
                        .map(|s| &mut s.app)
                } else {
                    self.target_window_mut()
                };
                let Some(app) = target else {
                    let _ = reply.send(crate::ipc::json_error(crate::i18n::tr("未找到目标窗格", "Target pane not found")));
                    return;
                };
                let resp = match app.ipc_close_pane(resolved) {
                    Ok(id) => format!(r#"{{"ok":true,"pane":{id},"closed":true}}"#),
                    Err(err) => crate::ipc::json_error(&err),
                };
                let _ = reply.send(resp);
            }
            IpcRequest::Tag { pane, tag } => {
                let target = if let Some(id) = pane {
                    self.windows
                        .iter_mut()
                        .find(|s| s.app.ipc_has_pane(id))
                        .map(|s| &mut s.app)
                } else {
                    self.target_window_mut()
                };
                let Some(app) = target else {
                    let _ = reply.send(crate::ipc::json_error(crate::i18n::tr("未找到目标窗格", "Target pane not found")));
                    return;
                };
                let resp = match app.ipc_set_tag(pane, &tag) {
                    Ok(id) => format!(
                        r#"{{"ok":true,"pane":{id},"tag":{}}}"#,
                        crate::ipc::json_string(tag.trim())
                    ),
                    Err(err) => crate::ipc::json_error(&err),
                };
                let _ = reply.send(resp);
            }
            IpcRequest::Preview {
                paths,
                close,
                ..
            } => {
                if close {
                    let _ = reply.send(r#"{"ok":true,"closed":true}"#.to_owned());
                } else {
                    let resolved: Vec<std::path::PathBuf> =
                        paths.into_iter().map(std::path::PathBuf::from).collect();
                    let count = resolved.len();
                    crate::app::open_paths_with_system(&resolved);
                    let _ = reply.send(format!(r#"{{"ok":true,"count":{count}}}"#));
                }
            }
        }
    }

    /// 取消最小化并将指定窗口带到前台聚焦（对齐 Winc `d832180b`）。
    fn raise_window(&mut self, key: u32) {
        self.focused_key = Some(key);
        if let Some(slot) = self.windows.iter().find(|s| s.key == key)
            && let Some(window) = &slot.app.window
        {
            window.set_minimized(false);
            window.focus_window();
        }
    }

    fn jump_next_attention(&mut self) {
        if let Some(app) = self.target_window_mut()
            && app.jump_next_attention()
        {
            return;
        }
        let mut best: Option<(u8, usize)> = None;
        for (idx, slot) in self.windows.iter().enumerate() {
            if let Some(prio) = slot.app.top_attention_priority()
                && best.is_none_or(|(bp, _)| prio > bp)
            {
                best = Some((prio, idx));
            }
        }
        if let Some((_, idx)) = best {
            let key = self.windows[idx].key;
            self.focused_key = Some(key);
            let _ = self.windows[idx].app.jump_next_attention();
        }
    }
}

impl ApplicationHandler<TincEvent> for TincShell {
    fn resumed(&mut self, event_loop: &ActiveEventLoop) {
        if !self.menus_installed {
            self.menus_installed = true;
            #[cfg(target_os = "macos")]
            {
                let proxy = self.proxy.clone();
                crate::macos::install_menus(move |cmd| {
                    let _ = proxy.send_event(TincEvent::MenuCommand(cmd));
                });
                let hotkey_proxy = self.proxy.clone();
                crate::macos::install_quick_hotkey(self.prefs.quick_terminal_hotkey, move || {
                    let _ = hotkey_proxy.send_event(TincEvent::ToggleQuickTerminal);
                });
            }
        }
        if self.windows.is_empty() {
            let pending = std::mem::take(&mut self.pending_windows);
            if pending.is_empty() {
                self.spawn_window(event_loop);
            } else {
                let mut keys = Vec::with_capacity(pending.len());
                for saved_win in pending {
                    if let Some(key) = self.spawn_window_inner(event_loop, false, Some(saved_win)) {
                        keys.push(key);
                    }
                }
                if let Some(&focus_key) = keys
                    .get(self.initial_focused)
                    .or_else(|| keys.last())
                {
                    self.raise_window(focus_key);
                }
            }
        }
    }

    fn user_event(&mut self, event_loop: &ActiveEventLoop, event: TincEvent) {
        match event {
            TincEvent::Terminal(key) => {
                if let Some(slot) = self.windows.iter_mut().find(|s| s.key == key) {
                    slot.app.poll_terminal();
                }
            }
            TincEvent::NewWindow => {
                if let Some(key) = self.spawn_window(event_loop) {
                    self.raise_window(key);
                }
            }
            TincEvent::ConfigChanged(key) => {
                self.sync_config_from(key);
            }
            TincEvent::SaveState => {
                self.save_all_windows(false);
            }
            TincEvent::MenuCommand(cmd) => match cmd {
                MenuCommand::NewWindow => {
                    if let Some(key) = self.spawn_window(event_loop) {
                        self.raise_window(key);
                    }
                }
                MenuCommand::NextAttention => self.jump_next_attention(),
                MenuCommand::ToggleQuickTerminal => {
                    #[cfg(target_os = "macos")]
                    self.toggle_quick_terminal(event_loop);
                }
                other => {
                    if let Some(app) = self.target_window_mut() {
                        app.execute_menu_command(other);
                    }
                }
            },
            TincEvent::Ipc(req, reply) => {
                self.handle_ipc(req, reply, event_loop);
            }
            #[cfg(target_os = "macos")]
            TincEvent::NativeText(key, text) => {
                if let Some(slot) = self.windows.iter_mut().find(|s| s.key == key) {
                    slot.app.on_ime_commit(&text);
                }
            }
            #[cfg(target_os = "macos")]
            TincEvent::OpenTargets(targets) => {
                if self.windows.is_empty() {
                    self.spawn_window(event_loop);
                }
                if let Some(key) = self
                    .focused_key
                    .or_else(|| self.windows.first().map(|s| s.key))
                {
                    if let Some(slot) = self.windows.iter_mut().find(|s| s.key == key) {
                        slot.app.open_targets(&targets);
                    }
                    self.raise_window(key);
                }
            }
            #[cfg(target_os = "macos")]
            TincEvent::ShellCommandDone(key, done) => {
                if let Some(slot) = self.windows.iter_mut().find(|s| s.key == key) {
                    slot.app.on_shell_command_done(done);
                }
            }
            #[cfg(target_os = "macos")]
            TincEvent::ToggleQuickTerminal => {
                self.toggle_quick_terminal(event_loop);
            }
            #[cfg(target_os = "macos")]
            TincEvent::RepositionTrafficLights(key) => {
                if let Some(slot) = self.windows.iter_mut().find(|s| s.key == key) {
                    slot.app.place_traffic_lights();
                    slot.app.request_redraw();
                }
            }
        }
        self.drop_closed(event_loop);
    }

    fn window_event(&mut self, event_loop: &ActiveEventLoop, id: WindowId, event: WindowEvent) {
        let Some(pos) = self
            .windows
            .iter()
            .position(|s| s.app.window.as_ref().is_some_and(|w| w.id() == id))
        else {
            return;
        };
        let key = self.windows[pos].key;
        if matches!(event, WindowEvent::Focused(true)) {
            self.focused_key = Some(key);
        }
        let app = &mut self.windows[pos].app;
        if app.should_close {
            return;
        }
        match event {
            WindowEvent::CloseRequested => {
                app.request_close_window();
            }
            WindowEvent::Moved(_) => {
                app.on_moved();
            }
            WindowEvent::Resized(_) | WindowEvent::ScaleFactorChanged { .. } => {
                app.on_resized();
            }
            WindowEvent::ThemeChanged(theme) => {
                app.apply_system_theme(theme);
                #[cfg(target_os = "macos")]
                let _ = self.proxy.send_event(TincEvent::RepositionTrafficLights(key));
            }
            WindowEvent::Focused(focused) => {
                app.on_focus(focused);
                #[cfg(target_os = "macos")]
                if !focused
                    && Some(key) == self.quick_key
                    && self.prefs.quick_terminal_hide_on_blur
                    && !app.settings.open
                    && app.confirm.is_none()
                    && let Some(window) = &app.window
                    && crate::macos::is_window_visible(window)
                {
                    crate::macos::hide_quick_window(window, false);
                }
            }
            WindowEvent::ModifiersChanged(mods) => {
                app.on_modifiers_changed(mods.state());
            }
            WindowEvent::DroppedFile(path) => {
                app.on_dropped_file(&path);
            }
            WindowEvent::KeyboardInput {
                event,
                is_synthetic: false,
                ..
            } => {
                app.track_option_side(&event);
                #[cfg(target_os = "macos")]
                let event = crate::macos::with_inserted_text(event);
                app.on_key(&event);
            }
            WindowEvent::Ime(Ime::Preedit(text, cursor)) => {
                app.on_ime_preedit(&text, cursor);
            }
            WindowEvent::Ime(Ime::Commit(text)) => {
                app.on_ime_commit(&text);
            }
            WindowEvent::CursorMoved { position, .. } => {
                let scale = app.renderer.as_ref().map_or(1.0, |r| r.scale());
                app.on_cursor_moved(position.x as f32 / scale, position.y as f32 / scale);
            }
            WindowEvent::CursorLeft { .. } => {
                app.on_cursor_left();
            }
            WindowEvent::MouseInput { state, button, .. } => {
                app.on_mouse_input(state, button);
            }
            WindowEvent::MouseWheel { delta, phase, .. } => {
                app.on_wheel(delta, phase);
            }
            WindowEvent::PinchGesture { delta, .. } => {
                app.on_pinch(delta as f32);
            }
            WindowEvent::RedrawRequested => {
                app.redraw();
            }
            _ => {}
        }
        app.settle_focus();
        self.drop_closed(event_loop);
    }

    fn about_to_wait(&mut self, event_loop: &ActiveEventLoop) {
        // 在 window_event 完全返回 AppKit 后再真正释放已关闭窗口，避免在
        // `windowShouldClose:` 回调栈内析构 NSWindow / NSThemeFrame。
        if self.windows.iter().any(|slot| slot.app.should_close) {
            self.windows.retain(|slot| !slot.app.should_close);
            if self.windows.is_empty() {
                event_loop.exit();
                return;
            }
        }
        let wake = self
            .windows
            .iter_mut()
            .filter_map(|slot| slot.app.next_wake())
            .min();
        event_loop.set_control_flow(wake.map_or(ControlFlow::Wait, ControlFlow::WaitUntil));
    }

    fn exiting(&mut self, _event_loop: &ActiveEventLoop) {
        self.save_all_windows(true);
    }
}

/// 启动 Tinc 事件循环。
pub fn run() {
    crate::shell_command::enter_real_path();
    let config = crate::paths::config_path()
        .and_then(|path| Config::reload_from(&path).map(|(c, _)| c))
        .unwrap_or_default();
    crate::i18n::apply_choice(config.language);
    let themes_dir = crate::paths::themes_dir();
    let (themes, _) = Themes::load(themes_dir.as_deref());
    let themes = Arc::new(themes);
    let event_loop = match EventLoop::<TincEvent>::with_user_event().build() {
        Ok(el) => el,
        Err(err) => {
            if crate::i18n::is_en() {
                eprintln!("tinc: failed to create event loop: {err}");
            } else {
                eprintln!("tinc: 无法创建事件循环：{err}");
            }
            return;
        }
    };
    #[cfg(target_os = "macos")]
    {
        let proxy = event_loop.create_proxy();
        crate::macos::on_open_files(move |targets| {
            let _ = proxy.send_event(TincEvent::OpenTargets(targets));
        });
    }
    let _ipc_guard = crate::ipc::start_server({
        let proxy = event_loop.create_proxy();
        move |req, reply| {
            let _ = proxy.send_event(TincEvent::Ipc(req, reply));
        }
    });
    let mut shell = TincShell::new(event_loop.create_proxy(), config, themes);
    if let Err(err) = event_loop.run_app(&mut shell) {
        if crate::i18n::is_en() {
            eprintln!("tinc: event loop exited abnormally: {err}");
        } else {
            eprintln!("tinc: 事件循环异常退出：{err}");
        }
    }
}
