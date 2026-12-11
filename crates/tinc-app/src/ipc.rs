//! 面向 AI Agent 与外部脚本的本地 Unix Socket 控制通道（借鉴 Rex CLI）。
//!
//! Tinc 启动 GUI 时在临时目录创建仅当前用户可读写的 Unix Domain Socket，
//! 并将路径写入 `$TINC_SOCKET`（连同 `$TINC_WINDOW`、`$TINC_PANE`、`TERM_PROGRAM=tinc`）
//! 注入到每个终端 PTY；外部脚本或 Coding Agent 通过 `tinc ls / split / send / capture / focus`
//! 即可查询窗口状态、拆分窗格、注入命令或抓取终端输出。

#[cfg(unix)]
use std::io::{BufRead, BufReader, Write};
#[cfg(unix)]
use std::os::unix::net::{UnixListener, UnixStream};
use std::path::PathBuf;
use std::sync::{OnceLock, mpsc};
use std::time::Duration;

/// `tinc wait` / `tinc send --wait` 的等待目标条件。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum WaitCondition {
    /// 等待任务完成（OSC 7501 `done`、OSC 133 命令块正常结束或进程退出）。
    Done,
    /// 等待程序阻塞需要人工处理（OSC 7501 `blocked` 或识别到确认提示）。
    Blocked,
    /// 等待程序报错（OSC 7501 `error` 或非零退出码）。
    Error,
    /// 等待程序进入空闲状态（OSC 7501 `idle` 或命令结束）。
    Idle,
    /// 等待任意终态或需关注状态（`done` / `blocked` / `error` / 进程退出）。
    Any,
}

impl WaitCondition {
    /// 从字符串解析等待条件。
    pub fn parse(s: &str) -> Option<Self> {
        match s.trim().to_ascii_lowercase().as_str() {
            "done" => Some(Self::Done),
            "blocked" => Some(Self::Blocked),
            "error" => Some(Self::Error),
            "idle" => Some(Self::Idle),
            "any" => Some(Self::Any),
            _ => None,
        }
    }

    /// 返回条件的规范名称。
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Done => "done",
            Self::Blocked => "blocked",
            Self::Error => "error",
            Self::Idle => "idle",
            Self::Any => "any",
        }
    }
}

/// `tinc split` 的拆分方向。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum SplitDirection {
    /// 左右拆分（默认）。
    Horizontal,
    /// 上下拆分。
    Vertical,
}

impl SplitDirection {
    /// 从字符串解析拆分方向（支持 `h`/`horizontal`/`right` 与 `v`/`vertical`/`down`）。
    pub fn parse(s: &str) -> Option<Self> {
        match s.trim().to_ascii_lowercase().as_str() {
            "h" | "horiz" | "horizontal" | "right" => Some(Self::Horizontal),
            "v" | "vert" | "vertical" | "down" => Some(Self::Vertical),
            _ => None,
        }
    }

    /// 返回规范短名称。
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Horizontal => "h",
            Self::Vertical => "v",
        }
    }
}

/// 多窗格 `tinc wait` 的并发等待模式。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum WaitMode {
    /// 任意一个窗格满足条件即返回（默认）。
    Any,
    /// 等待全部指定窗格均满足条件后汇总返回。
    All,
}

impl WaitMode {
    /// 从字符串解析并发等待模式。
    pub fn parse(s: &str) -> Option<Self> {
        match s.trim().to_ascii_lowercase().as_str() {
            "any" => Some(Self::Any),
            "all" => Some(Self::All),
            _ => None,
        }
    }

    /// 返回规范名称。
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Any => "any",
            Self::All => "all",
        }
    }
}

