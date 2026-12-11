//! `tinc-app` 用的轻量 `winc-backend` 桩实现（纯本地模式）。

use std::borrow::Cow;
use std::path::{Path, PathBuf};

/// 远端主机标识占位类型。
#[derive(Debug, Clone, PartialEq, Eq, Hash)]
pub struct Target(String);

impl Target {
    /// 返回主机文本。
    pub fn as_str(&self) -> &str {
        &self.0
    }

    /// 返回主机名。
    pub fn host(&self) -> Cow<'_, str> {
        Cow::Borrowed(&self.0)
    }

    /// 返回端口号。
    pub fn port(&self) -> Option<u16> {
        None
    }
}

/// 远端路径定位结果占位类型。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Location {
    /// 目标主机。
    pub target: Target,
    /// 远端路径字节。
    pub path: Vec<u8>,
}

/// 路径是否属于远端主机；纯本地模式恒为 `false`。
pub fn is_remote(_path: &Path) -> bool {
    false
}

/// 解析远端虚拟路径；纯本地模式恒为 `None`。
pub fn locate(_path: &Path) -> Option<Location> {
    None
}

/// 文本是否指向其他网络主机；纯本地模式恒为 `false`。
pub fn names_host(_text: &str) -> bool {
    false
}

/// 把路径转换为适合展示的本地文本。
pub fn native_lossy(path: &Path) -> Cow<'_, str> {
    path.to_string_lossy()
}

/// 拼接目录与子路径。
pub fn join(dir: &Path, child: &str) -> PathBuf {
    dir.join(child)
}

/// 构造远端虚拟路径占位函数。
pub fn virtual_path(_target: &Target, path: &[u8]) -> PathBuf {
    PathBuf::from(String::from_utf8_lossy(path).into_owned())
}

/// 纯本地文件系统薄封装。
pub mod fs {
    use std::io;
    use std::path::Path;

    /// 路径是否为目录。
    pub fn is_dir(path: &Path) -> bool {
        path.is_dir()
    }

    /// 路径是否为普通文件。
    pub fn is_file(path: &Path) -> bool {
        path.is_file()
    }

    /// 路径是否存在。
    pub fn exists(path: &Path) -> bool {
        path.exists()
    }

    /// 读取文件内容。
    ///
    /// # Errors
    ///
    /// 文件无法读取时返回底层 IO 错误。
    pub fn read(path: &Path) -> io::Result<Vec<u8>> {
        std::fs::read(path)
    }

    /// 以 UTF-8 文本形式读取文件内容。
    ///
    /// # Errors
    ///
    /// 文件无法读取或内容不是有效 UTF-8 时返回底层 IO 错误。
    pub fn read_to_string(path: &Path) -> io::Result<String> {
        std::fs::read_to_string(path)
    }
}

/// 远端连接占位模块。
pub mod remote {
    use super::Target;

    /// 远端主机类型占位枚举。
    #[derive(Debug, Clone, Copy, PartialEq, Eq)]
    pub enum Host {
        /// Unix 主机。
        Unix,
    }

    impl Host {
        /// 是否为 Windows 主机。
        pub fn is_windows(self) -> bool {
            false
        }
    }

    /// 返回远端主机类型；纯本地模式恒为 `None`。
    pub fn host(_target: &Target) -> Option<Host> {
        None
    }

    /// 返回连接是否存活；纯本地模式恒为 `false`。
    pub fn is_connected(_target: &Target) -> bool {
        false
    }

    /// 返回可复用的 SSH 连接参数；纯本地模式恒为 `None`。
    pub fn shared(_target: &Target) -> Option<Vec<String>> {
        None
    }

    /// 返回指定密钥路径；纯本地模式恒为 `None`。
    pub fn identity(_target: &Target) -> Option<String> {
        None
    }

    /// 停止全部端口转发（纯本地模式无操作）。
    pub fn stop_port_forwards() {}
}
