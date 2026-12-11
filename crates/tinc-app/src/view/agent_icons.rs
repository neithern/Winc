//! 19 种 AI Agent 的单色 SVG 图标解析、4×4 超采样光栅化与缓存绘制。
//!
//! 仅依赖已在 workspace 中的 `roxmltree`，零额外外部依赖，支持随主题色动态着色。

use std::collections::HashMap;
use std::f32::consts::PI;
use std::sync::{Mutex, OnceLock};

use cpui_render::{Color, Frame, Rect};

use crate::agent_setup::AgentKind;

#[derive(Clone, Copy, PartialEq, Eq)]
enum FillRule {
    NonZero,
    EvenOdd,
}

#[derive(Clone, Copy)]
struct Seg {
    x0: f32,
    y0: f32,
    x1: f32,
    y1: f32,
}

struct ParsedPath {
    rule: FillRule,
    segs: Vec<Seg>,
}

/// 在 `rect` 内按 `color` 绘制指定 `AgentKind` 的单色 SVG 图标（带像素尺寸级 Alpha 缓存）。
pub(in crate::view) fn draw(
    frame: &mut Frame<'_>,
    kind: AgentKind,
    rect: Rect,
    color: Color,
    clip: Rect,
) {
    let px = (rect.w.min(rect.h) * frame.scale()).round().max(1.0) as u32;
    let mask = cached_mask(kind, px);
    let r = (color.r * 255.0).round().clamp(0.0, 255.0) as u8;
    let g = (color.g * 255.0).round().clamp(0.0, 255.0) as u8;
    let b = (color.b * 255.0).round().clamp(0.0, 255.0) as u8;
    let base_a = color.a.clamp(0.0, 1.0);

    let mut rgba = vec![0u8; mask.len() * 4];
    for (i, &m) in mask.iter().enumerate() {
        if m == 0 {
            continue;
        }
        let off = i * 4;
        rgba[off] = r;
        rgba[off + 1] = g;
        rgba[off + 2] = b;
        rgba[off + 3] = (m as f32 * base_a).round().clamp(0.0, 255.0) as u8;
    }

    let x = (rect.x + (rect.w - px as f32 / frame.scale()) / 2.0).round();
    let y = (rect.y + (rect.h - px as f32 / frame.scale()) / 2.0).round();
    frame.pixels((x, y), px, px, &rgba, clip);
}

fn cached_mask(kind: AgentKind, size: u32) -> Vec<u8> {
    static CACHE: OnceLock<Mutex<HashMap<(AgentKind, u32), Vec<u8>>>> = OnceLock::new();
    let cache = CACHE.get_or_init(|| Mutex::new(HashMap::new()));
    {
        let guard = cache.lock().unwrap_or_else(|e| e.into_inner());
        if let Some(mask) = guard.get(&(kind, size)) {
            return mask.clone();
        }
    }
    let mask = rasterize_svg_mask(kind.svg_source(), size);
    let mut guard = cache.lock().unwrap_or_else(|e| e.into_inner());
    guard.entry((kind, size)).or_insert_with(|| mask.clone());
    mask
}

