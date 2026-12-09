//! 旁路高清图片预览浮层状态与解码缓存（供 `tinc preview` 与 `⌘+点击` 本地图片路径使用）。

use std::path::{Path, PathBuf};

use cpui_render::Rect;

/// 支持的图片文件扩展名（小写）。
pub const IMAGE_EXTS: &[&str] = &[
    "png", "jpg", "jpeg", "webp", "gif", "heic", "heif", "tif", "tiff", "bmp", "ico",
];

/// 判断文件路径扩展名是否属于常见图片格式。
pub fn is_image_path(path: &Path) -> bool {
    let Some(ext) = path.extension().and_then(|e| e.to_str()) else {
        return false;
    };
    IMAGE_EXTS.iter().any(|&e| ext.eq_ignore_ascii_case(e))
}

/// 解码并缩放后的直通 RGBA8 图片帧。
#[derive(Debug, Clone)]
pub struct DecodedImage {
    /// 缩放后的物理像素宽度。
    pub width: u32,
    /// 缩放后的物理像素高度。
    pub height: u32,
    /// 图片原始像素宽度。
    pub orig_width: u32,
    /// 图片原始像素高度。
    pub orig_height: u32,
    /// 直通 RGBA8 像素数据（长度 `width * height * 4`）。
    pub rgba: Vec<u8>,
}

/// 预览浮层可点击命中区域。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum PreviewHit {
    /// 关闭按钮。
    Close,
    /// 上一张图片。
    Prev,
    /// 下一张图片。
    Next,
    /// 缩小。
    ZoomOut,
    /// 重置缩放（适应画布）。
    ZoomReset,
    /// 放大。
    ZoomIn,
    /// 复制图片到剪贴板。
    CopyImage,
    /// 在访达中显示。
    RevealFinder,
    /// 画布区域（用于拖动平移）。
    Canvas,
    /// 卡片主体（吞掉点击避免误关闭）。
    Card,
    /// 卡片外遮罩（点击关闭）。
    Backdrop,
}

#[derive(Debug)]
struct CachedFrame {
    index: usize,
    max_w: u32,
    max_h: u32,
    image: DecodedImage,
}

/// 高清图片预览 Lightbox 浮层状态。
#[derive(Debug)]
pub struct PreviewUi {
    /// 待预览的本地图片路径列表。
    pub paths: Vec<PathBuf>,
    /// 当前展示的图片下标。
    pub index: usize,
    /// 可选自定义标题（通过 `tinc preview --title` 传入）。
    pub title: Option<String>,
    /// 相对适应窗口尺寸的缩放倍率（`1.0` 为适应画布，范围 `0.25..=8.0`）。
    pub zoom: f32,
    /// 画布拖动平移偏移（逻辑像素）。
    pub pan: (f32, f32),
    /// 是否正在拖动画布平移。
    pub dragging: bool,
    /// 按下拖动时的鼠标位置。
    pub drag_origin: (f32, f32),
    /// 按下拖动时的初始平移量。
    pub pan_origin: (f32, f32),
    /// 当前鼠标悬停的控件。
    pub hover: Option<PreviewHit>,
    /// 本帧绘制记录的命中区域（按优先级从高到低）。
    pub hits: Vec<(Rect, PreviewHit)>,
    /// 是否刚复制图片成功（用于顶栏按钮反馈）。
    pub copied: bool,
    /// 最近一次解码失败的错误信息。
    pub error: Option<String>,
    cache: Option<CachedFrame>,
}

impl PreviewUi {
    /// 创建新的图片预览浮层状态。
    pub fn new(paths: Vec<PathBuf>, title: Option<String>) -> Self {
        Self {
            paths,
            index: 0,
            title,
            zoom: 1.0,
            pan: (0.0, 0.0),
            dragging: false,
            drag_origin: (0.0, 0.0),
            pan_origin: (0.0, 0.0),
            hover: None,
            hits: Vec::new(),
            copied: false,
            error: None,
            cache: None,
        }
    }

    /// 返回当前图片路径。
    pub fn current_path(&self) -> Option<&Path> {
        self.paths.get(self.index).map(PathBuf::as_path)
    }

    /// 返回顶栏展示的标题（优先自定义标题，否则取当前文件名）。
    pub fn display_title(&self) -> String {
        if let Some(title) = self.title.as_deref().filter(|s| !s.is_empty()) {
            return title.to_owned();
        }
        self.current_path()
            .and_then(|p| p.file_name())
            .map(|n| n.to_string_lossy().into_owned())
            .unwrap_or_else(|| "图片预览".to_owned())
    }

