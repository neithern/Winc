//! `tinc-app` 用的轻量 `winc-editor` 桩实现。

use std::path::Path;
use std::time::Duration;

/// 首次搜索时间片（毫秒）。
pub const FIRST_SEARCH_SLICE: Duration = Duration::from_millis(8);
/// 后续增量搜索时间片（毫秒）。
pub const SEARCH_SLICE: Duration = Duration::from_millis(8);

/// 文档编号占位类型。
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub struct DocumentId(pub u64);

/// 轻量文本查找器（供终端回滚查找使用）。
#[derive(Debug, Clone)]
pub struct TextSearch {
    query: String,
    case_sensitive: bool,
    whole_word: bool,
}

impl TextSearch {
    /// 构造文本查找器。
    ///
    /// # Errors
    ///
    /// 当前轻量实现不启用正则引擎，传入正则模式时返回错误说明。
    pub fn new(
        query: &str,
        case_sensitive: bool,
        whole_word: bool,
        regex: bool,
    ) -> Result<Self, &'static str> {
        if regex {
            return Err("regex not enabled in minimal stub");
        }
        Ok(Self {
            query: if case_sensitive {
                query.to_owned()
            } else {
                query.to_lowercase()
            },
            case_sensitive,
            whole_word,
        })
    }

    /// 返回 `haystack` 中所有匹配的字节范围。
    pub fn find_all(&self, haystack: &str) -> Vec<(usize, usize)> {
        if self.query.is_empty() {
            return Vec::new();
        }
        let lowered;
        let text = if self.case_sensitive {
            haystack
        } else {
            lowered = haystack.to_lowercase();
            &lowered
        };
        let mut out = Vec::new();
        let mut offset = 0;
        while let Some(pos) = text[offset..].find(&self.query) {
            let start = offset + pos;
            let end = start + self.query.len();
            let boundary_ok = !self.whole_word || {
                let before = text[..start].chars().next_back();
                let after = text[end..].chars().next();
                let is_word = |c: char| c.is_alphanumeric() || c == '_';
                before.is_none_or(|c| !is_word(c)) && after.is_none_or(|c| !is_word(c))
            };
            if boundary_ok {
                out.push((start, end));
            }
            offset = end.max(start + 1);
        }
        out
    }
}

/// 路径行列号解析工具。
pub mod goto {
    /// 文件中的目标位置（行号、列号从 1 起）。
    #[derive(Debug, Clone, Copy, PartialEq, Eq)]
    pub struct TargetPos {
        /// 行号（从 1 起）。
        pub line: u32,
        /// 列号（从 1 起）。
        pub col: Option<usize>,
    }

    /// 拆分 `path:line[:col]`。
    pub fn split_position(text: &str) -> (&str, Option<TargetPos>) {
        let mut parts = text.rsplitn(3, ':');
        let last = parts.next().unwrap_or("");
        let prev = parts.next();
        let rest = parts.next();
        if let (Some(line_str), Some(head)) = (prev, rest)
            && let (Ok(line), Ok(col)) = (line_str.parse::<u32>(), last.parse::<usize>())
            && line > 0
            && col > 0
        {
            return (head, Some(TargetPos { line, col: Some(col) }));
        }
        if let Some(head) = prev
            && let Ok(line) = last.parse::<u32>()
            && line > 0
        {
            return (head, Some(TargetPos { line, col: None }));
        }
        (text, None)
    }

    /// 解析 `#L42`、`#L42C5`、`#42` 形式的行号锚点。
    pub fn parse_anchor(fragment: &str) -> Option<TargetPos> {
        let s = fragment.strip_prefix('L').unwrap_or(fragment);
        let (line_s, col_s) = match s.split_once('C') {
            Some((l, c)) => (l, Some(c)),
            None => (s, None),
        };
        let line = line_s.parse::<u32>().ok().filter(|&n| n > 0)?;
        let col = col_s.and_then(|c| c.parse::<usize>().ok().filter(|&n| n > 0));
        Some(TargetPos { line, col })
    }
}

/// Windows WSL 路径占位模块。
pub mod wsl {
    use std::path::{Path, PathBuf};

    /// WSL 路径定位结果。
    #[derive(Debug, Clone, PartialEq, Eq)]
    pub struct Place {
        /// 发行版名称。
        pub distro: String,
        /// 发行版内路径。
        pub path: String,
    }

    /// 识别 WSL 路径；纯本地模式暂返回 `None`。
    pub fn locate(_path: &Path) -> Option<Place> {
        None
    }

    /// 将终端路径换算为宿主路径。
    pub fn from_terminal(_root: &Path, path: PathBuf) -> PathBuf {
        path
    }
}

/// 后台任务轻量封装。
pub mod background {
    /// 在独立后台线程执行阻塞任务。
    pub fn spawn_blocking(job: impl FnOnce() + Send + 'static) {
        let _ = std::thread::spawn(job);
    }
}

/// 返回路径用于展示的文件名。
pub fn display_name(path: &Path) -> std::borrow::Cow<'_, str> {
    path.file_name()
        .map(|n| n.to_string_lossy())
        .unwrap_or_else(|| path.to_string_lossy())
}
