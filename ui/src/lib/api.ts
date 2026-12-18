import { invoke } from "@tauri-apps/api/core";
import { listen, type UnlistenFn } from "@tauri-apps/api/event";
import { getCurrentWindow } from "@tauri-apps/api/window";
import type {
  AppSnapshot,
  CmdReply,
  DisconnectedPeer,
  InitialMeta,
  MonitorInfo,
  NodePos,
  PeerSnapshot,
  PlatformKind,
  UiCmd,
} from "../types/kmlink";
import { hotkeyName, hotkeyOk } from "./hotkey";
import {
  MAX_PEERS,
  cleanName,
  deskBounds,
  monitorKey,
  nodeBounds,
  padNodeNum,
  peerPosFromLayout,
  relativeSide,
  sanitizeScale,
} from "./geom";

// ── 宿主机桥接类型声明（Windows Tauri / macOS Swift WKWebView） ──

interface MacBridgeReceiver {
  receiveReply: (id: number, ok: boolean, payload: unknown, error?: string | null) => void;
  receiveEvent: (event: string, payload: unknown) => void;
}

declare global {
  interface Window {
    __TAURI_INTERNALS__?: unknown;
    __KMLINK_MAC__?: MacBridgeReceiver;
    webkit?: {
      messageHandlers?: {
        kmlink?: {
          postMessage: (msg: unknown) => void;
        };
      };
    };
  }
}

export function isTauriEnv(): boolean {
  return typeof window !== "undefined" && "__TAURI_INTERNALS__" in window;
}

export function isMacWebKitEnv(): boolean {
  return typeof window !== "undefined" && Boolean(window.webkit?.messageHandlers?.kmlink);
}

// ── macOS WKWebView 原生桥接通道 ──

type EventCb = (payload: unknown) => void;
interface PendingMacReq {
  resolve: (value: unknown) => void;
  reject: (reason?: unknown) => void;
}

let macReqSeq = 1;
const macPending = new Map<number, PendingMacReq>();
const macEventListeners = new Map<string, Set<EventCb>>();

function ensureMacReceiver(): void {
  if (typeof window === "undefined") return;
  if (window.__KMLINK_MAC__) return;
  window.__KMLINK_MAC__ = {
    receiveReply(id: number, ok: boolean, payload: unknown, error?: string | null) {
      const pending = macPending.get(id);
      if (!pending) return;
      macPending.delete(id);
      if (ok) {
        pending.resolve(payload);
      } else {
        pending.reject(new Error(error || "macOS bridge call failed"));
      }
    },
    receiveEvent(event: string, payload: unknown) {
      const set = macEventListeners.get(event);
      if (!set) return;
      set.forEach((fn) => fn(payload));
    },
  };
}

ensureMacReceiver();

function macInvoke<T>(method: string, args: Record<string, unknown> = {}): Promise<T> {
  ensureMacReceiver();
  const handler = window.webkit?.messageHandlers?.kmlink;
  if (!handler) {
    return Promise.reject(new Error("macOS WebKit bridge unavailable"));
  }
  const id = macReqSeq++;
  return new Promise<T>((resolve, reject) => {
    macPending.set(id, {
      resolve: resolve as (v: unknown) => void,
      reject,
    });
    try {
      handler.postMessage({ id, method, args });
    } catch (err) {
      macPending.delete(id);
      reject(err);
    }
  });
}

function macListen<T>(event: string, cb: (payload: T) => void): UnlistenFn {
  ensureMacReceiver();
  let set = macEventListeners.get(event);
  if (!set) {
    set = new Set();
    macEventListeners.set(event, set);
  }
  const wrapped: EventCb = (payload) => cb(payload as T);
  set.add(wrapped);
  return () => {
    set?.delete(wrapped);
  };
}

// ── 浏览器预览 / 截图验证模式下的内存 Mock（非 Tauri 且非 macOS WKWebView 时启用） ──

const MAC_MOCK_HOTKEYS = [
  { code: 0x61, label: "F6" },
  { code: 0x62, label: "F7" },
  { code: 0x64, label: "F8" },
  { code: 0x65, label: "F9" },
  { code: 0x6d, label: "F10" },
  { code: 0x67, label: "F11" },
  { code: 0x6f, label: "F12" },
  { code: 0x69, label: "F13" },
  { code: 0x6b, label: "F14" },
];

function mockSearchParams(): URLSearchParams {
  if (typeof window === "undefined" || !window.location?.search) return new URLSearchParams();
  return new URLSearchParams(window.location.search);
}

function mockPlatform(): PlatformKind {
  const os = mockSearchParams().get("os");
  return os === "macos" ? "macos" : "windows";
}

function computeMockAudioHint(s: AppSnapshot): string {
  if (!s.audio_enabled) return "";
  const localId = s.local_id || "local";
  const peers = s.peers ?? [];
  const total = 1 + peers.length;
  const target = s.audio_target || "off";
  if (target === "off") return "";
  if (target === "all") return total <= 2 ? "两台都放" : "全部播放";
  if (target === localId) {
    return total <= 2 ? `全在 ${s.local_num} 号放` : `全在 ${padNodeNum(s.local_num)} 号放`;
  }
  const match = peers.find((p) => p.id === target);
  if (match) {
    return total <= 2 ? `全在 ${match.num} 号放` : `全在 ${padNodeNum(match.num)} 号放`;
  }
  return s.audio_slot === 1 ? "全在 1 号放" : s.audio_slot === 2 ? "全在 2 号放" : s.audio_slot === 3 ? "两台都放" : "";
}

