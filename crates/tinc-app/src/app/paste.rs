//! 剪贴板文件/截图粘贴与 SSH 远端自动上传。
//!
//! - **本地终端**：粘贴剪贴板文件时插入 Shell 转义后的本地路径；剪贴板无文字而有图片时，将 PNG
//!   存至本地缓存目录（`0700`，保留 7 天）后粘贴其路径。
//! - **SSH 终端**（Tinc 发起的 SSH、`herdr-core` 远端机器、或本地 Shell 手动执行的 `ssh`）：
//!   在后台线程复用 OpenSSH `ControlMaster`（或 `BatchMode=yes`）通过 `ssh` 管道将文件/截图
//!   按 64 KiB 分块流式写入远端 `${XDG_CACHE_HOME:-$HOME/.cache}/tinc/paste`（`chmod 700`，
//!   清理 7 天旧文件），实时上报传输进度并支持取消与远端残缺文件清理，完成后把远端绝对路径
//!   粘贴进原窗格；Finder 拖入文件也复用同一通道。

use std::io::{self, Read, Write};
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

use super::*;

/// 单次上传到远端的最大总字节数（50 MiB，对齐上游 Winc）。
pub(crate) const MAX_UPLOAD: u64 = 50 << 20;

/// 小文件（< 1 MiB）延迟多久后再显示右上角进度条，避免快速上传瞬间闪烁。
pub(crate) const PROGRESS_SHOW_DELAY: Duration = Duration::from_millis(250);

/// 超过该阈值（1 MiB）的文件立即显示上传进度条。
const PROGRESS_IMMEDIATE_BYTES: u64 = 1 << 20;

/// 流式写入 `ssh` 标准输入的分块大小（64 KiB）。
const UPLOAD_CHUNK_SIZE: usize = 64 * 1024;

/// 进度事件节流间隔（约 80ms，约 12fps，足够流畅且不压迫主线程重绘）。
const PROGRESS_INTERVAL: Duration = Duration::from_millis(80);

/// 本地与远端粘贴缓存文件的保留时长（7 天）。
const KEEP_DURATION: Duration = Duration::from_secs(7 * 24 * 60 * 60);

/// 窗格关联的 SSH 连接信息（用于复用 ControlMaster 上传文件）。
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct SshSession {
    /// 传给 `ssh` 的连接参数（不含程序名与 ControlMaster 选项，保留 `-p`/`-i`/`-J`/`-l`/`-F`/`--`/`target`）。
    pub ssh_args: Vec<String>,
    /// 界面提示用的简短主机名。
    pub display_host: String,
    /// OpenSSH `ControlPath` 复用路径模板（如 `/tmp/tinc-ssh-user/%C`）。
    pub control_path: Option<String>,
}

/// 当前正在进行的 SSH 远端上传进度状态（供右上角进度 Toast 渲染与取消）。
#[derive(Debug, Clone)]
pub(crate) struct UploadProgress {
    pub id: u64,
    pub host: String,
    pub file_name: String,
    pub file_index: usize,
    pub file_count: usize,
    pub sent: u64,
    pub total: u64,
    pub bytes_per_sec: f64,
    pub started_at: Instant,
    pub cancel: Arc<AtomicBool>,
}

impl UploadProgress {
    /// 大文件（≥ 1 MiB）立即显示；小文件延迟 250ms 后才显示，避免一闪而过。
    pub(crate) fn visible(&self) -> bool {
        self.total >= PROGRESS_IMMEDIATE_BYTES || self.started_at.elapsed() >= PROGRESS_SHOW_DELAY
    }
}

/// 后台 SSH 上传线程的最终结果。
#[derive(Debug)]
pub(crate) enum UploadOutcome {
    Done(Vec<String>),
    /// 后台 `ps` 探测未找到无歧义 SSH 会话时，回退为本地路径粘贴。
    FallbackLocalFiles(Vec<PathBuf>),
    Cancelled,
    Failed(String),
}

/// 后台粘贴/上传线程回传给主线程的事件。
#[derive(Debug)]
pub(crate) enum PasteEvent {
    /// 本地剪贴板截图已落盘为 PNG。
    LocalImageSaved {
        upload_id: Option<u64>,
        pane: u16,
        result: Result<PathBuf, String>,
    },
    /// SSH 远端文件上传进度更新。
    RemoteProgress {
        id: u64,
        host: String,
        sent: u64,
        total: u64,
        bytes_per_sec: f64,
        file_name: String,
        file_index: usize,
        file_count: usize,
    },
    /// 文件或截图上传至 SSH 远端主机结束。
    RemoteUploaded {
        id: u64,
        pane: u16,
        host: String,
        outcome: UploadOutcome,
    },
}

/// 待解析的 SSH 上传目标（耗时探测与 `hc` 解析延迟到后台线程执行，不阻塞 UI 主线程）。
enum SshTarget {
    Session(SshSession),
    HcMachine {
        fallback: SshSession,
        hc: hc::HcConfig,
        machine: String,
    },
    DetectFromPs,
}

impl SshTarget {
    fn initial_host(&self) -> String {
        match self {
            Self::Session(s) => s.display_host.clone(),
            Self::HcMachine { machine, .. } => machine.clone(),
            Self::DetectFromPs => "SSH".to_owned(),
        }
    }
}

/// 待上传到远端的内容。
enum UploadPayload {
    Files(Vec<PathBuf>),
    ImagePng(Vec<u8>),
}

/// 流式上传的数据源。
enum UploadSource {
    File(PathBuf),
    Bytes(Vec<u8>),
}

/// 单个待上传文件条目。
struct UploadItem {
    remote_name: String,
    display_name: String,
    size: u64,
    source: UploadSource,
}

