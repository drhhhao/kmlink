//! 屏幕几何：显示器矩形、两台电脑的相对排布、跨边映射。全部是纯函数，单位都是各自电脑的物理像素。
//!
//! 排布模型（Layout）：从“本机”看，对方的整个桌面（所有显示器的外接矩形）按 `scale` 缩放到本机像素后，
//! 贴在本机外接矩形的 `side` 一侧；`offset` 是沿这条边的错开量：
//!   side = Left/Right：offset = 对方矩形上边 - 本机矩形上边（本机像素）
//!   side = Top/Bottom：offset = 对方矩形左边 - 本机矩形左边（本机像素）
//! 对方电脑保存的是镜像后的同一个排布（见 `Layout::mirrored`）。

use serde::{Deserialize, Serialize};
use std::collections::{BTreeMap, HashMap};

/// 画布拼接缝容差（画布单位）：容忍 `w * scale` 浮点取整误差。
pub const SEAM_TOL: f64 = 2.0;
/// 双线校准时两条平行线的最小间距（物理像素），避免除零或微小误差放大。
pub const CALIB_MIN_DUAL_GAP: i32 = 64;

/// 屏幕位置校准的摆放轴向。
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum CalibrationAxis {
    /// 两台电脑左右水平摆放：屏幕上绘制贯穿横线，校准垂直错位（与可选缩放）。
    Horizontal,
    /// 两台电脑上下垂直摆放：屏幕上绘制贯穿竖线，校准水平错位（与可选缩放）。
    Vertical,
}

impl CalibrationAxis {
    pub fn as_str(self) -> &'static str {
        match self {
            CalibrationAxis::Horizontal => "horizontal",
            CalibrationAxis::Vertical => "vertical",
        }
    }
    pub fn parse(s: &str) -> Self {
        if s.trim().eq_ignore_ascii_case("vertical") {
            CalibrationAxis::Vertical
        } else {
            CalibrationAxis::Horizontal
        }
    }
    pub fn matches_side(self, side: Side) -> bool {
        match self {
            CalibrationAxis::Horizontal => side.horizontal(),
            CalibrationAxis::Vertical => !side.horizontal(),
        }
    }
    pub fn normalize_side(self, current: Side) -> Side {
        if self.matches_side(current) {
            current
        } else {
            match self {
                CalibrationAxis::Horizontal => Side::Right,
                CalibrationAxis::Vertical => Side::Bottom,
            }
        }
    }
}

/// 跨屏校准求解结果：同时给出画布坐标 `peer_pos` 与 2-PC 视角 `layout`。
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct CalibrationResult {
    pub peer_pos: NodePos,
    pub layout: Layout,
    /// 相对本机的错位偏移（本机像素；Horizontal 为纵向偏移，Vertical 为横向偏移）。
    pub offset: i32,
    /// 对端相对本机的缩放比例（`peer_pos.scale / my_pos.scale`）。
    pub rel_scale: f64,
    /// 是否由双线反算出了精确缩放比例。
    pub dual_solved: bool,
}

/// 在多显示器桌面中，找出朝向 `side` 接缝一侧最外缘的那块显示器索引（供跨屏校准自动锁定贴缝屏）。
pub fn facing_monitor_index(desk: &Desk, side: Side) -> usize {
    if desk.monitors.len() <= 1 {
        return 0;
    }
    let primary_idx = desk.monitors.iter().position(|m| m.contains(Point::new(0, 0))).unwrap_or(0);
    let b = desk.bounds();
    let mut best: Option<(i64, usize)> = None;
    for (i, m) in desk.monitors.iter().enumerate() {
        let touches = match side {
            Side::Right => m.r == b.r,
            Side::Left => m.l == b.l,
            Side::Bottom => m.b == b.b,
            Side::Top => m.t == b.t,
        };
        if !touches {
            continue;
        }
        // 同侧有多块贴缝屏时，优先面积大者（其次主屏优先）
        let area = (m.w() as i64).saturating_mul(m.h() as i64) + if i == primary_idx { 1 } else { 0 };
        if best.is_none_or(|(ba, _)| area > ba) {
            best = Some((area, i));
        }
    }
    best.map(|(_, i)| i).unwrap_or(primary_idx)
}

/// 同一台电脑多块显示器之间的相对位置校准结果：每块需要移动的显示器新左上角 `(index, new_x, new_y)` 及偏移量。
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct LocalMonitorsCalibResult {
    /// 与输入 `monitors` 一一对应的新矩形列表（保持 OS 主屏左上角严格位于 `(0, 0)`）。
    pub rects: Vec<Rect>,
    /// 相对锚点屏计算出的沿轴偏移量（物理像素）。
    pub offset: i32,
    pub side: Side,
}

/// 根据同一台电脑两块显示器 `idx_a`（参照屏）与 `idx_b`（被对齐屏）上的校准线坐标（虚拟桌面物理像素），
/// 反算两块屏幕的新坐标：
/// - `axis = Horizontal`：`idx_b` 紧贴 `idx_a` 的左/右侧，使 `line_a` 与 `line_b` 在垂直方向齐平；
/// - `axis = Vertical`：`idx_b` 紧贴 `idx_a` 的上/下方，使 `line_a` 与 `line_b` 在水平方向铅垂对齐；
/// - 始终保证包含原点的主屏（`l == 0 && t == 0`）仍固定在 `(0, 0)`（必要时整体平移），满足 Windows/macOS 系统约束。
pub fn solve_local_monitors_calibration(
    monitors: &[Rect],
    idx_a: usize,
    idx_b: usize,
    axis: CalibrationAxis,
    side: Side,
    line_a: i32,
    line_b: i32,
) -> Option<LocalMonitorsCalibResult> {
    if monitors.len() < 2 || idx_a >= monitors.len() || idx_b >= monitors.len() || idx_a == idx_b {
        return None;
    }
    let side = axis.normalize_side(side);
    let ma = monitors[idx_a];
    let mb = monitors[idx_b];
    let (new_bx, new_by, offset) = match axis {
        CalibrationAxis::Horizontal => {
            let rel_b = line_b - mb.t;
            let by = line_a - rel_b;
            let bx = match side {
                Side::Left => ma.l - mb.w(),
                _ => ma.r,
            };
            (bx, by, by - ma.t)
        }
        CalibrationAxis::Vertical => {
            let rel_b = line_b - mb.l;
            let bx = line_a - rel_b;
            let by = match side {
                Side::Top => ma.t - mb.h(),
                _ => ma.b,
            };
            (bx, by, bx - ma.l)
        }
    };
    let mut rects = monitors.to_vec();
    rects[idx_b] = Rect::new(new_bx, new_by, new_bx + mb.w(), new_by + mb.h());
    // 保持系统主屏（原位于 0,0 的那块）左上角严格处于 (0,0)
    if let Some(p_idx) = monitors.iter().position(|m| m.l == 0 && m.t == 0) {
        let dx = rects[p_idx].l;
        let dy = rects[p_idx].t;
        if dx != 0 || dy != 0 {
            for r in &mut rects {
                *r = Rect::new(r.l - dx, r.t - dy, r.r - dx, r.b - dy);
            }
        }
    }
    Some(LocalMonitorsCalibResult { rects, offset, side })
}

