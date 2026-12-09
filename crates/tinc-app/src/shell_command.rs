//! 命令行入口安装与卸载：将 `tinc` 符号链接到 `/usr/local/bin/tinc`。
//!
//! 对齐 `winc-app/src/shell_command.rs` 的安全策略：
//! - 仅在用户主动操作时写入系统目录；
//! - 仅替换或移除属于 Tinc 自身创建的符号链接，避免误覆盖同名第三方工具；
//! - 当 `/usr/local/bin` 需要管理员权限时，在后台线程调用 macOS 系统授权对话框（`osascript`）。

use std::path::{Path, PathBuf};

/// macOS 系统默认 `PATH`（`/etc/paths`）中的命令行安装路径。
pub const LINK_PATH: &str = "/usr/local/bin/tinc";

/// 符号链接的位置和它指向的 `tinc` 可执行文件。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Placement {
    /// 符号链接路径（`/usr/local/bin/tinc`）。
    pub link: PathBuf,
    /// 当前运行中的 `tinc` 真实路径。
    pub target: PathBuf,
}

/// `/usr/local/bin/tinc` 当前的安装状态。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum InstallStatus {
    /// 尚未安装。
    NotInstalled,
    /// 已安装且指向当前运行的 `tinc` 可执行文件。
    Installed,
    /// 已存在 Tinc 链接，但指向其他位置或已失效，可一键更新。
    Outdated,
    /// 该路径已被其他非 Tinc 程序或普通文件占用。
    Occupied,
}

/// 单次安装或卸载尝试的结果。
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Outcome {
    /// 已创建或更新符号链接。
    Installed,
    /// 已移除符号链接。
    Uninstalled,
    /// 卸载时未找到链接。
    NotInstalled,
    /// 目标路径被其他程序占用，未作改动。
    Occupied,
    /// 权限不足，需要管理员授权。
    Denied,
    /// 其他系统错误。
    Failed(String),
}

/// 异步授权安装/卸载结束后回传主线程的结果。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Done {
    /// 操作结果；用户取消系统授权对话框时为 `None`。
    pub outcome: Option<Outcome>,
}

/// 返回当前运行方式下的安装位置（macOS 上始终指向 `/usr/local/bin/tinc`）。
pub fn placement() -> Option<Placement> {
    #[cfg(target_os = "macos")]
    {
        let exe = std::env::current_exe().ok()?;
        let target = std::fs::canonicalize(&exe).unwrap_or(exe);
        Some(Placement {
            link: PathBuf::from(LINK_PATH),
            target,
        })
    }
    #[cfg(not(target_os = "macos"))]
    {
        None
    }
}

/// 检测 `/usr/local/bin/tinc` 当前是否已安装及指向状态。
pub fn current_status() -> InstallStatus {
    let Some(placement) = placement() else {
        return InstallStatus::NotInstalled;
    };
    status_for(&placement)
}

/// 按给定 [`Placement`] 检测安装状态。
pub fn status_for(placement: &Placement) -> InstallStatus {
    match std::fs::symlink_metadata(&placement.link) {
        Err(_) => InstallStatus::NotInstalled,
        Ok(meta) if !meta.is_symlink() => InstallStatus::Occupied,
        Ok(_) => match std::fs::read_link(&placement.link) {
            Ok(found) => {
                let resolved = std::fs::canonicalize(&found).unwrap_or_else(|_| found.clone());
                if resolved == placement.target && placement.target.exists() {
                    InstallStatus::Installed
                } else if is_ours(placement, &found) {
                    InstallStatus::Outdated
                } else {
                    InstallStatus::Occupied
                }
            }
            Err(_) => InstallStatus::Occupied,
        },
    }
}

/// 判断链接指向的 `found` 是否由 Tinc 创建（仅这类链接允许替换或移除）。
fn is_ours(placement: &Placement, found: &Path) -> bool {
    if !found.is_absolute() {
        return false;
    }
    let bundled = found.ends_with("Contents/MacOS/tinc");
    let dev_build =
        found.ends_with("target/release/tinc") || found.ends_with("target/debug/tinc");
    found == placement.target || bundled || dev_build || !found.exists()
}

/// 创建或更新符号链接；采用临时链接再原子重命名，失败时不影响原文件。
#[cfg(unix)]
pub fn install(placement: &Placement) -> Outcome {
    let link = &placement.link;
    match std::fs::symlink_metadata(link) {
        Ok(meta) if meta.is_symlink() => match std::fs::read_link(link) {
            Ok(found) if is_ours(placement, &found) => {}
            _ => return Outcome::Occupied,
        },
        Ok(_) => return Outcome::Occupied,
        Err(_) => {}
    }
    let temporary = link.with_file_name(".tinc.tmp");
    let create = || {
        if let Some(dir) = link.parent() {
            std::fs::create_dir_all(dir)?;
        }
        let _ = std::fs::remove_file(&temporary);
        std::os::unix::fs::symlink(&placement.target, &temporary)?;
        std::fs::rename(&temporary, link)
    };
    match create() {
        Ok(()) => Outcome::Installed,
        Err(e) => {
            let _ = std::fs::remove_file(&temporary);
            failure(&e)
        }
    }
}

