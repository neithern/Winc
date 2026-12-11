//! 终端会话核心子模块（复用 `winc-app/src/app/terminal/{tab,cursor,locate}.rs`）。

/// 直接零拷贝挂载 `winc-app` 的终端光标形状与闪烁规则。
#[path = "../../../winc-app/src/app/terminal/cursor.rs"]
pub(crate) mod cursor;

/// 直接零拷贝挂载 `winc-app` 的终端输出网址与位置识别模块。
#[path = "../../../winc-app/src/app/terminal/locate.rs"]
#[allow(dead_code)]
pub(crate) mod locate;

/// 直接零拷贝挂载 `winc-app` 的终端标签状态与选区/回滚/命令块/拆分数据结构。
#[path = "../../../winc-app/src/app/terminal/tab.rs"]
#[allow(dead_code)]
pub(crate) mod tab;

/// 运行配置占位模块（满足 `tab.rs` 的字段签名，纯本地终端模式不使用）。
#[allow(dead_code)]
pub(crate) mod run {
    /// 运行配置占位结构。
    #[derive(Debug, Clone)]
    pub(crate) struct RunConfig {
        /// 配置名称。
        pub(crate) name: String,
    }

    /// 运行条目占位结构。
    #[derive(Debug, Clone)]
    pub(crate) struct RunEntry {
        /// 对应配置。
        pub(crate) config: RunConfig,
    }
}

pub(crate) use tab::{
    Point, SETTLE, Selection, TabEnd, TabMark, TermSplit, TermTab, Unit, ViewRow, cells_text,
    col_at, logical_text,
};

/// 标签最窄宽度（逻辑像素，对齐 `winc-app/src/app/terminal/strip.rs`）。
pub(crate) const TAB_MIN: f32 = 120.0;
/// 标签最宽宽度（逻辑像素）。
pub(crate) const TAB_MAX: f32 = 220.0;
/// 标签多、窗口窄时一起变窄的最小宽度（逻辑像素）。
pub(crate) const TAB_SQUEEZED: f32 = 72.0;
/// 横向标签之间的间距（逻辑像素）。
pub(crate) const TAB_GAP: f32 = 4.0;
/// 命令块色带离窗格左边的距离（逻辑像素）。
pub(crate) const BAND_X: f32 = 5.0;
/// 命令块色带宽度（逻辑像素，对齐 Winc `MARK_W`）。
pub(crate) const MARK_W: f32 = 2.0;
/// 查找条显示三个选项开关（`Aa`/`ab`/`.*`）所需的最小宽度（逻辑像素）。
pub(crate) const FIND_OPTIONS_MIN: f32 = 260.0;

/// 取出 `tabs` 中第 `index` 个标签的全部拆分终端（按排列顺序）以及前台终端位置。
pub(crate) fn take_group(tabs: &mut Vec<TermTab>, index: usize) -> (Vec<TermTab>, usize) {
    let mut focused = tabs.remove(index);
    match focused.split.take() {
        None => (vec![focused], 0),
        Some(split) => {
            let TermSplit { mut others, at } = *split;
            others.insert(at, focused);
            (others, at)
        }
    }
}

/// 将拆分终端 `all` 放回 `tabs` 的第 `index` 个标签，第 `at` 个设为前台。
pub(crate) fn put_group(tabs: &mut Vec<TermTab>, index: usize, mut all: Vec<TermTab>, at: usize) {
    let at = at.min(all.len().saturating_sub(1));
    let mut focused = all.remove(at);
    if !all.is_empty() {
        focused.split = Some(Box::new(TermSplit { others: all, at }));
    }
    tabs.insert(index, focused);
}

/// 将拆分出的终端 `tab` 插入 `tabs[index]` 的前台终端之后并设为前台。
pub(crate) fn insert_pane(tabs: &mut Vec<TermTab>, index: usize, tab: TermTab) {
    let (mut all, at) = take_group(tabs, index);
    all.insert(at + 1, tab);
    for pane in &mut all {
        pane.share = 1.0;
    }
    put_group(tabs, index, all, at + 1);
}

/// 命令运行时长格式化（对齐 `winc-app/src/app/terminal/blocks.rs::format_duration`）。
pub(crate) fn format_duration(ms: u32) -> String {
    let secs = ms / 1000;
    if secs < 60 {
        format!("{:.1} s", ms as f64 / 1000.0)
    } else if secs < 3600 {
        format!("{} min {} s", secs / 60, secs % 60)
    } else {
        format!("{} h {} min", secs / 3600, (secs % 3600) / 60)
    }
}

