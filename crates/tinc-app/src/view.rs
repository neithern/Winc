//! 界面绘制（镜像 `winc-app/src/view.rs` 结构，共用基础绘制原语）。

use std::borrow::Cow;

use cpui_render::{Color, Font, Frame, Rect, Stroke};
use unicode_segmentation::UnicodeSegmentation;

use crate::app::App;
use crate::field::{FieldView, TextField};
use crate::icons;
use crate::theme::*;

/// 直接零拷贝挂载 `winc-app` 的等宽复杂文字整形模块。
#[path = "../../winc-app/src/view/shaped.rs"]
pub(in crate::view) mod shaped;

/// 直接零拷贝挂载 `winc-app` 的通用设置控件（分段控件、下拉选框、开关等）。
#[path = "../../winc-app/src/view/controls.rs"]
#[allow(dead_code)]
pub(in crate::view) mod controls;

/// 直接零拷贝挂载 `winc-app` 的单行/多行输入框绘制模块。
#[path = "../../winc-app/src/view/fields.rs"]
#[allow(dead_code)]
pub(in crate::view) mod fields;

pub(in crate::view) use fields::draw_bar_field;

pub(in crate::view) mod agent_icons;
pub(in crate::view) mod agent_panel;
pub(in crate::view) mod confirm;
pub(in crate::view) mod settings;
pub(in crate::view) mod terminal;
pub(in crate::view) mod tooltip;

/// 供零拷贝挂载的 `winc-app/src/view/controls.rs` 引用的最小颜色适配层。
mod workspace {
    pub(in crate::view) mod panel {
        pub(in crate::view) use super::super::{over, segment_colors};
    }
}

/// 供零拷贝挂载的 `winc-app/src/view/terminal/grid.rs` 调用的网格字形与组字光标适配模块。
pub(in crate::view) mod editor {
    use cpui_render::{Color, Font, Frame, Rect};
    use winc_core::text;

    use crate::app::App;
    use crate::view::shaped::{self, SHAPED_RUN};

    /// 返回 `chars` 中各字符在等宽网格上占的格数，用于输入法组字预览。
    pub(in crate::view) fn loose_cells(chars: &[char], tab_width: usize) -> Vec<usize> {
        let mut behind = text::Behind::default();
        let mut cells = 0;
        chars
            .iter()
            .enumerate()
            .map(|(col, &c)| {
                let before = |back: usize| col.checked_sub(back).map(|k| chars[k]);
                let member = winc_emoji::joined((before(2), before(1)), c);
                let width = behind.cells(c, cells, tab_width);
                let width = if member { width } else { width.max(1) };
                cells += width;
                width
            })
            .collect()
    }

    /// 在等宽网格上绘制从 `chars[col]` 起的一个单位（支持 emoji 序列与复杂文字整形）。
    pub(in crate::view) fn draw_grid_char(
        frame: &mut Frame<'_>,
        (font, cell): (Font, f32),
        (x, baseline): (f32, f32),
        (chars, col): (&[char], usize),
        color: Color,
        clip: Rect,
    ) -> usize {
        let slice = &chars[col..];
        let c = slice[0];
        let next = slice.get(1).copied();
        if !next.is_some_and(|next| winc_emoji::may_join(c, next)) {
            let shaped_fn = text::shaping::needs_shaping;
            if (shaped_fn(c) || next.is_some_and(shaped_fn))
                && let Some(len) = draw_shaped(frame, (font, cell), (x, baseline), slice, color, clip)
            {
                return len;
            }
            let cells = text::char_cells(c, 0, 1).max(1);
            frame.cell_char(font, (x, baseline), cell, cells, c, color, clip);
            return 1;
        }
        let len = winc_emoji::sequence_len(slice.iter().copied());
        let span = text::sequence_cells(slice[..len].iter().copied(), 0, 1).max(1);
        let unit: String = slice[..len].iter().collect();
        if len == 1 || !frame.cell_sequence(font.size, (x, baseline), cell, span, &unit, color, clip) {
            frame.cell_char(font, (x, baseline), cell, span, c, color, clip);
        }
        len
    }