/// 后台上传线程的进度上报与取消上下文。
struct UploadCtx {
    id: u64,
    cancel: Arc<AtomicBool>,
    tx: mpsc::Sender<PasteEvent>,
    wake: Arc<dyn Fn() + Send + Sync>,
}

/// 为 Tinc 发起的 `ssh` 参数注入 OpenSSH `ControlMaster` 复用选项，返回 `(实际启动参数, ControlPath)`。
pub(crate) fn ssh_args_with_control(base_args: &[String]) -> (Vec<String>, Option<String>) {
    #[cfg(unix)]
    if let Some(dir) = crate::paths::ssh_control_dir() {
        let control_path = format!("{}/%C", dir.to_string_lossy());
        let mut full = Vec::with_capacity(base_args.len() + 6);
        full.push("-o".to_owned());
        full.push("ControlMaster=auto".to_owned());
        full.push("-o".to_owned());
        full.push(format!("ControlPath={control_path}"));
        full.push("-o".to_owned());
        full.push("ControlPersist=60".to_owned());
        full.extend(base_args.iter().cloned());
        return (full, Some(control_path));
    }
    (base_args.to_vec(), None)
}

/// 从 `user@host:port`、`[ipv6]:port` 或 `~/.ssh/config` 主机别名构造 `SshSession`。
pub(crate) fn ssh_session_for_target(target: &str, display_host: Option<String>) -> SshSession {
    let trimmed = target.trim();
    let mut ssh_args = Vec::new();
    let (host_part, port) = if let Some(rest) = trimmed.strip_prefix('[') {
        if let Some((addr, tail)) = rest.split_once(']') {
            let port = tail
                .strip_prefix(':')
                .and_then(|p| p.parse::<u16>().ok())
                .filter(|&p| p > 0);
            (addr, port)
        } else {
            (trimmed, None)
        }
    } else if let Some((head, p)) = trimmed.rsplit_once(':')
        && !head.contains(':')
        && let Ok(port) = p.parse::<u16>()
        && port > 0
    {
        (head, Some(port))
    } else {
        (trimmed, None)
    };
    if let Some(port) = port {
        ssh_args.push("-p".to_owned());
        ssh_args.push(port.to_string());
    }
    ssh_args.push("--".to_owned());
    ssh_args.push(host_part.to_owned());
    let display = display_host
        .filter(|s| !s.is_empty())
        .unwrap_or_else(|| host_part.rsplit_once('@').map_or(host_part, |(_, h)| h).to_owned());
    SshSession {
        ssh_args,
        display_host: display,
        control_path: None,
    }
}

/// 从命令行文本（如 OSC 133 正在运行的 `ssh -p 2222 user@host`）解析出 `SshSession`。
pub(crate) fn parse_ssh_command_args(cmdline: &str) -> Option<SshSession> {
    let words = terminal::command_words(cmdline)?;
    let (prog, rest) = words;
    let base = Path::new(&prog).file_name().and_then(|n| n.to_str())?;
    if base != "ssh" {
        return None;
    }
    parse_ssh_argv(&rest)
}

/// 解析 `ssh` 的参数列表（不含程序名），保留连接必需的选项并提取目标主机。
fn parse_ssh_argv(argv: &[String]) -> Option<SshSession> {
    const WITH_ARG: &[u8] = b"BbcDEeFIiJLlmOoPpQRSWw";
    const KEEP_WITH_ARG: &[u8] = b"FiJlp";

    let mut preserved = Vec::new();
    let mut control_path: Option<String> = None;
    let mut target: Option<String> = None;
    let mut i = 0;

    while i < argv.len() {
        let arg = &argv[i];
        if arg == "--" {
            if let Some(dest) = argv.get(i + 1) {
                target = Some(dest.clone());
            }
            break;
        }
        if !arg.starts_with('-') || arg == "-" {
            target = Some(arg.clone());
            break;
        }
        let flags = &arg.as_bytes()[1..];
        if flags.len() == 1 && WITH_ARG.contains(&flags[0]) {
            let flag = flags[0];
            let val = argv.get(i + 1)?.clone();
            i += 2;
            match flag {
                b'S' => control_path = Some(val),
                b'o' => {
                    if let Some(cp) = extract_control_path_opt(&val) {
                        control_path = Some(cp);
                    } else if is_safe_ssh_option(&val) {
                        preserved.push("-o".to_owned());
                        preserved.push(val);
                    }
                }
                c if KEEP_WITH_ARG.contains(&c) => {
                    preserved.push(format!("-{}", char::from(c)));
                    preserved.push(val);
                }
                _ => {}
            }
            continue;
        }
        // 处理紧凑写法（如 `-p2222`、`-lroot`）或组合单字母布尔标志（如 `-4At`）。
        if !flags.is_empty() && WITH_ARG.contains(&flags[0]) && flags.len() > 1 {
            let flag = flags[0];
            let val = arg[2..].to_owned();
            i += 1;
            match flag {
                b'S' => control_path = Some(val),
                b'o' => {
                    if let Some(cp) = extract_control_path_opt(&val) {
                        control_path = Some(cp);
                    } else if is_safe_ssh_option(&val) {
                        preserved.push("-o".to_owned());
                        preserved.push(val);
                    }
                }
                c if KEEP_WITH_ARG.contains(&c) => {
                    preserved.push(format!("-{}", char::from(c)));
                    preserved.push(val);
                }
                _ => {}
            }
            continue;
        }
        for &b in flags {
            if b == b'4' || b == b'6' {
                preserved.push(format!("-{}", char::from(b)));
            }
        }
        i += 1;
    }

    let dest = target.filter(|s| !s.is_empty() && !s.starts_with('-'))?;
    // 兼容 `ssh://` URI 作为 ssh 目标参数。
    if dest
        .get(..6)
        .is_some_and(|p| p.eq_ignore_ascii_case("ssh://"))
        && let Some(spec) = parse_ssh_url_spec(&dest)
    {
        let mut ssh_args = preserved;
        ssh_args.extend(spec.ssh_args);
        return Some(SshSession {
            ssh_args,
            display_host: spec.host_name,
            control_path,
        });
    }

    let display_host = dest
        .rsplit_once('@')
        .map_or(dest.as_str(), |(_, h)| h)
        .to_owned();
    preserved.push("--".to_owned());
    preserved.push(dest);
    Some(SshSession {
        ssh_args: preserved,
        display_host,
        control_path,
    })
}