/// 解析单色 `<path>` SVG 并通过 4×4 超采样扫描线光栅化为 `size × size` Alpha 蒙版。
fn rasterize_svg_mask(svg: &str, size: u32) -> Vec<u8> {
    let n = size as usize;
    let Ok(doc) = roxmltree::Document::parse(svg) else {
        return vec![0u8; n * n];
    };
    let root = doc.root_element();
    let (vb_x, vb_y, vb_w, vb_h) = parse_view_box(&root);
    let root_rule = parse_fill_rule(root.attribute("fill-rule"), FillRule::NonZero);

    let scale = size as f32 / vb_w.max(vb_h).max(1e-3);
    let ox = (size as f32 - vb_w * scale) * 0.5 - vb_x * scale;
    let oy = (size as f32 - vb_h * scale) * 0.5 - vb_y * scale;

    let mut paths = Vec::new();
    for node in doc.descendants() {
        if !node.is_element() || node.tag_name().name() != "path" {
            continue;
        }
        let Some(d) = node.attribute("d") else {
            continue;
        };
        let rule = parse_fill_rule(node.attribute("fill-rule"), root_rule);
        let segs = parse_path_segments(d, scale, ox, oy);
        if !segs.is_empty() {
            paths.push(ParsedPath { rule, segs });
        }
    }

    // 每像素 4×4 = 16 个子像素采样点，用 u16 位图做多 <path> 并集避免重叠区域重复叠加。
    const SUB: usize = 4;
    const OFFSETS: [f32; SUB] = [0.125, 0.375, 0.625, 0.875];
    let mut coverage = vec![0u16; n * n];
    let mut xs: Vec<(f32, i32)> = Vec::new();

    for path in &paths {
        for py in 0..n {
            for (sy, &oy_sub) in OFFSETS.iter().enumerate() {
                let y = py as f32 + oy_sub;
                xs.clear();
                for seg in &path.segs {
                    let (y0, y1) = (seg.y0, seg.y1);
                    if (y0 <= y && y1 > y) || (y1 <= y && y0 > y) {
                        let t = (y - y0) / (y1 - y0);
                        let x = seg.x0 + t * (seg.x1 - seg.x0);
                        let dir = if y1 > y0 { 1 } else { -1 };
                        xs.push((x, dir));
                    }
                }
                if xs.is_empty() {
                    continue;
                }
                xs.sort_by(|a, b| a.0.total_cmp(&b.0));

                let mut idx = 0usize;
                let mut winding = 0i32;
                let mut parity = false;
                let row_off = py * n;
                for px in 0..n {
                    let mut bits = 0u16;
                    for (sx, &ox_sub) in OFFSETS.iter().enumerate() {
                        let x = px as f32 + ox_sub;
                        while idx < xs.len() && xs[idx].0 <= x {
                            winding += xs[idx].1;
                            parity = !parity;
                            idx += 1;
                        }
                        let inside = match path.rule {
                            FillRule::NonZero => winding != 0,
                            FillRule::EvenOdd => parity,
                        };
                        if inside {
                            bits |= 1u16 << (sy * SUB + sx);
                        }
                    }
                    if bits != 0 {
                        coverage[row_off + px] |= bits;
                    }
                }
            }
        }
    }

    coverage
        .into_iter()
        .map(|bits| ((bits.count_ones() * 255 + 8) / 16) as u8)
        .collect()
}

fn parse_view_box(root: &roxmltree::Node<'_, '_>) -> (f32, f32, f32, f32) {
    if let Some(vb) = root.attribute("viewBox") {
        let nums: Vec<f32> = vb
            .split(|c: char| c.is_ascii_whitespace() || c == ',')
            .filter(|s| !s.is_empty())
            .filter_map(|s| s.parse::<f32>().ok())
            .collect();
        if nums.len() == 4 && nums[2] > 0.0 && nums[3] > 0.0 {
            return (nums[0], nums[1], nums[2], nums[3]);
        }
    }
    let w = root
        .attribute("width")
        .and_then(|s| s.trim_end_matches("px").parse::<f32>().ok())
        .filter(|&v| v > 0.0)
        .unwrap_or(24.0);
    let h = root
        .attribute("height")
        .and_then(|s| s.trim_end_matches("px").parse::<f32>().ok())
        .filter(|&v| v > 0.0)
        .unwrap_or(24.0);
    (0.0, 0.0, w, h)
}

fn parse_fill_rule(attr: Option<&str>, fallback: FillRule) -> FillRule {
    match attr.map(str::trim) {
        Some("evenodd") => FillRule::EvenOdd,
        Some("nonzero") => FillRule::NonZero,
        _ => fallback,
    }
}

struct PathParser<'a> {
    bytes: &'a [u8],
    pos: usize,
}

impl<'a> PathParser<'a> {
    fn new(s: &'a str) -> Self {
        Self {
            bytes: s.as_bytes(),
            pos: 0,
        }
    }

