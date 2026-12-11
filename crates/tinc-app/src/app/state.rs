//! Tinc 独立会话状态持久化（`state.json`）。
//!
//! 存放于 Tinc 独立配置目录中，仅保存 Tinc 的窗口大小/位置、多标签与拆分终端树。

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
}

/// 单个标签的持久化信息。
#[derive(Debug, Clone)]
pub(crate) struct SavedTab {
    /// 用户自定义标签名（未自定义时为空）。
    pub name: String,
    /// 标签内的全部拆分窗格（至少 1 个）。
    pub panes: Vec<SavedPane>,
    /// 前台窗格位置。
    pub pane_at: usize,
    /// 嵌套分屏布局树（旧版状态文件无此字段，按水平分屏兼容恢复）。
    pub layout: Option<crate::app::layout::SavedLayout>,
}

/// Tinc 独立会话状态。
#[derive(Debug, Clone, Default)]
pub(crate) struct TincState {
    /// 上次启动并展示过版本欢迎帮助的 Tinc 版本号。
    pub last_version: Option<String>,
    /// 上次记录的窗口大小、位置与最大化状态（对齐 Winc `WindowFrame`）。
    pub window: Option<WindowFrame>,
    /// 活动标签下标。
    pub active: usize,
    /// 已打开的标签列表。
    pub tabs: Vec<SavedTab>,
}

/// 返回 Tinc 独立会话状态文件 `state.json` 的存放路径。
pub(crate) fn state_path() -> Option<PathBuf> {
    crate::paths::state_path()
}

impl TincState {
    /// 从 `state.json` 读取上次保存的会话；不存在或解析失败时返回默认值。
    pub(crate) fn load() -> Self {
        let Some(path) = state_path() else {
            return Self::default();
        };
        let Ok(text) = std::fs::read_to_string(&path) else {
            return Self::default();
        };
        let Some(json) = Json::parse(&text) else {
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
        let window = parse_window_frame(obj);
        let active = obj
            .get("active")
            .and_then(Json::as_number)
            .map_or(0, |n| n.max(0.0) as usize);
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
                        panes.push(SavedPane {
                            cwd,
                            share,
                            hc,
                            hc_attached,
                        });
                    }
                }
                let layout = tab_obj
                    .get("layout")
                    .and_then(crate::app::layout::SavedLayout::from_json);
                if !panes.is_empty() {
                    tabs.push(SavedTab {
                        name,
                        pane_at: pane_at.min(panes.len().saturating_sub(1)),
                        panes,
                        layout,
                    });
                }
            }
        }
        Self {
            last_version,
            window,
            active: active.min(tabs.len().saturating_sub(1)),
            tabs,
        }
    }

    /// 将当前会话状态写入 `state.json`。
    pub(crate) fn save(&self) {
        let Some(path) = state_path() else {
            return;
        };
        if let Some(parent) = path.parent() {
            let _ = std::fs::create_dir_all(parent);
        }
        let mut out = String::from("{\n");
        if let Some(ver) = self.last_version.as_deref().filter(|s| !s.is_empty()) {
            out.push_str(&format!("  \"lastVersion\": {},\n", json_string(ver)));
        }
        if let Some(frame) = self.window {
            out.push_str("  \"window\": {\n");
            if let Some((x, y)) = frame.position {
                out.push_str(&format!("    \"x\": {:.0},\n", x));
                out.push_str(&format!("    \"y\": {:.0},\n", y));
            }
            out.push_str(&format!("    \"width\": {:.0},\n", frame.width.max(MIN_WIDTH)));
            out.push_str(&format!("    \"height\": {:.0},\n", frame.height.max(MIN_HEIGHT)));
            out.push_str(&format!("    \"scale\": {:.3},\n", frame.scale.max(0.25)));
            out.push_str(&format!("    \"maximized\": {}\n", frame.maximized));
            out.push_str("  },\n");
        }
        out.push_str(&format!("  \"active\": {},\n", self.active));
        out.push_str("  \"tabs\": [\n");
        for (ti, tab) in self.tabs.iter().enumerate() {
            out.push_str("    {\n");
            out.push_str(&format!("      \"name\": {},\n", json_string(&tab.name)));
            out.push_str(&format!("      \"paneAt\": {},\n", tab.pane_at));
            if let Some(layout) = &tab.layout {
                out.push_str(&format!("      \"layout\": {},\n", layout.to_json()));
            }
            out.push_str("      \"panes\": [\n");
            for (pi, pane) in tab.panes.iter().enumerate() {
                let comma = if pi + 1 < tab.panes.len() { "," } else { "" };
                let mut extra = String::new();
                if let Some(addr) = &pane.hc {
                    extra.push_str(&format!(", \"hc\": {}", json_string(addr)));
                    if pane.hc_attached {
                        extra.push_str(", \"hcAttached\": true");
                    }
                }
                out.push_str(&format!(
                    "        {{ \"cwd\": {}, \"share\": {:.3}{extra} }}{comma}\n",
                    json_string(&pane.cwd),
                    pane.share
                ));
            }
            out.push_str("      ]\n");
            let comma = if ti + 1 < self.tabs.len() { "," } else { "" };
            out.push_str(&format!("    }}{comma}\n"));
        }
        out.push_str("  ]\n}\n");
        let _ = crate::paths::write_atomic(&path, &out, false);
    }
}

fn parse_window_frame(obj: &std::collections::BTreeMap<String, Json>) -> Option<WindowFrame> {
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