function syncLegacyFieldsFromMulti(s: AppSnapshot): void {
  const peers = s.peers ?? [];
  const connPeers = peers.filter((p) => p.connected);
  s.connected_count = connPeers.length;
  s.connected = connPeers.length > 0;
  s.via_usb = connPeers.some((p) => p.via_usb);
  const primary = connPeers[0] ?? peers[0];
  if (primary) {
    s.peer_name = primary.name;
    s.peer_addr = primary.connected ? (primary.via_usb ? "USB 线" : primary.addr) : "";
    s.peer_app = primary.app_version;
    s.peer_upd = primary.supports_upd;
    s.peer_config = primary.config_addr;
    s.peer_num = primary.num;
    s.peer_monitors = primary.monitors;
    s.peer_known = primary.monitors_known;
    s.kbd_out = primary.kbd_out;
    s.last_error = primary.last_error;
    const localPos = s.canvas?.local_pos ?? { x: 0, y: 0, scale: 1 };
    const rel = relativeSide(
      { x: primary.pos.x, y: primary.pos.y, scale: primary.pos.scale, monitors: primary.monitors },
      { x: localPos.x, y: localPos.y, scale: localPos.scale, monitors: s.local_monitors },
      4.0
    );
    if (rel) {
      s.layout = { side: rel.side, offset: rel.offset, scale: primary.pos.scale };
    }
  } else {
    s.peer_name = "对方电脑";
    s.peer_addr = "";
    s.peer_app = "";
    s.peer_upd = false;
    s.peer_config = "";
    s.peer_num = 2;
    s.peer_known = false;
    s.kbd_out = false;
    s.last_error = "";
  }
  // 保持 audio_slot 与 audio_target 一致
  const localId = s.local_id || "local";
  if (!s.audio_enabled || s.audio_target === "off") {
    s.audio_slot = 0;
  } else if (s.audio_target === "all") {
    s.audio_slot = 3;
    s.audio_last_slot = 3;
  } else if (s.audio_target === localId) {
    s.audio_slot = s.local_num <= 2 ? s.local_num : 1;
    s.audio_last_slot = s.audio_slot;
  } else {
    const p = peers.find((x) => x.id === s.audio_target);
    const slot = p && p.num <= 2 ? p.num : 2;
    s.audio_slot = slot;
    s.audio_last_slot = slot;
  }
  s.audio_hint = computeMockAudioHint(s);
}

