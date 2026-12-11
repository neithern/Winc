//! 终端标签内嵌套分屏布局树（支持左右/上下任意嵌套、分隔线拖拽与单窗格临时最大化）。

use cpui_render::Rect;
use winc_config::Json;

/// 分屏分隔线宽度（逻辑像素，与 `app.rs` / `view/terminal.rs` 保持一致）。
pub(crate) const DIVIDER: f32 = 1.0;
/// 拆分窗格最小宽度（逻辑像素）。
pub(crate) const PANE_MIN_W: f32 = 80.0;
/// 拆分窗格最小高度（逻辑像素）。
pub(crate) const PANE_MIN_H: f32 = 60.0;

/// 分屏轴向。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum SplitAxis {
    /// 左右拆分（中间为竖直分隔线）。
    Horizontal,
    /// 上下拆分（中间为水平分隔线）。
    Vertical,
}

/// 窗格方向导航的方向。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum PaneDir {
    Left,
    Right,
    Up,
    Down,
}

/// 嵌套二叉分屏树节点。
#[derive(Debug, Clone)]
pub(crate) enum SplitNode {
    /// 叶子节点：对应一个窗格的唯一 ID（`TermTab::id`）。
    Pane(u16),
    /// 拆分容器节点：`first` 在左/上，`second` 在右/下。
    Split {
        axis: SplitAxis,
        /// 第一子树在可用空间（扣除分隔线后）中所占比例（`0.05..=0.95`）。
        ratio: f32,
        first: Box<SplitNode>,
        second: Box<SplitNode>,
    },
}

/// 布局计算产出的一条可交互分隔线。
#[derive(Debug, Clone, Copy)]
pub(crate) struct SplitDivider {
    /// 在当前布局树中的先序拆分节点索引（用于悬停、拖动和双击还原）。
    pub index: usize,
    /// 该分隔线所属的拆分方向（`Horizontal` 为竖线，`Vertical` 为横线）。
    pub axis: SplitAxis,
    /// 分隔线自身的绘制矩形（宽或高为 [`DIVIDER`]）。
    pub rect: Rect,
    /// 所属拆分节点的完整父矩形（拖动时用于计算比例）。
    pub parent_rect: Rect,
}

/// 单个标签的分屏布局、临时最大化、广播输入与固定标签状态。
#[derive(Debug, Clone)]
pub(crate) struct TabLayout {
    pub root: SplitNode,
    /// 当前临时最大化的窗格 ID；`None` 表示显示完整分屏布局。
    pub zoomed: Option<u16>,
    /// 是否将键盘、输入法与粘贴输入同时广播到本标签所有窗格。
    pub broadcast: bool,
    /// 该标签是否已固定在标签栏左侧（固定后不显示关闭按钮、中键不关闭）。
    pub pinned: bool,
}

/// 用于 `state.json` 持久化的分屏布局树（叶子保存 `panes` 数组下标）。
#[derive(Debug, Clone, PartialEq)]
pub(crate) enum SavedLayout {
    Pane(usize),
    Split {
        axis: SplitAxis,
        ratio: f32,
        first: Box<SavedLayout>,
        second: Box<SavedLayout>,
    },
}

impl SplitNode {
    /// 在树中查找 `target_id` 并按 `axis` 拆分为 `(target_id, new_id)`。
    pub(crate) fn split_pane(&mut self, target_id: u16, new_id: u16, axis: SplitAxis) -> bool {
        match self {
            Self::Pane(id) if *id == target_id => {
                let first = Box::new(Self::Pane(target_id));
                let second = Box::new(Self::Pane(new_id));
                *self = Self::Split {
                    axis,
                    ratio: 0.5,
                    first,
                    second,
                };
                true
            }
            Self::Pane(_) => false,
            Self::Split { first, second, .. } => {
                first.split_pane(target_id, new_id, axis)
                    || second.split_pane(target_id, new_id, axis)
            }
        }
    }

    /// 从树中移除 `target_id`；若整棵树因此变空则返回 `true`。
    pub(crate) fn remove_pane(&mut self, target_id: u16) -> bool {
        match self {
            Self::Pane(id) => *id == target_id,
            Self::Split { first, second, .. } => {
                if let Self::Pane(id) = **first
                    && id == target_id
                {
                    let survivor = std::mem::replace(second.as_mut(), Self::Pane(0));
                    *self = survivor;
                    return false;
                }
                if let Self::Pane(id) = **second
                    && id == target_id
                {
                    let survivor = std::mem::replace(first.as_mut(), Self::Pane(0));
                    *self = survivor;
                    return false;
                }
                if first.remove_pane(target_id) {
                    let survivor = std::mem::replace(second.as_mut(), Self::Pane(0));
                    *self = survivor;
                    return false;
                }
                if second.remove_pane(target_id) {
                    let survivor = std::mem::replace(first.as_mut(), Self::Pane(0));
                    *self = survivor;
                    return false;
                }
                false
            }
        }
    }

