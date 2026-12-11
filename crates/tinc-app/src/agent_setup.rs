//! 多 AI Coding Agent（Claude Code / Codex / Antigravity / OpenCode）的
//! Hooks、Skill 与 MCP 配置探测、生成与一键安装逻辑。
//!
//! 供 `tinc hooks`、`tinc skill`、`tinc mcp` CLI 子命令与设置页「集成」面板共用。

use std::path::{Path, PathBuf};

use crate::i18n::{is_en, tr};
use crate::ipc::json_string;

/// 支持自动集成的 AI Coding Agent 类型。
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum AgentKind {
    /// Anthropic Claude Code (`~/.claude/`).
    Claude,
    /// OpenAI Codex CLI (`~/.codex/`).
    Codex,
    /// Antigravity (`~/.gemini/`).
    Agy,
    /// OpenCode (`~/.config/opencode/`).
    OpenCode,
    /// GitHub Copilot CLI (`~/.copilot/`).
    Copilot,
    /// Cursor CLI (`~/.cursor/`).
    Cursor,
    /// Qwen Code (`~/.qwen/`).
    Qwen,
    /// Kimi CLI (`~/.kimi/`).
    Kimi,
    /// Aider (`~/.aider/`).
    Aider,
    /// Goose (`~/.config/goose/`).
    Goose,
    /// Amp (`~/.config/amp/`).
    Amp,
    /// Crush (`~/.config/crush/`).
    Crush,
    /// Factory Droid (`~/.factory/`).
    Droid,
    /// Cline CLI (`~/.cline/`).
    Cline,
    /// Kiro CLI (`~/.kiro/`).
    Kiro,
    /// OpenHands (`~/.openhands/`).
    OpenHands,
    /// dsh (`~/.dsh/`).
    Dsh,
    /// Pi Coding Agent (`~/.pi/`).
    Pi,
    /// Pig (`~/.pig/`).
    Pig,
}

impl AgentKind {
    /// 全部支持的 Agent（按设置页展示顺序）。
    pub const ALL: [AgentKind; 19] = [
        AgentKind::Claude,
        AgentKind::Codex,
        AgentKind::Agy,
        AgentKind::OpenCode,
        AgentKind::Copilot,
        AgentKind::Cursor,
        AgentKind::Qwen,
        AgentKind::Kimi,
        AgentKind::Aider,
        AgentKind::Goose,
        AgentKind::Amp,
        AgentKind::Crush,
        AgentKind::Droid,
        AgentKind::Cline,
        AgentKind::Kiro,
        AgentKind::OpenHands,
        AgentKind::Dsh,
        AgentKind::Pi,
        AgentKind::Pig,
    ];

