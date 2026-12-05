import type {
  AppSnapshot,
  LayoutState,
  MonitorInfo,
  NodePos,
  PeerSnapshot,
  Side,
  UiCmd,
} from "../types/kmlink";

export const SCALE_MIN = 0.25;
export const SCALE_MAX = 4.0;
export const SCALE_STEP = 0.05;
export const NAME_MAX = 16;
export const SEAM_TOL = 2.0;
export const MAX_PEERS = 8;

export interface Bounds {
  l: number;
  t: number;
  r: number;
  b: number;
  w: number;
  h: number;
}

export interface StageView {
  k: number;
  ox: number;
  oy: number;
}

export interface ScreenBox {
  x: number;
  y: number;
  w: number;
  h: number;
  mon: MonitorInfo;
}

export function isHorizontal(side: Side): boolean {
  return side === "left" || side === "right";
}

export function sideLabelZh(side: Side): string {
  switch (side) {
    case "left":
      return "左侧";
    case "right":
      return "右侧";
    case "top":
      return "上方";
    case "bottom":
      return "下方";
  }
}

export function deskBounds(monitors: MonitorInfo[]): Bounds {
  if (monitors.length === 0) {
    return { l: 0, t: 0, r: 1920, b: 1080, w: 1920, h: 1080 };
  }
  let l = monitors[0].l;
  let t = monitors[0].t;
  let r = monitors[0].r;
  let b = monitors[0].b;
  for (let i = 1; i < monitors.length; i++) {
    const m = monitors[i];
    if (m.l < l) l = m.l;
    if (m.t < t) t = m.t;
    if (m.r > r) r = m.r;
    if (m.b > b) b = m.b;
  }
  return { l, t, r, b, w: Math.max(1, r - l), h: Math.max(1, b - t) };
}

export function sanitizeScale(s: number): number {
  if (!Number.isFinite(s) || s <= 0.01) return 1.0;
  return Math.min(SCALE_MAX, Math.max(SCALE_MIN, s));
}

export function stepScale(s: number, steps: number): number {
  const n = Math.round(sanitizeScale(s) / SCALE_STEP) + steps;
  const v = Math.min(SCALE_MAX, Math.max(SCALE_MIN, n * SCALE_STEP));
  return Math.round(v * 100) / 100;
}

/** 保留旧版小数显示格式：`1.00`（2 位小数）。 */
export function formatScale(s: number): string {
  return sanitizeScale(s).toFixed(2);
}

export function clampOffset(me: Bounds, side: Side, pw: number, ph: number, offset: number): number {
  const mlen = isHorizontal(side) ? me.h : me.w;
  const plen = isHorizontal(side) ? ph : pw;
  const hi = mlen - 1;
  const lo = Math.floor(-plen) + 1;
  if (lo > hi) return hi;
  return Math.min(hi, Math.max(lo, Math.round(offset)));
}

export function peerPosFromLayout(me: Bounds, pb: Bounds, layout: LayoutState): { l: number; t: number } {
  const sc = sanitizeScale(layout.scale);
  const pw = pb.w * sc;
  const ph = pb.h * sc;
  const o = layout.offset;
  switch (layout.side) {
    case "right":
      return { l: me.r, t: me.t + o };
    case "left":
      return { l: me.l - pw, t: me.t + o };
    case "bottom":
      return { l: me.l + o, t: me.b };
    case "top":
      return { l: me.l + o, t: me.t - ph };
  }
}

export function snapPeer(me: Bounds, pw: number, ph: number, l: number, t: number): { side: Side; offset: number } {
  const cx = l + pw / 2;
  const cy = t + ph / 2;
  const mcx = (me.l + me.r) / 2;
  const mcy = (me.t + me.b) / 2;
  const nx = (cx - mcx) / Math.max(1, (me.w + pw) / 2);
  const ny = (cy - mcy) / Math.max(1, (me.h + ph) / 2);
  let side: Side;
  let raw: number;
  if (Math.abs(nx) >= Math.abs(ny)) {
    side = nx >= 0 ? "right" : "left";
    raw = t - me.t;
  } else {
    side = ny >= 0 ? "bottom" : "top";
    raw = l - me.l;
  }
  return { side, offset: clampOffset(me, side, pw, ph, Math.round(raw)) };
}

/** 计算把本机 + 对方外接矩形居中适配到舞台区域内的缩放与偏移。 */
export function fitView(
  me: Bounds,
  peerL: number,
  peerT: number,
  pw: number,
  ph: number,
  arenaW: number,
  arenaH: number,
  padX = 34,
  padY = 20
): StageView {
  const minX = Math.min(me.l, peerL);
  const minY = Math.min(me.t, peerT);
  const maxX = Math.max(me.r, peerL + pw);
  const maxY = Math.max(me.b, peerT + ph);
  const totalW = Math.max(1, maxX - minX);
  const totalH = Math.max(1, maxY - minY);
  const availW = Math.max(40, arenaW - padX * 2);
  const availH = Math.max(40, arenaH - padY * 2);
  const k = Math.min(availW / totalW, availH / totalH);
  const ox = (arenaW - totalW * k) / 2 - minX * k;
  const oy = (arenaH - totalH * k) / 2 - minY * k;
  return { k, ox, oy };
}

export interface ContactSeam {
  vertical: boolean;
  line: number;
  segments: Array<[number, number]>;
}