    /// 将树中的 `old_id` 替换为 `new_id`（用于重启已退出窗格）。
    pub(crate) fn replace_pane(&mut self, old_id: u16, new_id: u16) -> bool {
        match self {
            Self::Pane(id) if *id == old_id => {
                *id = new_id;
                true
            }
            Self::Pane(_) => false,
            Self::Split { first, second, .. } => {
                first.replace_pane(old_id, new_id) || second.replace_pane(old_id, new_id)
            }
        }
    }

    /// 检查树中是否包含指定窗格 ID。
    pub(crate) fn contains(&self, target_id: u16) -> bool {
        match self {
            Self::Pane(id) => *id == target_id,
            Self::Split { first, second, .. } => {
                first.contains(target_id) || second.contains(target_id)
            }
        }
    }

    /// 递归计算每个叶子窗格矩形及所有分隔线。
    fn layout_into(
        &self,
        rect: Rect,
        rects: &mut Vec<(u16, Rect)>,
        dividers: &mut Vec<SplitDivider>,
    ) {
        match self {
            Self::Pane(id) => rects.push((*id, rect)),
            Self::Split {
                axis,
                ratio,
                first,
                second,
            } => {
                let index = dividers.len();
                let (r1, div, r2) = split_rect(rect, *axis, *ratio);
                dividers.push(SplitDivider {
                    index,
                    axis: *axis,
                    rect: div,
                    parent_rect: rect,
                });
                first.layout_into(r1, rects, dividers);
                second.layout_into(r2, rects, dividers);
            }
        }
    }

    /// 按先序索引更新指定拆分节点的比例。
    fn set_ratio_at(&mut self, target: usize, next_ratio: f32, cursor: &mut usize) -> bool {
        match self {
            Self::Pane(_) => false,
            Self::Split {
                ratio,
                first,
                second,
                ..
            } => {
                let here = *cursor;
                *cursor += 1;
                if here == target {
                    *ratio = next_ratio.clamp(0.05, 0.95);
                    return true;
                }
                first.set_ratio_at(target, next_ratio, cursor)
                    || second.set_ratio_at(target, next_ratio, cursor)
            }
        }
    }

    /// 转换为持久化结构（使用 `pane_order` 中的下标）。
    pub(crate) fn to_saved(&self, pane_order: &[u16]) -> Option<SavedLayout> {
        match self {
            Self::Pane(id) => pane_order
                .iter()
                .position(|&p| p == *id)
                .map(SavedLayout::Pane),
            Self::Split {
                axis,
                ratio,
                first,
                second,
            } => match (first.to_saved(pane_order), second.to_saved(pane_order)) {
                (Some(a), Some(b)) => Some(SavedLayout::Split {
                    axis: *axis,
                    ratio: *ratio,
                    first: Box::new(a),
                    second: Box::new(b),
                }),
                (Some(a), None) => Some(a),
                (None, Some(b)) => Some(b),
                (None, None) => None,
            },
        }
    }

    /// 从持久化结构恢复（按 `pane_ids` 将下标映射为新分配的窗格 ID）。
    pub(crate) fn from_saved(saved: &SavedLayout, pane_ids: &[u16]) -> Option<Self> {
        match saved {
            SavedLayout::Pane(idx) => pane_ids.get(*idx).copied().map(Self::Pane),
            SavedLayout::Split {
                axis,
                ratio,
                first,
                second,
            } => match (
                Self::from_saved(first, pane_ids),
                Self::from_saved(second, pane_ids),
            ) {
                (Some(a), Some(b)) => Some(Self::Split {
                    axis: *axis,
                    ratio: ratio.clamp(0.05, 0.95),
                    first: Box::new(a),
                    second: Box::new(b),
                }),
                (Some(a), None) => Some(a),
                (None, Some(b)) => Some(b),
                (None, None) => None,
            },
        }
    }
}

impl TabLayout {
    /// 构造仅包含单个窗格的布局。
    pub(crate) fn single(id: u16) -> Self {
        Self {
            root: SplitNode::Pane(id),
            zoomed: None,
            broadcast: false,
            pinned: false,
        }
    }