    /// 界面展示名称。
    pub fn display_name(self) -> &'static str {
        match self {
            Self::Claude => "Claude Code",
            Self::Codex => "Codex CLI",
            Self::Agy => "Antigravity",
            Self::OpenCode => "OpenCode",
            Self::Copilot => "Copilot CLI",
            Self::Cursor => "Cursor CLI",
            Self::Qwen => "Qwen Code",
            Self::Kimi => "Kimi CLI",
            Self::Aider => "Aider",
            Self::Goose => "Goose",
            Self::Amp => "Amp",
            Self::Crush => "Crush",
            Self::Droid => "Factory Droid",
            Self::Cline => "Cline CLI",
            Self::Kiro => "Kiro CLI",
            Self::OpenHands => "OpenHands",
            Self::Dsh => "DeepSeek",
            Self::Pi => "Pi",
            Self::Pig => "Pig",
        }
    }

    /// 对应 CLI 参数短名（如 `--install-<cli_flag>`）。
    pub fn cli_flag(self) -> &'static str {
        match self {
            Self::Claude => "claude",
            Self::Codex => "codex",
            Self::Agy => "agy",
            Self::OpenCode => "opencode",
            Self::Copilot => "copilot",
            Self::Cursor => "cursor",
            Self::Qwen => "qwen",
            Self::Kimi => "kimi",
            Self::Aider => "aider",
            Self::Goose => "goose",
            Self::Amp => "amp",
            Self::Crush => "crush",
            Self::Droid => "droid",
            Self::Cline => "cline",
            Self::Kiro => "kiro",
            Self::OpenHands => "openhands",
            Self::Dsh => "dsh",
            Self::Pi => "pi",
            Self::Pig => "pig",
        }
    }

    /// 按 CLI 参数短名解析 `AgentKind`。
    pub fn from_cli_flag(flag: &str) -> Option<Self> {
        match flag {
            "deepseek" => return Some(Self::Dsh),
            "antigravity" | "gemini" => return Some(Self::Agy),
            _ => {}
        }
        Self::ALL.into_iter().find(|k| k.cli_flag() == flag)
    }

    /// 按进程名、OSC 7501 `app` 名称、展示名或常见别名解析 `AgentKind`（忽略大小写）。
    pub fn from_name(name: &str) -> Option<Self> {
        let s = name.trim();
        if s.is_empty() {
            return None;
        }
        if let Some(kind) = Self::ALL.into_iter().find(|k| {
            k.cli_flag().eq_ignore_ascii_case(s)
                || k.display_name().eq_ignore_ascii_case(s)
                || k.binary_names().iter().any(|b| b.eq_ignore_ascii_case(s))
        }) {
            return Some(kind);
        }
        match s.to_ascii_lowercase().as_str() {
            "claude-code" => Some(Self::Claude),
            "codex-cli" => Some(Self::Codex),
            "antigravity" | "gemini" | "gemini-cli" => Some(Self::Agy),
            "open-code" => Some(Self::OpenCode),
            "copilot-cli" => Some(Self::Copilot),
            "cursor-cli" => Some(Self::Cursor),
            "qwen-code" => Some(Self::Qwen),
            "kimi-cli" => Some(Self::Kimi),
            "factory" | "factory-droid" => Some(Self::Droid),
            "cline-cli" => Some(Self::Cline),
            "open-hands" => Some(Self::OpenHands),
            "deepseek" => Some(Self::Dsh),
            _ => None,
        }
    }

    /// 内嵌的单色 SVG 图标源码（位于 `crates/tinc-app/assets/agents/`）。
    pub fn svg_source(self) -> &'static str {
        match self {
            Self::Claude => include_str!("../assets/agents/claude.svg"),
            Self::Codex => include_str!("../assets/agents/codex.svg"),
            Self::Agy => include_str!("../assets/agents/agy.svg"),
            Self::OpenCode => include_str!("../assets/agents/opencode.svg"),
            Self::Copilot => include_str!("../assets/agents/copilot.svg"),
            Self::Cursor => include_str!("../assets/agents/cursor.svg"),
            Self::Qwen => include_str!("../assets/agents/qwen.svg"),
            Self::Kimi => include_str!("../assets/agents/kimi.svg"),
            Self::Aider => include_str!("../assets/agents/aider.svg"),
            Self::Goose => include_str!("../assets/agents/goose.svg"),
            Self::Amp => include_str!("../assets/agents/amp.svg"),
            Self::Crush => include_str!("../assets/agents/crush.svg"),
            Self::Droid => include_str!("../assets/agents/droid.svg"),
            Self::Cline => include_str!("../assets/agents/cline.svg"),
            Self::Kiro => include_str!("../assets/agents/kiro.svg"),
            Self::OpenHands => include_str!("../assets/agents/openhands.svg"),
            Self::Dsh => include_str!("../assets/agents/dsh.svg"),
            Self::Pi => include_str!("../assets/agents/pi.svg"),
            Self::Pig => include_str!("../assets/agents/pig.svg"),
        }
    }

    /// 是否支持 Hooks / Notify 状态桥接。
    pub fn supports_hooks(self) -> bool {
        matches!(self, Self::Claude | Self::Codex | Self::Agy)
    }

    /// 对应 CLI 可执行文件候选名称。
    pub fn binary_names(self) -> &'static [&'static str] {
        match self {
            Self::Claude => &["claude"],
            Self::Codex => &["codex"],
            Self::Agy => &["agy", "gemini"],
            Self::OpenCode => &["opencode"],
            Self::Copilot => &["copilot"],
            Self::Cursor => &["cursor-agent"],
            Self::Qwen => &["qwen"],
            Self::Kimi => &["kimi"],
            Self::Aider => &["aider"],
            Self::Goose => &["goose"],
            Self::Amp => &["amp"],
            Self::Crush => &["crush"],
            Self::Droid => &["droid"],
            Self::Cline => &["cline"],
            Self::Kiro => &["kiro-cli"],
            Self::OpenHands => &["openhands"],
            Self::Dsh => &["dsh"],
            Self::Pi => &["pi"],
            Self::Pig => &["pig"],
        }
    }

    /// 对应宿主配置根目录。
    pub fn config_dir(self, home: &Path) -> PathBuf {
        match self {
            Self::Claude => home.join(".claude"),
            Self::Codex => home.join(".codex"),
            Self::Agy => home.join(".gemini"),
            Self::OpenCode => home.join(".config").join("opencode"),
            Self::Copilot => home.join(".copilot"),
            Self::Cursor => home.join(".cursor"),
            Self::Qwen => home.join(".qwen"),
            Self::Kimi => home.join(".kimi"),
            Self::Aider => home.join(".aider"),
            Self::Goose => home.join(".config").join("goose"),
            Self::Amp => home.join(".config").join("amp"),
            Self::Crush => home.join(".config").join("crush"),
            Self::Droid => home.join(".factory"),
            Self::Cline => home.join(".cline"),
            Self::Kiro => home.join(".kiro"),
            Self::OpenHands => home.join(".openhands"),
            Self::Dsh => home.join(".dsh"),
            Self::Pi => home.join(".pi"),
            Self::Pig => home.join(".pig"),
        }
    }
}

