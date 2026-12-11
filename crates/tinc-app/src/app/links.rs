//! 终端 OSC 8 超链接、纯文本网址与本地文件路径检测及系统/编辑器打开。

use super::*;

impl TincApp {
    /// 检测按住 `⌘` 时鼠标位置是否命中 OSC 8 超链接或纯文本网址（支持折行多段）。
    pub(super) fn link_at(&self, x: f32, y: f32) -> Option<HoveredLink> {
        let link_mod = if cfg!(target_os = "macos") {
            self.modifiers.super_key()
        } else {
            self.modifiers.control_key()
        };
        if !link_mod {
            return None;
        }
        let tab = self.tabs.get(self.active)?;
        let grid = Self::grid_rect_for(self.active_pane_rect());
        if !grid.contains(x, y) {
            return None;
        }
        let lh = self.fonts.terminal_line_height;
        let (first, cut) = tab.viewport();
        let origin = grid.y - cut * lh;
        let row_offset = ((y - origin) / lh).floor().max(0.0) as u64;
        let ViewRow::Line(line_no) = tab.row_at(first + row_offset)? else {
            return None;
        };
        let col = ((x - grid.x) / self.metrics.terminal_cell).floor().max(0.0) as usize;
        let line = tab.line(line_no)?;

        // 1. 优先匹配 OSC 8 超链接。
        let mut link_id = 0u16;
        for (i, run) in line.runs.iter().enumerate() {
            let run_start = usize::from(run.start);
            let run_end = line
                .runs
                .get(i + 1)
                .map_or(usize::from(tab.size.cols), |next| usize::from(next.start));
            if col >= run_start && col < run_end {
                link_id = run.style.link;
                break;
            }
        }
        let (first_line, last_line) = tab.logical_rows(line_no);
        if link_id != 0
            && let Some(uri) = tab.link(link_id).cloned()
        {
            let mut spans = Vec::new();
            for l in first_line..=last_line {
                let Some(row) = tab.line(l) else { continue };
                let mut s = usize::MAX;
                let mut e = 0usize;
                for (i, run) in row.runs.iter().enumerate() {
                    if run.style.link == link_id {
                        s = s.min(usize::from(run.start));
                        let next = row
                            .runs
                            .get(i + 1)
                            .map_or(usize::from(tab.size.cols), |n| usize::from(n.start));
                        e = e.max(next);
                    }
                }
                if s < e {
                    spans.push((l, s, e));
                }
            }
            if !spans.is_empty() {
                return Some(HoveredLink {
                    tab: tab.id,
                    spans,
                    label: uri.clone(),
                    target: LinkTarget::Url(uri),
                });
            }
        }

        // 2. 回退到纯文本网址识别（支持跨软换行折行）。
        let mut group_lines = Vec::new();
        let mut group_nos = Vec::new();
        let mut hit_idx = None;
        for l in first_line..=last_line {
            if let Some(row) = tab.line(l) {
                if l == line_no {
                    hit_idx = Some(group_lines.len());
                }
                group_lines.push(row);
                group_nos.push(l);
            }
        }
        let hit_idx = hit_idx?;
        if let Some((_, _, uri)) = terminal::locate::url_across(&group_lines, hit_idx, col) {
            let mut spans = Vec::new();
            for (idx, &l) in group_nos.iter().enumerate() {
                let row_cols = usize::from(tab.size.cols);
                for probe in 0..row_cols {
                    if let Some((s, e, u)) = terminal::locate::url_across(&group_lines, idx, probe)
                        && u == uri
                    {
                        spans.push((l, s, e));
                        break;
                    }
                }
            }
            if !spans.is_empty() {
                return Some(HoveredLink {
                    tab: tab.id,
                    spans,
                    label: uri.clone(),
                    target: LinkTarget::Url(uri),
                });
            }
        }

        // 3. 复用共享 `terminal::locate::locations` 识别本地文件/目录路径
        // （支持绝对路径、~/、无分隔符纯文件名、:行[:列]、tsc `path(行,列)` 与 Python 调用栈）。
        if let Some((s, e, path, target_line, target_col)) =
            local_path_at_col(line, col, &tab.cwd)
        {
            let label = format_local_label(&path, target_line, target_col);
            return Some(HoveredLink {
                tab: tab.id,
                spans: vec![(line_no, s, e)],
                label,
                target: LinkTarget::LocalPath {
                    path,
                    line: target_line,
                    col: target_col,
                },
            });
        }
        None
    }