fn extract_control_path_opt(opt: &str) -> Option<String> {
    let (k, v) = opt
        .split_once('=')
        .or_else(|| opt.split_once(char::is_whitespace))?;
    if k.trim().eq_ignore_ascii_case("ControlPath") {
        let v = v.trim().trim_matches('"').trim_matches('\'');
        if !v.is_empty() && !v.eq_ignore_ascii_case("none") {
            return Some(v.to_owned());
        }
    }
    None
}

fn is_safe_ssh_option(opt: &str) -> bool {
    let key = opt
        .split(['=', ' ', '\t'])
        .next()
        .unwrap_or("")
        .trim()
        .to_ascii_lowercase();
    matches!(
        key.as_str(),
        "proxyjump"
            | "proxycommand"
            | "identityfile"
            | "identitiesonly"
            | "port"
            | "user"
            | "hostname"
            | "stricthostkeychecking"
            | "userknownhostsfile"
            | "certificatefile"
    )
}

/// 当本地 Shell 正在运行 `ssh` 但 OSC 133 未捕获命令行时，通过 `ps` 查找无歧义的本机 `ssh` 进程。
#[cfg(unix)]
fn detect_ssh_from_ps() -> Option<SshSession> {
    let output = Command::new("ps")
        .args(["-xww", "-o", "comm=,args="])
        .output()
        .ok()?;
    if !output.status.success() {
        return None;
    }
    let text = String::from_utf8_lossy(&output.stdout);
    let mut found: Option<SshSession> = None;
    for line in text.lines() {
        let trimmed = line.trim();
        if trimmed.is_empty() {
            continue;
        }
        let Some((comm, args)) = trimmed.split_once(char::is_whitespace) else {
            continue;
        };
        let base = Path::new(comm).file_name().and_then(|n| n.to_str());
        if base != Some("ssh") {
            continue;
        }
        let args = args.trim();
        // 排除后台批量/复用控制进程（如 `-W`、`ControlMaster` 持久进程等无目标或内部调用）。
        if args.contains("BatchMode=yes") || args.contains(" -N ") || args.ends_with(" -N") {
            continue;
        }
        let Some(session) = parse_ssh_command_args(args) else {
            continue;
        };
        match &found {
            None => found = Some(session),
            Some(prev) if prev.display_host == session.display_host => {}
            // 本机同时连着多台不同主机且无 OSC 133 命令块信息时，放弃猜测避免传错主机。
            Some(_) => return None,
        }
    }
    found
}

#[cfg(not(unix))]
fn detect_ssh_from_ps() -> Option<SshSession> {
    None
}

/// 把文件名中 Shell 需要引号的字符与 `/` 替换为 `_`，使粘贴后的远端路径尽量无需引号。
pub(crate) fn safe_name(name: &str) -> String {
    let cleaned: String = name
        .chars()
        .map(|c| {
            if c.is_ascii_alphanumeric()
                || matches!(c, '.' | '_' | '-' | '+' | '@')
                || (!c.is_ascii() && !c.is_whitespace() && !c.is_control())
            {
                c
            } else {
                '_'
            }
        })
        .collect();
    let trimmed = cleaned.trim_matches('.');
    if trimmed.is_empty() {
        "file".to_owned()
    } else {
        trimmed.to_owned()
    }
}

/// 将剪贴板 PNG 图片保存到本地粘贴缓存目录（`0700`，自动清理 7 天前旧截图），返回文件路径。
pub(crate) fn save_local_png(dir: &Path, png: &[u8]) -> io::Result<PathBuf> {
    std::fs::create_dir_all(dir)?;
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        let _ = std::fs::set_permissions(dir, std::fs::Permissions::from_mode(0o700));
    }
    let now = SystemTime::now();
    if let Some(cutoff) = now.checked_sub(KEEP_DURATION) {
        remove_old_local_pngs(dir, cutoff);
    }
    let stamp = now
        .duration_since(UNIX_EPOCH)
        .map_or(0, |d| d.as_millis());
    let mut n = 0u32;
    loop {
        let filename = if n == 0 {
            format!("{stamp}-paste.png")
        } else {
            format!("{stamp}-{n}-paste.png")
        };
        let path = dir.join(filename);
        let mut opts = std::fs::OpenOptions::new();
        opts.write(true).create_new(true);
        #[cfg(unix)]
        {
            use std::os::unix::fs::OpenOptionsExt;
            opts.mode(0o600);
        }
        match opts.open(&path) {
            Ok(mut file) => {
                file.write_all(png)?;
                return Ok(path);
            }
            Err(err) if err.kind() == io::ErrorKind::AlreadyExists && n < 100 => n += 1,
            Err(err) => return Err(err),
        }
    }
}

fn remove_old_local_pngs(dir: &Path, cutoff: SystemTime) {
    let Ok(entries) = std::fs::read_dir(dir) else {
        return;
    };
    for entry in entries.flatten() {
        let path = entry.path();
        if path.extension().is_some_and(|e| e == "png")
            && let Ok(meta) = entry.metadata()
            && meta.is_file()
            && meta.modified().is_ok_and(|t| t < cutoff)
        {
            let _ = std::fs::remove_file(path);
        }
    }
}

