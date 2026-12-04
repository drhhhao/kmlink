import { afterEach, describe, expect, it, vi } from "vitest";
import { getSnapshot, onSnapshot, resetMockState, sendCommand } from "../api";
import { allContactSeams, getPauseSummary } from "../geom";

function setMockQuery(search: string): void {
  const fakeWindow = {
    location: { search },
    matchMedia: () => ({ matches: false, addEventListener: () => {}, removeEventListener: () => {} }),
  };
  globalThis.window = fakeWindow as unknown as Window & typeof globalThis;
  resetMockState();
}

describe("multi-PC browser mock & UiCmd handlers", () => {
  const originalWindow = globalThis.window;

  afterEach(() => {
    resetMockState();
    if (originalWindow === undefined) {
      // @ts-expect-error restore node global
      delete globalThis.window;
    } else {
      globalThis.window = originalWindow;
    }
  });

  it("loads ?state=multi and ?os=macos&state=multi with complete multi-PC snapshot fields", async () => {
    setMockQuery("?state=multi");
    const winSnap = await getSnapshot();
    expect(winSnap.supports_multi).toBe(true);
    expect(winSnap.platform).toBeUndefined();
    expect(winSnap.local_id).toBeTruthy();
    expect(winSnap.peers).toHaveLength(3);
    expect(winSnap.connected_count).toBe(2);
    expect(winSnap.peers!.map((p) => p.source)).toEqual(["configured", "discovered", "inbound"]);
    expect(winSnap.canvas?.local_pos).toEqual({ x: 0, y: 0, scale: 1 });
    expect(winSnap.audio_target).toBe(winSnap.local_id);

    setMockQuery("?os=macos&state=multi");
    const macSnap = await getSnapshot();
    expect(macSnap.platform).toBe("macos");
    expect(macSnap.supports_multi).toBe(true);
    expect(macSnap.supports_port_edit).toBe(true);
    expect(macSnap.peers).toHaveLength(3);
    expect(macSnap.connected_count).toBe(2);
    expect(macSnap.logs?.length).toBeGreaterThanOrEqual(3);

    setMockQuery("?state=multi3");
    const snap3 = await getSnapshot();
    expect(snap3.peers).toHaveLength(2);
    expect(snap3.connected_count).toBe(2);

    setMockQuery("?state=legacy");
    const legacy = await getSnapshot();
    expect(legacy.supports_multi).toBeUndefined();
    expect(legacy.peers).toBeUndefined();
    expect(legacy.audio_target).toBeUndefined();
  });

  it("handles add_peer, remove_peer, rename_peer_by_id, set_canvas_node, set_canvas, and set_audio_target", async () => {
    setMockQuery("?state=multi");
    const listener = vi.fn();
    const unlisten = await onSnapshot(listener);

    const init = await getSnapshot();
    const localId = init.local_id!;
    const peer2 = init.peers![0];
    const offlinePeer = init.peers![2];

    // 1. add_peer validation & auto-placement
    expect((await sendCommand({ cmd: "add_peer", addr: "" })).ok).toBe(false);
    expect((await sendCommand({ cmd: "add_peer", addr: "127.0.0.1" })).ok).toBe(false);
    expect((await sendCommand({ cmd: "add_peer", addr: init.local_ips[0] })).ok).toBe(false);
    expect((await sendCommand({ cmd: "add_peer", addr: peer2.config_addr })).ok).toBe(false);

    const added = await sendCommand({ cmd: "add_peer", addr: "192.168.1.201" });
    expect(added.ok).toBe(true);
    expect(added.snapshot!.peers).toHaveLength(4);
    const createdPeer = added.snapshot!.peers![3];
    expect(createdPeer.config_addr).toBe("192.168.1.201");
    expect(createdPeer.source).toBe("configured");
    expect(createdPeer.pos.x).toBeGreaterThanOrEqual(3840);

    // 2. rename_peer_by_id
    expect((await sendCommand({ cmd: "rename_peer_by_id", id: offlinePeer.id, name: "离线改名" })).ok).toBe(false);
    expect((await sendCommand({ cmd: "rename_peer_by_id", id: peer2.id, name: "   " })).ok).toBe(false);
    const renamed = await sendCommand({ cmd: "rename_peer_by_id", id: peer2.id, name: "渲染主机" });
    expect(renamed.ok).toBe(true);
    expect(renamed.snapshot!.peers![0].name).toBe("渲染主机");
    expect(renamed.snapshot!.peer_name).toBe("渲染主机");

    // 3. set_canvas_node & set_canvas
    const moved = await sendCommand({
      cmd: "set_canvas_node",
      id: peer2.id,
      x: 3840,
      y: 120.4,
      scale: 0.75,
    });
    expect(moved.ok).toBe(true);
    expect(moved.snapshot!.peers![0].pos).toEqual({ x: 3840, y: 120, scale: 0.75 });
    expect(moved.snapshot!.canvas!.rev).toBeGreaterThan(init.canvas!.rev);

    const batch = await sendCommand({
      cmd: "set_canvas",
      nodes: {
        [localId]: { x: 0, y: 0, scale: 0.5 },
        [peer2.id]: { x: -2560, y: 0, scale: 1.0 },
      },
    });
    expect(batch.ok).toBe(true);
    expect(batch.snapshot!.canvas!.local_pos).toEqual({ x: 0, y: 0, scale: 0.5 });
    expect(batch.snapshot!.peers![0].pos).toEqual({ x: -2560, y: 0, scale: 1.0 });

    // 4. set_audio_target & set_audio_toggle round-trip
    expect((await sendCommand({ cmd: "set_audio_target", target: "unknown-id" })).ok).toBe(false);
    const audAll = await sendCommand({ cmd: "set_audio_target", target: "all" });
    expect(audAll.ok).toBe(true);
    expect(audAll.snapshot!.audio_target).toBe("all");
    expect(audAll.snapshot!.audio_slot).toBe(3);

    const audPeer = await sendCommand({ cmd: "set_audio_target", target: createdPeer.id });
    expect(audPeer.ok).toBe(true);
    expect(audPeer.snapshot!.audio_target).toBe(createdPeer.id);

    const audOff = await sendCommand({ cmd: "set_audio_toggle", enabled: false });
    expect(audOff.snapshot!.audio_enabled).toBe(false);
    expect(audOff.snapshot!.audio_target).toBe("off");
    expect(audOff.snapshot!.audio_last_target).toBe(createdPeer.id);

    const audOn = await sendCommand({ cmd: "set_audio_toggle", enabled: true });
    expect(audOn.snapshot!.audio_enabled).toBe(true);
    expect(audOn.snapshot!.audio_target).toBe(createdPeer.id);

    // 5. remove_peer resets audio_target if removed peer was selected
    const removed = await sendCommand({ cmd: "remove_peer", id: createdPeer.id, addr: createdPeer.config_addr });
    expect(removed.ok).toBe(true);
    expect(removed.snapshot!.peers).toHaveLength(3);
    expect(removed.snapshot!.audio_target).toBe(localId);

    // 6. Enforces MAX_PEERS = 8 limit
    for (let i = 0; i < 5; i++) {
      const r = await sendCommand({ cmd: "add_peer", addr: `192.168.1.${210 + i}` });
      expect(r.ok).toBe(true);
    }
    const ninth = await sendCommand({ cmd: "add_peer", addr: "192.168.1.250" });
    expect(ninth.ok).toBe(false);

    expect(listener).toHaveBeenCalled();
    unlisten();
  });

  it("handles set_peer_pause, remove_peer -> disconnected_peers, reconnect_peer, forget_disconnected_peer, and paused seams", async () => {
    setMockQuery("?state=multi3");
    const init = await getSnapshot();
    expect(init.peers).toHaveLength(2);
    expect(init.disconnected_peers).toEqual([]);

    const [p2, p3] = init.peers!;

    // 1. Pause single peer p3: partialPaused = true, p2 stays active
    const pausedRes = await sendCommand({ cmd: "set_peer_pause", id: p3.id, paused: true });
    expect(pausedRes.ok).toBe(true);
    const s1 = pausedRes.snapshot!;
    const sum1 = getPauseSummary(s1);
    expect(sum1.partialPaused).toBe(true);
    expect(sum1.effectivePaused).toBe(false);
    expect(sum1.pausedConnCount).toBe(1);
    expect(sum1.activeConnCount).toBe(1);

    // SpacePage seam helper marks p3 <-> local seam as paused while keeping p2 <-> local active
    const seams = allContactSeams([
      {
        id: s1.local_id!,
        x: 0,
        y: 0,
        scale: 1,
        monitors: s1.local_monitors,
        connected: true,
        paused: s1.paused,
      },
      ...s1.peers!.map((p) => ({
        id: p.id,
        x: p.pos.x,
        y: p.pos.y,
        scale: p.pos.scale,
        monitors: p.monitors,
        connected: p.connected,
        paused: Boolean(s1.paused || p.paused),
      })),
    ]);
    const seamP2 = seams.find((sm) => sm.aId === p2.id || sm.bId === p2.id);
    const seamP3 = seams.find((sm) => sm.aId === p3.id || sm.bId === p3.id);
    expect(Boolean(seamP2?.paused)).toBe(false);
    expect(seamP3?.paused).toBe(true);

    // 2. Manually disconnect p3 via remove_peer: moves to disconnected_peers (Option A recovery strip)
    const rmRes = await sendCommand({ cmd: "remove_peer", id: p3.id });
    expect(rmRes.ok).toBe(true);
    expect(rmRes.snapshot!.peers).toHaveLength(1);
    expect(rmRes.snapshot!.disconnected_peers).toHaveLength(1);
    expect(rmRes.snapshot!.disconnected_peers![0].id).toBe(p3.id);
    expect(rmRes.snapshot!.disconnected_peers![0].name).toBe(p3.name);

    // 3. Reconnect p3 from recovery strip: restores peer and clears disconnected_peers
    const reconnRes = await sendCommand({ cmd: "reconnect_peer", id: p3.id });
    expect(reconnRes.ok).toBe(true);
    expect(reconnRes.snapshot!.disconnected_peers).toHaveLength(0);
    expect(reconnRes.snapshot!.peers).toHaveLength(2);
    expect(reconnRes.snapshot!.peers!.find((p) => p.id === p3.id)?.connected).toBe(true);

    // 4. Disconnect again and forget_disconnected_peer: hides from recovery strip
    await sendCommand({ cmd: "remove_peer", id: p3.id });
    const forgetRes = await sendCommand({ cmd: "forget_disconnected_peer", id: p3.id });
    expect(forgetRes.ok).toBe(true);
    expect(forgetRes.snapshot!.disconnected_peers).toHaveLength(0);
  });
});
