//! Agent 面板左侧边栏绘制（参考 Winc `view/workspace/sidebar.rs`）：
//! 全高贴左停靠在窗口左侧，使用 `p.frame_bg` 底色与 `1px` 右边线，顶部 `TOP_BAR` 留给红绿灯与
//! 固定边栏开关按钮，其下为紧凑头部与双行紧凑窗格列表（行内浮动动作以图标按钮 + 工具提示呈现）。

use crate::i18n::{is_en, tr};
use std::f32::consts::PI;

use cpui_render::{Color, Font, Frame, Rect, Stroke};
use winc_pty::protocol::{StatusKind, StatusState};

use super::*;
use crate::app::agent_panel::{AgentPanelEntry, AgentPanelHit};
use crate::app::{App, Drag, Focus};
use crate::icons;
use crate::theme::{BUTTON_SMALL, RADIUS_ROW, SIDEBAR_HEADER, TOP_BAR};

const PAD_X: f32 = 10.0;
const ROW_H: f32 = 50.0;
const ROW_GAP: f32 = 4.0;

/// 绘制左侧 Agent 面板边栏，并更新边栏命中列表。
pub(super) fn draw(app: &mut App, frame: &mut Frame<'_>) {
    app.agent_panel.hits.clear();
    let visible_w = app.agent_sidebar_visible_w();
    if visible_w <= 0.0 {
        return;
    }

    let entries = app.agent_panel_entries();
    if !entries.is_empty() && app.agent_panel.selected >= entries.len() {
        app.agent_panel.selected = entries.len() - 1;
    }

    let palette = std::sync::Arc::clone(&app.palette);
    let p = &*palette;
    let win_h = app.window_size.1.max(0.0);
    let full_w = app.agent_sidebar_full_w();
    let side_x = visible_w - full_w;
    let clip = Rect::new(0.0, 0.0, visible_w, win_h);
    let panel = Rect::new(side_x, 0.0, full_w, win_h);

    // 优先注册右边缘 6px 拖拽热区，确保调宽手感与 Winc 一致。
    if let Some(splitter) = app.agent_sidebar_splitter() {
        app.agent_panel.hits.push((splitter, AgentPanelHit::Resize));
    }

    let picking_target = app.agent_panel.pending_payload.is_some();

    frame.within(clip, |frame| {
        frame.surface_clipped(panel, 0.0, p.frame_bg, clip);

        // 边栏头部（紧贴 TOP_BAR 下方，高度对齐 Winc SIDEBAR_HEADER = 32px）。
        let header = Rect::new(panel.x, TOP_BAR, panel.w, SIDEBAR_HEADER);
        let mut right_x = header.right() - PAD_X;

        if picking_target {
            let close = Rect::new(
                right_x - BUTTON_SMALL,
                header.y + (header.h - BUTTON_SMALL) / 2.0,
                BUTTON_SMALL,
                BUTTON_SMALL,
            );
            draw_button(
                frame,
                p,
                close,
                header.intersect(clip),
                app.agent_panel.hover == Some(AgentPanelHit::Close),
                false,
            );
            icons::close(frame, center(close), 6.5, p.text_muted, header.intersect(clip));
            let hit = close.intersect(clip);
            if hit.w > 0.0 && hit.h > 0.0 {
                app.agent_panel.hits.push((hit, AgentPanelHit::Close));
            }
            right_x = close.x - 6.0;
        } else {
            let filter_label = if app.agent_panel.agents_only {
                tr("仅 Agent", "Agents")
            } else {
                tr("全部", "All")
            };
            let fw = frame.measure(Font::ui(app.fonts.ui_small), filter_label);
            let pill_w = (fw + 12.0).ceil();
            let pill_h = 20.0;
            let filter_btn = Rect::new(
                right_x - pill_w,
                header.y + (header.h - pill_h) / 2.0,
                pill_w,
                pill_h,
            );
            let hovered = app.agent_panel.hover == Some(AgentPanelHit::FilterAgents);
            let on = app.agent_panel.agents_only;
            let fill = if on {
                if hovered {
                    p.accent.alpha(0.26)
                } else {
                    p.selected
                }
            } else if hovered {
                p.hover
            } else {
                p.selected_inactive
            };
            let fg = if on { p.accent } else { p.text_muted };
            frame.rect_clipped(filter_btn, RADIUS_ROW, fill, clip);
            let tx = (filter_btn.x + (filter_btn.w - fw) / 2.0).round();
            ui_text_small(frame, app, tx, filter_btn, filter_label, fg, clip);
            let hit = filter_btn.intersect(clip);
            if hit.w > 0.0 && hit.h > 0.0 {
                app.agent_panel
                    .hits
                    .push((hit, AgentPanelHit::FilterAgents));
            }
            right_x = filter_btn.x - 6.0;
        }

        let title = if picking_target {
            tr("选择目标发送", "Select Target")
        } else {
            tr("Agent 面板", "Agent Panel")
        };
        let title_clip = Rect::new(
            header.x + PAD_X,
            header.y,
            (right_x - (header.x + PAD_X)).max(0.0),
            header.h,
        )
        .intersect(clip);
        let end_x = ui_text(
            frame,
            app,
            header.x + PAD_X,
            header,
            title,
            if picking_target { p.accent } else { p.text },
            title_clip,
        );

        let blocked_cnt = entries
            .iter()
            .filter(|e| e.state == Some(StatusState::Blocked))
            .count();
        let working_cnt = entries
            .iter()
            .filter(|e| e.state == Some(StatusState::Working))
            .count();
        let badge_text = if blocked_cnt > 0 && !picking_target {
            if is_en() { format!("{blocked_cnt} pending") } else { format!("{blocked_cnt} 待处理") }
        } else if working_cnt > 0 && !picking_target {
            if is_en() { format!("{working_cnt} active") } else { format!("{working_cnt} 运行") }
        } else {
            format!("{}", entries.len())
        };
        let bw = frame.measure(Font::ui(app.fonts.ui_small), &badge_text);
        if end_x + 8.0 + bw <= right_x {
            ui_text_small(
                frame,
                app,
                end_x + 8.0,
                header,
                &badge_text,
                if blocked_cnt > 0 && !picking_target {
                    p.warning
                } else {
                    p.text_dim
                },
                title_clip,
            );
        }

        frame.rect_clipped(
            Rect::new(
                panel.x + PAD_X,
                header.bottom() - 1.0,
                (panel.w - PAD_X * 2.0).max(0.0),
                1.0,
            ),
            0.0,
            p.separator,
            clip,
        );

        let list_rect = Rect::new(
            panel.x + 6.0,
            header.bottom() + 6.0,
            (panel.w - 12.0).max(60.0),
            (panel.bottom() - header.bottom() - 14.0).max(40.0),
        );

        let total_h = if entries.is_empty() {
            ROW_H
        } else {
            entries.len() as f32 * ROW_H + entries.len().saturating_sub(1) as f32 * ROW_GAP
        };
        app.agent_panel.max_scroll = (total_h - list_rect.h).max(0.0);
        app.agent_panel.scroll = app.agent_panel.scroll.clamp(0.0, app.agent_panel.max_scroll);

        // 列表正文（裁剪在 list_rect 与 clip 的交集内）。
        let list_clip = list_rect.intersect(clip);
        let mut list_hits = Vec::new();
        frame.within(list_clip, |frame| {
            if entries.is_empty() {
                let empty_row = Rect::new(list_rect.x + 4.0, list_rect.y, list_rect.w - 8.0, 32.0);
                let msg = if app.agent_panel.agents_only {
                    tr("暂无运行中的 Agent", "No running Agents")
                } else {
                    tr("暂无终端窗格", "No terminal panes")
                };
                ui_text_small(frame, app, empty_row.x, empty_row, msg, p.text_muted, list_clip);
                return;
            }
            let mut y = list_rect.y - app.agent_panel.scroll;
            for (idx, entry) in entries.iter().enumerate() {
                let row = Rect::new(list_rect.x, y, list_rect.w, ROW_H);
                if row.bottom() > list_rect.y && row.y < list_rect.bottom() {
                    draw_entry_row(
                        app,
                        frame,
                        entry,
                        idx == app.agent_panel.selected,
                        picking_target,
                        row,
                        list_clip,
                        &mut list_hits,
                    );
                }
                y += ROW_H + ROW_GAP;
            }
        });
        app.agent_panel.hits.extend(list_hits);

        // 列表右侧细滚动条。
        if app.agent_panel.max_scroll > 0.5 && total_h > 0.0 {
            let thumb_h = ((list_rect.h / total_h) * list_rect.h).clamp(24.0, list_rect.h);
            let frac = (app.agent_panel.scroll / app.agent_panel.max_scroll).clamp(0.0, 1.0);
            let thumb_y = list_rect.y + frac * (list_rect.h - thumb_h);
            let thumb = Rect::new(panel.right() - 5.0, thumb_y, 3.0, thumb_h);
            frame.rect_clipped(thumb, 1.5, p.scrollbar, clip);
        }
    });

    // 右边缘 1px 分隔线（悬停或拖拽时高亮为 p.accent，对齐 Winc）。
    let resizing = matches!(app.drag, Drag::AgentSidebar { .. })
        || app.agent_panel.hover == Some(AgentPanelHit::Resize);
    let edge_color = if resizing { p.accent } else { p.border };
    frame.rect(Rect::new((visible_w - 1.0).max(0.0), 0.0, 1.0, win_h), edge_color);

    // 边栏主体兜底命中（阻止点击穿透到终端）。
    app.agent_panel.hits.push((clip, AgentPanelHit::Sidebar));
}

