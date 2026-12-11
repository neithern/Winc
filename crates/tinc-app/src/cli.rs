//! 面向 AI Agent 与自动化脚本的 `tinc` CLI 子命令。
//!
//! 当命令行首参命中子命令（`ls`、`new`、`split`、`send`、`wait`、`capture`、`focus`、`close`、
//! `tag`、`status`、`hooks`、`skill`、`--help`、`--version`）时直接以无界面 CLI 模式执行并退出；否则由 `tinc_app::run()` 启动桌面窗口。

use std::path::PathBuf;
use std::process::ExitCode;
use std::time::Duration;

use crate::ipc::{
    DEFAULT_WAIT_TIMEOUT_MS, MAX_WAIT_TIMEOUT_MS, SplitDirection, WaitCondition, WaitMode,
    json_string, send_request, send_request_with_timeout,
};

/// 若命令行参数属于 CLI 控制子命令，则执行并返回退出码；否则返回 `None` 交由 GUI 启动。
pub fn try_run(args: &[String]) -> Option<ExitCode> {
    let first = args.first()?.as_str();
    match first {
        "ls" | "list" => Some(cmd_ls(&args[1..])),
        "new" => Some(cmd_new(&args[1..])),
        "split" => Some(cmd_split(&args[1..])),
        "send" => Some(cmd_send(&args[1..])),
        "wait" => Some(cmd_wait(&args[1..])),
        "capture" => Some(cmd_capture(&args[1..])),
        "focus" => Some(cmd_focus(&args[1..])),
        "close" => Some(cmd_close(&args[1..])),
        "tag" => Some(cmd_tag(&args[1..])),
        "mcp" => Some(cmd_mcp(&args[1..])),
        "preview" => Some(cmd_preview(&args[1..])),
        "status" => Some(cmd_status(&args[1..])),
        "hooks" => Some(cmd_hooks(&args[1..])),
        "skill" => Some(cmd_skill(&args[1..])),
        "--version" | "-v" | "-V" | "version" => {
            println!("tinc {}", winc_version::VERSION);
            Some(ExitCode::SUCCESS)
        }
        "--help" | "-h" | "help" => {
            print_help();
            Some(ExitCode::SUCCESS)
        }
        _ => None,
    }
}

const HELP_TEXT_ZH: &str = "\
Tinc 独立终端 CLI（面向 AI Coding Agent 与自动化脚本）

用法:
  tinc                                启动 Tinc 图形界面
  tinc --version | -v                 显示 Tinc 版本号
  tinc --help | -h                    显示此帮助信息
  tinc ls [--json]                    列出所有窗口、标签与窗格（含 tag、OSC 7501 状态与 Agent 识别）
  tinc new [--cwd <dir>] [--cmd <c>] [--tag <name>]
                                      新建终端标签（可选绑定语义标签）
  tinc split [--pane <id> | --target-tag <t>] [--direction h|v] [--cwd <dir>] [--cmd <c>] [--tag <name>]
                                      拆分指定或当前窗格（默认左右拆分 h，可选上下拆分 v 与绑定标签）
  tinc send [--pane <id> | --tag <t>] [--enter] [--wait [done|blocked|error|idle|any]] [--timeout <ms>] <text>
                                      向指定或当前窗格发送输入（可选原子化等待完成，阻塞时拒绝发送）
  tinc wait [--pane <id> | --panes <id,id> | --tag <t> | --tags <t,t>] [--mode any|all] [--until done|blocked|error|idle|any] [--timeout <ms>]
                                      事件驱动等待单个或多个窗格达到指定状态或命令结束
  tinc capture [--pane <id> | --tag <t>] [--lines <n>] [--last-command] [--json]
                                      抓取窗格最近文本，或按 OSC 133 结构化抓取上一条命令输出
  tinc focus [--pane <id> | --tag <t>]
                                      切换到并聚焦指定窗格
  tinc close [--pane <id> | --tag <t>]
                                      关闭指定或当前窗格（程序化关闭，无需弹窗确认）
  tinc tag [--pane <id>] (<name> | --clear)
                                      为指定或当前窗格设置/清除语义标签
  tinc mcp [--print-config]           启动内置 stdio MCP Server，或打印客户端配置片段
  tinc preview <file...>              使用系统默认看图软件打开本地图片（支持 - 从 stdin 读取）
  tinc status [--pane <id>] [--json]  查看窗格的 OSC 7501 程序状态
  tinc hooks [--install-claude | --install-codex | --install-agy | --install-all | --print-claude | --print-codex | --print-agy]
                                      生成或安装多 Agent Hooks/Notify → OSC 7501 桥接脚本
  tinc skill [--install-<agent> | --install-all]
                                      输出或安装 Agent Skill 文档（支持 claude/codex/agy/opencode/copilot/cursor/qwen/kimi/aider/goose/amp/crush/droid/cline/kiro/openhands/dsh/pi/pig）

环境变量（在 Tinc 终端内自动注入）:
  TERM_PROGRAM=tinc   TINC_SOCKET   TINC_WINDOW   TINC_PANE";