/// 单个 Agent 在当前用户主目录中的集成状态。
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub struct AgentStatus {
    /// Skill 文档是否已写入。
    pub skill_installed: bool,
    /// Hooks / Notify 桥接是否已配置。
    pub hooks_installed: bool,
    /// 该 Agent 是否支持 Hooks / Notify。
    pub supports_hooks: bool,
}

impl AgentStatus {
    /// 是否已完成该 Agent 支持的全部集成项。
    pub fn is_complete(self) -> bool {
        if self.supports_hooks {
            self.skill_installed && self.hooks_installed
        } else {
            self.skill_installed
        }
    }

    /// 返回面向设置页展示的简短中文状态文案。
    pub fn summary(self) -> &'static str {
        match (self.supports_hooks, self.hooks_installed, self.skill_installed) {
            (true, true, true) => tr("已配置 Hooks & Skill", "Hooks & Skill configured"),
            (true, true, false) => tr("已配置 Hooks（未装 Skill）", "Hooks configured (Skill missing)"),
            (true, false, true) => tr("已安装 Skill（未配 Hooks）", "Skill installed (Hooks missing)"),
            (false, _, true) => tr("已安装 Skill", "Skill installed"),
            _ => tr("未配置", "Not configured"),
        }
    }
}

fn home_dir() -> Result<PathBuf, String> {
    std::env::var_os("HOME")
        .map(PathBuf::from)
        .ok_or_else(|| tr("未找到 HOME 环境变量", "HOME environment variable not set").to_owned())
}

/// 构造可执行文件搜索目录列表：合并当前 `PATH` 与 macOS GUI 进程默认缺失的常用安装目录。
fn search_path_dirs(home: Option<&Path>) -> Vec<PathBuf> {
    let mut dirs = Vec::new();
    let mut push_unique = |p: PathBuf| {
        if !p.as_os_str().is_empty() && !dirs.contains(&p) {
            dirs.push(p);
        }
    };
    if let Some(path_os) = std::env::var_os("PATH") {
        for dir in std::env::split_paths(&path_os) {
            push_unique(dir);
        }
    }
    push_unique(PathBuf::from("/opt/homebrew/bin"));
    push_unique(PathBuf::from("/usr/local/bin"));
    if let Some(home) = home {
        push_unique(home.join(".local").join("bin"));
        push_unique(home.join(".npm-global").join("bin"));
        push_unique(home.join(".volta").join("bin"));
        push_unique(home.join(".bun").join("bin"));
        push_unique(home.join(".cargo").join("bin"));
    }
    dirs
}