/** 计算本机与对方在贴合边上的相接区间（世界坐标系，用于点亮磁吸光缝）。 */
export function contactSegments(
  mine: MonitorInfo[],
  peer: MonitorInfo[],
  peerL: number,
  peerT: number,
  scale: number,
  side: Side
): ContactSeam {
  const me = deskBounds(mine);
  const pb = deskBounds(peer);
  const sc = sanitizeScale(scale);
  const pw = pb.w * sc;
  const ph = pb.h * sc;
  const pRects = peer.map((m) => ({
    l: peerL + (m.l - pb.l) * sc,
    t: peerT + (m.t - pb.t) * sc,
    r: peerL + (m.r - pb.l) * sc,
    b: peerT + (m.b - pb.t) * sc,
  }));
  const pBounds = { l: peerL, t: peerT, r: peerL + pw, b: peerT + ph };
  const near = (a: number, b: number) => Math.abs(a - b) < 1.0;

  let line: number;
  let mi: Array<[number, number]>;
  let pi: Array<[number, number]>;
  if (side === "left") {
    line = me.l;
    mi = mine.filter((m) => m.l === me.l).map((m) => [m.t, m.b]);
    pi = pRects.filter((p) => near(p.r, pBounds.r)).map((p) => [p.t, p.b]);
  } else if (side === "right") {
    line = me.r;
    mi = mine.filter((m) => m.r === me.r).map((m) => [m.t, m.b]);
    pi = pRects.filter((p) => near(p.l, pBounds.l)).map((p) => [p.t, p.b]);
  } else if (side === "top") {
    line = me.t;
    mi = mine.filter((m) => m.t === me.t).map((m) => [m.l, m.r]);
    pi = pRects.filter((p) => near(p.b, pBounds.b)).map((p) => [p.l, p.r]);
  } else {
    line = me.b;
    mi = mine.filter((m) => m.b === me.b).map((m) => [m.l, m.r]);
    pi = pRects.filter((p) => near(p.t, pBounds.t)).map((p) => [p.l, p.r]);
  }

  const segments: Array<[number, number]> = [];
  for (const a of mi) {
    for (const b of pi) {
      const lo = Math.max(a[0], b[0]);
      const hi = Math.min(a[1], b[1]);
      if (hi > lo) segments.push([lo, hi]);
    }
  }
  return { vertical: isHorizontal(side), line, segments };
}

export function statusText(side: Side, offset: number): string {
  const o = Math.round(offset);
  if (o === 0) {
    return `在本机${sideLabelZh(side)} · 对齐`;
  }
  const dir = isHorizontal(side) ? (o > 0 ? "下移" : "上移") : o > 0 ? "右移" : "左移";
  return `在本机${sideLabelZh(side)} · ${dir} ${Math.abs(o)} px`;
}

export function monitorKey(mon: Pick<MonitorInfo, "l" | "t" | "r" | "b" | "key">): string {
  const k = mon.key?.trim();
  return k ? k : `${mon.l},${mon.t},${mon.r},${mon.b}`;
}

export function resText(mon: MonitorInfo, offline?: boolean): string {
  const w = mon.r - mon.l;
  const h = mon.b - mon.t;
  if (offline) {
    return `${w}×${h} · 上次记录`;
  }
  if (mon.dpi && mon.dpi > 0) {
    const pct = Math.floor((mon.dpi * 100 + 48) / 96);
    return `${w}×${h} · ${pct}%`;
  }
  return `${w}×${h}`;
}

export function shortKey(key: string): string {
  const chars = Array.from(key.trim());
  if (chars.length <= 17) return key.trim();
  return `${chars.slice(0, 8).join("")}…${chars.slice(-7).join("")}`;
}

export function cleanName(s: string): string | null {
  const t = s.trim();
  if (!t || Array.from(t).length > NAME_MAX) return null;
  for (const ch of t) {
    const code = ch.charCodeAt(0);
    if (code < 0x20 || code === 0x7f) return null;
  }
  return t;
}

// ═════════ 多机 2D 画布几何与归一化辅助 ═════════

export interface WorldRect {
  l: number;
  t: number;
  r: number;
  b: number;
}

export interface CanvasNode {
  id: string;
  x: number;
  y: number;
  scale: number;
  monitors: MonitorInfo[];
  connected?: boolean;
  paused?: boolean;
  num?: number;
  name?: string;
}

export interface SnapResult {
  x: number;
  y: number;
  anchorId: string | null;
  side: Side | null;
  offset: number;
}

export interface PairSeam extends ContactSeam {
  aId: string;
  bId: string;
  live: boolean;
  paused?: boolean;
}

export function padNodeNum(num: number): string {
  return String(Math.max(0, Math.round(num))).padStart(2, "0");
}

export function nodeBounds(node: Pick<CanvasNode, "x" | "y" | "scale" | "monitors">): Bounds {
  const b = deskBounds(node.monitors);
  const sc = sanitizeScale(node.scale);
  const w = b.w * sc;
  const h = b.h * sc;
  return { l: node.x, t: node.y, r: node.x + w, b: node.y + h, w, h };
}

export function nodeMonitorRects(node: Pick<CanvasNode, "x" | "y" | "scale" | "monitors">): WorldRect[] {
  const mons: MonitorInfo[] =
    node.monitors.length > 0
      ? node.monitors
      : [{ l: 0, t: 0, r: 1920, b: 1080, dpi: null, primary: true }];
  const b = deskBounds(mons);
  const sc = sanitizeScale(node.scale);
  return mons.map((m) => ({
    l: node.x + (m.l - b.l) * sc,
    t: node.y + (m.t - b.t) * sc,
    r: node.x + (m.r - b.l) * sc,
    b: node.y + (m.b - b.t) * sc,
  }));
}

export function rectsOverlap(a: WorldRect, b: WorldRect, eps = 0.5): boolean {
  return a.l < b.r - eps && a.r > b.l + eps && a.t < b.b - eps && a.b > b.t + eps;
}

/** 将所有 N 台电脑的外接矩形整体居中适配进舞台视口。 */
export function fitCanvasView(
  nodes: Array<Pick<CanvasNode, "x" | "y" | "scale" | "monitors">>,
  arenaW: number,
  arenaH: number,
  padX = 34,
  padY = 20
): StageView {
  if (nodes.length === 0) {
    return { k: 1, ox: arenaW / 2, oy: arenaH / 2 };
  }
  let minX = Infinity;
  let minY = Infinity;
  let maxX = -Infinity;
  let maxY = -Infinity;
  for (const n of nodes) {
    const b = nodeBounds(n);
    if (b.l < minX) minX = b.l;
    if (b.t < minY) minY = b.t;
    if (b.r > maxX) maxX = b.r;
    if (b.b > maxY) maxY = b.b;
  }
  const totalW = Math.max(1, maxX - minX);
  const totalH = Math.max(1, maxY - minY);
  const availW = Math.max(40, arenaW - padX * 2);
  const availH = Math.max(40, arenaH - padY * 2);
  const k = Math.min(availW / totalW, availH / totalH);
  const ox = (arenaW - totalW * k) / 2 - minX * k;
  const oy = (arenaH - totalH * k) / 2 - minY * k;
  return { k, ox, oy };
}