    fn draw_shaped(
        frame: &mut Frame<'_>,
        font: (Font, f32),
        at: (f32, f32),
        chars: &[char],
        color: Color,
        clip: Rect,
    ) -> Option<usize> {
        let run = SHAPED_RUN.min(chars.len());
        let len = 1 + chars[1..run]
            .iter()
            .take_while(|&&c| shaped::joins(c))
            .count();
        if len == 1 && !text::shaping::needs_shaping(chars[0]) {
            return None;
        }
        let mut buf = [0; SHAPED_RUN * 4];
        let mut bytes = 0;
        for &c in &chars[..len] {
            bytes += c.encode_utf8(&mut buf[bytes..]).len();
        }
        let run = std::str::from_utf8(&buf[..bytes]).unwrap_or_default();
        let more = chars.get(len).is_some_and(|&c| shaped::joins(c));
        let cells_of = |c| text::char_cells(c, 0, 1);
        let drawn = shaped::draw_shaped_run(frame, font, at, run, cells_of, (true, more), color, clip);
        let count = run[..drawn].chars().count();
        (count > 0).then_some(count)
    }

    /// 返回按格排列的组字文字 `text` 中输入法光标的横坐标。
    pub(in crate::view) fn preedit_cursor_x(
        app: &App,
        text: &str,
        cells: &[usize],
        x: f32,
        cell: f32,
    ) -> Option<f32> {
        let before = text[..app.preedit_cursor(text)?].chars().count();
        Some(x + cells[..before].iter().sum::<usize>() as f32 * cell)
    }
}

/// 绘制一帧 Tinc 主窗口：左侧 Agent 边栏、顶栏标签、终端窗格、查找条、设置浮层及统一悬停工具提示。
pub(crate) fn draw(app: &mut App, frame: &mut Frame<'_>) {
    let full = Rect::new(0.0, 0.0, app.window_size.0, app.window_size.1);
    frame.surface(full, app.palette.editor_bg);
    app.ime_cursor = None;
    agent_panel::draw(app, frame);
    terminal::draw(app, frame);
    if app.settings.open {
        settings::draw(app, frame);
    }
    if app.confirm.is_some() {
        confirm::draw(app, frame);
    } else {
        tooltip::draw(app, frame);
    }
}

/// 返回文本在 `rect` 内垂直居中时的基线 y 坐标（逻辑像素，取整）。
pub(in crate::view) fn baseline_in(rect: Rect, ascent: f32, descent: f32) -> f32 {
    (rect.y + (rect.h - (ascent + descent)) / 2.0 + ascent).round()
}

/// 返回字号为 `size` 的界面文本的视觉中心在基线上方的高度（逻辑像素）。
fn optical_center(app: &App, size: f32) -> f32 {
    let k = size / app.fonts.ui;
    (app.metrics.ui.x_height + app.metrics.ui.cap_height) * k / 4.0
}

/// 返回字号为 `size` 的界面文本在 `row` 内垂直居中时的基线 y 坐标（逻辑像素，取整）。
pub(in crate::view) fn ui_baseline(app: &App, row: Rect, size: f32) -> f32 {
    (row.y + row.h / 2.0 + optical_center(app, size)).round()
}

/// 在 `row` 内垂直居中绘制一段字号为 `size` 的界面文本，返回文本末尾的 x 坐标。
pub(in crate::view) fn label(
    frame: &mut Frame<'_>,
    app: &App,
    size: f32,
    (x, row): (f32, Rect),
    text: &str,
    color: Color,
    clip: Rect,
) -> f32 {
    let baseline = ui_baseline(app, row, size);
    frame.text(Font::ui(size), (x, baseline), text, color, clip)
}