const HELP_TEXT_EN: &str = "\
Tinc standalone terminal CLI (for AI Coding Agents & automation scripts)

Usage:
  tinc                                Launch Tinc GUI
  tinc --version | -v                 Show Tinc version
  tinc --help | -h                    Show this help message
  tinc ls [--json]                    List all windows, tabs, and panes (with tag, OSC 7501 status, and detected agent)
  tinc new [--cwd <dir>] [--cmd <c>] [--tag <name>]
                                      Open a new terminal tab (with optional semantic tag)
  tinc split [--pane <id> | --target-tag <t>] [--direction h|v] [--cwd <dir>] [--cmd <c>] [--tag <name>]
                                      Split the target or active pane (default h side-by-side, optional v top-bottom & tag)
  tinc send [--pane <id> | --tag <t>] [--enter] [--wait [done|blocked|error|idle|any]] [--timeout <ms>] <text>
                                      Send input to a pane (optional atomic wait; refuses if pane is blocked)
  tinc wait [--pane <id> | --panes <id,id> | --tag <t> | --tags <t,t>] [--mode any|all] [--until done|blocked|error|idle|any] [--timeout <ms>]
                                      Event-driven wait for one or more panes to reach a status or finish a command
  tinc capture [--pane <id> | --tag <t>] [--lines <n>] [--last-command] [--json]
                                      Capture recent pane output, or structured OSC 133 last command output
  tinc focus [--pane <id> | --tag <t>]
                                      Switch to and focus the specified pane
  tinc close [--pane <id> | --tag <t>]
                                      Close the target or active pane programmatically without confirmation
  tinc tag [--pane <id>] (<name> | --clear)
                                      Set or clear the semantic tag on a pane
  tinc mcp [--print-config]           Start built-in stdio MCP Server, or print client config snippet
  tinc preview <file...>              Open local images with system default viewer (supports - from stdin)
  tinc status [--pane <id>] [--json]  Inspect OSC 7501 program status of panes
  tinc hooks [--install-claude | --install-codex | --install-agy | --install-all | --print-claude | --print-codex | --print-agy]
                                      Generate or install Agent Hooks/Notify -> OSC 7501 bridge scripts
  tinc skill [--install-<agent> | --install-all]
                                      Print or install Agent Skill docs (claude/codex/agy/opencode/copilot/cursor/qwen/kimi/aider/goose/amp/crush/droid/cline/kiro/openhands/dsh/pi/pig)

Environment variables (auto-injected inside Tinc terminals):
  TERM_PROGRAM=tinc   TINC_SOCKET   TINC_WINDOW   TINC_PANE";

pub(crate) fn help_text() -> &'static str {
    crate::i18n::tr(HELP_TEXT_ZH, HELP_TEXT_EN)
}

fn print_help() {
    println!("{}", help_text());
}

/// 生成新版本首次启动时写入终端的欢迎帮助字节流（使用 `\r\n` 换行）。
pub(crate) fn welcome_help_replay() -> Vec<u8> {
    let mut out = format!("\x1b[1mTinc v{}\x1b[0m\r\n\r\n", winc_version::VERSION);
    for line in help_text().lines() {
        out.push_str(line);
        out.push_str("\r\n");
    }
    out.push_str("\r\n");
    out.into_bytes()
}

fn default_pane() -> Option<u16> {
    std::env::var("TINC_PANE").ok()?.parse::<u16>().ok()
}

fn cmd_ls(args: &[String]) -> ExitCode {
    let _json = args.iter().any(|a| a == "--json");
    match send_request(r#"{"op":"ls"}"#) {
        Ok(resp) => {
            println!("{resp}");
            exit_from_json(&resp)
        }
        Err(err) => {
            eprintln!("tinc ls: {err}");
            ExitCode::FAILURE
        }
    }
}

fn cmd_status(args: &[String]) -> ExitCode {
    let mut pane = default_pane();
    let mut i = 0;
    while i < args.len() {
        if args[i] == "--pane"
            && let Some(val) = args.get(i + 1)
        {
            pane = val.parse::<u16>().ok();
            i += 2;
            continue;
        }
        i += 1;
    }
    match send_request(r#"{"op":"ls"}"#) {
        Ok(resp) => {
            if let Some(p) = pane {
                println!("{{\"filter_pane\":{p},\"result\":{resp}}}");
            } else {
                println!("{resp}");
            }
            exit_from_json(&resp)
        }
        Err(err) => {
            eprintln!("tinc status: {err}");
            ExitCode::FAILURE
        }
    }
}