    fn skip_sep(&mut self) {
        while self.pos < self.bytes.len() {
            let b = self.bytes[self.pos];
            if b.is_ascii_whitespace() || b == b',' {
                self.pos += 1;
            } else {
                break;
            }
        }
    }

    fn peek(&mut self) -> Option<u8> {
        self.skip_sep();
        self.bytes.get(self.pos).copied()
    }

    fn next_command(&mut self) -> Option<u8> {
        let b = self.peek()?;
        if b.is_ascii_alphabetic() {
            self.pos += 1;
            Some(b)
        } else {
            None
        }
    }

    fn has_number(&mut self) -> bool {
        matches!(
            self.peek(),
            Some(b'0'..=b'9' | b'+' | b'-' | b'.')
        )
    }

    fn next_flag(&mut self) -> Option<bool> {
        self.skip_sep();
        let b = *self.bytes.get(self.pos)?;
        match b {
            b'0' => {
                self.pos += 1;
                Some(false)
            }
            b'1' => {
                self.pos += 1;
                Some(true)
            }
            _ => None,
        }
    }

    fn next_number(&mut self) -> Option<f32> {
        self.skip_sep();
        let start = self.pos;
        if self.pos < self.bytes.len() && matches!(self.bytes[self.pos], b'+' | b'-') {
            self.pos += 1;
        }
        let mut saw_digit = false;
        while self.pos < self.bytes.len() && self.bytes[self.pos].is_ascii_digit() {
            self.pos += 1;
            saw_digit = true;
        }
        if self.pos < self.bytes.len() && self.bytes[self.pos] == b'.' {
            self.pos += 1;
            while self.pos < self.bytes.len() && self.bytes[self.pos].is_ascii_digit() {
                self.pos += 1;
                saw_digit = true;
            }
        }
        if !saw_digit {
            self.pos = start;
            return None;
        }
        if self.pos < self.bytes.len() && matches!(self.bytes[self.pos], b'e' | b'E') {
            let exp_start = self.pos;
            self.pos += 1;
            if self.pos < self.bytes.len() && matches!(self.bytes[self.pos], b'+' | b'-') {
                self.pos += 1;
            }
            let digits_start = self.pos;
            while self.pos < self.bytes.len() && self.bytes[self.pos].is_ascii_digit() {
                self.pos += 1;
            }
            if self.pos == digits_start {
                self.pos = exp_start;
            }
        }
        let slice = std::str::from_utf8(&self.bytes[start..self.pos]).ok()?;
        slice.parse::<f32>().ok()
    }
}

