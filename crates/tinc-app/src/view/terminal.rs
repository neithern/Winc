//! 终端主窗口视图绘制（镜像 `winc-app/src/view/terminal.rs` 与 `tabs.rs`）：
//! 顶栏标签（自适应宽度、横向滚动与渐隐、标签分隔线、状态点、圆底关闭按钮、内联重命名）、
//! 「连接至…」SSH 目标菜单按钮、拆分窗格、终端网格（零拷贝挂载 `winc-app` 的 `grid.rs` 与 `powerline.rs`）、
//! 命令块色带、折叠行胶囊、命令结果与耗时、吸顶命令行与阴影、退出提示与重启按钮、查找条（含 `Aa`/`ab`/`.*`
//! 开关与滚动条匹配刻度）、OSC 8 与纯文本网址 `⌘+悬停` 多行下划线与悬浮卡片、光标与输入法组字。

use crate::i18n::{is_en, tr};
/// 直接零拷贝挂载 `winc-app` 的 Powerline 符号矢量绘制模块。
#[path = "../../../winc-app/src/view/terminal/powerline.rs"]
mod powerline;

/// 直接零拷贝挂载 `winc-app` 的终端网格绘制、光标与输入法组字模块。
#[path = "../../../winc-app/src/view/terminal/grid.rs"]
mod grid;

use cpui_render::{Color, Font, Frame, Rect};
use winc_pty::protocol::{
    Attrs, Block, Color as TermColor, Line, Modes, ProgramStatus, StatusState, Style, Underline,
};
use winc_pty::width::cells;

use super::*;
use crate::app::terminal::{
    BAND_X, FIND_OPTIONS_MIN, MARK_W, TAB_GAP, TAB_MIN, TabEnd, TabMark, TermTab, ViewRow,
    fit_named_tabs, format_duration,
};
use crate::app::{App, Focus, HeaderHit, TermFind};
use crate::field::TextField;
use crate::icons;
use crate::theme::{
    BUTTON, BUTTON_GAP, BUTTON_SMALL, Palette, RADIUS_BAR, RADIUS_ROW, RADIUS_TAB, TAB_HEIGHT,
    TOGGLE_W, TOP_BAR,
};
use grid::{Colors, draw_cursor, draw_line, draw_preedit, preedit_x, width_at};

/// 标签栏超出宽度时两端渐隐的宽度（逻辑像素，与 Winc `view/workspace/top_bar.rs` 一致）。
const TAB_FADE: f32 = 24.0;
/// 最右端的按钮离窗口右边的距离（逻辑像素），与 Winc 一致。
const BUTTONS_END: f32 = 8.0;
/// 成功命令色带的不透明度（0–1），与 Winc 一致。
const SUCCESS_BAND_ALPHA: f32 = 0.45;
/// 「重新启动」按钮上回车图标占的宽度，含与文字的间距（逻辑像素）。
const RESTART_ICON: f32 = icons::RETURN_KEY_WIDTH + 5.0;
/// 显示命令时长的下限（毫秒）。
const MIN_SHOWN_DURATION: u32 = 50;

/// 绘制 Tinc 主窗口的顶栏标签、终端窗格、查找条与浮动提示条。
pub(super) fn draw(app: &mut App, frame: &mut Frame<'_>) {
    app.header_hits.clear();
    draw_header(app, frame);
    draw_panes(app, frame);
    draw_find(app, frame);
    let upload_rect = draw_upload_toast(app, frame);
    draw_error_toast(app, frame, upload_rect);
}

/// 顶栏：最左侧固定边栏开关按钮（对齐 Winc）、标签栏（自适应宽度、横向滚动、标签间分隔线、
/// 状态点、圆底关闭按钮、内联重命名）+ `+` 按钮，右侧「连接至…」、拆分与查找按钮。
fn draw_header(app: &mut App, frame: &mut Frame<'_>) {
    let palette = std::sync::Arc::clone(&app.palette);
    let p = &*palette;
    let width = app.window_size.0;
    let header = Rect::new(0.0, 0.0, width, TOP_BAR);
    let y = (TOP_BAR - TAB_HEIGHT) / 2.0;
    let button_y = (TOP_BAR - BUTTON) / 2.0;
    let sidebar_btn = app.sidebar_button_rect();
    let visible_w = app.agent_sidebar_visible_w();
    let left = if visible_w > 0.0 {
        (visible_w + crate::theme::TAB_INSET).max(sidebar_btn.right() + TAB_GAP)
    } else {
        sidebar_btn.right() + TAB_GAP
    };

    let find = Rect::new(width - BUTTONS_END - BUTTON, button_y, BUTTON, BUTTON);
    let split = Rect::new(find.x - TAB_GAP - BUTTON, button_y, BUTTON, BUTTON);
    let connect = Rect::new(split.x - TAB_GAP - BUTTON, button_y, BUTTON, BUTTON);
    let zoomed_pill = app.active_tab_zoomed().map(|(cur, total)| {
        let text = if is_en() { format!("Zoom {cur}/{total}") } else { format!("放大 {cur}/{total}") };
        let tw = frame.measure(Font::ui(app.fonts.ui_small), &text);
        let pw = (tw + 14.0).ceil();
        let rect = Rect::new(connect.x - TAB_GAP - pw, button_y, pw, BUTTON);
        (rect, text)
    });
    let after_zoom = zoomed_pill.as_ref().map_or(connect.x, |(r, _)| r.x);
    let broadcast_pill = app.active_tab_broadcast().map(|total| {
        let text = if is_en() { format!("Broadcast {total}") } else { format!("广播 {total}") };
        let tw = frame.measure(Font::ui(app.fonts.ui_small), &text);
        let pw = (tw + 14.0).ceil();
        let rect = Rect::new(after_zoom - TAB_GAP - pw, button_y, pw, BUTTON);
        (rect, text)
    });
    let after_broadcast = broadcast_pill.as_ref().map_or(after_zoom, |(r, _)| r.x);
    let lock_pill = app.active_pane_locked().then(|| {
        let text = tr("已锁定", "Locked");
        let tw = frame.measure(Font::ui(app.fonts.ui_small), text);
        let pw = (tw + 14.0).ceil();
        let rect = Rect::new(after_broadcast - TAB_GAP - pw, button_y, pw, BUTTON);
        (rect, text)
    });
    let right_edge = lock_pill.as_ref().map_or(after_broadcast, |(r, _)| r.x);
    let room = (right_edge - TAB_GAP - BUTTON - TAB_GAP - left).max(0.0);
    let area = Rect::new(left, header.y, room, header.h).intersect(header);
    app.tab_area = area;

    let mut hits = Vec::new();
    let new_x = draw_header_tabs(app, frame, area, y, &mut hits);

    if let Some((pill, text)) = lock_pill {
        let hovered = app.hover == Some(HeaderHit::LockPane);
        let fill = if hovered { p.error } else { p.error.alpha(0.22) };
        let fg = if hovered { p.editor_bg } else { p.error };
        frame.rect_clipped(pill, RADIUS_ROW, fill, header);
        ui_text_small(frame, app, pill.x + 7.0, pill, text, fg, header);
        hits.push((pill, HeaderHit::LockPane));
    }

    if let Some((pill, text)) = broadcast_pill {
        let hovered = app.hover == Some(HeaderHit::BroadcastInput);
        let fill = if hovered { p.warning } else { p.warning.alpha(0.24) };
        let fg = if hovered { p.editor_bg } else { p.warning };
        frame.rect_clipped(pill, RADIUS_ROW, fill, header);
        ui_text_small(frame, app, pill.x + 7.0, pill, &text, fg, header);
        hits.push((pill, HeaderHit::BroadcastInput));
    }

    if let Some((pill, text)) = zoomed_pill {
        let hovered = app.hover == Some(HeaderHit::ZoomPane);
        let fill = if hovered { p.accent } else { p.accent.alpha(0.18) };
        let fg = if hovered { p.editor_bg } else { p.accent };
        frame.rect_clipped(pill, RADIUS_ROW, fill, header);
        ui_text_small(frame, app, pill.x + 7.0, pill, &text, fg, header);
        hits.push((pill, HeaderHit::ZoomPane));
    }

    let new = Rect::new(new_x, button_y, BUTTON, BUTTON);
    draw_button(frame, p, new, header, app.hover == Some(HeaderHit::New), false);
    icons::plus(frame, center(new), 9.0, p.text_muted, header);
    hits.push((new, HeaderHit::New));

    let connect_hovered = app.hover == Some(HeaderHit::ConnectMenu);
    draw_button(frame, p, connect, header, connect_hovered, false);
    let connect_color = if connect_hovered {
        p.text
    } else {
        p.text_muted
    };
    icons::remote(frame, center(connect), connect_color, header);
    hits.push((connect, HeaderHit::ConnectMenu));

    draw_button(
        frame,
        p,
        split,
        header,
        app.hover == Some(HeaderHit::Split),
        false,
    );
    icons::split(frame, center(split), p.text_muted, header);
    hits.push((split, HeaderHit::Split));

    draw_button(
        frame,
        p,
        find,
        header,
        app.hover == Some(HeaderHit::Find),
        app.find_bar_rect().is_some(),
    );
    icons::search(frame, center(find), 1.0, p.text_muted, header);
    hits.push((find, HeaderHit::Find));

    let sidebar_hovered = app.hover == Some(HeaderHit::AgentPanel);
    draw_button(frame, p, sidebar_btn, header, sidebar_hovered, false);
    let sidebar_color = if sidebar_hovered { p.text } else { p.text_muted };
    icons::sidebar(frame, center(sidebar_btn), app.agent_panel.open, sidebar_color, header);
    if !app.agent_panel.open
        && let Some(level) = app.agent_panel_attention_level()
    {
        let dot_color = match level {
            StatusState::Blocked => p.warning,
            StatusState::Error => p.error,
            _ => p.accent,
        };
        let dot = Rect::new(sidebar_btn.right() - 6.0, sidebar_btn.y + 3.0, 5.0, 5.0);
        frame.rect_clipped(dot, 2.5, dot_color, header);
    }
    hits.push((sidebar_btn, HeaderHit::AgentPanel));

    app.header_hits = hits;
}