/// 根据本机与对端的标尺线物理像素坐标，反算对端的新画布位置与缩放比例。
/// - `axis = Horizontal`：`local_a/b` 与 `peer_a/b` 均为 Y 坐标（物理像素），贴合 `side`（Left/Right）；
/// - `axis = Vertical`：`local_a/b` 与 `peer_a/b` 均为 X 坐标（物理像素），贴合 `side`（Top/Bottom）；
/// - `dual = Some((local_b, peer_b))` 且两边线距均 `>= CALIB_MIN_DUAL_GAP` 时，同步反算精确缩放；否则保留 `peer_pos.scale`。
pub fn solve_calibration(
    mine: &Desk,
    my_pos: NodePos,
    peer: &Desk,
    peer_pos: NodePos,
    axis: CalibrationAxis,
    side: Side,
    local_a: i32,
    peer_a: i32,
    dual: Option<(i32, i32)>,
) -> CalibrationResult {
    let side = axis.normalize_side(side);
    let mb = mine.bounds();
    let pb = peer.bounds();
    let ms = my_pos.clean_scale();
    let mut ps = peer_pos.clean_scale();
    let mut dual_solved = false;

    let (ml, mt, mr, m_bot) = my_pos.canvas_rect(mine);

    let (local_anchor, peer_anchor) = if let Some((local_b, peer_b)) = dual {
        let dm = (local_b as i64 - local_a as i64) as f64;
        let dp = (peer_b as i64 - peer_a as i64) as f64;
        if dm.abs() >= CALIB_MIN_DUAL_GAP as f64 && dp.abs() >= CALIB_MIN_DUAL_GAP as f64 {
            let ratio = (dm / dp).abs();
            if ratio.is_finite() && ratio > 0.01 {
                ps = (ms * ratio).clamp(0.25, 4.0);
                dual_solved = true;
            }
            ((local_a as f64 + local_b as f64) * 0.5, (peer_a as f64 + peer_b as f64) * 0.5)
        } else {
            (local_a as f64, peer_a as f64)
        }
    } else {
        (local_a as f64, peer_a as f64)
    };

    // 精确到两位小数，和空间页步进器及设置显示保持整洁一致
    let rel_scale = ((ps / ms).clamp(0.25, 4.0) * 100.0).round() / 100.0;
    let ps_clean = (ms * rel_scale).clamp(0.25, 4.0);
    let pw = pb.w() as f64 * ps_clean;
    let ph = pb.h() as f64 * ps_clean;

    let (new_x, new_y, offset) = match axis {
        CalibrationAxis::Horizontal => {
            let canvas_anchor = mt + (local_anchor - mb.t as f64) * ms;
            let raw_y = canvas_anchor - (peer_anchor - pb.t as f64) * ps_clean;
            let x = match side {
                Side::Right => mr,
                Side::Left => ml - pw,
                _ => mr,
            };
            let off = ((raw_y - mt) / ms).round() as i32;
            (x.round() as i32, raw_y.round() as i32, off)
        }
        CalibrationAxis::Vertical => {
            let canvas_anchor = ml + (local_anchor - mb.l as f64) * ms;
            let raw_x = canvas_anchor - (peer_anchor - pb.l as f64) * ps_clean;
            let y = match side {
                Side::Bottom => m_bot,
                Side::Top => mt - ph,
                _ => m_bot,
            };
            let off = ((raw_x - ml) / ms).round() as i32;
            (raw_x.round() as i32, y.round() as i32, off)
        }
    };

    let new_pos = NodePos { x: new_x, y: new_y, scale: ps_clean };
    let layout = Layout { side, offset, scale: rel_scale };
    CalibrationResult { peer_pos: new_pos, layout, offset, rel_scale, dual_solved }
}

/// 一台电脑在共享 2D 画布上的位置与缩放：
/// `(x, y)` 是该电脑桌面外接矩形左上角在画布中的坐标；
/// 每块显示器 `m` 映射到 `[x + (m.l - b.l) * scale, ...]`。
#[derive(Clone, Copy, Debug, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct NodePos {
    pub x: i32,
    pub y: i32,
    pub scale: f64,
}

impl Default for NodePos {
    fn default() -> Self {
        Self { x: 0, y: 0, scale: 1.0 }
    }
}

impl NodePos {
    pub fn clean_scale(self) -> f64 {
        if self.scale.is_finite() && self.scale > 0.01 {
            self.scale.clamp(0.25, 4.0)
        } else {
            1.0
        }
    }

    /// 桌面外接矩形在共享画布中的位置：(l, t, r, b)。
    pub fn canvas_rect(self, desk: &Desk) -> (f64, f64, f64, f64) {
        let b = desk.bounds();
        let s = self.clean_scale();
        let l = self.x as f64;
        let t = self.y as f64;
        (l, t, l + b.w() as f64 * s, t + b.h() as f64 * s)
    }

    /// 检查位置和缩放是否在合理范围内（校验来自网络的 Canvas 消息）。
    pub fn sane(self) -> bool {
        self.x.unsigned_abs() <= (1 << 20)
            && self.y.unsigned_abs() <= (1 << 20)
            && self.scale.is_finite()
            && self.scale > 0.01
            && self.scale <= 16.0
    }
}

/// 画布上的一个参与节点（用于多机跨屏判定）。
#[derive(Clone, Copy, Debug)]
pub struct CanvasNode<'a> {
    pub id: &'a str,
    pub desk: &'a Desk,
    pub pos: NodePos,
}