/// 在 `rect` 内垂直居中绘制没有小写字母的界面文本（快捷键、数字等）。
pub(in crate::view) fn caps_label(
    frame: &mut Frame<'_>,
    app: &App,
    size: f32,
    (x, rect): (f32, Rect),
    text: &str,
    color: Color,
    clip: Rect,
) -> f32 {
    let baseline = if text.chars().any(|c| c >= '\u{2E80}') {
        ui_baseline(app, rect, size)
    } else {
        let cap = app.metrics.ui.cap_height * size / app.fonts.ui;
        (rect.y + rect.h / 2.0 + cap / 2.0).round()
    };
    frame.text(Font::ui(size), (x, baseline), text, color, clip)
}

/// 在 `row` 内按正文字号垂直居中绘制一段界面文本，返回文本末尾的 x 坐标。
pub(in crate::view) fn ui_text(
    frame: &mut Frame<'_>,
    app: &App,
    x: f32,
    row: Rect,
    text: &str,
    color: Color,
    clip: Rect,
) -> f32 {
    label(frame, app, app.fonts.ui, (x, row), text, color, clip)
}

/// 在 `row` 内按小字号垂直居中绘制一段界面文本，返回文本末尾的 x 坐标。
pub(in crate::view) fn ui_text_small(
    frame: &mut Frame<'_>,
    app: &App,
    x: f32,
    row: Rect,
    text: &str,
    color: Color,
    clip: Rect,
) -> f32 {
    label(frame, app, app.fonts.ui_small, (x, row), text, color, clip)
}

pub(in crate::view) fn center(rect: Rect) -> (f32, f32) {
    (rect.x + rect.w / 2.0, rect.y + rect.h / 2.0)
}

/// 绘制按钮底色：按下（`on`）时用中性的选中色，悬停时再叠加一层浅色。
pub(in crate::view) fn draw_button(
    frame: &mut Frame<'_>,
    p: &Palette,
    rect: Rect,
    clip: Rect,
    hovered: bool,
    on: bool,
) {
    if on {
        frame.rect_clipped(rect, RADIUS_ROW, p.selected_inactive, clip);
    }
    if hovered {
        frame.rect_clipped(rect, RADIUS_ROW, p.hover, clip);
    }
}

/// 绘制选项开关（`Aa`、`ab`、`.*`）的底色：打开时用淡强调色，悬停时再叠加一层浅色。
pub(in crate::view) fn draw_toggle(
    frame: &mut Frame<'_>,
    p: &Palette,
    rect: Rect,
    clip: Rect,
    hovered: bool,
    on: bool,
) {
    if on {
        frame.rect_clipped(rect, RADIUS_ROW, p.selected, clip);
    }
    draw_button(frame, p, rect, clip, hovered, false);
}

/// 绘制查找选项的三个开关：区分大小写 `Aa`、全字匹配 `ab`、正则 `.*`。
pub(in crate::view) fn draw_search_options(
    app: &App,
    frame: &mut Frame<'_>,
    toggles: [(Rect, bool, bool); 3],
    clip: Rect,
) {
    let p = &*app.palette;
    for (i, (rect, on, hovered)) in toggles.into_iter().enumerate() {
        draw_toggle(frame, p, rect, clip, hovered, on);
        let color = if on { p.accent } else { p.text_muted };
        let (cx, cy) = center(rect);
        match i {
            0 => {
                let w = frame.measure(Font::ui(app.fonts.ui_small), "Aa");
                ui_text_small(frame, app, cx - w / 2.0, rect, "Aa", color, clip);
            }
            1 => {
                let w = frame.measure(Font::ui(app.fonts.ui_small), "ab");
                let raised = Rect::new(rect.x, rect.y - 2.0, rect.w, rect.h);
                ui_text_small(frame, app, cx - w / 2.0, raised, "ab", color, clip);
                icons::word_bracket(frame, (cx, cy + 6.0), 13.0, color, clip);
            }
            _ => icons::regex(frame, (cx, cy), color, clip),
        }
    }
}

/// 绘制卡片外侧的阴影与细边框（`rect` 内部不绘制）。
pub(in crate::view) fn draw_card_frame(frame: &mut Frame<'_>, p: &Palette, rect: Rect, radius: f32) {
    let covered = frame.covered(rect, radius);
    frame.shadow(rect, radius, 16.0, 4.0, p.shadow, Some(covered));
    let edge = rect.inset(-1.0, -1.0);
    frame.rect_except(edge, radius + 1.0, p.popup_bg, covered);
    frame.rect_except(edge, radius + 1.0, p.popup_border, covered);
}

