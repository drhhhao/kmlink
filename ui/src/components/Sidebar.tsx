import React from "react";
import type { AppSnapshot, PageId, PlatformKind } from "../types/kmlink";
import { BrandIcon, BrandWordmark, ConnIcon, GearIcon, LogIcon, ShareIcon, SpaceIcon } from "../lib/icons";
import { getPauseSummary, padNodeNum } from "../lib/geom";
import { startWindowDrag } from "../lib/api";

interface SidebarProps {
  page: PageId;
  onSelect: (page: PageId) => void;
  snap: AppSnapshot;
  platform: PlatformKind;
}

const BASE_NAV_ITEMS: Array<{ id: PageId; label: string; icon: React.ReactNode }> = [
  { id: "space", label: "空间", icon: <SpaceIcon size={15} /> },
  { id: "share", label: "共享", icon: <ShareIcon size={15} /> },
  { id: "conn", label: "连接", icon: <ConnIcon size={15} /> },
  { id: "general", label: "通用", icon: <GearIcon size={15} /> },
];

export const Sidebar: React.FC<SidebarProps> = ({ page, onSelect, snap, platform }) => {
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
  const dotCls = needsPerm ? "warn" : !anyConnected ? "off" : effectivePaused ? "pause" : anyUsb ? "usb" : "on";
  const footTitle = needsPerm
    ? "需辅助功能"
    : !snap.daemon_running
      ? "后台未运行"
      : !anyConnected
        ? "等待连接"
        : snap.paused && isMulti
          ? "全部暂停"
          : effectivePaused
            ? "已暂停"
            : connCount >= 2
              ? `已连 ${connCount} 台`
              : anyUsb
                ? "USB 线直连"
                : "已连接";
  const footSub = needsPerm
    ? "未获键鼠控制权限"
    : !anyConnected
      ? peers.length >= 2
        ? `共 ${peers.length} 台待连`
        : "寻找对方中"
      : snap.paused && isMulti
        ? `${connCount} 台已暂停共享`
        : partialPaused
          ? `${activeConnCount} 台共享 · ${pausedConnCount} 台暂停`
          : !snap.paused && allConnPeersPaused && isMulti
            ? `${pausedConnCount} 台已单独暂停`
            : connCount >= 2
              ? connPeers.map((p) => p.name).join(" · ")
              : `${snap.local_name} ↔ ${connPeers[0]?.name || snap.peer_name}`;
  const localNum = padNodeNum(snap.local_num);

  const navItems = snap.supports_logs_tab
    ? [...BASE_NAV_ITEMS, { id: "logs" as PageId, label: "日志", icon: <LogIcon size={15} /> }]
    : BASE_NAV_ITEMS;

  const onDragStart = (e: React.MouseEvent) => {
    if (e.button === 0 && e.detail === 1) void startWindowDrag();
  };

  return (
    <aside className="sidebar">
      {platform === "macos" && <div className="mac-traffic-drag" onMouseDown={onDragStart} />}

      <div className="side-head" onMouseDown={onDragStart}>
        <span className="side-dev-num">{localNum}</span>
        <span className="side-dev-name" title={snap.local_name}>
          {snap.local_name}
        </span>
        <span className="side-dev-tag">本机</span>
      </div>

      <nav className="nav-wrap" aria-label="主导航">
        <div className="nav-kicker">工作台</div>
        <div className="nav-list">
          {navItems.map((item) => (
            <button
              key={item.id}
              type="button"
              className={`nav-item ${page === item.id ? "active" : ""}`}
              onClick={() => onSelect(item.id)}
            >
              {item.icon}
              <span>{item.label}</span>
            </button>
          ))}
        </div>
      </nav>

      <div className="side-spacer" />

      <div className="side-status">
        <div className="side-st-top">
          <span className={`dot ${dotCls}`} />
          <span>{footTitle}</span>
        </div>
        <div className="side-st-sub" title={footSub}>
          {footSub}
        </div>
      </div>

      <div className="side-brand" onMouseDown={onDragStart}>
        <div className="side-brand-l">
          <BrandIcon size={20} />
          <BrandWordmark height={16} />
        </div>
        <span className="side-brand-ver">v{snap.app_version}</span>
      </div>
    </aside>
  );
};