function clampTangent(raw: number, oStart: number, oEnd: number, mLen: number): number {
  const lo = Math.floor(oStart - mLen) + 1;
  const hi = Math.ceil(oEnd) - 1;
  if (lo > hi) return Math.round(oStart);
  return Math.min(hi, Math.max(lo, Math.round(raw)));
}

/**
 * 磁吸贴边 + 全局防重叠：将拖动中的电脑贴靠到最接近且不与任何其他电脑重叠的邻居边缘。
 * 坐标按外推取整（ceil/floor），保证浮点缩放下既不重叠、缝隙也始终小于 SEAM_TOL。
 */
export function snapNodeToNeighbors(
  moving: Pick<CanvasNode, "scale" | "monitors">,
  others: Array<Pick<CanvasNode, "id" | "x" | "y" | "scale" | "monitors">>,
  rawX: number,
  rawY: number,
  options?: { alignTol?: number }
): SnapResult {
  const alignTol = options?.alignTol ?? 48;
  const mb = deskBounds(moving.monitors);
  const sc = sanitizeScale(moving.scale);
  const w = mb.w * sc;
  const h = mb.h * sc;

  if (others.length === 0) {
    return { x: Math.round(rawX), y: Math.round(rawY), anchorId: null, side: null, offset: 0 };
  }

  const obs = others.map((o) => ({ id: o.id, b: nodeBounds(o) }));
  const collides = (x: number, y: number): boolean => {
    const r: WorldRect = { l: x, t: y, r: x + w, b: y + h };
    for (const o of obs) {
      if (rectsOverlap(r, o.b, 0.5)) return true;
    }
    return false;
  };

  interface Cand {
    x: number;
    y: number;
    anchorId: string;
    side: Side;
    offset: number;
    dist: number;
  }

  const cands: Cand[] = [];
  const pushIfValid = (x: number, y: number, anchorId: string, side: Side, ob: Bounds, scoreDist?: number) => {
    // 要求沿贴合边与锚点至少有 1 单位重叠，确保鼠标可跨屏
    if (isHorizontal(side)) {
      const ov = Math.min(y + h, ob.b) - Math.max(y, ob.t);
      if (ov < 1) return;
    } else {
      const ov = Math.min(x + w, ob.r) - Math.max(x, ob.l);
      if (ov < 1) return;
    }
    if (collides(x, y)) return;
    const offset = isHorizontal(side) ? Math.round(y - ob.t) : Math.round(x - ob.l);
    const dist = scoreDist ?? Math.hypot(x - rawX, y - rawY);
    cands.push({ x, y, anchorId, side, offset, dist });
  };

  const applyAlignY = (cx: number, baseY: number, ob: Bounds): number => {
    if (alignTol <= 0) return baseY;
    const targets: number[] = [
      Math.round(ob.t),
      Math.round(ob.b - h),
      Math.round(ob.t + (ob.h - h) / 2),
    ];
    for (const o2 of obs) {
      targets.push(Math.round(o2.b.t), Math.round(o2.b.b - h), Math.ceil(o2.b.b), Math.floor(o2.b.t - h));
    }
    let best = baseY;
    let bestDelta = alignTol + 1;
    for (const t of targets) {
      const d = Math.abs(baseY - t);
      if (d <= alignTol && d < bestDelta) {
        const ov = Math.min(t + h, ob.b) - Math.max(t, ob.t);
        if (ov >= 1 && !collides(cx, t)) {
          best = t;
          bestDelta = d;
        }
      }
    }
    return best;
  };

  const applyAlignX = (baseX: number, cy: number, ob: Bounds): number => {
    if (alignTol <= 0) return baseX;
    const targets: number[] = [
      Math.round(ob.l),
      Math.round(ob.r - w),
      Math.round(ob.l + (ob.w - w) / 2),
    ];
    for (const o2 of obs) {
      targets.push(Math.round(o2.b.l), Math.round(o2.b.r - w), Math.ceil(o2.b.r), Math.floor(o2.b.l - w));
    }
    let best = baseX;
    let bestDelta = alignTol + 1;
    for (const t of targets) {
      const d = Math.abs(baseX - t);
      if (d <= alignTol && d < bestDelta) {
        const ov = Math.min(t + w, ob.r) - Math.max(t, ob.l);
        if (ov >= 1 && !collides(t, cy)) {
          best = t;
          bestDelta = d;
        }
      }
    }
    return best;
  };

  for (const o of obs) {
    const ob = o.b;

    // Right of ob
    {
      const cx = Math.ceil(ob.r);
      const baseY = clampTangent(rawY, ob.t, ob.b, h);
      const alignedY = applyAlignY(cx, baseY, ob);
      const baseDist = Math.hypot(cx - rawX, baseY - rawY);
      pushIfValid(cx, alignedY, o.id, "right", ob, baseDist);
      // 若被第三方遮挡，尝试沿 Y 滑出遮挡物上下沿
      if (collides(cx, alignedY)) {
        for (const bk of obs) {
          pushIfValid(cx, Math.floor(bk.b.t - h), o.id, "right", ob);
          pushIfValid(cx, Math.ceil(bk.b.b), o.id, "right", ob);
        }
      }
    }

    // Left of ob
    {
      const cx = Math.floor(ob.l - w);
      const baseY = clampTangent(rawY, ob.t, ob.b, h);
      const alignedY = applyAlignY(cx, baseY, ob);
      const baseDist = Math.hypot(cx - rawX, baseY - rawY);
      pushIfValid(cx, alignedY, o.id, "left", ob, baseDist);
      if (collides(cx, alignedY)) {
        for (const bk of obs) {
          pushIfValid(cx, Math.floor(bk.b.t - h), o.id, "left", ob);
          pushIfValid(cx, Math.ceil(bk.b.b), o.id, "left", ob);
        }
      }
    }

    // Bottom of ob
    {
      const cy = Math.ceil(ob.b);
      const baseX = clampTangent(rawX, ob.l, ob.r, w);
      const alignedX = applyAlignX(baseX, cy, ob);
      const baseDist = Math.hypot(baseX - rawX, cy - rawY);
      pushIfValid(alignedX, cy, o.id, "bottom", ob, baseDist);
      if (collides(alignedX, cy)) {
        for (const bk of obs) {
          pushIfValid(Math.floor(bk.b.l - w), cy, o.id, "bottom", ob);
          pushIfValid(Math.ceil(bk.b.r), cy, o.id, "bottom", ob);
        }
      }
    }

    // Top of ob
    {
      const cy = Math.floor(ob.t - h);
      const baseX = clampTangent(rawX, ob.l, ob.r, w);
      const alignedX = applyAlignX(baseX, cy, ob);
      const baseDist = Math.hypot(baseX - rawX, cy - rawY);
      pushIfValid(alignedX, cy, o.id, "top", ob, baseDist);
      if (collides(alignedX, cy)) {
        for (const bk of obs) {
          pushIfValid(Math.floor(bk.b.l - w), cy, o.id, "top", ob);
          pushIfValid(Math.ceil(bk.b.r), cy, o.id, "top", ob);
        }
      }
    }
  }

  // 兜底：若极端拓扑下全部局部候选被挡，贴靠最外围包络节点（数学上必存在无重叠位置）
  if (cands.length === 0) {
    let rightmost = obs[0];
    for (const o of obs) {
      if (o.b.r > rightmost.b.r) rightmost = o;
    }
    const cx = Math.ceil(rightmost.b.r);
    const cy = clampTangent(rawY, rightmost.b.t, rightmost.b.b, h);
    return {
      x: cx,
      y: cy,
      anchorId: rightmost.id,
      side: "right",
      offset: Math.round(cy - rightmost.b.t),
    };
  }

  cands.sort((a, b) => a.dist - b.dist);
  const best = cands[0];
  return { x: best.x, y: best.y, anchorId: best.anchorId, side: best.side, offset: best.offset };
}