    /// 从旧版横向份额列表构造等效的水平嵌套布局（保证旧版 `state.json` 兼容）。
    pub(crate) fn from_horizontal_panes(panes: &[(u16, f32)]) -> Self {
        fn build(slice: &[(u16, f32)]) -> SplitNode {
            if slice.len() <= 1 {
                return SplitNode::Pane(slice.first().map_or(0, |&(id, _)| id));
            }
            let total: f32 = slice.iter().map(|(_, s)| s.max(0.01)).sum();
            let first_share = slice[0].1.max(0.01);
            let ratio = (first_share / total.max(0.01)).clamp(0.05, 0.95);
            SplitNode::Split {
                axis: SplitAxis::Horizontal,
                ratio,
                first: Box::new(SplitNode::Pane(slice[0].0)),
                second: Box::new(build(&slice[1..])),
            }
        }
        Self {
            root: build(panes),
            zoomed: None,
            broadcast: false,
            pinned: false,
        }
    }

    /// 按 `axis` 拆分 `target_id` 为 `(target_id, new_id)`，并自动退出放大模式以便立即可见。
    pub(crate) fn split_pane(&mut self, target_id: u16, new_id: u16, axis: SplitAxis) {
        self.zoomed = None;
        if !self.root.split_pane(target_id, new_id, axis) {
            let old = std::mem::replace(&mut self.root, SplitNode::Pane(0));
            self.root = SplitNode::Split {
                axis,
                ratio: 0.5,
                first: Box::new(old),
                second: Box::new(SplitNode::Pane(new_id)),
            };
        }
    }

    /// 从布局中移除已关闭的窗格；若被放大窗格被关闭则退出放大模式，仅剩单窗格时自动关闭广播。
    pub(crate) fn remove_pane(&mut self, target_id: u16) {
        let _ = self.root.remove_pane(target_id);
        if self.zoomed == Some(target_id) || matches!(self.root, SplitNode::Pane(_)) {
            self.zoomed = None;
        }
        if matches!(self.root, SplitNode::Pane(_)) {
            self.broadcast = false;
        }
    }

    /// 将重启前的 `old_id` 替换为 `new_id`。
    pub(crate) fn replace_pane(&mut self, old_id: u16, new_id: u16) {
        let _ = self.root.replace_pane(old_id, new_id);
        if self.zoomed == Some(old_id) {
            self.zoomed = Some(new_id);
        }
    }

    /// 当前是否处于单窗格放大状态（仅在多于 1 个窗格时有效）。
    pub(crate) fn is_zoomed(&self, pane_count: usize) -> bool {
        pane_count > 1 && self.zoomed.is_some_and(|id| self.root.contains(id))
    }

    /// 计算与 `pane_order` 一一对应的矩形列表（放大模式下隐藏窗格为 `None`）及所有分隔线。
    pub(crate) fn compute(
        &self,
        body: Rect,
        pane_order: &[u16],
    ) -> (Vec<Option<Rect>>, Vec<SplitDivider>) {
        if let Some(zoom_id) = self.zoomed
            && pane_order.len() > 1
            && pane_order.contains(&zoom_id)
        {
            let rects = pane_order
                .iter()
                .map(|&id| (id == zoom_id).then_some(body))
                .collect();
            return (rects, Vec::new());
        }
        let mut raw = Vec::with_capacity(pane_order.len());
        let mut dividers = Vec::new();
        self.root.layout_into(body, &mut raw, &mut dividers);
        let rects = pane_order
            .iter()
            .map(|&id| raw.iter().find(|&&(pid, _)| pid == id).map(|&(_, r)| r))
            .collect();
        (rects, dividers)
    }

    /// 拖动第 `index` 条分隔线到 `(x, y)`，按轴向更新对应拆分节点的比例。
    pub(crate) fn drag_divider(&mut self, index: usize, x: f32, y: f32, body: Rect) -> bool {
        let mut raw = Vec::new();
        let mut dividers = Vec::new();
        self.root.layout_into(body, &mut raw, &mut dividers);
        let Some(div) = dividers.get(index) else {
            return false;
        };
        let parent = div.parent_rect;
        let next_ratio = match div.axis {
            SplitAxis::Horizontal => {
                let total = parent.w - DIVIDER;
                if total < PANE_MIN_W * 2.0 {
                    return false;
                }
                let first = (x - parent.x).clamp(PANE_MIN_W, total - PANE_MIN_W);
                first / total
            }
            SplitAxis::Vertical => {
                let total = parent.h - DIVIDER;
                if total < PANE_MIN_H * 2.0 {
                    return false;
                }
                let first = (y - parent.y).clamp(PANE_MIN_H, total - PANE_MIN_H);
                first / total
            }
        };
        let mut cursor = 0;
        self.root.set_ratio_at(index, next_ratio, &mut cursor)
    }

