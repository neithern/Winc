//! Tinc 独立会话状态持久化（`state.json`）。
//!
//! 存放于 Tinc 独立配置目录中，支持多窗口快照（窗口大小/位置、活动窗口、多标签、固定状态与拆分终端树），
//! 并向后兼容旧版单窗口 `state.json` 格式。

use std::collections::{BTreeMap, HashSet};
use std::path::PathBuf;

use winc_config::{Json, WindowFrame};

/// 默认窗口逻辑宽度（与 `shell.rs` 一致）。
pub(crate) const DEFAULT_WIDTH: f64 = 1024.0;
/// 默认窗口逻辑高度（与 `shell.rs` 一致）。
pub(crate) const DEFAULT_HEIGHT: f64 = 768.0;
/// 最小窗口逻辑宽度。
pub(crate) const MIN_WIDTH: f64 = 360.0;
/// 最小窗口逻辑高度。
pub(crate) const MIN_HEIGHT: f64 = 240.0;

/// 单个拆分窗格的持久化信息。
#[derive(Debug, Clone)]
pub(crate) struct SavedPane {
    /// 上次的工作目录（UTF-8 路径，空表示默认家目录）。
    pub cwd: String,
    /// 在拆分标签中的宽度份额。
    pub share: f32,
    /// 绑定的 `herdr-core` 终端地址（内置本地后端时为 `None`）。
    pub hc: Option<String>,
    /// 是否为外部附加（关闭窗格时不 kill 原进程）。
    pub hc_attached: bool,
    /// 保存最近输出的文件名（位于 `terminals/` 目录下）。
    pub output: Option<String>,
}

/// 单个标签的持久化信息。
#[derive(Debug, Clone)]
pub(crate) struct SavedTab {
    /// 用户自定义标签名（未自定义时为空）。
    pub name: String,
    /// 是否已固定（居左且在「关闭其他标签」中保留）。
    pub pinned: bool,
    /// 标签内的全部拆分窗格（至少 1 个）。
    pub panes: Vec<SavedPane>,
    /// 前台窗格位置。
    pub pane_at: usize,
    /// 嵌套分屏布局树（旧版状态文件无此字段，按水平分屏兼容恢复）。
    pub layout: Option<crate::app::layout::SavedLayout>,
}

/// 单个独立终端窗口的持久化快照。
#[derive(Debug, Clone, Default)]
pub(crate) struct SavedWindow {
    /// 上次记录的窗口大小、位置与最大化状态（对齐 Winc `WindowFrame`）。
    pub window: Option<WindowFrame>,
    /// 活动标签下标。
    pub active: usize,
    /// 左侧 Agent 总览边栏是否展开。
    pub agent_sidebar_open: bool,
    /// 左侧 Agent 总览边栏宽度（逻辑像素）。
    pub agent_sidebar_width: Option<f32>,
    /// 已打开的标签列表。
    pub tabs: Vec<SavedTab>,
}

/// Tinc 独立多窗口会话状态。
#[derive(Debug, Clone, Default)]
pub(crate) struct TincState {
    /// 上次启动并展示过版本欢迎帮助的 Tinc 版本号。
    pub last_version: Option<String>,
    /// 最后聚焦的窗口在 `windows` 中的下标。
    pub focused: usize,
    /// 所有打开的普通终端窗口快照（不含下拉终端）。
    pub windows: Vec<SavedWindow>,
}

/// 返回 Tinc 独立会话状态文件 `state.json` 的存放路径。
pub(crate) fn state_path() -> Option<PathBuf> {
    crate::paths::state_path()
}

impl TincState {
    /// 从 JSON 文本解析会话状态（同时兼容新版多窗口与旧版单窗口格式）。
    pub(crate) fn parse_str(text: &str) -> Self {
        let Some(json) = Json::parse(text) else {
            return Self::default();
        };
        let Some(obj) = json.as_object() else {
            return Self::default();
        };
        let last_version = obj
            .get("lastVersion")
            .and_then(Json::as_str)
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .map(str::to_owned);
        if let Some(win_arr) = obj.get("windows").and_then(Json::as_array) {
            let mut windows = Vec::new();
            for item in win_arr {
                if let Some(win_obj) = item.as_object() {
                    let saved = parse_saved_window(win_obj);
                    if saved.window.is_some() || !saved.tabs.is_empty() {
                        windows.push(saved);
                    }
                }
            }
            let focused = obj
                .get("focused")
                .and_then(Json::as_number)
                .map_or(0, |n| n.max(0.0) as usize)
                .min(windows.len().saturating_sub(1));
            return Self {
                last_version,
                focused,
                windows,
            };
        }
        // 兼容旧版单窗口顶层格式。
        let single = parse_saved_window(obj);
        let windows = if single.window.is_some() || !single.tabs.is_empty() {
            vec![single]
        } else {
            Vec::new()
        };
        Self {
            last_version,
            focused: 0,
            windows,
        }
    }