    /// 返回当前已缓存图片的原始分辨率（若已解码）。
    pub fn original_dimensions(&self) -> Option<(u32, u32)> {
        let cached = self.cache.as_ref().filter(|c| c.index == self.index)?;
        Some((cached.image.orig_width, cached.image.orig_height))
    }

    /// 命中测试。
    pub fn hit_at(&self, x: f32, y: f32) -> Option<PreviewHit> {
        self.hits
            .iter()
            .find(|(r, _)| r.contains(x, y))
            .map(|&(_, hit)| hit)
    }

    /// 切换上一张或下一张图片。
    pub fn step(&mut self, delta: isize) {
        let len = self.paths.len();
        if len <= 1 {
            return;
        }
        let next = ((self.index as isize + delta).rem_euclid(len as isize)) as usize;
        if next != self.index {
            self.index = next;
            self.zoom = 1.0;
            self.pan = (0.0, 0.0);
            self.dragging = false;
            self.copied = false;
            self.error = None;
            self.cache = None;
        }
    }

    /// 按倍率缩放。
    pub fn zoom_by(&mut self, factor: f32) {
        self.set_zoom(self.zoom * factor);
    }

    /// 设置缩放倍率（自动钳位到 `0.25..=8.0`）。
    pub fn set_zoom(&mut self, next: f32) {
        let clamped = next.clamp(0.25, 8.0);
        self.zoom = if (clamped - 1.0).abs() < 0.03 {
            1.0
        } else {
            clamped
        };
        if self.zoom <= 1.0 {
            self.pan = (0.0, 0.0);
        }
    }

    /// 重置缩放与平移。
    pub fn reset_view(&mut self) {
        self.zoom = 1.0;
        self.pan = (0.0, 0.0);
        self.dragging = false;
    }

    /// 确保当前图片已解码到目标物理像素边界内，命中缓存时直接复用。
    pub fn ensure_decoded(&mut self, max_w: u32, max_h: u32) -> Option<&DecodedImage> {
        let max_w = max_w.clamp(1, 4096);
        let max_h = max_h.clamp(1, 4096);
        let hit_cache = self
            .cache
            .as_ref()
            .is_some_and(|c| c.index == self.index && c.max_w == max_w && c.max_h == max_h);
        if !hit_cache {
            let Some(path) = self.paths.get(self.index) else {
                self.error = Some("没有可预览的图片".to_owned());
                return None;
            };
            match decode_platform_image(path, max_w, max_h) {
                Ok(image) => {
                    self.error = None;
                    self.cache = Some(CachedFrame {
                        index: self.index,
                        max_w,
                        max_h,
                        image,
                    });
                }
                Err(err) => {
                    self.error = Some(err);
                    self.cache = None;
                    return None;
                }
            }
        }
        self.cache.as_ref().map(|c| &c.image)
    }

    /// 将当前图片复制到系统剪贴板。
    pub fn copy_to_clipboard(&mut self) -> bool {
        let Some(path) = self.current_path() else {
            return false;
        };
        #[cfg(target_os = "macos")]
        let ok = crate::macos::copy_image_to_clipboard(path);
        #[cfg(not(target_os = "macos"))]
        let ok = {
            let _ = path;
            false
        };
        if ok {
            self.copied = true;
        }
        ok
    }

    /// 在系统文件管理器（macOS 访达）中定位当前图片文件。
    pub fn reveal_in_finder(&self) {
        let Some(path) = self.current_path() else {
            return;
        };
        #[cfg(target_os = "macos")]
        let _ = std::process::Command::new("open")
            .arg("-R")
            .arg(path)
            .spawn();
        #[cfg(not(target_os = "macos"))]
        if let Some(parent) = path.parent() {
            let _ = std::process::Command::new("xdg-open").arg(parent).spawn();
        }
    }
}

fn decode_platform_image(path: &Path, max_w: u32, max_h: u32) -> Result<DecodedImage, String> {
    #[cfg(target_os = "macos")]
    {
        crate::macos::decode_image_rgba(path, max_w, max_h)
    }
    #[cfg(not(target_os = "macos"))]
    {
        let _ = (path, max_w, max_h);
        Err("当前平台暂不支持内置图片预览解码".to_owned())
    }
}