/// 单个 IPC 请求（由监听线程解析后发往 `winit` 主线程执行）。
#[derive(Debug, Clone)]
pub enum IpcRequest {
    /// 列出所有窗口、标签与窗格（含 OSC 7501 状态、语义标签与启发式识别的 Agent）。
    List,
    /// 新建终端标签。
    New {
        /// 可选工作目录。
        cwd: Option<String>,
        /// 可选要运行的命令。
        cmd: Option<String>,
        /// 可选给新窗格绑定的语义标签。
        tag: Option<String>,
    },
    /// 拆分指定或活动窗格。
    Split {
        /// 目标窗格编号（缺省时按 `target_tag` 或活动窗格定位）。
        pane: Option<u16>,
        /// 按语义标签定位待拆分的源窗格。
        target_tag: Option<String>,
        /// 拆分方向（默认左右 `Horizontal`）。
        direction: SplitDirection,
        /// 可选工作目录。
        cwd: Option<String>,
        /// 可选要运行的命令。
        cmd: Option<String>,
        /// 可选给新拆分窗格绑定的语义标签。
        tag: Option<String>,
    },
    /// 向指定或活动窗格发送输入文本，可选原子化等待目标状态。
    Send {
        /// 目标窗格编号（缺省时按 `tag` 或活动窗格定位）。
        pane: Option<u16>,
        /// 按语义标签定位目标窗格。
        tag: Option<String>,
        /// 要写入 PTY 的原始文本。
        text: String,
        /// 是否在末尾追加回车（`\r`）。
        enter: bool,
        /// 发送后原子化等待的目标条件（若目标当前已 `blocked` 则拒绝发送）。
        wait: Option<WaitCondition>,
        /// 等待超时（毫秒）。
        timeout_ms: Option<u64>,
    },
    /// 事件驱动等待单个或多个窗格达到目标状态。
    Wait {
        /// 目标窗格编号（单窗格兼容字段）。
        pane: Option<u16>,
        /// 多个目标窗格编号（非空时覆盖单 `pane`）。
        panes: Vec<u16>,
        /// 按语义标签定位单个目标窗格。
        tag: Option<String>,
        /// 按语义标签定位多个目标窗格。
        tags: Vec<String>,
        /// 多窗格并发等待模式（`any` / `all`）。
        mode: WaitMode,
        /// 等待条件。
        until: WaitCondition,
        /// 等待超时（毫秒，默认 300000）。
        timeout_ms: Option<u64>,
    },
    /// 抓取指定或活动窗格的可见屏幕、历史行或最后一条命令块（OSC 133）。
    Capture {
        /// 目标窗格编号（缺省时按 `tag` 或活动窗格定位）。
        pane: Option<u16>,
        /// 按语义标签定位目标窗格。
        tag: Option<String>,
        /// 最多返回的行数（默认 200）。
        lines: usize,
        /// 若为 true 则按 OSC 133 命令块结构化抓取最后一条命令及退出码。
        last_command: bool,
    },
    /// 切换到并聚焦指定窗格。
    Focus {
        /// 目标窗格编号。
        pane: Option<u16>,
        /// 按语义标签定位目标窗格。
        tag: Option<String>,
    },
    /// 关闭指定窗格（跳过交互确认框，供自动化编排清理一次性窗格）。
    Close {
        /// 目标窗格编号（缺省时按 `tag` 或活动窗格定位）。
        pane: Option<u16>,
        /// 按语义标签定位目标窗格。
        tag: Option<String>,
    },
    /// 给指定窗格设置或清除语义标签。
    Tag {
        /// 目标窗格编号（缺省时取活动窗格）。
        pane: Option<u16>,
        /// 语义标签名（空字符串表示清除标签）。
        tag: String,
    },
    /// 使用系统默认应用打开一张或多张本地图片。
    Preview {
        /// 可选目标窗格编号（用于路由到对应窗口）。
        pane: Option<u16>,
        /// 本地图片绝对路径列表。
        paths: Vec<String>,
        /// 可选自定义标题。
        title: Option<String>,
        /// 兼容旧参数：若为 true 则直接返回成功。
        close: bool,
    },
}

/// 等待类请求的默认超时（毫秒：5 分钟）。
pub const DEFAULT_WAIT_TIMEOUT_MS: u64 = 300_000;
/// 等待类请求允许的最大超时（毫秒：1 小时）。
pub const MAX_WAIT_TIMEOUT_MS: u64 = 3_600_000;

/// 当前 GUI 实例监听的 Socket 路径（供 `local_env` 注入 `$TINC_SOCKET`）。
static SOCKET_PATH: OnceLock<PathBuf> = OnceLock::new();