/// 校验并组装待上传条目列表（不整文件读入内存）。
fn build_upload_items(payload: UploadPayload) -> Result<(Vec<UploadItem>, u64), String> {
    match payload {
        UploadPayload::ImagePng(png) => {
            let size = png.len() as u64;
            if size > MAX_UPLOAD {
                return Err(if crate::i18n::is_en() {
                    format!(
                        "Image size ({}) exceeds upload limit ({})",
                        format_size(size),
                        format_size(MAX_UPLOAD)
                    )
                } else {
                    format!(
                        "图片大小（{}）超过上传上限（{}）",
                        format_size(size),
                        format_size(MAX_UPLOAD)
                    )
                });
            }
            Ok((
                vec![UploadItem {
                    remote_name: "paste.png".to_owned(),
                    display_name: "paste.png".to_owned(),
                    size,
                    source: UploadSource::Bytes(png),
                }],
                size,
            ))
        }
        UploadPayload::Files(files) => {
            let mut total = 0u64;
            let mut out = Vec::with_capacity(files.len());
            for file in files {
                let meta = std::fs::metadata(&file).map_err(|e| {
                    if crate::i18n::is_en() {
                        format!("Failed to read {}: {e}", file.display())
                    } else {
                        format!("无法读取 {}：{e}", file.display())
                    }
                })?;
                if meta.is_dir() {
                    let name = file
                        .file_name()
                        .and_then(|n| n.to_str())
                        .unwrap_or(crate::i18n::tr("文件夹", "folder"));
                    return Err(if crate::i18n::is_en() {
                        format!("Automatic upload of folder \"{name}\" to remote is not supported yet")
                    } else {
                        format!("暂不支持自动上传文件夹「{name}」到远端")
                    });
                }
                let size = meta.len();
                total = total.saturating_add(size);
                if total > MAX_UPLOAD {
                    return Err(if crate::i18n::is_en() {
                        format!(
                            "Total file size ({}) exceeds upload limit ({})",
                            format_size(total),
                            format_size(MAX_UPLOAD)
                        )
                    } else {
                        format!(
                            "文件总大小（{}）超过上传上限（{}）",
                            format_size(total),
                            format_size(MAX_UPLOAD)
                        )
                    });
                }
                let raw_name = file
                    .file_name()
                    .and_then(|n| n.to_str())
                    .unwrap_or("file");
                out.push(UploadItem {
                    remote_name: safe_name(raw_name),
                    display_name: raw_name.to_owned(),
                    size,
                    source: UploadSource::File(file),
                });
            }
            if out.is_empty() {
                return Err(crate::i18n::tr("没有可上传的文件", "No files to upload").to_owned());
            }
            Ok((out, total))
        }
    }
}