/// 绘制横向标签列表：自适应宽度（[`fit_named_tabs`]）、超出时横向滚动与两端渐隐、
/// 两个普通相邻标签之间画半高 `tab_divider`。返回「+」按钮的左沿 x 坐标。
fn draw_header_tabs(
    app: &mut App,
    frame: &mut Frame<'_>,
    area: Rect,
    y: f32,
    hits: &mut Vec<(Rect, HeaderHit)>,
) -> f32 {
    let palette = std::sync::Arc::clone(&app.palette);
    let p = &*palette;
    let n = app.tabs.len();
    app.tab_rects.clear();
    if n == 0 {
        app.tab_scroll = 0.0;
        app.tab_max_scroll = 0.0;
        return area.x;
    }

    let font = Font::ui(app.fonts.ui);
    // 每个标签按名字宽度 + 左右留白/关闭按钮（42px）算期望宽度。
    let names: Vec<f32> = app
        .tabs
        .iter()
        .map(|tab| (frame.measure(font, tab.label()) + 42.0).ceil())
        .collect();
    let widths = fit_named_tabs(&names, area.w);
    let total: f32 =
        widths.iter().sum::<f32>() + TAB_GAP * n.saturating_sub(1) as f32;
    let max_scroll = (total - area.w).max(0.0);
    app.tab_max_scroll = max_scroll;
    app.tab_scroll = app.tab_scroll.clamp(0.0, max_scroll);

    // 正在看的标签滚入可视范围。
    let mut active_x = 0.0;
    for w in &widths[..app.active.min(n)] {
        active_x += *w + TAB_GAP;
    }
    let active_w = widths.get(app.active).copied().unwrap_or(TAB_MIN);
    if active_x < app.tab_scroll {
        app.tab_scroll = active_x;
    } else if active_x + active_w > app.tab_scroll + area.w {
        app.tab_scroll = (active_x + active_w - area.w).clamp(0.0, max_scroll);
    }

    let dragging = match app.drag {
        crate::app::Drag::Tab {
            index,
            grab_offset,
            active: true,
            ..
        } => Some((index, grab_offset)),
        _ => None,
    };

    let mut rename = app.rename.take();
    let mut x = area.x - app.tab_scroll;
    let mut prev_plain = false;

    for i in 0..n {
        let w = widths[i];
        let rect = Rect::new(x, y, w, TAB_HEIGHT);
        app.tab_rects.push(rect);
        let is_dragged = dragging.is_some_and(|(idx, _)| idx == i);
        let active = i == app.active;
        let hovered = matches!(
            app.hover,
            Some(HeaderHit::Tab(j) | HeaderHit::Close(j) | HeaderHit::Unpin(j)) if j == i
        );
        let plain = !active && !hovered;
        // 两个无底色的相邻标签之间画一条半高竖线（与 Winc 一致）。
        if i > 0 && prev_plain && plain && rect.x > area.x && rect.x < area.right() {
            let dh = (TAB_HEIGHT * 0.5).round();
            let div = Rect::new(
                (rect.x - TAB_GAP / 2.0).round(),
                y + (TAB_HEIGHT - dh) / 2.0,
                1.0,
                dh,
            );
            frame.rect_clipped(div, 0.0, p.tab_divider, area);
        }
        prev_plain = plain;

        if !is_dragged && rect.right() > area.x && rect.x < area.right() {
            let caret = draw_terminal_tab(app, frame, i, rect, area, hits, rename.as_mut());
            if caret.is_some() {
                app.ime_cursor = caret;
            }
        }
        x += w + TAB_GAP;
    }

    // 正在拖动的标签跟随鼠标水平移动，置顶绘制在其他标签之上。
    if let Some((idx, grab_offset)) = dragging
        && let Some(&orig) = app.tab_rects.get(idx)
    {
        let drag_x = (app.mouse.0 - grab_offset).clamp(area.x, (area.right() - orig.w).max(area.x));
        let drag_rect = Rect::new(drag_x, y, orig.w, TAB_HEIGHT);
        let covered = frame.covered(drag_rect, RADIUS_TAB);
        frame.within(area, |frame| {
            frame.shadow(drag_rect, RADIUS_TAB, 6.0, 0.0, p.shadow, Some(covered));
        });
        let _ = draw_terminal_tab(app, frame, idx, drag_rect, area, hits, rename.as_mut());
    }
    app.rename = rename;

    // 两侧还有更多标签时画渐隐遮罩。
    if app.tab_scroll > 0.5 {
        let left_fade = Rect::new(area.x, area.y, TAB_FADE.min(area.w / 2.0), area.h);
        fade(frame, left_fade, p.editor_bg, true);
    }
    if app.tab_scroll < max_scroll - 0.5 {
        let fw = TAB_FADE.min(area.w / 2.0);
        let right_fade = Rect::new(area.right() - fw, area.y, fw, area.h);
        fade(frame, right_fade, p.editor_bg, false);
    }

    (area.x + total.min(area.w) + TAB_GAP).min(area.right() + TAB_GAP)
}

