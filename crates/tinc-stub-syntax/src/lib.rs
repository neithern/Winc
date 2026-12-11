//! `tinc-app` 用的轻量 `winc-syntax` 桩实现。

/// 语法标记种类（与 `winc-app/src/theme.rs` 保持签名一致）。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum TokenKind {
    /// 正文。
    Text,
    /// 关键字。
    Keyword,
    /// 内建类型与函数。
    Builtin,
    /// 字符串。
    String,
    /// 数字。
    Number,
    /// 注释。
    Comment,
    /// 函数。
    Function,
    /// 装饰器与注解。
    Decorator,
    /// 属性名。
    Property,
    /// 插值起止符。
    Interpolation,
    /// 变量。
    Variable,
    /// 类型。
    Type,
    /// 转义。
    Escape,
    /// 标签。
    Tag,
    /// 属性。
    Attribute,
    /// 标题。
    Heading,
    /// 强调。
    Emphasis,
    /// 加粗。
    Strong,
    /// 链接。
    Link,
    /// 新增。
    Inserted,
    /// 删除。
    Deleted,
    /// 警告。
    Warning,
    /// 分隔符。
    Separator,
}

/// 语言描述占位结构。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Language {
    /// 语言标识符。
    pub id: &'static str,
    /// 常见文件扩展名列表。
    pub extensions: &'static [&'static str],
}

static PLAIN: Language = Language {
    id: "plain",
    extensions: &[],
};
static PYTHON: Language = Language {
    id: "python",
    extensions: &["py"],
};
static ZIG: Language = Language {
    id: "zig",
    extensions: &["zig"],
};
static TERRAFORM: Language = Language {
    id: "terraform",
    extensions: &["tf"],
};
static PHP: Language = Language {
    id: "php",
    extensions: &["php"],
};
static TSV: Language = Language {
    id: "tsv",
    extensions: &["tsv"],
};
static MARKDOWN: Language = Language {
    id: "markdown",
    extensions: &["md"],
};

impl Language {
    /// 按给定文件名主干拼出代表文件名。
    pub fn file_name(&self, stem: &str) -> Option<String> {
        let ext = self.extensions.first()?;
        Some(format!("{stem}.{ext}"))
    }
}

/// 按文件名识别语言；纯终端模式下仅保留少量别名后缀映射以兼容主题图标回退逻辑。
pub fn detect(name: &str) -> &'static Language {
    let ext = name
        .rsplit_once('.')
        .map_or("", |(_, e)| e)
        .to_ascii_lowercase();
    match ext.as_str() {
        "bzl" | "star" | "pyi" => &PYTHON,
        "zon" => &ZIG,
        "tftest" | "tfvars" => &TERRAFORM,
        "php5" | "phtml" => &PHP,
        "tab" => &TSV,
        "mkd" | "mkdn" => &MARKDOWN,
        _ => &PLAIN,
    }
}