#[allow(clippy::too_many_arguments)]
fn draw_entry_row(
    app: &App,
    frame: &mut Frame<'_>,
    entry: &AgentPanelEntry,
    selected: bool,
    picking_target: bool,
    row: Rect,
    clip: Rect,
    hits: &mut Vec<(Rect, AgentPanelHit)>,
) {
    let p = &*app.palette;
    let row_hovered = matches!(
        app.agent_panel.hover,
        Some(
            AgentPanelHit::Row(id)
                | AgentPanelHit::SendTarget(id)
                | AgentPanelHit::Approve(id)
                | AgentPanelHit::ToggleLock(id)
        ) if id == entry.pane_id
    );
    let bg = if picking_target && selected {
        if app.focused && app.focus == Focus::AgentPanel {
            Some(p.selected)
        } else {
            Some(p.selected_unfocused)
        }
    } else if entry.is_active && !picking_target {
        Some(p.selected_unfocused)
    } else if row_hovered {
        Some(p.hover)
    } else {
        None
    };
    if let Some(fill) = bg {
        frame.rect_clipped(row, RADIUS_ROW, fill, clip);
    }

    // 当前活动终端窗格左侧 2px 强调竖条。
    if entry.is_active {
        let bar = Rect::new(row.x + 1.0, row.y + 8.0, 2.0, (row.h - 16.0).max(4.0));
        frame.rect_clipped(bar, 1.0, p.accent, clip);
    }

    let (dot_color, state_label) = status_visual(p, entry);
    let top_y = row.y + 4.0;
    let top_h = BUTTON_SMALL;
    if let Some(kind) = entry.agent_kind {
        let icon_size = 14.0;
        let icon_rect = Rect::new(
            row.x + 7.0,
            top_y + (top_h - icon_size) / 2.0,
            icon_size,
            icon_size,
        );
        let icon_color = if entry.ended {
            p.text_dim
        } else if entry.is_active || row_hovered {
            p.text
        } else {
            p.text_muted
        };
        agent_icons::draw(frame, kind, icon_rect, icon_color, clip);

        // 右下角 5×5 状态小点 + 底色描边，保留实时状态色辨识度。
        let dot_bg = bg.map(|fill| over(p.frame_bg, fill)).unwrap_or(p.frame_bg);
        let dot = Rect::new(icon_rect.right() - 3.5, icon_rect.bottom() - 3.5, 5.0, 5.0);
        frame.rect_clipped(dot.inset(-1.0, -1.0), 3.5, dot_bg, clip);
        frame.rect_clipped(dot, 2.5, dot_color, clip);
    } else {
        let dot = Rect::new(row.x + 10.5, top_y + (top_h - 7.0) / 2.0, 7.0, 7.0);
        frame.rect_clipped(dot, 3.5, dot_color, clip);
    }

    // 第一行右侧紧凑图标按钮（悬停显示工具提示：允许 / 锁定解锁 / 发送到此 Agent）。
    let mut right_x = row.right() - 5.0;

    if picking_target {
        right_x -= BUTTON_SMALL;
        let btn = Rect::new(right_x, top_y, BUTTON_SMALL, BUTTON_SMALL);
        let hit = AgentPanelHit::SendTarget(entry.pane_id);
        let on = app.agent_panel.hover == Some(hit);
        let fill = if on {
            p.accent
        } else {
            p.accent.alpha(0.16)
        };
        let fg = if on { p.text_on_accent } else { p.accent };
        frame.rect_clipped(btn, RADIUS_ROW, fill, clip);
        icons::return_key(frame, center(btn), fg, clip);
        let hit_rect = btn.intersect(clip);
        if hit_rect.w > 0.0 && hit_rect.h > 0.0 {
            hits.push((hit_rect, hit));
        }
        right_x -= 4.0;
    } else {
        if entry.locked || row_hovered {
            right_x -= BUTTON_SMALL;
            let btn = Rect::new(right_x, top_y, BUTTON_SMALL, BUTTON_SMALL);
            let hit = AgentPanelHit::ToggleLock(entry.pane_id);
            let on = app.agent_panel.hover == Some(hit);
            if entry.locked {
                let fill = if on {
                    p.warning
                } else {
                    p.warning.alpha(0.20)
                };
                let fg = if on { p.editor_bg } else { p.warning };
                frame.rect_clipped(btn, RADIUS_ROW, fill, clip);
                draw_lock_icon(frame, center(btn), true, fg, clip);
            } else {
                draw_button(frame, p, btn, clip, on, false);
                let fg = if on { p.text } else { p.text_muted };
                draw_lock_icon(frame, center(btn), false, fg, clip);
            }
            let hit_rect = btn.intersect(clip);
            if hit_rect.w > 0.0 && hit_rect.h > 0.0 {
                hits.push((hit_rect, hit));
            }
            right_x -= 4.0;
        }
        if entry.state == Some(StatusState::Blocked) {
            right_x -= BUTTON_SMALL;
            let btn = Rect::new(right_x, top_y, BUTTON_SMALL, BUTTON_SMALL);
            let hit = AgentPanelHit::Approve(entry.pane_id);
            let on = app.agent_panel.hover == Some(hit);
            let fill = if on {
                p.accent
            } else {
                p.accent.alpha(0.18)
            };
            let fg = if on { p.text_on_accent } else { p.accent };
            frame.rect_clipped(btn, RADIUS_ROW, fill, clip);
            icons::check(frame, center(btn), 10.5, fg, clip);
            let hit_rect = btn.intersect(clip);
            if hit_rect.w > 0.0 && hit_rect.h > 0.0 {
                hits.push((hit_rect, hit));
            }
            right_x -= 4.0;
        }
    }

    // 第一行标题：Agent / 语义标签 / 窗格名。
    let text_x = row.x + 26.0;
    let top_w = (right_x - text_x - 2.0).max(24.0);
    let top_row = Rect::new(text_x, top_y, top_w, top_h);
    let heading = match (&entry.agent, &entry.tag) {
        (Some(agent), Some(tag)) => format!("{agent} #{tag}"),
        (Some(agent), None) => format!("{agent} · {}", entry.label),
        (None, Some(tag)) => format!("#{tag} · {}", entry.label),
        (None, None) => entry.label.clone(),
    };
    let shown_heading = truncate_end(frame, &heading, app.fonts.ui, top_row.w);
    ui_text(
        frame,
        app,
        text_x,
        top_row,
        &shown_heading,
        if entry.ended { p.text_dim } else { p.text },
        top_row.intersect(clip),
    );

    // 第二行副标题：状态 + 最新摘要或目录。
    let sub_row = Rect::new(
        text_x,
        row.y + 26.0,
        (row.right() - 8.0 - text_x).max(24.0),
        18.0,
    );
    let detail = if !entry.summary.is_empty() {
        entry.summary.as_str()
    } else if !entry.cwd.is_empty() {
        entry.cwd.as_str()
    } else {
        ""
    };
    let subtitle = if detail.is_empty() {
        state_label.clone()
    } else {
        format!("{state_label} · {detail}")
    };
    let sub_color = match entry.state {
        Some(StatusState::Blocked) => p.warning,
        Some(StatusState::Error) => p.error,
        _ => p.text_muted,
    };
    let shown_sub = truncate_end(frame, &subtitle, app.fonts.ui_small, sub_row.w);
    ui_text_small(
        frame,
        app,
        sub_row.x,
        sub_row,
        &shown_sub,
        sub_color,
        sub_row.intersect(clip),
    );

    let row_hit = row.intersect(clip);
    if row_hit.w > 0.0 && row_hit.h > 0.0 {
        hits.push((row_hit, AgentPanelHit::Row(entry.pane_id)));
    }
}

