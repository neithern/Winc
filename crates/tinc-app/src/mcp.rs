//! Tinc 内置 MCP Server（stdio JSON-RPC 2.0）。
//!
//! 通过 `tinc mcp` 启动，无需额外依赖，直接将标准 MCP `tools/call` 桥接到本地
//! Tinc Unix Socket IPC（与 `tinc` CLI 共享同一控制闭环）。

use std::collections::BTreeMap;
use std::io::{self, BufRead, Write};
use std::process::ExitCode;
use std::sync::OnceLock;
use std::time::Duration;

use winc_config::Json;

use crate::ipc::{
    DEFAULT_WAIT_TIMEOUT_MS, MAX_WAIT_TIMEOUT_MS, SplitDirection, WaitCondition, WaitMode,
    json_string, send_request, send_request_with_timeout,
};

const DEFAULT_PROTOCOL_VERSION: &str = "2025-03-26";

/// 以 stdio JSON-RPC 2.0 模式运行 Tinc 内置 MCP Server，直至标准输入关闭。
pub fn run_stdio() -> ExitCode {
    let stdin = io::stdin();
    let stdout = io::stdout();
    let mut out = stdout.lock();

    for line in stdin.lock().lines() {
        let Ok(line) = line else {
            break;
        };
        let trimmed = line.trim();
        if trimmed.is_empty() {
            continue;
        }
        let Some(resp) = handle_line(trimmed) else {
            continue;
        };
        if writeln!(out, "{resp}").is_err() || out.flush().is_err() {
            break;
        }
    }
    ExitCode::SUCCESS
}