fn is_executable_file(path: &Path) -> bool {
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

/// 检测指定 Agent 是否已安装在本机（可执行文件存在 || 对应配置目录存在）。
pub fn is_agent_installed(kind: AgentKind) -> bool {
    let home = home_dir().ok();
    if let Some(ref h) = home
        && kind.config_dir(h).is_dir()
    {
        return true;
    }
    let dirs = search_path_dirs(home.as_deref());
    for dir in &dirs {
        for bin in kind.binary_names() {
            if is_executable_file(&dir.join(bin)) {
                return true;
            }
        }
    }
    false
}

fn hooks_dir(home: &Path) -> PathBuf {
    home.join(".config").join("tinc").join("hooks")
}

/// 返回指定 Agent 对应的 `SKILL.md` 安装路径。
pub fn skill_path(home: &Path, kind: AgentKind) -> PathBuf {
    match kind {
        AgentKind::Claude => home.join(".claude").join("skills").join("tinc").join("SKILL.md"),
        AgentKind::Codex => home.join(".codex").join("skills").join("tinc").join("SKILL.md"),
        AgentKind::Agy => home.join(".gemini").join("skills").join("tinc").join("SKILL.md"),
        AgentKind::OpenCode => home
            .join(".config")
            .join("opencode")
            .join("skills")
            .join("tinc")
            .join("SKILL.md"),
        AgentKind::Copilot => home.join(".copilot").join("skills").join("tinc").join("SKILL.md"),
        AgentKind::Cursor => home.join(".cursor").join("skills").join("tinc").join("SKILL.md"),
        AgentKind::Qwen => home.join(".qwen").join("skills").join("tinc").join("SKILL.md"),
        AgentKind::Kimi => home.join(".kimi").join("skills").join("tinc").join("SKILL.md"),
        AgentKind::Aider | AgentKind::Amp => {
            home.join(".agents").join("skills").join("tinc").join("SKILL.md")
        }
        AgentKind::Goose => home
            .join(".config")
            .join("agents")
            .join("skills")
            .join("tinc")
            .join("SKILL.md"),
        AgentKind::Crush => home.join(".crush").join("skills").join("tinc").join("SKILL.md"),
        AgentKind::Droid => home.join(".factory").join("skills").join("tinc").join("SKILL.md"),
        AgentKind::Cline => home.join(".cline").join("skills").join("tinc").join("SKILL.md"),
        AgentKind::Kiro => home.join(".kiro").join("skills").join("tinc").join("SKILL.md"),
        AgentKind::OpenHands => home
            .join(".openhands")
            .join("skills")
            .join("tinc")
            .join("SKILL.md"),
        AgentKind::Dsh => home.join(".dsh").join("skills").join("tinc").join("SKILL.md"),
        AgentKind::Pi => home
            .join(".pi")
            .join("agent")
            .join("skills")
            .join("tinc")
            .join("SKILL.md"),
        AgentKind::Pig => home
            .join(".pig")
            .join("agent")
            .join("skills")
            .join("tinc")
            .join("SKILL.md"),
    }
}

/// 返回指定 Agent 的 OSC 7501 桥接脚本路径与宿主配置文件路径。
fn hook_paths(home: &Path, kind: AgentKind) -> Option<(PathBuf, PathBuf, &'static str)> {
    let dir = hooks_dir(home);
    match kind {
        AgentKind::Claude => Some((
            dir.join("claude-osc7501.sh"),
            home.join(".claude").join("settings.json"),
            "claude-osc7501.sh",
        )),
        AgentKind::Codex => Some((
            dir.join("codex-osc7501.sh"),
            home.join(".codex").join("config.toml"),
            "codex-osc7501.sh",
        )),
        AgentKind::Agy => Some((
            dir.join("agy-osc7501.sh"),
            home.join(".gemini").join("settings.json"),
            "agy-osc7501.sh",
        )),
        _ => None,
    }
}

/// 探测单个 Agent 的集成状态。
pub fn detect_status(kind: AgentKind) -> AgentStatus {
    let supports_hooks = kind.supports_hooks();
    let Ok(home) = home_dir() else {
        return AgentStatus {
            skill_installed: false,
            hooks_installed: false,
            supports_hooks,
        };
    };
    let skill_installed = skill_path(&home, kind).is_file();
    let hooks_installed = hook_paths(&home, kind).is_some_and(|(script, config, marker)| {
        script.is_file()
            && std::fs::read_to_string(&config)
                .map(|s| s.contains(marker))
                .unwrap_or(false)
    });
    AgentStatus {
        skill_installed,
        hooks_installed,
        supports_hooks,
    }
}

/// 探测全部支持 Agent 的集成状态。
pub fn detect_all() -> Vec<(AgentKind, AgentStatus)> {
    AgentKind::ALL
        .into_iter()
        .map(|kind| (kind, detect_status(kind)))
        .collect()
}

/// 仅探测并返回本机已安装的 AI Agent 及其集成状态。
pub fn detect_installed_agents() -> Vec<(AgentKind, AgentStatus)> {
    AgentKind::ALL
        .into_iter()
        .filter(|&kind| is_agent_installed(kind))
        .map(|kind| (kind, detect_status(kind)))
        .collect()
}

/// 安装或更新指定 Agent 的 `SKILL.md`。
pub fn install_skill(kind: AgentKind) -> Result<String, String> {
    let home = home_dir()?;
    let target = skill_path(&home, kind);
    if let Some(parent) = target.parent() {
        std::fs::create_dir_all(parent).map_err(|e| if is_en() { format!("Failed to create directory: {e}") } else { format!("创建目录失败：{e}") })?;
    }
    std::fs::write(&target, SKILL_MD).map_err(|e| if is_en() { format!("Failed to write Skill: {e}") } else { format!("写入 Skill 失败：{e}") })?;
    Ok(if is_en() { format!("Installed {} Skill: {}", kind.display_name(), target.display()) } else { format!("已安装 {} Skill：{}", kind.display_name(), target.display()) })
}

/// 生成指定 Agent 的 Hooks / Notify 配置片段（不修改文件）。
pub fn hooks_snippet(kind: AgentKind) -> Result<(PathBuf, String), String> {
    let home = home_dir()?;
    let Some((script_path, _, _)) = hook_paths(&home, kind) else {
        return Err(if is_en() { format!("{} does not need a Hooks bridge script; install Skill directly", kind.display_name()) } else { format!("{} 暂无需 Hooks 桥接脚本，请直接安装 Skill", kind.display_name()) });
    };
    let script_str = script_path.to_string_lossy();
    let snippet = match kind {
        AgentKind::Claude => claude_hooks_json(&script_str),
        AgentKind::Codex => codex_notify_toml(&script_str),
        AgentKind::Agy => agy_hooks_json(&script_str),
        _ => String::new(),
    };
    Ok((script_path, snippet))
}

/// 安装指定 Agent 的 OSC 7501 Hooks / Notify 桥接脚本并安全合并配置。
pub fn install_hooks(kind: AgentKind) -> Result<String, String> {
    let home = home_dir()?;
    let Some((script_path, config_path, marker)) = hook_paths(&home, kind) else {
        return Err(if is_en() { format!("{} does not need a Hooks bridge script", kind.display_name()) } else { format!("{} 暂无需 Hooks 桥接脚本", kind.display_name()) });
    };
    if let Some(parent) = script_path.parent() {
        std::fs::create_dir_all(parent).map_err(|e| if is_en() { format!("Failed to create directory: {e}") } else { format!("创建目录失败：{e}") })?;
    }
    let script_body = match kind {
        AgentKind::Claude => CLAUDE_OSC7501_SH,
        AgentKind::Codex => CODEX_OSC7501_SH,
        AgentKind::Agy => AGY_OSC7501_SH,
        _ => return Err(tr("不支持的 Agent", "Unsupported Agent").to_owned()),
    };
    std::fs::write(&script_path, script_body).map_err(|e| if is_en() { format!("Failed to write bridge script: {e}") } else { format!("写入桥接脚本失败：{e}") })?;
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        let _ = std::fs::set_permissions(&script_path, std::fs::Permissions::from_mode(0o755));
    }

    if let Some(parent) = config_path.parent() {
        std::fs::create_dir_all(parent).map_err(|e| if is_en() { format!("Failed to create config directory: {e}") } else { format!("创建配置目录失败：{e}") })?;
    }

    let script_str = script_path.to_string_lossy().into_owned();
    match kind {
        AgentKind::Claude => {
            let snippet = claude_hooks_json(&script_str);
            merge_json_hooks(&config_path, &script_path, marker, &snippet)
        }
        AgentKind::Agy => {
            let snippet = agy_hooks_json(&script_str);
            merge_json_hooks(&config_path, &script_path, marker, &snippet)
        }
        AgentKind::Codex => {
            let snippet = codex_notify_toml(&script_str);
            merge_codex_toml(&config_path, &script_path, marker, &snippet)
        }
        _ => Ok(String::new()),
    }
}