/// 单个终端标签：底色、状态点、名字、圆底关闭按钮或内联重命名输入框。
fn draw_terminal_tab(
    app: &App,
    frame: &mut Frame<'_>,
    i: usize,
    rect: Rect,
    clip: Rect,
    hits: &mut Vec<(Rect, HeaderHit)>,
    rename: Option<&mut (u16, TextField)>,
) -> Option<Rect> {
    let p = &*app.palette;
    let tab = &app.tabs[i];
    if let Some((_, field)) = rename.filter(|(id, _)| *id == tab.id) {
        draw_tab_fill(frame, p, rect, true, false, clip);
        let focused = app.focus == Focus::Rename;
        let field_rect = rect.inset(3.0, 3.0);
        let area = field_rect.inset(6.0, 0.0);
        hits.push((rect.intersect(clip), HeaderHit::Tab(i)));
        let caret = frame.within(clip, |frame| {
            field_box(app, frame, field_rect, p.tab_fill, focused, false);
            draw_bar_field(app, frame, area, field, "", focused)
        });
        return caret
            .map(|c| c.intersect(clip))
            .filter(|c| c.w > 0.0 && c.h > 0.0);
    }

    let active = i == app.active;
    let hovered = matches!(
        app.hover,
        Some(HeaderHit::Tab(j) | HeaderHit::Close(j) | HeaderHit::Unpin(j)) if j == i
    );
    draw_tab_fill(frame, p, rect, active, hovered, clip);

    let color = match (active, tab.ended.is_some()) {
        (_, true) => p.text_dim,
        (true, _) => p.text,
        _ => p.text_muted,
    };
    draw_tab_label(app, frame, rect, clip, tab.label(), color);

    // 左上角 5×5 状态点（优先显示 OSC/命令状态，其次显示 herdr-core 托管状态）。
    let hc_badge = app.tab_hc_badge(tab);
    let top_dot = tab.group_mark().map(|mark| mark_color(p, mark)).or_else(|| {
        hc_badge.map(|badge| match badge {
            crate::app::hc::HcBadge::Lost => p.warning,
            crate::app::hc::HcBadge::Starting => p.text_dim,
            crate::app::hc::HcBadge::Kept | crate::app::hc::HcBadge::Attached => p.accent,
        })
    });
    if let Some(dot) = top_dot {
        let at = Rect::new(rect.x + 3.0, rect.y + 3.0, 5.0, 5.0);
        frame.rect_clipped(at, 2.5, dot, clip);
    }

    // 底部 2px 进度条（优先显示 OSC 7501 进度，其次显示 herdr-core 异常/连接/附加指示）。
    if let Some(status) = group_status(tab)
        && let Some(pct) = status.progress
    {
        let frac = f32::from(pct.min(100)) / 100.0;
        let bar_w = (rect.w - 8.0).max(0.0) * frac;
        if bar_w > 0.5 {
            let bar_color = match status.state {
                StatusState::Blocked => p.warning,
                StatusState::Error => p.error,
                _ => p.accent,
            };
            let bar = Rect::new(rect.x + 4.0, rect.bottom() - 2.0, bar_w, 2.0);
            frame.rect_clipped(bar, 1.0, bar_color, clip);
        }
    } else if let Some(badge) = hc_badge {
        let full_w = (rect.w - 8.0).max(0.0);
        let indicator = match badge {
            crate::app::hc::HcBadge::Lost => Some((full_w, p.warning)),
            crate::app::hc::HcBadge::Starting => Some((full_w * 0.5, p.text_dim)),
            crate::app::hc::HcBadge::Attached => Some((full_w.min(18.0), p.accent)),
            crate::app::hc::HcBadge::Kept => None,
        };
        if let Some((bar_w, bar_color)) = indicator
            && bar_w > 0.5
        {
            let bar = Rect::new(rect.x + 4.0, rect.bottom() - 2.0, bar_w, 2.0);
            frame.rect_clipped(bar, 1.0, bar_color, clip);
        }
    }

    let close = tab_close(rect);
    let close_hit = close.intersect(clip);
    if app.is_tab_pinned(i) {
        let on = app.hover == Some(HeaderHit::Unpin(i));
        if on {
            frame.rect_clipped(close, close.h / 2.0, p.hover, clip);
        }
        let color = if on { p.text } else { p.text_muted };
        icons::pin(frame, center(close), color, clip);
        if close_hit.w > 0.0 && close_hit.h > 0.0 {
            hits.push((close_hit, HeaderHit::Unpin(i)));
        }
    } else {
        if active || hovered {
            let on = app.hover == Some(HeaderHit::Close(i));
            draw_tab_close(frame, p, close, on, clip);
        }
        if close_hit.w > 0.0 && close_hit.h > 0.0 {
            hits.push((close_hit, HeaderHit::Close(i)));
        }
    }
    let tab_hit = rect.intersect(clip);
    if tab_hit.w > 0.0 && tab_hit.h > 0.0 {
        hits.push((tab_hit, HeaderHit::Tab(i)));
    }
    None
}

/// 标签状态点颜色（对齐 Winc `mark_color`）。
fn mark_color(p: &Palette, mark: TabMark) -> Color {
    match mark {
        TabMark::Blocked => p.warning,
        TabMark::Failed => p.error,
        TabMark::Finished => p.accent,
        TabMark::Busy => p.text_dim,
    }
}

/// 标签名称：路径中间省略，命令和进程名末尾截断（与 Winc 一致）。
fn draw_tab_label(
    app: &App,
    frame: &mut Frame<'_>,
    rect: Rect,
    clip: Rect,
    label: &str,
    color: Color,
) {
    let text = Rect::new(rect.x + 10.0, rect.y, (rect.w - 32.0).max(0.0), TAB_HEIGHT);
    let label = if label.contains(['/', '\\']) {
        ellipsize(frame, label, app.fonts.ui, text.w)
    } else {
        truncate_end(frame, label, app.fonts.ui, text.w)
    };
    ui_text(frame, app, text.x, text, &label, color, text.intersect(clip));
}