fn handle_line(line: &str) -> Option<String> {
    let Some(msg) = Json::parse(line) else {
        return Some(jsonrpc_error("null", -32700, "Parse error: invalid JSON"));
    };
    let Some(obj) = msg.as_object() else {
        return Some(jsonrpc_error(
            "null",
            -32600,
            "Invalid Request: expected JSON object",
        ));
    };

    // JSON-RPC 2.0 通知（无 `id` 字段）不返回响应。
    let id_raw = obj.get("id").map(format_json_id);
    let Some(method) = obj.get("method").and_then(Json::as_str) else {
        return id_raw.map(|id| jsonrpc_error(&id, -32600, "Invalid Request: missing method"));
    };

    let id = id_raw?;
    let params = obj.get("params").and_then(Json::as_object);

    match method {
        "initialize" => {
            let client_ver = params
                .and_then(|p| p.get("protocolVersion"))
                .and_then(Json::as_str)
                .unwrap_or(DEFAULT_PROTOCOL_VERSION);
            let result = format!(
                r#"{{"protocolVersion":{},"capabilities":{{"tools":{{}}}},"serverInfo":{{"name":"tinc","version":{}}}}}"#,
                json_string(client_ver),
                json_string(winc_version::VERSION),
            );
            Some(jsonrpc_result(&id, &result))
        }
        "ping" => Some(jsonrpc_result(&id, "{}")),
        "tools/list" => Some(jsonrpc_result(&id, tools_list_result())),
        "tools/call" => {
            let Some(p) = params else {
                return Some(jsonrpc_error(&id, -32602, "Invalid params: expected object"));
            };
            let Some(name) = p.get("name").and_then(Json::as_str) else {
                return Some(jsonrpc_error(&id, -32602, "Invalid params: missing tool name"));
            };
            let empty = BTreeMap::new();
            let args = p
                .get("arguments")
                .and_then(Json::as_object)
                .unwrap_or(&empty);
            let result = call_tool(name, args);
            Some(jsonrpc_result(&id, &result))
        }
        "resources/list" => Some(jsonrpc_result(&id, r#"{"resources":[]}"#)),
        "prompts/list" => Some(jsonrpc_result(&id, r#"{"prompts":[]}"#)),
        _ => Some(jsonrpc_error(
            &id,
            -32601,
            &format!("Method not found: {method}"),
        )),
    }
}

fn call_tool(name: &str, args: &BTreeMap<String, Json>) -> String {
    let default_pane = || {
        std::env::var("TINC_PANE")
            .ok()
            .and_then(|v| v.parse::<u16>().ok())
    };
    let get_u16 = |k: &str| {
        args.get(k)
            .and_then(Json::as_number)
            .and_then(|n| u16::try_from(n.round() as i64).ok())
    };
    let get_u64 = |k: &str| {
        args.get(k)
            .and_then(Json::as_number)
            .and_then(|n| u64::try_from(n.round() as i64).ok())
    };
    let get_usize = |k: &str| {
        args.get(k)
            .and_then(Json::as_number)
            .and_then(|n| usize::try_from(n.round() as i64).ok())
    };
    let get_str = |k: &str| args.get(k).and_then(Json::as_str);
    let get_bool = |k: &str| args.get(k).and_then(Json::as_bool);

    let (payload, timeout): (String, Option<Duration>) = match name {
        "tinc_list_panes" => (r#"{"op":"ls"}"#.to_owned(), None),
        "tinc_new_tab" => {
            let mut p = String::from(r#"{"op":"new""#);
            if let Some(cwd) = get_str("cwd") {
                p.push_str(&format!(",\"cwd\":{}", json_string(cwd)));
            }
            if let Some(cmd) = get_str("cmd") {
                p.push_str(&format!(",\"cmd\":{}", json_string(cmd)));
            }
            if let Some(tag) = get_str("tag") {
                p.push_str(&format!(",\"tag\":{}", json_string(tag)));
            }
            p.push('}');
            (p, None)
        }
        "tinc_split_pane" => {
            let mut pane = get_u16("pane");
            let target_tag = get_str("target_tag");
            if pane.is_none() && target_tag.is_none() {
                pane = default_pane();
            }
            let mut p = String::from(r#"{"op":"split""#);
            if let Some(id) = pane {
                p.push_str(&format!(",\"pane\":{id}"));
            }
            if let Some(t) = target_tag {
                p.push_str(&format!(",\"target_tag\":{}", json_string(t)));
            }
            if let Some(raw_dir) = get_str("direction") {
                let Some(dir) = SplitDirection::parse(raw_dir) else {
                    let msg = if crate::i18n::is_en() {
                        format!("Unsupported split direction: {raw_dir} (expected h|v)")
                    } else {
                        format!("不支持的拆分方向：{raw_dir}（可选 h|v）")
                    };
                    return tool_result(&msg, true);
                };
                let d = match dir {
                    SplitDirection::Horizontal => "h",
                    SplitDirection::Vertical => "v",
                };
                p.push_str(&format!(",\"direction\":\"{d}\""));
            }
            if let Some(cwd) = get_str("cwd") {
                p.push_str(&format!(",\"cwd\":{}", json_string(cwd)));
            }
            if let Some(cmd) = get_str("cmd") {
                p.push_str(&format!(",\"cmd\":{}", json_string(cmd)));
            }
            if let Some(tag) = get_str("tag") {
                p.push_str(&format!(",\"tag\":{}", json_string(tag)));
            }
            p.push('}');
            (p, None)
        }
        "tinc_send" => {
            let Some(text) = get_str("text") else {
                return tool_result(
                    crate::i18n::tr("缺少必填参数 text", "Missing required parameter: text"),
                    true,
                );
            };
            let mut pane = get_u16("pane");
            let tag = get_str("tag");
            if pane.is_none() && tag.is_none() {
                pane = default_pane();
            }
            let enter = get_bool("enter").unwrap_or(false);
            let timeout_ms = get_u64("timeout_ms");
            let wait = if let Some(raw_w) = get_str("wait") {
                let Some(cond) = WaitCondition::parse(raw_w) else {
                    let msg = if crate::i18n::is_en() {
                        format!("Unsupported wait condition: {raw_w} (expected done|blocked|error|idle|any)")
                    } else {
                        format!("不支持的 wait 条件：{raw_w}（可选 done|blocked|error|idle|any）")
                    };
                    return tool_result(&msg, true);
                };
                Some(cond)
            } else {
                None
            };
            let mut p = format!(
                r#"{{"op":"send","text":{},"enter":{}"#,
                json_string(text),
                if enter { "true" } else { "false" }
            );
            if let Some(id) = pane {
                p.push_str(&format!(",\"pane\":{id}"));
            }
            if let Some(t) = tag {
                p.push_str(&format!(",\"tag\":{}", json_string(t)));
            }
            if let Some(cond) = wait {
                p.push_str(&format!(",\"wait\":\"{}\"", cond.as_str()));
            }
            if let Some(ms) = timeout_ms {
                p.push_str(&format!(",\"timeout_ms\":{ms}"));
            }
            p.push('}');
            let dur = wait.map(|_| {
                let ms = timeout_ms
                    .unwrap_or(DEFAULT_WAIT_TIMEOUT_MS)
                    .clamp(100, MAX_WAIT_TIMEOUT_MS);
                Duration::from_millis(ms.saturating_add(3_000))
            });
            (p, dur)
        }
        "tinc_wait" => {
            let mut pane = get_u16("pane");
            let panes: Vec<u16> = args
                .get("panes")
                .and_then(Json::as_array)
                .map(|arr| {
                    arr.iter()
                        .filter_map(Json::as_number)
                        .filter_map(|n| u16::try_from(n.round() as i64).ok())
                        .collect()
                })
                .unwrap_or_default();
            let tag = get_str("tag");
            let tags: Vec<&str> = args
                .get("tags")
                .and_then(Json::as_array)
                .map(|arr| arr.iter().filter_map(Json::as_str).collect())
                .unwrap_or_default();
            if pane.is_none() && panes.is_empty() && tag.is_none() && tags.is_empty() {
                pane = default_pane();
            }
            let until = if let Some(raw_u) = get_str("until") {
                let Some(cond) = WaitCondition::parse(raw_u) else {
                    let msg = if crate::i18n::is_en() {
                        format!("Unsupported until condition: {raw_u} (expected done|blocked|error|idle|any)")
                    } else {
                        format!("不支持的 until 条件：{raw_u}（可选 done|blocked|error|idle|any）")
                    };
                    return tool_result(&msg, true);
                };
                cond
            } else {
                WaitCondition::Done
            };
            let mode = if let Some(raw_m) = get_str("mode") {
                let Some(m) = WaitMode::parse(raw_m) else {
                    let msg = if crate::i18n::is_en() {
                        format!("Unsupported mode: {raw_m} (expected any|all)")
                    } else {
                        format!("不支持的 mode：{raw_m}（可选 any|all）")
                    };
                    return tool_result(&msg, true);
                };
                Some(m)
            } else {
                None
            };
            let timeout_ms = get_u64("timeout_ms");
            let mut p = format!(r#"{{"op":"wait","until":"{}""#, until.as_str());
            if let Some(id) = pane {
                p.push_str(&format!(",\"pane\":{id}"));
            }
            if !panes.is_empty() {
                let list: Vec<String> = panes.iter().map(u16::to_string).collect();
                p.push_str(&format!(",\"panes\":[{}]", list.join(",")));
            }
            if let Some(t) = tag {
                p.push_str(&format!(",\"tag\":{}", json_string(t)));
            }
            if !tags.is_empty() {
                let list: Vec<String> = tags.iter().map(|t| json_string(t)).collect();
                p.push_str(&format!(",\"tags\":[{}]", list.join(",")));
            }
            if let Some(m) = mode {
                let m_str = match m {
                    WaitMode::Any => "any",
                    WaitMode::All => "all",
                };
                p.push_str(&format!(",\"mode\":\"{m_str}\""));
            }
            if let Some(ms) = timeout_ms {
                p.push_str(&format!(",\"timeout_ms\":{ms}"));
            }
            p.push('}');
            let ms = timeout_ms
                .unwrap_or(DEFAULT_WAIT_TIMEOUT_MS)
                .clamp(100, MAX_WAIT_TIMEOUT_MS);
            (p, Some(Duration::from_millis(ms.saturating_add(3_000))))
        }
        "tinc_capture" => {
            let mut pane = get_u16("pane");
            let tag = get_str("tag");
            if pane.is_none() && tag.is_none() {
                pane = default_pane();
            }
            let lines = get_usize("lines").unwrap_or(200);
            let last_command = get_bool("last_command").unwrap_or(false);
            let mut p = format!(r#"{{"op":"capture","lines":{lines}"#);
            if let Some(id) = pane {
                p.push_str(&format!(",\"pane\":{id}"));
            }
            if let Some(t) = tag {
                p.push_str(&format!(",\"tag\":{}", json_string(t)));
            }
            if last_command {
                p.push_str(",\"last_command\":true");
            }
            p.push('}');
            (p, None)
        }
        "tinc_focus" => {
            let mut pane = get_u16("pane");
            let tag = get_str("tag");
            if pane.is_none() && tag.is_none() {
                pane = default_pane();
            }
            if pane.is_none() && tag.is_none() {
                return tool_result(
                    crate::i18n::tr("请提供 pane 或 tag 参数", "Please provide a pane or tag parameter"),
                    true,
                );
            }
            let mut p = String::from(r#"{"op":"focus""#);
            if let Some(id) = pane {
                p.push_str(&format!(",\"pane\":{id}"));
            }
            if let Some(t) = tag {
                p.push_str(&format!(",\"tag\":{}", json_string(t)));
            }
            p.push('}');
            (p, None)
        }
        "tinc_close" => {
            let mut pane = get_u16("pane");
            let tag = get_str("tag");
            if pane.is_none() && tag.is_none() {
                pane = default_pane();
            }
            let mut p = String::from(r#"{"op":"close""#);
            if let Some(id) = pane {
                p.push_str(&format!(",\"pane\":{id}"));
            }
            if let Some(t) = tag {
                p.push_str(&format!(",\"tag\":{}", json_string(t)));
            }
            p.push('}');
            (p, None)
        }
        "tinc_tag" => {
            let pane = get_u16("pane").or_else(default_pane);
            let tag = get_str("tag").unwrap_or("");
            let mut p = format!(r#"{{"op":"tag","tag":{}"#, json_string(tag));
            if let Some(id) = pane {
                p.push_str(&format!(",\"pane\":{id}"));
            }
            p.push('}');
            (p, None)
        }
        other => {
            let msg = if crate::i18n::is_en() {
                format!("Unknown tool: {other}")
            } else {
                format!("未知工具：{other}")
            };
            return tool_result(&msg, true);
        }
    };

    let resp = match timeout {
        Some(dur) => send_request_with_timeout(&payload, dur),
        None => send_request(&payload),
    };
    match resp {
        Ok(body) => {
            let is_err = !body.contains(r#""ok":true"#);
            tool_result(&body, is_err)
        }
        Err(err) => {
            let msg = if crate::i18n::is_en() {
                format!("Failed to connect to Tinc IPC: {err}")
            } else {
                format!("连接 Tinc IPC 失败：{err}")
            };
            tool_result(&msg, true)
        }
    }
}

fn tool_result(text: &str, is_error: bool) -> String {
    format!(
        r#"{{"content":[{{"type":"text","text":{}}}],"isError":{}}}"#,
        json_string(text),
        if is_error { "true" } else { "false" }
    )
}

fn format_json_id(id: &Json) -> String {
    if let Some(s) = id.as_str() {
        json_string(s)
    } else if let Some(n) = id.as_number() {
        if n.fract() == 0.0 {
            format!("{}", n as i64)
        } else {
            format!("{n}")
        }
    } else {
        "null".to_owned()
    }
}

fn jsonrpc_result(id_raw: &str, result_json: &str) -> String {
    format!(r#"{{"jsonrpc":"2.0","id":{id_raw},"result":{result_json}}}"#)
}

fn jsonrpc_error(id_raw: &str, code: i32, message: &str) -> String {
    format!(
        r#"{{"jsonrpc":"2.0","id":{id_raw},"error":{{"code":{code},"message":{}}}}}"#,
        json_string(message)
    )
}

/// 将格式化后的 `TOOLS_LIST_RESULT` 压缩为单行 JSON，满足 MCP stdio NDJSON 传输约束。
fn tools_list_result() -> &'static str {
    static COMPACT: OnceLock<String> = OnceLock::new();
    COMPACT.get_or_init(|| compact_json(TOOLS_LIST_RESULT))
}

fn compact_json(input: &str) -> String {
    let mut out = String::with_capacity(input.len());
    let mut in_string = false;
    let mut escaped = false;
    for ch in input.chars() {
        if in_string {
            out.push(ch);
            if escaped {
                escaped = false;
            } else if ch == '\\' {
                escaped = true;
            } else if ch == '"' {
                in_string = false;
            }
        } else if !ch.is_whitespace() {
            if ch == '"' {
                in_string = true;
            }
            out.push(ch);
        }
    }
    out
}

const TOOLS_LIST_RESULT: &str = r#"{
  "tools": [
    {
      "name": "tinc_list_panes",
      "description": "List all Tinc windows, tabs, and panes with pane id, semantic tag, cwd, process, detected agent, and OSC 7501 status/progress.",
      "annotations": {
        "readOnlyHint": true,
        "destructiveHint": false,
        "idempotentHint": true,
        "openWorldHint": false
      },
      "inputSchema": {
        "type": "object",
        "properties": {}
      }
    },
    {
      "name": "tinc_new_tab",
      "description": "Open a new terminal tab in Tinc, optionally specifying cwd, initial command, and semantic tag.",
      "annotations": {
        "readOnlyHint": false,
        "destructiveHint": false,
        "idempotentHint": false,
        "openWorldHint": false
      },
      "inputSchema": {
        "type": "object",
        "properties": {
          "cwd": {
            "type": "string",
            "description": "Initial working directory."
          },
          "cmd": {
            "type": "string",
            "description": "Optional command to run on startup."
          },
          "tag": {
            "type": "string",
            "description": "Optional semantic tag for stable addressing."
          }
        }
      }
    },
    {
      "name": "tinc_split_pane",
      "description": "Split an existing Tinc pane horizontally (h, default) or vertically (v), optionally assigning a semantic tag to the new pane.",
      "annotations": {
        "readOnlyHint": false,
        "destructiveHint": false,
        "idempotentHint": false,
        "openWorldHint": false
      },
      "inputSchema": {
        "type": "object",
        "properties": {
          "pane": {
            "type": "integer",
            "description": "Target pane id to split (defaults to $TINC_PANE or active pane)."
          },
          "target_tag": {
            "type": "string",
            "description": "Target pane semantic tag to split."
          },
          "direction": {
            "type": "string",
            "enum": ["h", "v"],
            "description": "Split direction: h (side-by-side) or v (top-bottom)."
          },
          "cwd": {
            "type": "string",
            "description": "Working directory for the new pane."
          },
          "cmd": {
            "type": "string",
            "description": "Optional command to run in the new pane."
          },
          "tag": {
            "type": "string",
            "description": "Optional semantic tag to assign to the newly created pane."
          }
        }
      }
    },
    {
      "name": "tinc_send",
      "description": "Send input text to a Tinc pane, with optional Enter key and atomic event-driven wait (refuses to send if target pane is already blocked).",
      "annotations": {
        "readOnlyHint": false,
        "destructiveHint": false,
        "idempotentHint": false,
        "openWorldHint": false
      },
      "inputSchema": {
        "type": "object",
        "required": ["text"],
        "properties": {
          "pane": {
            "type": "integer",
            "description": "Target pane id."
          },
          "tag": {
            "type": "string",
            "description": "Target pane semantic tag."
          },
          "text": {
            "type": "string",
            "description": "Text or command to send."
          },
          "enter": {
            "type": "boolean",
            "description": "Append Enter (CR) after text."
          },
          "wait": {
            "type": "string",
            "enum": ["done", "blocked", "error", "idle", "any"],
            "description": "Atomically wait for this condition after sending."
          },
          "timeout_ms": {
            "type": "integer",
            "description": "Wait timeout in milliseconds."
          }
        }
      }
    },
    {
      "name": "tinc_wait",
      "description": "Event-driven wait until one or multiple panes reach a status condition (no polling needed).",
      "annotations": {
        "readOnlyHint": true,
        "destructiveHint": false,
        "idempotentHint": true,
        "openWorldHint": false
      },
      "inputSchema": {
        "type": "object",
        "properties": {
          "pane": {
            "type": "integer",
            "description": "Single target pane id."
          },
          "panes": {
            "type": "array",
            "items": {
              "type": "integer"
            },
            "description": "Multiple target pane ids to wait on concurrently."
          },
          "tag": {
            "type": "string",
            "description": "Single target pane semantic tag."
          },
          "tags": {
            "type": "array",
            "items": {
              "type": "string"
            },
            "description": "Multiple target pane semantic tags to wait on concurrently."
          },
          "mode": {
            "type": "string",
            "enum": ["any", "all"],
            "description": "Multi-pane wait mode: any (first match) or all (all match)."
          },
          "until": {
            "type": "string",
            "enum": ["done", "blocked", "error", "idle", "any"],
            "description": "Target status condition (default: done)."
          },
          "timeout_ms": {
            "type": "integer",
            "description": "Wait timeout in milliseconds."
          }
        }
      }
    },
    {
      "name": "tinc_capture",
      "description": "Capture recent terminal output from a pane, or structured OSC 133 metadata/output of the last command.",
      "annotations": {
        "readOnlyHint": true,
        "destructiveHint": false,
        "idempotentHint": true,
        "openWorldHint": false
      },
      "inputSchema": {
        "type": "object",
        "properties": {
          "pane": {
            "type": "integer",
            "description": "Target pane id."
          },
          "tag": {
            "type": "string",
            "description": "Target pane semantic tag."
          },
          "lines": {
            "type": "integer",
            "description": "Number of recent lines to capture (default: 200)."
          },
          "last_command": {
            "type": "boolean",
            "description": "If true, return structured OSC 133 last command (command, cwd, exit_code, duration_ms, running, text)."
          }
        }
      }
    },
    {
      "name": "tinc_focus",
      "description": "Switch to and focus a specific Tinc pane by id or semantic tag.",
      "annotations": {
        "readOnlyHint": false,
        "destructiveHint": false,
        "idempotentHint": true,
        "openWorldHint": false
      },
      "inputSchema": {
        "type": "object",
        "properties": {
          "pane": {
            "type": "integer",
            "description": "Target pane id."
          },
          "tag": {
            "type": "string",
            "description": "Target pane semantic tag."
          }
        }
      }
    },
    {
      "name": "tinc_close",
      "description": "Programmatically close a Tinc pane by id or semantic tag without confirmation dialogs.",
      "annotations": {
        "readOnlyHint": false,
        "destructiveHint": true,
        "idempotentHint": false,
        "openWorldHint": false
      },
      "inputSchema": {
        "type": "object",
        "properties": {
          "pane": {
            "type": "integer",
            "description": "Target pane id."
          },
          "tag": {
            "type": "string",
            "description": "Target pane semantic tag."
          }
        }
      }
    },
    {
      "name": "tinc_tag",
      "description": "Set or clear a semantic tag on a Tinc pane (empty string clears the tag).",
      "annotations": {
        "readOnlyHint": false,
        "destructiveHint": false,
        "idempotentHint": true,
        "openWorldHint": false
      },
      "inputSchema": {
        "type": "object",
        "required": ["tag"],
        "properties": {
          "pane": {
            "type": "integer",
            "description": "Target pane id (defaults to $TINC_PANE or active pane)."
          },
          "tag": {
            "type": "string",
            "description": "Tag name to assign, or empty string to clear."
          }
        }
      }
    }
  ]
}"#;

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn tools_list_result_is_single_line_valid_json() {
        let compact = tools_list_result();
        assert!(!compact.contains('\n'));
        let parsed = Json::parse(compact).expect("tools/list result must be valid JSON");
        let tools = parsed
            .as_object()
            .and_then(|o| o.get("tools"))
            .and_then(Json::as_array)
            .expect("tools array");
        assert_eq!(tools.len(), 9);
        for tool in tools {
            let obj = tool.as_object().unwrap();
            let name = obj.get("name").and_then(Json::as_str).unwrap();
            let destructive = obj
                .get("annotations")
                .and_then(Json::as_object)
                .and_then(|a| a.get("destructiveHint"))
                .and_then(Json::as_bool)
                .unwrap();
            assert_eq!(destructive, name == "tinc_close", "tool {name}");
        }
    }
}