fn parse_path_segments(d: &str, scale: f32, ox: f32, oy: f32) -> Vec<Seg> {
    let mut p = PathParser::new(d);
    let mut segs = Vec::new();
    let mut cur = (0.0_f32, 0.0_f32);
    let mut sub_start = (0.0_f32, 0.0_f32);
    let mut in_subpath = false;
    let mut last_cmd = 0u8;
    let mut last_ctrl = (0.0_f32, 0.0_f32);

    let push_line = |segs: &mut Vec<Seg>, a: (f32, f32), b: (f32, f32)| {
        let (x0, y0) = (a.0 * scale + ox, a.1 * scale + oy);
        let (x1, y1) = (b.0 * scale + ox, b.1 * scale + oy);
        if (y0 - y1).abs() > 1e-6 {
            segs.push(Seg { x0, y0, x1, y1 });
        }
    };

    let close_subpath = |segs: &mut Vec<Seg>, cur: &mut (f32, f32), start: (f32, f32), open: &mut bool| {
        if *open {
            push_line(segs, *cur, start);
            *cur = start;
            *open = false;
        }
    };

    while let Some(mut cmd) = p.next_command() {
        loop {
            match cmd {
                b'M' | b'm' => {
                    let (Some(x), Some(y)) = (p.next_number(), p.next_number()) else {
                        break;
                    };
                    close_subpath(&mut segs, &mut cur, sub_start, &mut in_subpath);
                    cur = if cmd == b'm' { (cur.0 + x, cur.1 + y) } else { (x, y) };
                    sub_start = cur;
                    in_subpath = true;
                    last_cmd = cmd;
                    last_ctrl = cur;
                    // SVG 规范：M/m 后续隐式坐标对视为 L/l。
                    cmd = if cmd == b'm' { b'l' } else { b'L' };
                }
                b'L' | b'l' => {
                    let (Some(x), Some(y)) = (p.next_number(), p.next_number()) else {
                        break;
                    };
                    let next = if cmd == b'l' { (cur.0 + x, cur.1 + y) } else { (x, y) };
                    push_line(&mut segs, cur, next);
                    cur = next;
                    in_subpath = true;
                    last_cmd = cmd;
                    last_ctrl = cur;
                }
                b'H' | b'h' => {
                    let Some(x) = p.next_number() else { break };
                    let next = if cmd == b'h' { (cur.0 + x, cur.1) } else { (x, cur.1) };
                    push_line(&mut segs, cur, next);
                    cur = next;
                    in_subpath = true;
                    last_cmd = cmd;
                    last_ctrl = cur;
                }
                b'V' | b'v' => {
                    let Some(y) = p.next_number() else { break };
                    let next = if cmd == b'v' { (cur.0, cur.1 + y) } else { (cur.0, y) };
                    push_line(&mut segs, cur, next);
                    cur = next;
                    in_subpath = true;
                    last_cmd = cmd;
                    last_ctrl = cur;
                }
                b'C' | b'c' => {
                    let (Some(x1), Some(y1), Some(x2), Some(y2), Some(x), Some(y)) = (
                        p.next_number(),
                        p.next_number(),
                        p.next_number(),
                        p.next_number(),
                        p.next_number(),
                        p.next_number(),
                    ) else {
                        break;
                    };
                    let (c1, c2, end) = if cmd == b'c' {
                        (
                            (cur.0 + x1, cur.1 + y1),
                            (cur.0 + x2, cur.1 + y2),
                            (cur.0 + x, cur.1 + y),
                        )
                    } else {
                        ((x1, y1), (x2, y2), (x, y))
                    };
                    flatten_cubic(&mut segs, cur, c1, c2, end, &push_line);
                    cur = end;
                    in_subpath = true;
                    last_cmd = cmd;
                    last_ctrl = c2;
                }
                b'S' | b's' => {
                    let (Some(x2), Some(y2), Some(x), Some(y)) = (
                        p.next_number(),
                        p.next_number(),
                        p.next_number(),
                        p.next_number(),
                    ) else {
                        break;
                    };
                    let c1 = if matches!(last_cmd, b'C' | b'c' | b'S' | b's') {
                        (2.0 * cur.0 - last_ctrl.0, 2.0 * cur.1 - last_ctrl.1)
                    } else {
                        cur
                    };
                    let (c2, end) = if cmd == b's' {
                        ((cur.0 + x2, cur.1 + y2), (cur.0 + x, cur.1 + y))
                    } else {
                        ((x2, y2), (x, y))
                    };
                    flatten_cubic(&mut segs, cur, c1, c2, end, &push_line);
                    cur = end;
                    in_subpath = true;
                    last_cmd = cmd;
                    last_ctrl = c2;
                }
                b'Q' | b'q' => {
                    let (Some(x1), Some(y1), Some(x), Some(y)) = (
                        p.next_number(),
                        p.next_number(),
                        p.next_number(),
                        p.next_number(),
                    ) else {
                        break;
                    };
                    let (c1, end) = if cmd == b'q' {
                        ((cur.0 + x1, cur.1 + y1), (cur.0 + x, cur.1 + y))
                    } else {
                        ((x1, y1), (x, y))
                    };
                    flatten_quad(&mut segs, cur, c1, end, &push_line);
                    cur = end;
                    in_subpath = true;
                    last_cmd = cmd;
                    last_ctrl = c1;
                }
                b'T' | b't' => {
                    let (Some(x), Some(y)) = (p.next_number(), p.next_number()) else {
                        break;
                    };
                    let c1 = if matches!(last_cmd, b'Q' | b'q' | b'T' | b't') {
                        (2.0 * cur.0 - last_ctrl.0, 2.0 * cur.1 - last_ctrl.1)
                    } else {
                        cur
                    };
                    let end = if cmd == b't' { (cur.0 + x, cur.1 + y) } else { (x, y) };
                    flatten_quad(&mut segs, cur, c1, end, &push_line);
                    cur = end;
                    in_subpath = true;
                    last_cmd = cmd;
                    last_ctrl = c1;
                }
                b'A' | b'a' => {
                    let (
                        Some(rx),
                        Some(ry),
                        Some(rot),
                        Some(large_arc),
                        Some(sweep),
                        Some(x),
                        Some(y),
                    ) = (
                        p.next_number(),
                        p.next_number(),
                        p.next_number(),
                        p.next_flag(),
                        p.next_flag(),
                        p.next_number(),
                        p.next_number(),
                    )
                    else {
                        break;
                    };
                    let end = if cmd == b'a' { (cur.0 + x, cur.1 + y) } else { (x, y) };
                    flatten_arc(&mut segs, cur, rx, ry, rot, large_arc, sweep, end, &push_line);
                    cur = end;
                    in_subpath = true;
                    last_cmd = cmd;
                    last_ctrl = cur;
                }
                b'Z' | b'z' => {
                    close_subpath(&mut segs, &mut cur, sub_start, &mut in_subpath);
                    last_cmd = cmd;
                    last_ctrl = cur;
                    break;
                }
                _ => break,
            }
            if !p.has_number() {
                break;
            }
        }
    }

    close_subpath(&mut segs, &mut cur, sub_start, &mut in_subpath);
    segs
}

