//! 面向 AI Agent 与自动化脚本的 `tinc` CLI 子命令。
//!
//! 当命令行首参命中子命令（`ls`、`new`、`split`、`send`、`capture`、`focus`、`status`、`skill`、
//! `--help`）时直接以无界面 CLI 模式执行并退出；否则由 `tinc_app::run()` 启动桌面窗口。

use std::path::PathBuf;
use std::process::ExitCode;

use crate::ipc::{json_string, send_request};

/// 若命令行参数属于 CLI 控制子命令，则执行并返回退出码；否则返回 `None` 交由 GUI 启动。
pub fn try_run(args: &[String]) -> Option<ExitCode> {
    let first = args.first()?.as_str();
    match first {
        "ls" | "list" => Some(cmd_ls(&args[1..])),
        "new" => Some(cmd_new(&args[1..])),
        "split" => Some(cmd_split(&args[1..])),
        "send" => Some(cmd_send(&args[1..])),
        "capture" => Some(cmd_capture(&args[1..])),
        "focus" => Some(cmd_focus(&args[1..])),
        "status" => Some(cmd_status(&args[1..])),
        "skill" => Some(cmd_skill(&args[1..])),
        "--help" | "-h" | "help" => {
            print_help();
            Some(ExitCode::SUCCESS)
        }
        _ => None,
    }
}