/// 一键为指定 Agent 安装 Skill 与（若支持）Hooks 桥接。
pub fn install_all_for(kind: AgentKind) -> Result<String, String> {
    let skill_msg = install_skill(kind)?;
    if kind.supports_hooks() {
        let hooks_msg = install_hooks(kind)?;
        Ok(format!("{skill_msg}\n{hooks_msg}"))
    } else {
        Ok(skill_msg)
    }
}

fn merge_json_hooks(
    settings_path: &Path,
    script_path: &Path,
    marker: &str,
    snippet: &str,
) -> Result<String, String> {
    match std::fs::read_to_string(settings_path) {
        Ok(existing) => {
            if existing.contains(marker) {
                return Ok(if is_en() {
                    format!(
                        "Updated bridge script: {} (Tinc Hooks already present in {})",
                        script_path.display(),
                        settings_path.display()
                    )
                } else {
                    format!(
                        "已更新桥接脚本：{}（{} 中已存在 Tinc Hooks 配置）",
                        script_path.display(),
                        settings_path.display()
                    )
                });
            }
            if existing.contains("\"hooks\"") {
                return Ok(if is_en() {
                    format!(
                        "Wrote bridge script: {}. Custom hooks detected in {}; please merge manually to avoid overwriting:\n\n{snippet}",
                        script_path.display(),
                        settings_path.display()
                    )
                } else {
                    format!(
                        "已写入桥接脚本：{}。检测到 {} 已有自定义 hooks 字段，为避免覆盖请手动合并：\n\n{snippet}",
                        script_path.display(),
                        settings_path.display()
                    )
                });
            }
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
                std::fs::write(settings_path, merged).map_err(|e| {
                    if is_en() {
                        format!("Failed to write {}: {e}", settings_path.display())
                    } else {
                        format!("写入 {} 失败：{e}", settings_path.display())
                    }
                })?;
                return Ok(if is_en() {
                    format!(
                        "Installed bridge script {} and updated {}",
                        script_path.display(),
                        settings_path.display()
                    )
                } else {
                    format!(
                        "已安装桥接脚本 {} 并更新 {}",
                        script_path.display(),
                        settings_path.display()
                    )
                });
            }
            Ok(if is_en() {
                format!(
                    "Wrote bridge script: {}. Please add the following config to {} manually:\n\n{snippet}",
                    script_path.display(),
                    settings_path.display()
                )
            } else {
                format!(
                    "已写入桥接脚本：{}。请将以下配置手动加入 {}：\n\n{snippet}",
                    script_path.display(),
                    settings_path.display()
                )
            })
        }
        Err(_) => {
            std::fs::write(settings_path, format!("{snippet}\n")).map_err(|e| {
                if is_en() {
                    format!("Failed to create {}: {e}", settings_path.display())
                } else {
                    format!("创建 {} 失败：{e}", settings_path.display())
                }
            })?;
            Ok(if is_en() {
                format!(
                    "Installed bridge script {} and created {}",
                    script_path.display(),
                    settings_path.display()
                )
            } else {
                format!(
                    "已安装桥接脚本 {} 并创建 {}",
                    script_path.display(),
                    settings_path.display()
                )
            })
        }
    }
}