/// 绘制当前标签的全部拆分窗格及分隔线。
fn draw_panes(app: &mut App, frame: &mut Frame<'_>) {
    let palette = std::sync::Arc::clone(&app.palette);
    let p = &*palette;
    let body = app.body_rect();
    if app.tabs.is_empty()
        && let Some(err) = app.error.clone()
    {
        let grid = App::grid_rect_for(body);
        let row = Rect::new(grid.x, grid.y, grid.w, app.fonts.terminal_line_height);
        ui_text(frame, app, grid.x, row, &err, p.error, grid);
        return;
    }
    let Some(tab) = app.tabs.get(app.active) else {
        return;
    };
    let (rects, dividers) = app.active_pane_layout();
    let focused_at = tab.pane_at();
    let pane_ids: Vec<u16> = tab.split_order().into_iter().map(|p| p.id).collect();
    let pane_count = pane_ids.len();
    let active_split = app.active_split();
    let zoomed = app.active_tab_zoomed().is_some();
    let broadcasting = app.active_tab_broadcast().is_some();
    let find_bar = app.find_bar_rect();

    for i in 0..pane_count {
        let Some(rect) = rects.get(i).copied().flatten() else {
            continue;
        };
        let pane_id = pane_ids[i];
        let is_active_pane = i == focused_at;
        let pane_focused = app.focused && is_active_pane && app.focus == Focus::Terminal;
        let (ime_cursor, restart_hit) = draw_pane(app, frame, i, rect, is_active_pane, pane_focused);
        if is_active_pane && ime_cursor.is_some() {
            app.ime_cursor = ime_cursor;
        }
        if let Some(button) = restart_hit {
            app.header_hits.push((button, HeaderHit::Restart));
        }
        if broadcasting {
            frame.rect_clipped(Rect::new(rect.x, rect.y, rect.w, 2.0), 0.0, p.warning, rect);
            let border = p.warning.alpha(0.45);
            frame.rect_clipped(
                Rect::new(rect.x, rect.bottom() - 1.0, rect.w, 1.0),
                0.0,
                border,
                rect,
            );
            frame.rect_clipped(Rect::new(rect.x, rect.y, 1.0, rect.h), 0.0, border, rect);
            frame.rect_clipped(
                Rect::new(rect.right() - 1.0, rect.y, 1.0, rect.h),
                0.0,
                border,
                rect,
            );
        } else if zoomed && is_active_pane {
            frame.rect_clipped(Rect::new(rect.x, rect.y, rect.w, 2.0), 0.0, p.accent, rect);
        }

        let flash_alpha = app.external_write_alpha(pane_id);
        let locked = app.is_pane_locked(pane_id);
        if flash_alpha > 0.01 {
            let edge = p.accent.alpha(flash_alpha);
            frame.rect_clipped(Rect::new(rect.x, rect.y, rect.w, 2.0), 0.0, edge, rect);
            frame.rect_clipped(
                Rect::new(rect.x, rect.bottom() - 2.0, rect.w, 2.0),
                0.0,
                edge,
                rect,
            );
            frame.rect_clipped(Rect::new(rect.x, rect.y, 2.0, rect.h), 0.0, edge, rect);
            frame.rect_clipped(
                Rect::new(rect.right() - 2.0, rect.y, 2.0, rect.h),
                0.0,
                edge,
                rect,
            );
        }
        if flash_alpha > 0.01 || locked {
            let find_overlap = find_bar.is_some_and(|bar| {
                bar.right() > rect.right() - 160.0
                    && bar.x < rect.right()
                    && bar.y < rect.y + 44.0
                    && bar.bottom() > rect.y
            });
            let mut badge_right = rect.right() - 10.0;
            let badge_y = if find_overlap {
                rect.y + 42.0
            } else {
                rect.y + 6.0
            };
            let badge_h = 20.0;
            if flash_alpha > 0.01 {
                let text = tr("Agent 写入", "Agent Write");
                let tw = frame.measure(Font::ui(app.fonts.ui_small), text);
                let bw = (tw + 14.0).ceil();
                let badge = Rect::new(badge_right - bw, badge_y, bw, badge_h);
                frame.rect_clipped(badge, RADIUS_ROW, p.accent.alpha(0.24 * flash_alpha), rect);
                ui_text_small(
                    frame,
                    app,
                    badge.x + 7.0,
                    badge,
                    text,
                    p.accent.alpha(flash_alpha),
                    rect,
                );
                badge_right = badge.x - 6.0;
            }
            if locked {
                let text = tr("已锁定", "Locked");
                let tw = frame.measure(Font::ui(app.fonts.ui_small), text);
                let bw = (tw + 14.0).ceil();
                let badge = Rect::new(badge_right - bw, badge_y, bw, badge_h);
                frame.rect_clipped(badge, RADIUS_ROW, p.error.alpha(0.22), rect);
                ui_text_small(frame, app, badge.x + 7.0, badge, text, p.error, rect);
            }
        }
    }
    for div in dividers {
        let color = if active_split == Some(div.index) {
            p.accent
        } else {
            p.border
        };
        frame.rect(div.rect, color);
    }
}

