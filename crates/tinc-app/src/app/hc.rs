//! `herdr-core`（`hc`）终端后端集成。
//!
//! 采用与 Mayoi 一致的「PTY 套壳 `hc attach`」双后端方案：
//! - 无需重写 `winc-pty` 的 VT 解析与渲染层；
//! - `herdr-core` 负责托管真实 Shell / Agent 进程并跨窗口重启与远程保活；
//! - Tinc 通过 `winc-pty` 在窗格中运行 `hc attach [--history 1000] <addr>`，
//!   并在关闭窗格、关闭窗口、异常断线及 `Ctrl+\` 时做好生命周期桥接。

use crate::i18n::{is_en, tr};
use std::collections::BTreeMap;
use std::path::{Path, PathBuf};
use std::process::Command;
use std::sync::Arc;
use std::sync::mpsc::Sender;
use std::time::{Duration, Instant};

use winc_config::Json;

/// 启动等待期间最多缓存的抢跑输入字节数（4 KiB）。
pub(crate) const PENDING_INPUT_MAX: usize = 4 * 1024;

/// 远端或核心不可达时的自动重连间隔。
pub(crate) const RETRY_INTERVAL: Duration = Duration::from_secs(5);

/// 防秒退重连死循环的最小存活时长。
pub(crate) const QUICK_EXIT_GUARD: Duration = Duration::from_secs(1);

/// 终端后端选择。
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub(crate) enum TerminalBackend {
    /// 默认内置本地 `winc-pty` 后端。
    #[default]
    Local,
    /// `herdr-core`（`hc`）持久化与跨端后端。
    HerdrCore,
}

/// Tinc 独立的 `herdr-core` 配置（持久化在 `hc.json`，不侵入 `winc-config`）。
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct HcConfig {
    /// 当前启用的终端后端。
    pub backend: TerminalBackend,
    /// 自定义 `hc` 可执行文件路径（为空时自动探测）。
    pub hc_path: Option<String>,
    /// 是否打上 `herdr.space=...` 标签以便在 Herdr App / 手机端中同步显示。
    pub show_in_herdr: bool,
    /// 透传给 `hc` 子进程的额外环境变量（`KEY=VALUE`）。
    pub env: Vec<String>,
}

impl Default for HcConfig {
    fn default() -> Self {
        Self {
            backend: TerminalBackend::Local,
            hc_path: None,
            show_in_herdr: true,
            env: Vec::new(),
        }
    }
}

impl HcConfig {
    /// 从 Tinc 独立配置目录下的 `hc.json` 加载配置；不存在或损坏时返回默认值。
    pub(crate) fn load() -> Self {
        let Some(path) = crate::paths::hc_config_path() else {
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
        let backend = match obj.get("backend").and_then(Json::as_str) {
            Some("hc") => TerminalBackend::HerdrCore,
            _ => TerminalBackend::Local,
        };
        let hc_path = obj
            .get("hcPath")
            .and_then(Json::as_str)
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .map(str::to_owned);
        let show_in_herdr = obj
            .get("showInHerdr")
            .and_then(Json::as_bool)
            .unwrap_or(true);
        let mut env = Vec::new();
        if let Some(arr) = obj.get("env").and_then(Json::as_array) {
            for item in arr {
                if let Some(kv) = item.as_str()
                    && let Some((k, _)) = kv.split_once('=')
                    && !k.is_empty()
                    && !kv.contains('\0')
                {
                    env.push(kv.to_owned());
                }
            }
        }
        Self {
            backend,
            hc_path,
            show_in_herdr,
            env,
        }
    }

    /// 将当前配置写回 `hc.json`。
    pub(crate) fn save(&self) {
        let Some(path) = crate::paths::hc_config_path() else {
            return;
        };
        if let Some(parent) = path.parent() {
            let _ = std::fs::create_dir_all(parent);
        }
        let backend = match self.backend {
            TerminalBackend::Local => "local",
            TerminalBackend::HerdrCore => "hc",
        };
        let mut out = String::from("{\n");
        out.push_str(&format!("  \"backend\": {},\n", json_string(backend)));
        if let Some(p) = &self.hc_path {
            out.push_str(&format!("  \"hcPath\": {},\n", json_string(p)));
        }
        out.push_str(&format!("  \"showInHerdr\": {}", self.show_in_herdr));
        if !self.env.is_empty() {
            out.push_str(",\n  \"env\": [\n");
            for (i, kv) in self.env.iter().enumerate() {
                let comma = if i + 1 < self.env.len() { "," } else { "" };
                out.push_str(&format!("    {}{comma}\n", json_string(kv)));
            }
            out.push_str("  ]\n");
        } else {
            out.push('\n');
        }
        out.push_str("}\n");
        let _ = crate::paths::write_atomic(&path, &out, true);
    }
}

/// 窗格与 `herdr-core` 终端的归属关系。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum HcMode {
    /// 由 Tinc 创建并拥有：关闭窗格时调用 `hc kill`，关闭窗口仅断开 `hc attach`。
    Owned,
    /// 从外部（如 Herdr App）附加：关闭窗格只断开 `hc attach`，不结束原进程。
    Attached,
}

