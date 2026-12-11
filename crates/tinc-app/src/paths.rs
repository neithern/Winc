//! Tinc 独立配置、会话状态、主题与 Shell 集成目录路径。
//!
//! 目录结构与 Winc 互相独立：
//! - macOS: `~/Library/Application Support/tinc/`
//! - Windows: `%APPDATA%\tinc\`
//! - Linux: `$XDG_CONFIG_HOME/tinc/`（默认 `~/.config/tinc/`）

use std::io::Write;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};

static TEMP_SEQ: AtomicU64 = AtomicU64::new(0);

/// 原子写入文本文件：先在同目录创建唯一临时文件落盘，再 `rename` 覆盖目标。
///
/// `private` 为 `true` 时，在 Unix 上以 `0600` 权限创建临时文件，确保含环境变量或 IPC 路径的文件
/// 不会被同机其他用户读取（对齐 Winc `0211cfe7`）。
pub(crate) fn write_atomic(path: &Path, content: &str, private: bool) -> std::io::Result<()> {
    let dir = path
        .parent()
        .filter(|p| !p.as_os_str().is_empty())
        .unwrap_or_else(|| Path::new("."));
    std::fs::create_dir_all(dir)?;
    let name = path
        .file_name()
        .and_then(|n| n.to_str())
        .unwrap_or("file");
    let pid = std::process::id();
    let mut attempt = 0u32;
    let (temp, mut file) = loop {
        let seq = TEMP_SEQ.fetch_add(1, Ordering::Relaxed);
        let candidate = dir.join(format!(".{name}.{pid}.{seq}.tmp"));
        let mut opts = std::fs::OpenOptions::new();
        opts.write(true).create_new(true);
        #[cfg(unix)]
        if private {
            use std::os::unix::fs::OpenOptionsExt;
            opts.mode(0o600);
        }
        match opts.open(&candidate) {
            Ok(file) => break (candidate, file),
            Err(err) if err.kind() == std::io::ErrorKind::AlreadyExists && attempt < 16 => {
                attempt += 1;
            }
            Err(err) => return Err(err),
        }
    };
    let result = (|| {
        file.write_all(content.as_bytes())?;
        // 部分网络/虚拟卷不支持完整 fsync，出错时忽略以避免阻断保存。
        let _ = file.sync_data();
        drop(file);
        std::fs::rename(&temp, path)?;
        Ok(())
    })();
    if result.is_err() {
        let _ = std::fs::remove_file(&temp);
    }
    result
}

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

/// 返回粘贴截图的本地缓存目录（`$XDG_CACHE_HOME/tinc/paste`，默认 `~/.cache/tinc/paste`）。
pub fn paste_cache_dir() -> PathBuf {
    if let Some(xdg) = std::env::var_os("XDG_CACHE_HOME").filter(|v| !v.is_empty()) {
        return PathBuf::from(xdg).join("tinc").join("paste");
    }
    if let Some(home) = std::env::var_os("HOME").filter(|v| !v.is_empty()) {
        return PathBuf::from(home).join(".cache").join("tinc").join("paste");
    }
    std::env::temp_dir().join("tinc").join("paste")
}

/// 返回 OpenSSH `ControlPath` 复用套接字目录（放在 `/tmp` 下以保证路径远小于 macOS 104 字节上限）。
#[cfg(unix)]
pub fn ssh_control_dir() -> Option<PathBuf> {
    let user = std::env::var("USER")
        .ok()
        .map(|u| {
            u.chars()
                .filter(|c| c.is_ascii_alphanumeric() || matches!(c, '_' | '-'))
                .collect::<String>()
        })
        .filter(|u| !u.is_empty())
        .unwrap_or_else(|| "user".to_owned());
    let dir = PathBuf::from(format!("/tmp/tinc-ssh-{user}"));
    if std::fs::create_dir_all(&dir).is_err() {
        return None;
    }
    use std::os::unix::fs::PermissionsExt;
    let _ = std::fs::set_permissions(&dir, std::fs::Permissions::from_mode(0o700));
    Some(dir)
}