fn flatten_cubic(
    segs: &mut Vec<Seg>,
    p0: (f32, f32),
    p1: (f32, f32),
    p2: (f32, f32),
    p3: (f32, f32),
    push_line: &impl Fn(&mut Vec<Seg>, (f32, f32), (f32, f32)),
) {
    const STEPS: usize = 16;
    let mut prev = p0;
    for i in 1..=STEPS {
        let t = i as f32 / STEPS as f32;
        let mt = 1.0 - t;
        let mt2 = mt * mt;
        let t2 = t * t;
        let x = mt2 * mt * p0.0 + 3.0 * mt2 * t * p1.0 + 3.0 * mt * t2 * p2.0 + t2 * t * p3.0;
        let y = mt2 * mt * p0.1 + 3.0 * mt2 * t * p1.1 + 3.0 * mt * t2 * p2.1 + t2 * t * p3.1;
        let pt = (x, y);
        push_line(segs, prev, pt);
        prev = pt;
    }
}

fn flatten_quad(
    segs: &mut Vec<Seg>,
    p0: (f32, f32),
    p1: (f32, f32),
    p2: (f32, f32),
    push_line: &impl Fn(&mut Vec<Seg>, (f32, f32), (f32, f32)),
) {
    const STEPS: usize = 12;
    let mut prev = p0;
    for i in 1..=STEPS {
        let t = i as f32 / STEPS as f32;
        let mt = 1.0 - t;
        let x = mt * mt * p0.0 + 2.0 * mt * t * p1.0 + t * t * p2.0;
        let y = mt * mt * p0.1 + 2.0 * mt * t * p1.1 + t * t * p2.1;
        let pt = (x, y);
        push_line(segs, prev, pt);
        prev = pt;
    }
}