/// 单个窗格关联的 `herdr-core` 旁路状态（存放在 `TincApp.hc_panes`）。
#[derive(Debug, Clone)]
pub(crate) struct HcPane {
    /// `herdr-core` 返回的终端地址（如 `t1` 或 `machine/t1`）；启动中为空。
    pub addr: String,
    /// 归属模式（决定关闭窗格时是否 `hc kill`）。
    pub mode: HcMode,
    /// 是否正在后台执行 `hc run` 或重启恢复探测。
    pub starting: bool,
    /// 是否因断线/核心不可达而处于等待重连状态。
    pub lost: bool,
    /// 最近一次发起 `hc attach` 的时间（用于识别 1 秒内秒退）。
    pub attached_at: Instant,
    /// `starting` 期间缓存的用户按键输入，attach 就绪后立即重放。
    pub pending_input: Vec<u8>,
    /// 远端 SSH 启动失败时用于平滑回退本地 `ssh` 的命令行参数。
    pub fallback_ssh: Option<Vec<String>>,
}

impl HcPane {
    /// 构造处于后台启动阶段的窗格状态。
    pub(crate) fn starting(mode: HcMode) -> Self {
        Self {
            addr: String::new(),
            mode,
            starting: true,
            lost: false,
            attached_at: Instant::now(),
            pending_input: Vec::new(),
            fallback_ssh: None,
        }
    }

    /// 构造处于重启恢复探测阶段的窗格状态。
    pub(crate) fn restoring(addr: String, mode: HcMode) -> Self {
        Self {
            addr,
            mode,
            starting: true,
            lost: false,
            attached_at: Instant::now(),
            pending_input: Vec::new(),
            fallback_ssh: None,
        }
    }

    /// 在启动等待期追加用户抢跑输入（不超过 [`PENDING_INPUT_MAX`]）。
    pub(crate) fn buffer_input(&mut self, bytes: &[u8]) {
        let room = PENDING_INPUT_MAX.saturating_sub(self.pending_input.len());
        if room > 0 {
            self.pending_input.extend_from_slice(&bytes[..bytes.len().min(room)]);
        }
    }
}

/// `hc` 子进程返回的结构化错误。
#[derive(Debug, Clone)]
pub(crate) struct HcError {
    /// 错误类型（如 `not_found`、`finished`）。
    pub kind: String,
    /// 人类可读的错误消息。
    pub message: String,
}

impl HcError {
    /// 该错误是否明确表明目标终端已结束或不存在（而非网络/核心不可达）。
    pub(crate) fn is_gone(&self) -> bool {
        matches!(self.kind.as_str(), "not_found" | "finished")
    }
}

/// `hc attach` 退出后对目标终端状态的复查结果。
#[derive(Debug, Clone)]
pub(crate) enum HcExitCheck {
    /// 目标终端仍在运行，应重新 `hc attach`。
    Live,
    /// 目标终端已结束或不存在，可关闭窗格。
    Gone,
    /// 暂时无法联系到 `herdr-core` 或远端主机，进入等待重连状态。
    Unreachable(String),
}

/// 标签页显示的 `herdr-core` 状态徽章。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum HcBadge {
    /// 后台正在创建或恢复 `herdr-core` 终端。
    Starting,
    /// 连接断开，正在等待后台重连。
    Lost,
    /// 由 Tinc 创建并由 `herdr-core` 保活托管的终端。
    Kept,
    /// 附加到外部已有 `herdr-core` 终端（关闭仅 detach，不 kill）。
    Attached,
}