/// 在后台线程按 64 KiB 分块将本地文件或截图 PNG 流式上传到 SSH 远端主机，支持实时进度上报与取消。
/// 返回 `(解析后的主机名, 上传结果)`；当 `DetectFromPs` 探测失败且为图片时，已直接落盘本地并发送
/// `PasteEvent::LocalImageSaved`，此时返回 `None`。
fn upload_to_remote(
    target: SshTarget,
    payload: UploadPayload,
    local_png_dir: PathBuf,
    pane_id: u16,
    ctx: UploadCtx,
) -> (String, Option<UploadOutcome>) {
    if ctx.cancel.load(Ordering::Relaxed) {
        return (target.initial_host(), Some(UploadOutcome::Cancelled));
    }

    let session = match target {
        SshTarget::Session(s) => s,
        SshTarget::HcMachine {
            fallback,
            hc,
            machine,
        } => {
            if let Some(resolved) = hc::resolve_machine_target(&hc, &machine) {
                ssh_session_for_target(&resolved, Some(machine))
            } else {
                fallback
            }
        }
        SshTarget::DetectFromPs => match detect_ssh_from_ps() {
            Some(s) => s,
            None => match payload {
                UploadPayload::Files(files) => {
                    return ("SSH".to_owned(), Some(UploadOutcome::FallbackLocalFiles(files)));
                }
                UploadPayload::ImagePng(png) => {
                    let result = save_local_png(&local_png_dir, &png).map_err(|e| e.to_string());
                    let _ = ctx.tx.send(PasteEvent::LocalImageSaved {
                        upload_id: Some(ctx.id),
                        pane: pane_id,
                        result,
                    });
                    (ctx.wake)();
                    return ("SSH".to_owned(), None);
                }
            },
        },
    };
    let host = session.display_host.clone();

    if ctx.cancel.load(Ordering::Relaxed) {
        return (host, Some(UploadOutcome::Cancelled));
    }

    let (items, total_bytes) = match build_upload_items(payload) {
        Ok(v) => v,
        Err(e) => return (host, Some(UploadOutcome::Failed(e))),
    };

    let stamp = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map_or(0, |d| d.as_millis());
    // 多文件且没有既有 ControlPath 时，为本次批量上传临时复用连接，避免重复握手。
    let batch_control = if session.control_path.is_none() && items.len() > 1 {
        #[cfg(unix)]
        {
            crate::paths::ssh_control_dir().map(|d| format!("{}/%C", d.to_string_lossy()))
        }
        #[cfg(not(unix))]
        {
            None
        }
    } else {
        None
    };

    let file_count = items.len();
    let started = Instant::now();
    let mut last_emit: Option<Instant> = None;
    let mut sent_total: u64 = 0;
    let mut chunk_buf = vec![0u8; UPLOAD_CHUNK_SIZE];
    let mut uploaded = Vec::with_capacity(file_count);

    let emit_progress = |sent: u64,
                         file_name: &str,
                         file_index: usize,
                         force: bool,
                         last_emit: &mut Option<Instant>| {
        if !force && last_emit.is_some_and(|t| t.elapsed() < PROGRESS_INTERVAL) {
            return;
        }
        *last_emit = Some(Instant::now());
        let elapsed = started.elapsed().as_secs_f64();
        let bytes_per_sec = if elapsed >= 0.05 && sent > 0 {
            sent as f64 / elapsed
        } else {
            0.0
        };
        let _ = ctx.tx.send(PasteEvent::RemoteProgress {
            id: ctx.id,
            host: host.clone(),
            sent,
            total: total_bytes,
            bytes_per_sec,
            file_name: file_name.to_owned(),
            file_index,
            file_count,
        });
        (ctx.wake)();
    };

    // 同步实际解析出的主机名与总大小，大文件（≥ 1 MiB）由此立即展示右上角进度条。
    if let Some(first) = items.first() {
        emit_progress(0, &first.display_name, 0, true, &mut last_emit);
    }

    for (idx, item) in items.into_iter().enumerate() {
        if ctx.cancel.load(Ordering::Relaxed) {
            return (host, Some(UploadOutcome::Cancelled));
        }
        if idx > 0 {
            emit_progress(sent_total, &item.display_name, idx, true, &mut last_emit);
        }

        let remote_file = if idx == 0 {
            format!("{stamp}-{}", item.remote_name)
        } else {
            format!("{stamp}-{idx}-{}", item.remote_name)
        };
        let cleanup = if idx == 0 {
            r#"find "$d" -type f -mtime +7 -exec rm -f {} + 2>/dev/null; "#
        } else {
            ""
        };
        // 远端写入完成后校验字节数，若中断或大小不符自动删除半截文件。
        let remote_cmd = format!(
            concat!(
                r#"sh -c 'd="${{XDG_CACHE_HOME:-$HOME/.cache}}/tinc/paste"; "#,
                r#"mkdir -p "$d" && chmod 700 "$d" || exit 1; "#,
                r#"{cleanup}"#,
                r#"f="$d/$1"; n="$2"; "#,
                r#"cat > "$f" || {{ rm -f "$f"; exit 1; }}; "#,
                r#"got=$(wc -c < "$f" | tr -d " \t\n"); "#,
                r#"if [ "$got" != "$n" ]; then rm -f "$f"; exit 1; fi; "#,
                r#"printf "%s" "$f"' _ {file} {size}"#
            ),
            cleanup = cleanup,
            file = shell_quote_remote_arg(&remote_file),
            size = item.size,
        );

        let mut cmd = Command::new("ssh");
        cmd.args(["-o", "BatchMode=yes", "-o", "ConnectTimeout=10", "-T"]);
        if let Some(cp) = &session.control_path {
            cmd.args(["-o", "ControlMaster=auto"]);
            cmd.args(["-o", &format!("ControlPath={cp}")]);
        } else if let Some(cp) = &batch_control {
            cmd.args(["-o", "ControlMaster=auto"]);
            cmd.args(["-o", &format!("ControlPath={cp}")]);
            cmd.args(["-o", "ControlPersist=30"]);
        }
        cmd.args(&session.ssh_args);
        cmd.arg(&remote_cmd);
        cmd.stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped());

        let mut child = match cmd.spawn() {
            Ok(c) => c,
            Err(e) => {
                let msg = if crate::i18n::is_en() {
                    format!("Failed to start ssh upload: {e}")
                } else {
                    format!("启动 ssh 上传失败：{e}")
                };
                return (host, Some(UploadOutcome::Failed(msg)));
            }
        };

        let mut write_err: Option<io::Error> = None;
        if let Some(mut stdin) = child.stdin.take() {
            match item.source {
                UploadSource::File(path) => {
                    let mut file = match std::fs::File::open(&path) {
                        Ok(f) => f,
                        Err(e) => {
                            drop(stdin);
                            let _ = child.kill();
                            let _ = child.wait();
                            let msg = if crate::i18n::is_en() {
                                format!("Failed to read {}: {e}", path.display())
                            } else {
                                format!("读取 {} 失败：{e}", path.display())
                            };
                            return (host, Some(UploadOutcome::Failed(msg)));
                        }
                    };
                    loop {
                        if ctx.cancel.load(Ordering::Relaxed) {
                            drop(stdin);
                            let _ = child.kill();
                            let _ = child.wait();
                            return (host, Some(UploadOutcome::Cancelled));
                        }
                        let n = match file.read(&mut chunk_buf) {
                            Ok(0) => break,
                            Ok(n) => n,
                            Err(e) => {
                                drop(stdin);
                                let _ = child.kill();
                                let _ = child.wait();
                                let msg = if crate::i18n::is_en() {
                                    format!("Failed to read {}: {e}", path.display())
                                } else {
                                    format!("读取 {} 失败：{e}", path.display())
                                };
                                return (host, Some(UploadOutcome::Failed(msg)));
                            }
                        };
                        if let Err(e) = stdin.write_all(&chunk_buf[..n]) {
                            write_err = Some(e);
                            break;
                        }
                        sent_total = sent_total.saturating_add(n as u64);
                        emit_progress(sent_total, &item.display_name, idx, false, &mut last_emit);
                    }
                }
                UploadSource::Bytes(bytes) => {
                    for chunk in bytes.chunks(UPLOAD_CHUNK_SIZE) {
                        if ctx.cancel.load(Ordering::Relaxed) {
                            drop(stdin);
                            let _ = child.kill();
                            let _ = child.wait();
                            return (host, Some(UploadOutcome::Cancelled));
                        }
                        if let Err(e) = stdin.write_all(chunk) {
                            write_err = Some(e);
                            break;
                        }
                        sent_total = sent_total.saturating_add(chunk.len() as u64);
                        emit_progress(sent_total, &item.display_name, idx, false, &mut last_emit);
                    }
                }
            }
        }

        if ctx.cancel.load(Ordering::Relaxed) {
            let _ = child.kill();
            let _ = child.wait();
            return (host, Some(UploadOutcome::Cancelled));
        }

        let output = match child.wait_with_output() {
            Ok(o) => o,
            Err(e) => {
                let msg = if crate::i18n::is_en() {
                    format!("Failed waiting for ssh upload: {e}")
                } else {
                    format!("等待 ssh 上传完成失败：{e}")
                };
                return (host, Some(UploadOutcome::Failed(msg)));
            }
        };
        if ctx.cancel.load(Ordering::Relaxed) {
            return (host, Some(UploadOutcome::Cancelled));
        }
        if !output.status.success() {
            let stderr = String::from_utf8_lossy(&output.stderr).trim().to_owned();
            let reason = if !stderr.is_empty() {
                stderr
                    .lines()
                    .last()
                    .unwrap_or(&stderr)
                    .trim()
                    .to_owned()
            } else if let Some(e) = write_err {
                if crate::i18n::is_en() {
                    format!("Failed to write data to remote: {e}")
                } else {
                    format!("向远端写入数据失败：{e}")
                }
            } else {
                let code = output.status.code().unwrap_or(-1);
                if crate::i18n::is_en() {
                    format!("ssh exited with code {code}")
                } else {
                    format!("ssh 退出码 {code}")
                }
            };
            return (host, Some(UploadOutcome::Failed(reason)));
        }
        if let Some(e) = write_err {
            let msg = if crate::i18n::is_en() {
                format!("Failed to write data to remote: {e}")
            } else {
                format!("向远端写入数据失败：{e}")
            };
            return (host, Some(UploadOutcome::Failed(msg)));
        }
        let remote_path = String::from_utf8_lossy(&output.stdout).trim().to_owned();
        if remote_path.is_empty() {
            return (
                host,
                Some(UploadOutcome::Failed(
                    crate::i18n::tr("远端未返回保存路径", "Remote did not return a saved path")
                        .to_owned(),
                )),
            );
        }
        uploaded.push(remote_path);
    }

    (host, Some(UploadOutcome::Done(uploaded)))
}