    /// 从 `state.json` 读取上次保存的会话；不存在或解析失败时返回默认值。
    pub(crate) fn load() -> Self {
        let Some(path) = state_path() else {
            return Self::default();
        };
        let Ok(text) = std::fs::read_to_string(&path) else {
            return Self::default();
        };
        Self::parse_str(&text)
    }

    /// 序列化为 `state.json` 文本。
    pub(crate) fn to_json_string(&self) -> String {
        let mut out = String::from("{\n");
        if let Some(ver) = self.last_version.as_deref().filter(|s| !s.is_empty()) {
            out.push_str(&format!("  \"lastVersion\": {},\n", json_string(ver)));
        }
        let focused = self.focused.min(self.windows.len().saturating_sub(1));
        out.push_str(&format!("  \"focused\": {focused},\n"));
        out.push_str("  \"windows\": [\n");
        for (wi, win) in self.windows.iter().enumerate() {
            out.push_str("    {\n");
            if let Some(frame) = win.window {
                out.push_str("      \"window\": {\n");
                if let Some((x, y)) = frame.position {
                    out.push_str(&format!("        \"x\": {:.0},\n", x));
                    out.push_str(&format!("        \"y\": {:.0},\n", y));
                }
                out.push_str(&format!(
                    "        \"width\": {:.0},\n",
                    frame.width.max(MIN_WIDTH)
                ));
                out.push_str(&format!(
                    "        \"height\": {:.0},\n",
                    frame.height.max(MIN_HEIGHT)
                ));
                out.push_str(&format!("        \"scale\": {:.3},\n", frame.scale.max(0.25)));
                out.push_str(&format!("        \"maximized\": {}\n", frame.maximized));
                out.push_str("      },\n");
            }
            out.push_str(&format!("      \"active\": {},\n", win.active));
            if win.agent_sidebar_open {
                out.push_str("      \"agentSidebarOpen\": true,\n");
            }
            if let Some(w) = win.agent_sidebar_width {
                out.push_str(&format!("      \"agentSidebarWidth\": {:.0},\n", w));
            }
            out.push_str("      \"tabs\": [\n");
            for (ti, tab) in win.tabs.iter().enumerate() {
                out.push_str("        {\n");
                out.push_str(&format!("          \"name\": {},\n", json_string(&tab.name)));
                if tab.pinned {
                    out.push_str("          \"pinned\": true,\n");
                }
                out.push_str(&format!("          \"paneAt\": {},\n", tab.pane_at));
                if let Some(layout) = &tab.layout {
                    out.push_str(&format!("          \"layout\": {},\n", layout.to_json()));
                }
                out.push_str("          \"panes\": [\n");
                for (pi, pane) in tab.panes.iter().enumerate() {
                    let comma = if pi + 1 < tab.panes.len() { "," } else { "" };
                    let mut extra = String::new();
                    if let Some(addr) = &pane.hc {
                        extra.push_str(&format!(", \"hc\": {}", json_string(addr)));
                        if pane.hc_attached {
                            extra.push_str(", \"hcAttached\": true");
                        }
                    }
                    if let Some(output) = pane.output.as_deref().filter(|s| !s.is_empty()) {
                        extra.push_str(&format!(", \"output\": {}", json_string(output)));
                    }
                    out.push_str(&format!(
                        "            {{ \"cwd\": {}, \"share\": {:.3}{extra} }}{comma}\n",
                        json_string(&pane.cwd),
                        pane.share
                    ));
                }
                out.push_str("          ]\n");
                let comma = if ti + 1 < win.tabs.len() { "," } else { "" };
                out.push_str(&format!("        }}{comma}\n"));
            }
            out.push_str("      ]\n");
            let comma = if wi + 1 < self.windows.len() { "," } else { "" };
            out.push_str(&format!("    }}{comma}\n"));
        }
        out.push_str("  ]\n}\n");
        out
    }