fn merge_codex_toml(
    config_path: &Path,
    script_path: &Path,
    marker: &str,
    snippet: &str,
) -> Result<String, String> {
    match std::fs::read_to_string(config_path) {
        Ok(existing) => {
            if existing.contains(marker) {
                return Ok(if is_en() {
                    format!(
                        "Updated bridge script: {} (Tinc notify already present in {})",
                        script_path.display(),
                        config_path.display()
                    )
                } else {
                    format!(
                        "已更新桥接脚本：{}（{} 中已存在 Tinc notify 配置）",
                        script_path.display(),
                        config_path.display()
                    )
                });
            }
            let has_notify = existing.lines().any(|line| {
                let t = line.trim_start();
                !t.starts_with('#') && (t.starts_with("notify ") || t.starts_with("notify="))
            });
            if has_notify {
                return Ok(if is_en() {
                    format!(
                        "Wrote bridge script: {}. Existing notify config detected in {}; please merge manually:\n\n{snippet}",
                        script_path.display(),
                        config_path.display()
                    )
                } else {
                    format!(
                        "已写入桥接脚本：{}。检测到 {} 已有 notify 配置，为避免覆盖请手动合并：\n\n{snippet}",
                        script_path.display(),
                        config_path.display()
                    )
                });
            }
            // TOML 顶层键需放在首个 `[section]` 之前，否则会落入最后一个 section。
            let merged = if let Some(sec_pos) = existing.find("\n[") {
                let (head, tail) = existing.split_at(sec_pos);
                format!("{head}\n{snippet}\n{tail}")
            } else if existing.trim_start().starts_with('[') {
                format!("{snippet}\n\n{existing}")
            } else {
                let sep = if existing.is_empty() || existing.ends_with('\n') {
                    ""
                } else {
                    "\n"
                };
                format!("{existing}{sep}{snippet}\n")
            };
            std::fs::write(config_path, merged).map_err(|e| {
                if is_en() {
                    format!("Failed to write {}: {e}", config_path.display())
                } else {
                    format!("写入 {} 失败：{e}", config_path.display())
                }
            })?;
            Ok(if is_en() {
                format!(
                    "Installed bridge script {} and updated {}",
                    script_path.display(),
                    config_path.display()
                )
            } else {
                format!(
                    "已安装桥接脚本 {} 并更新 {}",
                    script_path.display(),
                    config_path.display()
                )
            })
        }
        Err(_) => {
            std::fs::write(config_path, format!("{snippet}\n")).map_err(|e| {
                if is_en() {
                    format!("Failed to create {}: {e}", config_path.display())
                } else {
                    format!("创建 {} 失败：{e}", config_path.display())
                }
            })?;
            Ok(if is_en() {
                format!(
                    "Installed bridge script {} and created {}",
                    script_path.display(),
                    config_path.display()
                )
            } else {
                format!(
                    "已安装桥接脚本 {} 并创建 {}",
                    script_path.display(),
                    config_path.display()
                )
            })
        }
    }
}

