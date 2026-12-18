import React, { useEffect, useLayoutEffect, useRef, useState } from "react";
import type { AppSnapshot, MonitorInfo, NodePos, UiCmd } from "../types/kmlink";
import {
  SCALE_MAX,
  SCALE_MIN,
  allContactSeams,
  buildAudioTargetInfo,
  clampOffset,
  cleanName,
  describeNodeAdjacency,
  deskBounds,
  fitCanvasView,
  formatScale,
  getLocalId,
  getLocalPos,
  getPauseSummary,
  monitorKey,
  nodeBounds,
  padNodeNum,
  reflowCanvasForMonitorChange,
  resText,
  rescaleCanvasNode,
  sanitizeScale,
  snapNodeToNeighbors,
  snapPeer,
  stepScale,
  type CanvasNode,
  type StageView,
} from "../lib/geom";
import {
  AudioIcon,
  CalibrateIcon,
  CheckIcon,
  ChevronDownIcon,
  ClipIcon,
  CrossArrowsIcon,
  EyeOffIcon,
  KbdIcon,
  LockIcon,
  MinusIcon,
  MouseIcon,
  OrientRectIcon,
  PauseIcon,
  PencilIcon,
  PlusIcon,
  RefreshIcon,
  RotateIcon,
  UndoIcon,
  UsbIcon,
} from "../lib/icons";

interface SpacePageProps {
  snap: AppSnapshot;
  resetSeq?: number;
  onCmd: (cmd: UiCmd) => Promise<{ ok: boolean; error?: string }>;
}

interface SpaceNode {
  id: string;
  isLocal: boolean;
  num: number;
  name: string;
  monitors: MonitorInfo[];
  hiddenMonitors: MonitorInfo[];
  canShieldMonitors: boolean;
  canRotateMonitors: boolean;
  canCalibrate: boolean;
  monitorsKnown: boolean;
  connected: boolean;
  paused: boolean;
  viaUsb: boolean;
  driving: boolean;
  drivenBy: boolean;
  pos: NodePos;
}

interface RotMenuState {
  nodeId: string;
  nodeNum: number;
  monKey: string;
  canRotate: boolean;
  orientation: number;
  left: number;
  top: number;
}

const ORIENT_OPTIONS: Array<{ deg: number; label: string }> = [
  { deg: 0, label: "横向" },
  { deg: 90, label: "纵向" },
  { deg: 180, label: "横向翻转" },
  { deg: 270, label: "纵向翻转" },
];

function cleanOrient(deg?: number): number {
  return deg === 90 || deg === 180 || deg === 270 ? deg : 0;
}

interface HiddenMonitorEntry {
  node: SpaceNode;
  mon: MonitorInfo;
  key: string;
  roleLabel: string;
}

interface DragState {
  nodeId: string;
  pointerId: number;
  startX: number;
  startY: number;
  p0X: number;
  p0Y: number;
  curX: number;
  curY: number;
  scale: number;
  w: number;
  h: number;
  view: StageView;
  active: boolean;
}

const NODE_INSET = 3;

