import React, { useEffect, useState } from "react";
import { invoke } from "@tauri-apps/api/core";
import { listen } from "@tauri-apps/api/event";
import type { AppSnapshot, PageId, PlatformKind } from "../types/kmlink";
import { PauseIcon, PlayIcon, UsbIcon, WinCloseIcon, WinMinIcon } from "../lib/icons";
import { getPauseSummary } from "../lib/geom";
import { isTauriEnv, startWindowDrag, winClose, winMinimize } from "../lib/api";

const WinMaxIcon: React.FC = () => (
  <svg
    className="ico"
    width={14}
    height={14}
    viewBox="0 0 24 24"
    fill="none"
    stroke="currentColor"
    strokeWidth={1.45}
    strokeLinecap="round"
    strokeLinejoin="round"
    aria-hidden="true"
  >
    <rect x="6.5" y="6.5" width="11" height="11" rx="1.5" />
  </svg>
);

const WinRestoreIcon: React.FC = () => (
  <svg
    className="ico"
    width={14}
    height={14}
    viewBox="0 0 24 24"
    fill="none"
    stroke="currentColor"
    strokeWidth={1.45}
    strokeLinecap="round"
    strokeLinejoin="round"
    aria-hidden="true"
  >
    <rect x="6" y="8.5" width="9.5" height="9.5" rx="1.3" />
    <path d="M9.5 8.5V7.3A1.3 1.3 0 0 1 10.8 6h5.9A1.3 1.3 0 0 1 18 7.3v5.9a1.3 1.3 0 0 1-1.3 1.3h-1.2" />
  </svg>
);

const PAGE_TITLES: Record<PageId, string> = {
  space: "空间",
  share: "共享",
  conn: "连接",
  general: "通用",
  logs: "日志",
};

interface TopbarProps {
  page: PageId;
  snap: AppSnapshot;
  platform: PlatformKind;
  onTogglePause: () => void;
  onRequestAccessibility: () => void;
}