function makeMockSnapshot(): AppSnapshot {
  const params = mockSearchParams();
  const demo = params.get("state") || "normal";
  const isMac = mockPlatform() === "macos";
  const isLegacy = demo === "legacy";
  const isMulti = demo === "multi" || demo === "multi3" || demo === "multi_paused";
  const isMulti3 = demo === "multi3";
  const isMultiPaused = demo === "multi_paused";
  const isSinglePeerPaused = demo === "peer_paused";
  const isOff = demo === "offline";
  const isUsb = !isMac && demo === "usb";
  const isPaused = demo === "paused" || demo === "paused_upd";
  const isUpdAvail = !isMac && (demo === "upd_avail" || demo === "paused_upd");
  const isUpdDown = !isMac && demo === "upd_down";
  const noPerm = isMac && demo === "no_perm";
  const isFileXfer = isMac && demo === "file_xfer";
  const isFileOffer = isMac && demo === "file_offer";

  const localId = isMac ? "mac0000000000001" : "win0000000000001";
  const localMonitors = isMac
    ? [{ l: 0, t: 0, r: 1512, b: 982, dpi: null, primary: true }]
    : [{ l: 0, t: 0, r: 3840, b: 2160, dpi: 144, primary: true }];
  const peerMonitors = [{ l: 0, t: 0, r: 2560, b: 1600, dpi: 144, primary: true }];
  const meB = deskBounds(localMonitors);
  const pbB = deskBounds(peerMonitors);
  const defaultLayout = { side: "left" as const, offset: 416, scale: 1.0 };
  const singlePeerPos = peerPosFromLayout(meB, pbB, defaultLayout);

  const singlePeer: PeerSnapshot = {
    id: isMac ? "win0000000000002" : "mac0000000000002",
    num: 2,
    name: isMac ? "工位电脑" : "机械革命",
    config_addr: "192.168.1.118",
    addr: isOff ? "" : isUsb ? "USB 线" : "192.168.1.118:47900",
    connected: !isOff,
    via_usb: isUsb,
    source: "configured",
    app_version: isOff ? "" : "0.2.0",
    caps: 63,
    supports_multi: true,
    supports_upd: !isOff,
    monitors: peerMonitors,
    monitors_known: true,
    pos: { x: Math.round(singlePeerPos.l), y: Math.round(singlePeerPos.t), scale: defaultLayout.scale },
    driving: false,
    driven_by: false,
    kbd_out: false,
    paused: isSinglePeerPaused,
    last_error: "",
  };

  const multiPeersWin: PeerSnapshot[] = [
    {
      id: "peer000000000002",
      num: 2,
      name: "机械革命",
      config_addr: "192.168.1.118",
      addr: "192.168.1.118:47900",
      connected: true,
      via_usb: false,
      source: "configured",
      app_version: "0.2.0",
      caps: 63,
      supports_multi: true,
      supports_upd: true,
      monitors: [{ l: 0, t: 0, r: 2560, b: 1600, dpi: 144, primary: true }],
      monitors_known: true,
      pos: { x: -2560, y: 280, scale: 1.0 },
      driving: false,
      driven_by: false,
      kbd_out: false,
      last_error: "",
    },
    {
      id: "peer000000000003",
      num: 3,
      name: "MacBook Pro",
      config_addr: "",
      addr: "192.168.1.125:47900",
      connected: true,
      via_usb: false,
      source: "discovered",
      app_version: "0.2.0-mac",
      caps: 63,
      supports_multi: true,
      supports_upd: false,
      monitors: [{ l: 0, t: 0, r: 1512, b: 982, dpi: null, primary: true }],
      monitors_known: true,
      pos: { x: 3840, y: 589, scale: 1.0 },
      driving: false,
      driven_by: false,
      kbd_out: false,
      last_error: "",
    },
    {
      id: "peer000000000004",
      num: 4,
      name: "书房主机",
      config_addr: "192.168.1.142",
      addr: "",
      connected: false,
      via_usb: false,
      source: "inbound",
      app_version: "",
      caps: 63,
      supports_multi: true,
      supports_upd: true,
      monitors: [{ l: 0, t: 0, r: 1920, b: 1080, dpi: 96, primary: true }],
      monitors_known: true,
      pos: { x: 960, y: -1080, scale: 1.0 },
      driving: false,
      driven_by: false,
      kbd_out: false,
      last_error: "",
    },
  ];

  const multiPeersMac: PeerSnapshot[] = [
    {
      id: "peer000000000002",
      num: 2,
      name: "工位电脑",
      config_addr: "192.168.1.104",
      addr: "192.168.1.104:47900",
      connected: true,
      via_usb: false,
      source: "configured",
      app_version: "0.2.0",
      caps: 63,
      supports_multi: true,
      supports_upd: true,
      monitors: [{ l: 0, t: 0, r: 3840, b: 2160, dpi: 144, primary: true }],
      monitors_known: true,
      pos: { x: 1512, y: 0, scale: 0.5 },
      driving: false,
      driven_by: false,
      kbd_out: false,
      last_error: "",
    },
    {
      id: "peer000000000003",
      num: 3,
      name: "机械革命",
      config_addr: "",
      addr: "192.168.1.118:47900",
      connected: true,
      via_usb: false,
      source: "discovered",
      app_version: "0.2.0",
      caps: 63,
      supports_multi: true,
      supports_upd: true,
      monitors: [{ l: 0, t: 0, r: 2560, b: 1600, dpi: 144, primary: true }],
      monitors_known: true,
      pos: { x: -1280, y: 91, scale: 0.5 },
      driving: false,
      driven_by: false,
      kbd_out: false,
      last_error: "",
    },
    {
      id: "peer000000000004",
      num: 4,
      name: "书房主机",
      config_addr: "192.168.1.142",
      addr: "",
      connected: false,
      via_usb: false,
      source: "inbound",
      app_version: "",
      caps: 63,
      supports_multi: true,
      supports_upd: false,
      monitors: [{ l: 0, t: 0, r: 1920, b: 1080, dpi: 96, primary: true }],
      monitors_known: true,
      pos: { x: 276, y: -540, scale: 0.5 },
      driving: false,
      driven_by: false,
      kbd_out: false,
      last_error: "",
    },
  ];

  const multiPeers = isMac
    ? isMulti3
      ? multiPeersMac.slice(0, 2)
      : multiPeersMac
    : isMulti3
      ? multiPeersWin.slice(0, 2)
      : multiPeersWin;

  const audioOn = !isPaused && !isOff;
  const base: AppSnapshot = {
    daemon_running: true,
    app_version: isLegacy ? "0.1.5" : "0.2.0",
    connected: !isOff,
    paused: isPaused,
    via_usb: isUsb,
    peer_name: isMac ? "工位电脑" : "机械革命",
    peer_addr: isOff ? "" : isUsb ? "USB 线" : "192.168.1.118:47900",
    peer_app: isOff ? "" : isLegacy ? "0.1.5" : "0.2.0",
    peer_upd: !isOff,
    last_error: "",
    kbd_out: false,
    local_name: isMac ? "MacBook Pro" : "工位电脑",
    local_ips: [isMac ? "192.168.1.125" : "192.168.1.104"],
    port: 47900,
    me_one: true,
    local_num: 1,
    peer_num: 2,
    peer_config: "192.168.1.118",
    key: "982e0241c4a9b10e77d0f2146c8e901234567890abcdef12345678902895a8b0",
    local_monitors: localMonitors,
    peer_monitors: peerMonitors,
    peer_known: true,
    layout: defaultLayout,
    share_mouse: true,
    share_keyboard: true,
    mouse_speed: 1.0,
    kbd_follow: true,
    audio_enabled: audioOn,
    audio_slot: audioOn ? 1 : 0,
    audio_last_slot: 1,
    audio_hint: audioOn ? "全在 1 号放" : "",
    audio_volume: 0.85,
    clip_enabled: demo !== "tray_clip_off",
    clip_files: true,
    clip_notify: true,
    clip_images: true,
    autostart: !isMac,
    hotkey_vk: isMac ? 0x64 : 0x91,
    hotkey_label: isMac ? "F8" : "Scroll Lock",
    update: isUpdAvail
      ? { state: "avail", version: "0.2.1", pct: 0, error: "" }
      : isUpdDown
        ? { state: "down", version: "0.2.1", pct: 64, error: "" }
        : { state: "latest", version: "", pct: 0, error: "" },
    supports_local_rotate: !isMac,
    pending_rotation: null,
  };

  if (!isLegacy) {
    base.local_id = localId;
    base.supports_multi = true;
    base.canvas = { rev: 1, local_pos: { x: 0, y: 0, scale: 1.0 } };
    if (isMultiPaused) {
      const activeTwo = multiPeers.slice(0, 2).map((p, idx) => ({
        ...p,
        paused: idx === 1,
        pos: { ...p.pos },
      }));
      base.peers = activeTwo;
      base.disconnected_peers = [
        {
          id: "peer000000000004",
          name: "书房主机",
          addr: "192.168.1.142:47900",
          source: "inbound",
        },
      ];
    } else {
      base.peers = isMulti ? multiPeers.map((p) => ({ ...p, pos: { ...p.pos } })) : [singlePeer];
      base.disconnected_peers = [];
    }
    base.audio_target = audioOn ? localId : "off";
    base.audio_last_target = localId;
    syncLegacyFieldsFromMulti(base);
  }

  if (isMac) {
    return {
      ...base,
      platform: "macos",
      accessibility_granted: !noPerm,
      invert_wheel: false,
      smart_modifiers: true,
      max_file_auto_fetch_mb: 200,
      hotkey_options: MAC_MOCK_HOTKEYS,
      supports_autostart: false,
      supports_updater: false,
      supports_clip_notify: false,
      supports_clip_images: true,
      supports_port_edit: true,
      supports_logs_tab: true,
      file_progress: isFileXfer ? { label: "设计稿.zip", done_bytes: 64_000_000, total_bytes: 100_000_000 } : null,
      pending_file_offer: isFileOffer ? { label: "项目备份.tar.gz", bytes: 420 * 1024 * 1024 } : null,
      logs: isMulti
        ? [
            { id: 1, timestamp: "17:15:02.104", message: "kmlink 0.2.0-mac 启动：本机 MacBook Pro，端口 47900" },
            { id: 2, timestamp: "17:15:03.218", message: "已连接到 工位电脑 (192.168.1.104:47900)" },
            { id: 3, timestamp: "17:15:03.492", message: "通过网格发现并连接到 机械革命 (192.168.1.118:47900)" },
          ]
        : [
            { id: 1, timestamp: "17:15:02.104", message: "kmlink 0.2.0-mac 启动：本机 MacBook Pro，端口 47900" },
            { id: 2, timestamp: "17:15:03.218", message: "已连接到 工位电脑 (192.168.1.118:47900)" },
          ],
    };
  }
  return base;
}