export const SpacePage: React.FC<SpacePageProps> = ({ snap, resetSeq = 0, onCmd }) => {
  const stageBoxRef = useRef<HTMLElement>(null);
  const arenaRef = useRef<HTMLDivElement>(null);
  const [arenaSize, setArenaSize] = useState({ w: 564, h: 226 });
  const [drag, setDrag] = useState<DragState | null>(null);
  const dragRef = useRef<DragState | null>(null);
  const [selectedId, setSelectedId] = useState<string | null>(null);
  const [optimisticNodes, setOptimisticNodes] = useState<Record<string, NodePos> | null>(null);
  const layoutCmdSeq = useRef(0);

  const [editTargetId, setEditTargetId] = useState<string | null>(null);
  const [editText, setEditText] = useState("");
  const [editErr, setEditErr] = useState(false);
  const editDoneRef = useRef(false);
  const inputRef = useRef<HTMLInputElement>(null);

  // 对方改名后需等对方写盘并回发 Hello，短暂乐观显示新名字避免闪烁回旧名
  const [pendingNames, setPendingNames] = useState<Record<string, { name: string; prev: string }>>({});
  const [hoverHideKey, setHoverHideKey] = useState<string | null>(null);
  const [hiddenExpanded, setHiddenExpanded] = useState(false);
  const hiddenWrapRef = useRef<HTMLDivElement>(null);

  // 屏幕朝向旋转弹出菜单 & 15s 安全倒计时
  const [rotMenu, setRotMenu] = useState<RotMenuState | null>(null);
  const rotMenuRef = useRef<HTMLDivElement>(null);
  const [rotNowMs, setRotNowMs] = useState(() => Date.now());

  // 位置校准多机目标选择弹窗
  const [calibPickerOpen, setCalibPickerOpen] = useState(false);
  const calibWrapRef = useRef<HTMLDivElement>(null);
  const [actionErr, setActionErr] = useState<string | null>(null);

  const localId = getLocalId(snap);
  const rawLocalPos = getLocalPos(snap);
  const pauseSummary = getPauseSummary(snap);
  const rawPeers = pauseSummary.peers;
  const supportsMulti = Boolean(snap.supports_multi);
  const anyConnected = pauseSummary.anyConnected;
  const anyUsb = rawPeers.length > 0 ? rawPeers.some((p) => p.connected && p.via_usb) : snap.via_usb;

  useEffect(() => {
    setEditTargetId(null);
    setEditErr(false);
    setHoverHideKey(null);
    setHiddenExpanded(false);
    setRotMenu(null);
    setCalibPickerOpen(false);
    setActionErr(null);
    dragRef.current = null;
    setDrag(null);
  }, [resetSeq]);

  useEffect(() => {
    if (!actionErr) return;
    const t = window.setTimeout(() => setActionErr(null), 3200);
    return () => window.clearTimeout(t);
  }, [actionErr]);

  const pendingRot = snap.pending_rotation ?? null;
  useEffect(() => {
    if (!pendingRot) return;
    setRotNowMs(Date.now());
    const id = window.setInterval(() => setRotNowMs(Date.now()), 200);
    return () => window.clearInterval(id);
  }, [pendingRot]);

  useEffect(() => {
    if (!pendingRot) return;
    const onKeyDown = (e: KeyboardEvent) => {
      if (e.key === "Escape") {
        e.preventDefault();
        void onCmd({ cmd: "confirm_monitor_orientation", node_id: pendingRot.node_id, keep: false });
      }
    };
    window.addEventListener("keydown", onKeyDown);
    return () => window.removeEventListener("keydown", onKeyDown);
  }, [pendingRot, onCmd]);

  useEffect(() => {
    if (!rotMenu) return;
    const onPointerDown = (e: PointerEvent) => {
      if (rotMenuRef.current && !rotMenuRef.current.contains(e.target as Node)) {
        setRotMenu(null);
      }
    };
    const onKeyDown = (e: KeyboardEvent) => {
      if (e.key === "Escape") setRotMenu(null);
    };
    window.addEventListener("pointerdown", onPointerDown);
    window.addEventListener("keydown", onKeyDown);
    return () => {
      window.removeEventListener("pointerdown", onPointerDown);
      window.removeEventListener("keydown", onKeyDown);
    };
  }, [rotMenu]);

  useEffect(() => {
    if (!calibPickerOpen) return;
    const onPointerDown = (e: PointerEvent) => {
      if (calibWrapRef.current && !calibWrapRef.current.contains(e.target as Node)) {
        setCalibPickerOpen(false);
      }
    };
    const onKeyDown = (e: KeyboardEvent) => {
      if (e.key === "Escape") setCalibPickerOpen(false);
    };
    window.addEventListener("pointerdown", onPointerDown);
    window.addEventListener("keydown", onKeyDown);
    return () => {
      window.removeEventListener("pointerdown", onPointerDown);
      window.removeEventListener("keydown", onKeyDown);
    };
  }, [calibPickerOpen]);

  // 清理已收到新名字或断开的乐观改名条目
  useEffect(() => {
    setPendingNames((prev) => {
      const keys = Object.keys(prev);
      if (keys.length === 0) return prev;
      let changed = false;
      const next = { ...prev };
      for (const id of keys) {
        const peer = rawPeers.find((p) => p.id === id);
        if (!peer || !peer.connected || peer.name !== prev[id].prev) {
          delete next[id];
          changed = true;
        }
      }
      return changed ? next : prev;
    });
  }, [snap]);

  useEffect(() => {
    if (Object.keys(pendingNames).length === 0) return;
    const t = window.setTimeout(() => setPendingNames({}), 3500);
    return () => window.clearTimeout(t);
  }, [pendingNames]);

  useLayoutEffect(() => {
    const el = arenaRef.current;
    if (!el) return;
    const measure = () => {
      const r = el.getBoundingClientRect();
      if (r.width > 40 && r.height > 40) {
        setArenaSize({ w: r.width, h: r.height });
      }
    };
    measure();
    const ro = new ResizeObserver(measure);
    ro.observe(el);
    return () => ro.disconnect();
  }, []);

  useEffect(() => {
    if (editTargetId && inputRef.current) {
      inputRef.current.focus();
      inputRef.current.select();
    }
  }, [editTargetId]);

  useEffect(() => {
    if (!editTargetId || editTargetId === localId) return;
    const peer = rawPeers.find((p) => p.id === editTargetId);
    if (!peer || !peer.connected) {
      setEditTargetId(null);
      setEditErr(false);
    }
  }, [editTargetId, localId, snap]);

  // 统一构造本机 + 所有对等方的画布节点列表
  const localCanRotate =
    snap.supports_local_rotate !== undefined ? Boolean(snap.supports_local_rotate) : snap.platform !== "macos";
  const nodes: SpaceNode[] = [
    {
      id: localId,
      isLocal: true,
      num: snap.local_num,
      name: snap.local_name,
      monitors: snap.local_monitors,
      hiddenMonitors: snap.local_hidden_monitors ?? [],
      canShieldMonitors: true,
      canRotateMonitors: localCanRotate,
      canCalibrate: false,
      monitorsKnown: true,
      connected: true,
      paused: Boolean(snap.paused),
      viaUsb: false,
      driving: false,
      drivenBy: false,
      pos: optimisticNodes?.[localId] ?? rawLocalPos,
    },
    ...rawPeers.map((p) => ({
      id: p.id,
      isLocal: false,
      num: p.num,
      name: pendingNames[p.id]?.name ?? p.name,
      monitors: p.monitors.length > 0 ? p.monitors : [{ l: 0, t: 0, r: 1920, b: 1080, dpi: null, primary: true }],
      hiddenMonitors: p.hidden_monitors ?? [],
      canShieldMonitors: Boolean(p.connected && p.supports_monitor_shield),
      canRotateMonitors: Boolean(p.connected && p.supports_rotate),
      canCalibrate: Boolean(p.connected && (p.supports_calibrate ?? true)),
      monitorsKnown: p.monitors_known,
      connected: p.connected,
      paused: p.connected && Boolean(snap.paused || p.paused),
      viaUsb: p.via_usb,
      driving: p.driving,
      drivenBy: p.driven_by,
      pos: optimisticNodes?.[p.id] ?? p.pos,
    })),
  ];

  // 汇总本机 + 在线对端的全部已屏蔽显示器（供底沿收纳条展示与一键恢复）
  const hiddenEntries: HiddenMonitorEntry[] = [];
  for (const n of nodes) {
    if (!n.isLocal && !n.connected) continue;
    for (const hm of n.hiddenMonitors) {
      const k = monitorKey(hm);
      hiddenEntries.push({
        node: n,
        mon: hm,
        key: k,
        roleLabel: hm.l === 0 && hm.t === 0 ? "主屏" : "副屏",
      });
    }
  }
  const hiddenUniqueNames = Array.from(new Set(hiddenEntries.map((e) => e.node.name)));

  useEffect(() => {
    if (hiddenEntries.length < 2 && hiddenExpanded) {
      setHiddenExpanded(false);
    }
  }, [hiddenEntries.length, hiddenExpanded]);

  useEffect(() => {
    if (!hiddenExpanded) return;
    const onPointerDown = (e: PointerEvent) => {
      if (hiddenWrapRef.current && !hiddenWrapRef.current.contains(e.target as Node)) {
        setHiddenExpanded(false);
      }
    };
    const onKeyDown = (e: KeyboardEvent) => {
      if (e.key === "Escape") setHiddenExpanded(false);
    };
    window.addEventListener("pointerdown", onPointerDown);
    window.addEventListener("keydown", onKeyDown);
    return () => {
      window.removeEventListener("pointerdown", onPointerDown);
      window.removeEventListener("keydown", onKeyDown);
    };
  }, [hiddenExpanded]);

  const defaultSelectedId = rawPeers.find((p) => p.connected)?.id ?? rawPeers[0]?.id ?? localId;
  const effectiveSelectedId = selectedId && nodes.some((n) => n.id === selectedId) ? selectedId : defaultSelectedId;
  const selectedNode = nodes.find((n) => n.id === effectiveSelectedId) ?? nodes[0];
  const isMultiCanvas = rawPeers.length >= 2;

  const restCanvasNodes: CanvasNode[] = nodes.map((n) => ({
    id: n.id,
    x: n.pos.x,
    y: n.pos.y,
    scale: n.pos.scale,
    monitors: n.monitors,
    connected: n.connected,
    paused: n.paused,
    num: n.num,
    name: n.name,
  }));

  const view = drag ? drag.view : fitCanvasView(restCanvasNodes, arenaSize.w, arenaSize.h, 24, 18);

  const draggedNode = drag ? nodes.find((n) => n.id === drag.nodeId) ?? null : null;
  const dragOthers = draggedNode ? restCanvasNodes.filter((n) => n.id !== draggedNode.id) : [];
  const liveSnap =
    drag && drag.active && draggedNode
      ? snapNodeToNeighbors({ monitors: draggedNode.monitors, scale: drag.scale }, dragOthers, drag.curX, drag.curY)
      : null;

  // 用于渲染接缝与邻接提示的节点快照（拖动时采用磁吸目标位置）
  const seamNodes: CanvasNode[] = restCanvasNodes.map((n) =>
    liveSnap && drag && n.id === drag.nodeId ? { ...n, x: liveSnap.x, y: liveSnap.y, connected: true } : n
  );
  const seams = allContactSeams(seamNodes);

  const toScreenRect = (
    x: number,
    y: number,
    w: number,
    h: number,
    inset: { l: number; t: number; r: number; b: number }
  ) => {
    const rawL = view.ox + x * view.k;
    const rawT = view.oy + y * view.k;
    const rawW = w * view.k;
    const rawH = h * view.k;
    const left = rawL + inset.l;
    const top = rawT + inset.t;
    const width = Math.max(44, rawW - inset.l - inset.r);
    const height = Math.max(36, rawH - inset.t - inset.b);
    return { left, top, width, height };
  };

  const commitNodesUpdate = (nextMap: Record<string, NodePos>, singleId?: string) => {
    const seq = ++layoutCmdSeq.current;
    setOptimisticNodes(nextMap);

    let cmd: UiCmd;
    if (!supportsMulti && rawPeers.length <= 1) {
      const peer = rawPeers[0];
      const peerPos = peer ? nextMap[peer.id] ?? peer.pos : { x: 0, y: 0, scale: snap.layout.scale };
      const localPos = nextMap[localId] ?? rawLocalPos;
      const localNode = nodes[0];
      const meB = deskBounds(localNode.monitors);
      const pbB = deskBounds(peer ? peer.monitors : snap.peer_monitors);
      const sc = sanitizeScale(peerPos.scale);
      const relPeerX = peerPos.x - localPos.x + meB.l;
      const relPeerY = peerPos.y - localPos.y + meB.t;
      const snapped = snapPeer(meB, pbB.w * sc, pbB.h * sc, relPeerX, relPeerY);
      cmd = { cmd: "set_layout", side: snapped.side, offset: snapped.offset, scale: sc };
    } else if (singleId && nextMap[singleId]) {
      const p = nextMap[singleId];
      cmd = { cmd: "set_canvas_node", id: singleId, x: Math.round(p.x), y: Math.round(p.y), scale: sanitizeScale(p.scale) };
    } else {
      cmd = { cmd: "set_canvas", nodes: nextMap };
    }

    void onCmd(cmd).finally(() => {
      if (layoutCmdSeq.current === seq) {
        setOptimisticNodes(null);
      }
    });
  };

  const dragCtxRef = useRef({ nodes, restCanvasNodes, commitNodesUpdate });
  dragCtxRef.current = { nodes, restCanvasNodes, commitNodesUpdate };

  const canDragCanvas = nodes.length >= 2;

  const onNodePointerDown = (node: SpaceNode, e: React.PointerEvent<HTMLDivElement>) => {
    if (e.button !== 0) return;
    if ((e.target as HTMLElement).closest("button, input")) return;
    setSelectedId(node.id);
    if (!canDragCanvas) return;
    try {
      e.currentTarget.setPointerCapture(e.pointerId);
    } catch {
      // 合成事件下依赖 window 监听兜底
    }
    const b = nodeBounds({ x: node.pos.x, y: node.pos.y, scale: node.pos.scale, monitors: node.monitors });
    const nextDrag: DragState = {
      nodeId: node.id,
      pointerId: e.pointerId,
      startX: e.clientX,
      startY: e.clientY,
      p0X: node.pos.x,
      p0Y: node.pos.y,
      curX: node.pos.x,
      curY: node.pos.y,
      scale: sanitizeScale(node.pos.scale),
      w: b.w,
      h: b.h,
      view,
      active: false,
    };
    dragRef.current = nextDrag;
    setDrag(nextDrag);
  };

  const isDraggingActive = Boolean(drag?.active);
  useEffect(() => {
    document.body.classList.toggle("is-grabbing", isDraggingActive);
    return () => {
      document.body.classList.remove("is-grabbing");
    };
  }, [isDraggingActive]);

  const dragPointerId = drag?.pointerId ?? null;
  useEffect(() => {
    if (dragPointerId === null) return;
    const clampAxis = (p: number, len: number, arenaLen: number, o: number, k: number) => {
      const px = o + p * k;
      const w = len * k;
      const lo = -w * 0.4;
      const hi = arenaLen - w * 0.6;
      const nx = lo >= hi ? (arenaLen - w) / 2 : Math.min(hi, Math.max(lo, px));
      return p + (nx - px) / k;
    };

    const onMove = (e: PointerEvent) => {
      const cur = dragRef.current;
      if (!cur || e.pointerId !== cur.pointerId) return;
      const dx = e.clientX - cur.startX;
      const dy = e.clientY - cur.startY;
      if (!cur.active && Math.max(Math.abs(dx), Math.abs(dy)) < 3) return;
      const rawX = cur.p0X + dx / cur.view.k;
      const rawY = cur.p0Y + dy / cur.view.k;
      const curX = clampAxis(rawX, cur.w, arenaSize.w, cur.view.ox, cur.view.k);
      const curY = clampAxis(rawY, cur.h, arenaSize.h, cur.view.oy, cur.view.k);
      const updated: DragState = { ...cur, curX, curY, active: true };
      dragRef.current = updated;
      setDrag(updated);
    };

    const onUp = (e: PointerEvent) => {
      const cur = dragRef.current;
      if (!cur || e.pointerId !== cur.pointerId) return;
      dragRef.current = null;
      setDrag(null);
      if (!cur.active) return;
      const { nodes: latestNodes, restCanvasNodes: latestCanvas, commitNodesUpdate: commit } = dragCtxRef.current;
      const latestDragged = latestNodes.find((n) => n.id === cur.nodeId);
      if (!latestDragged) return;
      const latestOthers = latestCanvas.filter((n) => n.id !== cur.nodeId);
      const target = snapNodeToNeighbors(
        { monitors: latestDragged.monitors, scale: cur.scale },
        latestOthers,
        cur.curX,
        cur.curY
      );
      const nextMap: Record<string, NodePos> = {};
      for (const n of latestNodes) {
        nextMap[n.id] = { x: Math.round(n.pos.x), y: Math.round(n.pos.y), scale: sanitizeScale(n.pos.scale) };
      }
      nextMap[cur.nodeId] = { x: target.x, y: target.y, scale: cur.scale };
      commit(nextMap, cur.nodeId);
    };

    const onCancel = (e: PointerEvent) => {
      const cur = dragRef.current;
      if (!cur || e.pointerId !== cur.pointerId) return;
      dragRef.current = null;
      setDrag(null);
    };

    window.addEventListener("pointermove", onMove);
    window.addEventListener("pointerup", onUp);
    window.addEventListener("pointercancel", onCancel);
    return () => {
      window.removeEventListener("pointermove", onMove);
      window.removeEventListener("pointerup", onUp);
      window.removeEventListener("pointercancel", onCancel);
    };
  }, [dragPointerId, arenaSize.w, arenaSize.h]);

  const canScaleSelected = Boolean(selectedNode && (supportsMulti || !selectedNode.isLocal));
  const selectedScale = sanitizeScale(selectedNode?.pos.scale ?? 1.0);

  const applyScaleForSelected = (nextScale: number) => {
    if (!selectedNode || !canScaleSelected) return;
    if (!supportsMulti && rawPeers.length <= 1) {
      const meB = deskBounds(snap.local_monitors);
      const pbB = deskBounds(snap.peer_monitors);
      const nextOffset = clampOffset(meB, snap.layout.side, pbB.w * nextScale, pbB.h * nextScale, snap.layout.offset);
      const seq = ++layoutCmdSeq.current;
      void onCmd({ cmd: "set_layout", side: snap.layout.side, offset: nextOffset, scale: nextScale }).finally(() => {
        if (layoutCmdSeq.current === seq) setOptimisticNodes(null);
      });
      return;
    }
    const nextMap = rescaleCanvasNode(restCanvasNodes, selectedNode.id, nextScale, localId);
    const changedIds = restCanvasNodes
      .filter((n) => {
        const next = nextMap[n.id];
        return (
          next &&
          (Math.round(next.x) !== Math.round(n.x) ||
            Math.round(next.y) !== Math.round(n.y) ||
            Math.abs(sanitizeScale(next.scale) - sanitizeScale(n.scale)) > 1e-6)
        );
      })
      .map((n) => n.id);
    const singleId = changedIds.length === 1 ? changedIds[0] : undefined;
    commitNodesUpdate(nextMap, singleId);
  };

  const handleScaleStep = (delta: number) => {
    applyScaleForSelected(stepScale(selectedScale, delta));
  };

  const handleScaleReset = () => {
    if (!canScaleSelected || Math.abs(selectedScale - 1.0) < 1e-6) return;
    applyScaleForSelected(1.0);
  };

  const maybeReflowCanvasAfterMonitorChange = (updatedByNodeId: Map<string, MonitorInfo[]>) => {
    if (updatedByNodeId.size === 0 || restCanvasNodes.length <= 1) return;
    let working = restCanvasNodes;
    let latestMap: Record<string, NodePos> | null = null;
    for (const [tid, nextMons] of updatedByNodeId.entries()) {
      if (nextMons.length === 0) continue;
      latestMap = reflowCanvasForMonitorChange(working, tid, nextMons, localId);
      working = working.map((n) => {
        const np = latestMap![n.id];
        const mons = n.id === tid ? nextMons : n.monitors;
        return np ? { ...n, x: np.x, y: np.y, scale: np.scale, monitors: mons } : { ...n, monitors: mons };
      });
    }
    if (!latestMap) return;
    const changedIds = restCanvasNodes
      .filter((n) => {
        const next = latestMap![n.id];
        return next && (Math.round(next.x) !== Math.round(n.x) || Math.round(next.y) !== Math.round(n.y));
      })
      .map((n) => n.id);
    if (changedIds.length > 0) {
      commitNodesUpdate(latestMap, changedIds.length === 1 ? changedIds[0] : undefined);
    }
  };

  const handleToggleMonitorHidden = async (node: SpaceNode, mon: MonitorInfo, hidden: boolean) => {
    if (!node.canShieldMonitors) return;
    const key = monitorKey(mon);
    if (hidden && node.monitors.length <= 1) return;
    const r = await onCmd({ cmd: "set_monitor_hidden", node_id: node.id, key, hidden });
    if (!r.ok) return;
    const nextMons = hidden
      ? node.monitors.filter((m) => monitorKey(m) !== key)
      : [...node.monitors, { ...mon, hidden: false }];
    if (nextMons.length > 0) {
      maybeReflowCanvasAfterMonitorChange(new Map([[node.id, nextMons]]));
    }
  };

  const handleRestoreAllMonitors = async () => {
    if (hiddenEntries.length === 0) return;
    const r = await onCmd({ cmd: "restore_all_monitors" });
    setHiddenExpanded(false);
    if (!r.ok) return;
    const updates = new Map<string, MonitorInfo[]>();
    for (const n of nodes) {
      if ((n.isLocal || n.connected) && n.canShieldMonitors && n.hiddenMonitors.length > 0) {
        updates.set(n.id, [...n.monitors, ...n.hiddenMonitors.map((m) => ({ ...m, hidden: false }))]);
      }
    }
    maybeReflowCanvasAfterMonitorChange(updates);
  };

  const openRotMenu = (
    node: SpaceNode,
    mon: MonitorInfo,
    box: { left: number; top: number; width: number; height: number }
  ) => {
    const monKey = monitorKey(mon);
    const orient = cleanOrient(mon.orientation);
    const menuW = 192;
    const menuH = node.canRotateMonitors ? 176 : 208;
    const stageEl = stageBoxRef.current;
    const arenaEl = arenaRef.current;
    let offX = 16;
    let offY = 38;
    let stageW = arenaSize.w + 32;
    let stageH = arenaSize.h + 90;
    if (stageEl && arenaEl) {
      const sr = stageEl.getBoundingClientRect();
      const ar = arenaEl.getBoundingClientRect();
      offX = ar.left - sr.left;
      offY = ar.top - sr.top;
      stageW = sr.width;
      stageH = sr.height;
    }
    const anchorRight = offX + box.left + box.width;
    const left = Math.min(Math.max(8, anchorRight - menuW), Math.max(8, stageW - menuW - 8));
    const preferTop = offY + box.top + 32;
    const top =
      preferTop + menuH <= stageH - 8
        ? preferTop
        : Math.max(8, Math.min(stageH - menuH - 8, offY + box.top - menuH + 8));
    setRotMenu((cur) =>
      cur && cur.nodeId === node.id && cur.monKey === monKey
        ? null
        : {
            nodeId: node.id,
            nodeNum: node.num,
            monKey,
            canRotate: node.canRotateMonitors,
            orientation: orient,
            left,
            top,
          }
    );
  };

  const handleSelectOrientation = async (deg: number) => {
    if (!rotMenu || !rotMenu.canRotate) return;
    const target = rotMenu;
    setRotMenu(null);
    if (deg === target.orientation) return;
    const r = await onCmd({ cmd: "set_monitor_orientation", node_id: target.nodeId, key: target.monKey, orientation: deg });
    if (!r.ok && r.error) {
      setActionErr(r.error);
    }
  };

  const handleConfirmRotation = async (keep: boolean) => {
    if (!pendingRot) return;
    const r = await onCmd({ cmd: "confirm_monitor_orientation", node_id: pendingRot.node_id, keep });
    if (!r.ok && r.error) {
      setActionErr(r.error);
    }
  };

  const onlinePeers = nodes.filter((n) => !n.isLocal && n.connected);
  const multiMonitorNodes = nodes.filter((n) => (n.isLocal || n.connected) && n.monitors.length >= 2);
  const totalCalibTargets = onlinePeers.length + multiMonitorNodes.length;
  const canStartCalib = totalCalibTargets > 0;

  const launchCalibration = async (peerId: string) => {
    setCalibPickerOpen(false);
    const r = await onCmd({ cmd: "start_calibration", peer_id: peerId });
    if (!r.ok && r.error) {
      setActionErr(r.error);
    }
  };

  const launchLocalCalibration = async (nodeId: string) => {
    setCalibPickerOpen(false);
    const r = await onCmd({ cmd: "start_local_calibration", node_id: nodeId });
    if (!r.ok && r.error) {
      setActionErr(r.error);
    }
  };

  const handleCalibButtonClick = () => {
    if (!canStartCalib) return;
    if (totalCalibTargets === 1) {
      if (onlinePeers.length === 1) {
        void launchCalibration(onlinePeers[0].id);
      } else if (multiMonitorNodes.length === 1) {
        void launchLocalCalibration(multiMonitorNodes[0].id);
      }
      return;
    }
    setCalibPickerOpen((v) => !v);
  };

  const beginEdit = (node: SpaceNode) => {
    if (!node.isLocal && !node.connected) return;
    setSelectedId(node.id);
    editDoneRef.current = false;
    setEditTargetId(node.id);
    setEditText(node.name);
    setEditErr(false);
  };

  const finishEdit = async (commit: boolean) => {
    if (editDoneRef.current) return;
    const id = editTargetId;
    if (!id) return;
    const node = nodes.find((n) => n.id === id);
    if (!commit || !node) {
      editDoneRef.current = true;
      setEditTargetId(null);
      setEditErr(false);
      return;
    }
    const clean = cleanName(editText);
    if (!clean) {
      setEditErr(true);
      return;
    }
    const unchanged = clean === node.name;
    editDoneRef.current = true;
    setEditTargetId(null);
    setEditErr(false);
    if (unchanged) return;

    if (node.isLocal) {
      await onCmd({ cmd: "set_local_name", name: clean });
    } else {
      const rawPeer = rawPeers.find((p) => p.id === id);
      const prevName = rawPeer?.name ?? node.name;
      setPendingNames((prev) => ({ ...prev, [id]: { name: clean, prev: prevName } }));
      const r = supportsMulti
        ? await onCmd({ cmd: "rename_peer_by_id", id, name: clean })
        : await onCmd({ cmd: "rename_peer", name: clean });
      if (!r.ok) {
        setPendingNames((prev) => {
          const next = { ...prev };
          delete next[id];
          return next;
        });
      }
    }
  };

  const audioInfo = buildAudioTargetInfo(snap);

  const quickCells = [
    {
      key: "mouse",
      badgeCls: "sky",
      title: "鼠标",
      sub: !snap.share_mouse ? "已关闭" : !anyConnected ? "待连接" : "跨屏移动",
      on: anyConnected && snap.share_mouse,
      icon: <MouseIcon size={15} />,
      toggle: () => void onCmd({ cmd: "set_share", mouse: !snap.share_mouse }),
    },
    {
      key: "kbd",
      badgeCls: "coral",
      title: "键盘",
      sub: !snap.share_keyboard ? "已关闭" : !anyConnected ? "待连接" : snap.kbd_follow ? "跟随光标" : "跨屏同步",
      on: anyConnected && snap.share_keyboard,
      icon: <KbdIcon size={15} />,
      toggle: () => void onCmd({ cmd: "set_share", keyboard: !snap.share_keyboard }),
    },
    {
      key: "audio",
      badgeCls: "pink",
      title: "声音",
      sub: audioInfo.tileSub,
      on: anyConnected && snap.audio_enabled,
      icon: <AudioIcon size={15} />,
      toggle: () => void onCmd({ cmd: "set_audio_toggle", enabled: !snap.audio_enabled }),
    },
    {
      key: "clip",
      badgeCls: "lavender",
      title: "剪贴板",
      sub: !snap.clip_enabled ? "已关闭" : !anyConnected ? "待连接" : snap.clip_files ? "含文件" : "文字图片",
      on: anyConnected && snap.clip_enabled,
      icon: <ClipIcon size={15} />,
      toggle: () => void onCmd({ cmd: "set_clipboard", enabled: !snap.clip_enabled }),
    },
  ];

  const ghostBox =
    drag && drag.active && liveSnap
      ? toScreenRect(liveSnap.x, liveSnap.y, drag.w, drag.h, {
          l: NODE_INSET,
          t: NODE_INSET,
          r: NODE_INSET,
          b: NODE_INSET,
        })
      : null;

  const footStatusText = describeNodeAdjacency(selectedNode.id, seamNodes, localId, seams);

  // 本机后渲染或按选中/拖拽层级，保证交互和文字清晰
  const renderOrder = [...nodes].sort((a, b) => {
    const z = (n: SpaceNode) => (drag?.active && drag.nodeId === n.id ? 3 : n.id === selectedNode.id ? 2 : n.isLocal ? 1 : 0);
    return z(a) - z(b);
  });

  return (
    <div className="page-body">
      <section className="stage-box" ref={stageBoxRef}>
        <div className="stage-top">
          <span className="stage-top-l">{isMultiCanvas ? "多屏空间排布" : "双屏空间排布"}</span>
          <span className="stage-top-r">
            {actionErr
              ? actionErr
              : editTargetId
                ? "回车保存 · Esc 取消"
                : !anyConnected
                  ? "连接后可跨屏与校准"
                  : isMultiCanvas
                    ? "拖动摆放 · 点击选中"
                    : "拖动摆放 · 点击改名"}
          </span>
        </div>

        <div className="stage-arena" ref={arenaRef}>
          {/* 拖拽磁吸虚框 */}
          {ghostBox && (
            <div
              className="ghost-snap"
              style={{
                left: ghostBox.left,
                top: ghostBox.top,
                width: ghostBox.width,
                height: ghostBox.height,
              }}
            />
          )}

          {/* 所有相邻屏幕对的青柠磁吸接缝 / 暂停虚线缝与居中微标 */}
          {seams.map((seam) =>
            seam.segments.map(([s0, s1], idx) => {
              const dragTouch = Boolean(drag?.active && (seam.aId === drag.nodeId || seam.bId === drag.nodeId));
              const isLive = seam.live || dragTouch;
              const isPausedSeam = isLive && !dragTouch && Boolean(seam.paused);
              const cls = `seam-line ${seam.vertical ? "vert" : "horiz"} ${
                isPausedSeam ? "paused" : isLive ? (dragTouch || isMultiCanvas ? "glow" : "") : "off"
              }`;
              if (seam.vertical) {
                const x = view.ox + seam.line * view.k - (isPausedSeam ? 1 : 1.75);
                const y = view.oy + s0 * view.k + 4;
                const h = Math.max(14, (s1 - s0) * view.k - 8);
                return (
                  <div key={`${seam.aId}-${seam.bId}-v-${idx}`} className={cls} style={{ left: x, top: y, height: h }}>
                    {isLive && h >= 34 && (
                      <span className={`seam-pip ${isPausedSeam ? "pause-pip" : ""}`}>
                        {isPausedSeam ? <PauseIcon size={10} /> : <CrossArrowsIcon size={10} />}
                      </span>
                    )}
                  </div>
                );
              } else {
                const x = view.ox + s0 * view.k + 4;
                const y = view.oy + seam.line * view.k - (isPausedSeam ? 1 : 1.75);
                const w = Math.max(14, (s1 - s0) * view.k - 8);
                return (
                  <div key={`${seam.aId}-${seam.bId}-h-${idx}`} className={cls} style={{ left: x, top: y, width: w }}>
                    {isLive && w >= 34 && (
                      <span className={`seam-pip ${isPausedSeam ? "pause-pip" : ""}`}>
                        {isPausedSeam ? <PauseIcon size={10} /> : <CrossArrowsIcon size={10} />}
                      </span>
                    )}
                  </div>
                );
              }
            })
          )}

          {/* 渲染所有 N 台电脑（本机 + 所有对等方） */}
          {renderOrder.map((node) => {
            const isDraggingThis = Boolean(drag && drag.active && drag.nodeId === node.id);
            const activeX = isDraggingThis && drag ? drag.curX : node.pos.x;
            const activeY = isDraggingThis && drag ? drag.curY : node.pos.y;
            const sc = sanitizeScale(node.pos.scale);
            const nb = deskBounds(node.monitors);
            const primaryIdx = Math.max(
              0,
              node.monitors.findIndex((m) => m.primary)
            );
            const numStr = padNodeNum(node.num);
            const isSelected = node.id === selectedNode.id && (isMultiCanvas || selectedId === node.id);
            const canEdit = node.isLocal || node.connected;
            const showShieldBtn = node.canShieldMonitors && node.monitors.length >= 2;
            let subOrder = 1;

            return node.monitors.map((mon, idx) => {
              const worldL = activeX + (mon.l - nb.l) * sc;
              const worldT = activeY + (mon.t - nb.t) * sc;
              const worldW = (mon.r - mon.l) * sc;
              const worldH = (mon.b - mon.t) * sc;
              const inset = {
                l: mon.l === nb.l ? NODE_INSET : 0.5,
                t: mon.t === nb.t ? NODE_INSET : 0.5,
                r: mon.r === nb.r ? NODE_INSET : 0.5,
                b: mon.b === nb.b ? NODE_INSET : 0.5,
              };
              const box = toScreenRect(worldL, worldT, worldW, worldH, inset);
              const showMeta = idx === primaryIdx;
              const subOrdinal = showMeta ? 1 : ++subOrder;
              const subLabel = node.monitors.length === 2 ? "副屏" : `屏${subOrdinal}`;
              const monKey = monitorKey(mon);
              const monHoverId = `${node.id}:${monKey}`;
              const isHidePreview = hoverHideKey === monHoverId;
              const compact = box.width < 126 || box.height < 70;
              const micro = box.width < 88 || box.height < 52;
              const orient = cleanOrient(mon.orientation);
              const showRotBtn =
                !micro && (node.canRotateMonitors || (orient !== 0 && (node.isLocal || node.connected)));
              const isRotOpen = Boolean(rotMenu && rotMenu.nodeId === node.id && rotMenu.monKey === monKey);
              const rotBtnCls = [
                "mon-rot-btn",
                !node.canRotateMonitors ? "readonly" : "",
                orient === 90 || orient === 270 ? "angled-sky" : orient === 180 ? "angled-coral" : "",
                orient === 0 && node.canRotateMonitors ? "icon-only" : "",
                isRotOpen ? "open" : "",
              ]
                .filter(Boolean)
                .join(" ");
              const rotLabel =
                orient === 0
                  ? ""
                  : !node.canRotateMonitors && !compact && (orient === 90 || orient === 270)
                    ? `${orient}° 竖屏`
                    : `${orient}°`;

              const cls = [
                "mon",
                node.isLocal ? "local" : "peer",
                canDragCanvas ? "draggable" : "",
                orient !== 0 ? `orient-${orient}` : "",
                isSelected ? "selected" : "",
                !node.isLocal && node.paused && !isDraggingThis
                  ? "paused"
                  : !node.isLocal && node.viaUsb
                    ? "usb"
                    : "",
                !node.isLocal && !node.connected ? "offline" : "",
                isDraggingThis ? "dragging" : "",
                node.driving ? "driving" : "",
                node.drivenBy ? "driven" : "",
                isHidePreview ? "hide-preview" : "",
                compact ? "compact" : "",
                micro ? "micro" : "",
              ]
                .filter(Boolean)
                .join(" ");

              return (
                <div
                  key={`${node.id}-${monKey}`}
                  className={cls}
                  style={{ left: box.left, top: box.top, width: box.width, height: box.height }}
                  onPointerDown={(e) => onNodePointerDown(node, e)}
                >
                  {showMeta ? (
                    <>
                      <div className="mon-top">
                        <span className="mon-num">{numStr}</span>
                        <div className="mon-top-r">
                          {isDraggingThis ? (
                            <span className="mon-badge on">拖动中</span>
                          ) : node.isLocal ? (
                            <span className="mon-badge">本机</span>
                          ) : !node.connected ? (
                            <span className="mon-badge off">离线</span>
                          ) : node.paused ? (
                            <span className="mon-badge pause">
                              <span className="dot pause" />
                              <span>{compact ? "暂停" : "已暂停"}</span>
                            </span>
                          ) : node.driving ? (
                            <span className="mon-badge on">
                              <span className="dot ink-dot" />
                              <span>控制中</span>
                            </span>
                          ) : node.drivenBy ? (
                            <span className="mon-badge on">
                              <span className="dot ink-dot" />
                              <span>操控中</span>
                            </span>
                          ) : node.viaUsb ? (
                            <span className="mon-badge usb">
                              <UsbIcon size={12} />
                              <span>{compact ? "USB" : "USB 直连"}</span>
                            </span>
                          ) : (
                            <span className="mon-badge on">
                              <span className="dot ink-dot" />
                              <span>{compact ? "在线" : "已连接"}</span>
                            </span>
                          )}
                          {showRotBtn && (
                            <button
                              type="button"
                              className={rotBtnCls}
                              title={node.canRotateMonitors ? "设置屏幕朝向" : "自动识别朝向（只读）"}
                              aria-label={`${node.name} 屏幕朝向 ${orient}°`}
                              onClick={(e) => {
                                e.stopPropagation();
                                openRotMenu(node, mon, box);
                              }}
                            >
                              {!node.canRotateMonitors ? (
                                <LockIcon size={11} />
                              ) : !compact || orient === 0 ? (
                                <RotateIcon size={12} />
                              ) : null}
                              {rotLabel && <span>{rotLabel}</span>}
                            </button>
                          )}
                          {showShieldBtn && (
                            <button
                              type="button"
                              className="mon-hide-btn icon-only"
                              title="屏蔽此屏"
                              aria-label={`屏蔽 ${node.name} 主屏`}
                              onMouseEnter={() => setHoverHideKey(monHoverId)}
                              onMouseLeave={() => setHoverHideKey((cur) => (cur === monHoverId ? null : cur))}
                              onClick={(e) => {
                                e.stopPropagation();
                                setHoverHideKey(null);
                                void handleToggleMonitorHidden(node, mon, true);
                              }}
                            >
                              <EyeOffIcon size={12} />
                            </button>
                          )}
                        </div>
                      </div>
                      <div className="mon-bot">
                        {editTargetId === node.id ? (
                          <input
                            ref={inputRef}
                            className={`mon-name-input ${editErr ? "err" : ""}`}
                            value={editText}
                            maxLength={16}
                            onChange={(e) => {
                              setEditText(e.target.value);
                              setEditErr(false);
                            }}
                            onKeyDown={(e) => {
                              if (e.key === "Enter") {
                                e.preventDefault();
                                void finishEdit(true);
                              }
                              if (e.key === "Escape") {
                                e.preventDefault();
                                void finishEdit(false);
                              }
                            }}
                            onBlur={() => void finishEdit(true)}
                          />
                        ) : canEdit ? (
                          <button
                            type="button"
                            className="mon-name-btn editable"
                            onClick={(e) => {
                              e.stopPropagation();
                              beginEdit(node);
                            }}
                            title={node.isLocal ? "点击修改本机设备名" : `点击修改 ${node.name} 设备名`}
                          >
                            <span className="mon-name">{node.name}</span>
                            {!micro && (
                              <span className="mon-pencil">
                                <PencilIcon size={12} />
                              </span>
                            )}
                          </button>
                        ) : (
                          <span className="mon-name-btn" title={node.name}>
                            <span className="mon-name">{node.name}</span>
                          </span>
                        )}
                        {!micro && (
                          <div className="mon-res">
                            {resText(mon, !node.isLocal && !node.connected && node.monitorsKnown)}
                          </div>
                        )}
                      </div>
                    </>
                  ) : (
                    <>
                      <div className="mon-top">
                        {!micro && (
                          <span className="mon-sub-id">
                            <span className="num">{numStr}</span>
                            <span>·</span>
                            <span>{subLabel}</span>
                          </span>
                        )}
                        <div className="mon-top-r">
                          {showRotBtn && (
                            <button
                              type="button"
                              className={rotBtnCls}
                              title={node.canRotateMonitors ? "设置屏幕朝向" : "自动识别朝向（只读）"}
                              aria-label={`${node.name} ${subLabel}朝向 ${orient}°`}
                              onClick={(e) => {
                                e.stopPropagation();
                                openRotMenu(node, mon, box);
                              }}
                            >
                              {!node.canRotateMonitors ? (
                                <LockIcon size={11} />
                              ) : !compact || orient === 0 ? (
                                <RotateIcon size={12} />
                              ) : null}
                              {rotLabel && <span>{rotLabel}</span>}
                            </button>
                          )}
                          {showShieldBtn && (
                            <button
                              type="button"
                              className={`mon-hide-btn ${compact || showRotBtn ? "icon-only" : ""}`}
                              title="屏蔽此屏"
                              aria-label={`屏蔽 ${node.name} ${subLabel}`}
                              onMouseEnter={() => setHoverHideKey(monHoverId)}
                              onMouseLeave={() => setHoverHideKey((cur) => (cur === monHoverId ? null : cur))}
                              onClick={(e) => {
                                e.stopPropagation();
                                setHoverHideKey(null);
                                void handleToggleMonitorHidden(node, mon, true);
                              }}
                            >
                              <EyeOffIcon size={12} />
                              {!compact && !showRotBtn && <span>屏蔽</span>}
                            </button>
                          )}
                        </div>
                      </div>
                      {!micro && (
                        <div className="mon-bot" style={{ marginTop: "auto" }}>
                          <div className="mon-res">
                            {resText(mon, !node.isLocal && !node.connected && node.monitorsKnown)}
                          </div>
                        </div>
                      )}
                    </>
                  )}
                </div>
              );
            });
          })}
        </div>

        {/* 4 方向旋转弹出菜单（挂在 .stage-box 层，脱离 .stage-arena 的 overflow: hidden 避免矮窗或带屏蔽条时被裁剪） */}
        {rotMenu && (
          <div
            ref={rotMenuRef}
            className="rot-popover"
            style={{ left: rotMenu.left, top: rotMenu.top }}
            role="menu"
            aria-label="屏幕朝向设置"
          >
            <div className="rot-pop-head">
              <span>{padNodeNum(rotMenu.nodeNum)} · 屏幕朝向</span>
              <span className="rot-pop-plat">{rotMenu.canRotate ? "Windows" : "仅识别"}</span>
            </div>
            {ORIENT_OPTIONS.map((opt) => {
              const isCur = opt.deg === rotMenu.orientation;
              return (
                <button
                  key={opt.deg}
                  type="button"
                  role="menuitemradio"
                  aria-checked={isCur}
                  disabled={!rotMenu.canRotate}
                  className={`rot-pop-item ${isCur ? "active" : ""} ${!rotMenu.canRotate ? "readonly-item" : ""}`}
                  onClick={() => void handleSelectOrientation(opt.deg)}
                >
                  <span className="rot-pop-item-l">
                    <OrientRectIcon deg={opt.deg} size={14} />
                    <span>{opt.label}</span>
                  </span>
                  <span className="rot-pop-deg">{opt.deg}°</span>
                </button>
              );
            })}
            {!rotMenu.canRotate && (
              <div className="rot-pop-note">
                <LockIcon size={11} />
                <span>macOS 仅识别朝向</span>
              </div>
            )}
          </div>
        )}

        {/* Windows 15s 屏幕旋转安全确认条（复用画布底沿收纳位） */}
        {pendingRot && (() => {
          const remainMs = Math.max(0, pendingRot.expires_at_ms - rotNowMs);
          const totalMs = Math.max(1000, pendingRot.total_ms || 15_000);
          const sec = Math.max(1, Math.ceil(remainMs / 1000));
          const pct = Math.max(0, Math.min(100, (remainMs / totalMs) * 100));
          return (
            <div className="hidden-bar-wrap">
              <div className="rot-confirm-bar" role="status" aria-live="polite">
                <div className="rot-confirm-l">
                  <span className="rot-confirm-cd">
                    <RotateIcon size={12} />
                    <span>{sec}s</span>
                  </span>
                  <span className="rot-confirm-text">
                    {padNodeNum(pendingRot.node_num)} {pendingRot.role_label} 已旋至 {pendingRot.orientation}°
                  </span>
                </div>
                <div className="rot-confirm-r">
                  <button
                    type="button"
                    className="rot-revert-btn"
                    onClick={() => void handleConfirmRotation(false)}
                  >
                    <UndoIcon size={12} />
                    <span>立即还原</span>
                  </button>
                  <button
                    type="button"
                    className="rot-keep-btn"
                    onClick={() => void handleConfirmRotation(true)}
                  >
                    <CheckIcon size={12} />
                    <span>保留朝向</span>
                  </button>
                </div>
                <div className="rot-progress-track">
                  <div className="rot-progress-fill" style={{ width: `${pct}%` }} />
                </div>
              </div>
            </div>
          );
        })()}

        {/* 舞台底沿「已屏蔽」虚线轻收纳条（方案 A：0 屏蔽不占位，1 块一步恢复，≥2 块向上弹清单） */}
        {hiddenEntries.length > 0 && (
          <div className="hidden-bar-wrap" ref={hiddenWrapRef}>
            {hiddenEntries.length >= 2 && hiddenExpanded && (
              <div className="hidden-popover" role="region" aria-label="已屏蔽屏幕列表">
                {hiddenEntries.map((item) => (
                  <div key={`${item.node.id}-${item.key}`} className="hidden-pop-row">
                    <div className="hidden-pop-l">
                      <span className="hidden-dev">
                        <span className="hidden-dev-num">{padNodeNum(item.node.num)}</span>
                        <span className="hidden-dev-name">{item.node.name}</span>
                      </span>
                      <span className="hidden-role-chip">{item.roleLabel}</span>
                      <span className="hidden-res">{resText(item.mon)}</span>
                    </div>
                    <button
                      type="button"
                      className="ed-btn restore-btn"
                      disabled={!item.node.canShieldMonitors}
                      onClick={() => void handleToggleMonitorHidden(item.node, item.mon, false)}
                    >
                      <RefreshIcon size={12} />
                      <span>恢复</span>
                    </button>
                  </div>
                ))}
              </div>
            )}

            <div className="hidden-mon-bar">
              {hiddenEntries.length === 1 ? (
                <>
                  <div className="hidden-bar-l">
                    <span className="hidden-bar-ico">
                      <EyeOffIcon size={12} />
                    </span>
                    <span className="hidden-tag">已屏蔽</span>
                    <span className="hidden-dev">
                      <span className="hidden-dev-num">{padNodeNum(hiddenEntries[0].node.num)}</span>
                      <span className="hidden-dev-name">{hiddenEntries[0].node.name}</span>
                    </span>
                    <span className="hidden-sep" />
                    <span className="hidden-res">{resText(hiddenEntries[0].mon)}</span>
                  </div>
                  <div className="hidden-bar-r">
                    <button
                      type="button"
                      className="ed-btn restore-btn"
                      disabled={!hiddenEntries[0].node.canShieldMonitors}
                      onClick={() => void handleToggleMonitorHidden(hiddenEntries[0].node, hiddenEntries[0].mon, false)}
                    >
                      <RefreshIcon size={12} />
                      <span>恢复</span>
                    </button>
                  </div>
                </>
              ) : (
                <>
                  <div className="hidden-bar-l">
                    <span className="hidden-bar-ico">
                      <EyeOffIcon size={12} />
                    </span>
                    <span className="hidden-tag">已屏蔽 {hiddenEntries.length} 块</span>
                    <span className="hidden-dev">
                      <span className="hidden-dev-name">{hiddenUniqueNames.join("、")}</span>
                    </span>
                  </div>
                  <div className="hidden-bar-r">
                    <button
                      type="button"
                      className={`ed-btn expand-btn ${hiddenExpanded ? "open" : ""}`}
                      onClick={() => setHiddenExpanded((v) => !v)}
                    >
                      <span>{hiddenExpanded ? "收起" : "展开"}</span>
                      <ChevronDownIcon size={12} />
                    </button>
                    <button
                      type="button"
                      className="ed-btn restore-btn"
                      onClick={() => void handleRestoreAllMonitors()}
                    >
                      <RefreshIcon size={12} />
                      <span>全部恢复</span>
                    </button>
                  </div>
                </>
              )}
            </div>
          </div>
        )}

        <div className="stage-foot">
          <div className="stage-pos" title={`${selectedNode.name} ${footStatusText}`}>
            {isMultiCanvas && <span className="stage-pos-num">{padNodeNum(selectedNode.num)}</span>}
            <strong>{selectedNode.name}</strong>
            <span className="stage-pos-text">
              {!selectedNode.isLocal && selectedNode.paused ? (
                <>
                  {`${footStatusText.split(" · ")[0] || "已连接"} · `}
                  <span className="stage-pos-amber">已暂停共享</span>
                </>
              ) : selectedNode.isLocal && pauseSummary.effectivePaused && anyConnected ? (
                <>
                  {"本机 · "}
                  <span className="stage-pos-amber">{pauseSummary.isMulti ? "全部已暂停" : "已暂停共享"}</span>
                </>
              ) : (
                footStatusText
              )}
            </span>
          </div>

          <div className="stage-foot-r">
            <div className="calib-trigger-wrap" ref={calibWrapRef}>
              {calibPickerOpen && totalCalibTargets >= 2 && (
                <div className="calib-popover" role="menu" aria-label="选择校准方式">
                  {onlinePeers.length > 0 && (
                    <>
                      <div className="calib-pop-title">跨电脑校准</div>
                      {onlinePeers.map((p) => {
                        const adj = describeNodeAdjacency(p.id, seamNodes, localId, seams);
                        const sideWord = adj.includes("左")
                          ? "左侧"
                          : adj.includes("右")
                            ? "右侧"
                            : adj.includes("上")
                              ? "上方"
                              : adj.includes("下")
                                ? "下方"
                                : "在线";
                        return (
                          <button
                            key={`cross-${p.id}`}
                            type="button"
                            role="menuitem"
                            className="calib-pop-row"
                            onClick={() => void launchCalibration(p.id)}
                          >
                            <span className="calib-pop-l">
                              <span className="calib-pop-num">{padNodeNum(p.num)}</span>
                              <span className="calib-pop-name">{p.name}</span>
                            </span>
                            <span className="calib-pop-side">{sideWord}</span>
                          </button>
                        );
                      })}
                    </>
                  )}
                  {multiMonitorNodes.length > 0 && (
                    <>
                      <div className={`calib-pop-title ${onlinePeers.length > 0 ? "sub" : ""}`}>单机多屏校准</div>
                      {multiMonitorNodes.map((n) => (
                        <button
                          key={`local-${n.id}`}
                          type="button"
                          role="menuitem"
                          className="calib-pop-row"
                          onClick={() => void launchLocalCalibration(n.id)}
                        >
                          <span className="calib-pop-l">
                            <span className="calib-pop-num">{padNodeNum(n.num)}</span>
                            <span className="calib-pop-name">{n.isLocal ? "本机多屏" : n.name}</span>
                          </span>
                          <span className="calib-pop-side">{n.monitors.length} 块屏</span>
                        </button>
                      ))}
                    </>
                  )}
                </div>
              )}
              <button
                type="button"
                className={`calib-btn ${calibPickerOpen ? "open" : ""}`}
                disabled={!canStartCalib}
                title={canStartCalib ? "启动位置校准标尺" : "连接设备或接入多屏后可校准"}
                onClick={handleCalibButtonClick}
              >
                <CalibrateIcon size={14} />
                <span>位置校准</span>
              </button>
            </div>

            <span className="stage-foot-sep" />

            <div className="stepper-wrap">
              <span className="stepper-lbl">
                <span className="stepper-lbl-full">尺寸比例</span>
                <span className="stepper-lbl-short">比例</span>
              </span>
              <div className="stepper">
                <button
                  type="button"
                  className="step-btn"
                  aria-label="减小比例"
                  disabled={!canScaleSelected || selectedScale <= SCALE_MIN + 1e-6}
                  onClick={() => handleScaleStep(-1)}
                >
                  <MinusIcon size={12} />
                </button>
                <span
                  className={`step-val ${!canScaleSelected ? "disabled" : ""}`}
                  title={canScaleSelected ? "双击重置为 1.00" : "本机为基准比例"}
                  onDoubleClick={handleScaleReset}
                >
                  {formatScale(selectedScale)}
                </span>
                <button
                  type="button"
                  className="step-btn"
                  aria-label="增大比例"
                  disabled={!canScaleSelected || selectedScale >= SCALE_MAX - 1e-6}
                  onClick={() => handleScaleStep(1)}
                >
                  <PlusIcon size={12} />
                </button>
              </div>
            </div>
          </div>
        </div>
      </section>

      <section className="quick-bar">
        {quickCells.map((cell) => {
          const dotCls = !cell.on ? "off" : pauseSummary.effectivePaused ? "pause" : anyUsb ? "usb" : "on";
          return (
            <button
              key={cell.key}
              type="button"
              className={`q-cell ${cell.on ? "" : "off"}`}
              onClick={cell.toggle}
            >
              <div className="q-top">
                <span className={`pastel-badge ${cell.on ? cell.badgeCls : "off"}`}>{cell.icon}</span>
                <span className={`dot ${dotCls}`} />
              </div>
              <div className="q-meta">
                <div className="q-title">{cell.title}</div>
                <div className="q-sub">{cell.sub}</div>
              </div>
            </button>
          );
        })}
      </section>
    </div>
  );
};