fn print_help() {
    println!(
        "\
Tinc 独立终端 CLI（面向 AI Coding Agent 与自动化脚本）

用法:
  tinc                                启动 Tinc 图形界面
  tinc ls [--json]                    列出所有窗口、标签与窗格（含 OSC 7501 状态）
  tinc new [--cwd <dir>] [--cmd <c>]  新建终端标签
  tinc split [--pane <id>] [--cwd <dir>] [--cmd <c>]
                                      拆分指定或当前窗格（默认读取 $TINC_PANE）
  tinc send [--pane <id>] [--enter] <text>
                                      向指定或当前窗格发送输入
  tinc capture [--pane <id>] [--lines <n>] [--json]
                                      抓取指定窗格最近的屏幕与回滚文本
  tinc focus --pane <id>              切换到并聚焦指定窗格
  tinc status [--pane <id>] [--json]  查看窗格的 OSC 7501 程序状态
  tinc skill [--install-claude]       输出或安装 Agent Skill 文档（Claude Code / Codex 等）

环境变量（在 Tinc 终端内自动注入）:
  TERM_PROGRAM=tinc   TINC_SOCKET   TINC_WINDOW   TINC_PANE"
    );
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
    let mut pane = default_pane();
    let mut cwd: Option<String> = None;
    let mut cmd: Option<String> = None;
    let mut i = 0;
    while i < args.len() {
        match args[i].as_str() {
            "--pane" => {
                pane = args.get(i + 1).and_then(|v| v.parse::<u16>().ok());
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
            _ => i += 1,
        }
    }
    let mut payload = String::from(r#"{"op":"split""#);
    if let Some(pane) = pane {
        payload.push_str(&format!(",\"pane\":{pane}"));
    }
    if let Some(cwd) = cwd {
        payload.push_str(&format!(",\"cwd\":{}", json_string(&cwd)));
    }
    if let Some(cmd) = cmd {
        payload.push_str(&format!(",\"cmd\":{}", json_string(&cmd)));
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
    let mut pane = default_pane();
    let mut enter = false;
    let mut parts = Vec::new();
    let mut i = 0;
    while i < args.len() {
        match args[i].as_str() {
            "--pane" => {
                pane = args.get(i + 1).and_then(|v| v.parse::<u16>().ok());
                i += 2;
            }
            "--enter" | "-e" => {
                enter = true;
                i += 1;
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
    let text = parts.join(" ");
    let mut payload = format!(
        r#"{{"op":"send","text":{},"enter":{}"#,
        json_string(&text),
        if enter { "true" } else { "false" }
    );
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
            eprintln!("tinc send: {err}");
            ExitCode::FAILURE
        }
    }
}

fn cmd_capture(args: &[String]) -> ExitCode {
    let mut pane = default_pane();
    let mut lines: usize = 200;
    let mut json = false;
    let mut i = 0;
    while i < args.len() {
        match args[i].as_str() {
            "--pane" => {
                pane = args.get(i + 1).and_then(|v| v.parse::<u16>().ok());
                i += 2;
            }
            "--lines" | "-n" => {
                if let Some(n) = args.get(i + 1).and_then(|v| v.parse::<usize>().ok()) {
                    lines = n;
                }
                i += 2;
            }
            "--json" => {
                json = true;
                i += 1;
            }
            _ => i += 1,
        }
    }
    let mut payload = format!(r#"{{"op":"capture","lines":{lines}"#);
    if let Some(pane) = pane {
        payload.push_str(&format!(",\"pane\":{pane}"));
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
        if let Ok(n) = args[i].parse::<u16>() {
            pane = Some(n);
        }
        i += 1;
    }
    let Some(pane) = pane else {
        eprintln!("tinc focus: 请通过 --pane <id> 指定窗格编号");
        return ExitCode::FAILURE;
    };
    let payload = format!(r#"{{"op":"focus","pane":{pane}}}"#);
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

fn cmd_skill(args: &[String]) -> ExitCode {
    let install_claude = args.iter().any(|a| a == "--install-claude");
    let content = SKILL_MD;
    if install_claude {
        let Some(home) = std::env::var_os("HOME").map(PathBuf::from) else {
            eprintln!("tinc skill: 未找到 HOME 环境变量");
            return ExitCode::FAILURE;
        };
        let dir = home.join(".claude").join("skills").join("tinc");
        if let Err(err) = std::fs::create_dir_all(&dir) {
            eprintln!("tinc skill: 创建目录失败：{err}");
            return ExitCode::FAILURE;
        }
        let target = dir.join("SKILL.md");
        if let Err(err) = std::fs::write(&target, content) {
            eprintln!("tinc skill: 写入失败：{err}");
            return ExitCode::FAILURE;
        }
        println!("已安装 Tinc Agent Skill：{}", target.display());
        return ExitCode::SUCCESS;
    }
    print!("{content}");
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

const SKILL_MD: &str = r#"---
name: tinc
description: Control panes, run parallel tasks, capture terminal output, and report structured status inside the Tinc terminal.
---

# Tinc Terminal Control

When running inside Tinc (`TERM_PROGRAM=tinc`, `$TINC_SOCKET`, `$TINC_WINDOW`, `$TINC_PANE` are set), you can control Tinc panes directly via the `tinc` CLI:

## Commands
- `tinc ls --json` — List all windows, tabs, and panes, including their `pane` id, `cwd`, `process`, and OSC 7501 `status` (`idle`, `working`, `blocked`, `done`, `error`) and `progress`.
- `tinc split --cwd <dir> --cmd "<command>"` — Open a side-by-side split pane (for dev servers, test runners, or parallel agents) and get the new `pane` id.
- `tinc new --cwd <dir> --cmd "<command>"` — Open a new tab.
- `tinc send --pane <id> --enter "<command>"` — Send input to a specific pane.
- `tinc capture --pane <id> --lines 200` — Read the recent output of a pane without asking the user to copy/paste.
- `tinc focus --pane <id>` — Focus a pane in Tinc.

## Reporting Program Status (OSC 7501)
Tinc natively renders OSC 7501 status indicators, progress bars, and macOS notifications:
- Working with progress: `printf '\e]7501;state=working:progress=45\e\\'`
- Waiting for user permission/question: `printf '\e]7501;state=blocked:kind=permission\e\\'`
- Finished: `printf '\e]7501;state=done\e\\'`
- Error: `printf '\e]7501;state=error\e\\'`
- Clear: `printf '\e]7501;state=clear\e\\'`
"#;