/// 从 `from` 的外边缘点 `p` 往 `side` 方向越界：在 `candidates` 中找到目标机器及其入口像素点。
///
/// 优先级：
/// 1. 候选节点与 `from` 在该边相接（缝隙 ≤ `SEAM_TOL`）且精确覆盖 `p` 映射后的沿边坐标；
/// 2. 若 `p` 位于 `from` 外接矩形边缘（`edge_on_bounds`），在所有与 `from` 该边有非空重合段的相接候选中，
///    选离 `along` 最近的那个并钳到其边界（保留 2-PC 错位悬出区也能顺滑跨屏的手感）。
pub fn find_crossing(from: &CanvasNode<'_>, side: Side, p: Point, candidates: &[CanvasNode<'_>]) -> Option<(String, Point)> {
    if from.desk.is_empty() || !from.desk.on_outer_edge(side, p) {
        return None;
    }
    let m = from.desk.monitors.iter().find(|m| m.contains(p))?;
    let fb = from.desk.bounds();
    let fs = from.pos.clean_scale();
    let (fl, ft, fr, fb_b) = from.pos.canvas_rect(from.desk);
    let edge_coord = match side {
        Side::Left => fl + (m.l - fb.l) as f64 * fs,
        Side::Right => fl + (m.r - fb.l) as f64 * fs,
        Side::Top => ft + (m.t - fb.t) as f64 * fs,
        Side::Bottom => ft + (m.b - fb.t) as f64 * fs,
    };
    let (along, from_lo, from_hi) = if side.horizontal() {
        (ft + (p.y - fb.t) as f64 * fs, ft, fb_b)
    } else {
        (fl + (p.x - fb.l) as f64 * fs, fl, fr)
    };
    let on_bounds = from.desk.edge_on_bounds(side, p);

    let map_into = |cand: &CanvasNode<'_>, c_lo: f64| -> Option<Point> {
        let cb = cand.desk.bounds();
        let cs = cand.pos.clean_scale();
        let (len_c, base) = if side.horizontal() { (cb.h(), cb.t) } else { (cb.w(), cb.l) };
        if len_c <= 0 {
            return None;
        }
        let raw = (along - c_lo) / cs;
        let rel = raw.clamp(0.0, (len_c - 1) as f64);
        let a = base.saturating_add(rel.floor() as i32);
        let probe = match side {
            Side::Right => Point::new(cb.l, a),
            Side::Left => Point::new(cb.r.saturating_sub(1), a),
            Side::Bottom => Point::new(a, cb.t),
            Side::Top => Point::new(a, cb.b.saturating_sub(1)),
        };
        edge_point_facing(cand.desk, side.opposite(), probe)
    };

    // Priority 1: 精确覆盖 along 的相接邻居（若多个都在缝容差内，取缝最近、id 最小者）
    let mut exact: Option<(f64, &str, Option<Point>)> = None;
    // Priority 2: 有非空重合段的相接邻居，按到 along 的距离选最近
    let mut overhang: Option<(f64, f64, &str, Point)> = None;

    for cand in candidates {
        if cand.id == from.id || cand.desk.is_empty() {
            continue;
        }
        let (cl, ct, cr, cb) = cand.pos.canvas_rect(cand.desk);
        let (c_edge, c_lo, c_hi) = match side {
            Side::Right => (cl, ct, cb),
            Side::Left => (cr, ct, cb),
            Side::Bottom => (ct, cl, cr),
            Side::Top => (cb, cl, cr),
        };
        let seam_gap = (c_edge - edge_coord).abs();
        if seam_gap > SEAM_TOL {
            continue;
        }
        let overlap = from_hi.min(c_hi) - from_lo.max(c_lo);
        if overlap <= 0.0 {
            continue;
        }
        if along >= c_lo && along < c_hi {
            let entry = map_into(cand, c_lo);
            let better = match exact {
                None => true,
                Some((g, id, _)) => seam_gap < g - 1e-6 || ((seam_gap - g).abs() <= 1e-6 && cand.id < id),
            };
            if better {
                exact = Some((seam_gap, cand.id, entry));
            }
        } else if on_bounds {
            let dist = if along < c_lo { c_lo - along } else { along - c_hi };
            if let Some(entry) = map_into(cand, c_lo) {
                let better = match overhang {
                    None => true,
                    Some((d, g, id, _)) => {
                        dist < d - 1e-6
                            || ((dist - d).abs() <= 1e-6 && (seam_gap < g - 1e-6 || ((seam_gap - g).abs() <= 1e-6 && cand.id < id)))
                    }
                };
                if better {
                    overhang = Some((dist, seam_gap, cand.id, entry));
                }
            }
        }
    }

    if let Some((_, id, entry)) = exact {
        return entry.map(|pt| (id.to_string(), pt));
    }
    overhang.map(|(_, _, id, pt)| (id.to_string(), pt))
}

/// 旧版 2-PC `Layout`（以本机视角）换算成对方在画布中的 `NodePos`。
pub fn layout_to_peer_pos(mine: &Desk, peer: &Desk, layout: &Layout, my_pos: NodePos) -> NodePos {
    let ms = my_pos.clean_scale();
    let ps = (ms * layout.scale()).clamp(0.25, 4.0);
    let (ml, mt, mr, mb) = my_pos.canvas_rect(mine);
    let pb = peer.bounds();
    let (pw, ph) = (pb.w() as f64 * ps, pb.h() as f64 * ps);
    let off = layout.offset as f64 * ms;
    let (x, y) = match layout.side {
        Side::Right => (mr, mt + off),
        Side::Left => (ml - pw, mt + off),
        Side::Bottom => (ml + off, mb),
        Side::Top => (ml + off, mt - ph),
    };
    NodePos { x: x.round() as i32, y: y.round() as i32, scale: ps }
}

/// 两个画布节点反算为旧版 2-PC `Layout`（本机视角，供兼容旧版对端与快照字段使用）。
pub fn canvas_to_layout(mine: &Desk, my_pos: NodePos, peer: &Desk, peer_pos: NodePos) -> Layout {
    let ms = my_pos.clean_scale();
    let rel_scale = (peer_pos.clean_scale() / ms).clamp(0.25, 4.0);
    let (ml, mt, mr, mb) = my_pos.canvas_rect(mine);
    let (pl, pt, pr, pb) = peer_pos.canvas_rect(peer);
    let sides = [
        (Side::Right, (pl - mr).abs(), mb.min(pb) - mt.max(pt)),
        (Side::Left, (pr - ml).abs(), mb.min(pb) - mt.max(pt)),
        (Side::Bottom, (pt - mb).abs(), mr.min(pr) - ml.max(pl)),
        (Side::Top, (pb - mt).abs(), mr.min(pr) - ml.max(pl)),
    ];
    let side = sides
        .iter()
        .filter(|(_, gap, ov)| *gap <= SEAM_TOL && *ov > 0.0)
        .min_by(|a, b| a.1.total_cmp(&b.1))
        .map(|(s, _, _)| *s)
        .unwrap_or_else(|| {
            sides.iter().min_by(|a, b| a.1.total_cmp(&b.1)).map(|(s, _, _)| *s).unwrap_or(Side::Right)
        });
    let offset = if side.horizontal() {
        ((pt - mt) / ms).round() as i32
    } else {
        ((pl - ml) / ms).round() as i32
    };
    Layout { side, offset, scale: rel_scale }
}