    /// 双击第 `index` 条分隔线时重置比例为 `0.5`。
    pub(crate) fn reset_divider(&mut self, index: usize) -> bool {
        let mut cursor = 0;
        self.root.set_ratio_at(index, 0.5, &mut cursor)
    }

    /// 查找 `current_id` 在指定方向 `dir` 上最邻近的窗格下标（对应 `pane_order`）。
    pub(crate) fn neighbor_in_dir(
        &self,
        body: Rect,
        pane_order: &[u16],
        current_id: u16,
        dir: PaneDir,
    ) -> Option<usize> {
        let mut raw = Vec::with_capacity(pane_order.len());
        let mut dividers = Vec::new();
        self.root.layout_into(body, &mut raw, &mut dividers);
        let cur = raw.iter().find(|&&(id, _)| id == current_id)?.1;
        let cur_cx = cur.x + cur.w * 0.5;
        let cur_cy = cur.y + cur.h * 0.5;

        let mut best: Option<(usize, f32, f32)> = None;
        for (idx, &id) in pane_order.iter().enumerate() {
            if id == current_id {
                continue;
            }
            let Some(&(_, r)) = raw.iter().find(|&&(pid, _)| pid == id) else {
                continue;
            };
            let (primary_gap, overlap, perp_dist) = match dir {
                PaneDir::Left => {
                    if r.right() > cur.x + 2.0 {
                        continue;
                    }
                    let overlap = (cur.bottom().min(r.bottom()) - cur.y.max(r.y)).max(0.0);
                    let dy = ((r.y + r.h * 0.5) - cur_cy).abs();
                    (cur.x - r.right(), overlap, dy)
                }
                PaneDir::Right => {
                    if r.x < cur.right() - 2.0 {
                        continue;
                    }
                    let overlap = (cur.bottom().min(r.bottom()) - cur.y.max(r.y)).max(0.0);
                    let dy = ((r.y + r.h * 0.5) - cur_cy).abs();
                    (r.x - cur.right(), overlap, dy)
                }
                PaneDir::Up => {
                    if r.bottom() > cur.y + 2.0 {
                        continue;
                    }
                    let overlap = (cur.right().min(r.right()) - cur.x.max(r.x)).max(0.0);
                    let dx = ((r.x + r.w * 0.5) - cur_cx).abs();
                    (cur.y - r.bottom(), overlap, dx)
                }
                PaneDir::Down => {
                    if r.y < cur.bottom() - 2.0 {
                        continue;
                    }
                    let overlap = (cur.right().min(r.right()) - cur.x.max(r.x)).max(0.0);
                    let dx = ((r.x + r.w * 0.5) - cur_cx).abs();
                    (r.y - cur.bottom(), overlap, dx)
                }
            };
            if overlap <= 0.5 {
                continue;
            }
            // 优先选紧邻（主轴距离最小）且垂直方向中心最接近的窗格。
            let score = (primary_gap.max(0.0), perp_dist);
            if best.is_none_or(|(_, g, d)| score.0 < g - 0.5 || ((score.0 - g).abs() <= 0.5 && score.1 < d)) {
                best = Some((idx, score.0, score.1));
            }
        }
        best.map(|(idx, _, _)| idx)
    }
}

fn split_rect(rect: Rect, axis: SplitAxis, ratio: f32) -> (Rect, Rect, Rect) {
    match axis {
        SplitAxis::Horizontal => {
            let room = (rect.w - DIVIDER).max(0.0);
            let min_w = PANE_MIN_W.min(room * 0.5);
            let w1 = (room * ratio).floor().clamp(min_w, (room - min_w).max(0.0));
            let w2 = (room - w1).max(0.0);
            let first = Rect::new(rect.x, rect.y, w1, rect.h);
            let div = Rect::new(rect.x + w1, rect.y, DIVIDER, rect.h);
            let second = Rect::new(rect.x + w1 + DIVIDER, rect.y, w2, rect.h);
            (first, div, second)
        }
        SplitAxis::Vertical => {
            let room = (rect.h - DIVIDER).max(0.0);
            let min_h = PANE_MIN_H.min(room * 0.5);
            let h1 = (room * ratio).floor().clamp(min_h, (room - min_h).max(0.0));
            let h2 = (room - h1).max(0.0);
            let first = Rect::new(rect.x, rect.y, rect.w, h1);
            let div = Rect::new(rect.x, rect.y + h1, rect.w, DIVIDER);
            let second = Rect::new(rect.x, rect.y + h1 + DIVIDER, rect.w, h2);
            (first, div, second)
        }
    }
}