fn shell_quote_remote_arg(s: &str) -> String {
    let mut out = String::with_capacity(s.len() + 2);
    out.push('\'');
    for ch in s.chars() {
        if ch == '\'' {
            out.push_str("'\\''");
        } else {
            out.push(ch);
        }
    }
    out.push('\'');
    out
}

pub(crate) fn format_size(bytes: u64) -> String {
    const MIB: f64 = (1 << 20) as f64;
    const KIB: f64 = (1 << 10) as f64;
    if bytes >= (1 << 20) {
        format!("{:.1} MB", bytes as f64 / MIB)
    } else if bytes >= (1 << 10) {
        format!("{:.1} KB", bytes as f64 / KIB)
    } else {
        format!("{bytes} B")
    }
}

/// 读取系统剪贴板里的本地文件列表。
fn read_clipboard_files() -> Vec<PathBuf> {
    #[cfg(target_os = "macos")]
    {
        crate::macos::clipboard_files()
    }
    #[cfg(not(target_os = "macos"))]
    {
        Vec::new()
    }
}

/// 读取系统剪贴板里的图片 PNG 字节。
fn read_clipboard_image_png() -> Option<Vec<u8>> {
    #[cfg(target_os = "macos")]
    {
        crate::macos::clipboard_image_png()
    }
    #[cfg(not(target_os = "macos"))]
    {
        None
    }
}

impl TincApp {
    /// 显示一条自动消失的右上角提示信息。
    pub(crate) fn show_notice(&mut self, msg: String) {
        self.error = Some(msg);
        self.error_until = Some(Instant::now() + Duration::from_secs(6));
        self.request_redraw();
    }

    /// 取消当前正在进行的 SSH 远端文件上传。
    pub(crate) fn cancel_upload(&mut self) {
        if let Some(up) = self.upload_progress.take() {
            up.cancel.store(true, Ordering::Relaxed);
            self.request_redraw();
        }
    }

    /// 识别指定窗格当前是否处于 SSH 远端会话中（纯内存判断，不在 UI 线程执行 `ps` 或文件 I/O）：
    /// 1. Tinc 发起的 SSH 标签（带 OpenSSH ControlMaster 复用）；
    /// 2. `herdr-core`（`hc`）远端机器窗格；
    /// 3. 本地 Shell 中手动运行的 `ssh`（优先 OSC 133 运行中命令块，否则标记由后台 `ps` 探测）。
    fn resolve_pane_ssh(&self, pane_id: u16) -> Option<SshTarget> {
        if let Some(session) = self.pane_ssh.get(&pane_id) {
            return Some(SshTarget::Session(session.clone()));
        }
        if let Some(hp) = self.hc_panes.get(&pane_id)
            && let Some((machine, _)) = hp.addr.split_once('/')
            && !machine.is_empty()
        {
            if let Some(found) = self.hc_machines_cache.iter().find(|m| m.name == machine) {
                let target = if found.target.is_empty() {
                    found.name.as_str()
                } else {
                    found.target.as_str()
                };
                return Some(SshTarget::Session(ssh_session_for_target(
                    target,
                    Some(machine.to_owned()),
                )));
            }
            return Some(SshTarget::HcMachine {
                fallback: ssh_session_for_target(machine, Some(machine.to_owned())),
                hc: self.hc_config.clone(),
                machine: machine.to_owned(),
            });
        }
        let pane = self.pane_by_id(pane_id)?;
        let running_ssh_cmd = pane
            .blocks
            .last()
            .filter(|b| b.running())
            .map(|b| b.text.trim())
            .filter(|s| !s.is_empty());
        if let Some(cmd) = running_ssh_cmd
            && let Some(session) = parse_ssh_command_args(cmd)
        {
            return Some(SshTarget::Session(session));
        }
        let proc_base = Path::new(&pane.process)
            .file_name()
            .and_then(|n| n.to_str())
            .unwrap_or(&pane.process);
        if proc_base == "ssh" {
            return Some(SshTarget::DetectFromPs);
        }
        None
    }

