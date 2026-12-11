//! 面向 AI Agent 与自动化脚本的 `tinc` CLI 子命令。
//!
//! 当命令行首参命中子命令（`ls`、`new`、`split`、`send`、`wait`、`capture`、`focus`、`close`、
//! `tag`、`status`、`hooks`、`skill`、`--help`）时直接以无界面 CLI 模式执行并退出；否则由 `tinc_app::run()` 启动桌面窗口。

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
        "preview" => Some(cmd_preview(&args[1..])),
        "status" => Some(cmd_status(&args[1..])),
        "hooks" => Some(cmd_hooks(&args[1..])),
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
  tinc preview <file...>              使用系统默认看图软件打开本地图片（支持 - 从 stdin 读取）
  tinc status [--pane <id>] [--json]  查看窗格的 OSC 7501 程序状态
  tinc hooks [--install-claude | --print-claude]
                                      生成或安装 Claude Code Hooks → OSC 7501 桥接脚本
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
                    eprintln!("tinc split: --direction 需要指定方向（h|v）");
                    return ExitCode::FAILURE;
                };
                let Some(dir) = SplitDirection::parse(val) else {
                    eprintln!("tinc split: 不支持的拆分方向 `{val}`（可选：h|v）");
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
                    eprintln!("tinc wait: --panes 需要逗号分隔的窗格编号（如 1,2,3）");
                    return ExitCode::FAILURE;
                };
                for part in val.split(',').map(str::trim).filter(|s| !s.is_empty()) {
                    match part.parse::<u16>() {
                        Ok(id) => panes.push(id),
                        Err(_) => {
                            eprintln!("tinc wait: 无效的窗格编号 `{part}`");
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
                    eprintln!("tinc wait: --tags 需要逗号分隔的标签名（如 build,test）");
                    return ExitCode::FAILURE;
                };
                for part in val.split(',').map(str::trim).filter(|s| !s.is_empty()) {
                    tags.push(part.to_owned());
                }
                i += 2;
            }
            "--mode" => {
                let Some(val) = args.get(i + 1) else {
                    eprintln!("tinc wait: --mode 需要指定模式（any|all）");
                    return ExitCode::FAILURE;
                };
                let Some(m) = WaitMode::parse(val) else {
                    eprintln!("tinc wait: 不支持的等待模式 `{val}`（可选：any|all）");
                    return ExitCode::FAILURE;
                };
                mode = Some(m);
                i += 2;
            }
            "--until" => {
                let Some(val) = args.get(i + 1) else {
                    eprintln!("tinc wait: --until 需要指定条件（done|blocked|error|idle|any）");
                    return ExitCode::FAILURE;
                };
                let Some(cond) = WaitCondition::parse(val) else {
                    eprintln!(
                        "tinc wait: 不支持的等待条件 `{val}`（可选：done|blocked|error|idle|any）"
                    );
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
        eprintln!("tinc focus: 请通过 --pane <id> 或 --tag <name> 指定窗格");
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
        eprintln!("tinc tag: 请指定标签名或使用 --clear 清除标签");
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
        eprintln!("tinc preview: 请指定一个或多个图片路径（或 `-` 从标准输入读取，或 `--close` 关闭预览）");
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
                eprintln!("tinc preview: 读取标准输入失败：{err}");
                return ExitCode::FAILURE;
            }
            if buf.is_empty() {
                eprintln!("tinc preview: 标准输入为空");
                return ExitCode::FAILURE;
            }
            let ext = sniff_image_ext(&buf);
            let tmp = std::env::temp_dir().join(format!(
                "tinc-preview-{}-{idx}.{ext}",
                std::process::id()
            ));
            if let Err(err) = std::fs::write(&tmp, &buf) {
                eprintln!("tinc preview: 写入临时图片失败：{err}");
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
            eprintln!("tinc preview: 文件不存在：{}", canonical.display());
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

fn cmd_hooks(args: &[String]) -> ExitCode {
    let install_claude = args.iter().any(|a| a == "--install-claude");
    let Some(home) = std::env::var_os("HOME").map(PathBuf::from) else {
        eprintln!("tinc hooks: 未找到 HOME 环境变量");
        return ExitCode::FAILURE;
    };
    let script_path = home
        .join(".config")
        .join("tinc")
        .join("hooks")
        .join("claude-osc7501.sh");
    let snippet = claude_hooks_json(&script_path.to_string_lossy());
    if !install_claude {
        println!("# 桥接脚本路径：{}", script_path.display());
        println!(
            "# 使用 `tinc hooks --install-claude` 自动写入脚本并配置 ~/.claude/settings.json\n"
        );
        println!("{snippet}");
        return ExitCode::SUCCESS;
    }
    if let Some(parent) = script_path.parent()
        && let Err(err) = std::fs::create_dir_all(parent)
    {
        eprintln!("tinc hooks: 创建目录失败：{err}");
        return ExitCode::FAILURE;
    }
    if let Err(err) = std::fs::write(&script_path, CLAUDE_OSC7501_SH) {
        eprintln!("tinc hooks: 写入桥接脚本失败：{err}");
        return ExitCode::FAILURE;
    }
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        let _ = std::fs::set_permissions(&script_path, std::fs::Permissions::from_mode(0o755));
    }

    let settings_dir = home.join(".claude");
    let settings_path = settings_dir.join("settings.json");
    if let Err(err) = std::fs::create_dir_all(&settings_dir) {
        eprintln!("tinc hooks: 创建 ~/.claude 目录失败：{err}");
        return ExitCode::FAILURE;
    }
    match std::fs::read_to_string(&settings_path) {
        Ok(existing) => {
            if existing.contains("claude-osc7501.sh") {
                println!("已更新桥接脚本：{}", script_path.display());
                println!("{} 中已存在 Tinc OSC 7501 Hooks 配置。", settings_path.display());
                return ExitCode::SUCCESS;
            }
            if existing.contains("\"hooks\"") {
                println!("已写入桥接脚本：{}", script_path.display());
                println!(
                    "检测到 {} 已有自定义 hooks 字段，为避免覆盖请将以下项合并进去：\n\n{snippet}",
                    settings_path.display()
                );
                return ExitCode::SUCCESS;
            }
            let backup = settings_dir.join("settings.json.tinc-bak");
            let _ = std::fs::write(&backup, &existing);
            let trimmed = existing.trim_end();
            if let Some(prefix) = trimmed.strip_suffix('}') {
                let prefix_trim = prefix.trim_end();
                let sep = if prefix_trim.ends_with('{') { "\n" } else { ",\n" };
                let hooks_inner = snippet
                    .trim()
                    .strip_prefix('{')
                    .and_then(|s| s.strip_suffix('}'))
                    .unwrap_or("");
                let merged = format!("{prefix_trim}{sep}{hooks_inner}}}\n");
                if let Err(err) = std::fs::write(&settings_path, merged) {
                    eprintln!("tinc hooks: 写入 settings.json 失败：{err}");
                    return ExitCode::FAILURE;
                }
                println!("已安装桥接脚本：{}", script_path.display());
                println!(
                    "已自动写入 {}（原文件已备份至 {}）",
                    settings_path.display(),
                    backup.display()
                );
                return ExitCode::SUCCESS;
            }
            println!("已写入桥接脚本：{}", script_path.display());
            println!("请将以下配置手动加入 {}：\n\n{snippet}", settings_path.display());
            ExitCode::SUCCESS
        }
        Err(_) => {
            if let Err(err) = std::fs::write(&settings_path, format!("{snippet}\n")) {
                eprintln!("tinc hooks: 写入 settings.json 失败：{err}");
                return ExitCode::FAILURE;
            }
            println!("已安装桥接脚本：{}", script_path.display());
            println!("已创建 {}", settings_path.display());
            ExitCode::SUCCESS
        }
    }
}

fn claude_hooks_json(script: &str) -> String {
    let q = |arg: &str| json_string(&format!("'{script}' {arg}"));
    format!(
        r#"{{
  "hooks": {{
    "UserPromptSubmit": [
      {{
        "hooks": [{{ "type": "command", "command": {} }}]
      }}
    ],
    "PreToolUse": [
      {{
        "hooks": [{{ "type": "command", "command": {} }}]
      }}
    ],
    "Notification": [
      {{
        "hooks": [{{ "type": "command", "command": {} }}]
      }}
    ],
    "PermissionRequest": [
      {{
        "hooks": [{{ "type": "command", "command": {} }}]
      }}
    ],
    "Stop": [
      {{
        "hooks": [{{ "type": "command", "command": {} }}]
      }}
    ]
  }}
}}"#,
        q("working"),
        q("working"),
        q("blocked"),
        q("blocked"),
        q("done")
    )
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

const CLAUDE_OSC7501_SH: &str = r#"#!/bin/sh
# Bridge Claude Code hooks to Tinc OSC 7501 program status.
[ "${TERM_PROGRAM:-}" = "tinc" ] || exit 0
[ -w /dev/tty ] || exit 0

case "${1:-}" in
  working)
    printf '\033]7501;state=working:app=Claude\033\\' > /dev/tty
    ;;
  blocked)
    printf '\033]7501;state=blocked:kind=permission:app=Claude\033\\' > /dev/tty
    ;;
  done)
    printf '\033]7501;state=done:app=Claude\033\\' > /dev/tty
    ;;
  clear)
    printf '\033]7501;state=clear\033\\' > /dev/tty
    ;;