/// 新节点加入画布时的自动排布：紧贴现有所有节点的最右端（`y = 0, scale = 1.0`）。
pub fn auto_place_node(nodes: &BTreeMap<String, NodePos>, desks: &HashMap<String, Desk>, default_w: i32) -> NodePos {
    if nodes.is_empty() {
        return NodePos::default();
    }
    let mut max_r = i32::MIN as f64;
    for (id, pos) in nodes {
        let w = desks.get(id).filter(|d| !d.is_empty()).map(|d| d.bounds().w()).unwrap_or(default_w);
        let r = pos.x as f64 + w as f64 * pos.clean_scale();
        if r > max_r {
            max_r = r;
        }
    }
    let x = if max_r.is_finite() && max_r > i32::MIN as f64 { max_r.round() as i32 } else { 0 };
    NodePos { x, y: 0, scale: 1.0 }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct Point {
    pub x: i32,
    pub y: i32,
}

impl Point {
    pub const fn new(x: i32, y: i32) -> Self {
        Self { x, y }
    }
}

/// 半开区间矩形：[l, r) × [t, b)
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct Rect {
    pub l: i32,
    pub t: i32,
    pub r: i32,
    pub b: i32,
}

impl Rect {
    pub const fn new(l: i32, t: i32, r: i32, b: i32) -> Self {
        Self { l, t, r, b }
    }
    /// 宽度（退化矩形为 0；用 i64 算，对方发来的极端坐标也不会溢出）。
    pub fn w(&self) -> i32 {
        (self.r as i64 - self.l as i64).clamp(0, i32::MAX as i64) as i32
    }
    pub fn h(&self) -> i32 {
        (self.b as i64 - self.t as i64).clamp(0, i32::MAX as i64) as i32
    }
    pub fn contains(&self, p: Point) -> bool {
        p.x >= self.l && p.x < self.r && p.y >= self.t && p.y < self.b
    }
    /// 钳进矩形。退化矩形（r <= l 或 b <= t）不 panic：钳到 l / t。
    pub fn clamp(&self, p: Point) -> Point {
        let r = self.l.max(self.r.saturating_sub(1));
        let b = self.t.max(self.b.saturating_sub(1));
        Point::new(p.x.clamp(self.l, r), p.y.clamp(self.t, b))
    }
    pub fn center(&self) -> Point {
        Point::new((self.l as i64 + self.w() as i64 / 2) as i32, (self.t as i64 + self.h() as i64 / 2) as i32)
    }
    fn dist2(&self, p: Point) -> i64 {
        let c = self.clamp(p);
        let dx = c.x as i64 - p.x as i64;
        let dy = c.y as i64 - p.y as i64;
        dx.saturating_mul(dx).saturating_add(dy.saturating_mul(dy))
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize, Default)]
#[serde(rename_all = "lowercase")]
pub enum Side {
    Left,
    #[default]
    Right,
    Top,
    Bottom,
}

impl Side {
    pub fn opposite(self) -> Side {
        match self {
            Side::Left => Side::Right,
            Side::Right => Side::Left,
            Side::Top => Side::Bottom,
            Side::Bottom => Side::Top,
        }
    }
    pub fn horizontal(self) -> bool {
        matches!(self, Side::Left | Side::Right)
    }
    pub fn label_zh(self) -> &'static str {
        match self {
            Side::Left => "左侧",
            Side::Right => "右侧",
            Side::Top => "上方",
            Side::Bottom => "下方",
        }
    }
}

/// 一台电脑的桌面：若干显示器（物理像素，虚拟桌面坐标）。
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize, Default)]
pub struct Desk {
    pub monitors: Vec<Rect>,
}

impl Desk {
    pub fn new(monitors: Vec<Rect>) -> Self {
        Self { monitors }
    }

    pub fn is_empty(&self) -> bool {
        self.monitors.is_empty()
    }

    /// 所有显示器的外接矩形。
    pub fn bounds(&self) -> Rect {
        let mut it = self.monitors.iter();
        let Some(f) = it.next() else {
            return Rect::new(0, 0, 1, 1);
        };
        it.fold(*f, |a, m| Rect::new(a.l.min(m.l), a.t.min(m.t), a.r.max(m.r), a.b.max(m.b)))
    }

    pub fn contains(&self, p: Point) -> bool {
        self.monitors.iter().any(|m| m.contains(p))
    }

    /// 离 p 最近的、落在某块显示器里的点（显示器之间的空洞不能停留）。不知道光标原来在哪时用。
    pub fn clamp(&self, p: Point) -> Point {
        if self.contains(p) || self.monitors.is_empty() {
            return p;
        }
        let m = self.monitors.iter().min_by_key(|m| m.dist2(p)).unwrap();
        m.clamp(p)
    }

    /// 光标从 from 移向 p：p 落在某块显示器里就是 p；否则钳在 from 所在的那块显示器里
    /// （L 形多显示器时不会跳到“离 p 最近”的另一块屏上）。from 不在任何显示器上时退回 clamp。
    pub fn clamp_from(&self, from: Point, p: Point) -> Point {
        if self.contains(p) || self.monitors.is_empty() {
            return p;
        }
        match self.monitors.iter().find(|m| m.contains(from)) {
            Some(m) => m.clamp(p),
            None => self.clamp(p),
        }
    }

    /// p 是否在 `side` 方向的“外边缘”上：p 在某块显示器的那条边上，且再往外一个像素已不在任何显示器里。
    pub fn on_outer_edge(&self, side: Side, p: Point) -> bool {
        let Some(m) = self.monitors.iter().find(|m| m.contains(p)) else {
            return false;
        };
        let (at_edge, beyond) = match side {
            Side::Left => (p.x <= m.l, Point::new(p.x.saturating_sub(1), p.y)),
            Side::Right => (p.x >= m.r.saturating_sub(1), Point::new(p.x.saturating_add(1), p.y)),
            Side::Top => (p.y <= m.t, Point::new(p.x, p.y.saturating_sub(1))),
            Side::Bottom => (p.y >= m.b.saturating_sub(1), Point::new(p.x, p.y.saturating_add(1))),
        };
        at_edge && !self.contains(beyond)
    }

    /// p 所在的显示器在 `side` 方向是否顶到整个桌面外接矩形的那一边（多屏时，朝向对方的那一侧）。
    pub fn edge_on_bounds(&self, side: Side, p: Point) -> bool {
        let Some(m) = self.monitors.iter().find(|m| m.contains(p)) else {
            return false;
        };
        let b = self.bounds();
        match side {
            Side::Left => m.l == b.l,
            Side::Right => m.r == b.r,
            Side::Top => m.t == b.t,
            Side::Bottom => m.b == b.b,
        }
    }

