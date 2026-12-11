//! Agent 状态总览面板（Inbox / Switcher）绘制：
//! 居中浮层展示所有窗格的 Agent 状态、目录、语义标签与最新输出摘要，支持一键跳转、
//! 快捷批准、锁定保护以及底部原地快捷回复输入框。

use cpui_render::{Color, Font, Frame, Rect};
use winc_pty::protocol::{StatusKind, StatusState};

use super::*;
use crate::app::agent_panel::{AgentPanelEntry, AgentPanelHit};
use crate::app::{App, Focus};
use crate::icons;
use crate::theme::{
    BUTTON, RADIUS_CARD, RADIUS_ROW, SETTINGS_CONTROL_H, SETTINGS_PAD,
};

const PANEL_W: f32 = 680.0;
const PANEL_H: f32 = 520.0;
const HEADER_H: f32 = 46.0;
const FOOTER_H: f32 = 52.0;
const ROW_H: f32 = 58.0;
const ROW_GAP: f32 = 6.0;
const PAD: f32 = SETTINGS_PAD;

/// 绘制 Agent 状态总览浮层，并更新面板命中列表。
pub(super) fn draw(app: &mut App, frame: &mut Frame<'_>) {
    app.agent_panel.hits.clear();
    let entries = app.agent_panel_entries();
    if !entries.is_empty() && app.agent_panel.selected >= entries.len() {
        app.agent_panel.selected = entries.len() - 1;
    }

    let palette = std::sync::Arc::clone(&app.palette);
    let p = &*palette;
    let full = Rect::new(0.0, 0.0, app.window_size.0, app.window_size.1);
    frame.rect(full, p.scrim_strong);

    let card_w = PANEL_W.min((full.w - 48.0).max(380.0));
    let card_h = PANEL_H.min((full.h - 64.0).max(280.0));
    let card = Rect::new(
        ((full.w - card_w) / 2.0).round(),
        ((full.h - card_h) / 2.0).round(),
        card_w,
        card_h,
    );

    draw_card_frame(frame, p, card, RADIUS_CARD);
    frame.rounded(card, RADIUS_CARD, p.editor_bg);

    let picking_target = app.agent_panel.pending_payload.is_some();

    // 顶部标题栏。
    let header = Rect::new(card.x, card.y, card.w, HEADER_H);
    let title = if picking_target {
        "选择目标 Agent 窗格发送内容"
    } else {
        "Agent 总览"
    };
    let end_x = ui_text(frame, app, header.x + PAD, header, title, p.text, header);
    let blocked_cnt = entries
        .iter()
        .filter(|e| e.state == Some(StatusState::Blocked))
        .count();
    let working_cnt = entries
        .iter()
        .filter(|e| e.state == Some(StatusState::Working))
        .count();
    let stats = if picking_target {
        format!("共 {} 个可用目标", entries.len())
    } else if blocked_cnt > 0 {
        format!(
            "{} 个窗格 · {} 待处理 · {} 运行中",
            entries.len(),
            blocked_cnt,
            working_cnt
        )
    } else {
        format!("{} 个窗格 · {} 运行中", entries.len(), working_cnt)
    };
    ui_text_small(
        frame,
        app,
        end_x + 12.0,
        header,
        &stats,
        if blocked_cnt > 0 && !picking_target {
            p.warning
        } else {
            p.text_dim
        },
        header,
    );

    let close = Rect::new(
        header.right() - PAD - BUTTON,
        header.y + (header.h - BUTTON) / 2.0,
        BUTTON,
        BUTTON,
    );
    draw_button(
        frame,
        p,
        close,
        header,
        app.agent_panel.hover == Some(AgentPanelHit::Close),
        false,
    );
    icons::close(frame, center(close), 7.0, p.text_muted, close);
    app.agent_panel.hits.push((close, AgentPanelHit::Close));

    frame.rect(
        Rect::new(card.x + PAD, header.bottom() - 1.0, card.w - PAD * 2.0, 1.0),
        p.separator,
    );

    let footer_h = if picking_target { 12.0 } else { FOOTER_H };
    let list_rect = Rect::new(
        card.x + PAD,
        header.bottom() + 8.0,
        (card.w - PAD * 2.0).max(120.0),
        (card.h - HEADER_H - footer_h - 16.0).max(60.0),
    );

    let total_h = if entries.is_empty() {
        ROW_H
    } else {
        entries.len() as f32 * ROW_H + entries.len().saturating_sub(1) as f32 * ROW_GAP
    };
    app.agent_panel.max_scroll = (total_h - list_rect.h).max(0.0);
    app.agent_panel.scroll = app.agent_panel.scroll.clamp(0.0, app.agent_panel.max_scroll);

    // 列表正文（裁剪在 list_rect 内）。
    let mut list_hits = Vec::new();
    frame.within(list_rect, |frame| {
        if entries.is_empty() {
            let empty_row = Rect::new(list_rect.x, list_rect.y, list_rect.w, ROW_H);
            ui_text(
                frame,
                app,
                empty_row.x + 8.0,
                empty_row,
                "当前窗口暂无终端窗格",
                p.text_muted,
                list_rect,
            );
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
                    list_rect,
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
        let thumb = Rect::new(card.right() - 8.0, thumb_y, 4.0, thumb_h);
        frame.rounded(thumb, 2.0, p.scrollbar);
    }

    // 底部快捷回复栏（普通总览模式下显示）。
    if !picking_target {
        let footer = Rect::new(card.x, card.bottom() - FOOTER_H, card.w, FOOTER_H);
        frame.rect(
            Rect::new(card.x + PAD, footer.y, card.w - PAD * 2.0, 1.0),
            p.separator,
        );
        let send_label = "发送";
        let sw = frame.measure(Font::ui(app.fonts.ui_small), send_label);
        let send_w = (sw + 22.0).ceil();
        let ctrl_y = footer.y + (footer.h - SETTINGS_CONTROL_H) / 2.0;
        let send_btn = Rect::new(footer.right() - PAD - send_w, ctrl_y, send_w, SETTINGS_CONTROL_H);
        let field_rect = Rect::new(
            footer.x + PAD,
            ctrl_y,
            (send_btn.x - 8.0 - (footer.x + PAD)).max(80.0),
            SETTINGS_CONTROL_H,
        );
        let focused = app.focused && app.focus == Focus::AgentPanel;
        field_box(app, frame, field_rect, p.group_bg, focused, false);

        let target_hint = entries
            .get(app.agent_panel.selected)
            .map(|e| {
                let who = e.agent.as_deref().unwrap_or(e.label.as_str());
                format!("向 {who} 发送快捷回复（Enter 发送，留空 Enter 跳转，Esc 关闭）")
            })
            .unwrap_or_else(|| "输入快捷回复（Enter 发送，Esc 关闭）".to_owned());
        let field_inner = field_rect.inset(8.0, 0.0);
        let mut reply = std::mem::take(&mut app.agent_panel.reply);
        let has_text = !reply.text().is_empty();
        let caret = draw_bar_field(app, frame, field_inner, &mut reply, &target_hint, focused);
        app.agent_panel.reply = reply;
        if focused && caret.is_some() {
            app.ime_cursor = caret;
        }

        let send_hovered = app.agent_panel.hover == Some(AgentPanelHit::SendReply);
        let send_fill = if has_text {
            if send_hovered {
                p.accent.alpha(0.88)
            } else {
                p.accent
            }
        } else if send_hovered {
            p.hover
        } else {
            p.selected_inactive
        };
        frame.rect_clipped(send_btn, RADIUS_ROW, send_fill, footer);
        let tx = (send_btn.x + (send_btn.w - sw) / 2.0).round();
        ui_text_small(
            frame,
            app,
            tx,
            send_btn,
            send_label,
            if has_text { p.editor_bg } else { p.text_muted },
            footer,
        );
        app.agent_panel.hits.push((send_btn, AgentPanelHit::SendReply));
        app.agent_panel
            .hits
            .push((field_rect, AgentPanelHit::ReplyField));
    }

    // 卡片本体与遮罩兜底命中。
    app.agent_panel.hits.push((card, AgentPanelHit::Card));
    app.agent_panel.hits.push((full, AgentPanelHit::Close));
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
    let hovered = app.agent_panel.hover == Some(AgentPanelHit::Row(entry.pane_id));
    let bg = if selected {
        p.selected
    } else if hovered {
        p.hover
    } else {
        p.group_bg
    };
    frame.rect_clipped(row, RADIUS_ROW, bg, clip);

    let (dot_color, state_label) = status_visual(p, entry);
    // 左侧状态圆点。
    let dot = Rect::new(row.x + 12.0, row.y + 15.0, 8.0, 8.0);
    frame.rect_clipped(dot, 4.0, dot_color, clip);

    // 右侧操作按钮区（从右向左排布）。
    let btn_h = 24.0;
    let btn_y = row.y + (row.h - btn_h) / 2.0;
    let mut right_x = row.right() - 10.0;

    let mut add_action = |label: &str, hit: AgentPanelHit, primary: bool, warn: bool| {
        let tw = frame.measure(Font::ui(app.fonts.ui_small), label);
        let bw = (tw + 14.0).ceil();
        right_x -= bw;
        let rect = Rect::new(right_x, btn_y, bw, btn_h);
        let on = app.agent_panel.hover == Some(hit);
        let (fill, fg) = if primary {
            (if on { p.accent.alpha(0.88) } else { p.accent }, p.editor_bg)
        } else if warn {
            (
                if on { p.warning } else { p.warning.alpha(0.22) },
                if on { p.editor_bg } else { p.warning },
            )
        } else {
            (if on { p.hover } else { p.selected_inactive }, p.text)
        };
        frame.rect_clipped(rect, RADIUS_ROW, fill, clip);
        let tx = (rect.x + (rect.w - tw) / 2.0).round();
        ui_text_small(frame, app, tx, rect, label, fg, clip);
        let hit_rect = rect.intersect(clip);
        if hit_rect.w > 0.0 && hit_rect.h > 0.0 {
            hits.push((hit_rect, hit));
        }
        right_x -= 6.0;
    };

    if picking_target {
        add_action("发送", AgentPanelHit::Jump(entry.pane_id), true, false);
    } else {
        add_action("跳转", AgentPanelHit::Jump(entry.pane_id), false, false);
        add_action(
            if entry.locked { "解锁" } else { "锁定" },
            AgentPanelHit::ToggleLock(entry.pane_id),
            false,
            entry.locked,
        );
        if entry.state == Some(StatusState::Blocked) {
            add_action("允许", AgentPanelHit::Approve(entry.pane_id), true, false);
        }
    }

    // 顶部主行：Agent / 标签名 + 语义标签 + 状态徽章 + 锁定徽章。
    let text_x = row.x + 28.0;
    let max_right = (right_x - 6.0).max(text_x + 40.0);
    let top_row = Rect::new(text_x, row.y + 7.0, max_right - text_x, 22.0);
    let mut cx = text_x;

    let heading = match (&entry.agent, &entry.tag) {
        (Some(agent), Some(tag)) => format!("{agent}  #{tag}  ·  {}", entry.label),
        (Some(agent), None) => format!("{agent}  ·  {}", entry.label),
        (None, Some(tag)) => format!("#{tag}  ·  {}", entry.label),
        (None, None) => entry.label.clone(),
    };
    let badge_w = frame.measure(Font::ui(app.fonts.ui_small), &state_label) + 12.0;
    let heading_room = (max_right - cx - badge_w - 16.0).max(40.0);
    let shown_heading = truncate_end(frame, &heading, app.fonts.ui, heading_room);
    cx = ui_text(
        frame,
        app,
        cx,
        top_row,
        &shown_heading,
        if entry.ended { p.text_dim } else { p.text },
        top_row.intersect(clip),
    ) + 8.0;

    // 状态胶囊。
    if cx + badge_w <= max_right {
        let pill = Rect::new(cx, top_row.y + 2.0, badge_w, 18.0);
        frame.rect_clipped(pill, RADIUS_ROW, dot_color.alpha(0.18), clip);
        ui_text_small(frame, app, pill.x + 6.0, pill, &state_label, dot_color, clip);
        cx = pill.right() + 6.0;
    }

    // 锁定胶囊。
    if entry.locked {
        let lock_text = "已锁定";
        let lw = frame.measure(Font::ui(app.fonts.ui_small), lock_text) + 10.0;
        if cx + lw <= max_right {
            let pill = Rect::new(cx, top_row.y + 2.0, lw, 18.0);
            frame.rect_clipped(pill, RADIUS_ROW, p.warning.alpha(0.20), clip);
            ui_text_small(frame, app, pill.x + 5.0, pill, lock_text, p.warning, clip);
        }
    }

    // 底部副行：目录 + 最新状态/输出摘要。
    let sub_row = Rect::new(text_x, row.y + 31.0, max_right - text_x, 20.0);
    let mut parts = Vec::new();
    if !entry.cwd.is_empty() {
        parts.push(entry.cwd.as_str());
    }
    if !entry.summary.is_empty() {
        parts.push(entry.summary.as_str());
    }
    let meta = format!("窗格 {}", entry.pane_id);
    let subtitle = if parts.is_empty() {
        meta
    } else {
        format!("{meta} · {}", parts.join(" · "))
    };
    let shown_sub = truncate_end(frame, &subtitle, app.fonts.ui_small, sub_row.w);
    ui_text_small(
        frame,
        app,
        sub_row.x,
        sub_row,
        &shown_sub,
        p.text_muted,
        sub_row.intersect(clip),
    );

    let row_hit = row.intersect(clip);
    if row_hit.w > 0.0 && row_hit.h > 0.0 {
        hits.push((row_hit, AgentPanelHit::Row(entry.pane_id)));
    }
}

fn status_visual(p: &Palette, entry: &AgentPanelEntry) -> (Color, String) {
    if entry.ended {
        return (p.text_dim, "已退出".to_owned());
    }
    match (entry.state, entry.kind) {
        (Some(StatusState::Blocked), Some(StatusKind::Permission)) => {
            (p.warning, "等待批准".to_owned())
        }
        (Some(StatusState::Blocked), Some(StatusKind::Question)) => {
            (p.warning, "等待回答".to_owned())
        }
        (Some(StatusState::Blocked), Some(StatusKind::Auth)) => (p.warning, "等待认证".to_owned()),
        (Some(StatusState::Blocked), None) => (p.warning, "等待处理".to_owned()),
        (Some(StatusState::Error), _) => (p.error, "出错".to_owned()),
        (Some(StatusState::Working), _) => {
            let text = match entry.progress {
                Some(pct) => format!("运行中 {pct}%"),
                None => "运行中".to_owned(),
            };
            (p.accent, text)
        }
        (Some(StatusState::Done), _) => (p.git_added, "已完成".to_owned()),
        (Some(StatusState::Idle), _) => (p.text_dim, "空闲".to_owned()),
        (None, _) => (
            if entry.is_active { p.accent } else { p.text_dim },
            if entry.is_active {
                "当前".to_owned()
            } else {
                "终端".to_owned()
            },
        ),
    }
}