/// 返回复制到剪贴板的标准 MCP JSON 配置片段（适用于 Claude Code / Antigravity / Cursor）。
pub fn mcp_json_snippet() -> &'static str {
    r#"{
  "mcpServers": {
    "tinc": {
      "command": "tinc",
      "args": ["mcp"]
    }
  }
}"#
}

/// 返回涵盖 Claude Code、Antigravity、Codex 的完整 MCP 接入说明。
pub fn mcp_full_config_doc() -> String {
    if is_en() {
        format!(
            "\
# Tinc Built-in MCP Server (stdio JSON-RPC 2.0)
# Prerequisite: install `tinc` to PATH via Settings -> Integrations -> Install tinc command (or use its absolute path)

## 1. Claude Code (one-line CLI setup)
claude mcp add tinc -- tinc mcp

## 2. Claude Code / Antigravity / Cursor (JSON config)
{}

## 3. Codex CLI (~/.codex/config.toml)
[mcp_servers.tinc]
command = \"tinc\"
args = [\"mcp\"]",
            mcp_json_snippet()
        )
    } else {
        format!(
            "\
# Tinc 内置 MCP Server（stdio JSON-RPC 2.0）
# 前提：已通过「设置 → 集成 → 安装 tinc 命令」将 tinc 安装到 PATH（或使用绝对路径）

## 1. Claude Code（命令行一键添加）
claude mcp add tinc -- tinc mcp

## 2. Claude Code / Antigravity / Cursor（JSON 配置）
{}

## 3. Codex CLI（~/.codex/config.toml）
[mcp_servers.tinc]
command = \"tinc\"
args = [\"mcp\"]",
            mcp_json_snippet()
        )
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

fn agy_hooks_json(script: &str) -> String {
    let q = |arg: &str| json_string(&format!("'{script}' {arg}"));
    format!(
        r#"{{
  "hooks": {{
    "BeforeAgent": [
      {{
        "hooks": [{{ "type": "command", "command": {} }}]
      }}
    ],
    "BeforeTool": [
      {{
        "hooks": [{{ "type": "command", "command": {} }}]
      }}
    ],
    "Notification": [
      {{
        "hooks": [{{ "type": "command", "command": {} }}]
      }}
    ],
    "AfterAgent": [
      {{
        "hooks": [{{ "type": "command", "command": {} }}]
      }}
    ]
  }}
}}"#,
        q("working"),
        q("working"),
        q("blocked"),
        q("done")
    )
}

fn codex_notify_toml(script: &str) -> String {
    format!("notify = [{}]", json_string(script))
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

const AGY_OSC7501_SH: &str = r#"#!/bin/sh
# Bridge Antigravity hooks to Tinc OSC 7501 program status.
[ "${TERM_PROGRAM:-}" = "tinc" ] || exit 0
[ -w /dev/tty ] || exit 0

case "${1:-}" in
  working)
    printf '\033]7501;state=working:app=Antigravity\033\\' > /dev/tty
    ;;
  blocked)
    printf '\033]7501;state=blocked:kind=permission:app=Antigravity\033\\' > /dev/tty
    ;;
  done)
    printf '\033]7501;state=done:app=Antigravity\033\\' > /dev/tty
    ;;
  clear)
    printf '\033]7501;state=clear\033\\' > /dev/tty
    ;;