/// 返回当前 GUI 进程监听的 Socket 路径（若已启动）。
pub fn current_socket_path() -> Option<&'static PathBuf> {
    SOCKET_PATH.get()
}

/// 返回当前用户的稳定标识（零 `unsafe`：优先读取 `$HOME` 目录的 Unix uid）。
fn current_user_tag() -> String {
    #[cfg(unix)]
    {
        use std::os::unix::fs::MetadataExt;
        if let Some(home) = std::env::var_os("HOME")
            && let Ok(meta) = std::fs::metadata(home)
        {
            return meta.uid().to_string();
        }
    }
    std::env::var("USER")
        .or_else(|_| std::env::var("LOGNAME"))
        .unwrap_or_else(|_| "user".to_owned())
        .chars()
        .filter(|c| c.is_ascii_alphanumeric() || matches!(c, '_' | '-'))
        .collect()
}

/// 记录当前活跃实例 Socket 路径的指针文件（供未在 Tinc 内运行的 CLI 查找活跃窗口）。
fn pointer_path() -> PathBuf {
    let dir = std::env::temp_dir();
    let user = current_user_tag();
    dir.join(format!("tinc-{user}.sock-path"))
}

/// 持有 IPC 监听资源，应用退出时自动清理 Socket 文件。
pub struct IpcGuard {
    path: PathBuf,
}

impl Drop for IpcGuard {
    fn drop(&mut self) {
        let _ = std::fs::remove_file(&self.path);
        let ptr = pointer_path();
        if let Ok(saved) = std::fs::read_to_string(&ptr)
            && PathBuf::from(saved.trim()) == self.path
        {
            let _ = std::fs::remove_file(ptr);
        }
    }
}

/// 启动本地 Unix Socket 监听线程；收到合法请求时通过 `dispatch` 投递给主事件循环并回写 JSON 响应。
#[cfg(unix)]
pub fn start_server(
    dispatch: impl Fn(IpcRequest, mpsc::Sender<String>) + Send + Sync + 'static,
) -> Option<IpcGuard> {
    use std::os::unix::fs::PermissionsExt;

    let user = current_user_tag();
    let pid = std::process::id();
    let path = std::env::temp_dir().join(format!("tinc-{user}-{pid}.sock"));
    let _ = std::fs::remove_file(&path);
    let listener = UnixListener::bind(&path).ok()?;
    let _ = std::fs::set_permissions(&path, std::fs::Permissions::from_mode(0o600));
    let _ = SOCKET_PATH.set(path.clone());
    let _ = crate::paths::write_atomic(&pointer_path(), &path.to_string_lossy(), true);

    let dispatch = std::sync::Arc::new(dispatch);
    std::thread::Builder::new()
        .name("tinc-ipc".to_owned())
        .spawn(move || {
            for stream in listener.incoming().flatten() {
                let dispatch = std::sync::Arc::clone(&dispatch);
                std::thread::spawn(move || handle_connection(stream, &*dispatch));
            }
        })
        .ok()?;

    Some(IpcGuard { path })
}

#[cfg(not(unix))]
pub fn start_server(
    _dispatch: impl Fn(IpcRequest, mpsc::Sender<String>) + Send + Sync + 'static,
) -> Option<IpcGuard> {
    None
}

#[cfg(unix)]
fn handle_connection(
    mut stream: UnixStream,
    dispatch: &(dyn Fn(IpcRequest, mpsc::Sender<String>) + Send + Sync),
) {
    let _ = stream.set_read_timeout(Some(Duration::from_secs(5)));
    let _ = stream.set_write_timeout(Some(Duration::from_secs(5)));
    let mut line = String::new();
    {
        let mut reader = BufReader::new(&stream);
        if reader.read_line(&mut line).is_err() || line.trim().is_empty() {
            return;
        }
    }
    let response = match parse_request(line.trim()) {
        Ok(req) => {
            let wait_timeout = match &req {
                IpcRequest::Wait { timeout_ms, .. }
                | IpcRequest::Send {
                    wait: Some(_),
                    timeout_ms,
                    ..
                } => {
                    let ms = timeout_ms
                        .unwrap_or(DEFAULT_WAIT_TIMEOUT_MS)
                        .clamp(100, MAX_WAIT_TIMEOUT_MS);
                    Duration::from_millis(ms.saturating_add(1_500))
                }
                _ => Duration::from_secs(5),
            };
            let (tx, rx) = mpsc::channel();
            dispatch(req, tx);
            rx.recv_timeout(wait_timeout)
                .unwrap_or_else(|_| json_error("wait_timeout"))
        }
        Err(err) => json_error(&err),
    };
    let _ = stream.write_all(response.as_bytes());
    let _ = stream.write_all(b"\n");
    let _ = stream.flush();
}