let mockSnap: AppSnapshot | null = null;
let mockPeerSeq = 10;
const mockListeners = new Set<(snap: AppSnapshot) => void>();

/** 重置浏览器 Mock 状态（主要用于 Vitest 单元测试切换不同场景）。 */
export function resetMockState(): void {
  mockSnap = null;
  mockPeerSeq = 10;
}

function ensureMock(): AppSnapshot {
  if (!mockSnap) mockSnap = makeMockSnapshot();
  return mockSnap;
}

function cloneMockSnap(src: AppSnapshot): AppSnapshot {
  return {
    ...src,
    local_ips: [...src.local_ips],
    local_monitors: src.local_monitors.map((m) => ({ ...m })),
    peer_monitors: src.peer_monitors.map((m) => ({ ...m })),
    layout: { ...src.layout },
    update: { ...src.update },
    canvas: src.canvas ? { rev: src.canvas.rev, local_pos: { ...src.canvas.local_pos } } : undefined,
    peers: src.peers ? src.peers.map((p) => ({ ...p, pos: { ...p.pos }, monitors: p.monitors.map((m) => ({ ...m })) })) : undefined,
    disconnected_peers: src.disconnected_peers ? src.disconnected_peers.map((d) => ({ ...d })) : undefined,
  };
}

function nextPeerNum(localNum: number, peers: PeerSnapshot[]): number {
  const used = new Set<number>([localNum, ...peers.map((p) => p.num)]);
  for (let n = 1; n <= 9; n++) {
    if (!used.has(n)) return n;
  }
  return peers.length + 2;
}