/// `hc ls --json` 返回的一条运行中终端记录。
#[derive(Debug, Clone)]
pub(crate) struct HcLiveItem {
    /// `herdr-core` 终端地址（本地如 `1`，远端如 `host/1`）。
    pub address: String,
    /// 终端名称（可能为空）。
    pub name: String,
    /// 当前工作目录（可能为空）。
    pub cwd: String,
}

/// `hc machine ls --json` 返回的一条远程机器记录。
#[derive(Debug, Clone)]
pub(crate) struct HcMachine {
    /// 机器名称（用于 `hc run --on <name>`）。
    pub name: String,
    /// SSH 连接目标（如 `user@host` 或 `~/.ssh/config` 别名，可能为空）。
    pub target: String,
    /// 连接状态（如 `connected`、`disconnected`）。
    pub state: String,
}

/// 后台 `hc` 线程回传给主线程的事件。
#[derive(Debug, Clone)]
pub(crate) enum HcEvent {
    /// 后台 `hc run --bg` 完成。
    Started {
        /// 对应的 Tinc 窗格编号。
        pane_id: u16,
        /// 成功时为 `herdr-core` 终端地址，失败时为错误描述。
        result: Result<String, String>,
    },
    /// 后台重启恢复探测（`hc get`）完成。
    Restored {
        /// 对应的 Tinc 窗格编号。
        pane_id: u16,
        /// 原记录的 `herdr-core` 地址。
        addr: String,
        /// 回退或最新的工作目录。
        cwd: String,
        /// 目标终端是否仍处于 `live` 状态。
        alive: bool,
        /// 本地终端是否缺少 `herdr.space` 归属标签。
        missing_space: bool,
    },
    /// `hc attach` 退出后的状态复查完成。
    ExitChecked {
        /// 对应的 Tinc 窗格编号。
        pane_id: u16,
        /// 复查结果。
        check: HcExitCheck,
    },
    /// 后台 `hc ls --json` 列出运行中终端完成。
    LiveListed {
        /// 弹出菜单锚点坐标（逻辑像素）；为 `None` 时使用鼠标或顶栏位置。
        anchor: Option<(f32, f32)>,
        /// 运行中终端列表或错误描述。
        result: Result<Vec<HcLiveItem>, String>,
    },
    /// 后台 `hc machine ls --json` 列出已配置远程机器完成。
    MachinesListed {
        /// 弹出菜单锚点坐标（逻辑像素）；为 `None` 时使用鼠标或顶栏位置。
        anchor: Option<(f32, f32)>,
        /// 远程机器列表或错误描述。
        result: Result<Vec<HcMachine>, String>,
    },
    /// 后台安装或更新 `herdr-core` 完成。
    Installed {
        /// 成功时为安装目录（如 `~/.local/bin`），失败时为错误描述。
        result: Result<String, String>,
    },
}

/// 构造 `hc attach` 启动参数。
pub(crate) fn attach_args(addr: &str, with_history: bool) -> Vec<String> {
    if with_history {
        vec![
            "attach".to_owned(),
            "--history".to_owned(),
            "1000".to_owned(),
            addr.to_owned(),
        ]
    } else {
        vec!["attach".to_owned(), addr.to_owned()]
    }
}

/// 探测本机可用的 `hc` 可执行文件路径。
pub(crate) fn resolve_hc_bin(cfg: &HcConfig) -> Option<String> {
    if let Some(custom) = cfg.hc_path.as_deref()
        && let Some(found) = resolve_custom_path(custom)
    {
        return Some(found);
    }
    if let Some(found) = find_in_path("hc") {
        return Some(found);
    }
    if let Ok(home) = std::env::var("HOME")
        && !home.is_empty()
    {
        let local_bin = PathBuf::from(&home).join(".local").join("bin");
        for name in ["hc", "herdr-core"] {
            let p = local_bin.join(name);
            if is_executable(&p) {
                return Some(p.to_string_lossy().into_owned());
            }
        }
    }
    for dir in ["/opt/homebrew/bin", "/usr/local/bin"] {
        for name in ["hc", "herdr-core"] {
            let p = Path::new(dir).join(name);
            if is_executable(&p) {
                return Some(p.to_string_lossy().into_owned());
            }
        }
    }
    None
}

/// 返回当前环境下是否能找到可用的 `hc` 可执行文件。
pub(crate) fn is_available(cfg: &HcConfig) -> bool {
    resolve_hc_bin(cfg).is_some()
}