fn cmd_new(args: &[String]) -> ExitCode {
    let mut cwd: Option<String> = None;
    let mut cmd: Option<String> = None;
    let mut tag: Option<String> = None;
    let mut i = 0;
    while i < args.len() {
        match args[i].as_str() {
            "--cwd" => {
                cwd = args.get(i + 1).cloned();
                i += 2;
            }
            "--cmd" => {
                cmd = args.get(i + 1).cloned();
                i += 2;
            }
            "--tag" => {
                tag = args.get(i + 1).cloned();
                i += 2;
            }
            _ => i += 1,
        }
    }
    let mut payload = String::from(r#"{"op":"new""#);
    if let Some(cwd) = cwd {
        payload.push_str(&format!(",\"cwd\":{}", json_string(&cwd)));
    }
    if let Some(cmd) = cmd {
        payload.push_str(&format!(",\"cmd\":{}", json_string(&cmd)));
    }
    if let Some(tag) = tag {
        payload.push_str(&format!(",\"tag\":{}", json_string(&tag)));
    }
    payload.push('}');
    match send_request(&payload) {
        Ok(resp) => {
            println!("{resp}");
            exit_from_json(&resp)
        }
        Err(err) => {
            eprintln!("tinc new: {err}");
            ExitCode::FAILURE
        }
    }
}

fn cmd_split(args: &[String]) -> ExitCode {
    let mut pane: Option<u16> = None;
    let mut target_tag: Option<String> = None;
    let mut direction: Option<SplitDirection> = None;
    let mut cwd: Option<String> = None;
    let mut cmd: Option<String> = None;
    let mut tag: Option<String> = None;
    let mut i = 0;
    while i < args.len() {
        match args[i].as_str() {
            "--pane" => {
                pane = args.get(i + 1).and_then(|v| v.parse::<u16>().ok());
                i += 2;
            }
            "--target-tag" => {
                target_tag = args.get(i + 1).cloned();
                i += 2;
            }
            "--direction" | "-d" => {
                let Some(val) = args.get(i + 1) else {
                    eprintln!(
                        "{}",
                        crate::i18n::tr(
                            "tinc split: --direction 需要指定方向（h|v）",
                            "tinc split: --direction requires a value (h|v)",
                        )
                    );
                    return ExitCode::FAILURE;
                };
                let Some(dir) = SplitDirection::parse(val) else {
                    if crate::i18n::is_en() {
                        eprintln!("tinc split: unsupported split direction `{val}` (expected: h|v)");
                    } else {
                        eprintln!("tinc split: 不支持的拆分方向 `{val}`（可选：h|v）");
                    }
                    return ExitCode::FAILURE;
                };
                direction = Some(dir);
                i += 2;
            }
            "--cwd" => {
                cwd = args.get(i + 1).cloned();
                i += 2;
            }
            "--cmd" => {
                cmd = args.get(i + 1).cloned();
                i += 2;
            }
            "--tag" => {
                tag = args.get(i + 1).cloned();
                i += 2;
            }
            _ => i += 1,
        }
    }
    if pane.is_none() && target_tag.is_none() {
        pane = default_pane();
    }
    let mut payload = String::from(r#"{"op":"split""#);
    if let Some(pane) = pane {
        payload.push_str(&format!(",\"pane\":{pane}"));
    }
    if let Some(target_tag) = target_tag {
        payload.push_str(&format!(",\"target_tag\":{}", json_string(&target_tag)));
    }
    if let Some(dir) = direction {
        let d = match dir {
            SplitDirection::Horizontal => "h",
            SplitDirection::Vertical => "v",
        };
        payload.push_str(&format!(",\"direction\":\"{d}\""));
    }
    if let Some(cwd) = cwd {
        payload.push_str(&format!(",\"cwd\":{}", json_string(&cwd)));
    }
    if let Some(cmd) = cmd {
        payload.push_str(&format!(",\"cmd\":{}", json_string(&cmd)));
    }
    if let Some(tag) = tag {
        payload.push_str(&format!(",\"tag\":{}", json_string(&tag)));
    }
    payload.push('}');
    match send_request(&payload) {
        Ok(resp) => {
            println!("{resp}");
            exit_from_json(&resp)
        }
        Err(err) => {
            eprintln!("tinc split: {err}");
            ExitCode::FAILURE
        }
    }
}

fn cmd_send(args: &[String]) -> ExitCode {
    let mut pane: Option<u16> = None;
    let mut tag: Option<String> = None;
    let mut enter = false;
    let mut wait: Option<WaitCondition> = None;
    let mut timeout_ms: Option<u64> = None;
    let mut parts = Vec::new();
    let mut i = 0;
    while i < args.len() {
        match args[i].as_str() {
            "--pane" => {
                pane = args.get(i + 1).and_then(|v| v.parse::<u16>().ok());
                i += 2;
            }
            "--tag" => {
                tag = args.get(i + 1).cloned();
                i += 2;
            }
            "--enter" | "-e" => {
                enter = true;
                i += 1;
            }
            "--wait" | "-w" => {
                if let Some(next) = args.get(i + 1)
                    && let Some(cond) = WaitCondition::parse(next)
                {
                    wait = Some(cond);
                    i += 2;
                } else {
                    wait = Some(WaitCondition::Any);
                    i += 1;
                }
            }
            "--timeout" => {
                timeout_ms = args.get(i + 1).and_then(|v| v.parse::<u64>().ok());
                i += 2;
            }
            "--" => {
                parts.extend(args[i + 1..].iter().cloned());
                break;
            }
            other => {
                parts.push(other.to_owned());
                i += 1;
            }
        }
    }
    if pane.is_none() && tag.is_none() {
        pane = default_pane();
    }
    let text = parts.join(" ");
    let mut payload = format!(
        r#"{{"op":"send","text":{},"enter":{}"#,
        json_string(&text),
        if enter { "true" } else { "false" }
    );
    if let Some(pane) = pane {
        payload.push_str(&format!(",\"pane\":{pane}"));
    }
    if let Some(tag) = tag {
        payload.push_str(&format!(",\"tag\":{}", json_string(&tag)));
    }
    if let Some(cond) = wait {
        payload.push_str(&format!(",\"wait\":\"{}\"", cond.as_str()));
    }
    if let Some(ms) = timeout_ms {
        payload.push_str(&format!(",\"timeout_ms\":{ms}"));
    }
    payload.push('}');
    let resp = if wait.is_some() {
        let ms = timeout_ms
            .unwrap_or(DEFAULT_WAIT_TIMEOUT_MS)
            .clamp(100, MAX_WAIT_TIMEOUT_MS);
        send_request_with_timeout(&payload, Duration::from_millis(ms.saturating_add(3_000)))
    } else {
        send_request(&payload)
    };
    match resp {
        Ok(resp) => {
            println!("{resp}");
            exit_from_json(&resp)
        }
        Err(err) => {
            eprintln!("tinc send: {err}");
            ExitCode::FAILURE
        }
    }
}

fn cmd_wait(args: &[String]) -> ExitCode {
    let mut pane: Option<u16> = None;
    let mut panes: Vec<u16> = Vec::new();
    let mut tag: Option<String> = None;
    let mut tags: Vec<String> = Vec::new();
    let mut mode: Option<WaitMode> = None;
    let mut until = WaitCondition::Done;
    let mut timeout_ms: Option<u64> = None;
    let mut i = 0;
    while i < args.len() {
        match args[i].as_str() {
            "--pane" => {
                pane = args.get(i + 1).and_then(|v| v.parse::<u16>().ok());
                i += 2;
            }
            "--panes" => {
                let Some(val) = args.get(i + 1) else {
                    eprintln!(
                        "{}",
                        crate::i18n::tr(
                            "tinc wait: --panes 需要逗号分隔的窗格编号（如 1,2,3）",
                            "tinc wait: --panes requires comma-separated pane IDs (e.g. 1,2,3)",
                        )
                    );
                    return ExitCode::FAILURE;
                };
                for part in val.split(',').map(str::trim).filter(|s| !s.is_empty()) {
                    match part.parse::<u16>() {
                        Ok(id) => panes.push(id),
                        Err(_) => {
                            if crate::i18n::is_en() {
                                eprintln!("tinc wait: invalid pane ID `{part}`");
                            } else {
                                eprintln!("tinc wait: 无效的窗格编号 `{part}`");
                            }
                            return ExitCode::FAILURE;
                        }
                    }
                }
                i += 2;
            }
            "--tag" => {
                tag = args.get(i + 1).cloned();
                i += 2;
            }
            "--tags" => {
                let Some(val) = args.get(i + 1) else {
                    eprintln!(
                        "{}",
                        crate::i18n::tr(
                            "tinc wait: --tags 需要逗号分隔的标签名（如 build,test）",
                            "tinc wait: --tags requires comma-separated tag names (e.g. build,test)",
                        )
                    );
                    return ExitCode::FAILURE;
                };
                for part in val.split(',').map(str::trim).filter(|s| !s.is_empty()) {
                    tags.push(part.to_owned());
                }
                i += 2;
            }
            "--mode" => {
                let Some(val) = args.get(i + 1) else {
                    eprintln!(
                        "{}",
                        crate::i18n::tr(
                            "tinc wait: --mode 需要指定模式（any|all）",
                            "tinc wait: --mode requires a value (any|all)",
                        )
                    );
                    return ExitCode::FAILURE;
                };
                let Some(m) = WaitMode::parse(val) else {
                    if crate::i18n::is_en() {
                        eprintln!("tinc wait: unsupported wait mode `{val}` (expected: any|all)");
                    } else {
                        eprintln!("tinc wait: 不支持的等待模式 `{val}`（可选：any|all）");
                    }
                    return ExitCode::FAILURE;
                };
                mode = Some(m);
                i += 2;
            }
            "--until" => {
                let Some(val) = args.get(i + 1) else {
                    eprintln!(
                        "{}",
                        crate::i18n::tr(
                            "tinc wait: --until 需要指定条件（done|blocked|error|idle|any）",
                            "tinc wait: --until requires a condition (done|blocked|error|idle|any)",
                        )
                    );
                    return ExitCode::FAILURE;
                };
                let Some(cond) = WaitCondition::parse(val) else {
                    if crate::i18n::is_en() {
                        eprintln!(
                            "tinc wait: unsupported wait condition `{val}` (expected: done|blocked|error|idle|any)"
                        );
                    } else {
                        eprintln!(
                            "tinc wait: 不支持的等待条件 `{val}`（可选：done|blocked|error|idle|any）"
                        );
                    }
                    return ExitCode::FAILURE;
                };
                until = cond;
                i += 2;
            }
            "--timeout" => {
                timeout_ms = args.get(i + 1).and_then(|v| v.parse::<u64>().ok());
                i += 2;
            }
            _ => i += 1,
        }
    }
    if pane.is_none() && panes.is_empty() && tag.is_none() && tags.is_empty() {
        pane = default_pane();
    }
    let mut payload = format!(r#"{{"op":"wait","until":"{}""#, until.as_str());
    if let Some(pane) = pane {
        payload.push_str(&format!(",\"pane\":{pane}"));
    }
    if !panes.is_empty() {
        let list: Vec<String> = panes.iter().map(u16::to_string).collect();
        payload.push_str(&format!(",\"panes\":[{}]", list.join(",")));
    }
    if let Some(tag) = tag {
        payload.push_str(&format!(",\"tag\":{}", json_string(&tag)));
    }
    if !tags.is_empty() {
        let list: Vec<String> = tags.iter().map(|t| json_string(t)).collect();
        payload.push_str(&format!(",\"tags\":[{}]", list.join(",")));
    }
    if let Some(m) = mode {
        let m_str = match m {
            WaitMode::Any => "any",
            WaitMode::All => "all",
        };
        payload.push_str(&format!(",\"mode\":\"{m_str}\""));
    }
    if let Some(ms) = timeout_ms {
        payload.push_str(&format!(",\"timeout_ms\":{ms}"));
    }
    payload.push('}');
    let ms = timeout_ms
        .unwrap_or(DEFAULT_WAIT_TIMEOUT_MS)
        .clamp(100, MAX_WAIT_TIMEOUT_MS);
    match send_request_with_timeout(&payload, Duration::from_millis(ms.saturating_add(3_000))) {
        Ok(resp) => {
            println!("{resp}");
            exit_from_json(&resp)
        }
        Err(err) => {
            eprintln!("tinc wait: {err}");
            ExitCode::FAILURE
        }
    }
}

fn cmd_capture(args: &[String]) -> ExitCode {
    let mut pane: Option<u16> = None;
    let mut tag: Option<String> = None;
    let mut lines: usize = 200;
    let mut last_command = false;
    let mut json = false;
    let mut i = 0;
    while i < args.len() {
        match args[i].as_str() {
            "--pane" => {
                pane = args.get(i + 1).and_then(|v| v.parse::<u16>().ok());
                i += 2;
            }
            "--tag" => {
                tag = args.get(i + 1).cloned();
                i += 2;
            }
            "--lines" | "-n" => {
                if let Some(n) = args.get(i + 1).and_then(|v| v.parse::<usize>().ok()) {
                    lines = n;
                }
                i += 2;
            }
            "--last-command" | "-L" => {
                last_command = true;
                i += 1;
            }
            "--json" => {
                json = true;
                i += 1;
            }
            _ => i += 1,
        }
    }
    if pane.is_none() && tag.is_none() {
        pane = default_pane();
    }
    let mut payload = format!(r#"{{"op":"capture","lines":{lines}"#);
    if let Some(pane) = pane {
        payload.push_str(&format!(",\"pane\":{pane}"));
    }
    if let Some(tag) = tag {
        payload.push_str(&format!(",\"tag\":{}", json_string(&tag)));
    }
    if last_command {
        payload.push_str(",\"last_command\":true");
    }
    payload.push('}');
    match send_request(&payload) {
        Ok(resp) => {
            if json {
                println!("{resp}");
            } else if let Some(text) = extract_json_text(&resp) {
                println!("{text}");
            } else {
                println!("{resp}");
            }
            exit_from_json(&resp)
        }
        Err(err) => {
            eprintln!("tinc capture: {err}");
            ExitCode::FAILURE
        }
    }
}

fn cmd_focus(args: &[String]) -> ExitCode {
    let mut pane: Option<u16> = None;
    let mut tag: Option<String> = None;
    let mut i = 0;
    while i < args.len() {
        if args[i] == "--pane"
            && let Some(val) = args.get(i + 1)
        {
            pane = val.parse::<u16>().ok();
            i += 2;
            continue;
        }
        if args[i] == "--tag"
            && let Some(val) = args.get(i + 1)
        {
            tag = Some(val.clone());
            i += 2;
            continue;
        }
        if let Ok(n) = args[i].parse::<u16>() {
            pane = Some(n);
        }
        i += 1;
    }
    if pane.is_none() && tag.is_none() {
        pane = default_pane();
    }
    if pane.is_none() && tag.is_none() {
        eprintln!(
            "{}",
            crate::i18n::tr(
                "tinc focus: 请通过 --pane <id> 或 --tag <name> 指定窗格",
                "tinc focus: specify a pane via --pane <id> or --tag <name>",
            )
        );
        return ExitCode::FAILURE;
    }
    let mut payload = String::from(r#"{"op":"focus""#);
    if let Some(pane) = pane {
        payload.push_str(&format!(",\"pane\":{pane}"));
    }
    if let Some(tag) = tag {
        payload.push_str(&format!(",\"tag\":{}", json_string(&tag)));
    }
    payload.push('}');
    match send_request(&payload) {
        Ok(resp) => {
            println!("{resp}");
            exit_from_json(&resp)
        }
        Err(err) => {
            eprintln!("tinc focus: {err}");
            ExitCode::FAILURE
        }
    }
}

fn cmd_close(args: &[String]) -> ExitCode {
    let mut pane: Option<u16> = None;
    let mut tag: Option<String> = None;
    let mut i = 0;
    while i < args.len() {
        if args[i] == "--pane"
            && let Some(val) = args.get(i + 1)
        {
            pane = val.parse::<u16>().ok();
            i += 2;
            continue;
        }
        if args[i] == "--tag"
            && let Some(val) = args.get(i + 1)
        {
            tag = Some(val.clone());
            i += 2;
            continue;
        }
        if let Ok(n) = args[i].parse::<u16>() {
            pane = Some(n);
        }
        i += 1;
    }
    if pane.is_none() && tag.is_none() {
        pane = default_pane();
    }
    let mut payload = String::from(r#"{"op":"close""#);
    if let Some(pane) = pane {
        payload.push_str(&format!(",\"pane\":{pane}"));
    }
    if let Some(tag) = tag {
        payload.push_str(&format!(",\"tag\":{}", json_string(&tag)));
    }
    payload.push('}');
    match send_request(&payload) {
        Ok(resp) => {
            println!("{resp}");
            exit_from_json(&resp)
        }
        Err(err) => {
            eprintln!("tinc close: {err}");
            ExitCode::FAILURE
        }
    }
}

fn cmd_tag(args: &[String]) -> ExitCode {
    let mut pane: Option<u16> = None;
    let mut clear = false;
    let mut name: Option<String> = None;
    let mut i = 0;
    while i < args.len() {
        match args[i].as_str() {
            "--pane" => {
                pane = args.get(i + 1).and_then(|v| v.parse::<u16>().ok());
                i += 2;
            }
            "--clear" | "-c" => {
                clear = true;
                i += 1;
            }
            other => {
                if name.is_none() {
                    name = Some(other.to_owned());
                }
                i += 1;
            }
        }
    }
    if pane.is_none() {
        pane = default_pane();
    }
    if !clear && name.is_none() {
        eprintln!(
            "{}",
            crate::i18n::tr(
                "tinc tag: 请指定标签名或使用 --clear 清除标签",
                "tinc tag: specify a tag name or use --clear to remove it",
            )
        );
        return ExitCode::FAILURE;
    }
    let tag_val = if clear { "" } else { name.as_deref().unwrap_or("") };
    let mut payload = format!(r#"{{"op":"tag","tag":{}"#, json_string(tag_val));
    if let Some(pane) = pane {
        payload.push_str(&format!(",\"pane\":{pane}"));
    }
    payload.push('}');
    match send_request(&payload) {
        Ok(resp) => {
            println!("{resp}");
            exit_from_json(&resp)
        }
        Err(err) => {
            eprintln!("tinc tag: {err}");
            ExitCode::FAILURE
        }
    }
}

fn cmd_preview(args: &[String]) -> ExitCode {
    let mut pane = default_pane();
    let mut title: Option<String> = None;
    let mut close = false;
    let mut raw_paths: Vec<String> = Vec::new();
    let mut i = 0;
    while i < args.len() {
        match args[i].as_str() {
            "--pane" => {
                pane = args.get(i + 1).and_then(|v| v.parse::<u16>().ok());
                i += 2;
            }
            "--title" | "-t" => {
                title = args.get(i + 1).cloned();
                i += 2;
            }
            "--close" => {
                close = true;
                i += 1;
            }
            "--" => {
                raw_paths.extend(args[i + 1..].iter().cloned());
                break;
            }
            other => {
                raw_paths.push(other.to_owned());
                i += 1;
            }
        }
    }
    if close {
        let mut payload = String::from(r#"{"op":"preview","close":true"#);
        if let Some(pane) = pane {
            payload.push_str(&format!(r#","pane":{pane}"#));
        }
        payload.push('}');
        return match send_request(&payload) {
            Ok(resp) => {
                println!("{resp}");
                exit_from_json(&resp)
            }
            Err(err) => {
                eprintln!("tinc preview: {err}");
                ExitCode::FAILURE
            }
        };
    }
    if raw_paths.is_empty() {
        eprintln!(
            "{}",
            crate::i18n::tr(
                "tinc preview: 请指定一个或多个图片路径（或 `-` 从标准输入读取，或 `--close` 关闭预览）",
                "tinc preview: specify one or more image paths (or `-` to read from stdin, or `--close`)",
            )
        );
        return ExitCode::FAILURE;
    }
    let cwd = std::env::current_dir().unwrap_or_else(|_| PathBuf::from("."));
    let home = std::env::var_os("HOME").map(PathBuf::from);
    let mut resolved: Vec<String> = Vec::with_capacity(raw_paths.len());
    for (idx, raw) in raw_paths.iter().enumerate() {
        if raw == "-" {
            use std::io::Read;
            let mut buf = Vec::new();
            if let Err(err) = std::io::stdin().read_to_end(&mut buf) {
                if crate::i18n::is_en() {
                    eprintln!("tinc preview: failed to read stdin: {err}");
                } else {
                    eprintln!("tinc preview: 读取标准输入失败：{err}");
                }
                return ExitCode::FAILURE;
            }
            if buf.is_empty() {
                eprintln!(
                    "{}",
                    crate::i18n::tr("tinc preview: 标准输入为空", "tinc preview: stdin is empty")
                );
                return ExitCode::FAILURE;
            }
            let ext = sniff_image_ext(&buf);
            let tmp = std::env::temp_dir().join(format!(
                "tinc-preview-{}-{idx}.{ext}",
                std::process::id()
            ));
            if let Err(err) = std::fs::write(&tmp, &buf) {
                if crate::i18n::is_en() {
                    eprintln!("tinc preview: failed to write temp image: {err}");
                } else {
                    eprintln!("tinc preview: 写入临时图片失败：{err}");
                }
                return ExitCode::FAILURE;
            }
            resolved.push(tmp.to_string_lossy().into_owned());
            continue;
        }
        let path = if let Some(rest) = raw.strip_prefix("~/")
            && let Some(home) = &home
        {
            home.join(rest)
        } else {
            let p = PathBuf::from(raw);
            if p.is_absolute() { p } else { cwd.join(p) }
        };
        let canonical = std::fs::canonicalize(&path).unwrap_or(path);
        if !canonical.is_file() {
            if crate::i18n::is_en() {
                eprintln!("tinc preview: file not found: {}", canonical.display());
            } else {
                eprintln!("tinc preview: 文件不存在：{}", canonical.display());
            }
            return ExitCode::FAILURE;
        }
        resolved.push(canonical.to_string_lossy().into_owned());
    }
    let paths_json: Vec<String> = resolved.iter().map(|p| json_string(p)).collect();
    let mut payload = format!(r#"{{"op":"preview","paths":[{}]"#, paths_json.join(","));
    if let Some(pane) = pane {
        payload.push_str(&format!(r#","pane":{pane}"#));
    }
    if let Some(title) = title {
        payload.push_str(&format!(r#","title":{}"#, json_string(&title)));
    }
    payload.push('}');
    match send_request(&payload) {
        Ok(resp) => {
            println!("{resp}");
            exit_from_json(&resp)
        }
        Err(err) => {
            eprintln!("tinc preview: {err}");
            ExitCode::FAILURE
        }
    }
}

/// 根据文件头魔数推断临时图片扩展名，确保系统默认看图软件可正常识别。
fn sniff_image_ext(buf: &[u8]) -> &'static str {
    if buf.starts_with(b"\x89PNG\r\n\x1a\n") {
        "png"
    } else if buf.starts_with(&[0xFF, 0xD8, 0xFF]) {
        "jpg"
    } else if buf.starts_with(b"GIF87a") || buf.starts_with(b"GIF89a") {
        "gif"
    } else if buf.len() >= 12 && &buf[..4] == b"RIFF" && &buf[8..12] == b"WEBP" {
        "webp"
    } else if buf.starts_with(b"BM") {
        "bmp"
    } else if buf.starts_with(b"II*\0") || buf.starts_with(b"MM\0*") {
        "tiff"
    } else {
        "png"
    }
}

fn cmd_mcp(args: &[String]) -> ExitCode {
    if args.iter().any(|a| a == "--print-config" || a == "--config") {
        println!("{}", crate::agent_setup::mcp_full_config_doc());
        return ExitCode::SUCCESS;
    }
    crate::mcp::run_stdio()
}

fn cmd_hooks(args: &[String]) -> ExitCode {
    use crate::agent_setup::{self, AgentKind};

    let mut install_targets: Vec<AgentKind> = Vec::new();
    let mut print_targets: Vec<AgentKind> = Vec::new();

    for arg in args {
        match arg.as_str() {
            "--install-claude" => install_targets.push(AgentKind::Claude),
            "--install-codex" => install_targets.push(AgentKind::Codex),
            "--install-agy" | "--install-antigravity" | "--install-gemini" => {
                install_targets.push(AgentKind::Agy)
            }
            "--install-all" => {
                for k in AgentKind::ALL {
                    if k.supports_hooks() && !install_targets.contains(&k) {
                        install_targets.push(k);
                    }
                }
            }
            "--print-claude" => print_targets.push(AgentKind::Claude),
            "--print-codex" => print_targets.push(AgentKind::Codex),
            "--print-agy" | "--print-antigravity" | "--print-gemini" => {
                print_targets.push(AgentKind::Agy)
            }
            other => {
                if crate::i18n::is_en() {
                    eprintln!(
                        "tinc hooks: unknown argument `{other}` (supported: --install-claude | --install-codex | --install-agy | --install-all | --print-claude | --print-codex | --print-agy)"
                    );
                } else {
                    eprintln!(
                        "tinc hooks: 未知参数 `{other}`（支持 --install-claude | --install-codex | --install-agy | --install-all | --print-claude | --print-codex | --print-agy）"
                    );
                }
                return ExitCode::FAILURE;
            }
        }
    }

    if !install_targets.is_empty() {
        let mut all_ok = true;
        for kind in install_targets {
            match agent_setup::install_hooks(kind) {
                Ok(msg) => println!("[{}] {msg}", kind.display_name()),
                Err(err) => {
                    if crate::i18n::is_en() {
                        eprintln!("[{}] Installation failed: {err}", kind.display_name());
                    } else {
                        eprintln!("[{}] 安装失败：{err}", kind.display_name());
                    }
                    all_ok = false;
                }
            }
        }
        return if all_ok {
            ExitCode::SUCCESS
        } else {
            ExitCode::FAILURE
        };
    }

    if print_targets.is_empty() {
        print_targets.push(AgentKind::Claude);
    }
    for (idx, kind) in print_targets.iter().enumerate() {
        if idx > 0 {
            println!();
        }
        match agent_setup::hooks_snippet(*kind) {
            Ok((script_path, snippet)) => {
                if crate::i18n::is_en() {
                    println!(
                        "# {} bridge script path: {}",
                        kind.display_name(),
                        script_path.display()
                    );
                    let flag = kind.cli_flag();
                    println!(
                        "# Run `tinc hooks --install-{flag}` or `--install-all` to install automatically\n"
                    );
                } else {
                    println!(
                        "# {} 桥接脚本路径：{}",
                        kind.display_name(),
                        script_path.display()
                    );
                    let flag = kind.cli_flag();
                    println!(
                        "# 使用 `tinc hooks --install-{flag}` 或 `--install-all` 自动安装\n"
                    );
                }
                println!("{snippet}");
            }
            Err(err) => {
                eprintln!("tinc hooks: {err}");
                return ExitCode::FAILURE;
            }
        }
    }
    ExitCode::SUCCESS
}

fn cmd_skill(args: &[String]) -> ExitCode {
    use crate::agent_setup::{self, AgentKind};

    let mut install_targets: Vec<AgentKind> = Vec::new();
    for arg in args {
        if arg == "--install-all" {
            for k in AgentKind::ALL {
                if !install_targets.contains(&k) {
                    install_targets.push(k);
                }
            }
        } else if let Some(name) = arg.strip_prefix("--install-")
            && let Some(kind) = AgentKind::from_cli_flag(name)
        {
            if !install_targets.contains(&kind) {
                install_targets.push(kind);
            }
        } else {
            if crate::i18n::is_en() {
                eprintln!(
                    "tinc skill: unknown argument `{arg}` (supported: --install-<agent> or --install-all)"
                );
            } else {
                eprintln!(
                    "tinc skill: 未知参数 `{arg}`（支持 --install-<agent> 或 --install-all）"
                );
            }
            return ExitCode::FAILURE;
        }
    }

    if !install_targets.is_empty() {
        let mut all_ok = true;
        for kind in install_targets {
            match agent_setup::install_skill(kind) {
                Ok(msg) => println!("[{}] {msg}", kind.display_name()),
                Err(err) => {
                    if crate::i18n::is_en() {
                        eprintln!("[{}] Installation failed: {err}", kind.display_name());
                    } else {
                        eprintln!("[{}] 安装失败：{err}", kind.display_name());
                    }
                    all_ok = false;
                }
            }
        }
        return if all_ok {
            ExitCode::SUCCESS
        } else {
            ExitCode::FAILURE
        };
    }

    print!("{}", agent_setup::SKILL_MD);
    ExitCode::SUCCESS
}

fn exit_from_json(resp: &str) -> ExitCode {
    if resp.contains(r#""ok":true"#) {
        ExitCode::SUCCESS
    } else {
        ExitCode::FAILURE
    }
}

fn extract_json_text(resp: &str) -> Option<String> {
    let key = r#""text":""#;
    let start = resp.find(key)? + key.len();
    let mut chars = resp[start..].chars();
    let mut out = String::new();
    while let Some(c) = chars.next() {
        match c {
            '"' => return Some(out),
            '\\' => match chars.next()? {
                '"' => out.push('"'),
                '\\' => out.push('\\'),
                'n' => out.push('\n'),
                'r' => out.push('\r'),
                't' => out.push('\t'),
                'u' => {
                    let mut hex = String::with_capacity(4);
                    for _ in 0..4 {
                        hex.push(chars.next()?);
                    }
                    if let Ok(code) = u32::from_str_radix(&hex, 16)
                        && let Some(ch) = char::from_u32(code)
                    {
                        out.push(ch);
                    }
                }
                other => out.push(other),
            },
            other => out.push(other),
        }
    }
    None
}