    /// 打开 `⌘+点击` 命中的链接：URL 直接打开；本地路径按默认关联编辑器协议跳转行列号，
    /// 对会被直接执行的可执行文件先弹出内置确认框，其余回退系统默认应用。
    pub(super) fn open_hovered_link(&mut self, link: HoveredLink) {
        match link.target {
            LinkTarget::Url(uri) => open_url(&uri),
            LinkTarget::LocalPath { path, line, col } => {
                #[cfg(target_os = "macos")]
                let bundle_id = crate::macos::default_app_bundle_id(&path);
                #[cfg(not(target_os = "macos"))]
                let bundle_id: Option<String> = None;

                if let (Some(line), Some(id)) = (line, bundle_id.as_deref())
                    && let Some(editor_url) = editor_url_for_bundle_id(id, &path, line, col)
                {
                    open_url(&editor_url);
                    return;
                }

                if should_confirm_executable(&path, bundle_id.as_deref()) {
                    let name = path
                        .file_name()
                        .and_then(|n| n.to_str())
                        .unwrap_or_else(|| {
                            path.to_str()
                                .unwrap_or(crate::i18n::tr("可执行文件", "executable"))
                        });
                    self.open_confirm(
                        if crate::i18n::is_en() {
                            format!("Run executable \"{name}\"?")
                        } else {
                            format!("运行可执行文件“{name}”？")
                        },
                        if crate::i18n::is_en() {
                            format!("{} will be executed by the system default terminal.", path.display())
                        } else {
                            format!("{} 将由系统默认终端执行。", path.display())
                        },
                        crate::i18n::tr("运行", "Run").to_owned(),
                        true,
                        ConfirmAction::OpenExecutable(path),
                    );
                    return;
                }

                open_paths_with_system(&[path]);
            }
        }
    }
}

pub(super) fn open_url(uri: &str) {
    #[cfg(target_os = "macos")]
    let _ = std::process::Command::new("open").arg(uri).spawn();
    #[cfg(target_os = "linux")]
    let _ = std::process::Command::new("xdg-open").arg(uri).spawn();
    #[cfg(windows)]
    let _ = std::process::Command::new("cmd")
        .args(["/C", "start", "", uri])
        .spawn();
}

/// 使用系统默认应用打开一个或多个本地文件（如图片）。
pub(crate) fn open_paths_with_system(paths: &[PathBuf]) {
    if paths.is_empty() {
        return;
    }
    #[cfg(target_os = "macos")]
    {
        let _ = std::process::Command::new("open").args(paths).spawn();
    }
    #[cfg(target_os = "linux")]
    {
        for path in paths {
            let _ = std::process::Command::new("xdg-open").arg(path).spawn();
        }
    }
    #[cfg(windows)]
    {
        for path in paths {
            let _ = std::process::Command::new("cmd")
                .args(["/C", "start", ""])
                .arg(path)
                .spawn();
        }
    }
}

/// 将本地路径与可选行列号格式化为悬停提示文本。
fn format_local_label(path: &Path, line: Option<u32>, col: Option<u32>) -> String {
    match (line, col) {
        (Some(l), Some(c)) => format!("{}:{l}:{c}", path.display()),
        (Some(l), None) => format!("{}:{l}", path.display()),
        _ => path.display().to_string(),
    }
}

/// 若 `bundle_id` 对应的编辑器支持 `<scheme>://file/<绝对路径>:<行>[:<列>]` 协议，返回跳转 URL。
fn editor_url_for_bundle_id(
    bundle_id: &str,
    path: &Path,
    line: u32,
    col: Option<u32>,
) -> Option<String> {
    let scheme = match bundle_id.to_ascii_lowercase().as_str() {
        "com.deeix.winc" => "winc",
        "com.microsoft.vscode" => "vscode",
        "com.microsoft.vscodeinsiders" => "vscode-insiders",
        "com.vscodium" | "com.visualstudio.code.oss" => "vscodium",
        "com.todesktop.230313mzl4w4u92" => "cursor",
        "com.exafunction.windsurf" => "windsurf",
        "com.trae.app" => "trae",
        "dev.zed.zed" | "dev.zed.zed-preview" => "zed",
        _ => return None,
    };
    let encoded = percent_encode_url_path(path);
    let slash = if encoded.starts_with('/') { "" } else { "/" };
    Some(match col {
        Some(c) => format!("{scheme}://file{slash}{encoded}:{line}:{c}"),
        None => format!("{scheme}://file{slash}{encoded}:{line}"),
    })
}

/// 对绝对文件路径做 URL 路径百分号编码（保留 ASCII 字母数字与 `/-._~`，冒号编码为 `%3A`）。
fn percent_encode_url_path(path: &Path) -> String {
    let bytes = os_bytes(path.as_os_str());
    let mut out = String::with_capacity(bytes.len());
    for byte in bytes {
        if byte.is_ascii_alphanumeric() || b"/-._~".contains(&byte) {
            out.push(char::from(byte));
        } else {
            use std::fmt::Write;
            let _ = write!(out, "%{byte:02X}");
        }
    }
    out
}

