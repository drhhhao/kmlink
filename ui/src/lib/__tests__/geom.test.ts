import { describe, expect, it } from "vitest";
import {
  SCALE_MAX,
  SCALE_MIN,
  SEAM_TOL,
  allContactSeams,
  buildAudioTargetInfo,
  clampOffset,
  cleanName,
  contactSegments,
  describeNodeAdjacency,
  deskBounds,
  fitCanvasView,
  fitView,
  formatScale,
  getConnectedCount,
  getLocalPos,
  makeAudioSelectCmd,
  monitorKey,
  nodeBounds,
  normalizePeers,
  peerPosFromLayout,
  rectsOverlap,
  reflowCanvasForMonitorChange,
  resText,
  rescaleCanvasNode,
  shortKey,
  snapNodeToNeighbors,
  snapPeer,
  statusText,
  stepScale,
  type CanvasNode,
} from "../geom";
import { domEventToVk, hotkeyName, hotkeyOk } from "../hotkey";
import { parsePageStrict, resolveInitialPage } from "../page";
import type { AppSnapshot, MonitorInfo } from "../../types/kmlink";

const mon = (l: number, t: number, r: number, b: number, dpi: number | null = 96, primary = true): MonitorInfo => ({
  l,
  t,
  r,
  b,
  dpi,
  primary,
});

describe("geom helpers", () => {
  it("formats scale in legacy 2-decimal format (1.00)", () => {
    expect(formatScale(1)).toBe("1.00");
    expect(formatScale(0.95)).toBe("0.95");
    expect(formatScale(1.25)).toBe("1.25");
    expect(formatScale(NaN)).toBe("1.00");
    expect(formatScale(0.01)).toBe("1.00");
    expect(formatScale(99)).toBe("4.00");
  });

  it("steps scale in 0.05 increments clamped to [0.25, 4.00]", () => {
    expect(stepScale(1.0, 1)).toBe(1.05);
    expect(stepScale(1.0, -1)).toBe(0.95);
    expect(stepScale(SCALE_MIN, -1)).toBe(SCALE_MIN);
    expect(stepScale(SCALE_MAX, 1)).toBe(SCALE_MAX);
  });

  it("snaps peer monitor to closest side and clamps offset", () => {
    const me = deskBounds([mon(0, 0, 3840, 2160)]);
    expect(snapPeer(me, 2560, 1600, -2600, 416)).toEqual({ side: "left", offset: 416 });
    expect(snapPeer(me, 2560, 1600, 3900, 0)).toEqual({ side: "right", offset: 0 });
    expect(snapPeer(me, 2560, 1600, 500, -1800)).toEqual({ side: "top", offset: 500 });
    expect(snapPeer(me, 2560, 1600, 500, 2300)).toEqual({ side: "bottom", offset: 500 });
    // extreme offset clamped so at least 1px overlaps
    expect(clampOffset(me, "left", 2560, 1600, 99999)).toBe(2159);
    expect(clampOffset(me, "left", 2560, 1600, -99999)).toBe(-1599);
  });

  it("computes contact seam segments for vertical and horizontal layouts", () => {
    const mine = [mon(0, 0, 3840, 2160)];
    const peer = [mon(0, 0, 2560, 1600)];
    const meB = deskBounds(mine);
    const pB = deskBounds(peer);

    const posLeft = peerPosFromLayout(meB, pB, { side: "left", offset: 416, scale: 1.0 });
    const seamL = contactSegments(mine, peer, posLeft.l, posLeft.t, 1.0, "left");
    expect(seamL.vertical).toBe(true);
    expect(seamL.line).toBe(0);
    expect(seamL.segments).toEqual([[416, 2016]]);

    const posTop = peerPosFromLayout(meB, pB, { side: "top", offset: 200, scale: 1.0 });
    const seamT = contactSegments(mine, peer, posTop.l, posTop.t, 1.0, "top");
    expect(seamT.vertical).toBe(false);
    expect(seamT.line).toBe(0);
    expect(seamT.segments).toEqual([[200, 2760]]);
  });

  it("fits dual screens within arena bounds", () => {
    const me = deskBounds([mon(0, 0, 3840, 2160)]);
    const v = fitView(me, -2560, 416, 2560, 1600, 540, 240);
    expect(v.k).toBeGreaterThan(0);
    expect(v.ox + -2560 * v.k).toBeGreaterThanOrEqual(0);
    expect(v.ox + 3840 * v.k).toBeLessThanOrEqual(540.01);
  });

  it("formats status text, resolution, shortKey, and cleans names", () => {
    expect(statusText("left", 416)).toBe("在本机左侧 · 下移 416 px");
    expect(statusText("right", 0)).toBe("在本机右侧 · 对齐");
    expect(statusText("top", -120)).toBe("在本机上方 · 左移 120 px");
    expect(resText(mon(0, 0, 3840, 2160, 144))).toBe("3840×2160 · 150%");
    expect(resText(mon(0, 0, 2560, 1600, 144), true)).toBe("2560×1600 · 上次记录");
    expect(shortKey("982e024100000000000000000000000000000000000000000000000002895a8b")).toBe("982e0241…2895a8b");
    expect(cleanName("  工位电脑 ")).toBe("工位电脑");
    expect(cleanName("   ")).toBeNull();
    expect(cleanName("a".repeat(17))).toBeNull();
    expect(cleanName("bad\nname")).toBeNull();
  });
});