    /// 收集当前状态中仍被引用的全部终端输出文件名（用于后台清理孤立文件）。
    pub(crate) fn output_names(&self) -> HashSet<String> {
        self.windows
            .iter()
            .flat_map(|w| &w.tabs)
            .flat_map(|t| &t.panes)
            .filter_map(|p| p.output.as_deref())
            .filter(|s| !s.is_empty())
            .map(str::to_owned)
            .collect()
    }

    /// 将当前会话状态写入 `state.json`。
    pub(crate) fn save(&self) {
        let Some(path) = state_path() else {
            return;
        };
        if let Some(parent) = path.parent() {
            let _ = std::fs::create_dir_all(parent);
        }
        let out = self.to_json_string();
        let _ = crate::paths::write_atomic(&path, &out, false);
    }
}

fn parse_saved_window(obj: &BTreeMap<String, Json>) -> SavedWindow {
    let window = parse_window_frame(obj);
    let active = obj
        .get("active")
        .and_then(Json::as_number)
        .map_or(0, |n| n.max(0.0) as usize);
    let agent_sidebar_open = obj
        .get("agentSidebarOpen")
        .and_then(Json::as_bool)
        .unwrap_or(false);
    let agent_sidebar_width = obj
        .get("agentSidebarWidth")
        .and_then(Json::as_number)
        .map(|w| w as f32)
        .filter(|&w| w >= crate::theme::MIN_PANEL_WIDTH && w <= 1200.0);
    let mut tabs = Vec::new();
    if let Some(arr) = obj.get("tabs").and_then(Json::as_array) {
        for item in arr {
            let Some(tab_obj) = item.as_object() else {
                continue;
            };
            let name = tab_obj
                .get("name")
                .and_then(Json::as_str)
                .unwrap_or("")
                .to_owned();
            let pinned = tab_obj
                .get("pinned")
                .and_then(Json::as_bool)
                .unwrap_or(false);
            let pane_at = tab_obj
                .get("paneAt")
                .and_then(Json::as_number)
                .map_or(0, |n| n.max(0.0) as usize);
            let mut panes = Vec::new();
            if let Some(pane_arr) = tab_obj.get("panes").and_then(Json::as_array) {
                for p in pane_arr {
                    let Some(p_obj) = p.as_object() else {
                        continue;
                    };
                    let cwd = p_obj
                        .get("cwd")
                        .and_then(Json::as_str)
                        .unwrap_or("")
                        .to_owned();
                    let share = p_obj
                        .get("share")
                        .and_then(Json::as_number)
                        .map_or(1.0, |s| (s as f32).clamp(0.1, 100.0));
                    let hc = p_obj
                        .get("hc")
                        .and_then(Json::as_str)
                        .map(str::trim)
                        .filter(|s| !s.is_empty())
                        .map(str::to_owned);
                    let hc_attached = p_obj
                        .get("hcAttached")
                        .and_then(Json::as_bool)
                        .unwrap_or(false);
                    let output = p_obj
                        .get("output")
                        .and_then(Json::as_str)
                        .map(str::trim)
                        .filter(|s| !s.is_empty())
                        .map(str::to_owned);
                    panes.push(SavedPane {
                        cwd,
                        share,
                        hc,
                        hc_attached,
                        output,
                    });
                }
            }
            let layout = tab_obj
                .get("layout")
                .and_then(crate::app::layout::SavedLayout::from_json);
            if !panes.is_empty() {
                tabs.push(SavedTab {
                    name,
                    pinned,
                    pane_at: pane_at.min(panes.len().saturating_sub(1)),
                    panes,
                    layout,
                });
            }
        }
    }
    SavedWindow {
        window,
        active: active.min(tabs.len().saturating_sub(1)),
        agent_sidebar_open,
        agent_sidebar_width,
        tabs,
    }
}

fn parse_window_frame(obj: &BTreeMap<String, Json>) -> Option<WindowFrame> {
    if let Some(win) = obj.get("window").and_then(Json::as_object) {
        let width = win
            .get("width")
            .and_then(Json::as_number)
            .filter(|&w| w >= MIN_WIDTH && w <= 8000.0)?;
        let height = win
            .get("height")
            .and_then(Json::as_number)
            .filter(|&h| h >= MIN_HEIGHT && h <= 6000.0)?;
        let position = win
            .get("x")
            .and_then(Json::as_number)
            .zip(win.get("y").and_then(Json::as_number));
        let scale = win
            .get("scale")
            .and_then(Json::as_number)
            .filter(|&s| s >= 0.25 && s <= 8.0)
            .unwrap_or(1.0);
        let maximized = win
            .get("maximized")
            .and_then(Json::as_bool)
            .unwrap_or(false);
        return Some(WindowFrame {
            position,
            width,
            height,
            scale,
            maximized,
        });
    }
    // 兼容旧版顶层 width/height 字段。
    let width = obj
        .get("width")
        .and_then(Json::as_number)
        .filter(|&w| w >= MIN_WIDTH && w <= 8000.0)?;
    let height = obj
        .get("height")
        .and_then(Json::as_number)
        .filter(|&h| h >= MIN_HEIGHT && h <= 6000.0)?;
    Some(WindowFrame {
        position: None,
        width,
        height,
        scale: 1.0,
        maximized: false,
    })
}