/// 判断通过系统 `open` 打开 `path` 时是否会被直接作为可执行文件运行，需要弹出确认框。
fn should_confirm_executable(path: &Path, bundle_id: Option<&str>) -> bool {
    if !path.is_file() {
        return false;
    }
    if let Some(ext) = path.extension().and_then(|e| e.to_str())
        && (ext.eq_ignore_ascii_case("command") || ext.eq_ignore_ascii_case("tool"))
    {
        return true;
    }
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        let is_exec = path
            .metadata()
            .is_ok_and(|m| m.permissions().mode() & 0o111 != 0);
        if !is_exec {
            return false;
        }
        if path.extension().is_none() {
            return true;
        }
        if let Some(id) = bundle_id {
            return matches!(
                id.to_ascii_lowercase().as_str(),
                "com.apple.terminal"
                    | "com.deeix.tinc"
                    | "com.googlecode.iterm2"
                    | "dev.warp.warp-stable"
                    | "com.mitchellh.ghostty"
                    | "net.kovidgoyal.kitty"
                    | "org.alacritty"
                    | "com.github.wez.wezterm"
            );
        }
    }
    #[cfg(not(unix))]
    let _ = bundle_id;
    false
}

/// 复用共享 `terminal::locate::locations(line, true)` 在终端行内定位包含 `col` 的本地文件或目录路径。
fn local_path_at_col(
    line: &winc_pty::protocol::Line,
    col: usize,
    cwd: &[u8],
) -> Option<(usize, usize, PathBuf, Option<u32>, Option<u32>)> {
    for loc in terminal::locate::locations(line, true) {
        if col < loc.start || col >= loc.end {
            continue;
        }
        if loc.path.contains("://") {
            return None;
        }
        let resolved = resolve_local_candidate(&loc.path, cwd)?;
        let target_line = loc.line.and_then(|v| u32::try_from(v).ok());
        let target_col = loc.col.and_then(|v| u32::try_from(v).ok());
        if target_line.is_some() && !resolved.is_file() {
            return Some((loc.start, loc.end, resolved, None, None));
        }
        return Some((loc.start, loc.end, resolved, target_line, target_col));
    }
    None
}

/// 将本地路径片段（支持 `~/`、绝对路径、相对 `cwd` 及 `git diff` 的 `a/` `b/` 前缀）解析为存在的路径。
fn resolve_local_candidate(raw: &str, cwd: &[u8]) -> Option<PathBuf> {
    if raw.is_empty() || matches!(raw, "." | "..") {
        return None;
    }
    let resolve = |s: &str| -> Option<PathBuf> {
        let candidate = if s == "~" {
            std::env::var_os("HOME").map(PathBuf::from)?
        } else if let Some(rest) = s.strip_prefix("~/") {
            std::env::var_os("HOME").map(|h| PathBuf::from(h).join(rest))?
        } else {
            let p = PathBuf::from(s);
            if p.is_absolute() {
                p
            } else {
                let base = std::str::from_utf8(cwd).ok().filter(|d| !d.is_empty())?;
                Path::new(base).join(p)
            }
        };
        candidate
            .exists()
            .then(|| std::fs::canonicalize(&candidate).unwrap_or(candidate))
    };
    if let Some(found) = resolve(raw) {
        return Some(found);
    }
    if let Some(stripped) = raw.strip_prefix("a/").or_else(|| raw.strip_prefix("b/"))
        && let Some(found) = resolve(stripped)
        && found.is_file()
    {
        return Some(found);
    }
    None
}

#[cfg(test)]
mod tests {
    use super::*;
    use winc_pty::protocol::Line;

    fn test_line(text: &str) -> Line {
        Line {
            text: text.to_owned(),
            runs: Vec::new(),
            marks: Default::default(),
            wrapped: false,
        }
    }

    #[test]
    fn local_path_at_col_supports_tsc_python_and_bare_names() {
        let dir = std::env::temp_dir().join(format!("tinc_links_test_{}", std::process::id()));
        let _ = std::fs::create_dir_all(dir.join("src"));
        let ts_file = dir.join("src/app.ts");
        let py_file = dir.join("app.py");
        let mk_file = dir.join("Makefile");
        std::fs::write(&ts_file, "").unwrap();
        std::fs::write(&py_file, "").unwrap();
        std::fs::write(&mk_file, "").unwrap();
        let cwd = dir.to_string_lossy().as_bytes().to_vec();

        let tsc = test_line("src/app.ts(12,5): error TS2304");
        let (_, _, path, line, col) = local_path_at_col(&tsc, 2, &cwd).unwrap();
        assert_eq!(path, std::fs::canonicalize(&ts_file).unwrap());
        assert_eq!((line, col), (Some(12), Some(5)));

        let py = test_line(r#"  File "app.py", line 42, in main"#);
        let (_, _, path, line, col) = local_path_at_col(&py, 10, &cwd).unwrap();
        assert_eq!(path, std::fs::canonicalize(&py_file).unwrap());
        assert_eq!((line, col), (Some(42), None));

        let bare = test_line("Makefile");
        let (_, _, path, line, col) = local_path_at_col(&bare, 1, &cwd).unwrap();
        assert_eq!(path, std::fs::canonicalize(&mk_file).unwrap());
        assert_eq!((line, col), (None, None));

        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn percent_encode_url_path_encodes_spaces_and_unicode() {
        let encoded = percent_encode_url_path(Path::new("/tmp/my file/测试.rs"));
        assert_eq!(encoded, "/tmp/my%20file/%E6%B5%8B%E8%AF%95.rs");
    }
}