esac
"#;

const SKILL_MD: &str = r#"---
name: tinc
description: Control panes, run parallel tasks, wait for agent states, capture terminal output, and report structured status inside the Tinc terminal.
---

# Tinc Terminal Control

When running inside Tinc (`TERM_PROGRAM=tinc`, `$TINC_SOCKET`, `$TINC_WINDOW`, `$TINC_PANE` are set), you can control Tinc panes directly via the `tinc` CLI:

## Commands
- `tinc ls --json` — List all windows, tabs, and panes, including their `pane` id, semantic `tag`, `cwd`, `process`, detected `agent`, and OSC 7501 `status` (`idle`, `working`, `blocked`, `done`, `error`) and `progress`.
- `tinc split [--direction h|v] [--target-tag <t>] [--tag <name>] --cwd <dir> --cmd "<command>"` — Open a horizontal (`h`, default) or vertical (`v`) split pane and optionally assign a semantic tag.
- `tinc new [--tag <name>] --cwd <dir> --cmd "<command>"` — Open a new tab with an optional semantic tag.
- `tinc tag [--pane <id>] <name>` / `tinc tag [--pane <id>] --clear` — Set or clear a pane's semantic tag for stable addressing.
- `tinc send [--pane <id> | --tag <t>] --enter "<command>"` — Send input to a pane. Add `--wait [done|blocked|error|idle|any]` to atomically submit and wait (refuses to send if the target pane is already `blocked`).
- `tinc wait [--pane <id> | --panes 1,2 | --tag <t> | --tags a,b] [--mode any|all] --until done --timeout 120000` — Event-driven wait for one or multiple panes (no polling needed).
- `tinc capture [--pane <id> | --tag <t>] [--last-command] [--lines 200] [--json]` — Read recent output, or use `--last-command --json` to capture structured OSC 133 command metadata (`command`, `cwd`, `exit_code`, `duration_ms`, `running`, `text`).
- `tinc focus [--pane <id> | --tag <t>]` — Focus a pane in Tinc.
- `tinc close [--pane <id> | --tag <t>]` — Programmatically close a pane without confirmation dialogs.
- `tinc preview <file...>` — Open one or more local images (charts, screenshots, diagrams) with the system default image viewer (supports `-` from stdin).
- `tinc hooks --install-claude` — Install the Claude Code Hooks → OSC 7501 bridge.

## Reporting Program Status (OSC 7501)
Tinc natively renders OSC 7501 status indicators, progress bars, and macOS notifications:
- Working with progress: `printf '\e]7501;state=working:progress=45\e\\'`
- Waiting for user permission/question: `printf '\e]7501;state=blocked:kind=permission\e\\'`
- Finished: `printf '\e]7501;state=done\e\\'`
- Error: `printf '\e]7501;state=error\e\\'`
- Clear: `printf '\e]7501;state=clear\e\\'`
"#;