fn json_string(s: &str) -> String {
    let mut out = String::with_capacity(s.len() + 2);
    out.push('"');
    for c in s.chars() {
        match c {
            '"' => out.push_str("\\\""),
            '\\' => out.push_str("\\\\"),
            '\n' => out.push_str("\\n"),
            '\r' => out.push_str("\\r"),
            '\t' => out.push_str("\\t"),
            c if c.is_control() => out.push_str(&format!("\\u{:04x}", c as u32)),
            c => out.push(c),
        }
    }
    out.push('"');
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn multi_window_and_pinned_tab_roundtrip() {
        let state = TincState {
            last_version: Some("0.1.0".to_owned()),
            focused: 1,
            windows: vec![
                SavedWindow {
                    window: Some(WindowFrame {
                        position: Some((100.0, 200.0)),
                        width: 1100.0,
                        height: 760.0,
                        scale: 2.0,
                        maximized: false,
                    }),
                    active: 0,
                    agent_sidebar_open: true,
                    agent_sidebar_width: Some(310.0),
                    tabs: vec![SavedTab {
                        name: "prod".to_owned(),
                        pinned: true,
                        pane_at: 0,
                        layout: None,
                        panes: vec![SavedPane {
                            cwd: "/tmp".to_owned(),
                            share: 1.0,
                            hc: None,
                            hc_attached: false,
                            output: Some("abc-1-0".to_owned()),
                        }],
                    }],
                },
                SavedWindow {
                    window: None,
                    active: 0,
                    agent_sidebar_open: false,
                    agent_sidebar_width: None,
                    tabs: vec![SavedTab {
                        name: String::new(),
                        pinned: false,
                        pane_at: 0,
                        layout: None,
                        panes: vec![SavedPane {
                            cwd: "/Users".to_owned(),
                            share: 1.0,
                            hc: None,
                            hc_attached: false,
                            output: None,
                        }],
                    }],
                },
            ],
        };
        let parsed = TincState::parse_str(&state.to_json_string());
        assert_eq!(parsed.last_version.as_deref(), Some("0.1.0"));
        assert_eq!(parsed.focused, 1);
        assert_eq!(parsed.windows.len(), 2);
        assert!(parsed.windows[0].agent_sidebar_open);
        assert_eq!(parsed.windows[0].agent_sidebar_width, Some(310.0));
        assert!(!parsed.windows[1].agent_sidebar_open);
        assert_eq!(parsed.windows[1].agent_sidebar_width, None);
        assert!(parsed.windows[0].tabs[0].pinned);
        assert!(!parsed.windows[1].tabs[0].pinned);
        assert_eq!(parsed.windows[0].tabs[0].name, "prod");
        assert_eq!(parsed.windows[0].tabs[0].panes[0].output.as_deref(), Some("abc-1-0"));
        assert_eq!(parsed.windows[1].tabs[0].panes[0].output, None);
        assert_eq!(parsed.output_names().len(), 1);
        assert!(parsed.output_names().contains("abc-1-0"));
    }

    #[test]
    fn legacy_single_window_state_remains_compatible() {
        let legacy = r#"{
            "lastVersion": "0.1.0",
            "window": { "width": 900, "height": 600, "scale": 2.0, "maximized": false },
            "active": 0,
            "tabs": [{ "name": "dev", "paneAt": 0, "panes": [{ "cwd": "/tmp", "share": 1.0 }] }]
        }"#;
        let parsed = TincState::parse_str(legacy);
        assert_eq!(parsed.windows.len(), 1);
        assert_eq!(parsed.focused, 0);
        assert_eq!(parsed.windows[0].tabs[0].name, "dev");
        assert!(!parsed.windows[0].tabs[0].pinned);
    }
}