impl SavedLayout {
    /// 序列化为紧凑 JSON 片段供 `state.json` 保存。
    pub(crate) fn to_json(&self) -> String {
        match self {
            Self::Pane(idx) => idx.to_string(),
            Self::Split {
                axis,
                ratio,
                first,
                second,
            } => {
                let axis_str = match axis {
                    SplitAxis::Horizontal => "h",
                    SplitAxis::Vertical => "v",
                };
                format!(
                    r#"{{"axis":"{axis_str}","ratio":{ratio:.3},"first":{},"second":{}}}"#,
                    first.to_json(),
                    second.to_json()
                )
            }
        }
    }

    /// 从 `Json` 反序列化持久化布局树。
    pub(crate) fn from_json(json: &Json) -> Option<Self> {
        if let Some(n) = json.as_number() {
            return (n >= 0.0).then_some(Self::Pane(n as usize));
        }
        let obj = json.as_object()?;
        let axis = match obj.get("axis").and_then(Json::as_str)? {
            "h" | "horizontal" => SplitAxis::Horizontal,
            "v" | "vertical" => SplitAxis::Vertical,
            _ => return None,
        };
        let ratio = obj
            .get("ratio")
            .and_then(Json::as_number)
            .map_or(0.5, |r| (r as f32).clamp(0.05, 0.95));
        let first = Self::from_json(obj.get("first")?)?;
        let second = Self::from_json(obj.get("second")?)?;
        Some(Self::Split {
            axis,
            ratio,
            first: Box::new(first),
            second: Box::new(second),
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn nested_split_and_directional_navigation() {
        let mut layout = TabLayout::single(1);
        layout.split_pane(1, 2, SplitAxis::Horizontal);
        layout.split_pane(2, 3, SplitAxis::Vertical);
        let body = Rect::new(0.0, 0.0, 1001.0, 601.0);
        let order = [1, 2, 3];
        let (rects, divs) = layout.compute(body, &order);
        assert_eq!(divs.len(), 2);
        assert_eq!(divs[0].axis, SplitAxis::Horizontal);
        assert_eq!(divs[1].axis, SplitAxis::Vertical);
        let r1 = rects[0].unwrap();
        let r2 = rects[1].unwrap();
        let r3 = rects[2].unwrap();
        assert!((r1.w - 500.0).abs() < 1.0);
        assert!((r2.h - 300.0).abs() < 1.0);
        assert!((r3.h - 300.0).abs() < 1.0);

        assert_eq!(layout.neighbor_in_dir(body, &order, 1, PaneDir::Right), Some(1));
        assert_eq!(layout.neighbor_in_dir(body, &order, 2, PaneDir::Down), Some(2));
        assert_eq!(layout.neighbor_in_dir(body, &order, 3, PaneDir::Up), Some(1));
        assert_eq!(layout.neighbor_in_dir(body, &order, 3, PaneDir::Left), Some(0));
    }

    #[test]
    fn zoom_hides_siblings_and_restores_cleanly() {
        let mut layout = TabLayout::single(1);
        layout.split_pane(1, 2, SplitAxis::Vertical);
        layout.zoomed = Some(2);
        let body = Rect::new(0.0, 36.0, 800.0, 600.0);
        let (rects, divs) = layout.compute(body, &[1, 2]);
        assert!(divs.is_empty());
        assert!(rects[0].is_none());
        assert_eq!(rects[1], Some(body));

        layout.remove_pane(2);
        assert_eq!(layout.zoomed, None);
        assert!(matches!(layout.root, SplitNode::Pane(1)));
    }

    #[test]
    fn saved_layout_roundtrip() {
        let mut layout = TabLayout::single(10);
        layout.split_pane(10, 20, SplitAxis::Horizontal);
        layout.split_pane(20, 30, SplitAxis::Vertical);
        let saved = layout.root.to_saved(&[10, 20, 30]).unwrap();
        let json_str = saved.to_json();
        let parsed = Json::parse(&json_str).unwrap();
        let decoded = SavedLayout::from_json(&parsed).unwrap();
        assert_eq!(saved, decoded);
    }
}
