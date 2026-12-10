//! Tinc 独立配置、会话状态、主题与 Shell 集成目录路径。
//!
//! 目录结构与 Winc 互相独立：
//! - macOS: `~/Library/Application Support/tinc/`
//! - Windows: `%APPDATA%\tinc\`
//! - Linux: `$XDG_CONFIG_HOME/tinc/`（默认 `~/.config/tinc/`）

use std::path::PathBuf;

/// 返回 Tinc 独立配置根目录（例如 macOS 下的 `~/Library/Application Support/tinc`）。
pub fn config_dir() -> Option<PathBuf> {
    winc_config::files::user_config_root().map(|root| root.join("tinc"))
}

/// 返回 Tinc 独立配置文件 `config.json` 的完整路径。
pub fn config_path() -> Option<PathBuf> {
    config_dir().map(|dir| dir.join("config.json"))
}

/// 返回 Tinc 会话状态文件 `state.json` 的完整路径。
pub fn state_path() -> Option<PathBuf> {
    config_dir().map(|dir| dir.join("state.json"))
}

/// 返回 Tinc 独立 `herdr-core` 后端配置文件 `hc.json` 的完整路径。
pub fn hc_config_path() -> Option<PathBuf> {
    config_dir().map(|dir| dir.join("hc.json"))
}

/// 返回 Tinc 独立交互偏好配置文件 `prefs.json` 的完整路径。
pub fn prefs_path() -> Option<PathBuf> {
    config_dir().map(|dir| dir.join("prefs.json"))
}

/// 返回 Tinc 自定义主题目录 `themes/` 的完整路径。
pub fn themes_dir() -> Option<PathBuf> {
    config_dir().map(|dir| dir.join("themes"))
}

/// 返回 Tinc Shell 集成脚本目录 `shell/` 的完整路径。
pub fn shell_dir() -> Option<PathBuf> {
    config_dir().map(|dir| dir.join("shell"))
}