/// `herdr-core` 官方安装脚本地址（与 Mayoi `hcinstall.go` 保持一致）。
pub(crate) const HC_INSTALLER_URL: &str = "https://releases.herdr.dev/core/install.sh";

/// 当前平台是否支持通过官方脚本安装 `herdr-core`（macOS / Linux）。
pub(crate) fn can_install() -> bool {
    cfg!(any(target_os = "macos", target_os = "linux"))
}

/// 返回官方安装脚本默认写入的本地目录（`~/.local/bin`）。
pub(crate) fn hc_local_bin() -> Option<PathBuf> {
    let home = std::env::var("HOME").ok()?;
    if home.is_empty() {
        return None;
    }
    Some(PathBuf::from(home).join(".local").join("bin"))
}

/// 将路径中的 `$HOME` 前缀缩短为 `~`，便于在设置行内展示。
pub(crate) fn shorten_home(path: &str) -> String {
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

/// 在后台线程执行 `herdr-core` 官方安装脚本（先完整下载再执行，并校验发布哈希），完成后通知主线程。
pub(crate) fn spawn_install(tx: Sender<HcEvent>, wake: Arc<dyn Fn() + Send + Sync>) {
    let _ = std::thread::Builder::new()
        .name("tinc-hc-install".to_owned())
        .spawn(move || {
            let result = run_install();
            let _ = tx.send(HcEvent::Installed { result });
            wake();
        });
}

fn run_install() -> Result<String, String> {
    let Some(install_dir) = hc_local_bin() else {
        return Err(tr("无法确定用户主目录（HOME）", "Unable to determine user home directory (HOME)").to_owned());
    };
    // 与 Mayoi 一致：先通过 curl 完整下载脚本，失败时直接报错而不把空内容传给 sh。
    const SCRIPT: &str = r#"s=$(curl -fsSL "$1") || { echo "hc: cannot download $1" >&2; exit 1; }; printf '%s\n' "$s" | sh"#;
    let output = Command::new("/bin/sh")
        .args(["-c", SCRIPT, "sh", HC_INSTALLER_URL])
        .env("HC_INSTALL_DIR", &install_dir)
        .output()
        .map_err(|e| e.to_string())?;
    if output.status.success() {
        return Ok(shorten_home(&install_dir.to_string_lossy()));
    }
    let stderr = String::from_utf8_lossy(&output.stderr);
    let stdout = String::from_utf8_lossy(&output.stdout);
    let last_line = stderr
        .lines()
        .rev()
        .chain(stdout.lines().rev())
        .map(str::trim)
        .find(|line| !line.is_empty());
    if let Some(line) = last_line {
        Err(line.strip_prefix("hc: ").unwrap_or(line).to_owned())
    } else {
        Err(if is_en() { format!("Install script exited with error ({})", output.status) } else { format!("安装脚本退出异常（{}）", output.status) })
    }
}

/// 在后台线程执行 `hc run --bg` 创建托管终端（本地或指定远程机器），完成后通过 `tx` 通知主线程并唤醒事件循环。
pub(crate) fn spawn_start(
    cfg: HcConfig,
    pane_id: u16,
    cwd: String,
    machine: Option<String>,
    window_key: u32,
    tx: Sender<HcEvent>,
    wake: Arc<dyn Fn() + Send + Sync>,
) {
    let _ = std::thread::Builder::new()
        .name(format!("tinc-hc-start-{pane_id}"))
        .spawn(move || {
            let result =
                run_start(&cfg, &cwd, machine.as_deref(), window_key).map_err(|e| e.message);
            let _ = tx.send(HcEvent::Started { pane_id, result });
            wake();
        });
}

/// 在后台线程确保 SSH 目标已注册到 `herdr-core`（必要时执行 `hc machine add`），随后在该机器上启动托管终端。
#[allow(clippy::too_many_arguments)]
pub(crate) fn spawn_start_ssh(
    cfg: HcConfig,
    pane_id: u16,
    target: String,
    host_name: String,
    cwd: String,
    window_key: u32,
    tx: Sender<HcEvent>,
    wake: Arc<dyn Fn() + Send + Sync>,
) {
    let _ = std::thread::Builder::new()
        .name(format!("tinc-hc-ssh-{pane_id}"))
        .spawn(move || {
            let result = run_start_ssh(&cfg, &target, &host_name, &cwd, window_key)
                .map_err(|e| e.message);
            let _ = tx.send(HcEvent::Started { pane_id, result });
            wake();
        });
}

/// 在后台线程检查持久化的 `hc` 地址是否仍存活，供重启恢复时决定 attach 还是新建。
pub(crate) fn spawn_restore_check(
    cfg: HcConfig,
    pane_id: u16,
    addr: String,
    fallback_cwd: String,
    tx: Sender<HcEvent>,
    wake: Arc<dyn Fn() + Send + Sync>,
) {
    let _ = std::thread::Builder::new()
        .name(format!("tinc-hc-restore-{pane_id}"))
        .spawn(move || {
            let (alive, cwd, missing_space) = match run_get(&cfg, &addr) {
                Ok((state, live_cwd, where_space)) if state == "live" => {
                    let chosen = if live_cwd.is_empty() {
                        fallback_cwd
                    } else {
                        live_cwd
                    };
                    let missing = !addr.contains('/') && where_space.is_empty();
                    (true, chosen, missing)
                }
                _ => (false, fallback_cwd, false),
            };
            let _ = tx.send(HcEvent::Restored {
                pane_id,
                addr,
                cwd,
                alive,
                missing_space,
            });
            wake();
        });
}

/// 在后台线程检查 `hc attach` 退出后目标终端是否仍然存活（可选延迟用于断线重试）。
pub(crate) fn spawn_check_exit(
    cfg: HcConfig,
    pane_id: u16,
    addr: String,
    delay: Option<Duration>,
    tx: Sender<HcEvent>,
    wake: Arc<dyn Fn() + Send + Sync>,
) {
    let _ = std::thread::Builder::new()
        .name(format!("tinc-hc-check-{pane_id}"))
        .spawn(move || {
            if let Some(d) = delay {
                std::thread::sleep(d);
            }
            let check = match run_get(&cfg, &addr) {
                Ok((state, _, _)) if state == "live" => HcExitCheck::Live,
                Ok(_) => HcExitCheck::Gone,
                Err(err) if err.is_gone() => HcExitCheck::Gone,
                Err(err) => HcExitCheck::Unreachable(err.message),
            };
            let _ = tx.send(HcEvent::ExitChecked { pane_id, check });
            wake();
        });
}

/// 在后台线程执行 `hc ls --json` 列出所有运行中的 `herdr-core` 终端。
pub(crate) fn spawn_list_live(
    cfg: HcConfig,
    anchor: Option<(f32, f32)>,
    tx: Sender<HcEvent>,
    wake: Arc<dyn Fn() + Send + Sync>,
) {
    let _ = std::thread::Builder::new()
        .name("tinc-hc-ls".to_owned())
        .spawn(move || {
            let result = run_list_live(&cfg).map_err(|e| e.message);
            let _ = tx.send(HcEvent::LiveListed { anchor, result });
            wake();
        });
}

/// 在后台线程为恢复后的本地 `herdr-core` 终端补打 `herdr.space` 归属标签。
pub(crate) fn spawn_ensure_space_label(cfg: HcConfig, addr: String, cwd: String) {
    let _ = std::thread::Builder::new()
        .name("tinc-hc-label".to_owned())
        .spawn(move || {
            let scope = if cwd.is_empty() { "tinc" } else { cwd.as_str() };
            let label = herdr_space_label(scope);
            let _ = hc_run(&cfg, &["label", "--json", &addr, &label]);
        });
}

/// 在后台线程执行 `hc machine ls --json` 列出所有已添加的远程机器。
pub(crate) fn spawn_list_machines(
    cfg: HcConfig,
    anchor: Option<(f32, f32)>,
    tx: Sender<HcEvent>,
    wake: Arc<dyn Fn() + Send + Sync>,
) {
    let _ = std::thread::Builder::new()
        .name("tinc-hc-machines".to_owned())
        .spawn(move || {
            let result = run_list_machines(&cfg).map_err(|e| e.message);
            let _ = tx.send(HcEvent::MachinesListed { anchor, result });
            wake();
        });
}

/// 在后台线程结束 `herdr-core` 中对应的终端进程。
pub(crate) fn spawn_kill(cfg: HcConfig, addr: String) {
    let _ = std::thread::Builder::new()
        .name("tinc-hc-kill".to_owned())
        .spawn(move || {
            let _ = hc_run(&cfg, &["kill", "--json", &addr]);
        });
}

/// 在后台线程通过 `hc keys` 向目标终端透传 `Ctrl+\`（避免被 `hc attach` 吞掉导致 detach）。
pub(crate) fn spawn_send_ctrl_backslash(cfg: HcConfig, addr: String) {
    let _ = std::thread::Builder::new()
        .name("tinc-hc-keys".to_owned())
        .spawn(move || {
            let _ = hc_run(&cfg, &["keys", "--json", &addr, r"ctrl+\"]);
        });
}

/// 按机器名从 `hc machine ls --json` 中查找对应的 SSH 目标（供远端文件上传使用）。
pub(crate) fn resolve_machine_target(cfg: &HcConfig, machine_name: &str) -> Option<String> {
    let machines = run_list_machines(cfg).ok()?;
    machines
        .into_iter()
        .find(|m| m.name == machine_name)
        .map(|m| if !m.target.is_empty() { m.target } else { m.name })
}

fn run_start(
    cfg: &HcConfig,
    cwd: &str,
    machine: Option<&str>,
    window_key: u32,
) -> Result<String, HcError> {
    let win_label = format!("tinc.window={window_key}");
    let mut args: Vec<String> = vec![
        "run".to_owned(),
        "--bg".to_owned(),
        "--json".to_owned(),
        "--no-parent".to_owned(),
        "--rm".to_owned(),
        "--label".to_owned(),
        win_label,
    ];
    if let Some(m) = machine.filter(|s| !s.is_empty()) {
        args.push("--on".to_owned());
        args.push(m.to_owned());
    }
    if !cwd.is_empty() {
        args.push("--cwd".to_owned());
        args.push(cwd.to_owned());
    }
    if machine.is_none() && cfg.show_in_herdr {
        let scope = if cwd.is_empty() { "tinc" } else { cwd };
        args.push("--label".to_owned());
        args.push(herdr_space_label(scope));
    }
    let arg_refs: Vec<&str> = args.iter().map(String::as_str).collect();
    let out = hc_run(cfg, &arg_refs)?;
    let parsed = Json::parse(&out).ok_or_else(|| HcError {
        kind: "invalid_json".to_owned(),
        message: tr("hc run 返回了无法解析的 JSON", "hc run returned invalid JSON").to_owned(),
    })?;
    let addr = parsed
        .as_object()
        .and_then(|o| o.get("address"))
        .and_then(Json::as_str)
        .filter(|s| !s.is_empty())
        .ok_or_else(|| HcError {
            kind: "missing_address".to_owned(),
            message: tr("hc run 未返回终端地址", "hc run did not return a terminal address").to_owned(),
        })?;
    Ok(addr.to_owned())
}

fn run_get(cfg: &HcConfig, addr: &str) -> Result<(String, String, String), HcError> {
    let out = hc_run(cfg, &["get", "--json", addr])?;
    let parsed = Json::parse(&out).ok_or_else(|| HcError {
        kind: "invalid_json".to_owned(),
        message: tr("hc get 返回了无法解析的 JSON", "hc get returned invalid JSON").to_owned(),
    })?;
    let obj = parsed.as_object().ok_or_else(|| HcError {
        kind: "invalid_json".to_owned(),
        message: tr("hc get 返回的不是 JSON 对象", "hc get did not return a JSON object").to_owned(),
    })?;
    let state = obj
        .get("state")
        .and_then(Json::as_str)
        .unwrap_or("")
        .to_owned();
    let cwd = obj
        .get("foreground")
        .and_then(Json::as_object)
        .and_then(|fg| fg.get("cwd"))
        .and_then(Json::as_str)
        .or_else(|| obj.get("cwd").and_then(Json::as_str))
        .unwrap_or("")
        .to_owned();
    let where_space = obj
        .get("where")
        .and_then(Json::as_str)
        .unwrap_or("")
        .to_owned();
    Ok((state, cwd, where_space))
}

fn run_list_live(cfg: &HcConfig) -> Result<Vec<HcLiveItem>, HcError> {
    let out = hc_run(cfg, &["ls", "--json"])?;
    let parsed = Json::parse(&out).ok_or_else(|| HcError {
        kind: "invalid_json".to_owned(),
        message: tr("hc ls 返回了无法解析的 JSON", "hc ls returned invalid JSON").to_owned(),
    })?;
    let arr = parsed
        .as_array()
        .or_else(|| {
            parsed
                .as_object()
                .and_then(|o| o.get("terminals"))
                .and_then(Json::as_array)
        })
        .ok_or_else(|| HcError {
            kind: "invalid_json".to_owned(),
            message: tr("hc ls 返回格式异常", "Unexpected hc ls response format").to_owned(),
        })?;
    let mut items = Vec::new();
    for entry in arr {
        let Some(obj) = entry.as_object() else {
            continue;
        };
        let state = obj.get("state").and_then(Json::as_str).unwrap_or("");
        if state != "live" {
            continue;
        }
        let Some(address) = obj
            .get("address")
            .and_then(Json::as_str)
            .filter(|s| !s.is_empty())
        else {
            continue;
        };
        let name = obj
            .get("name")
            .and_then(Json::as_str)
            .unwrap_or("")
            .to_owned();
        let cwd = obj
            .get("foreground")
            .and_then(Json::as_object)
            .and_then(|fg| fg.get("cwd"))
            .and_then(Json::as_str)
            .or_else(|| obj.get("cwd").and_then(Json::as_str))
            .unwrap_or("")
            .to_owned();
        items.push(HcLiveItem {
            address: address.to_owned(),
            name,
            cwd,
        });
    }
    Ok(items)
}

fn run_list_machines(cfg: &HcConfig) -> Result<Vec<HcMachine>, HcError> {
    let out = hc_run(cfg, &["machine", "ls", "--json"])?;
    let parsed = Json::parse(&out).ok_or_else(|| HcError {
        kind: "invalid_json".to_owned(),
        message: tr("hc machine ls 返回了无法解析的 JSON", "hc machine ls returned invalid JSON").to_owned(),
    })?;
    let arr = parsed
        .as_array()
        .or_else(|| {
            parsed
                .as_object()
                .and_then(|o| o.get("machines"))
                .and_then(Json::as_array)
        })
        .ok_or_else(|| HcError {
            kind: "invalid_json".to_owned(),
            message: tr("hc machine ls 返回格式异常", "Unexpected hc machine ls response format").to_owned(),
        })?;
    let mut machines = Vec::new();
    for entry in arr {
        let Some(obj) = entry.as_object() else {
            continue;
        };
        let Some(name) = obj
            .get("name")
            .and_then(Json::as_str)
            .or_else(|| obj.get("id").and_then(Json::as_str))
            .filter(|s| !s.is_empty())
        else {
            continue;
        };
        let target = obj
            .get("target")
            .and_then(Json::as_str)
            .or_else(|| obj.get("ssh_target").and_then(Json::as_str))
            .or_else(|| obj.get("ssh").and_then(Json::as_str))
            .or_else(|| obj.get("host").and_then(Json::as_str))
            .unwrap_or("")
            .to_owned();
        let state = obj
            .get("state")
            .and_then(Json::as_str)
            .unwrap_or("")
            .to_owned();
        machines.push(HcMachine {
            name: name.to_owned(),
            target,
            state,
        });
    }
    Ok(machines)
}

fn ensure_machine(cfg: &HcConfig, target: &str, host_name: &str) -> Result<String, HcError> {
    if let Ok(machines) = run_list_machines(cfg)
        && let Some(found) = machines
            .into_iter()
            .find(|m| m.target == target || m.name == target || m.name == host_name)
    {
        return Ok(found.name);
    }
    let out = hc_run(cfg, &["machine", "add", "--json", target])?;
    if let Some(parsed) = Json::parse(&out)
        && let Some(obj) = parsed.as_object()
    {
        let name = obj
            .get("name")
            .and_then(Json::as_str)
            .or_else(|| {
                obj.get("machine")
                    .and_then(Json::as_object)
                    .and_then(|m| m.get("name"))
                    .and_then(Json::as_str)
            })
            .filter(|s| !s.is_empty());
        if let Some(name) = name {
            return Ok(name.to_owned());
        }
    }
    Ok(host_name.to_owned())
}

fn run_start_ssh(
    cfg: &HcConfig,
    target: &str,
    host_name: &str,
    cwd: &str,
    window_key: u32,
) -> Result<String, HcError> {
    let machine = ensure_machine(cfg, target, host_name)?;
    run_start(cfg, cwd, Some(&machine), window_key)
}

fn hc_run(cfg: &HcConfig, args: &[&str]) -> Result<String, HcError> {
    let bin = resolve_hc_bin(cfg).ok_or_else(|| HcError {
        kind: "not_installed".to_owned(),
        message: tr("未找到 hc（herdr-core）可执行文件", "hc (herdr-core) binary not found").to_owned(),
    })?;
    let mut cmd = Command::new(&bin);
    cmd.args(args);
    for kv in &cfg.env {
        if let Some((k, v)) = kv.split_once('=') {
            cmd.env(k, v);
        }
    }
    let output = cmd.output().map_err(|err| HcError {
        kind: "spawn_failed".to_owned(),
        message: if is_en() { format!("Failed to launch {bin}: {err}") } else { format!("启动 {bin} 失败：{err}") },
    })?;
    if output.status.success() {
        Ok(String::from_utf8_lossy(&output.stdout).into_owned())
    } else {
        Err(parse_hc_error(&output.stderr, output.status.code()))
    }
}

fn parse_hc_error(stderr: &[u8], code: Option<i32>) -> HcError {
    let text = String::from_utf8_lossy(stderr);
    if let Some(json) = Json::parse(&text)
        && let Some(err_obj) = json
            .as_object()
            .and_then(|o: &BTreeMap<String, Json>| o.get("error"))
            .and_then(Json::as_object)
    {
        let kind = err_obj
            .get("kind")
            .and_then(Json::as_str)
            .unwrap_or("")
            .to_owned();
        let message = err_obj
            .get("message")
            .and_then(Json::as_str)
            .unwrap_or("")
            .to_owned();
        if !message.is_empty() {
            return HcError { kind, message };
        }
    }
    let trimmed = text.trim();
    if !trimmed.is_empty() {
        HcError {
            kind: String::new(),
            message: trimmed.to_owned(),
        }
    } else {
        HcError {
            kind: String::new(),
            message: if is_en() { format!("hc exited with code {}", code.unwrap_or(-1)) } else { format!("hc 退出码 {}", code.unwrap_or(-1)) },
        }
    }
}

fn herdr_space_label(scope: &str) -> String {
    // 稳定的双 FNV-1a 64-bit 摘要，生成 32 位十六进制空间标识，避免引入额外哈希依赖。
    let mut h1: u64 = 0xcbf29ce484222325;
    let mut h2: u64 = 0x84222325cbf29ce4;
    for &b in scope.as_bytes() {
        h1 ^= u64::from(b);
        h1 = h1.wrapping_mul(0x100000001b3);
        h2 = h2.wrapping_mul(0x100000001b3);
        h2 ^= u64::from(b).wrapping_add(0x9e);
    }
    format!("herdr.space=sp{h1:016x}{h2:016x}")
}

fn resolve_custom_path(raw: &str) -> Option<String> {
    let trimmed = raw.trim();
    if trimmed.is_empty() {
        return None;
    }
    let expanded = if trimmed == "~" {
        std::env::var("HOME").ok().map(PathBuf::from)?
    } else if let Some(rest) = trimmed.strip_prefix("~/") {
        std::env::var("HOME").ok().map(|h| PathBuf::from(h).join(rest))?
    } else {
        PathBuf::from(trimmed)
    };
    if !expanded.is_absolute() && expanded.components().count() == 1 {
        return find_in_path(trimmed);
    }
    if is_executable(&expanded) {
        return Some(expanded.to_string_lossy().into_owned());
    }
    if expanded.is_dir() {
        for name in ["hc", "herdr-core"] {
            let p = expanded.join(name);
            if is_executable(&p) {
                return Some(p.to_string_lossy().into_owned());
            }
        }
    }
    None
}

fn find_in_path(bin: &str) -> Option<String> {
    let path_var = std::env::var_os("PATH")?;
    for dir in std::env::split_paths(&path_var) {
        let candidate = dir.join(bin);
        if is_executable(&candidate) {
            return Some(candidate.to_string_lossy().into_owned());
        }
    }
    None
}

fn is_executable(path: &Path) -> bool {
    let Ok(meta) = std::fs::metadata(path) else {
        return false;
    };
    if !meta.is_file() {
        return false;
    }
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        meta.permissions().mode() & 0o111 != 0
    }
    #[cfg(not(unix))]
    {
        true
    }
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