/// 客户端向运行中的 Tinc GUI 发送一条 JSON 请求并读取单行 JSON 响应（默认 5 秒超时）。
#[cfg(unix)]
pub fn send_request(payload: &str) -> Result<String, String> {
    send_request_with_timeout(payload, Duration::from_secs(5))
}

/// 客户端向运行中的 Tinc GUI 发送一条 JSON 请求并指定读取超时。
#[cfg(unix)]
pub fn send_request_with_timeout(payload: &str, read_timeout: Duration) -> Result<String, String> {
    let sock = resolve_client_socket()?;
    let mut stream = UnixStream::connect(&sock).map_err(|e| {
        if crate::i18n::is_en() {
            format!("Failed to connect to Tinc instance ({}): {e}", sock.display())
        } else {
            format!("无法连接到 Tinc 实例（{}）：{e}", sock.display())
        }
    })?;
    let _ = stream.set_read_timeout(Some(read_timeout));
    let _ = stream.set_write_timeout(Some(Duration::from_secs(5)));
    stream
        .write_all(payload.as_bytes())
        .and_then(|_| stream.write_all(b"\n"))
        .and_then(|_| stream.flush())
        .map_err(|e| {
            if crate::i18n::is_en() {
                format!("Failed to send request: {e}")
            } else {
                format!("发送请求失败：{e}")
            }
        })?;
    let mut line = String::new();
    let mut reader = BufReader::new(&stream);
    reader.read_line(&mut line).map_err(|e| {
        if crate::i18n::is_en() {
            format!("Failed to read response: {e}")
        } else {
            format!("读取响应失败：{e}")
        }
    })?;
    Ok(line.trim_end_matches(['\r', '\n']).to_owned())
}

#[cfg(not(unix))]
pub fn send_request(_payload: &str) -> Result<String, String> {
    Err(crate::i18n::tr(
        "当前平台暂不支持本地 IPC 控制",
        "Local IPC control is not supported on this platform",
    )
    .to_owned())
}

#[cfg(not(unix))]
pub fn send_request_with_timeout(_payload: &str, _read_timeout: Duration) -> Result<String, String> {
    Err(crate::i18n::tr(
        "当前平台暂不支持本地 IPC 控制",
        "Local IPC control is not supported on this platform",
    )
    .to_owned())
}

#[cfg(unix)]
fn resolve_client_socket() -> Result<PathBuf, String> {
    if let Some(env) = std::env::var_os("TINC_SOCKET") {
        let p = PathBuf::from(env);
        if p.exists() {
            return Ok(p);
        }
    }
    let ptr = pointer_path();
    if let Ok(saved) = std::fs::read_to_string(&ptr) {
        let p = PathBuf::from(saved.trim());
        if p.exists() {
            return Ok(p);
        }
    }
    Err(crate::i18n::tr(
        "未找到正在运行的 Tinc 实例（请先启动 Tinc，或在 Tinc 终端内运行）",
        "No running Tinc instance found (launch Tinc first, or run inside a Tinc terminal)",
    )
    .to_owned())
}

/// 构造错误 JSON 响应。
pub fn json_error(message: &str) -> String {
    format!("{{\"ok\":false,\"error\":{}}}", json_string(message))
}