function applyMockCmd(cmd: UiCmd): CmdReply {
  const s = cloneMockSnap(ensureMock());
  const localId = s.local_id || "local";

  switch (cmd.cmd) {
    case "get_snapshot":
      break;
    case "set_pause":
      s.paused = cmd.paused;
      break;
    case "set_peer_pause": {
      const target = s.peers?.find((p) => p.id === cmd.id);
      if (!target) return { ok: false, error: "未找到该设备" };
      target.paused = cmd.paused;
      if (cmd.paused) {
        target.driving = false;
        target.driven_by = false;
        target.kbd_out = false;
      }
      if (s.supports_multi) syncLegacyFieldsFromMulti(s);
      break;
    }
    case "set_share":
      if (cmd.mouse !== undefined) s.share_mouse = cmd.mouse;
      if (cmd.keyboard !== undefined) s.share_keyboard = cmd.keyboard;
      break;
    case "set_mouse_speed": {
      const lo = s.platform === "macos" ? 0.3 : 0.5;
      const hi = s.platform === "macos" ? 3.0 : 2.0;
      s.mouse_speed = Math.min(hi, Math.max(lo, cmd.speed));
      break;
    }
    case "set_kbd_follow":
      s.kbd_follow = cmd.enabled;
      break;
    case "set_invert_wheel":
      s.invert_wheel = cmd.enabled;
      break;
    case "set_smart_modifiers":
      s.smart_modifiers = cmd.enabled;
      break;
    case "set_audio_slot": {
      const peers = s.peers ?? [];
      const targetForSlot = (slot: number): string => {
        if (slot === 0) return "off";
        if (slot === 3) return "all";
        if (slot === s.local_num) return localId;
        return peers.find((p) => p.num === slot)?.id ?? peers[0]?.id ?? localId;
      };
      if (cmd.slot === 0 || s.audio_enabled) {
        s.audio_slot = cmd.slot;
        s.audio_enabled = cmd.slot !== 0;
        if (cmd.slot > 0) s.audio_last_slot = cmd.slot;
        if (s.supports_multi) {
          const t = targetForSlot(cmd.slot);
          s.audio_target = t;
          if (t !== "off") s.audio_last_target = t;
          s.audio_hint = computeMockAudioHint(s);
        } else {
          s.audio_hint =
            cmd.slot === 1 ? "全在 1 号放" : cmd.slot === 2 ? "全在 2 号放" : cmd.slot === 3 ? "两台都放" : "";
        }
      } else {
        s.audio_last_slot = cmd.slot;
        if (s.supports_multi) s.audio_last_target = targetForSlot(cmd.slot);
      }
      break;
    }
    case "set_audio_target": {
      const t = cmd.target.trim();
      const peers = s.peers ?? [];
      const valid = t === "off" || t === "all" || t === localId || peers.some((p) => p.id === t);
      if (!valid) return { ok: false, error: "无效的播放目标" };
      if (t === "off") {
        s.audio_enabled = false;
        s.audio_target = "off";
      } else if (s.audio_enabled) {
        s.audio_target = t;
        s.audio_last_target = t;
      } else {
        s.audio_last_target = t;
      }
      if (s.supports_multi) syncLegacyFieldsFromMulti(s);
      break;
    }
    case "set_audio_toggle": {
      if (s.supports_multi) {
        s.audio_enabled = cmd.enabled;
        s.audio_target = cmd.enabled ? s.audio_last_target || localId : "off";
        syncLegacyFieldsFromMulti(s);
      } else {
        const slot = cmd.enabled ? Math.max(1, s.audio_last_slot) : 0;
        s.audio_enabled = cmd.enabled;
        s.audio_slot = slot;
        s.audio_hint = slot === 1 ? "全在 1 号放" : slot === 2 ? "全在 2 号放" : slot === 3 ? "两台都放" : "";
      }
      break;
    }
    case "set_audio_volume":
      s.audio_volume = Math.min(1, Math.max(0, cmd.volume));
      break;
    case "set_clipboard":
      if (cmd.enabled !== undefined) s.clip_enabled = cmd.enabled;
      if (cmd.files !== undefined) s.clip_files = cmd.files;
      if (cmd.notify !== undefined) s.clip_notify = cmd.notify;
      if (cmd.images !== undefined) s.clip_images = cmd.images;
      break;
    case "set_layout": {
      const next = { side: cmd.side, offset: cmd.offset, scale: sanitizeScale(cmd.scale) };
      s.layout = next;
      if (s.peers && s.peers.length > 0) {
        const localPos = s.canvas?.local_pos ?? { x: 0, y: 0, scale: 1 };
        const meB = nodeBounds({ x: localPos.x, y: localPos.y, scale: localPos.scale, monitors: s.local_monitors });
        const pbB = deskBounds(s.peers[0].monitors);
        const pos = peerPosFromLayout(meB, pbB, next);
        s.peers[0].pos = { x: Math.round(pos.l), y: Math.round(pos.t), scale: next.scale };
        if (s.canvas) s.canvas.rev += 1;
      }
      break;
    }
    case "set_canvas": {
      if (!s.canvas) s.canvas = { rev: 1, local_pos: { x: 0, y: 0, scale: 1 } };
      const applyPos = (pos: NodePos): NodePos => ({
        x: Math.round(pos.x),
        y: Math.round(pos.y),
        scale: sanitizeScale(pos.scale),
      });
      if (cmd.nodes[localId]) {
        s.canvas.local_pos = applyPos(cmd.nodes[localId]);
      }
      if (s.peers) {
        for (const p of s.peers) {
          if (cmd.nodes[p.id]) {
            p.pos = applyPos(cmd.nodes[p.id]);
          }
        }
      }
      s.canvas.rev += 1;
      if (s.supports_multi) syncLegacyFieldsFromMulti(s);
      break;
    }
    case "set_canvas_node": {
      if (!s.canvas) s.canvas = { rev: 1, local_pos: { x: 0, y: 0, scale: 1 } };
      const pos: NodePos = {
        x: Math.round(cmd.x),
        y: Math.round(cmd.y),
        scale: sanitizeScale(cmd.scale),
      };
      if (cmd.id === localId) {
        s.canvas.local_pos = pos;
      } else if (s.peers) {
        const target = s.peers.find((p) => p.id === cmd.id);
        if (!target) return { ok: false, error: "未找到该设备" };
        target.pos = pos;
      }
      s.canvas.rev += 1;
      if (s.supports_multi) syncLegacyFieldsFromMulti(s);
      break;
    }
    case "set_local_name": {
      const clean = cleanName(cmd.name);
      if (!clean) return { ok: false, error: "名字不能为空且最多 16 字" };
      s.local_name = clean;
      break;
    }
    case "rename_peer": {
      const clean = cleanName(cmd.name);
      if (!clean) return { ok: false, error: "名字不能为空且最多 16 字" };
      if (!s.connected) return { ok: false, error: "未连接对方" };
      s.peer_name = clean;
      if (s.peers) {
        const primary = s.peers.find((p) => p.connected) ?? s.peers[0];
        if (primary) primary.name = clean;
      }
      break;
    }
    case "rename_peer_by_id": {
      const clean = cleanName(cmd.name);
      if (!clean) return { ok: false, error: "名字不能为空且最多 16 字" };
      const target = s.peers?.find((p) => p.id === cmd.id);
      if (!target) return { ok: false, error: "未找到该设备" };
      if (!target.connected) return { ok: false, error: "对方未连接" };
      target.name = clean;
      if (s.supports_multi) syncLegacyFieldsFromMulti(s);
      break;
    }
    case "set_peer_addr": {
      const p = cmd.peer.trim();
      if (p === "localhost" || p === "127.0.0.1" || s.local_ips.includes(p)) {
        return { ok: false, error: "这是本机地址" };
      }
      s.peer_config = p;
      if (s.peers && s.peers[0]) {
        s.peers[0].config_addr = p;
      }
      break;
    }
    case "add_peer": {
      const raw = cmd.addr.trim();
      if (!raw) return { ok: false, error: "请输入对方 IP" };
      const host = raw.replace(/:(\d+)$/, "");
      if (host === "localhost" || host === "127.0.0.1" || s.local_ips.includes(host)) {
        return { ok: false, error: "这是本机地址" };
      }
      const peers = s.peers ?? [];
      if (peers.length >= MAX_PEERS) {
        return { ok: false, error: `最多连接 ${MAX_PEERS} 台电脑` };
      }
      if (
        peers.some(
          (p) =>
            p.config_addr.trim() === raw ||
            (p.config_addr && p.config_addr.replace(/:(\d+)$/, "") === host) ||
            (p.addr && p.addr.replace(/:(\d+)$/, "") === host)
        )
      ) {
        return { ok: false, error: "该地址已在列表中" };
      }
      const localPos = s.canvas?.local_pos ?? { x: 0, y: 0, scale: 1 };
      let maxR = nodeBounds({ x: localPos.x, y: localPos.y, scale: localPos.scale, monitors: s.local_monitors }).r;
      for (const p of peers) {
        const b = nodeBounds({ x: p.pos.x, y: p.pos.y, scale: p.pos.scale, monitors: p.monitors });
        if (b.r > maxR) maxR = b.r;
      }
      const num = nextPeerNum(s.local_num, peers);
      const id = `peer${String(++mockPeerSeq).padStart(12, "0")}`;
      const newPeer: PeerSnapshot = {
        id,
        num,
        name: host,
        config_addr: raw,
        addr: raw.includes(":") ? raw : `${raw}:${s.port}`,
        connected: false,
        via_usb: false,
        source: "configured",
        app_version: "",
        caps: 0,
        supports_multi: true,
        supports_upd: false,
        monitors: [{ l: 0, t: 0, r: 1920, b: 1080, dpi: 96, primary: true }],
        monitors_known: false,
        pos: { x: Math.ceil(maxR), y: 0, scale: 1.0 },
        driving: false,
        driven_by: false,
        kbd_out: false,
        last_error: "",
      };
      s.peers = [...peers, newPeer];
      if (s.disconnected_peers) {
        s.disconnected_peers = s.disconnected_peers.filter(
          (d) => d.addr !== raw && d.addr.replace(/:(\d+)$/, "") !== host
        );
      }
      if (!s.canvas) s.canvas = { rev: 1, local_pos: localPos };
      s.canvas.rev += 1;
      syncLegacyFieldsFromMulti(s);
      break;
    }
    case "remove_peer": {
      const peers = s.peers ?? [];
      const removed = peers.find(
        (p) => p.id === cmd.id || Boolean(cmd.addr && p.config_addr && p.config_addr === cmd.addr)
      );
      if (!removed) {
        return { ok: false, error: "未找到该设备" };
      }
      const nextPeers = peers.filter((p) => p !== removed);
      s.peers = nextPeers;
      const disc = s.disconnected_peers ? [...s.disconnected_peers] : [];
      const dialAddr = removed.addr && removed.addr !== "USB 线" ? removed.addr : removed.config_addr;
      const entry: DisconnectedPeer = {
        id: removed.id,
        name: removed.name,
        addr: dialAddr,
        source: removed.source,
      };
      const existingIdx = disc.findIndex((d) => d.id === removed.id || (dialAddr && d.addr === dialAddr));
      if (existingIdx >= 0) {
        disc[existingIdx] = entry;
      } else {
        disc.push(entry);
      }
      s.disconnected_peers = disc;
      if (s.audio_target === removed.id) {
        s.audio_target = s.audio_enabled ? localId : "off";
      }
      if (s.audio_last_target === removed.id) {
        s.audio_last_target = localId;
      }
      if (s.canvas) s.canvas.rev += 1;
      syncLegacyFieldsFromMulti(s);
      break;
    }
    case "reconnect_peer": {
      const disc = s.disconnected_peers ?? [];
      const match = disc.find((d) => d.id === cmd.id || Boolean(cmd.addr && d.addr === cmd.addr));
      if (!match) {
        return { ok: false, error: "未找到已断开记录" };
      }
      s.disconnected_peers = disc.filter((d) => d !== match);
      const peers = s.peers ?? [];
      if (!peers.some((p) => p.id === match.id) && peers.length < MAX_PEERS) {
        const localPos = s.canvas?.local_pos ?? { x: 0, y: 0, scale: 1 };
        let maxR = nodeBounds({ x: localPos.x, y: localPos.y, scale: localPos.scale, monitors: s.local_monitors }).r;
        for (const p of peers) {
          const b = nodeBounds({ x: p.pos.x, y: p.pos.y, scale: p.pos.scale, monitors: p.monitors });
          if (b.r > maxR) maxR = b.r;
        }
        const host = match.addr.replace(/:(\d+)$/, "");
        const restored: PeerSnapshot = {
          id: match.id,
          num: nextPeerNum(s.local_num, peers),
          name: match.name || host || "对方电脑",
          config_addr: match.source === "configured" ? host : "",
          addr: match.addr ? (match.addr.includes(":") ? match.addr : `${match.addr}:${s.port}`) : "",
          connected: Boolean(match.addr),
          via_usb: false,
          source: (match.source === "configured" || match.source === "discovered" || match.source === "inbound"
            ? match.source
            : "discovered") as PeerSnapshot["source"],
          app_version: "0.2.0",
          caps: 127,
          supports_multi: true,
          supports_upd: true,
          monitors: [{ l: 0, t: 0, r: 1920, b: 1080, dpi: 96, primary: true }],
          monitors_known: true,
          pos: { x: Math.ceil(maxR), y: 0, scale: 1.0 },
          driving: false,
          driven_by: false,
          kbd_out: false,
          paused: false,
          last_error: "",
        };
        s.peers = [...peers, restored];
      }
      if (s.canvas) s.canvas.rev += 1;
      syncLegacyFieldsFromMulti(s);
      break;
    }
    case "forget_disconnected_peer": {
      const disc = s.disconnected_peers ?? [];
      const nextDisc = disc.filter((d) => d.id !== cmd.id && !(cmd.addr && d.addr === cmd.addr));
      if (nextDisc.length === disc.length) {
        return { ok: false, error: "未找到已断开记录" };
      }
      s.disconnected_peers = nextDisc;
      break;
    }
    case "set_monitor_hidden": {
      const targetId = cmd.node_id.trim();
      const applyToggle = (
        active: MonitorInfo[],
        hiddenList: MonitorInfo[]
      ): { ok: true; active: MonitorInfo[]; hidden: MonitorInfo[] } | { ok: false; error: string } => {
        if (cmd.hidden) {
          const hit = active.find((m) => monitorKey(m) === cmd.key);
          if (!hit) return { ok: false, error: "未找到该显示器" };
          if (active.length <= 1) return { ok: false, error: "至少保留 1 块活跃屏幕" };
          const nextActive = active.filter((m) => monitorKey(m) !== cmd.key);
          if (!nextActive.some((m) => m.primary) && nextActive.length > 0) {
            nextActive[0] = { ...nextActive[0], primary: true };
          }
          return {
            ok: true,
            active: nextActive,
            hidden: [...hiddenList, { ...hit, primary: false, hidden: true }],
          };
        }
        const hit = hiddenList.find((m) => monitorKey(m) === cmd.key);
        if (!hit) return { ok: true, active, hidden: hiddenList };
        return {
          ok: true,
          active: [...active, { ...hit, hidden: false }],
          hidden: hiddenList.filter((m) => monitorKey(m) !== cmd.key),
        };
      };

      if (!targetId || targetId === localId) {
        const res = applyToggle(s.local_monitors, s.local_hidden_monitors ?? []);
        if (!res.ok) return { ok: false, error: res.error };
        s.local_monitors = res.active;
        s.local_hidden_monitors = res.hidden;
      } else {
        const peers = s.peers ?? [];
        const p = peers.find((x) => x.id === targetId);
        if (!p || !p.connected) return { ok: false, error: "未连接对方" };
        const res = applyToggle(p.monitors, p.hidden_monitors ?? []);
        if (!res.ok) return { ok: false, error: res.error };
        p.monitors = res.active;
        p.hidden_monitors = res.hidden;
        syncLegacyFieldsFromMulti(s);
      }
      break;
    }
    case "restore_all_monitors": {
      if ((s.local_hidden_monitors ?? []).length > 0) {
        s.local_monitors = [
          ...s.local_monitors,
          ...(s.local_hidden_monitors ?? []).map((m) => ({ ...m, hidden: false })),
        ];
        s.local_hidden_monitors = [];
      }
      for (const p of s.peers ?? []) {
        if (p.connected && (p.hidden_monitors ?? []).length > 0) {
          p.monitors = [...p.monitors, ...(p.hidden_monitors ?? []).map((m) => ({ ...m, hidden: false }))];
          p.hidden_monitors = [];
        }
      }
      syncLegacyFieldsFromMulti(s);
      break;
    }
    case "set_monitor_orientation": {
      const localId = s.local_id || "local";
      const targetId = cmd.node_id?.trim() || localId;
      const deg = [0, 90, 180, 270].includes(cmd.orientation) ? cmd.orientation : 0;
      const rotateList = (list: MonitorInfo[]) =>
        list.map((m) => {
          const mk = m.key || `${m.l},${m.t},${m.r},${m.b}`;
          if (mk !== cmd.key) return m;
          const prev = m.orientation ?? 0;
          const swap = (prev % 180 !== 0) !== (deg % 180 !== 0);
          const w = m.r - m.l;
          const h = m.b - m.t;
          const r = swap ? m.l + h : m.r;
          const b = swap ? m.t + w : m.b;
          return { ...m, r, b, key: `${m.l},${m.t},${r},${b}`, orientation: deg };
        });
      let prevDeg = 0;
      let nodeNum = s.local_num;
      let nodeName = s.local_name;
      if (targetId === localId) {
        if (s.supports_local_rotate === false) return { ok: false, error: "macOS 仅识别朝向" };
        prevDeg = s.local_monitors.find((m) => (m.key || `${m.l},${m.t},${m.r},${m.b}`) === cmd.key)?.orientation ?? 0;
        s.local_monitors = rotateList(s.local_monitors);
      } else {
        const p = (s.peers ?? []).find((x) => x.id === targetId);
        if (!p || !p.connected) return { ok: false, error: "未连接对方" };
        prevDeg = p.monitors.find((m) => (m.key || `${m.l},${m.t},${m.r},${m.b}`) === cmd.key)?.orientation ?? 0;
        nodeNum = p.num;
        nodeName = p.name;
        p.monitors = rotateList(p.monitors);
        syncLegacyFieldsFromMulti(s);
      }
      s.pending_rotation = {
        node_id: targetId,
        node_num: nodeNum,
        node_name: nodeName,
        role_label: cmd.key.startsWith("0,0,") ? "主屏" : "副屏",
        orientation: deg,
        prev_orientation: prevDeg,
        expires_at_ms: Date.now() + 15_000,
        total_ms: 15_000,
      };
      break;
    }
    case "confirm_monitor_orientation": {
      if (!cmd.keep && s.pending_rotation) {
        const pr = s.pending_rotation;
        const localId = s.local_id || "local";
        const revertList = (list: MonitorInfo[]) =>
          list.map((m) => {
            if ((m.orientation ?? 0) !== pr.orientation) return m;
            const swap = (pr.orientation % 180 !== 0) !== (pr.prev_orientation % 180 !== 0);
            const w = m.r - m.l;
            const h = m.b - m.t;
            const r = swap ? m.l + h : m.r;
            const b = swap ? m.t + w : m.b;
            return { ...m, r, b, key: `${m.l},${m.t},${r},${b}`, orientation: pr.prev_orientation };
          });
        if (pr.node_id === localId) {
          s.local_monitors = revertList(s.local_monitors);
        } else {
          const p = (s.peers ?? []).find((x) => x.id === pr.node_id);
          if (p) {
            p.monitors = revertList(p.monitors);
            syncLegacyFieldsFromMulti(s);
          }
        }
      }
      s.pending_rotation = null;
      break;
    }
    case "start_calibration":
    case "start_local_calibration":
    case "cancel_calibration":
      break;
    case "set_port": {
      if (!Number.isInteger(cmd.port) || cmd.port < 1 || cmd.port > 65535) {
        return { ok: false, error: "端口须为 1～65535" };
      }
      s.port = cmd.port;
      break;
    }
    case "set_key": {
      const k = cmd.key.replace(/\s+/g, "");
      if (!/^[0-9a-fA-F]{64}$/.test(k)) return { ok: false, error: "须为 64 位十六进制" };
      s.key = k.toLowerCase();
      break;
    }
    case "rotate_key": {
      const hex = Array.from({ length: 64 }, () => Math.floor(Math.random() * 16).toString(16)).join("");
      s.key = hex;
      break;
    }
    case "set_autostart":
      s.autostart = cmd.enabled;
      break;
    case "set_hotkey":
      if (s.hotkey_options) {
        const match = s.hotkey_options.find((o) => o.code === cmd.vk);
        if (!match) return { ok: false, error: "只能用功能键" };
        s.hotkey_vk = match.code;
        s.hotkey_label = match.label;
      } else {
        if (!hotkeyOk(cmd.vk)) return { ok: false, error: "只能用功能键" };
        s.hotkey_vk = cmd.vk;
        s.hotkey_label = hotkeyName(cmd.vk);
      }
      break;
    case "set_max_file_auto_fetch_mb":
      s.max_file_auto_fetch_mb = Math.min(1000, Math.max(20, Math.round(cmd.mb)));
      break;
    case "request_accessibility":
      s.accessibility_granted = true;
      break;
    case "fetch_pending_files":
      s.pending_file_offer = null;
      s.file_progress = { label: "正在下载…", done_bytes: 32_000_000, total_bytes: 100_000_000 };
      break;
    case "cancel_file_fetch":
      s.file_progress = null;
      break;
    case "check_update":
      s.update = { state: "latest", version: "", pct: 0, error: "" };
      break;
    case "start_update":
      s.update = { state: "down", version: s.update.version || "0.2.0", pct: 48, error: "" };
      break;
    default:
      break;
  }
  mockSnap = s;
  mockListeners.forEach((fn) => fn(s));
  return { ok: true, snapshot: s };
}