    /// 主显示器（包含原点的那块）中心，用作驱动对方时本机光标的停放点。
    pub fn park_point(&self) -> Point {
        self.monitors
            .iter()
            .find(|m| m.contains(Point::new(0, 0)))
            .or(self.monitors.first())
            .map(|m| m.center())
            .unwrap_or(Point::new(0, 0))
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Serialize, Deserialize)]
pub struct Layout {
    /// 对方在本机的哪一侧。
    pub side: Side,
    /// 沿边错开量（本机像素），定义见模块注释。
    pub offset: i32,
    /// 对方像素 → 本机像素 的缩放（两边 DPI 差别大时可调；默认 1）。
    pub scale: f64,
}

impl Default for Layout {
    fn default() -> Self {
        Self { side: Side::Right, offset: 0, scale: 1.0 }
    }
}

/// 一维区间映射所需的数据：本机边上的坐标 a（本机像素）↔ 对方边上的坐标 b（对方像素）。
impl Layout {
    fn scale(&self) -> f64 {
        if self.scale.is_finite() && self.scale > 0.01 { self.scale } else { 1.0 }
    }

    /// 对方电脑看到的同一个排布。
    pub fn mirrored(&self) -> Layout {
        let s = self.scale();
        Layout { side: self.side.opposite(), offset: (-(self.offset as f64) / s).round() as i32, scale: 1.0 / s }
    }

    /// 对方外接矩形放到本机坐标系里的位置（本机像素，浮点）。返回 (l, t, r, b)。
    pub fn peer_rect_in_mine(&self, mine: &Desk, peer: &Desk) -> (f64, f64, f64, f64) {
        let me = mine.bounds();
        let pb = peer.bounds();
        let s = self.scale();
        let (w, h) = (pb.w() as f64 * s, pb.h() as f64 * s);
        let o = self.offset as f64;
        match self.side {
            Side::Right => (me.r as f64, me.t as f64 + o, me.r as f64 + w, me.t as f64 + o + h),
            Side::Left => (me.l as f64 - w, me.t as f64 + o, me.l as f64, me.t as f64 + o + h),
            Side::Bottom => (me.l as f64 + o, me.b as f64, me.l as f64 + o + w, me.b as f64 + h),
            Side::Top => (me.l as f64 + o, me.t as f64 - h, me.l as f64 + o + w, me.t as f64),
        }
    }

    /// 本机光标在外边缘 p 处越界：算出它在对方桌面上的入口点。
    /// 两边屏幕高矮不同、错开时，超出相接区段的那部分边也能过去：进到对方那条边上最近的一点
    /// （不然顶着那段边怎么推都过不去，像是“失灵”）。但只限朝向对方的那一侧（p 所在显示器顶到桌面外接矩形那一边）——
    /// 多屏时别的显示器在同方向的外边缘不跨。不在外边缘时返回 None。
    #[allow(dead_code)]
    pub fn exit_to_peer(&self, mine: &Desk, peer: &Desk, p: Point) -> Option<Point> {
        if mine.is_empty() || peer.is_empty() || !mine.on_outer_edge(self.side, p) {
            return None;
        }
        let me = mine.bounds();
        let pb = peer.bounds();
        let s = self.scale();
        let o = self.offset as f64;
        // 沿边坐标：本机像素 → 对方像素
        let (along_mine, start_mine) = if self.side.horizontal() { (p.y as f64, me.t as f64 + o) } else { (p.x as f64, me.l as f64 + o) };
        let (len_peer, base) = if self.side.horizontal() { (pb.h(), pb.t) } else { (pb.w(), pb.l) };
        if len_peer <= 0 {
            return None;
        }
        let raw = (along_mine - start_mine) / s;
        if (raw < 0.0 || raw >= len_peer as f64) && !mine.edge_on_bounds(self.side, p) {
            return None;
        }
        // 超出相接区段：钳到对方那条边上最近的一点
        let along_peer_rel = raw.clamp(0.0, (len_peer - 1) as f64);
        let a = base.saturating_add(along_peer_rel.floor() as i32);
        // 进入对方桌面：贴着对方朝向本机的那条边
        let probe = match self.side {
            Side::Right => Point::new(pb.l, a),
            Side::Left => Point::new(pb.r.saturating_sub(1), a),
            Side::Bottom => Point::new(a, pb.t),
            Side::Top => Point::new(a, pb.b.saturating_sub(1)),
        };
        // 那一行/列上对方最靠近本机的显示器边缘
        let entry = edge_point_facing(peer, self.side.opposite(), probe)?;
        Some(entry)
    }

    /// 对方桌面上的虚拟光标想从 p 继续往本机方向移动（已在对方朝向本机的外边缘）：算出回到本机的落点。
    /// 超出相接区段时同样钳到本机那条边上最近的一点；那一行/列本机没有屏幕（多屏有缺口）时返回 None。
    #[allow(dead_code)]
    pub fn return_to_me(&self, mine: &Desk, peer: &Desk, p: Point) -> Option<Point> {
        if mine.is_empty() || peer.is_empty() || !peer.on_outer_edge(self.side.opposite(), p) {
            return None;
        }
        let me = mine.bounds();
        let pb = peer.bounds();
        let s = self.scale();
        let o = self.offset as f64;
        let along_peer = if self.side.horizontal() { (p.y - pb.t) as f64 } else { (p.x - pb.l) as f64 };
        let along_mine = along_peer * s + o + if self.side.horizontal() { me.t as f64 } else { me.l as f64 };
        let (lo, hi) = if self.side.horizontal() { (me.t, me.b) } else { (me.l, me.r) };
        if hi <= lo {
            return None;
        }
        let raw = along_mine.floor() as i32;
        if (raw < lo || raw >= hi) && !peer.edge_on_bounds(self.side.opposite(), p) {
            return None;
        }
        let a = raw.clamp(lo, hi - 1);
        let probe = match self.side {
            Side::Right => Point::new(me.r.saturating_sub(1), a),
            Side::Left => Point::new(me.l, a),
            Side::Bottom => Point::new(a, me.b.saturating_sub(1)),
            Side::Top => Point::new(a, me.t),
        };
        edge_point_facing(mine, self.side, probe)
    }
}

