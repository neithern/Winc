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

impl Language {
    /// 按给定文件名主干拼出代表文件名。
    pub fn file_name(&self, _stem: &str) -> Option<String> {
        None
    }
}

/// 按文件名识别语言；纯终端模式下统一返回纯文本。
pub fn detect(_name: &str) -> &'static Language {
    &PLAIN
}