describe("hotkey validation", () => {
  it("accepts only function keys matching backend rules", () => {
    expect(hotkeyOk(0x91)).toBe(true);
    expect(hotkeyOk(0x13)).toBe(true);
    expect(hotkeyOk(0x2d)).toBe(true);
    expect(hotkeyOk(0x90)).toBe(true);
    expect(hotkeyOk(0x70)).toBe(true);
    expect(hotkeyOk(0x87)).toBe(true);
    expect(hotkeyOk(0x41)).toBe(false);

    expect(domEventToVk("ScrollLock")).toBe(0x91);
    expect(domEventToVk("Pause")).toBe(0x13);
    expect(domEventToVk("Insert")).toBe(0x2d);
    expect(domEventToVk("NumLock")).toBe(0x90);
    expect(domEventToVk("F12")).toBe(0x7b);
    expect(domEventToVk("KeyA", 0x41)).toBeNull();
    expect(hotkeyName(0x91)).toBe("Scroll Lock");
    expect(hotkeyName(0x7b)).toBe("F12");
  });
});

describe("initial page resolution", () => {
  const firstRunSnap = { connected: false, via_usb: false, peer_config: "" };

  it("parses explicit page names and legacy aliases strictly", () => {
    expect(parsePageStrict("space")).toBe("space");
    expect(parsePageStrict("mouse")).toBe("space");
    expect(parsePageStrict("share")).toBe("share");
    expect(parsePageStrict("kbd")).toBe("share");
    expect(parsePageStrict("audio")).toBe("share");
    expect(parsePageStrict("clip")).toBe("share");
    expect(parsePageStrict("CONN")).toBe("conn");
    expect(parsePageStrict(" general ")).toBe("general");
    expect(parsePageStrict("")).toBeNull();
    expect(parsePageStrict("   ")).toBeNull();
    expect(parsePageStrict("unknown")).toBeNull();
    expect(parsePageStrict(null)).toBeNull();
  });

  it("defaults to conn on first run when neither ?page= nor meta.initial_page is provided", () => {
    expect(resolveInitialPage(null, null, firstRunSnap)).toBe("conn");
    expect(resolveInitialPage("", "  ", { connected: false, via_usb: false, peer_config: "   " })).toBe("conn");
    expect(resolveInitialPage("invalid", null, firstRunSnap)).toBe("conn");
  });

  it("stays on space when connected, via USB, or peer_config is already set", () => {
    expect(resolveInitialPage(null, null, { connected: true, via_usb: false, peer_config: "" })).toBe("space");
    expect(resolveInitialPage(null, null, { connected: false, via_usb: true, peer_config: "" })).toBe("space");
    expect(resolveInitialPage(null, null, { connected: false, via_usb: false, peer_config: "192.168.1.118" })).toBe(
      "space"
    );
  });

  it("respects explicit ?page= or meta.initial_page even on first run", () => {
    expect(resolveInitialPage("space", null, firstRunSnap)).toBe("space");
    expect(resolveInitialPage(null, "space", firstRunSnap)).toBe("space");
    expect(resolveInitialPage(null, "mouse", firstRunSnap)).toBe("space");
    expect(resolveInitialPage(null, "general", firstRunSnap)).toBe("general");
    expect(resolveInitialPage("share", "general", firstRunSnap)).toBe("share");
  });
});