/// 在 `desk` 上，沿着 `probe` 所在的行（side 为左右时）或列（上下时），找 `side` 方向最外侧显示器的边缘点。
/// 例如 side=Right：在 y=probe.y 这一行上，取所有覆盖这一行的显示器中 r 最大的那块，返回 (r-1, y)。
fn edge_point_facing(desk: &Desk, side: Side, probe: Point) -> Option<Point> {
    let cands = desk.monitors.iter().filter(|m| if side.horizontal() { probe.y >= m.t && probe.y < m.b } else { probe.x >= m.l && probe.x < m.r });
    match side {
        Side::Right => cands.max_by_key(|m| m.r).map(|m| Point::new(m.r.saturating_sub(1).max(m.l), probe.y)),
        Side::Left => cands.min_by_key(|m| m.l).map(|m| Point::new(m.l, probe.y)),
        Side::Bottom => cands.max_by_key(|m| m.b).map(|m| Point::new(probe.x, m.b.saturating_sub(1).max(m.t))),
        Side::Top => cands.min_by_key(|m| m.t).map(|m| Point::new(probe.x, m.t)),
    }
}

/// 对方桌面上的虚拟光标：控制端在本地维护，不等网络往返就能判断“回来”。
#[derive(Clone, Debug)]
pub struct VirtualCursor {
    pub pos: Point,
    rem_x: f64,
    rem_y: f64,
}

#[allow(dead_code)]
pub enum Step {
    /// 光标仍在对方桌面上，新位置。
    Moved(Point),
    /// 越过朝向本机的边：回到本机这个点。
    Return(Point),
}

/// 多机模式下的虚拟光标单步结果。
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum StepMulti {
    /// 仍在当前目标桌面上。
    Moved(Point),
    /// 跨回本机：`pos` 是本机落点，`local_side` 是本机被跨入的那条边（用于向内挪 1px 与 disarm）。
    ReturnHome { pos: Point, local_side: Side },
    /// 直接从当前被控机 B 跨到另一台已连接机器 C（A→B→C 串联）。
    SwitchPeer { target_id: String, entry: Point },
}

impl VirtualCursor {
    pub fn new(pos: Point) -> Self {
        Self { pos, rem_x: 0.0, rem_y: 0.0 }
    }

    /// 应用一次相对移动（本机像素 × speed）。
    #[allow(dead_code)]
    pub fn step(&mut self, dx: i32, dy: i32, speed: f64, layout: &Layout, mine: &Desk, peer: &Desk) -> Step {
        let fx = dx as f64 * speed + self.rem_x;
        let fy = dy as f64 * speed + self.rem_y;
        let ix = fx.trunc();
        let iy = fy.trunc();
        self.rem_x = fx - ix;
        self.rem_y = fy - iy;
        let want = Point::new(self.pos.x.saturating_add(ix as i32), self.pos.y.saturating_add(iy as i32));
        // 往本机方向推出对方的外边缘？
        let toward_me = match layout.side {
            Side::Right => want.x < self.pos.x,
            Side::Left => want.x > self.pos.x,
            Side::Bottom => want.y < self.pos.y,
            Side::Top => want.y > self.pos.y,
        };
        // 先钳在当前所在的显示器里，确实落进另一块显示器才换过去
        let clamped = peer.clamp_from(self.pos, want);
        if toward_me && clamped != want {
            // 用“刚好贴边”的那个点判断回程（沿边方向保留移动）
            let edge = match layout.side {
                Side::Right | Side::Left => peer.clamp_from(self.pos, Point::new(want.x, clamped.y)),
                _ => peer.clamp_from(self.pos, Point::new(clamped.x, want.y)),
            };
            if let Some(back) = layout.return_to_me(mine, peer, edge) {
                self.rem_x = 0.0;
                self.rem_y = 0.0;
                return Step::Return(back);
            }
        }
        self.pos = clamped;
        Step::Moved(clamped)
    }

