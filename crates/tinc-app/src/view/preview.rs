//! 旁路高清图片预览 Lightbox 浮层绘制。

use cpui_render::{Font, Frame, Rect};

use super::*;
use crate::app::App;
use crate::app::preview::PreviewHit;
use crate::icons::{self, Direction};
use crate::theme::{BUTTON, RADIUS_CARD, RADIUS_ROW};

const HEADER_H: f32 = 44.0;
const CARD_MARGIN: f32 = 32.0;
const CANVAS_PAD: f32 = 12.0;

/// 绘制高清图片预览浮层（当 `app.preview` 为 `Some` 时调用）。
pub(super) fn draw(app: &mut App, frame: &mut Frame<'_>) {
    let Some(mut preview) = app.preview.take() else {
        return;
    };
    preview.hits.clear();

    let palette = std::sync::Arc::clone(&app.palette);
    let p = &*palette;
    let full = Rect::new(0.0, 0.0, app.window_size.0, app.window_size.1);
    frame.rect(full, p.scrim_strong);

    let card_w = (app.window_size.0 - CARD_MARGIN * 2.0).clamp(480.0, 1140.0);
    let card_h = (app.window_size.1 - CARD_MARGIN * 2.0).clamp(360.0, 840.0);
    let card = Rect::new(
        ((app.window_size.0 - card_w) / 2.0).round(),
        ((app.window_size.1 - card_h) / 2.0).round(),
        card_w,
        card_h,
    );
    draw_card_frame(frame, p, card, RADIUS_CARD);
    frame.rounded(card, RADIUS_CARD, p.editor_bg);

    // 顶部工具栏与底部分隔线。
    let header = Rect::new(card.x, card.y, card.w, HEADER_H);
    frame.rect_clipped(
        Rect::new(card.x, header.bottom() - 1.0, card.w, 1.0),
        0.0,
        p.separator,
        card,
    );

    // 右侧按钮组（从右向左排布）。
    let cy = header.y + (header.h - BUTTON) / 2.0;
    let mut right = header.right() - 12.0;

    // 1. 关闭按钮。
    let close_rect = Rect::new(right - BUTTON, cy, BUTTON, BUTTON);
    draw_button(
        frame,
        p,
        close_rect,
        header,
        preview.hover == Some(PreviewHit::Close),
        false,
    );
    icons::close(frame, center(close_rect), 7.0, p.text_muted, close_rect);
    preview.hits.push((close_rect, PreviewHit::Close));
    right = close_rect.x - 8.0;

    // 2. 在访达中显示。
    let finder_label = if cfg!(target_os = "macos") {
        "访达"
    } else {
        "文件夹"
    };
    let finder_w = (frame.measure(Font::ui(app.fonts.ui_small), finder_label) + 16.0).ceil();
    let finder_rect = Rect::new(right - finder_w, cy, finder_w, BUTTON);
    draw_button(
        frame,
        p,
        finder_rect,
        header,
        preview.hover == Some(PreviewHit::RevealFinder),
        false,
    );
    let fx = (finder_rect.x + (finder_rect.w - frame.measure(Font::ui(app.fonts.ui_small), finder_label)) / 2.0).round();
    ui_text_small(frame, app, fx, finder_rect, finder_label, p.text_muted, header);
    preview.hits.push((finder_rect, PreviewHit::RevealFinder));
    right = finder_rect.x - 4.0;

    // 3. 复制图片。
    let copy_label = if preview.copied { "已复制" } else { "复制" };
    let copy_tw = frame.measure(Font::ui(app.fonts.ui_small), copy_label);
    let copy_w = (copy_tw + 16.0).ceil();
    let copy_rect = Rect::new(right - copy_w, cy, copy_w, BUTTON);
    draw_button(
        frame,
        p,
        copy_rect,
        header,
        preview.hover == Some(PreviewHit::CopyImage),
        false,
    );
    let cx = (copy_rect.x + (copy_rect.w - copy_tw) / 2.0).round();
    let copy_color = if preview.copied { p.accent } else { p.text_muted };
    ui_text_small(frame, app, cx, copy_rect, copy_label, copy_color, header);
    preview.hits.push((copy_rect, PreviewHit::CopyImage));
    right = copy_rect.x - 10.0;

    // 4. 缩放控件：- / 100% / +。
    let zoom_in_rect = Rect::new(right - BUTTON, cy, BUTTON, BUTTON);
    draw_button(
        frame,
        p,
        zoom_in_rect,
        header,
        preview.hover == Some(PreviewHit::ZoomIn),
        false,
    );
    icons::plus(frame, center(zoom_in_rect), 7.5, p.text_muted, header);
    preview.hits.push((zoom_in_rect, PreviewHit::ZoomIn));
    right = zoom_in_rect.x - 2.0;

    let zoom_label = format!("{}%", (preview.zoom * 100.0).round() as u32);
    let zoom_tw = frame.measure(Font::ui(app.fonts.ui_small), &zoom_label);
    let zoom_w = (zoom_tw + 12.0).max(46.0).ceil();
    let zoom_reset_rect = Rect::new(right - zoom_w, cy, zoom_w, BUTTON);
    draw_button(
        frame,
        p,
        zoom_reset_rect,
        header,
        preview.hover == Some(PreviewHit::ZoomReset),
        false,
    );
    let zx = (zoom_reset_rect.x + (zoom_reset_rect.w - zoom_tw) / 2.0).round();
    caps_label(
        frame,
        app,
        app.fonts.ui_small,
        (zx, zoom_reset_rect),
        &zoom_label,
        p.text,
        header,
    );
    preview.hits.push((zoom_reset_rect, PreviewHit::ZoomReset));
    right = zoom_reset_rect.x - 2.0;

    let zoom_out_rect = Rect::new(right - BUTTON, cy, BUTTON, BUTTON);
    draw_button(
        frame,
        p,
        zoom_out_rect,
        header,
        preview.hover == Some(PreviewHit::ZoomOut),
        false,
    );
    icons::minus(frame, center(zoom_out_rect), 7.5, p.text_muted, header);
    preview.hits.push((zoom_out_rect, PreviewHit::ZoomOut));
    right = zoom_out_rect.x - 10.0;

    // 5. 多图画廊翻页控件（超过 1 张时显示）。
    if preview.paths.len() > 1 {
        let next_rect = Rect::new(right - BUTTON, cy, BUTTON, BUTTON);
        draw_button(
            frame,
            p,
            next_rect,
            header,
            preview.hover == Some(PreviewHit::Next),
            false,
        );
        icons::chevron(frame, center(next_rect), 6.5, Direction::Right, p.text_muted, header);
        preview.hits.push((next_rect, PreviewHit::Next));
        right = next_rect.x - 2.0;

        let counter = format!("{} / {}", preview.index + 1, preview.paths.len());
        let cw = frame.measure(Font::ui(app.fonts.ui_small), &counter);
        let counter_rect = Rect::new(right - cw - 8.0, header.y, cw + 8.0, header.h);
        caps_label(
            frame,
            app,
            app.fonts.ui_small,
            (counter_rect.x + 4.0, counter_rect),
            &counter,
            p.text_muted,
            header,
        );
        right = counter_rect.x - 2.0;

        let prev_rect = Rect::new(right - BUTTON, cy, BUTTON, BUTTON);
        draw_button(
            frame,
            p,
            prev_rect,
            header,
            preview.hover == Some(PreviewHit::Prev),
            false,
        );
        icons::chevron(frame, center(prev_rect), 6.5, Direction::Left, p.text_muted, header);
        preview.hits.push((prev_rect, PreviewHit::Prev));
        right = prev_rect.x - 10.0;
    }

    // 中间画布区（先解码以便左侧标题区也能拿到原始分辨率）。
    let canvas = Rect::new(
        card.x + CANVAS_PAD,
        header.bottom() + CANVAS_PAD,
        (card.w - CANVAS_PAD * 2.0).max(1.0),
        (card.bottom() - header.bottom() - CANVAS_PAD * 2.0).max(1.0),
    );
    frame.rect_clipped(canvas, RADIUS_ROW, p.group_bg, card);

    let scale = frame.scale();
    let target_w = (canvas.w * preview.zoom * scale).round().clamp(1.0, 4096.0) as u32;
    let target_h = (canvas.h * preview.zoom * scale).round().clamp(1.0, 4096.0) as u32;
    let _ = preview.ensure_decoded(target_w, target_h);

    // 左侧标题 + 原始分辨率。
    let dim_text = preview
        .original_dimensions()
        .map(|(w, h)| format!("{w}×{h}"));
    let dim_w = dim_text
        .as_deref()
        .map_or(0.0, |d| frame.measure(Font::ui(app.fonts.ui_small), d) + 12.0);
    let title_x = header.x + 14.0;
    let title_max = (right - title_x - dim_w - 8.0).max(40.0);
    let title_raw = preview.display_title();
    let title = truncate_end(frame, &title_raw, app.fonts.ui, title_max);
    let title_end = ui_text(frame, app, title_x, header, &title, p.text, header);
    if let Some(dim) = dim_text {
        ui_text_small(frame, app, title_end + 10.0, header, &dim, p.text_dim, header);
    }

    // 绘制解码后的高清像素，或错误提示。
    let pan = preview.pan;
    if let Some(img) = preview.ensure_decoded(target_w, target_h) {
        let draw_w = img.width as f32 / scale;
        let draw_h = img.height as f32 / scale;
        let ix = (canvas.x + (canvas.w - draw_w) / 2.0 + pan.0).round();
        let iy = (canvas.y + (canvas.h - draw_h) / 2.0 + pan.1).round();
        frame.pixels((ix, iy), img.width, img.height, &img.rgba, canvas);
    } else if let Some(err) = preview.error.as_deref() {
        let ew = frame.measure(Font::ui(app.fonts.ui), err);
        let ex = (canvas.x + (canvas.w - ew) / 2.0).round();
        ui_text(frame, app, ex, canvas, err, p.error, canvas);
    }

    preview.hits.push((canvas, PreviewHit::Canvas));
    preview.hits.push((card, PreviewHit::Card));
    preview.hits.push((full, PreviewHit::Backdrop));
    app.preview = Some(preview);
}