/// 将字符串按 RFC 8259 转义为带引号的 JSON 字符串。
pub fn json_string(s: &str) -> String {
    let mut out = String::with_capacity(s.len() + 2);
    out.push('"');
    for ch in s.chars() {
        match ch {
            '"' => out.push_str("\\\""),
            '\\' => out.push_str("\\\\"),
            '\n' => out.push_str("\\n"),
            '\r' => out.push_str("\\r"),
            '\t' => out.push_str("\\t"),
            '\x08' => out.push_str("\\b"),
            '\x0c' => out.push_str("\\f"),
            c if (c as u32) < 0x20 => {
                use std::fmt::Write as _;
                let _ = write!(out, "\\u{:04x}", c as u32);
            }
            c => out.push(c),
        }
    }
    out.push('"');
    out
}

/// 解析客户端发来的单层 JSON 对象请求（零外部依赖）。
fn parse_request(input: &str) -> Result<IpcRequest, String> {
    let map = parse_flat_json_object(input)?;
    let cmd = map
        .get("op")
        .and_then(|v| v.as_str())
        .ok_or_else(|| "missing field 'op'".to_owned())?;
    let parse_pane = |key: &str| {
        map.get(key)
            .and_then(|v| v.as_u64())
            .and_then(|n| u16::try_from(n).ok())
    };
    let parse_str = |key: &str| map.get(key).and_then(|v| v.as_str()).map(str::to_owned);
    match cmd {
        "ls" => Ok(IpcRequest::List),
        "new" => Ok(IpcRequest::New {
            cwd: parse_str("cwd"),
            cmd: parse_str("cmd"),
            tag: parse_str("tag"),
        }),
        "split" => {
            let direction = match map.get("direction").and_then(|v| v.as_str()) {
                Some(s) => SplitDirection::parse(s)
                    .ok_or_else(|| format!("invalid direction '{s}' (expected h|v)"))?,
                None => SplitDirection::Horizontal,
            };
            Ok(IpcRequest::Split {
                pane: parse_pane("pane"),
                target_tag: parse_str("target_tag"),
                direction,
                cwd: parse_str("cwd"),
                cmd: parse_str("cmd"),
                tag: parse_str("tag"),
            })
        }
        "send" => {
            let text = map
                .get("text")
                .and_then(|v| v.as_str())
                .ok_or_else(|| "missing field 'text'".to_owned())?
                .to_owned();
            let enter = map.get("enter").and_then(|v| v.as_bool()).unwrap_or(false);
            let wait = match map.get("wait").and_then(|v| v.as_str()) {
                Some(s) => Some(
                    WaitCondition::parse(s)
                        .ok_or_else(|| format!("invalid wait condition '{s}'"))?,
                ),
                None => None,
            };
            let timeout_ms = map.get("timeout_ms").and_then(|v| v.as_u64());
            Ok(IpcRequest::Send {
                pane: parse_pane("pane"),
                tag: parse_str("tag"),
                text,
                enter,
                wait,
                timeout_ms,
            })
        }
        "wait" => {
            let until = match map.get("until").and_then(|v| v.as_str()) {
                Some(s) => WaitCondition::parse(s)
                    .ok_or_else(|| format!("invalid wait condition '{s}'"))?,
                None => WaitCondition::Done,
            };
            let mode = match map.get("mode").and_then(|v| v.as_str()) {
                Some(s) => WaitMode::parse(s)
                    .ok_or_else(|| format!("invalid wait mode '{s}' (expected any|all)"))?,
                None => WaitMode::Any,
            };
            let panes = map
                .get("panes")
                .and_then(|v| v.as_u64_array())
                .map(|arr| {
                    arr.iter()
                        .filter_map(|&n| u16::try_from(n).ok())
                        .collect::<Vec<_>>()
                })
                .unwrap_or_default();
            let tags = map
                .get("tags")
                .and_then(|v| v.as_str_array())
                .map(|arr| arr.to_vec())
                .unwrap_or_default();
            let timeout_ms = map.get("timeout_ms").and_then(|v| v.as_u64());
            Ok(IpcRequest::Wait {
                pane: parse_pane("pane"),
                panes,
                tag: parse_str("tag"),
                tags,
                mode,
                until,
                timeout_ms,
            })
        }
        "capture" => {
            let lines = map
                .get("lines")
                .and_then(|v| v.as_u64())
                .map(|n| (n as usize).clamp(1, 5000))
                .unwrap_or(200);
            let last_command = map
                .get("last_command")
                .and_then(|v| v.as_bool())
                .unwrap_or(false);
            Ok(IpcRequest::Capture {
                pane: parse_pane("pane"),
                tag: parse_str("tag"),
                lines,
                last_command,
            })
        }
        "focus" => {
            let pane = parse_pane("pane");
            let tag = parse_str("tag");
            if pane.is_none() && tag.is_none() {
                return Err("missing field 'pane' or 'tag'".to_owned());
            }
            Ok(IpcRequest::Focus { pane, tag })
        }
        "close" => Ok(IpcRequest::Close {
            pane: parse_pane("pane"),
            tag: parse_str("tag"),
        }),
        "tag" => {
            let tag = map
                .get("tag")
                .and_then(|v| v.as_str())
                .ok_or_else(|| "missing field 'tag'".to_owned())?
                .to_owned();
            Ok(IpcRequest::Tag {
                pane: parse_pane("pane"),
                tag,
            })
        }
        "preview" => {
            let close = map.get("close").and_then(|v| v.as_bool()).unwrap_or(false);
            let paths = map
                .get("paths")
                .and_then(|v| v.as_str_array())
                .map(|arr| arr.to_vec())
                .unwrap_or_default();
            if !close && paths.is_empty() {
                return Err("missing field 'paths'".to_owned());
            }
            Ok(IpcRequest::Preview {
                pane: parse_pane("pane"),
                paths,
                title: parse_str("title"),
                close,
            })
        }
        other => Err(format!("unknown op '{other}'")),
    }
}