// ── 统一 API 导出 ──

export async function getSnapshot(): Promise<AppSnapshot> {
  if (isTauriEnv()) return invoke<AppSnapshot>("get_snapshot");
  if (isMacWebKitEnv()) return macInvoke<AppSnapshot>("get_snapshot");
  return ensureMock();
}

export async function sendCommand(cmd: UiCmd): Promise<CmdReply> {
  if (isTauriEnv()) return invoke<CmdReply>("send_command", { cmd });
  if (isMacWebKitEnv()) return macInvoke<CmdReply>("send_command", { cmd });
  return applyMockCmd(cmd);
}

export async function getInitialMeta(): Promise<InitialMeta> {
  if (isTauriEnv()) {
    const meta = await invoke<InitialMeta>("get_initial_meta");
    return { ...meta, platform: meta.platform ?? "windows" };
  }
  if (isMacWebKitEnv()) {
    const meta = await macInvoke<InitialMeta>("get_initial_meta");
    return { ...meta, platform: meta.platform ?? "macos" };
  }
  const params = new URLSearchParams(window.location.search);
  const theme = params.get("theme");
  const theme_locked = theme === "dark" || theme === "light";
  const dark =
    theme === "dark" ? true : theme === "light" ? false : window.matchMedia("(prefers-color-scheme: dark)").matches;
  return {
    dark,
    theme_locked,
    initial_page: params.get("page"),
    daemon_mode: false,
    platform: mockPlatform(),
  };
}