    /// 粘贴剪贴板中的文件或截图：
    /// - 文件优先于文字（从 Finder 复制文件时剪贴板同时带文件名文字）；
    /// - 图片仅在剪贴板无文字（`text_empty` 为真）时处理；
    /// - 本地窗格直接粘贴路径/落盘 PNG，SSH 窗格在后台上传到远端后粘贴远端路径。
    /// 返回 `true` 表示已接管处理；返回 `false` 时由调用方按普通文本粘贴。
    pub(super) fn paste_files_or_image(&mut self, pane_id: u16, text_empty: bool) -> bool {
        let files = read_clipboard_files();
        if let Some(target) = self.resolve_pane_ssh(pane_id) {
            if !files.is_empty() {
                self.start_remote_upload(pane_id, target, UploadPayload::Files(files));
                return true;
            }
            if text_empty
                && let Some(png) = read_clipboard_image_png()
            {
                self.start_remote_upload(pane_id, target, UploadPayload::ImagePng(png));
                return true;
            }
            return false;
        }

        if !files.is_empty() {
            let text = files
                .iter()
                .map(|p| shell_quote_path(p))
                .collect::<Vec<_>>()
                .join(" ");
            self.paste_text_to_active(&text);
            return true;
        }
        if text_empty
            && let Some(png) = read_clipboard_image_png()
        {
            let tx = self.paste_tx.clone();
            let wake = Arc::clone(&self.wake);
            let dir = crate::paths::paste_cache_dir();
            let _ = std::thread::Builder::new()
                .name(format!("tinc-paste-img-{pane_id}"))
                .spawn(move || {
                    let result = save_local_png(&dir, &png).map_err(|e| e.to_string());
                    let _ = tx.send(PasteEvent::LocalImageSaved {
                        upload_id: None,
                        pane: pane_id,
                        result,
                    });
                    wake();
                });
            return true;
        }
        false
    }

    /// 处理从 Finder 拖入的文件或目录：SSH 窗格自动上传到远端，本地窗格直接粘贴转义路径。
    pub(super) fn handle_dropped_file(&mut self, path: &Path) {
        if self.settings.open {
            return;
        }
        let Some(pane_id) = self.tabs.get(self.active).map(|t| t.id) else {
            return;
        };
        if let Some(target) = self.resolve_pane_ssh(pane_id) {
            self.start_remote_upload(pane_id, target, UploadPayload::Files(vec![path.to_path_buf()]));
            return;
        }
        let quoted = format!("{} ", shell_quote_path(path));
        self.paste_text_to_active(&quoted);
    }

    fn start_remote_upload(&mut self, pane_id: u16, target: SshTarget, payload: UploadPayload) {
        // 主线程仅做内存元数据提取，文件 `metadata` / `is_dir` 与 `ps` 探测全部放到后台线程。
        let (first_name, file_count, initial_total) = match &payload {
            UploadPayload::Files(files) => {
                let first_name = files
                    .first()
                    .and_then(|f| f.file_name())
                    .and_then(|n| n.to_str())
                    .unwrap_or("file")
                    .to_owned();
                (first_name, files.len(), 0)
            }
            UploadPayload::ImagePng(png) => {
                let size = png.len() as u64;
                if size > MAX_UPLOAD {
                    self.show_notice(if crate::i18n::is_en() {
                        format!(
                            "Image size ({}) exceeds remote upload limit ({})",
                            format_size(size),
                            format_size(MAX_UPLOAD)
                        )
                    } else {
                        format!(
                            "图片大小（{}）超过远端上传上限（{}）",
                            format_size(size),
                            format_size(MAX_UPLOAD)
                        )
                    });
                    return;
                }
                ("paste.png".to_owned(), 1, size)
            }
        };

        // 若已有前一次上传仍在进行，先置取消标志再由新上传接管进度条。
        if let Some(prev) = self.upload_progress.take() {
            prev.cancel.store(true, Ordering::Relaxed);
        }

        self.upload_seq = self.upload_seq.wrapping_add(1);
        let id = self.upload_seq;
        let cancel = Arc::new(AtomicBool::new(false));
        let initial_host = target.initial_host();
        self.upload_progress = Some(UploadProgress {
            id,
            host: initial_host,
            file_name: first_name,
            file_index: 0,
            file_count,
            sent: 0,
            total: initial_total,
            bytes_per_sec: 0.0,
            started_at: Instant::now(),
            cancel: Arc::clone(&cancel),
        });
        self.request_redraw();

        let tx = self.paste_tx.clone();
        let wake = Arc::clone(&self.wake);
        let local_png_dir = crate::paths::paste_cache_dir();
        let _ = std::thread::Builder::new()
            .name(format!("tinc-ssh-upload-{pane_id}"))
            .spawn(move || {
                let ctx = UploadCtx {
                    id,
                    cancel,
                    tx: tx.clone(),
                    wake: Arc::clone(&wake),
                };
                let (host, outcome) = upload_to_remote(target, payload, local_png_dir, pane_id, ctx);
                if let Some(outcome) = outcome {
                    let _ = tx.send(PasteEvent::RemoteUploaded {
                        id,
                        pane: pane_id,
                        host,
                        outcome,
                    });
                    wake();
                }
            });
    }

