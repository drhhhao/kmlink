import { afterEach, describe, expect, it, vi } from "vitest";
import { parsePageStrict } from "../page";
import {
  copyText,
  getInitialMeta,
  getSnapshot,
  isMacWebKitEnv,
  onSettingsShown,
  onSnapshot,
  onThemeChanged,
  onTrayOpened,
  resizeTray,
  sendCommand,
  startWindowDrag,
  windowReady,
} from "../api";
import type { AppSnapshot } from "../../types/kmlink";

interface PostedMessage {
  id: number;
  method: string;
  args: Record<string, unknown>;
}

describe("macOS WKWebView bridge transport", () => {
  const originalWindow = globalThis.window;

  afterEach(() => {
    if (originalWindow === undefined) {
      // @ts-expect-error restore node global
      delete globalThis.window;
    } else {
      globalThis.window = originalWindow;
    }
  });

  it("parses logs page id cleanly", () => {
    expect(parsePageStrict("logs")).toBe("logs");
    expect(parsePageStrict("LOGS")).toBe("logs");
  });

  it("routes requests and push events over window.webkit.messageHandlers.kmlink", async () => {
    const posted: PostedMessage[] = [];
    const fakeWindow: Record<string, unknown> = {
      webkit: {
        messageHandlers: {
          kmlink: {
            postMessage: (msg: PostedMessage) => {
              posted.push(msg);
              const receiver = (fakeWindow as unknown as Window).__KMLINK_MAC__;
              expect(receiver).toBeDefined();
              if (msg.method === "get_initial_meta") {
                receiver!.receiveReply(msg.id, true, {
                  dark: true,
                  theme_locked: false,
                  initial_page: "conn",
                  daemon_mode: true,
                });
              } else if (msg.method === "get_snapshot") {
                receiver!.receiveReply(msg.id, true, { local_name: "MacBook Pro", platform: "macos" });
              } else if (msg.method === "send_command") {
                receiver!.receiveReply(msg.id, true, { ok: true });
              } else if (msg.method === "copy_text") {
                receiver!.receiveReply(msg.id, true, true);
              } else {
                receiver!.receiveReply(msg.id, true, null);
              }
            },
          },
        },
      },
    };
    globalThis.window = fakeWindow as unknown as Window & typeof globalThis;

    expect(isMacWebKitEnv()).toBe(true);

    const meta = await getInitialMeta();
    expect(meta).toEqual({
      dark: true,
      theme_locked: false,
      initial_page: "conn",
      daemon_mode: true,
      platform: "macos",
    });

    const snap = await getSnapshot();
    expect(snap.local_name).toBe("MacBook Pro");

    const cmdReply = await sendCommand({ cmd: "set_smart_modifiers", enabled: false });
    expect(cmdReply.ok).toBe(true);

    expect(await copyText("secret-key", true)).toBe(true);
    await startWindowDrag();
    await resizeTray(310);
    await windowReady("tray", 310);

    expect(posted.map((m) => m.method)).toEqual([
      "get_initial_meta",
      "get_snapshot",
      "send_command",
      "copy_text",
      "start_window_drag",
      "resize_tray",
      "window_ready",
    ]);
    expect(posted[3].args).toEqual({ text: "secret-key", secret: true });
    expect(posted[5].args).toEqual({ height: 310 });
    expect(posted[6].args).toEqual({ label: "tray", height: 310 });

    const snapSpy = vi.fn();
    const themeSpy = vi.fn();
    const traySpy = vi.fn();
    const shownSpy = vi.fn();

    const unSnap = await onSnapshot(snapSpy);
    const unTheme = await onThemeChanged(themeSpy);
    const unTray = await onTrayOpened(traySpy);
    const unShown = await onSettingsShown(shownSpy);

    const receiver = globalThis.window.__KMLINK_MAC__!;
    receiver.receiveEvent("kmlink:snapshot", { local_name: "Studio Mac" } as AppSnapshot);
    receiver.receiveEvent("kmlink:theme", true);
    receiver.receiveEvent("kmlink:tray-opened", null);
    receiver.receiveEvent("kmlink:settings-shown", null);

    expect(snapSpy).toHaveBeenCalledWith({ local_name: "Studio Mac" });
    expect(themeSpy).toHaveBeenCalledWith(true);
    expect(traySpy).toHaveBeenCalledTimes(1);
    expect(shownSpy).toHaveBeenCalledTimes(1);

    unSnap();
    unTheme();
    unTray();
    unShown();

    receiver.receiveEvent("kmlink:theme", false);
    expect(themeSpy).toHaveBeenCalledTimes(1);
  });

  it("rejects promise when macOS bridge replies with error", async () => {
    const fakeWindow: Record<string, unknown> = {
      webkit: {
        messageHandlers: {
          kmlink: {
            postMessage: (msg: PostedMessage) => {
              const receiver = (fakeWindow as unknown as Window).__KMLINK_MAC__;
              receiver!.receiveReply(msg.id, false, null, "boom");
            },
          },
        },
      },
    };
    globalThis.window = fakeWindow as unknown as Window & typeof globalThis;

    await expect(sendCommand({ cmd: "get_snapshot" })).rejects.toThrow("boom");
  });

  it("forwards all multi-PC UiCmd variants and parses multi-PC AppSnapshot over Mac WebKit bridge", async () => {
    const posted: PostedMessage[] = [];
    const multiSnapPayload = {
      local_id: "mac0000000000001",
      local_name: "MacBook Pro",
      platform: "macos",
      supports_multi: true,
      connected_count: 2,
      canvas: { rev: 7, local_pos: { x: 0, y: 0, scale: 1.0 } },
      audio_target: "all",
      audio_last_target: "all",
      peers: [
        {
          id: "win0000000000002",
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
      ],
    };

    const fakeWindow: Record<string, unknown> = {
      webkit: {
        messageHandlers: {
          kmlink: {
            postMessage: (msg: PostedMessage) => {
              posted.push(msg);
              const receiver = (fakeWindow as unknown as Window).__KMLINK_MAC__;
              if (msg.method === "get_snapshot") {
                receiver!.receiveReply(msg.id, true, multiSnapPayload);
              } else {
                receiver!.receiveReply(msg.id, true, { ok: true, snapshot: multiSnapPayload });
              }
            },
          },
        },
      },
    };
    globalThis.window = fakeWindow as unknown as Window & typeof globalThis;

    const snap = await getSnapshot();
    expect(snap.supports_multi).toBe(true);
    expect(snap.local_id).toBe("mac0000000000001");
    expect(snap.canvas?.rev).toBe(7);
    expect(snap.peers).toHaveLength(1);
    expect(snap.audio_target).toBe("all");

    await sendCommand({ cmd: "add_peer", addr: "192.168.1.130" });
    await sendCommand({ cmd: "remove_peer", id: "win0000000000002", addr: "192.168.1.104" });
    await sendCommand({ cmd: "rename_peer_by_id", id: "win0000000000002", name: "主力机" });
    await sendCommand({ cmd: "set_canvas_node", id: "win0000000000002", x: 1512, y: 120, scale: 0.5 });
    await sendCommand({
      cmd: "set_canvas",
      nodes: {
        mac0000000000001: { x: 0, y: 0, scale: 1.0 },
        win0000000000002: { x: 1512, y: 0, scale: 0.5 },
      },
    });
    await sendCommand({ cmd: "set_audio_target", target: "all" });

    const sentCmds = posted.filter((m) => m.method === "send_command").map((m) => m.args.cmd);
    expect(sentCmds).toEqual([
      { cmd: "add_peer", addr: "192.168.1.130" },
      { cmd: "remove_peer", id: "win0000000000002", addr: "192.168.1.104" },
      { cmd: "rename_peer_by_id", id: "win0000000000002", name: "主力机" },
      { cmd: "set_canvas_node", id: "win0000000000002", x: 1512, y: 120, scale: 0.5 },
      {
        cmd: "set_canvas",
        nodes: {
          mac0000000000001: { x: 0, y: 0, scale: 1.0 },
          win0000000000002: { x: 1512, y: 0, scale: 0.5 },
        },
      },
      { cmd: "set_audio_target", target: "all" },
    ]);
  });
});