/// 按名字需要的宽度 `names`（含内边距）排出放进 `room` 的各标签宽度
/// （对齐 `winc-app/src/app/terminal/strip.rs::fit_named_tabs`）。
pub(crate) fn fit_named_tabs(names: &[f32], room: f32) -> Vec<f32> {
    let names: Vec<f32> = names
        .iter()
        .map(|&w| w.clamp(TAB_SQUEEZED, TAB_MAX))
        .collect();
    let wanted: Vec<f32> = names.iter().map(|&w| w.max(TAB_MIN)).collect();
    let gaps = TAB_GAP * names.len().saturating_sub(1) as f32;
    let spare = room - gaps - names.iter().sum::<f32>();
    if spare <= 0.0 {
        let mut widths = names;
        fit_tabs(&mut widths, room);
        return widths;
    }
    let blanks: Vec<f32> = wanted.iter().zip(&names).map(|(w, n)| w - n).collect();
    let limit = shared_limit(&blanks, spare);
    names
        .iter()
        .zip(&blanks)
        .map(|(name, blank)| (name + blank.min(limit)).floor())
        .collect()
}

/// 标签加起来放不下 `room` 时一起变窄，最窄到 [`TAB_SQUEEZED`]。
pub(crate) fn fit_tabs(widths: &mut [f32], room: f32) {
    let gaps = TAB_GAP * widths.len().saturating_sub(1) as f32;
    let room = room - gaps;
    if widths.iter().sum::<f32>() <= room {
        return;
    }
    let cap = shared_limit(widths, room);
    for w in widths {
        *w = w.min(cap).max(TAB_SQUEEZED).floor();
    }
}

fn shared_limit(values: &[f32], room: f32) -> f32 {
    let mut cap = room / values.len().max(1) as f32;
    loop {
        let narrow = values.iter().filter(|&&w| w < cap);
        let (sum, count) = narrow.fold((0.0, 0), |(s, n), w| (s + w, n + 1));
        let next = (room - sum) / (values.len() - count).max(1) as f32;
        if next <= cap || count == values.len() {
            return cap;
        }
        cap = next;
    }
}

/// 暴露 `TermTab::char_boundary` 供 `app.rs` 在鼠标拖选时按宽字符边界取列。
pub(crate) fn char_boundary(tab: &TermTab, line: u64, at: f32) -> usize {
    tab.char_boundary(line, at)
}

/// 下拉菜单中可选的一个本地 Shell。
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct ShellChoice {
    /// 展示名称（如 `zsh`、`fish`）。
    pub name: String,
    /// 可执行文件路径。
    pub program: String,
    /// 启动参数。
    pub args: Vec<String>,
}

/// 将用户配置的 `terminal.shell` 字符串拆分为 `(程序, 参数列表)`（支持单双引号与反斜杠转义）。
pub(crate) fn command_words(command: &str) -> Option<(String, Vec<String>)> {
    let mut words = Vec::new();
    let mut word = String::new();
    let mut quote: Option<char> = None;
    let mut chars = command.chars();
    while let Some(c) = chars.next() {
        match quote {
            Some(q) if c == q => quote = None,
            Some('"') if c == '\\' => {
                if let Some(next) = chars.next() {
                    word.push(next);
                }
            }
            Some(_) => word.push(c),
            None if c.is_whitespace() => {
                if !word.is_empty() {
                    words.push(std::mem::take(&mut word));
                }
            }
            None if matches!(c, '\'' | '"') => quote = Some(c),
            None if c == '\\' => {
                if let Some(next) = chars.next() {
                    word.push(next);
                }
            }
            None => word.push(c),
        }
    }
    if !word.is_empty() {
        words.push(word);
    }
    let mut iter = words.into_iter();
    Some((iter.next()?, iter.collect()))
}

/// 从程序路径中提取用于展示的短名称。
pub(crate) fn program_name(program: &str) -> String {
    std::path::Path::new(program)
        .file_name()
        .and_then(|s| s.to_str())
        .unwrap_or(program)
        .to_owned()
}

/// 探测本机可用的 Shell 列表（优先 `$SHELL`，其次 `/etc/shells` 与常见路径）。
pub(crate) fn detect_local_shells() -> Vec<ShellChoice> {
    use std::path::Path;
    let mut seen = Vec::<String>::new();
    let mut out = Vec::new();
    let mut push = |path: &str| {
        let trimmed = path.trim();
        if trimmed.is_empty() || trimmed.starts_with('#') {
            return;
        }
        let p = Path::new(trimmed);
        if !p.is_file() {
            return;
        }
        let canonical = std::fs::canonicalize(p)
            .ok()
            .and_then(|c| c.to_str().map(str::to_owned))
            .unwrap_or_else(|| trimmed.to_owned());
        if seen.iter().any(|s| s == &canonical) {
            return;
        }
        seen.push(canonical);
        out.push(ShellChoice {
            name: program_name(trimmed),
            program: trimmed.to_owned(),
            args: Vec::new(),
        });
    };
    if let Ok(shell) = std::env::var("SHELL") {
        push(&shell);
    }
    if let Ok(content) = std::fs::read_to_string("/etc/shells") {
        for line in content.lines() {
            push(line);
        }
    }
    for dir in ["/opt/homebrew/bin", "/usr/local/bin", "/usr/bin", "/bin"] {
        for bin in ["zsh", "bash", "fish", "nu", "pwsh"] {
            push(&format!("{dir}/{bin}"));
        }
    }
    out
}
