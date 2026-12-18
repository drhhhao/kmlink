import React, { useCallback, useEffect, useLayoutEffect, useRef, useState } from "react";
import type { AppSnapshot, InitialMeta, UiCmd } from "../types/kmlink";
import {
  getInitialMeta,
  getSnapshot,
  hideTray,
  onSnapshot,
  onThemeChanged,
  onTrayOpened,
  openSettingsFromTray,
  resizeTray,
  sendCommand,
  syncWindowTheme,
  windowReady,
} from "../lib/api";
import { ArchPillGroup, ArchSegmented } from "./Controls";
import { buildAudioTargetInfo, getPauseSummary, makeAudioSelectCmd } from "../lib/geom";
import {
  AudioIcon,
  ChevronRightIcon,
  ClipIcon,
  KbdIcon,
  MouseIcon,
  PauseIcon,
  PlayIcon,
  PowerIcon,
  RefreshIcon,
  UsbIcon,
} from "../lib/icons";

export const TrayApp: React.FC = () => {
  const [snap, setSnap] = useState<AppSnapshot | null>(null);
  const [metaReady, setMetaReady] = useState(false);
  const [openSeq, setOpenSeq] = useState(0);
  const shellRef = useRef<HTMLDivElement>(null);
  const themeLockedRef = useRef(true);
  const readySentRef = useRef(false);

  useEffect(() => {
    let alive = true;
    const applyDark = (dark: boolean) => {
      const root = document.documentElement;
      root.classList.add("no-trans");
      root.classList.toggle("dark", dark);
      void root.offsetHeight;
      root.classList.remove("no-trans");
    };

    const metaP = getInitialMeta().catch(
      (): InitialMeta => ({
        dark: window.matchMedia("(prefers-color-scheme: dark)").matches,
        theme_locked: false,
        initial_page: null,
        daemon_mode: false,
        platform: "windows",
      })
    );
    const snapP = getSnapshot().catch(() => null);

    void Promise.all([metaP, snapP]).then(([meta, s]) => {
      if (!alive) return;
      const plat = meta.platform ?? s?.platform ?? "windows";
      document.documentElement.classList.toggle("os-macos", plat === "macos");
      themeLockedRef.current = meta.theme_locked;
      applyDark(meta.dark);
      if (s) setSnap((prev) => prev ?? s);
      setMetaReady(true);
    });

    const mql = window.matchMedia("(prefers-color-scheme: dark)");
    const onMql = (e: MediaQueryListEvent) => {
      if (!themeLockedRef.current) {
        applyDark(e.matches);
        void syncWindowTheme(e.matches);
      }
    };
    mql.addEventListener("change", onMql);

    const onKey = (e: KeyboardEvent) => {
      if (e.key === "Escape") {
        e.preventDefault();
        void hideTray();
      }
    };
    window.addEventListener("keydown", onKey);

    let unSnap: (() => void) | undefined;
    let unTheme: (() => void) | undefined;
    let unOpen: (() => void) | undefined;
    void onSnapshot((s) => {
      if (alive) setSnap(s);
    }).then((u) => {
      if (!alive) u();
      else unSnap = u;
    });
    void onThemeChanged((dark) => {
      if (alive) applyDark(dark);
    }).then((u) => {
      if (!alive) u();
      else unTheme = u;
    });
    void onTrayOpened(() => {
      if (alive) setOpenSeq((n) => n + 1);
    }).then((u) => {
      if (!alive) u();
      else unOpen = u;
    });

    return () => {
      alive = false;
      mql.removeEventListener("change", onMql);
      window.removeEventListener("keydown", onKey);
      unSnap?.();
      unTheme?.();
      unOpen?.();
    };
  }, []);

  const hasSnap = snap !== null;
  useLayoutEffect(() => {
    if (!hasSnap || !metaReady) return;
    const el = shellRef.current;
    if (!el) return;
    const measure = () => Math.ceil(el.offsetHeight);
    let readyTimer: number | undefined;
    const sync = () => {
      const h = measure();
      if (h > 100 && readySentRef.current) {
        void resizeTray(h);
      }
    };
    if (!readySentRef.current) {
      const h0 = measure();
      readyTimer = window.setTimeout(() => {
        if (readySentRef.current) return;
        readySentRef.current = true;
        const h = measure();
        const best = h > 100 ? h : h0 > 100 ? h0 : undefined;
        void windowReady("tray", best);
      }, 0);
    } else {
      sync();
    }
    const ro = new ResizeObserver(sync);
    ro.observe(el);
    return () => {
      if (readyTimer !== undefined) window.clearTimeout(readyTimer);
      ro.disconnect();
    };
  }, [
    hasSnap,
    metaReady,
    snap?.audio_enabled,
    snap?.audio_target,
    snap?.peers?.length,
    snap?.connected_count,
    snap?.update.state,
    snap?.file_progress?.label,
    snap?.pending_file_offer?.label,
    openSeq,
  ]);

  const handleCmd = useCallback(async (cmd: UiCmd) => {
    const reply = await sendCommand(cmd);
    if (reply.snapshot) setSnap(reply.snapshot);
  }, []);

  if (!snap || !metaReady) {
    return <div className="tray-root" />;
  }

  const summary = getPauseSummary(snap);
  const {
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
  } = summary;
  const anyUsb = connPeers.length > 0 ? connPeers.some((p) => p.via_usb) : snap.via_usb;

  const needsPerm = snap.accessibility_granted === false;
  const isOff = !anyConnected;
  const isPaused = effectivePaused;
  const canPause = snap.daemon_running && (anyConnected || isPaused);

  const handleToggleTrayPause = async () => {
    if (isPaused) {
      if (snap.paused) {
        await handleCmd({ cmd: "set_pause", paused: false });
      }
      if (!snap.paused || !isMulti) {
        for (const p of connPeers) {
          if (p.paused) {
            await handleCmd({ cmd: "set_peer_pause", id: p.id, paused: false });
          }
        }
      }
    } else {
      await handleCmd({ cmd: "set_pause", paused: true });
    }
  };

  const headPillCls = needsPerm ? "warn" : isOff ? "off" : isPaused ? "pause" : anyUsb ? "usb" : "";
  const hTitle = needsPerm
    ? "需辅助功能"
    : isOff
      ? "等待连接"
      : snap.paused && isMulti
        ? "全部暂停"
        : isPaused
          ? "已暂停"
          : connCount >= 2
            ? `已连 ${connCount} 台`
            : anyUsb
              ? "USB 直连"
              : "已连接";
  const hSub = needsPerm
    ? "请授予键鼠控制权限"
    : isOff
      ? peers.length >= 2
        ? `共 ${peers.length} 台待连`
        : "寻找对方中"
      : isPaused
        ? isMulti
          ? `${connCount} 台已暂停共享`
          : "暂不跨屏"
        : partialPaused
          ? `${activeConnCount} 台共享 · ${pausedConnCount} 台暂停`
          : !snap.paused && allConnPeersPaused && isMulti
            ? `${pausedConnCount} 台已单独暂停`
            : connCount >= 2
              ? connPeers.map((p) => p.name).join(" · ")
              : `${connPeers[0]?.name || snap.peer_name} · ${anyUsb ? "USB" : "局域网"}`;

  const audioInfo = buildAudioTargetInfo(snap);

  const cells = [
    {
      key: "mouse",
      badgeCls: "sky",
      title: "鼠标",
      sub: !snap.share_mouse ? "已关闭" : isOff ? "待连接" : "跨屏移动",
      on: !isOff && snap.share_mouse,
      icon: <MouseIcon size={14} />,
      click: () => void handleCmd({ cmd: "set_share", mouse: !snap.share_mouse }),
    },
    {
      key: "kbd",
      badgeCls: "coral",
      title: "键盘",
      sub: !snap.share_keyboard ? "已关闭" : isOff ? "待连接" : snap.kbd_follow ? "跟随光标" : "跨屏同步",
      on: !isOff && snap.share_keyboard,
      icon: <KbdIcon size={14} />,
      click: () => void handleCmd({ cmd: "set_share", keyboard: !snap.share_keyboard }),
    },
    {
      key: "audio",
      badgeCls: "pink",
      title: "声音",
      sub: audioInfo.tileSub,
      on: !isOff && snap.audio_enabled,
      icon: <AudioIcon size={14} />,
      click: () => void handleCmd({ cmd: "set_audio_toggle", enabled: !snap.audio_enabled }),
    },
    {
      key: "clip",
      badgeCls: "lavender",
      title: "剪贴板",
      sub: !snap.clip_enabled ? "已关闭" : isOff ? "待连接" : snap.clip_files ? "含文件" : "文字图片",
      on: !isOff && snap.clip_enabled,
      icon: <ClipIcon size={14} />,
      click: () => void handleCmd({ cmd: "set_clipboard", enabled: !snap.clip_enabled }),
    },
  ];

  const u = snap.update;
  const audioHint = isOff ? "连上后生效" : audioInfo.rowHint;
  const supportsUpdater = snap.supports_updater !== false;
  const fileProg = snap.file_progress ?? null;
  const filePct =
    fileProg && fileProg.total_bytes > 0
      ? Math.min(100, Math.round((fileProg.done_bytes * 100) / fileProg.total_bytes))
      : 0;

  const renderFileRow = () => {
    if (fileProg) {
      return (
        <div className="tray-upd">
          <div style={{ minWidth: 0 }}>
            <div className="tray-t">接收文件 {filePct}%</div>
            <div className="tray-s" title={fileProg.label}>
              {fileProg.label}
            </div>
          </div>
          <button
            type="button"
            className="ed-btn sm"
            onClick={() => void handleCmd({ cmd: "cancel_file_fetch" })}
          >
            取消
          </button>
        </div>
      );
    }
    if (snap.pending_file_offer) {
      return (
        <div className="tray-upd">
          <div style={{ minWidth: 0 }}>
            <div className="tray-t">待拉取文件</div>
            <div className="tray-s" title={snap.pending_file_offer.label}>
              {snap.pending_file_offer.label}
            </div>
          </div>
          <button
            type="button"
            className="ed-btn sm primary"
            onClick={() => void handleCmd({ cmd: "fetch_pending_files" })}
          >
            下载
          </button>
        </div>
      );
    }
    return null;
  };

  const renderUpdateRow = () => {
    if (u.state === "avail") {
      const btnLabel = snap.peer_upd || !snap.connected ? "更新" : "更新本机";
      return (
        <div className="tray-upd">
          <div className="tray-upd-inline">
            <span className="ver-chip new">新版 {u.version}</span>
            <span className="tray-s">{snap.peer_upd || !snap.connected ? "可一键更新" : "对方需手动"}</span>
          </div>
          <button
            type="button"
            className="ed-btn sm primary"
            disabled={!snap.daemon_running}
            onClick={() => void handleCmd({ cmd: "start_update" })}
          >
            <span>{btnLabel}</span>
            <ChevronRightIcon size={11} />
          </button>
        </div>
      );
    }
    if (u.state === "down") {
      return (
        <div className="tray-upd">
          <div>
            <div className="tray-t">正在更新 {u.pct}%</div>
            <div className="tray-s">{connCount >= 2 ? "各台短暂断开" : "两台短暂断开"}</div>
          </div>
          <div className="prog-bar" style={{ width: 84 }}>
            <div className="prog-fill" style={{ width: `${Math.max(5, u.pct)}%` }} />
          </div>
        </div>
      );
    }
    if (u.state === "restart") {
      return (
        <div className="tray-upd">
          <div>
            <div className="tray-t">正在重启</div>
            <div className="tray-s">马上自动重连</div>
          </div>
          <RefreshIcon size={14} className="spin" />
        </div>
      );
    }
    if (u.state === "fail") {
      const shortErr = (u.error.split("（")[0] || "").trim().slice(0, 10) || "稍后再试";
      return (
        <div className="tray-upd">
          <div>
            <div className="tray-t" style={{ color: "var(--amber)" }}>
              更新失败
            </div>
            <div className="tray-s">{shortErr}</div>
          </div>
          <button
            type="button"
            className="ed-btn sm"
            disabled={!snap.daemon_running}
            onClick={() => void handleCmd({ cmd: "check_update" })}
          >
            重试
          </button>
        </div>
      );
    }
    if (u.state === "checking") {
      return (
        <div className="tray-upd">
          <div>
            <div className="tray-t">正在检查…</div>
            <div className="tray-s" style={{ fontFamily: "var(--font-mono)" }}>
              v{snap.app_version}
            </div>
          </div>
          <span className="ed-btn icon-only subtle" style={{ height: 30, width: 30 }}>
            <RefreshIcon size={13} className="spin" />
          </span>
        </div>
      );
    }

    const updTitle = u.state === "done" ? `已更新到 ${u.version || snap.app_version}` : "检查更新";
    const updSub =
      u.state === "done"
        ? "已是最新"
        : u.state === "latest"
          ? `v${snap.app_version} · 已是最新`
          : `v${snap.app_version}`;

    return (
      <button
        type="button"
        className="tray-upd clickable"
        disabled={!snap.daemon_running}
        onClick={() => void handleCmd({ cmd: "check_update" })}
      >
        <div>
          <div className="tray-t">{updTitle}</div>
          <div className="tray-s" style={{ fontFamily: "var(--font-mono)" }}>
            {updSub}
          </div>
        </div>
        <span className="ed-btn icon-only subtle" style={{ height: 30, width: 30 }}>
          <RefreshIcon size={13} />
        </span>
      </button>
    );
  };

  return (
    <div className="tray-root">
      <div key={openSeq} ref={shellRef} className="tray-wrap">
        {/* 1. Status Header: Warm Ivory surface + left TravelPerk Lime Status Pill */}
        <div className="tray-head">
          <div className="tray-head-l">
            <span className={`tray-status-pill ${headPillCls}`}>
              {needsPerm ? (
                <span className="dot warn" />
              ) : isOff ? (
                <span className="dot off" />
              ) : isPaused ? (
                <span className="dot pause" />
              ) : anyUsb ? (
                <UsbIcon size={11} />
              ) : (
                <span className="dot ink-dot" />
              )}
              <span>{hTitle}</span>
            </span>
            <div className="tray-head-sub" title={hSub}>
              {hSub}
            </div>
          </div>
          {needsPerm ? (
            <button
              type="button"
              className="ed-btn sm primary"
              onClick={() => void handleCmd({ cmd: "request_accessibility" })}
            >
              授权
            </button>
          ) : !canPause ? (
            <button type="button" className="ed-btn sm" disabled>
              待命
            </button>
          ) : isPaused ? (
            <button
              type="button"
              className="ed-btn sm lime"
              onClick={() => void handleToggleTrayPause()}
            >
              <PlayIcon size={12} />
              <span>{isMulti ? "全部继续" : "继续"}</span>
            </button>
          ) : (
            <button
              type="button"
              className="ed-btn sm"
              onClick={() => void handleToggleTrayPause()}
            >
              <PauseIcon size={12} />
              <span>{isMulti ? "全部暂停" : "暂停"}</span>
            </button>
          )}
        </div>

        {/* 2. Crosshair 2×2 Feature Grid */}
        <div className="tray-grid">
          {cells.map((c) => {
            const cellDot = !c.on ? "off" : isPaused ? "pause" : anyUsb ? "usb" : "on";
            return (
              <button
                key={c.key}
                type="button"
                className={`tray-cell ${c.on ? "" : "off"}`}
                onClick={c.click}
              >
                <div className="tray-cell-top">
                  <span className={`pastel-badge sm ${c.on ? c.badgeCls : "off"}`}>{c.icon}</span>
                  <span className={`dot ${cellDot}`} />
                </div>
                <div style={{ minWidth: 0, width: "100%" }}>
                  <div className="tray-t">{c.title}</div>
                  <div className="tray-s">{c.sub}</div>
                </div>
              </button>
            );
          })}
        </div>

        {/* 3. Expandable Audio Routing Row */}
        {snap.audio_enabled && (
          <div className={`tray-audio ${audioInfo.usePills ? "stacked" : ""}`}>
            {audioInfo.usePills ? (
              <>
                <div className="tray-audio-head">
                  <span className="tray-t">声音在</span>
                  <span className="tray-s">{audioHint}</span>
                </div>
                <ArchPillGroup
                  compact
                  options={audioInfo.trayOptions}
                  value={audioInfo.selectedValue}
                  ariaLabel="声音播放位置"
                  onChange={(val) => void handleCmd(makeAudioSelectCmd(snap, val))}
                />
              </>
            ) : (
              <>
                <div style={{ minWidth: 0 }}>
                  <div className="tray-t">声音在</div>
                  <div className="tray-s">{audioHint}</div>
                </div>
                <ArchSegmented
                  options={audioInfo.trayOptions}
                  value={audioInfo.selectedValue}
                  ariaLabel="声音播放位置"
                  onChange={(val) => void handleCmd(makeAudioSelectCmd(snap, val))}
                />
              </>
            )}
          </div>
        )}

        {/* 4. Active File Transfer / Pending Offer Row (macOS) */}
        {renderFileRow()}

        {/* 5. Update Row (Windows) */}
        {supportsUpdater && renderUpdateRow()}

        {/* 5. Warm Stone Footer */}
        <div className="tray-foot">
          <button
            type="button"
            className="tray-foot-btn"
            onClick={() => void openSettingsFromTray()}
          >
            <span>设置</span>
            <ChevronRightIcon size={12} />
          </button>
          <button
            type="button"
            className="tray-foot-btn exit"
            onClick={() => void handleCmd({ cmd: "quit" })}
          >
            <PowerIcon size={12} />
            <span>退出</span>
          </button>
        </div>
      </div>
    </div>
  );
};