export async function winMinimize(): Promise<void> {
  if (isTauriEnv()) {
    await invoke("win_minimize");
  } else if (isMacWebKitEnv()) {
    await macInvoke("win_minimize");
  }
}

export async function winClose(): Promise<void> {
  if (isTauriEnv()) {
    await invoke("win_close");
  } else if (isMacWebKitEnv()) {
    await macInvoke("win_close");
  }
}

export async function startWindowDrag(): Promise<void> {
  if (isTauriEnv()) {
    await getCurrentWindow().startDragging();
  } else if (isMacWebKitEnv()) {
    await macInvoke("start_window_drag");
  }
}

export async function hideTray(): Promise<void> {
  if (isTauriEnv()) {
    await invoke("hide_tray");
  } else if (isMacWebKitEnv()) {
    await macInvoke("hide_tray");
  }
}

export async function openSettingsFromTray(): Promise<void> {
  if (isTauriEnv()) {
    await invoke("open_settings_from_tray");
  } else if (isMacWebKitEnv()) {
    await macInvoke("open_settings_from_tray");
  }
}

export async function resizeTray(height: number): Promise<void> {
  if (isTauriEnv()) {
    await invoke("resize_tray", { height });
  } else if (isMacWebKitEnv()) {
    await macInvoke("resize_tray", { height });
  }
}