/// 移除符号链接；只移除属于 Tinc 的链接。
#[cfg(unix)]
pub fn uninstall(placement: &Placement) -> Outcome {
    let link = &placement.link;
    match std::fs::symlink_metadata(link) {
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Outcome::NotInstalled,
        Err(e) => return failure(&e),
        Ok(meta) if !meta.is_symlink() => return Outcome::Occupied,
        Ok(_) => {}
    }
    match std::fs::read_link(link) {
        Ok(found) if is_ours(placement, &found) => {}
        _ => return Outcome::Occupied,
    }
    match std::fs::remove_file(link) {
        Ok(()) => Outcome::Uninstalled,
        Err(e) => failure(&e),
    }
}

#[cfg(unix)]
fn failure(error: &std::io::Error) -> Outcome {
    match error.kind() {
        std::io::ErrorKind::PermissionDenied | std::io::ErrorKind::ReadOnlyFilesystem => {
            Outcome::Denied
        }
        _ => Outcome::Failed(error.to_string()),
    }
}

/// 通过 macOS 系统管理员授权对话框执行安装或卸载（阻塞，应在后台线程调用）。
///
/// 用户取消授权时返回 `None`。
#[cfg(target_os = "macos")]
pub fn run_authorized(placement: &Placement, installing: bool) -> Option<Outcome> {
    const USER_CANCELED: &str = "(-128)";
    let cmd = authorized_command(placement, installing);
    let script = authorized_script(&cmd, None);
    let output = std::process::Command::new("/usr/bin/osascript")
        .args(["-e", &script])
        .output();
    match output {
        Ok(output) if output.status.success() => Some(if installing {
            Outcome::Installed
        } else {
            Outcome::Uninstalled
        }),
        Ok(output) => {
            let message = String::from_utf8_lossy(&output.stderr).trim().to_owned();
            (!message.contains(USER_CANCELED)).then_some(Outcome::Failed(message))
        }
        Err(e) => Some(Outcome::Failed(e.to_string())),
    }
}

#[cfg(any(target_os = "macos", test))]
fn authorized_script(command: &str, prompt: Option<&str>) -> String {
    let escape = |text: &str| text.replace('\\', r"\\").replace('"', "\\\"");
    let prompt = prompt.map_or_else(String::new, |p| format!(" with prompt \"{}\"", escape(p)));
    format!(
        "do shell script \"{}\"{prompt} with administrator privileges",
        escape(command)
    )
}

#[cfg(any(target_os = "macos", test))]
fn authorized_command(placement: &Placement, installing: bool) -> String {
    let link = shell_quote(&placement.link);
    if !installing {
        return format!("/bin/rm -f {link}");
    }
    let target = shell_quote(&placement.target);
    let dir = placement.link.parent().unwrap_or(&placement.link);
    let dir = shell_quote(dir);
    format!("/bin/mkdir -p {dir} && /bin/ln -sfn {target} {link}")
}

#[cfg(any(target_os = "macos", test))]
fn shell_quote(path: &Path) -> String {
    let text = path.to_string_lossy();
    if !text.is_empty()
        && text.bytes().all(|b| {
            b.is_ascii_alphanumeric()
                || matches!(b, b'/' | b'.' | b'_' | b'-' | b'+' | b':' | b'@')
        })
    {
        return text.into_owned();
    }
    let mut out = String::with_capacity(text.len() + 2);
    out.push('\'');
    for ch in text.chars() {
        if ch == '\'' {
            out.push_str("'\\''");
        } else {
            out.push(ch);
        }
    }
    out.push('\'');
    out
}

/// 通过符号链接启动 GUI 时切换到真实路径重新执行，确保 `.app` 资源与同目录 `winc-pty` 解析正确。
pub fn enter_real_path() {
    #[cfg(target_os = "macos")]
    {
        use std::os::unix::process::CommandExt;
        let Ok(exe) = std::env::current_exe() else {
            return;
        };
        let Ok(real) = std::fs::canonicalize(&exe) else {
            return;
        };
        if real != exe {
            let _ = std::process::Command::new(real)
                .args(std::env::args_os().skip(1))
                .exec();
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn authorized_command_quotes_paths_safely() {
        let placement = Placement {
            link: PathBuf::from("/usr/local/bin/tinc"),
            target: PathBuf::from("/Applications/Bob's \"Apps\"/Tinc.app/Contents/MacOS/tinc"),
        };
        assert_eq!(
            authorized_command(&placement, true),
            "/bin/mkdir -p /usr/local/bin && /bin/ln -sfn '/Applications/Bob'\\''s \"Apps\"/Tinc.app/Contents/MacOS/tinc' /usr/local/bin/tinc"
        );
        assert_eq!(
            authorized_command(&placement, false),
            "/bin/rm -f /usr/local/bin/tinc"
        );
    }

    #[test]
    fn is_ours_protects_unrelated_binaries() {
        let placement = Placement {
            link: PathBuf::from("/usr/local/bin/tinc"),
            target: PathBuf::from("/Applications/Tinc.app/Contents/MacOS/tinc"),
        };
        assert!(is_ours(
            &placement,
            Path::new("/Applications/Tinc.app/Contents/MacOS/tinc")
        ));
        assert!(is_ours(
            &placement,
            Path::new("/Users/me/Desktop/Tinc.app/Contents/MacOS/tinc")
        ));
        assert!(!is_ours(&placement, Path::new("/bin/sh")));
        assert!(!is_ours(&placement, Path::new("../relative/tinc")));
    }
}