/// 绘制单个终端窗格，返回 `(ime_cursor, restart_button_rect)`。
fn draw_pane(
    app: &App,
    frame: &mut Frame<'_>,
    pane_index: usize,
    card: Rect,
    is_active_pane: bool,
    focused: bool,
) -> (Option<Rect>, Option<Rect>) {
    let p = &*app.palette;
    let Some(group) = app.tabs.get(app.active) else {
        return (None, None);
    };
    let panes = group.split_order();
    let Some(&tab) = panes.get(pane_index) else {
        return (None, None);
    };

    let (cell, lh) = (app.metrics.terminal_cell, app.fonts.terminal_line_height);
    let (ascent, descent) = (app.metrics.terminal.ascent, app.metrics.terminal.descent);
    let view = App::grid_rect_for(card);
    let colors = Colors {
        p,
        reverse: tab.modes.has(Modes::REVERSE),
        min: app.terminal_contrast(),
        bright: app.config.terminal_bold_is_bright == Some(true),
    };
    if colors.reverse {
        frame.rect_clipped(card, 0.0, colors.default_bg(), card);
    }

    let find = app.find.as_ref().filter(|f| f.tab == tab.id);
    let jumped = tab
        .jump
        .and_then(|id| tab.blocks.iter().find(|b| b.id == id));
    let hover_band = if is_active_pane { app.hover_band } else { None };
    let band_clip = Rect::new(card.x, view.y, card.w, view.h);
    let (first, cut) = tab.viewport();
    let origin = view.y - cut * lh;
    let count = tab.grid_rows() as u64 + 2;
    let mut cursor_y = None;
    let mut marks = Vec::new();

    for (r, view_row) in tab.rows_from(first, count).into_iter().enumerate() {
        let y = origin + r as f32 * lh;
        if y >= view.bottom() {
            break;
        }
        let row = Rect::new(view.x, y, view.w, lh);
        draw_band(app, frame, tab, view_row, row, band_clip, hover_band);
        let number = match view_row {
            ViewRow::Line(number) => number,
            ViewRow::Fold(block, hidden) => {
                draw_fold(app, frame, row, (block, hidden), hover_band, view);
                continue;
            }
        };
        if number == tab.history.1 + u64::from(tab.cursor.row) {
            cursor_y = Some(y);
        }
        let Some(line) = tab.line(number) else {
            continue;
        };

        marks.clear();
        if jumped.is_some_and(|b| b.command == number) {
            marks.push((0, usize::from(tab.size.cols), p.current_line));
        }
        if let Some((start, end)) = app.selected_cols_for(tab, number) {
            let sel = if focused {
                p.selection
            } else {
                p.selected_inactive
            };
            marks.push((start, end.min(usize::from(tab.size.cols)), sel));
        }
        if let Some(find) = find {
            let first_idx = find.matches.partition_point(|(_, end)| end.line < number);
            let here = find.matches[first_idx..]
                .iter()
                .take_while(|(start, _)| start.line <= number);
            for (idx, &(start, end)) in (first_idx..).zip(here) {
                let color = if find.current == Some(idx) {
                    p.search_current
                } else {
                    p.search_match
                };
                let from = if start.line == number { start.col } else { 0 };
                let to = if end.line == number {
                    end.col
                } else {
                    usize::from(tab.size.cols)
                };
                marks.push((from, to, color));
            }
        }

        let baseline = baseline_in(row, ascent, descent);
        draw_line(app, frame, &colors, line, row, baseline, &marks, view);

        // 按住 ⌘ 悬停在 OSC 8 或纯文本网址链接上时画强调色下划线（支持折行多段）。
        if let Some(link) = app.hover_link.as_ref().filter(|l| l.tab == tab.id) {
            for &(line_no, start, end) in &link.spans {
                if line_no == number && end > start {
                    let under = Rect::new(
                        view.x + start as f32 * cell,
                        baseline + 2.0,
                        (end - start) as f32 * cell,
                        1.0,
                    );
                    frame.rect_clipped(under, 0.0, p.accent, view);
                }
            }
        }

        if let Some(block) = tab.block_at(number).map(|i| &tab.blocks[i])
            && block.command == number
        {
            draw_outcome(app, frame, block, line, row, view);
        }
    }

    // 吸顶命令行（滚动到某条命令的输出中时盖在顶部并带阴影）。
    if let Some(block) = tab.sticky() {
        draw_sticky(app, frame, tab, &colors, block, card, is_active_pane);
    }

    // 窗格顶部 2px OSC 7501 状态/进度条（分屏多 Agent 并行时直观识别状态）。
    if let Some(status) = &tab.status {
        let bar = match (status.state, status.progress) {
            (StatusState::Blocked, _) => Some((card.w, p.warning)),
            (StatusState::Error, _) => Some((card.w, p.error)),
            (_, Some(pct)) => Some((card.w * (f32::from(pct.min(100)) / 100.0), p.accent)),
            _ => None,
        };
        if let Some((w, color)) = bar
            && w > 0.5
        {
            frame.rect_clipped(Rect::new(card.x, card.y, w, 2.0), 0.0, color, card);
        }
    }

    // 查找匹配刻度（滚动条轨道上）。
    if let Some(find) = find {
        draw_find_marks(frame, app, tab, find, card, view);
    }

    // 右侧滚动条滑块。
    if let Some(thumb) = app.scrollbar_thumb_for(tab, card) {
        let color = if matches!(app.drag, crate::app::Drag::Scrollbar) && is_active_pane {
            p.scrollbar_active
        } else {
            p.scrollbar
        };
        frame.rect_clipped(thumb, 2.0, color, card);
    }

    // 终端已退出或断开时的底部提示 + 「重新启动」按钮。
    if tab.ended.is_some() || app.crashed {
        if let Some(y) = cursor_y {
            let blank = tab
                .rows
                .get(usize::from(tab.cursor.row))
                .is_none_or(|line| line.trimmed().is_empty());
            let y = (y + if blank { 0.0 } else { lh }).min(view.bottom() - lh);
            let row = Rect::new(view.x, y, view.w, lh);
            let btn = draw_end_notice(app, frame, tab, row, view, is_active_pane);
            return (None, btn);
        }
        return (None, None);
    }

    // 光标与输入法组字。
    let Some(y) = cursor_y else {
        return (None, None);
    };
    let cursor = tab.cursor;
    let Some(line) = tab.rows.get(usize::from(cursor.row)) else {
        return (None, None);
    };
    let x = view.x + f32::from(cursor.col) * cell;
    let at = Rect::new(
        x,
        y,
        cell * width_at(line, usize::from(cursor.col)) as f32,
        lh,
    );
    let preedit = if focused {
        app.preedit_at(Focus::Terminal)
    } else {
        ""
    };
    let start = preedit_x(x, preedit, cell, view.right());
    let mut anchor = start;
    if !preedit.is_empty() {
        let baseline = baseline_in(at, ascent, descent);
        anchor = draw_preedit(app, frame, (start, y), baseline, view).unwrap_or(start);
    } else if cursor.visible && tab.settle.is_none() {
        draw_cursor(app, frame, &colors, tab, at, focused, view);
    }
    let ime = focused.then(|| Rect::new(anchor.max(view.x), y, cell, lh));
    (ime, None)
}

/// 命令块色带颜色（与 Winc 一致）。
fn band_color(p: &Palette, block: &Block) -> Option<Color> {
    block.output?;
    Some(match block.exit {
        _ if block.running() => p.text_dim,
        Some(0) => p.git_added.alpha(SUCCESS_BAND_ALPHA),
        Some(_) => p.error,
        None => p.text_dim,
    })
}

/// 命令块左侧色带。
fn draw_band(
    app: &App,
    frame: &mut Frame<'_>,
    tab: &TermTab,
    row: ViewRow,
    at: Rect,
    card: Rect,
    hover_band: Option<usize>,
) {
    let index = match row {
        ViewRow::Fold(block, _) => Some(block),
        ViewRow::Line(line) => tab.block_at(line),
    };
    let Some(block) = index.and_then(|i| tab.blocks.get(i)) else {
        return;
    };
    let Some(color) = band_color(&app.palette, block) else {
        return;
    };
    let line = row.line(tab);
    let last = match row {
        ViewRow::Fold(..) => true,
        ViewRow::Line(l) => l + 1 == tab.block_end(block),
    };
    let top = if line == block.prompt { 2.0 } else { 0.0 };
    let bottom = if last { 2.0 } else { 0.0 };
    let lit = index.is_some() && index == hover_band;
    let (w, color) = if lit {
        (MARK_W + 1.0, color.alpha(1.0))
    } else {
        (MARK_W, color)
    };
    let bar = Rect::new(card.x + BAND_X, at.y + top, w, (at.h - top - bottom).max(0.0));
    frame.rect_clipped(bar, 0.0, color, card);
}

/// 折叠行胶囊：「⋯ 1 284 行」（与 Winc 三段间距排版一致）。
fn draw_fold(
    app: &App,
    frame: &mut Frame<'_>,
    row: Rect,
    (block, hidden): (usize, u64),
    hover_band: Option<usize>,
    clip: Rect,
) {
    let p = &*app.palette;
    let lit = hover_band == Some(block);
    let (fill, color) = if lit {
        (p.selected, p.text)
    } else {
        (p.hover, p.text_muted)
    };
    let count = group_digits(hidden);
    let parts = ["⋯", count.as_str(), tr("行", "lines")];
    let gaps = [6.0, 3.0, 0.0];
    let widths = parts.map(|part| frame.measure(Font::ui(app.fonts.ui), part));
    let pad = 8.0;
    let w = pad * 2.0 + widths.iter().sum::<f32>() + gaps.iter().sum::<f32>();
    let pill = Rect::new(row.x, row.y + 2.0, w, (row.h - 4.0).max(1.0));
    frame.rect_clipped(pill, RADIUS_ROW, fill, clip);
    let mut x = row.x + pad;
    for ((part, width), gap) in parts.iter().zip(widths).zip(gaps) {
        ui_text(frame, app, x, row, part, color, clip);
        x += width + gap;
    }
}

/// 数字按三位一组用空格分开：`1 284`。
fn group_digits(n: u64) -> String {
    let digits = n.to_string();
    let mut out = String::with_capacity(digits.len() + digits.len() / 3);
    for (i, c) in digits.chars().enumerate() {
        if i > 0 && (digits.len() - i).is_multiple_of(3) {
            out.push(' ');
        }
        out.push(c);
    }
    out
}