esac
"#;

const CODEX_OSC7501_SH: &str = r#"#!/bin/sh
# Bridge Codex CLI notify callback to Tinc OSC 7501 program status.
[ "${TERM_PROGRAM:-}" = "tinc" ] || exit 0
[ -w /dev/tty ] || exit 0

payload="${1:-}"
case "$payload" in
  *approval*|*permission*|*input-required*)
    printf '\033]7501;state=blocked:kind=permission:app=Codex\033\\' > /dev/tty
    ;;
  *error*|*failed*)
    printf '\033]7501;state=error:app=Codex\033\\' > /dev/tty
    ;;
  *)
    printf '\033]7501;state=done:app=Codex\033\\' > /dev/tty
    ;;
esac
"#;

/// 内嵌的 Tinc Agent Skill 文档（供 `tinc skill` 输出及一键安装到各 Agent）。
pub const SKILL_MD: &str = r#"---
name: tinc
description: Control panes, run parallel tasks, wait for agent states, capture structured command output, and report OSC 7501 status inside the Tinc terminal.
---

# Tinc Terminal Control

When running inside Tinc (`TERM_PROGRAM=tinc`, `$TINC_SOCKET`, `$TINC_WINDOW`, `$TINC_PANE` are set), you can control Tinc panes via the `tinc` CLI or the built-in MCP server (`tinc mcp`):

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
- `tinc mcp [--print-config]` — Start the built-in stdio MCP server or print client MCP configuration snippets.
- `tinc hooks [--install-claude | --install-codex | --install-agy | --install-all]` — Install OSC 7501 status bridges for supported agents.
- `tinc skill [--install-claude | --install-codex | --install-agy | --install-opencode | --install-all]` — Install this Skill into supported agents.

## Reporting Program Status (OSC 7501)
Tinc natively renders OSC 7501 status indicators, progress bars, and macOS notifications:
- Working with progress: `printf '\e]7501;state=working:progress=45\e\\'`
- Waiting for user permission/question: `printf '\e]7501;state=blocked:kind=permission\e\\'`
- Finished: `printf '\e]7501;state=done\e\\'`
- Error: `printf '\e]7501;state=error\e\\'`
- Clear: `printf '\e]7501;state=clear\e\\'`
"#;