function mergeSegments(segs: Array<[number, number]>): Array<[number, number]> {
  if (segs.length <= 1) return segs;
  const sorted = [...segs].sort((a, b) => a[0] - b[0]);
  const out: Array<[number, number]> = [sorted[0]];
  for (let i = 1; i < sorted.length; i++) {
    const prev = out[out.length - 1];
    const cur = sorted[i];
    if (cur[0] <= prev[1] + 0.5) {
      prev[1] = Math.max(prev[1], cur[1]);
    } else {
      out.push([cur[0], cur[1]]);
    }
  }
  return out;
}

/** 计算画布上所有相邻电脑对的相接缝隙（用于渲染多机发光磁吸缝）。 */
export function allContactSeams(nodes: CanvasNode[], seamTol = SEAM_TOL): PairSeam[] {
  const seams: PairSeam[] = [];
  const prepared = nodes.map((n) => ({
    node: n,
    b: nodeBounds(n),
    rects: nodeMonitorRects(n),
  }));

  const intersectIntervals = (ai: Array<[number, number]>, bi: Array<[number, number]>): Array<[number, number]> => {
    const raw: Array<[number, number]> = [];
    for (const a of ai) {
      for (const b of bi) {
        const lo = Math.max(a[0], b[0]);
        const hi = Math.min(a[1], b[1]);
        if (hi - lo > 0.5) raw.push([lo, hi]);
      }
    }
    return mergeSegments(raw);
  };

  for (let i = 0; i < prepared.length; i++) {
    for (let j = i + 1; j < prepared.length; j++) {
      const a = prepared[i];
      const b = prepared[j];
      const live = a.node.connected !== false && b.node.connected !== false;
      const paused = live && Boolean(a.node.paused || b.node.paused);

      // A 在左、B 在右
      if (Math.abs(a.b.r - b.b.l) <= seamTol) {
        const ai = a.rects.filter((r) => Math.abs(r.r - a.b.r) <= seamTol).map((r): [number, number] => [r.t, r.b]);
        const bi = b.rects.filter((r) => Math.abs(r.l - b.b.l) <= seamTol).map((r): [number, number] => [r.t, r.b]);
        const segments = intersectIntervals(ai, bi);
        if (segments.length > 0) {
          seams.push({
            aId: a.node.id,
            bId: b.node.id,
            vertical: true,
            line: (a.b.r + b.b.l) / 2,
            segments,
            live,
            ...(paused ? { paused: true } : {}),
          });
          continue;
        }
      }

      // B 在左、A 在右
      if (Math.abs(b.b.r - a.b.l) <= seamTol) {
        const ai = a.rects.filter((r) => Math.abs(r.l - a.b.l) <= seamTol).map((r): [number, number] => [r.t, r.b]);
        const bi = b.rects.filter((r) => Math.abs(r.r - b.b.r) <= seamTol).map((r): [number, number] => [r.t, r.b]);
        const segments = intersectIntervals(ai, bi);
        if (segments.length > 0) {
          seams.push({
            aId: a.node.id,
            bId: b.node.id,
            vertical: true,
            line: (b.b.r + a.b.l) / 2,
            segments,
            live,
            ...(paused ? { paused: true } : {}),
          });
          continue;
        }
      }

      // A 在上、B 在下
      if (Math.abs(a.b.b - b.b.t) <= seamTol) {
        const ai = a.rects.filter((r) => Math.abs(r.b - a.b.b) <= seamTol).map((r): [number, number] => [r.l, r.r]);
        const bi = b.rects.filter((r) => Math.abs(r.t - b.b.t) <= seamTol).map((r): [number, number] => [r.l, r.r]);
        const segments = intersectIntervals(ai, bi);
        if (segments.length > 0) {
          seams.push({
            aId: a.node.id,
            bId: b.node.id,
            vertical: false,
            line: (a.b.b + b.b.t) / 2,
            segments,
            live,
            ...(paused ? { paused: true } : {}),
          });
          continue;
        }
      }

      // B 在上、A 在下
      if (Math.abs(b.b.b - a.b.t) <= seamTol) {
        const ai = a.rects.filter((r) => Math.abs(r.t - a.b.t) <= seamTol).map((r): [number, number] => [r.l, r.r]);
        const bi = b.rects.filter((r) => Math.abs(r.b - b.b.b) <= seamTol).map((r): [number, number] => [r.l, r.r]);
        const segments = intersectIntervals(ai, bi);
        if (segments.length > 0) {
          seams.push({
            aId: a.node.id,
            bId: b.node.id,
            vertical: false,
            line: (b.b.b + a.b.t) / 2,
            segments,
            live,
            ...(paused ? { paused: true } : {}),
          });
        }
      }
    }
  }

  return seams;
}