/// 绘制输入框的外框（对齐 `winc-app/src/view.rs::field_box`）。
pub(in crate::view) fn field_box(
    app: &App,
    frame: &mut Frame<'_>,
    rect: Rect,
    base: Color,
    focused: bool,
    error: bool,
) {
    let p = &*app.palette;
    let ring = if error {
        Some(p.error)
    } else if focused {
        Some(p.accent)
    } else {
        None
    };
    match ring {
        Some(color) => {
            let scale = frame.scale();
            let snap = |v: f32| (v * scale).round() / scale;
            let (x, y) = (snap(rect.x), snap(rect.y));
            let inner = Rect::new(x, y, snap(rect.right()) - x, snap(rect.bottom()) - y);
            let ring = scale.round().max(1.0) / scale;
            frame.rounded(inner.inset(-ring, -ring), RADIUS_ROW + ring, color);
            frame.rounded(inner, RADIUS_ROW, p.editor_bg);
        }
        None => frame.rounded(rect, RADIUS_ROW, over(base, p.hover)),
    }
}

/// 标签的底（与 Winc `view/workspace/top_bar.rs::draw_tab_fill` 完全一致）。
pub(in crate::view) fn draw_tab_fill(
    frame: &mut Frame<'_>,
    p: &Palette,
    tab: Rect,
    active: bool,
    hovered: bool,
    clip: Rect,
) {
    if active {
        frame.rect_clipped(tab, RADIUS_TAB, p.tab_fill, clip);
    } else if hovered {
        frame.rect_clipped(tab, RADIUS_TAB, p.hover, clip);
    }
}

/// 标签的关闭按钮：固定在标签右端，16×16 圆形悬停底。
pub(in crate::view) fn tab_close(tab: Rect) -> Rect {
    let y = tab.y + (tab.h - 16.0) / 2.0;
    Rect::new(tab.right() - 6.0 - 16.0, y, 16.0, 16.0)
}

/// 绘制关闭按钮；`on` 为真（鼠标在按钮上）时垫一个圆底。
pub(in crate::view) fn draw_tab_close(
    frame: &mut Frame<'_>,
    p: &Palette,
    close: Rect,
    on: bool,
    clip: Rect,
) {
    if on {
        frame.rect_clipped(close, close.h / 2.0, p.hover, clip);
    }
    let color = if on { p.text_muted } else { p.text_dim };
    icons::close(frame, center(close), 6.5, color, clip);
}

/// 返回 `fg` 叠在不透明的 `bg` 上得到的颜色，结果不透明。
pub(in crate::view) fn over(bg: Color, fg: Color) -> Color {
    let mix = |b: f32, f: f32| b + (f - b) * fg.a;
    Color {
        r: mix(bg.r, fg.r),
        g: mix(bg.g, fg.g),
        b: mix(bg.b, fg.b),
        a: 1.0,
    }
}

/// 分段控件里凸起那一段的底色和细边（与 Winc `view/workspace/panel.rs::segment_colors` 一致）。
pub(in crate::view) fn segment_colors(p: &Palette, track: Color) -> (Color, Color) {
    const SEGMENT_LIGHT: f32 = 0.7;
    let white = Color::hex(0xFFFFFF);
    if p.dark {
        let raised = over(track, white.alpha(0.09));
        (raised, over(track, white.alpha(0.14)))
    } else {
        let raised = over(p.editor_bg, white.alpha(SEGMENT_LIGHT));
        (raised, over(track, Color::hex(0x000000).alpha(0.08)))
    }
}

/// 把字号为 `size` 的界面文本截短到 `max`（逻辑像素）以内，超出时从末尾截断并接上「…」。
pub(in crate::view) fn truncate_end<'a>(
    frame: &mut Frame<'_>,
    text: &'a str,
    size: f32,
    max: f32,
) -> Cow<'a, str> {
    fit(frame, text, size, max, false)
}