/// 绘制紧凑锁形图标（10×11 逻辑像素，线宽 1.25px，与 `icons.rs` 风格一致）。
fn draw_lock_icon(
    frame: &mut Frame<'_>,
    (cx, cy): (f32, f32),
    locked: bool,
    color: Color,
    clip: Rect,
) {
    let cx = cx.round();
    let cy = cy.round();
    let body = Rect::new(cx - 4.0, cy - 0.5, 8.0, 5.5);
    let body_strokes = Stroke::rounded_rect(body, 1.4);
    frame.stroke(&body_strokes, 1.25, color, clip);

    if locked {
        let shackle = [
            Stroke::Line(cx - 2.2, cy - 0.5, cx - 2.2, cy - 2.5),
            Stroke::Arc(cx, cy - 2.5, 2.2, PI, 2.0 * PI),
            Stroke::Line(cx + 2.2, cy - 2.5, cx + 2.2, cy - 0.5),
        ];
        frame.stroke(&shackle, 1.25, color, clip);
    } else {
        let shackle = [
            Stroke::Line(cx - 2.2, cy - 0.5, cx - 2.2, cy - 3.0),
            Stroke::Arc(cx, cy - 3.0, 2.2, PI, 1.82 * PI),
        ];
        frame.stroke(&shackle, 1.25, color, clip);
    }
}