/** 判断节点 A 相对于相邻节点 B 位于哪一侧及偏移量。 */
export function relativeSide(
  node: Pick<CanvasNode, "x" | "y" | "scale" | "monitors">,
  ref: Pick<CanvasNode, "x" | "y" | "scale" | "monitors">,
  seamTol = SEAM_TOL
): { side: Side; offset: number } | null {
  const nb = nodeBounds(node);
  const rb = nodeBounds(ref);
  if (Math.abs(nb.r - rb.l) <= seamTol) return { side: "left", offset: Math.round(nb.t - rb.t) };
  if (Math.abs(nb.l - rb.r) <= seamTol) return { side: "right", offset: Math.round(nb.t - rb.t) };
  if (Math.abs(nb.b - rb.t) <= seamTol) return { side: "top", offset: Math.round(nb.l - rb.l) };
  if (Math.abs(nb.t - rb.b) <= seamTol) return { side: "bottom", offset: Math.round(nb.l - rb.l) };
  return null;
}

/**
 * 调整单个节点的缩放比例时保持上游贴合边不动，并沿邻接图顺序重排下游邻居，
 * 确保任意 3+ 节点链式或网格拓扑缩放后都不重叠、不跳边、不断链。
 */
export function rescaleCanvasNode(
  nodes: CanvasNode[],
  targetId: string,
  newScale: number,
  localId: string
): Record<string, NodePos> {
  const sc = sanitizeScale(newScale);
  const target = nodes.find((n) => n.id === targetId);
  const map: Record<string, NodePos> = {};
  for (const n of nodes) {
    map[n.id] = { x: Math.round(n.x), y: Math.round(n.y), scale: sanitizeScale(n.scale) };
  }
  if (!target) return map;

  const oldBoundsMap = new Map<string, Bounds>();
  for (const n of nodes) oldBoundsMap.set(n.id, nodeBounds(n));

  // 用缩放前的邻接关系计算每个节点到锚点（localId）的 BFS 深度
  const seamsBefore = allContactSeams(nodes);
  const adj = new Map<string, Set<string>>();
  for (const n of nodes) adj.set(n.id, new Set());
  for (const s of seamsBefore) {
    adj.get(s.aId)?.add(s.bId);
    adj.get(s.bId)?.add(s.aId);
  }

  const rootId = nodes.some((n) => n.id === localId) ? localId : targetId;
  const depth = new Map<string, number>();
  const bfsQueue: string[] = [rootId];
  depth.set(rootId, 0);
  while (bfsQueue.length > 0) {
    const cur = bfsQueue.shift()!;
    const d = depth.get(cur)!;
    for (const nb of adj.get(cur) ?? []) {
      if (!depth.has(nb)) {
        depth.set(nb, d + 1);
        bfsQueue.push(nb);
      }
    }
  }
  const depthOf = (id: string) => depth.get(id) ?? Number.POSITIVE_INFINITY;

  // 在不经过 targetId 的前提下，能连通到 rootId 的节点属于上游/其他分支
  const reachableWithoutTarget = new Set<string>();
  if (targetId !== rootId) {
    const q: string[] = [rootId];
    reachableWithoutTarget.add(rootId);
    while (q.length > 0) {
      const cur = q.shift()!;
      for (const nb of adj.get(cur) ?? []) {
        if (nb !== targetId && !reachableWithoutTarget.has(nb)) {
          reachableWithoutTarget.add(nb);
          q.push(nb);
        }
      }
    }
  }

  const targetDepth = depthOf(targetId);
  const fixedNodes: CanvasNode[] = [];
  const reflowNodes: CanvasNode[] = [];
  for (const n of nodes) {
    if (n.id === targetId) continue;
    const nd = depthOf(n.id);
    if (targetId !== rootId && reachableWithoutTarget.has(n.id) && nd <= targetDepth) {
      fixedNodes.push(n);
    } else if (nd === Number.POSITIVE_INFINITY) {
      // 原本完全游离的节点先不动，若新尺寸碰到了它再重排
      fixedNodes.push(n);
    } else {
      reflowNodes.push(n);
    }
  }

  const oldTargetB = oldBoundsMap.get(targetId)!;
  const newDesk = deskBounds(target.monitors);
  const newW = newDesk.w * sc;
  const newH = newDesk.h * sc;

  const placed: CanvasNode[] = [...fixedNodes];

  // 1. 放置被缩放的目标节点：优先保持与上游固定节点的原有贴合边
  if (targetId === rootId || fixedNodes.length === 0) {
    map[targetId] = { x: Math.round(target.x), y: Math.round(target.y), scale: sc };
  } else {
    let wantX = target.x;
    let wantY = target.y;
    for (const u of fixedNodes) {
      const uB = oldBoundsMap.get(u.id)!;
      if (Math.abs(oldTargetB.r - uB.l) <= SEAM_TOL) wantX = uB.l - newW;
      else if (Math.abs(oldTargetB.l - uB.r) <= SEAM_TOL) wantX = uB.r;
      if (Math.abs(oldTargetB.b - uB.t) <= SEAM_TOL) wantY = uB.t - newH;
      else if (Math.abs(oldTargetB.t - uB.b) <= SEAM_TOL) wantY = uB.b;
    }
    const snapped = snapNodeToNeighbors({ monitors: target.monitors, scale: sc }, fixedNodes, wantX, wantY, {
      alignTol: 0,
    });
    map[targetId] = { x: snapped.x, y: snapped.y, scale: sc };
  }

  const placedTarget: CanvasNode = {
    ...target,
    x: map[targetId].x,
    y: map[targetId].y,
    scale: sc,
  };
  placed.push(placedTarget);

  // 2. 按 BFS 深度由近到远重排下游节点，沿原贴合方向平移并防重叠
  reflowNodes.sort((a, b) => {
    const dd = depthOf(a.id) - depthOf(b.id);
    if (dd !== 0) return dd;
    const da = Math.hypot(a.x - target.x, a.y - target.y);
    const db = Math.hypot(b.x - target.x, b.y - target.y);
    return da - db;
  });

  for (const cur of reflowNodes) {
    const oldCurB = oldBoundsMap.get(cur.id)!;
    let wantX = cur.x;
    let wantY = cur.y;

    // 找一个已放置的原相邻父节点，沿原贴合边同步平移
    const parentNeighbors = placed
      .filter((p) => adj.get(cur.id)?.has(p.id))
      .sort((a, b) => depthOf(a.id) - depthOf(b.id));

    if (parentNeighbors.length > 0) {
      const parent = parentNeighbors[0];
      const oldParentB = oldBoundsMap.get(parent.id)!;
      const newParentB = nodeBounds(parent);
      if (Math.abs(oldCurB.l - oldParentB.r) <= SEAM_TOL) {
        wantX = newParentB.r;
        wantY = oldCurB.t + (newParentB.t - oldParentB.t);
      } else if (Math.abs(oldCurB.r - oldParentB.l) <= SEAM_TOL) {
        wantX = newParentB.l - oldCurB.w;
        wantY = oldCurB.t + (newParentB.t - oldParentB.t);
      } else if (Math.abs(oldCurB.t - oldParentB.b) <= SEAM_TOL) {
        wantY = newParentB.b;
        wantX = oldCurB.l + (newParentB.l - oldParentB.l);
      } else if (Math.abs(oldCurB.b - oldParentB.t) <= SEAM_TOL) {
        wantY = newParentB.t - oldCurB.h;
        wantX = oldCurB.l + (newParentB.l - oldParentB.l);
      }
    }

    const snapped = snapNodeToNeighbors(cur, placed, wantX, wantY, { alignTol: 0 });
    map[cur.id] = { x: snapped.x, y: snapped.y, scale: sanitizeScale(cur.scale) };
    placed.push({ ...cur, x: snapped.x, y: snapped.y });
  }

  return map;
}