/// 命令行右端结果与耗时：`✓ 12.4 s`、`✗ 1  0.8 s`（与 Winc 一致）。
fn draw_outcome(
    app: &App,
    frame: &mut Frame<'_>,
    block: &Block,
    line: &Line,
    row: Rect,
    clip: Rect,
) {
    let p = &*app.palette;
    let Some(exit) = block.exit.filter(|_| block.output.is_some()) else {
        return;
    };
    let duration = block
        .duration
        .filter(|&ms| ms >= MIN_SHOWN_DURATION)
        .map(format_duration);
    if exit == 0 && block.duration.is_none_or(|d| d < 1000) {
        return;
    }
    let code = (exit != 0).then(|| exit.to_string());
    let measure = |frame: &mut Frame<'_>, s: &str| frame.measure(Font::ui(app.fonts.ui), s);
    let icon = 10.0;
    let code_w = code.as_deref().map_or(0.0, |c| measure(frame, c) + 4.0);
    let time_w = duration.as_deref().map_or(0.0, |d| measure(frame, d) + 8.0);
    let w = icon + code_w + time_w;
    let x = row.right() - w - 4.0;
    let used =
        cells(line.trimmed()).map(|(_, w)| w).sum::<usize>() as f32 * app.metrics.terminal_cell;
    if row.x + used + 2.0 * app.metrics.terminal_cell > x {
        return;
    }
    let icon_center = (x + icon / 2.0, row.y + row.h / 2.0);
    let color = if exit == 0 { p.git_added } else { p.error };
    if exit == 0 {
        icons::check(frame, icon_center, 8.0, color, clip);
    } else {
        icons::close(frame, icon_center, 6.0, color, clip);
    }
    let mut tx = x + icon + 4.0;
    if let Some(code) = &code {
        ui_text(frame, app, tx, row, code, color, clip);
        tx += code_w;
    }
    if let Some(duration) = &duration {
        ui_text(frame, app, tx + 4.0, row, duration, p.text_dim, clip);
    }
}

/// 吸顶命令行：带 6px 下阴影与左侧色带，悬停时亮起，点击跳回该命令顶部（与 Winc 一致）。
fn draw_sticky(
    app: &App,
    frame: &mut Frame<'_>,
    tab: &TermTab,
    colors: &Colors<'_>,
    index: usize,
    card: Rect,
    is_active_pane: bool,
) {
    let p = &*app.palette;
    let view = App::grid_rect_for(card);
    let lh = app.fonts.terminal_line_height;
    let block = &tab.blocks[index];
    let band = app.sticky_band_for(card);
    let covered = frame.covered(band, 0.0);
    let content = Rect::new(card.x, band.y, card.w, card.bottom() - band.y);
    frame.within(content, |frame| {
        frame.shadow(band, 0.0, 6.0, 0.0, p.shadow, Some(covered));
    });
    frame.surface_clipped(band, 0.0, colors.default_bg(), card);
    let row = Rect::new(view.x, band.bottom() - lh, view.w, lh);
    let clip = Rect::new(view.x, band.y, view.w, band.h);
    if is_active_pane && app.hover_sticky {
        let hover = Rect::new(view.x - 4.0, row.y, view.w + 4.0, lh);
        frame.rect_clipped(hover, RADIUS_ROW, p.hover, band);
    }
    if let Some(color) = band_color(p, block) {
        let bar = Rect::new(card.x + BAND_X, row.y + 2.0, MARK_W, (lh - 4.0).max(0.0));
        frame.rect_clipped(bar, 0.0, color, band);
    }
    let baseline = baseline_in(
        row,
        app.metrics.terminal.ascent,
        app.metrics.terminal.descent,
    );
    match tab.sticky_line(index) {
        Some(line) => {
            draw_line(app, frame, colors, line, row, baseline, &[], clip);
            draw_outcome(app, frame, block, line, row, clip);
        }
        None => {
            let text = format!("$ {}", block.text);
            ui_text(frame, app, view.x, row, &text, p.text_muted, clip);
        }
    }
}

/// 终端结束提示与「重新启动」按钮（含回车键图标，与 Winc 一致）。
fn draw_end_notice(
    app: &App,
    frame: &mut Frame<'_>,
    tab: &TermTab,
    row: Rect,
    clip: Rect,
    is_active_pane: bool,
) -> Option<Rect> {
    let p = &*app.palette;
    let (note, color) = if app.crashed {
        (tr("终端辅助进程已退出", "Terminal helper exited").to_owned(), p.error)
    } else {
        match tab.ended? {
            TabEnd::Exited(code) => (if is_en() { format!("Process exited (code {code})") } else { format!("进程已退出（退出码 {code}）") }, p.text_dim),
            TabEnd::Disconnected => (tr("终端连接已断开", "Terminal disconnected").to_owned(), p.error),
        }
    };
    frame.surface_clipped(row, 0.0, p.editor_bg, clip);
    ui_text(frame, app, row.x, row, &note, color, clip);
    let label = tr("重新启动", "Restart");
    let note_w = frame.measure(Font::ui(app.fonts.ui), &note);
    let label_w = frame.measure(Font::ui(app.fonts.ui), label);
    let button = Rect::new(
        row.x + note_w + 10.0,
        row.y,
        label_w + RESTART_ICON + 12.0,
        row.h,
    );
    let hovered = is_active_pane && app.hover == Some(HeaderHit::Restart);
    let fill = if hovered { p.hover } else { p.tab_fill };
    frame.rect_clipped(button, RADIUS_ROW, fill, clip);
    let icon = (
        button.x + 6.0 + icons::RETURN_KEY_WIDTH / 2.0,
        button.y + button.h / 2.0,
    );
    icons::return_key(frame, icon, p.text, clip);
    ui_text(frame, app, button.x + 6.0 + RESTART_ICON, row, label, p.text, clip);
    is_active_pane.then_some(button)
}

/// 滚动条轨道上的查找匹配刻度（与 Winc 一致）。
fn draw_find_marks(
    frame: &mut Frame<'_>,
    app: &App,
    tab: &TermTab,
    find: &TermFind,
    card: Rect,
    view: Rect,
) {
    const MAX_MARKS: usize = 2000;
    const MARK_SIZE: (f32, f32) = (4.0, 2.0);
    let p = &*app.palette;
    let lh = app.fonts.terminal_line_height;
    let content = (tab.display_len() as f32 * lh).max(view.h).max(1.0);
    let x = card.right() - 2.0 - MARK_SIZE.0;
    let clip = Rect::new(card.x, view.y, card.w, view.h);
    let mark = |frame: &mut Frame<'_>, at: usize, color: Color| {
        let display = tab.display_of(find.matches[at].0.line) as f32;
        let y = view.y + display * lh / content * view.h;
        frame.rect_clipped(Rect::new(x, y, MARK_SIZE.0, MARK_SIZE.1), 0.0, color, clip);
    };
    let step = (find.matches.len() / MAX_MARKS).max(1);
    for at in (0..find.matches.len()).step_by(step) {
        mark(frame, at, p.search_current);
    }
    if let Some(current) = find.current.filter(|&i| i < find.matches.len()) {
        mark(frame, current, p.accent);
    }
}