export const Topbar: React.FC<TopbarProps> = ({
  page,
  snap,
  platform,
  onTogglePause,
  onRequestAccessibility,
}) => {
  const [maximized, setMaximized] = useState(false);
  const needsPerm = snap.accessibility_granted === false;
  const summary = getPauseSummary(snap);
  const { connPeers, connCount, anyConnected, isMulti, pausedConnCount, allConnPeersPaused, effectivePaused, partialPaused } =
    summary;
  const anyUsb = connPeers.length > 0 ? connPeers.some((p) => p.via_usb) : snap.via_usb;
  const showAmberCount = partialPaused || (!snap.paused && allConnPeersPaused && isMulti);
  const peerLabel = showAmberCount
    ? `${pausedConnCount} 台暂停`
    : connCount >= 2
      ? `共 ${connCount} 台`
      : connPeers[0]?.name || snap.peer_name;
  const pillCls = needsPerm ? "warn" : !anyConnected ? "off" : effectivePaused ? "pause" : anyUsb ? "usb" : "";
  const canPause = snap.daemon_running && (anyConnected || effectivePaused);

  useEffect(() => {
    if (platform === "macos" || !isTauriEnv()) {
      document.documentElement.classList.remove("win-maximized");
      return;
    }
    let alive = true;
    const applyMax = (max: boolean) => {
      if (!alive) return;
      setMaximized(max);
      document.documentElement.classList.toggle("win-maximized", max);
    };

    void invoke<boolean>("win_is_maximized")
      .then(applyMax)
      .catch(() => {});

    let unlisten: (() => void) | undefined;
    void listen<boolean>("kmlink:maximized", (ev) => applyMax(Boolean(ev.payload)))
      .then((u) => {
        if (!alive) u();
        else unlisten = u;
      })
      .catch(() => {});

    return () => {
      alive = false;
      unlisten?.();
      document.documentElement.classList.remove("win-maximized");
    };
  }, [platform]);

  const handleToggleMaximize = () => {
    if (platform === "macos" || !isTauriEnv()) return;
    void invoke<boolean>("win_toggle_maximize")
      .then((max) => {
        setMaximized(max);
        document.documentElement.classList.toggle("win-maximized", max);
      })
      .catch(() => {});
  };

  const onHeaderMouseDown = (e: React.MouseEvent<HTMLElement>) => {
    if (e.button !== 0 || e.detail !== 1) return;
    if ((e.target as HTMLElement).closest("button")) return;
    void startWindowDrag();
  };

  const onHeaderDoubleClick = (e: React.MouseEvent<HTMLElement>) => {
    if (platform === "macos") return;
    if ((e.target as HTMLElement).closest("button")) return;
    handleToggleMaximize();
  };

  return (
    <header className="topbar" onMouseDown={onHeaderMouseDown} onDoubleClick={onHeaderDoubleClick}>
      <div className="page-title">{PAGE_TITLES[page]}</div>

      <div className="top-right">
        <div className={`top-status ${!needsPerm && anyConnected ? "" : "solo"}`}>
          <span className={`top-status-pill ${pillCls}`}>
            {needsPerm ? (
              <>
                <span className="dot warn" />
                <span>需辅助功能</span>
              </>
            ) : !anyConnected ? (
              <>
                <span className="dot off" />
                <span>{snap.daemon_running ? "未连接" : "未启动"}</span>
              </>
            ) : effectivePaused ? (
              <>
                <span className="dot pause" />
                <span>已暂停</span>
              </>
            ) : anyUsb ? (
              <>
                <UsbIcon size={11} />
                <span>USB 直连</span>
              </>
            ) : (
              <>
                <span className="dot ink-dot" />
                <span>已连接</span>
              </>
            )}
          </span>
          {!needsPerm && anyConnected && (
            <span className={`peer-lbl ${showAmberCount ? "amber-txt" : ""}`}>{peerLabel}</span>
          )}
        </div>

        {needsPerm ? (
          <button
            type="button"
            className="ed-btn sm primary"
            onClick={onRequestAccessibility}
            title="前往系统设置授予辅助功能权限"
          >
            授权
          </button>
        ) : (
          <button
            type="button"
            className={`ed-btn sm ${effectivePaused ? "pause-active" : ""}`}
            disabled={!canPause}
            onClick={onTogglePause}
            title={
              effectivePaused
                ? isMulti
                  ? "恢复全部电脑共享"
                  : "恢复共享"
                : isMulti
                  ? "暂停全部电脑共享"
                  : "暂停共享"
            }
          >
            {!canPause ? (
              <span>待命</span>
            ) : effectivePaused ? (
              <>
                <PlayIcon size={12} />
                <span>{isMulti ? "全部继续" : "继续"}</span>
              </>
            ) : (
              <>
                <PauseIcon size={12} />
                <span>{isMulti ? "全部暂停" : "暂停"}</span>
              </>
            )}
          </button>
        )}

        {platform !== "macos" && (
          <>
            <span className="win-sep" aria-hidden="true" />

            <div className="win-ctls">
              <button
                type="button"
                className="win-btn"
                aria-label="最小化"
                title="最小化"
                onClick={() => void winMinimize()}
              >
                <WinMinIcon size={14} />
              </button>
              <button
                type="button"
                className="win-btn"
                aria-label={maximized ? "还原" : "最大化"}
                title={maximized ? "还原" : "最大化"}
                onClick={handleToggleMaximize}
              >
                {maximized ? <WinRestoreIcon /> : <WinMaxIcon />}
              </button>
              <button
                type="button"
                className="win-btn close"
                aria-label="关闭"
                title="关闭"
                onClick={() => void winClose()}
              >
                <WinCloseIcon size={14} />
              </button>
            </div>
          </>
        )}
      </div>
    </header>
  );
};