fn status_visual(p: &Palette, entry: &AgentPanelEntry) -> (Color, String) {
    if entry.ended {
        return (p.text_dim, tr("已退出", "Exited").to_owned());
    }
    match (entry.state, entry.kind) {
        (Some(StatusState::Blocked), Some(StatusKind::Permission)) => {
            (p.warning, tr("等待批准", "Approval").to_owned())
        }
        (Some(StatusState::Blocked), Some(StatusKind::Question)) => {
            (p.warning, tr("等待回答", "Question").to_owned())
        }
        (Some(StatusState::Blocked), Some(StatusKind::Auth)) => (p.warning, tr("等待认证", "Auth").to_owned()),
        (Some(StatusState::Blocked), None) => (p.warning, tr("等待处理", "Blocked").to_owned()),
        (Some(StatusState::Error), _) => (p.error, tr("出错", "Error").to_owned()),
        (Some(StatusState::Working), _) => {
            let text = match entry.progress {
                Some(pct) => if is_en() { format!("Running {pct}%") } else { format!("运行 {pct}%") },
                None => tr("运行中", "Running").to_owned(),
            };
            (p.accent, text)
        }
        (Some(StatusState::Done), _) => (p.git_added, tr("已完成", "Done").to_owned()),
        (Some(StatusState::Idle), _) => (p.text_dim, tr("空闲", "Idle").to_owned()),
        (None, _) => (
            if entry.is_active { p.accent } else { p.text_dim },
            if entry.is_active {
                tr("当前", "Active").to_owned()
            } else {
                tr("终端", "Terminal").to_owned()
            },
        ),
    }
}