/// 把字号为 `size` 的界面文本截短到 `max`（逻辑像素）以内，超出时从中间截断。
pub(in crate::view) fn ellipsize<'a>(
    frame: &mut Frame<'_>,
    text: &'a str,
    size: f32,
    max: f32,
) -> Cow<'a, str> {
    fit(frame, text, size, max, true)
}

fn fit<'a>(
    frame: &mut Frame<'_>,
    text: &'a str,
    size: f32,
    max: f32,
    middle: bool,
) -> Cow<'a, str> {
    if text.is_empty() || frame.measure(Font::ui(size), text) <= max {
        return Cow::Borrowed(text);
    }
    let chars: Vec<(usize, f32)> = text
        .grapheme_indices(true)
        .map(|(i, g)| (i, frame.measure(Font::ui(size), g)))
        .collect();
    let n = chars.len();
    let added = |keep: usize| match (middle, keep % 2) {
        (true, 1) => chars[n - 1 - keep / 2].1,
        (true, _) => chars[keep / 2].1,
        (false, _) => chars[keep].1,
    };
    let limit = if middle { n - 1 } else { n };
    let (mut keep, mut width) = (0, frame.measure(Font::ui(size), "…"));
    while keep < limit && width + added(keep) <= max {
        width += added(keep);
        keep += 1;
    }
    let byte = |i: usize| chars.get(i).map_or(text.len(), |c| c.0);
    let shortened = |keep: usize| {
        let (head, tail) = if middle {
            (keep - keep / 2, keep / 2)
        } else {
            (keep, 0)
        };
        let (head, tail) = (text[..byte(head)].trim_end(), &text[byte(n - tail)..]);
        format!("{head}…{tail}")
    };
    let mut out = shortened(keep);
    while keep > 0 && frame.measure(Font::ui(size), &out) > max {
        keep -= 1;
        out = shortened(keep);
    }
    while keep < limit {
        let longer = shortened(keep + 1);
        if frame.measure(Font::ui(size), &longer) > max {
            break;
        }
        (keep, out) = (keep + 1, longer);
    }
    Cow::Owned(out)
}

/// 绘制横向渐隐：从 `rect` 一端的 `color` 渐变到另一端的透明。
pub(in crate::view) fn fade(frame: &mut Frame<'_>, rect: Rect, color: Color, opaque_left: bool) {
    let steps = rect.w.round().max(1.0) as usize;
    for i in 0..steps {
        let t = (i as f32 + 0.5) / steps as f32;
        let a = if opaque_left { 1.0 - t } else { t };
        let strip = Rect::new(rect.x + i as f32, rect.y, 1.0, rect.h);
        frame.rect(strip, color.alpha(color.a * a * a));
    }
}

/// 在 `x0..x1`（逻辑像素）、上沿为 `y` 处绘制波浪下划线（与 Winc `draw_curly_underline` 一致）。
pub(in crate::view) fn draw_curly_underline(
    frame: &mut Frame<'_>,
    (x0, x1): (f32, f32),
    y: f32,
    color: Color,
    clip: Rect,
) {
    const TEXT_LINE_WIDTH: f32 = 1.0;
    const CURLY_STEP: f32 = 2.0;
    let start = x0.max(clip.x);
    let end = x1.min(clip.right());
    let first = x0 + ((start - x0) / CURLY_STEP).floor() * CURLY_STEP;
    let wave: Vec<Stroke> = (0..)
        .map(|i| first + i as f32 * CURLY_STEP)
        .take_while(|&x| x < end)
        .map(|x| {
            let up = ((x - x0) / CURLY_STEP).round() as i64 % 2 == 0;
            let (a, b) = if up {
                (y + 1.5, y - 0.5)
            } else {
                (y - 0.5, y + 1.5)
            };
            Stroke::Line(x, a, (x + CURLY_STEP).min(x1), b)
        })
        .collect();
    frame.stroke(&wave, TEXT_LINE_WIDTH, color, clip);
}