export async function windowReady(label: "settings" | "tray", height?: number): Promise<void> {
  const safeHeight = height !== undefined && Number.isFinite(height) ? height : null;
  if (isTauriEnv()) {
    await invoke("window_ready", { label, height: safeHeight });
  } else if (isMacWebKitEnv()) {
    await macInvoke("window_ready", { label, height: safeHeight });
  }
}

export async function copyText(text: string, secret = false): Promise<boolean> {
  if (isTauriEnv()) return invoke<boolean>("copy_text", { text, secret });
  if (isMacWebKitEnv()) return macInvoke<boolean>("copy_text", { text, secret });
  try {
    await navigator.clipboard.writeText(text);
    return true;
  } catch {
    return true;
  }
}

export async function syncWindowTheme(dark: boolean): Promise<void> {
  if (isTauriEnv()) {
    await invoke("sync_window_theme", { dark });
  } else if (isMacWebKitEnv()) {
    await macInvoke("sync_window_theme", { dark });
  }
}

export async function onSnapshot(cb: (snap: AppSnapshot) => void): Promise<UnlistenFn> {
  if (isTauriEnv()) return listen<AppSnapshot>("kmlink:snapshot", (ev) => cb(ev.payload));
  if (isMacWebKitEnv()) return macListen<AppSnapshot>("kmlink:snapshot", cb);
  mockListeners.add(cb);
  return () => {
    mockListeners.delete(cb);
  };
}

export async function onThemeChanged(cb: (dark: boolean) => void): Promise<UnlistenFn> {
  if (isTauriEnv()) return listen<boolean>("kmlink:theme", (ev) => cb(ev.payload));
  if (isMacWebKitEnv()) return macListen<boolean>("kmlink:theme", cb);
  return () => {};
}

export async function onTrayOpened(cb: () => void): Promise<UnlistenFn> {
  if (isTauriEnv()) return listen("kmlink:tray-opened", () => cb());
  if (isMacWebKitEnv()) return macListen("kmlink:tray-opened", () => cb());
  return () => {};
}

export async function onSettingsShown(cb: () => void): Promise<UnlistenFn> {
  if (isTauriEnv()) return listen("kmlink:settings-shown", () => cb());
  if (isMacWebKitEnv()) return macListen("kmlink:settings-shown", () => cb());
  return () => {};
}