/// 查找条：浮在内容区右上角，与 Winc 查找条完全一致（`Aa`/`ab`/`.*` 开关、计数、真实光标）。
fn draw_find(app: &mut App, frame: &mut Frame<'_>) {
    let palette = std::sync::Arc::clone(&app.palette);
    let p = &*palette;
    let Some(bar) = app.find_bar_rect() else {
        return;
    };
    let Some(mut find) = app.find.take() else {
        return;
    };
    let focused = app.focused && app.focus == Focus::Find;
    let covered = frame.covered(bar, RADIUS_TAB);
    let edge = bar.inset(-1.0, -1.0);
    frame.rect_except(edge, RADIUS_TAB + 1.0, p.popup_border, covered);
    frame.rounded(bar, RADIUS_TAB, p.popup_bg);

    let inset = (bar.h - BUTTON_SMALL) / 2.0;
    let button = |i: f32| {
        let x = bar.right() - inset - BUTTON_SMALL - i * (BUTTON_SMALL + BUTTON_GAP);
        Rect::new(x, bar.y + inset, BUTTON_SMALL, BUTTON_SMALL)
    };
    let (close, next, previous) = (button(0.0), button(1.0), button(2.0));
    let hovered = |hit: HeaderHit| app.hover == Some(hit);
    let can_step = !find.matches.is_empty();
    let step = if can_step { p.text_muted } else { p.text_dim };
    draw_button(
        frame,
        p,
        previous,
        bar,
        can_step && hovered(HeaderHit::FindPrev),
        false,
    );
    draw_button(
        frame,
        p,
        next,
        bar,
        can_step && hovered(HeaderHit::FindNext),
        false,
    );
    draw_button(frame, p, close, bar, hovered(HeaderHit::FindClose), false);
    icons::chevron(
        frame,
        center(previous),
        8.0,
        icons::Direction::Up,
        step,
        bar,
    );
    icons::chevron(
        frame,
        center(next),
        8.0,
        icons::Direction::Down,
        step,
        bar,
    );
    icons::close(frame, center(close), 7.0, p.text_muted, bar);

    let option = |i: f32| {
        let x = previous.x - 6.0 - (3.0 - i) * (TOGGLE_W + BUTTON_GAP) + BUTTON_GAP;
        Rect::new(x, previous.y, TOGGLE_W, BUTTON_SMALL)
    };
    let options = [
        (option(0.0), find.case_sensitive, HeaderHit::FindCase),
        (option(1.0), find.whole_word, HeaderHit::FindWord),
        (option(2.0), find.regex, HeaderHit::FindRegex),
    ];
    let show_options = bar.w >= FIND_OPTIONS_MIN;
    if show_options {
        draw_search_options(
            app,
            frame,
            options.map(|(rect, on, hit)| (rect, on, hovered(hit))),
            bar,
        );
    }

    let count = match (
        find.field.text().is_empty(),
        find.matches.len(),
        find.current,
    ) {
        (true, ..) => String::new(),
        _ if find.invalid => tr("正则无效", "Invalid regex").to_owned(),
        (false, 0, _) if !find.loaded => tr("查找中…", "Searching…").to_owned(),
        (false, 0, _) => tr("无结果", "No results").to_owned(),
        (false, n, Some(i)) => format!("{}/{n}", i + 1),
        (false, n, None) => format!("{n}"),
    };
    let failed = find.invalid || (!count.is_empty() && find.loaded && !can_step);
    let count_color = if failed { p.error } else { p.text_dim };
    let right = if show_options {
        options[0].0.x - 6.0
    } else {
        previous.x - 6.0
    };
    let count_x = right - frame.measure(Font::ui(app.fonts.ui_small), &count);
    ui_text_small(frame, app, count_x, bar, &count, count_color, bar);
    let text_right = if count.is_empty() {
        right
    } else {
        count_x - 10.0
    };
    let left = bar.x + 12.0;
    let field_rect = Rect::new(left, bar.y, (text_right - left).max(0.0), bar.h);
    let caret = draw_bar_field(app, frame, field_rect, &mut find.field, tr("查找", "Find"), focused);
    if focused && caret.is_some() {
        app.ime_cursor = caret;
    }
    app.find = Some(find);

    // 排在命中列表最前，覆盖下方内容。
    let mut hits: Vec<(Rect, HeaderHit)> = options
        .into_iter()
        .filter(|_| show_options)
        .map(|(rect, _, hit)| (rect, hit))
        .collect();
    hits.extend([
        (previous, HeaderHit::FindPrev),
        (next, HeaderHit::FindNext),
        (close, HeaderHit::FindClose),
        (bar, HeaderHit::FindBar),
    ]);
    app.header_hits.splice(0..0, hits);
}

/// 返回标签组内最紧要的 OSC 7501 程序状态（优先级：Blocked > Error > Working/带进度 > Done）。
pub(in crate::view) fn group_status(tab: &TermTab) -> Option<&ProgramStatus> {
    tab.panes()
        .filter_map(|p| p.status.as_ref())
        .filter(|s| s.state != StatusState::Idle || s.progress.is_some())
        .max_by_key(|s| match s.state {
            StatusState::Blocked => 4u8,
            StatusState::Error => 3,
            StatusState::Working => 2,
            StatusState::Done => 1,
            StatusState::Idle => 0,
        })
}

const NOTICE_MARGIN: f32 = 8.0;
const NOTICE_ICON_X: f32 = 16.0;
const NOTICE_TEXT_X: f32 = 30.0;
const NOTICE_H: f32 = 36.0;
const NOTICE_LINE_HEIGHT_RATIO: f32 = 1.4;

/// 计算右上角 Toast 卡片的基准顶部 Y 坐标（若右上角打开了查找条则自动下移避让）。
fn toast_base_top(app: &App, body: Rect) -> f32 {
    if app
        .find_bar_rect()
        .is_some_and(|bar| bar.right() > body.right() - 40.0 && bar.y < body.y + 60.0)
    {
        body.y + NOTICE_MARGIN + 44.0
    } else {
        body.y + NOTICE_MARGIN
    }
}