/**
 * 某个节点的活跃显示器集合发生变化（屏蔽或恢复单屏）时，保持上游贴合边不动并沿邻接图顺序重排下游邻居，
 * 避免屏蔽后产生空隙断链，或恢复后与邻居重叠。
 */
export function reflowCanvasForMonitorChange(
  nodes: CanvasNode[],
  targetId: string,
  nextMonitors: MonitorInfo[],
  localId: string
): Record<string, NodePos> {
  if (nextMonitors.length === 0) {
    const unchanged: Record<string, NodePos> = {};
    for (const n of nodes) {
      unchanged[n.id] = { x: Math.round(n.x), y: Math.round(n.y), scale: sanitizeScale(n.scale) };
    }
    return unchanged;
  }
  const target = nodes.find((n) => n.id === targetId);
  if (!target) {
    return rescaleCanvasNode(nodes, targetId, 1.0, localId);
  }
  const oldBoundsMap = new Map<string, Bounds>();
  for (const n of nodes) oldBoundsMap.set(n.id, nodeBounds(n));

  const seamsBefore = allContactSeams(nodes);
  const adj = new Map<string, Set<string>>();
  for (const n of nodes) adj.set(n.id, new Set());
  for (const s of seamsBefore) {
    adj.get(s.aId)?.add(s.bId);
    adj.get(s.bId)?.add(s.aId);
  }

  const rootId = nodes.some((n) => n.id === localId) ? localId : targetId;
  const depth = new Map<string, number>();
  const bfsQueue: string[] = [rootId];
  depth.set(rootId, 0);
  while (bfsQueue.length > 0) {
    const cur = bfsQueue.shift()!;
    const d = depth.get(cur)!;
    for (const nb of adj.get(cur) ?? []) {
      if (!depth.has(nb)) {
        depth.set(nb, d + 1);
        bfsQueue.push(nb);
      }
    }
  }
  const depthOf = (id: string) => depth.get(id) ?? Number.POSITIVE_INFINITY;

  const reachableWithoutTarget = new Set<string>();
  if (targetId !== rootId) {
    const q: string[] = [rootId];
    reachableWithoutTarget.add(rootId);
    while (q.length > 0) {
      const cur = q.shift()!;
      for (const nb of adj.get(cur) ?? []) {
        if (nb !== targetId && !reachableWithoutTarget.has(nb)) {
          reachableWithoutTarget.add(nb);
          q.push(nb);
        }
      }
    }
  }

  const targetDepth = depthOf(targetId);
  const fixedNodes: CanvasNode[] = [];
  const reflowNodes: CanvasNode[] = [];
  for (const n of nodes) {
    if (n.id === targetId) continue;
    const nd = depthOf(n.id);
    if (targetId !== rootId && reachableWithoutTarget.has(n.id) && nd <= targetDepth) {
      fixedNodes.push(n);
    } else if (nd === Number.POSITIVE_INFINITY) {
      fixedNodes.push(n);
    } else {
      reflowNodes.push(n);
    }
  }

  const sc = sanitizeScale(target.scale);
  const map: Record<string, NodePos> = {};
  for (const n of nodes) {
    map[n.id] = { x: Math.round(n.x), y: Math.round(n.y), scale: sanitizeScale(n.scale) };
  }

  const oldTargetB = oldBoundsMap.get(targetId)!;
  const newDesk = deskBounds(nextMonitors);
  const newW = newDesk.w * sc;
  const newH = newDesk.h * sc;
  const placed: CanvasNode[] = [...fixedNodes];

  if (targetId === rootId || fixedNodes.length === 0) {
    map[targetId] = { x: Math.round(target.x), y: Math.round(target.y), scale: sc };
  } else {
    let wantX = target.x;
    let wantY = target.y;
    for (const u of fixedNodes) {
      const uB = oldBoundsMap.get(u.id)!;
      if (Math.abs(oldTargetB.r - uB.l) <= SEAM_TOL) wantX = uB.l - newW;
      else if (Math.abs(oldTargetB.l - uB.r) <= SEAM_TOL) wantX = uB.r;
      if (Math.abs(oldTargetB.b - uB.t) <= SEAM_TOL) wantY = uB.t - newH;
      else if (Math.abs(oldTargetB.t - uB.b) <= SEAM_TOL) wantY = uB.b;
    }
    const snapped = snapNodeToNeighbors({ monitors: nextMonitors, scale: sc }, fixedNodes, wantX, wantY, {
      alignTol: 0,
    });
    map[targetId] = { x: snapped.x, y: snapped.y, scale: sc };
  }

  const placedTarget: CanvasNode = {
    ...target,
    monitors: nextMonitors,
    x: map[targetId].x,
    y: map[targetId].y,
    scale: sc,
  };
  placed.push(placedTarget);

  reflowNodes.sort((a, b) => {
    const dd = depthOf(a.id) - depthOf(b.id);
    if (dd !== 0) return dd;
    const da = Math.hypot(a.x - target.x, a.y - target.y);
    const db = Math.hypot(b.x - target.x, b.y - target.y);
    return da - db;
  });

  for (const cur of reflowNodes) {
    const oldCurB = oldBoundsMap.get(cur.id)!;
    let wantX = cur.x;
    let wantY = cur.y;
    const parentNeighbors = placed
      .filter((p) => adj.get(cur.id)?.has(p.id))
      .sort((a, b) => depthOf(a.id) - depthOf(b.id));
    if (parentNeighbors.length > 0) {
      const parent = parentNeighbors[0];
      const oldParentB = oldBoundsMap.get(parent.id)!;
      const newParentB = nodeBounds(parent);
      if (Math.abs(oldCurB.l - oldParentB.r) <= SEAM_TOL) {
        wantX = newParentB.r;
        wantY = oldCurB.t + (newParentB.t - oldParentB.t);
      } else if (Math.abs(oldCurB.r - oldParentB.l) <= SEAM_TOL) {
        wantX = newParentB.l - oldCurB.w;
        wantY = oldCurB.t + (newParentB.t - oldParentB.t);
      } else if (Math.abs(oldCurB.t - oldParentB.b) <= SEAM_TOL) {
        wantY = newParentB.b;
        wantX = oldCurB.l + (newParentB.l - oldParentB.l);
      } else if (Math.abs(oldCurB.b - oldParentB.t) <= SEAM_TOL) {
        wantY = newParentB.t - oldCurB.h;
        wantX = oldCurB.l + (newParentB.l - oldParentB.l);
      }
    }
    const snapped = snapNodeToNeighbors(cur, placed, wantX, wantY, { alignTol: 0 });
    map[cur.id] = { x: snapped.x, y: snapped.y, scale: sanitizeScale(cur.scale) };
    placed.push({ ...cur, x: snapped.x, y: snapped.y });
  }

  return map;
}