    /// 多机画布模式：检查当前被控机四条外边缘，支持回到本机或直接串联切往另一台已连接电脑（A→B→C）。
    /// `allow_cross == false`（如鼠标键按着拖动中）时绝不跨屏，贴边停住。
    pub fn step_multi(
        &mut self,
        dx: i32,
        dy: i32,
        speed: f64,
        current: &CanvasNode<'_>,
        local_id: &str,
        all_nodes: &[CanvasNode<'_>],
        allow_cross: bool,
    ) -> StepMulti {
        let fx = dx as f64 * speed + self.rem_x;
        let fy = dy as f64 * speed + self.rem_y;
        let ix = fx.trunc();
        let iy = fy.trunc();
        self.rem_x = fx - ix;
        self.rem_y = fy - iy;
        let want = Point::new(self.pos.x.saturating_add(ix as i32), self.pos.y.saturating_add(iy as i32));
        let clamped = current.desk.clamp_from(self.pos, want);
        if allow_cross && clamped != want {
            let ox = want.x as i64 - clamped.x as i64;
            let oy = want.y as i64 - clamped.y as i64;
            let mut sides = Vec::with_capacity(2);
            let h_side = if ox < 0 {
                Some(Side::Left)
            } else if ox > 0 {
                Some(Side::Right)
            } else {
                None
            };
            let v_side = if oy < 0 {
                Some(Side::Top)
            } else if oy > 0 {
                Some(Side::Bottom)
            } else {
                None
            };
            if ox.abs() >= oy.abs() {
                if let Some(s) = h_side {
                    sides.push(s);
                }
                if let Some(s) = v_side {
                    sides.push(s);
                }
            } else {
                if let Some(s) = v_side {
                    sides.push(s);
                }
                if let Some(s) = h_side {
                    sides.push(s);
                }
            }
            for side in sides {
                let edge = match side {
                    Side::Left | Side::Right => current.desk.clamp_from(self.pos, Point::new(want.x, clamped.y)),
                    Side::Top | Side::Bottom => current.desk.clamp_from(self.pos, Point::new(clamped.x, want.y)),
                };
                if let Some((target_id, entry)) = find_crossing(current, side, edge, all_nodes) {
                    self.rem_x = 0.0;
                    self.rem_y = 0.0;
                    if target_id == local_id {
                        return StepMulti::ReturnHome { pos: entry, local_side: side.opposite() };
                    }
                    return StepMulti::SwitchPeer { target_id, entry };
                }
            }
        }
        self.pos = clamped;
        StepMulti::Moved(clamped)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn one(w: i32, h: i32) -> Desk {
        Desk::new(vec![Rect::new(0, 0, w, h)])
    }

    #[test]
    fn mirror_roundtrip() {
        let l = Layout { side: Side::Right, offset: 120, scale: 2.0 };
        let m = l.mirrored();
        assert_eq!(m.side, Side::Left);
        assert_eq!(m.offset, -60);
        assert!((m.scale - 0.5).abs() < 1e-9);
        let back = m.mirrored();
        assert_eq!(back.side, Side::Right);
        assert_eq!(back.offset, 120);
    }

    #[test]
    fn cross_right_and_back_same_size() {
        let a = one(1920, 1080);
        let b = one(1920, 1080);
        let l = Layout::default();
        // 不在边上：不跨
        assert_eq!(l.exit_to_peer(&a, &b, Point::new(1000, 500)), None);
        // 右边缘
        let e = l.exit_to_peer(&a, &b, Point::new(1919, 500)).unwrap();
        assert_eq!(e, Point::new(0, 500));
        // 对方左边缘往回
        let r = l.return_to_me(&a, &b, Point::new(0, 500)).unwrap();
        assert_eq!(r, Point::new(1919, 500));
    }

    #[test]
    fn offset_limits_zone() {
        let a = one(1920, 1080);
        let b = one(1920, 1080);
        // 对方往下错开 500：本机 y<500 的那段边没有对方屏幕 → 进到对方边上最近的一点（顶上）
        let l = Layout { side: Side::Right, offset: 500, scale: 1.0 };
        assert_eq!(l.exit_to_peer(&a, &b, Point::new(1919, 100)), Some(Point::new(0, 0)));
        assert_eq!(l.exit_to_peer(&a, &b, Point::new(1919, 600)), Some(Point::new(0, 100)));
        // 对方 y=700 回来 → 本机 y=1200 超出本机屏幕：落到本机边上最近的一点（底下）
        assert_eq!(l.return_to_me(&a, &b, Point::new(0, 700)), Some(Point::new(1919, 1079)));
        assert_eq!(l.return_to_me(&a, &b, Point::new(0, 300)), Some(Point::new(1919, 800)));
    }

    #[test]
    fn scale_maps_along() {
        let a = one(1920, 1080);
        let b = one(3840, 2160);
        // 对方 4K 按 0.5 缩放后正好和本机一样高
        let l = Layout { side: Side::Left, offset: 0, scale: 0.5 };
        assert_eq!(l.exit_to_peer(&a, &b, Point::new(0, 540)), Some(Point::new(3839, 1080)));
        assert_eq!(l.return_to_me(&a, &b, Point::new(3839, 1080)), Some(Point::new(0, 540)));
    }

    #[test]
    fn multi_monitor_inner_edge_does_not_cross() {
        // 本机两块屏左右并排
        let a = Desk::new(vec![Rect::new(0, 0, 1920, 1080), Rect::new(1920, 0, 3840, 1080)]);
        let b = one(1920, 1080);
        let l = Layout::default();
        assert_eq!(l.exit_to_peer(&a, &b, Point::new(1919, 500)), None); // 内侧边
        assert!(l.exit_to_peer(&a, &b, Point::new(3839, 500)).is_some());
    }

    #[test]
    fn uneven_monitors_clamp() {
        // L 形：右下角没有屏幕
        let d = Desk::new(vec![Rect::new(0, 0, 1920, 1080), Rect::new(1920, 0, 3840, 540)]);
        assert_eq!(d.clamp(Point::new(3000, 900)), Point::new(3000, 539));
        assert!(d.on_outer_edge(Side::Right, Point::new(1919, 800))); // 那段右边外面没屏幕
        assert!(!d.on_outer_edge(Side::Right, Point::new(1919, 300)));
    }

    #[test]
    fn l_shape_clamp_stays_on_current_monitor() {
        // 左边一块 1920x1080，右边一块只有上半截（右下角是空洞）
        let d = Desk::new(vec![Rect::new(0, 0, 1920, 1080), Rect::new(1920, 0, 3840, 540)]);
        // 在右边那块往下推进空洞：贴着它的下边，不跳到左边那块（旧逻辑会跳到“最近的” (1919, 700)）
        assert_eq!(d.clamp_from(Point::new(1930, 530), Point::new(1930, 700)), Point::new(1930, 539));
        assert_eq!(d.clamp(Point::new(1930, 700)), Point::new(1919, 700));
        // 在左边那块往右推进空洞：贴着左边那块的右边
        assert_eq!(d.clamp_from(Point::new(1900, 800), Point::new(1950, 820)), Point::new(1919, 820));
        // 目标确实落在另一块显示器里：换过去
        assert_eq!(d.clamp_from(Point::new(1900, 300), Point::new(1950, 310)), Point::new(1950, 310));
        // from 不在任何显示器上：退回最近的
        assert_eq!(d.clamp_from(Point::new(5000, 5000), Point::new(3000, 900)), Point::new(3000, 539));

        // 对方是 L 形：虚拟光标在右边那块里往下推，停在那块的下边
        let a = one(1920, 1080);
        let l = Layout::default();
        let mut vc = VirtualCursor::new(Point::new(1930, 530));
        match vc.step(0, 100, 1.0, &l, &a, &d) {
            Step::Moved(p) => assert_eq!(p, Point::new(1930, 539)),
            _ => panic!(),
        }
    }

    #[test]
    fn degenerate_and_extreme_rects_do_not_panic() {
        let r = Rect::new(100, 100, 100, 50); // r <= l、b <= t
        assert_eq!(r.w(), 0);
        assert_eq!(r.h(), 0);
        assert_eq!(r.clamp(Point::new(500, -500)), Point::new(100, 100));
        let _ = r.center();
        let r = Rect::new(i32::MIN, i32::MIN, i32::MAX, i32::MAX);
        assert_eq!(r.w(), i32::MAX);
        let _ = r.center();
        let _ = r.dist2(Point::new(i32::MIN, i32::MAX));
        let d = Desk::new(vec![Rect::new(i32::MAX - 10, 0, i32::MAX, 10), Rect::new(5, 5, 5, 5)]);
        let _ = d.clamp(Point::new(i32::MIN, i32::MIN));
        let _ = d.park_point();
        assert!(!d.on_outer_edge(Side::Right, Point::new(i32::MAX, 0)));
        let a = one(1920, 1080);
        let l = Layout { side: Side::Left, offset: i32::MIN, scale: 1e9 };
        let _ = l.exit_to_peer(&a, &d, Point::new(0, 500));
        let _ = l.return_to_me(&a, &d, Point::new(i32::MAX - 10, 3));
        let mut vc = VirtualCursor::new(Point::new(i32::MAX - 5, 3));
        let _ = vc.step(i32::MAX, i32::MIN, 20.0, &l, &a, &d);
    }

    #[test]
    fn virtual_cursor_returns() {
        let a = one(1920, 1080);
        let b = one(1920, 1080);
        let l = Layout::default();
        let mut vc = VirtualCursor::new(Point::new(5, 500));
        match vc.step(-3, 0, 1.0, &l, &a, &b) {
            Step::Moved(p) => assert_eq!(p, Point::new(2, 500)),
            _ => panic!(),
        }
        match vc.step(-10, 4, 1.0, &l, &a, &b) {
            Step::Return(p) => assert_eq!(p, Point::new(1919, 504)),
            _ => panic!("should return"),
        }
    }

    #[test]
    fn clamp_only_on_side_facing_peer() {
        // 本机：外接显示器 0..2560（高 1440）在左，笔记本 2560..4480（y 360..1440）在右；对方在右侧
        let mine = Desk::new(vec![Rect::new(0, 0, 2560, 1440), Rect::new(2560, 360, 4480, 1440)]);
        let peer = one(1920, 1080);
        let l = Layout { side: Side::Right, offset: 360, scale: 1.0 };
        // 外接显示器右缘 y=100 旁边没有屏（外边缘），但它不朝向对方：不跨
        assert_eq!(l.exit_to_peer(&mine, &peer, Point::new(2559, 100)), None);
        // 笔记本右缘（朝向对方）：照常跨
        assert_eq!(l.exit_to_peer(&mine, &peer, Point::new(4479, 400)), Some(Point::new(0, 40)));
    }

    #[test]
    fn virtual_cursor_returns_outside_zone() {
        let a = one(1920, 1080);
        let b = one(1920, 2160);
        let l = Layout { side: Side::Right, offset: 0, scale: 1.0 };
        // 对方 y=1500 处往左推：本机没有 y=1500，落到本机边上最近的一点
        let mut vc = VirtualCursor::new(Point::new(0, 1500));
        match vc.step(-10, 0, 1.0, &l, &a, &b) {
            Step::Return(p) => assert_eq!(p, Point::new(1919, 1079)),
            _ => panic!("should return"),
        }
        // 本机那一行有缺口（两块屏中间没有屏幕）：挡住
        let gap = Desk::new(vec![Rect::new(0, 0, 1920, 500), Rect::new(0, 600, 1920, 1080)]);
        let mut vc = VirtualCursor::new(Point::new(0, 550));
        match vc.step(-10, 0, 1.0, &l, &gap, &b) {
            Step::Moved(p) => assert_eq!(p, Point::new(0, 550)),
            _ => panic!("should be blocked"),
        }
    }

    #[test]
    fn speed_keeps_remainder() {
        let a = one(1920, 1080);
        let b = one(1920, 1080);
        let l = Layout::default();
        let mut vc = VirtualCursor::new(Point::new(100, 100));
        for _ in 0..4 {
            vc.step(1, 0, 0.5, &l, &a, &b);
        }
        assert_eq!(vc.pos, Point::new(102, 100));
    }

    #[test]
    fn calibrate_single_line_horizontal_and_vertical() {
        let mine = one(2560, 1440);
        let peer = one(2560, 1600);
        let my_pos = NodePos { x: 0, y: 0, scale: 1.0 };
        let peer_pos = NodePos { x: 2560, y: 0, scale: 1.0 };
        // 水平单线：本机 y=540 与对方 y=398 物理齐平 → 对方顶边应下移 540 - 398 = +142
        let r = solve_calibration(&mine, my_pos, &peer, peer_pos, CalibrationAxis::Horizontal, Side::Right, 540, 398, None);
        assert_eq!(r.offset, 142);
        assert_eq!(r.peer_pos.x, 2560);
        assert_eq!(r.peer_pos.y, 142);
        assert!((r.rel_scale - 1.0).abs() < 1e-6);
        assert!(!r.dual_solved);

        // 垂直单线：对方在上方，本机 x=920 与对方 x=1180 铅垂对齐 → 对方左边应左移 920 - 1180 = -260
        let peer4k = one(3840, 2160);
        let rv = solve_calibration(&mine, my_pos, &peer4k, peer_pos, CalibrationAxis::Vertical, Side::Top, 920, 1180, None);
        assert_eq!(rv.offset, -260);
        assert_eq!(rv.peer_pos.x, -260);
        assert_eq!(rv.peer_pos.y, -2160);
        assert_eq!(rv.layout.side, Side::Top);
    }

    #[test]
    fn calibrate_dual_line_solves_scale_and_offset() {
        let mine = one(2560, 1440);
        let peer = one(2560, 1600);
        let my_pos = NodePos { x: 0, y: 0, scale: 1.0 };
        let peer_pos = NodePos { x: 2560, y: 0, scale: 1.0 };
        // 本机线 A=320, B=940 (Δ=620)；对方线 A=178, B=703 (Δ=525) → 比例 620/525 ≈ 1.18
        let r = solve_calibration(
            &mine,
            my_pos,
            &peer,
            peer_pos,
            CalibrationAxis::Horizontal,
            Side::Right,
            320,
            178,
            Some((940, 703)),
        );
        assert!(r.dual_solved);
        assert!((r.rel_scale - 1.18).abs() < 1e-6);
        // 中点校验：本机中点 630，对方中点 440.5 * 1.18 = 519.79 → 偏移 ≈ +110
        assert!((r.offset - 110).abs() <= 1);
        // 间距过小（< 64px）回退单线不除零
        let tiny = solve_calibration(
            &mine,
            my_pos,
            &peer,
            peer_pos,
            CalibrationAxis::Horizontal,
            Side::Right,
            500,
            400,
            Some((520, 410)),
        );
        assert!(!tiny.dual_solved);
        assert!((tiny.rel_scale - 1.0).abs() < 1e-6);
    }

    #[test]
    fn facing_monitor_and_local_multi_calibration() {
        // L 形双屏：左主屏 2560x1440，右副屏 1920x1080 偏下
        let mons = vec![Rect::new(0, 0, 2560, 1440), Rect::new(2560, 360, 4480, 1440)];
        let d = Desk::new(mons.clone());
        assert_eq!(facing_monitor_index(&d, Side::Right), 1);
        assert_eq!(facing_monitor_index(&d, Side::Left), 0);

        // 同机双屏水平校准：左主屏 y=720 与右副屏 y=900（距副屏顶边 540px）物理齐平
        // → 副屏顶边应移到 720 - 540 = 180，紧贴主屏右缘 x=2560
        let res = solve_local_monitors_calibration(&mons, 0, 1, CalibrationAxis::Horizontal, Side::Right, 720, 900)
            .unwrap();
        assert_eq!(res.rects[0], Rect::new(0, 0, 2560, 1440));
        assert_eq!(res.rects[1], Rect::new(2560, 180, 4480, 1260));
        assert_eq!(res.offset, 180);

        // 若被移动的是主屏（idx_b=0），整体平移确保主屏仍固定在 (0,0)
        let res2 = solve_local_monitors_calibration(&mons, 1, 0, CalibrationAxis::Horizontal, Side::Left, 900, 720)
            .unwrap();
        assert_eq!(res2.rects[0].l, 0);
        assert_eq!(res2.rects[0].t, 0);
        assert_eq!(res2.rects[1], Rect::new(2560, 180, 4480, 1260));
    }
}