    /// 消费后台粘贴/上传线程回传的事件，更新进度、完成路径粘贴或展示状态提示。
    pub(super) fn poll_paste_events(&mut self) -> bool {
        let mut changed = false;
        while let Ok(ev) = self.paste_rx.try_recv() {
            changed = true;
            match ev {
                PasteEvent::LocalImageSaved {
                    upload_id,
                    pane,
                    result,
                } => {
                    if let Some(id) = upload_id
                        && self.upload_progress.as_ref().is_some_and(|u| u.id == id)
                    {
                        self.upload_progress = None;
                    }
                    match result {
                        Ok(path) => {
                            let text = shell_quote_path(&path);
                            if self.tabs.get(self.active).is_some_and(|t| t.id == pane) {
                                self.paste_text_to_active(&text);
                            } else {
                                self.show_notice(if crate::i18n::is_en() {
                                    format!("Clipboard image saved to {text}")
                                } else {
                                    format!("剪贴板图片已保存至 {text}")
                                });
                            }
                        }
                        Err(err) => {
                            self.show_notice(if crate::i18n::is_en() {
                                format!("Failed to save clipboard image: {err}")
                            } else {
                                format!("保存剪贴板图片失败：{err}")
                            });
                        }
                    }
                }
                PasteEvent::RemoteProgress {
                    id,
                    host,
                    sent,
                    total,
                    bytes_per_sec,
                    file_name,
                    file_index,
                    file_count,
                } => {
                    if let Some(up) = self.upload_progress.as_mut()
                        && up.id == id
                    {
                        up.host = host;
                        up.sent = sent;
                        up.total = total;
                        up.bytes_per_sec = bytes_per_sec;
                        up.file_name = file_name;
                        up.file_index = file_index;
                        up.file_count = file_count;
                    }
                }
                PasteEvent::RemoteUploaded {
                    id,
                    pane,
                    host,
                    outcome,
                } => {
                    if self.upload_progress.as_ref().is_some_and(|u| u.id == id) {
                        self.upload_progress = None;
                    }
                    match outcome {
                        UploadOutcome::Done(paths) => {
                            let text = paths
                                .iter()
                                .map(|p| shell_quote_path(Path::new(p)))
                                .collect::<Vec<_>>()
                                .join(" ");
                            if self.tabs.get(self.active).is_some_and(|t| t.id == pane) {
                                self.paste_text_to_active(&text);
                            } else {
                                self.show_notice(if crate::i18n::is_en() {
                                    format!("Uploaded to {host}: {text}")
                                } else {
                                    format!("已上传至 {host}：{text}")
                                });
                            }
                        }
                        UploadOutcome::FallbackLocalFiles(files) => {
                            let text = files
                                .iter()
                                .map(|p| shell_quote_path(p))
                                .collect::<Vec<_>>()
                                .join(" ");
                            if self.tabs.get(self.active).is_some_and(|t| t.id == pane) {
                                self.paste_text_to_active(&text);
                            }
                        }
                        UploadOutcome::Cancelled => {}
                        UploadOutcome::Failed(err) => {
                            self.show_notice(if crate::i18n::is_en() {
                                format!("Failed to upload to {host}: {err}")
                            } else {
                                format!("上传到 {host} 失败：{err}")
                            });
                        }
                    }
                }
            }
        }
        changed
    }
}

fn shell_quote_path(path: &Path) -> String {
    let s = path.to_string_lossy();
    if !s.is_empty()
        && s.bytes().all(|b| {
            b.is_ascii_alphanumeric() || matches!(b, b'/' | b'.' | b'_' | b'-' | b'+' | b':' | b'@')
        })
    {
        return s.into_owned();
    }
    let mut out = String::with_capacity(s.len() + 2);
    out.push('\'');
    for ch in s.chars() {
        if ch == '\'' {
            out.push_str("'\\''");
        } else {
            out.push(ch);
        }
    }
    out.push('\'');
    out
}


#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn safe_name_replaces_shell_special_chars() {
        assert_eq!(
            safe_name("Screenshot 2026-12-11 at 10.png"),
            "Screenshot_2026-12-11_at_10.png"
        );
        assert_eq!(safe_name("a'b\"c$(d).txt"), "a_b_c__d_.txt");
        assert_eq!(safe_name("截图 1.png"), "截图_1.png");
    }

    #[test]
    fn parse_ssh_command_preserves_connection_flags() {
        let s = parse_ssh_command_args(
            "ssh -p 2222 -i ~/.ssh/id_ed25519 -J bastion dev@prod.example.com tmux attach",
        )
        .expect("should parse ssh command");
        assert_eq!(s.display_host, "prod.example.com");
        assert_eq!(
            s.ssh_args,
            vec![
                "-p",
                "2222",
                "-i",
                "~/.ssh/id_ed25519",
                "-J",
                "bastion",
                "--",
                "dev@prod.example.com"
            ]
        );
    }

    #[test]
    fn parse_ssh_command_extracts_control_path() {
        let s = parse_ssh_command_args("ssh -S /tmp/my.sock -4 mybox").unwrap();
        assert_eq!(s.display_host, "mybox");
        assert_eq!(s.control_path.as_deref(), Some("/tmp/my.sock"));
        assert_eq!(s.ssh_args, vec!["-4", "--", "mybox"]);
    }

    #[test]
    fn ssh_session_for_target_parses_port() {
        let s = ssh_session_for_target("ubuntu@10.0.0.5:2200", None);
        assert_eq!(s.display_host, "10.0.0.5");
        assert_eq!(s.ssh_args, vec!["-p", "2200", "--", "ubuntu@10.0.0.5"]);
    }

    #[test]
    fn shell_quote_path_escapes_spaces_and_single_quotes() {
        assert_eq!(shell_quote_path(Path::new("/tmp/a_b-1.txt")), "/tmp/a_b-1.txt");
        assert_eq!(shell_quote_path(Path::new("/tmp/my file's.txt")), "'/tmp/my file'\\''s.txt'");
    }
}