/** 供舞台底栏显示的简洁邻接状态文案（<= 12 字核心信息）。 */
export function describeNodeAdjacency(
  selectedId: string,
  nodes: CanvasNode[],
  localId: string,
  seams: PairSeam[]
): string {
  const sel = nodes.find((n) => n.id === selectedId);
  if (!sel) return "";
  if (nodes.length <= 1) return "本机 · 等待其他电脑加入";

  const neighborIds = new Set<string>();
  for (const s of seams) {
    if (s.aId === selectedId) neighborIds.add(s.bId);
    else if (s.bId === selectedId) neighborIds.add(s.aId);
  }
  const neighbors = nodes.filter((n) => neighborIds.has(n.id));
  if (neighbors.length === 0) return "未贴合 · 拖动靠近屏幕";

  if (neighbors.length === 1) {
    const nb = neighbors[0];
    const rel = relativeSide(sel, nb);
    if (rel) {
      if (nb.id === localId) {
        return statusText(rel.side, rel.offset);
      }
      if (sel.id === localId) {
        const opp = relativeSide(nb, sel);
        const sideZh = opp ? sideLabelZh(opp.side) : "";
        const label = nb.name || padNodeNum(nb.num ?? 2);
        return `本机 · ${sideZh}接 ${label}`;
      }
      const numTag = padNodeNum(nb.num ?? 0);
      const o = Math.round(rel.offset);
      if (o === 0) return `在 ${numTag} ${sideLabelZh(rel.side)} · 对齐`;
      const dir = isHorizontal(rel.side) ? (o > 0 ? "下移" : "上移") : o > 0 ? "右移" : "左移";
      return `在 ${numTag} ${sideLabelZh(rel.side)} · ${dir} ${Math.abs(o)} px`;
    }
  }

  const tags = neighbors
    .slice()
    .sort((a, b) => (a.num ?? 0) - (b.num ?? 0))
    .map((n) => padNodeNum(n.num ?? 0))
    .join("、");
  return sel.id === localId ? `本机 · 邻接 ${tags}` : `邻接 ${tags}`;
}

// ═════════ AppSnapshot 多机兼容归一化辅助 ═════════

export function getLocalId(snap: AppSnapshot): string {
  return snap.local_id && snap.local_id.length > 0 ? snap.local_id : "local";
}

export function getLocalPos(snap: AppSnapshot): NodePos {
  if (snap.canvas?.local_pos && (snap.supports_multi || snap.canvas.rev > 0)) {
    return {
      x: Math.round(snap.canvas.local_pos.x),
      y: Math.round(snap.canvas.local_pos.y),
      scale: sanitizeScale(snap.canvas.local_pos.scale),
    };
  }
  const me = deskBounds(snap.local_monitors);
  return { x: me.l, y: me.t, scale: 1.0 };
}

/**
 * 返回统一的对等方列表：
 * - 新版多机后端直接返回 `snap.peers`（支持 0..8 台）；
 * - 旧版 2-PC 后端省略 `snap.peers` 或经 Tauri 默认填充空数组且 `supports_multi=false` 时，从传统字段自动构造 1 台兼容对等方。
 */
export function normalizePeers(snap: AppSnapshot): PeerSnapshot[] {
  if (Array.isArray(snap.peers)) {
    if (snap.peers.length > 0 || snap.supports_multi) {
      return snap.peers;
    }
  }
  const me = deskBounds(snap.local_monitors);
  const pb = deskBounds(snap.peer_monitors);
  const pos = peerPosFromLayout(me, pb, snap.layout);
  return [
    {
      id: "legacy:peer",
      num: snap.peer_num,
      name: snap.peer_name,
      config_addr: snap.peer_config,
      addr: snap.peer_addr,
      connected: snap.connected,
      via_usb: snap.via_usb,
      source: snap.peer_config.trim() ? "configured" : "inbound",
      app_version: snap.peer_app,
      caps: 0,
      supports_multi: false,
      supports_upd: snap.peer_upd,
      monitors: snap.peer_monitors,
      monitors_known: snap.peer_known,
      pos: { x: Math.round(pos.l), y: Math.round(pos.t), scale: sanitizeScale(snap.layout.scale) },
      driving: false,
      driven_by: false,
      kbd_out: snap.kbd_out,
      last_error: snap.last_error,
    },
  ];
}