#[derive(Debug)]
enum JsonVal {
    Str(String),
    StrArr(Vec<String>),
    NumArr(Vec<u64>),
    Num(u64),
    Bool(bool),
    Null,
}

impl JsonVal {
    fn as_str(&self) -> Option<&str> {
        match self {
            Self::Str(s) => Some(s.as_str()),
            _ => None,
        }
    }
    fn as_str_array(&self) -> Option<&[String]> {
        match self {
            Self::StrArr(v) => Some(v.as_slice()),
            _ => None,
        }
    }
    fn as_u64_array(&self) -> Option<&[u64]> {
        match self {
            Self::NumArr(v) => Some(v.as_slice()),
            _ => None,
        }
    }
    fn as_u64(&self) -> Option<u64> {
        match self {
            Self::Num(n) => Some(*n),
            _ => None,
        }
    }
    fn as_bool(&self) -> Option<bool> {
        match self {
            Self::Bool(b) => Some(*b),
            _ => None,
        }
    }
}

fn parse_flat_json_object(s: &str) -> Result<std::collections::BTreeMap<String, JsonVal>, String> {
    let mut chars = s.chars().peekable();
    let skip_ws = |it: &mut std::iter::Peekable<std::str::Chars<'_>>| {
        while it.peek().is_some_and(|c| c.is_whitespace()) {
            it.next();
        }
    };
    skip_ws(&mut chars);
    if chars.next() != Some('{') {
        return Err("expected '{'".to_owned());
    }
    let mut map = std::collections::BTreeMap::new();
    loop {
        skip_ws(&mut chars);
        if chars.peek() == Some(&'}') {
            chars.next();
            break;
        }
        let key = parse_json_str(&mut chars)?;
        skip_ws(&mut chars);
        if chars.next() != Some(':') {
            return Err("expected ':'".to_owned());
        }
        skip_ws(&mut chars);
        let val = match chars.peek().copied() {
            Some('"') => JsonVal::Str(parse_json_str(&mut chars)?),
            Some('[') => parse_json_array(&mut chars)?,
            Some('t') => {
                consume_lit(&mut chars, "true")?;
                JsonVal::Bool(true)
            }
            Some('f') => {
                consume_lit(&mut chars, "false")?;
                JsonVal::Bool(false)
            }
            Some('n') => {
                consume_lit(&mut chars, "null")?;
                JsonVal::Null
            }
            Some(c) if c.is_ascii_digit() => {
                let mut num = String::new();
                while chars.peek().is_some_and(|c| c.is_ascii_digit()) {
                    num.push(chars.next().unwrap_or('0'));
                }
                let n = num.parse::<u64>().map_err(|_| "invalid number".to_owned())?;
                JsonVal::Num(n)
            }
            _ => return Err("unexpected value token".to_owned()),
        };
        map.insert(key, val);
        skip_ws(&mut chars);
        match chars.peek().copied() {
            Some(',') => {
                chars.next();
            }
            Some('}') => {
                chars.next();
                break;
            }
            _ => return Err("expected ',' or '}'".to_owned()),
        }
    }
    Ok(map)
}

