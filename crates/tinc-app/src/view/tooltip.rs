//! 悬停工具提示模块（独立于编辑器业务，对齐 Winc `view/tooltip.rs` 样式与动画节奏）：
//! 统一处理顶栏按钮、设置页按钮的延迟淡入与离开平滑淡出，以及 `⌘+悬停` 链接地址与标签状态提示卡。

use crate::i18n::tr;
use cpui_render::{Font, Frame, Rect};
use winc_pty::protocol::{ProgramStatus, StatusKind, StatusState};

use super::*;
use crate::app::{App, Drag, HeaderHit};
use crate::theme::RADIUS_ROW;

/// 工具提示单行高度（逻辑像素，与 Winc `view/tooltip.rs::TIP_LINE` 一致）。
pub(in crate::view) const TIP_LINE: f32 = 18.0;

/// 统一绘制当前活动层（设置浮层或主窗口）的悬停工具提示。
pub(in crate::view) fn draw(app: &mut App, frame: &mut Frame<'_>) {
    if !matches!(app.drag, Drag::None) {
        return;
    }

    // 主窗口下的即时提示：`⌘+悬停` 链接地址卡。
    if !app.settings.open
        && let Some(link) = app.hover_link.clone()
    {
        let lh = app.fonts.terminal_line_height;
        let anchor = Rect::new(app.mouse.0 - 8.0, app.mouse.1 - lh * 0.5, 16.0, lh);
        let hint = if cfg!(target_os = "macos") {
            tr("⌘ 点击打开", "⌘+Click to open")
        } else {
            tr("Ctrl+点击打开", "Ctrl+Click to open")
        };
        draw_card(app, frame, anchor, &link.label, Some(hint), 1.0);
        return;
    }

    // 鼠标离开按钮后在原位置平滑淡出。
    if let Some((rect, label, shortcut, at)) = app.tooltip.leaving {
        let opacity = app.tooltip_fade_out(at);
        if opacity > 0.01 {
            draw_card(app, frame, rect, label, shortcut, opacity);
        }
    }

    // 主窗口标签的 OSC 7501 状态即时提示。
    if !app.settings.open
        && let Some(HeaderHit::Tab(i)) = app.hover
        && let Some(status) = app.tabs.get(i).and_then(terminal::group_status)
        && let Some(&rect) = app.tab_rects.get(i)
    {
        let tip = format_status_tip(status);
        draw_card(app, frame, rect, &tip, None, 1.0);
        return;
    }

    // 按钮延迟淡入提示（顶栏与设置页共用同一套状态机）。
    let opacity = app.tooltip_opacity();
    if opacity <= 0.01 {
        return;
    }
    let Some((rect, label, shortcut)) = active_button_tip(app) else {
        return;
    };
    app.tooltip.shown = true;
    app.tooltip.last = Some((rect, label, shortcut));
    draw_card(app, frame, rect, label, shortcut, opacity);
}

/// 解析当前悬停按钮对应的 `(锚点矩形, 文案, 可选快捷键)`。
fn active_button_tip(app: &App) -> Option<(Rect, &'static str, Option<&'static str>)> {
    if app.settings.open {
        let hit = app.settings.hover?;
        let (label, shortcut) = App::settings_tooltip_spec(hit)?;
        let rect = app.settings.rect_of(hit)?;
        Some((rect, label, shortcut))
    } else if let Some(hit) = app.agent_panel.hover {
        let (label, shortcut) = app.agent_panel_tooltip_spec(hit)?;
        let rect = app.agent_panel.rect_of(hit)?;
        Some((rect, label, shortcut))
    } else {
        let hit = app.hover?;
        let (label, shortcut) = App::tooltip_spec(hit)?;
        let &(rect, _) = app.header_hits.iter().find(|&&(_, h)| h == hit)?;
        Some((rect, label, shortcut))
    }
}

/// 将 OSC 7501 状态格式化为标签悬停提示文案。
fn format_status_tip(status: &ProgramStatus) -> String {
    let mut parts = Vec::new();
    if let Some(app) = status.app.as_deref().filter(|v| !v.is_empty()) {
        parts.push(app.to_owned());
    }
    let state_text = match (status.state, status.kind) {
        (StatusState::Blocked, Some(StatusKind::Permission)) => tr("等待批准", "Waiting for approval"),
        (StatusState::Blocked, Some(StatusKind::Question)) => tr("等待回答", "Waiting for answer"),
        (StatusState::Blocked, Some(StatusKind::Auth)) => tr("等待认证", "Waiting for auth"),
        (StatusState::Blocked, None) => tr("等待处理", "Waiting for action"),
        (StatusState::Error, _) => tr("出错", "Error"),
        (StatusState::Working, _) => tr("运行中", "Running"),
        (StatusState::Done, _) => tr("已完成", "Done"),
        (StatusState::Idle, _) => tr("空闲", "Idle"),
    };
    if let Some(pct) = status.progress {
        parts.push(format!("{state_text} {pct}%"));
    } else {
        parts.push(state_text.to_owned());
    }
    if let Some(title) = status.title.as_deref().filter(|v| !v.is_empty()) {
        parts.push(title.to_owned());
    }
    if let Some(msg) = status.msg.as_deref().filter(|v| !v.is_empty()) {
        parts.push(msg.to_owned());
    }
    parts.join(" · ")
}

/// 绘制单个工具提示卡片：单行高 26px、左右留白 10px、快捷键右对齐间距 16px，居中贴在锚点下方 6px
/// （下方放不下时自动翻到上方）。
pub(in crate::view) fn draw_card(
    app: &App,
    frame: &mut Frame<'_>,
    button: Rect,
    label: &str,
    shortcut: Option<&str>,
    opacity: f32,
) {
    let p = &*app.palette;
    let font = Font::ui(app.fonts.ui_small);
    let (win_w, win_h) = app.window_size;
    let shortcut_w = shortcut.map_or(0.0, |s| frame.measure(font, s));
    let extra = if shortcut.is_some() { 16.0 + shortcut_w } else { 0.0 };
    let max_label_w = (win_w - 36.0 - extra).clamp(80.0, 420.0);
    let display_label = truncate_end(frame, label, app.fonts.ui_small, max_label_w);
    let label_w = frame.measure(font, &display_label);
    let width = (label_w + extra + 20.0).ceil();
    let height = 8.0 + TIP_LINE;
    let x = (button.x + (button.w - width) / 2.0).clamp(4.0, (win_w - width - 4.0).max(4.0));
    let down = button.bottom() + 6.0;
    let y = if down + height <= win_h {
        down
    } else {
        (button.y - 6.0 - height).max(4.0)
    };
    let rect = Rect::new(x.round(), y.round(), width, height);

    frame.with_opacity(opacity, |frame| {
        draw_card_frame(frame, p, rect, RADIUS_ROW);
        frame.rounded(rect, RADIUS_ROW, p.popup_bg);
        let row = Rect::new(rect.x, rect.y + 4.0, rect.w, TIP_LINE);
        ui_text_small(frame, app, rect.x + 10.0, row, &display_label, p.text, rect);
        if let Some(key) = shortcut {
            let sx = rect.right() - 10.0 - shortcut_w;
            ui_text_small(frame, app, sx, row, key, p.text_dim, rect);
        }
    });
}