/// 正在进行 SSH 远端文件上传时，在右上角复用 Toast 卡片显示实时进度条、速率与取消按钮。
fn draw_upload_toast(app: &mut App, frame: &mut Frame<'_>) -> Option<Rect> {
    if app.tabs.is_empty() {
        return None;
    }
    let up = app.upload_progress.clone()?;
    if !up.visible() {
        return None;
    }

    let palette = std::sync::Arc::clone(&app.palette);
    let p = &*palette;
    let body = app.body_rect();
    let (size, small) = (app.fonts.ui, app.fonts.ui_small);

    let raw_title = if up.file_count > 1 {
        if is_en() { format!("Uploading to {} ({}/{})", up.host, up.file_index + 1, up.file_count) } else { format!("正在上传到 {} ({}/{})", up.host, up.file_index + 1, up.file_count) }
    } else {
        if is_en() { format!("Uploading to {}", up.host) } else { format!("正在上传到 {}", up.host) }
    };
    let pct = if up.total > 0 {
        ((up.sent as f64 / up.total as f64) * 100.0).clamp(0.0, 100.0) as u32
    } else {
        0
    };
    let sent_s = crate::app::paste::format_size(up.sent);
    let total_s = crate::app::paste::format_size(up.total);
    let speed = if up.bytes_per_sec >= 1.0 {
        format!(" · {}/s", crate::app::paste::format_size(up.bytes_per_sec as u64))
    } else {
        String::new()
    };
    let raw_detail = format!("{} · {sent_s} / {total_s} ({pct}%){speed}", up.file_name);

    let close_w = BUTTON_SMALL + 6.0;
    let pad = NOTICE_TEXT_X + 16.0;
    let max_room = (body.w - 2.0 * NOTICE_MARGIN - 20.0 - pad - close_w).clamp(120.0, 480.0);
    let title = truncate_end(frame, &raw_title, size, max_room);
    let detail = truncate_end(frame, &raw_detail, small, max_room);
    let text_w = frame
        .measure(Font::ui(size), &title)
        .max(frame.measure(Font::ui(small), &detail));
    let max_w = (body.w - 2.0 * NOTICE_MARGIN).max(160.0);
    let width = (text_w + pad + close_w).ceil().clamp(220.0_f32.min(max_w), max_w);
    let detail_h = (small * NOTICE_LINE_HEIGHT_RATIO).round();
    let progress_pad = 6.0;
    let height = NOTICE_H + detail_h + progress_pad;
    let top = toast_base_top(app, body);
    let x = (body.right() - NOTICE_MARGIN - width)
        .max(body.x + NOTICE_MARGIN)
        .round();
    let rect = Rect::new(x, top.round(), width, height);
    let line_h = (size * NOTICE_LINE_HEIGHT_RATIO).round();
    let title_row = Rect::new(rect.x, rect.y + (NOTICE_H - line_h) / 2.0, rect.w, line_h);
    let detail_row = Rect::new(rect.x, title_row.bottom(), rect.w, detail_h);

    draw_card_frame(frame, p, rect, RADIUS_BAR);
    frame.rounded(rect, RADIUS_BAR, p.popup_bg);

    let icon_center = (rect.x + NOTICE_ICON_X, title_row.y + title_row.h / 2.0);
    icons::remote(frame, icon_center, p.accent, rect);

    let text_x = rect.x + NOTICE_TEXT_X;
    ui_text(frame, app, text_x, title_row, &title, p.text, rect);
    ui_text_small(frame, app, text_x, detail_row, &detail, p.text_muted, rect);

    let track = Rect::new(rect.x + 6.0, rect.bottom() - 4.0, (rect.w - 12.0).max(0.0), 2.5);
    frame.rounded(track, 1.25, p.border);
    let ratio = if up.total > 0 {
        (up.sent as f32 / up.total as f32).clamp(0.0, 1.0)
    } else {
        0.0
    };
    if ratio > 0.0 && track.w > 0.0 {
        let fill_w = (track.w * ratio).max(2.5).min(track.w);
        frame.rounded(Rect::new(track.x, track.y, fill_w, track.h), 1.25, p.accent);
    }

    let close = Rect::new(
        rect.right() - 6.0 - BUTTON_SMALL,
        rect.y + (rect.h - 4.0 - BUTTON_SMALL) / 2.0,
        BUTTON_SMALL,
        BUTTON_SMALL,
    );
    let hovered = app.hover == Some(HeaderHit::CancelUpload);
    draw_button(frame, p, close, rect, hovered, false);
    icons::close(
        frame,
        center(close),
        6.0,
        if hovered { p.text } else { p.text_muted },
        close,
    );
    app.header_hits.push((close, HeaderHit::CancelUpload));
    Some(rect)
}

/// 有活跃终端标签时，在右上角绘制对齐 Winc 标准样式的 Toast 提示卡（左侧状态图标、白/深底浮卡、
/// 正文+淡色说明双行布局、右侧关闭按钮，6 秒后自动消失）。
fn draw_error_toast(app: &mut App, frame: &mut Frame<'_>, above: Option<Rect>) {
    if app.tabs.is_empty() {
        return;
    }
    let Some(err) = app.error.clone() else {
        return;
    };

    let palette = std::sync::Arc::clone(&app.palette);
    let p = &*palette;
    let body = app.body_rect();
    let (size, small) = (app.fonts.ui, app.fonts.ui_small);
    let (raw_msg, raw_detail) = match err.split_once('：') {
        Some((head, tail)) if !head.trim().is_empty() && !tail.trim().is_empty() => {
            (head.trim(), Some(tail.trim()))
        }
        _ => (err.as_str(), None),
    };
    let is_success = err.starts_with("已上传至") || err.starts_with("剪贴板图片已保存") || err.starts_with("Uploaded to") || err.starts_with("Clipboard image saved");
    let is_warning = err.contains("已回退") || err.contains("等待") || err.contains("Fell back") || err.contains("Waiting");

    let close_w = BUTTON_SMALL + 6.0;
    let pad = NOTICE_TEXT_X + 16.0;
    let max_room = (body.w - 2.0 * NOTICE_MARGIN - 20.0 - pad - close_w)
        .clamp(80.0, 480.0);
    let message = truncate_end(frame, raw_msg, size, max_room);
    let detail = raw_detail.map(|d| truncate_end(frame, d, small, max_room));
    let text_w = frame.measure(Font::ui(size), &message).max(
        detail
            .as_ref()
            .map_or(0.0, |d| frame.measure(Font::ui(small), d)),
    );
    let width = (text_w + pad + close_w).ceil();
    let detail_h = detail
        .as_ref()
        .map_or(0.0, |_| (small * NOTICE_LINE_HEIGHT_RATIO).round());
    let height = NOTICE_H + detail_h;
    let top = above.map_or_else(|| toast_base_top(app, body), |r| r.bottom() + NOTICE_MARGIN);
    let x = (body.right() - NOTICE_MARGIN - width)
        .max(body.x + NOTICE_MARGIN)
        .round();
    let rect = Rect::new(x, top.round(), width, height);
    let line_h = (size * NOTICE_LINE_HEIGHT_RATIO).round();
    let message_row = Rect::new(rect.x, rect.y + (NOTICE_H - line_h) / 2.0, rect.w, line_h);

    draw_card_frame(frame, p, rect, RADIUS_BAR);
    frame.rounded(rect, RADIUS_BAR, p.popup_bg);

    let icon_center = (rect.x + NOTICE_ICON_X, message_row.y + message_row.h / 2.0);
    if is_success {
        icons::check(frame, icon_center, 8.0, p.git_added, rect);
    } else if is_warning {
        icons::warning(frame, icon_center, p.warning, rect);
    } else {
        icons::error(frame, icon_center, p.error, rect);
    }

    let text_x = rect.x + NOTICE_TEXT_X;
    ui_text(frame, app, text_x, message_row, &message, p.text, rect);
    if let Some(detail) = &detail {
        let row = Rect::new(rect.x, message_row.bottom(), rect.w, detail_h);
        ui_text_small(frame, app, text_x, row, detail, p.text_muted, rect);
    }

    let close = Rect::new(
        rect.right() - 6.0 - BUTTON_SMALL,
        rect.y + (rect.h - BUTTON_SMALL) / 2.0,
        BUTTON_SMALL,
        BUTTON_SMALL,
    );
    let hovered = app.hover == Some(HeaderHit::DismissError);
    draw_button(frame, p, close, rect, hovered, false);
    icons::close(
        frame,
        center(close),
        6.0,
        if hovered { p.text } else { p.text_muted },
        close,
    );
    app.header_hits.push((close, HeaderHit::DismissError));
}