export function getConnectedCount(snap: AppSnapshot): number {
  if (snap.supports_multi) {
    if (typeof snap.connected_count === "number") return snap.connected_count;
    if (Array.isArray(snap.peers)) return snap.peers.filter((p) => p.connected).length;
  }
  if (Array.isArray(snap.peers) && snap.peers.length > 0) {
    return snap.peers.filter((p) => p.connected).length;
  }
  return snap.connected ? 1 : 0;
}

export interface PauseSummary {
  peers: PeerSnapshot[];
  connPeers: PeerSnapshot[];
  connCount: number;
  anyConnected: boolean;
  isMulti: boolean;
  pausedConnCount: number;
  activeConnCount: number;
  allConnPeersPaused: boolean;
  effectivePaused: boolean;
  partialPaused: boolean;
}

/** 统一计算全局暂停与单设备指定暂停的汇总态，供顶栏 / 侧栏 / 托盘 / 连接页 / 空间页共享。 */
export function getPauseSummary(snap: AppSnapshot): PauseSummary {
  const peers = normalizePeers(snap);
  const connPeers = peers.filter((p) => p.connected);
  const connCount = getConnectedCount(snap);
  const anyConnected = connCount > 0 || snap.connected;
  const isMulti = peers.length >= 2;
  const pausedConnCount = connPeers.filter((p) => Boolean(p.paused)).length;
  const activeConnCount = Math.max(0, connCount - pausedConnCount);
  const allConnPeersPaused = connPeers.length > 0 && pausedConnCount === connPeers.length;
  const effectivePaused = snap.paused || allConnPeersPaused;
  const partialPaused = !snap.paused && pausedConnCount > 0 && pausedConnCount < connPeers.length;
  return {
    peers,
    connPeers,
    connCount,
    anyConnected,
    isMulti,
    pausedConnCount,
    activeConnCount,
    allConnPeersPaused,
    effectivePaused,
    partialPaused,
  };
}

export interface AudioTargetOption {
  value: string;
  label: string;
  title?: string;
}

export interface AudioTargetInfo {
  useTargetCmd: boolean;
  usePills: boolean;
  shareOptions: AudioTargetOption[];
  trayOptions: AudioTargetOption[];
  selectedValue: string;
  rowHint: string;
  tileSub: string;
}

function usesAudioTargetCmd(snap: AppSnapshot): boolean {
  return Boolean(snap.supports_multi || (snap.audio_target && snap.audio_target.length > 0));
}

/** 生成共享页 / 托盘 / 快捷栏统一使用的音频播放目标选项与提示文案。 */
export function buildAudioTargetInfo(snap: AppSnapshot): AudioTargetInfo {
  const localId = getLocalId(snap);
  const peers = normalizePeers(snap);
  const useTargetCmd = usesAudioTargetCmd(snap);
  const connCount = getConnectedCount(snap);
  const anyConnected = connCount > 0 || snap.connected;

  const participants = [
    { id: localId, num: snap.local_num, name: snap.local_name },
    ...peers.map((p) => ({ id: p.id, num: p.num, name: p.name })),
  ].sort((a, b) => a.num - b.num || a.id.localeCompare(b.id));

  const isTwoPc = participants.length === 2;

  const shareOptions: AudioTargetOption[] = participants.map((p) => ({
    value: useTargetCmd ? p.id : String(p.num),
    label: isTwoPc ? `${p.num} 号` : padNodeNum(p.num),
    title: p.name,
  }));
  shareOptions.push({
    value: useTargetCmd ? "all" : "3",
    label: isTwoPc ? "两台" : "全部",
    title: isTwoPc ? "两台都放" : "所有电脑播放",
  });

  const trayOptions: AudioTargetOption[] = participants.map((p) => ({
    value: useTargetCmd ? p.id : String(p.num),
    label: isTwoPc ? String(p.num) : padNodeNum(p.num),
    title: p.name,
  }));
  trayOptions.push({
    value: useTargetCmd ? "all" : "3",
    label: isTwoPc ? "两台" : "全部",
    title: isTwoPc ? "两台都放" : "所有电脑播放",
  });

  let selectedValue: string;
  if (useTargetCmd) {
    const raw = snap.audio_enabled
      ? snap.audio_target && snap.audio_target !== "off"
        ? snap.audio_target
        : snap.audio_last_target || localId
      : snap.audio_last_target || localId;
    selectedValue = shareOptions.some((o) => o.value === raw) ? raw : shareOptions[0].value;
  } else {
    const slot = snap.audio_enabled ? Math.max(1, snap.audio_slot) : Math.max(1, snap.audio_last_slot);
    selectedValue = String(slot);
  }

  const allVal = useTargetCmd ? "all" : "3";
  let rowHint: string;
  let tileSub: string;
  if (selectedValue === allVal) {
    rowHint = isTwoPc ? "两台都放" : "全部播放";
    tileSub = !snap.audio_enabled ? "已关闭" : !anyConnected ? "待连接" : isTwoPc ? "两台放" : "全部放";
  } else {
    const match = participants.find((p) => (useTargetCmd ? p.id === selectedValue : String(p.num) === selectedValue));
    const numStr = match ? (isTwoPc ? `${match.num}` : padNodeNum(match.num)) : "1";
    rowHint = `全在 ${numStr} 号放`;
    tileSub = !snap.audio_enabled ? "已关闭" : !anyConnected ? "待连接" : `${numStr} 号放`;
  }

  return {
    useTargetCmd,
    usePills: shareOptions.length >= 5,
    shareOptions,
    trayOptions,
    selectedValue,
    rowHint,
    tileSub,
  };
}

export function makeAudioSelectCmd(snap: AppSnapshot, value: string): UiCmd {
  if (usesAudioTargetCmd(snap)) {
    return { cmd: "set_audio_target", target: value };
  }
  return { cmd: "set_audio_slot", slot: Number(value) };
}