/// 按 W3C SVG 1.1 F.6.5–F.6.6 端点转圆心参数化公式将椭圆弧离散化为折线段。
#[allow(clippy::too_many_arguments)]
fn flatten_arc(
    segs: &mut Vec<Seg>,
    p0: (f32, f32),
    rx_in: f32,
    ry_in: f32,
    x_rot_deg: f32,
    large_arc: bool,
    sweep: bool,
    p1: (f32, f32),
    push_line: &impl Fn(&mut Vec<Seg>, (f32, f32), (f32, f32)),
) {
    if (p0.0 - p1.0).abs() < 1e-6 && (p0.1 - p1.1).abs() < 1e-6 {
        return;
    }
    let mut rx = rx_in.abs();
    let mut ry = ry_in.abs();
    if rx < 1e-6 || ry < 1e-6 {
        push_line(segs, p0, p1);
        return;
    }

    let phi = x_rot_deg * (PI / 180.0);
    let (sin_p, cos_p) = phi.sin_cos();

    let dx2 = (p0.0 - p1.0) * 0.5;
    let dy2 = (p0.1 - p1.1) * 0.5;
    let x1p = cos_p * dx2 + sin_p * dy2;
    let y1p = -sin_p * dx2 + cos_p * dy2;

    let lambda = (x1p * x1p) / (rx * rx) + (y1p * y1p) / (ry * ry);
    if lambda > 1.0 {
        let s = lambda.sqrt();
        rx *= s;
        ry *= s;
    }

    let rx2 = rx * rx;
    let ry2 = ry * ry;
    let x1p2 = x1p * x1p;
    let y1p2 = y1p * y1p;
    let num = (rx2 * ry2 - rx2 * y1p2 - ry2 * x1p2).max(0.0);
    let den = (rx2 * y1p2 + ry2 * x1p2).max(1e-12);
    let sign = if large_arc == sweep { -1.0 } else { 1.0 };
    let coef = sign * (num / den).sqrt();
    let cxp = coef * (rx * y1p / ry);
    let cyp = coef * (-ry * x1p / rx);

    let cx = cos_p * cxp - sin_p * cyp + (p0.0 + p1.0) * 0.5;
    let cy = sin_p * cxp + cos_p * cyp + (p0.1 + p1.1) * 0.5;

    let angle = |ux: f32, uy: f32, vx: f32, vy: f32| -> f32 {
        let dot = ux * vx + uy * vy;
        let len = (ux * ux + uy * uy).sqrt() * (vx * vx + vy * vy).sqrt();
        let mut a = (dot / len.max(1e-12)).clamp(-1.0, 1.0).acos();
        if ux * vy - uy * vx < 0.0 {
            a = -a;
        }
        a
    };

    let ux = (x1p - cxp) / rx;
    let uy = (y1p - cyp) / ry;
    let vx = (-x1p - cxp) / rx;
    let vy = (-y1p - cyp) / ry;

    let theta1 = angle(1.0, 0.0, ux, uy);
    let mut dtheta = angle(ux, uy, vx, vy);
    if !sweep && dtheta > 0.0 {
        dtheta -= 2.0 * PI;
    } else if sweep && dtheta < 0.0 {
        dtheta += 2.0 * PI;
    }

    let steps = ((dtheta.abs() / (PI / 12.0)).ceil() as usize).clamp(4, 48);
    let mut prev = p0;
    for i in 1..=steps {
        let th = theta1 + dtheta * (i as f32 / steps as f32);
        let (st, ct) = th.sin_cos();
        let x = cx + cos_p * rx * ct - sin_p * ry * st;
        let y = cy + sin_p * rx * ct + cos_p * ry * st;
        let pt = if i == steps { p1 } else { (x, y) };
        push_line(segs, prev, pt);
        prev = pt;
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn all_agent_svgs_rasterize_cleanly() {
        let size = 28u32;
        let total = (size * size) as usize;
        for kind in AgentKind::ALL {
            let mask = rasterize_svg_mask(kind.svg_source(), size);
            assert_eq!(mask.len(), total, "{kind:?} mask size mismatch");
            let lit = mask.iter().filter(|&&a| a > 0).count();
            assert!(
                lit >= total / 20 && lit <= total * 19 / 20,
                "{kind:?} unexpected coverage: {lit}/{total}"
            );
        }
    }
}