fn parse_json_array(
    chars: &mut std::iter::Peekable<std::str::Chars<'_>>,
) -> Result<JsonVal, String> {
    let skip_ws = |it: &mut std::iter::Peekable<std::str::Chars<'_>>| {
        while it.peek().is_some_and(|c| c.is_whitespace()) {
            it.next();
        }
    };
    if chars.next() != Some('[') {
        return Err("expected '['".to_owned());
    }
    skip_ws(chars);
    if chars.peek() == Some(&']') {
        chars.next();
        return Ok(JsonVal::StrArr(Vec::new()));
    }
    if chars.peek().is_some_and(|c| c.is_ascii_digit()) {
        let mut nums = Vec::new();
        loop {
            skip_ws(chars);
            let mut num = String::new();
            while chars.peek().is_some_and(|c| c.is_ascii_digit()) {
                num.push(chars.next().unwrap_or('0'));
            }
            if num.is_empty() {
                return Err("expected number in array".to_owned());
            }
            let n = num.parse::<u64>().map_err(|_| "invalid number".to_owned())?;
            nums.push(n);
            skip_ws(chars);
            match chars.peek().copied() {
                Some(',') => {
                    chars.next();
                }
                Some(']') => {
                    chars.next();
                    break;
                }
                _ => return Err("expected ',' or ']'".to_owned()),
            }
        }
        return Ok(JsonVal::NumArr(nums));
    }
    let mut out = Vec::new();
    loop {
        skip_ws(chars);
        out.push(parse_json_str(chars)?);
        skip_ws(chars);
        match chars.peek().copied() {
            Some(',') => {
                chars.next();
            }
            Some(']') => {
                chars.next();
                break;
            }
            _ => return Err("expected ',' or ']'".to_owned()),
        }
    }
    Ok(JsonVal::StrArr(out))
}

fn consume_lit(
    chars: &mut std::iter::Peekable<std::str::Chars<'_>>,
    lit: &str,
) -> Result<(), String> {
    for expected in lit.chars() {
        if chars.next() != Some(expected) {
            return Err(format!("expected '{lit}'"));
        }
    }
    Ok(())
}

fn parse_json_str(chars: &mut std::iter::Peekable<std::str::Chars<'_>>) -> Result<String, String> {
    if chars.next() != Some('"') {
        return Err("expected '\"'".to_owned());
    }
    let mut out = String::new();
    while let Some(c) = chars.next() {
        match c {
            '"' => return Ok(out),
            '\\' => match chars.next() {
                Some('"') => out.push('"'),
                Some('\\') => out.push('\\'),
                Some('/') => out.push('/'),
                Some('b') => out.push('\x08'),
                Some('f') => out.push('\x0c'),
                Some('n') => out.push('\n'),
                Some('r') => out.push('\r'),
                Some('t') => out.push('\t'),
                Some('u') => {
                    let mut hex = String::with_capacity(4);
                    for _ in 0..4 {
                        hex.push(chars.next().ok_or_else(|| "incomplete \\u escape".to_owned())?);
                    }
                    let code = u32::from_str_radix(&hex, 16)
                        .map_err(|_| "invalid \\u hex escape".to_owned())?;
                    if let Some(ch) = char::from_u32(code) {
                        out.push(ch);
                    }
                }
                _ => return Err("invalid escape sequence".to_owned()),
            },
            other => out.push(other),
        }
    }
    Err("unterminated string".to_owned())
}