describe("multi-PC 2D canvas geometry", () => {
  const mkNode = (
    id: string,
    x: number,
    y: number,
    w = 1920,
    h = 1080,
    scale = 1.0,
    connected = true,
    num = 1,
    name = id
  ): CanvasNode => ({
    id,
    x,
    y,
    scale,
    monitors: [mon(0, 0, w, h)],
    connected,
    num,
    name,
  });

  it("fitCanvasView matches fitView for 2 nodes and fits 3..9 nodes within arena", () => {
    const a = mkNode("a", 0, 0, 3840, 2160, 1.0, true, 1);
    const b = mkNode("b", -2560, 416, 2560, 1600, 1.0, true, 2);
    const v2 = fitCanvasView([a, b], 540, 240, 34, 20);
    const legacy = fitView(deskBounds(a.monitors), -2560, 416, 2560, 1600, 540, 240, 34, 20);
    expect(v2.k).toBeCloseTo(legacy.k, 8);
    expect(v2.ox).toBeCloseTo(legacy.ox, 8);
    expect(v2.oy).toBeCloseTo(legacy.oy, 8);

    // 3x3 grid (9 machines) fits completely inside viewport padding
    const grid: CanvasNode[] = [];
    let idx = 1;
    for (let row = 0; row < 3; row++) {
      for (let col = 0; col < 3; col++) {
        grid.push(mkNode(`n${idx}`, col * 1920, row * 1080, 1920, 1080, 1.0, true, idx));
        idx++;
      }
    }
    const v9 = fitCanvasView(grid, 640, 360, 24, 18);
    expect(v9.k).toBeGreaterThan(0);
    for (const n of grid) {
      const nb = nodeBounds(n);
      expect(v9.ox + nb.l * v9.k).toBeGreaterThanOrEqual(23.9);
      expect(v9.ox + nb.r * v9.k).toBeLessThanOrEqual(640 - 23.9);
      expect(v9.oy + nb.t * v9.k).toBeGreaterThanOrEqual(17.9);
      expect(v9.oy + nb.b * v9.k).toBeLessThanOrEqual(360 - 17.9);
    }

    // Empty list gracefully returns centered unity view
    expect(fitCanvasView([], 500, 300)).toEqual({ k: 1, ox: 250, oy: 150 });
  });

  it("snapNodeToNeighbors magnet-snaps to nearest neighbor and prevents overlap with all machines", () => {
    const a = mkNode("a", 0, 0, 1920, 1080, 1.0, true, 1);
    const b = mkNode("b", 1920, 0, 1920, 1080, 1.0, true, 2);
    const moving = { monitors: [mon(0, 0, 1920, 1080)], scale: 1.0 };

    // Near right side of B -> snaps flush to B's right (x = 3840) and aligns top (y = 0)
    const snapRight = snapNodeToNeighbors(moving, [a, b], 3870, 20);
    expect(snapRight).toMatchObject({ x: 3840, y: 0, anchorId: "b", side: "right", offset: 0 });

    // Dragging C right on top of occupied B (1920, 0) must NEVER overlap A or B
    const snapBlocked = snapNodeToNeighbors(moving, [a, b], 1950, 120, { alignTol: 0 });
    const cRect = { l: snapBlocked.x, t: snapBlocked.y, r: snapBlocked.x + 1920, b: snapBlocked.y + 1080 };
    expect(rectsOverlap(cRect, nodeBounds(a), 0.5)).toBe(false);
    expect(rectsOverlap(cRect, nodeBounds(b), 0.5)).toBe(false);

    // Surrounded cross topology: A in center, 4 neighbors around it -> 6th node snaps outside without overlap
    const surround = [
      a,
      mkNode("r", 1920, 0, 1920, 1080),
      mkNode("l", -1920, 0, 1920, 1080),
      mkNode("t", 0, -1080, 1920, 1080),
      mkNode("bt", 0, 1080, 1920, 1080),
    ];
    const snapCorner = snapNodeToNeighbors(moving, surround, 1800, 950);
    const cornerRect = { l: snapCorner.x, t: snapCorner.y, r: snapCorner.x + 1920, b: snapCorner.y + 1080 };
    for (const other of surround) {
      expect(rectsOverlap(cornerRect, nodeBounds(other), 0.5)).toBe(false);
    }
    // Should land cleanly in bottom-right corner (1920, 1080)
    expect(snapCorner.x).toBe(1920);
    expect(snapCorner.y).toBe(1080);

    // Fractional scale (1512 * 1.05 = 1587.6) produces integer coords with zero overlap and gap <= SEAM_TOL
    const macMoving = { monitors: [mon(0, 0, 1512, 982)], scale: 1.05 };
    const snapFrac = snapNodeToNeighbors(macMoving, [a], -1600, 0);
    expect(Number.isInteger(snapFrac.x)).toBe(true);
    expect(Number.isInteger(snapFrac.y)).toBe(true);
    const macBounds = nodeBounds({ ...macMoving, x: snapFrac.x, y: snapFrac.y });
    expect(rectsOverlap(macBounds, nodeBounds(a), 0.5)).toBe(false);
    expect(Math.abs(macBounds.r - nodeBounds(a).l)).toBeLessThanOrEqual(SEAM_TOL);
  });

  it("allContactSeams detects all pairwise seams, respects multi-monitor gaps, and tracks live status", () => {
    // 3-node row: B (-1920..0) — A (0..1920) — C (1920..3840) + offline D above A
    const a = mkNode("a", 0, 0, 1920, 1080, 1.0, true, 1, "本机");
    const b = mkNode("b", -1920, 0, 1920, 1080, 1.0, true, 2, "左侧机");
    const c = mkNode("c", 1920, 200, 1920, 1080, 1.0, true, 3, "右侧机");
    const d = mkNode("d", 0, -1080, 1920, 1080, 1.0, false, 4, "离线机");

    const seams = allContactSeams([a, b, c, d]);
    expect(seams).toHaveLength(3);

    const ab = seams.find((s) => s.aId === "a" && s.bId === "b");
    expect(ab).toEqual({ aId: "a", bId: "b", vertical: true, line: 0, segments: [[0, 1080]], live: true });

    const ac = seams.find((s) => s.aId === "a" && s.bId === "c");
    expect(ac).toEqual({ aId: "a", bId: "c", vertical: true, line: 1920, segments: [[200, 1080]], live: true });

    const ad = seams.find((s) => s.aId === "a" && s.bId === "d");
    expect(ad).toEqual({ aId: "a", bId: "d", vertical: false, line: 0, segments: [[0, 1920]], live: false });

    // 2x2 grid produces 4 pairwise seams (2 vertical + 2 horizontal)
    const grid4 = [
      mkNode("n1", 0, 0, 1920, 1080),
      mkNode("n2", 1920, 0, 1920, 1080),
      mkNode("n3", 0, 1080, 1920, 1080),
      mkNode("n4", 1920, 1080, 1920, 1080),
    ];
    const gridSeams = allContactSeams(grid4);
    expect(gridSeams).toHaveLength(4);
    expect(gridSeams.filter((s) => s.vertical)).toHaveLength(2);
    expect(gridSeams.filter((s) => !s.vertical)).toHaveLength(2);

    // L-shaped multi-monitor machine: only touching right monitor creates seam
    const lShape: CanvasNode = {
      id: "l",
      x: 0,
      y: 0,
      scale: 1,
      monitors: [mon(0, 0, 1920, 1080), mon(1920, 0, 3840, 540)],
      connected: true,
    };
    const rightPeer = mkNode("r", 3840, 0, 1920, 1080);
    const lSeams = allContactSeams([lShape, rightPeer]);
    expect(lSeams).toHaveLength(1);
    expect(lSeams[0].segments).toEqual([[0, 540]]);
  });

  it("rescaleCanvasNode preserves flush contact and zero overlap for peers and local node", () => {
    const local = mkNode("local", 0, 0, 3840, 2160, 1.0, true, 1);
    const leftPeer = mkNode("p1", -2560, 280, 2560, 1600, 1.0, true, 2);
    const rightPeer = mkNode("p2", 3840, 0, 1920, 1080, 1.0, true, 3);

    // Grow leftPeer to 1.25 -> its right edge stays flush at x = 0 (no overlap into local)
    const afterPeerScale = rescaleCanvasNode([local, leftPeer, rightPeer], "p1", 1.25, "local");
    expect(afterPeerScale.p1.scale).toBe(1.25);
    expect(afterPeerScale.p1.x).toBe(-3200);

    // Shrink local to 0.5 -> peers re-attach cleanly without overlap or detachment
    const afterLocalScale = rescaleCanvasNode([local, leftPeer, rightPeer], "local", 0.5, "local");
    expect(afterLocalScale.local.scale).toBe(0.5);
    const scaledNodes = [
      { ...local, ...afterLocalScale.local },
      { ...leftPeer, ...afterLocalScale.p1 },
      { ...rightPeer, ...afterLocalScale.p2 },
    ];
    expect(rectsOverlap(nodeBounds(scaledNodes[0]), nodeBounds(scaledNodes[1]), 0.5)).toBe(false);
    expect(rectsOverlap(nodeBounds(scaledNodes[0]), nodeBounds(scaledNodes[2]), 0.5)).toBe(false);
    expect(allContactSeams(scaledNodes)).toHaveLength(2);
  });

  it("rescaleCanvasNode reflows downstream peers when scaling a middle node in a 3+ node chain", () => {
    // Chain: A[0..1920] — B[1920..3840] — C[3840..5760] — D[5760..7680]
    const a = mkNode("a", 0, 0, 1920, 1080, 1.0, true, 1);
    const b = mkNode("b", 1920, 0, 1920, 1080, 1.0, true, 2);
    const c = mkNode("c", 3840, 0, 1920, 1080, 1.0, true, 3);
    const d = mkNode("d", 5760, 0, 1920, 1080, 1.0, true, 4);

    // Growing middle peer B (1.0 -> 1.05, width 1920 -> 2016) must keep B at (1920, 0) and push C & D right
    const grown = rescaleCanvasNode([a, b, c, d], "b", 1.05, "a");
    expect(grown.a).toEqual({ x: 0, y: 0, scale: 1.0 });
    expect(grown.b).toEqual({ x: 1920, y: 0, scale: 1.05 });
    expect(grown.c).toEqual({ x: 3936, y: 0, scale: 1.0 });
    expect(grown.d).toEqual({ x: 5856, y: 0, scale: 1.0 });
    const grownNodes = [a, b, c, d].map((n) => ({ ...n, ...grown[n.id] }));
    for (let i = 0; i < grownNodes.length; i++) {
      for (let j = i + 1; j < grownNodes.length; j++) {
        expect(rectsOverlap(nodeBounds(grownNodes[i]), nodeBounds(grownNodes[j]), 0.5)).toBe(false);
      }
    }
    expect(allContactSeams(grownNodes)).toHaveLength(3);

    // Shrinking middle peer B (1.0 -> 0.95, width 1920 -> 1824) keeps B flush to A and pulls C & D left
    const shrunk = rescaleCanvasNode([a, b, c, d], "b", 0.95, "a");
    expect(shrunk.a).toEqual({ x: 0, y: 0, scale: 1.0 });
    expect(shrunk.b).toEqual({ x: 1920, y: 0, scale: 0.95 });
    expect(shrunk.c).toEqual({ x: 3744, y: 0, scale: 1.0 });
    expect(shrunk.d).toEqual({ x: 5664, y: 0, scale: 1.0 });
    const shrunkNodes = [a, b, c, d].map((n) => ({ ...n, ...shrunk[n.id] }));
    expect(allContactSeams(shrunkNodes)).toHaveLength(3);

    // Left-side chain: C[-3840..-1920] — B[-1920..0] — A[0..1920]
    const lc = mkNode("c", -3840, 0, 1920, 1080, 1.0, true, 3);
    const lb = mkNode("b", -1920, 0, 1920, 1080, 1.0, true, 2);
    const leftGrown = rescaleCanvasNode([a, lb, lc], "b", 1.05, "a");
    expect(leftGrown.a).toEqual({ x: 0, y: 0, scale: 1.0 });
    expect(leftGrown.b).toEqual({ x: -2016, y: 0, scale: 1.05 });
    expect(leftGrown.c).toEqual({ x: -3936, y: 0, scale: 1.0 });
    expect(allContactSeams([a, lb, lc].map((n) => ({ ...n, ...leftGrown[n.id] })))).toHaveLength(2);
  });

  it("describeNodeAdjacency summarizes 2-PC, chained peer, multi-neighbor, and detached states", () => {
    const a = mkNode("a", 0, 0, 1920, 1080, 1.0, true, 1, "工位电脑");
    const b = mkNode("b", 1920, 0, 1920, 1080, 1.0, true, 2, "机械革命");
    const c = mkNode("c", 3840, 0, 1920, 1080, 1.0, true, 3, "MacBook");
    const d = mkNode("d", 9000, 9000, 1920, 1080, 1.0, true, 4, "远端");

    const seams = allContactSeams([a, b, c, d]);
    expect(describeNodeAdjacency("c", [a, b, c, d], "a", seams)).toBe("在 02 右侧 · 对齐");
    expect(describeNodeAdjacency("b", [a, b, c, d], "a", seams)).toBe("邻接 01、03");
    expect(describeNodeAdjacency("d", [a, b, c, d], "a", seams)).toBe("未贴合 · 拖动靠近屏幕");
  });

  it("buildAudioTargetInfo switches cleanly between legacy 2-PC, 3-PC segmented, and 4+ PC pills", () => {
    const baseSnap: AppSnapshot = {
      daemon_running: true,
      app_version: "0.1.5",
      connected: true,
      paused: false,
      via_usb: false,
      peer_name: "机械革命",
      peer_addr: "192.168.1.118:47900",
      peer_app: "0.1.5",
      peer_upd: true,
      last_error: "",
      kbd_out: false,
      local_name: "工位电脑",
      local_ips: ["192.168.1.104"],
      port: 47900,
      me_one: true,
      local_num: 1,
      peer_num: 2,
      peer_config: "192.168.1.118",
      key: "a".repeat(64),
      local_monitors: [mon(0, 0, 3840, 2160)],
      peer_monitors: [mon(0, 0, 2560, 1600)],
      peer_known: true,
      layout: { side: "left", offset: 0, scale: 1 },
      share_mouse: true,
      share_keyboard: true,
      mouse_speed: 1,
      kbd_follow: true,
      audio_enabled: true,
      audio_slot: 2,
      audio_last_slot: 2,
      audio_hint: "全在 2 号放",
      audio_volume: 0.8,
      clip_enabled: true,
      clip_files: true,
      clip_notify: true,
      clip_images: true,
      autostart: true,
      hotkey_vk: 0x91,
      hotkey_label: "Scroll Lock",
      update: { state: "latest", version: "", pct: 0, error: "" },
    };

    // Legacy 2-PC
    expect(normalizePeers(baseSnap)).toHaveLength(1);
    const legacyInfo = buildAudioTargetInfo(baseSnap);
    expect(legacyInfo.useTargetCmd).toBe(false);
    expect(legacyInfo.usePills).toBe(false);
    expect(legacyInfo.shareOptions.map((o) => o.label)).toEqual(["1 号", "2 号", "两台"]);
    expect(legacyInfo.selectedValue).toBe("2");
    expect(makeAudioSelectCmd(baseSnap, "3")).toEqual({ cmd: "set_audio_slot", slot: 3 });

    // Legacy v0.1.5 daemon bridged through new Tauri serde(default) fields
    const tauriLegacySnap: AppSnapshot = {
      ...baseSnap,
      local_monitors: [mon(-1920, 0, 0, 1080, 96, false), mon(0, 0, 1920, 1080, 96, true)],
      local_id: "",
      connected_count: 0,
      supports_multi: false,
      canvas: { rev: 0, local_pos: { x: 0, y: 0, scale: 1.0 } },
      peers: [],
      audio_target: "",
      audio_last_target: "",
    };
    expect(getConnectedCount(tauriLegacySnap)).toBe(1);
    expect(getLocalPos(tauriLegacySnap)).toEqual({ x: -1920, y: 0, scale: 1.0 });
    expect(normalizePeers(tauriLegacySnap)).toHaveLength(1);
    expect(buildAudioTargetInfo(tauriLegacySnap).useTargetCmd).toBe(false);
    expect(makeAudioSelectCmd(tauriLegacySnap, "2")).toEqual({ cmd: "set_audio_slot", slot: 2 });

    // 3 machines (4 options -> segmented)
    const mkPeer = (id: string, num: number) => ({
      id,
      num,
      name: `PC-${num}`,
      config_addr: `192.168.1.10${num}`,
      addr: `192.168.1.10${num}:47900`,
      connected: true,
      via_usb: false,
      source: "configured" as const,
      app_version: "0.2.0",
      caps: 63,
      supports_multi: true,
      supports_upd: true,
      monitors: [mon(0, 0, 1920, 1080)],
      monitors_known: true,
      pos: { x: num * 1920, y: 0, scale: 1 },
      driving: false,
      driven_by: false,
      kbd_out: false,
      last_error: "",
    });
    const snap3: AppSnapshot = {
      ...baseSnap,
      local_id: "id1",
      supports_multi: true,
      connected_count: 2,
      peers: [mkPeer("id2", 2), mkPeer("id3", 3)],
      audio_target: "id3",
      audio_last_target: "id3",
    };
    const info3 = buildAudioTargetInfo(snap3);
    expect(info3.useTargetCmd).toBe(true);
    expect(info3.usePills).toBe(false);
    expect(info3.shareOptions.map((o) => o.label)).toEqual(["01", "02", "03", "全部"]);
    expect(info3.selectedValue).toBe("id3");
    expect(makeAudioSelectCmd(snap3, "all")).toEqual({ cmd: "set_audio_target", target: "all" });

    // 4 machines (5 options -> compact wrap pills)
    const snap4: AppSnapshot = {
      ...snap3,
      connected_count: 3,
      peers: [mkPeer("id2", 2), mkPeer("id3", 3), mkPeer("id4", 4)],
      audio_target: "all",
      audio_last_target: "all",
    };
    const info4 = buildAudioTargetInfo(snap4);
    expect(info4.usePills).toBe(true);
    expect(info4.shareOptions.map((o) => o.label)).toEqual(["01", "02", "03", "04", "全部"]);
    expect(info4.rowHint).toBe("全部播放");
    expect(info4.tileSub).toBe("全部放");
  });

  it("reflowCanvasForMonitorChange keeps neighbors snapped on shield and avoids overlap on restore", () => {
    const m4k = mon(-546, -2160, 3294, 0, 144, false);
    const mLap = mon(0, 0, 2560, 1600, 192, true);
    expect(monitorKey(m4k)).toBe("-546,-2160,3294,0");

    // 屏蔽前：GEJUNJIE（含虚空 4K 屏，宽 3840、高 3760）位于 (0, 0)，Mac mini 贴靠右侧 (3840, 0)
    const winNode: CanvasNode = { id: "win", x: 0, y: 0, scale: 1, monitors: [m4k, mLap], connected: true, num: 1 };
    const macNode = mkNode("mac", 3840, 0, 1920, 1080, 1, true, 2);

    // 屏蔽 4K 屏后：GEJUNJIE 缩为 2560×1600，Mac mini 必须自动贴回右沿 (2560, 0) 不产生断缝
    const afterHide = reflowCanvasForMonitorChange([winNode, macNode], "win", [mLap], "win");
    expect(afterHide.win).toEqual({ x: 0, y: 0, scale: 1 });
    expect(afterHide.mac).toEqual({ x: 2560, y: 0, scale: 1 });
    const hiddenNodes: CanvasNode[] = [
      { ...winNode, monitors: [mLap], ...afterHide.win },
      { ...macNode, ...afterHide.mac },
    ];
    expect(allContactSeams(hiddenNodes)).toHaveLength(1);

    // 把 Mac mini 放到笔记本正上方 (320, -1080)，随后恢复 4K 屏：两机绝不重叠且保持贴合
    const winAbove: CanvasNode = { id: "win", x: 0, y: 0, scale: 1, monitors: [mLap], connected: true, num: 1 };
    const macAbove = mkNode("mac", 320, -1080, 1920, 1080, 1, true, 2);
    const afterRestore = reflowCanvasForMonitorChange([winAbove, macAbove], "win", [m4k, mLap], "win");
    const restoredNodes: CanvasNode[] = [
      { ...winAbove, monitors: [m4k, mLap], ...afterRestore.win },
      { ...macAbove, ...afterRestore.mac },
    ];
    expect(rectsOverlap(nodeBounds(restoredNodes[0]), nodeBounds(restoredNodes[1]), 0.5)).toBe(false);
    expect(allContactSeams(restoredNodes)).toHaveLength(1);
  });
});
