import React, { useEffect, useRef, useState } from "react";
import type { AppSnapshot, DisconnectedPeer, PeerSnapshot, PeerSource, UiCmd } from "../types/kmlink";
import { MAX_PEERS, getPauseSummary, padNodeNum, shortKey } from "../lib/geom";
import { copyText } from "../lib/api";
import {
  CheckIcon,
  ConnIcon,
  CopyIcon,
  PauseIcon,
  PlayIcon,
  PlusIcon,
  RefreshIcon,
  ShieldIcon,
  UsbIcon,
  WinCloseIcon,
} from "../lib/icons";

interface ConnPageProps {
  snap: AppSnapshot;
  resetSeq?: number;
  onCmd: (cmd: UiCmd) => Promise<{ ok: boolean; error?: string }>;
}

function shortConnError(raw: string): string {
  const s = raw.trim();
  if (!s) return "";
  if (s.includes("密钥")) return "配对密钥不一致";
  if (s.includes("太旧")) return "对方版本过旧";
  if (s.includes("指向本机")) return "地址指向本机";
  if (s.includes("UDP")) return "已自动改走 TCP";
  return Array.from(s.split(/[，。（(]/)[0] || s).slice(0, 12).join("");
}

function peerSourceLabel(source: PeerSource | string | undefined): string {
  switch (source) {
    case "configured":
      return "已配置";
    case "discovered":
      return "已发现";
    case "inbound":
      return "连入";
    default:
      return "";
  }
}

function stripPort(addr: string): string {
  return addr.replace(/:(\d+)$/, "");
}

function peerAddrDisplay(peer: PeerSnapshot): { text: string; isErr: boolean } {
  if (peer.connected) {
    return {
      text: peer.via_usb ? "USB 线直连" : stripPort(peer.addr) || peer.config_addr || "已连接",
      isErr: false,
    };
  }
  const err = shortConnError(peer.last_error);
  if (err) return { text: err, isErr: true };
  return { text: peer.config_addr || stripPort(peer.addr) || "等待连入", isErr: false };
}

export const ConnPage: React.FC<ConnPageProps> = ({ snap, resetSeq = 0, onCmd }) => {
  const [ipText, setIpText] = useState(snap.peer_config);
  const ipFocusedRef = useRef(false);
  const [ipErr, setIpErr] = useState<string | null>(null);
  const ipCancelRef = useRef(false);

  const [addText, setAddText] = useState("");
  const [addErr, setAddErr] = useState<string | null>(null);
  const [adding, setAdding] = useState(false);

  const [portText, setPortText] = useState(String(snap.port));
  const portFocusedRef = useRef(false);
  const [portErr, setPortErr] = useState<string | null>(null);
  const portCancelRef = useRef(false);

  const [keyText, setKeyText] = useState(snap.key);
  const [keyFocused, setKeyFocused] = useState(false);
  const keyFocusedRef = useRef(false);
  const [keyErr, setKeyErr] = useState<string | null>(null);
  const keyCancelRef = useRef(false);

  const [popover, setPopover] = useState(false);
  const [copied, setCopied] = useState<"key" | "ip" | null>(null);

  useEffect(() => {
    setPopover(false);
    setIpErr(null);
    setAddErr(null);
    setAddText("");
    setPortErr(null);
    setKeyErr(null);
    setIpText(snap.peer_config);
    setPortText(String(snap.port));
    setKeyText(snap.key);
  }, [resetSeq]);

  useEffect(() => {
    if (!ipFocusedRef.current) setIpText(snap.peer_config);
  }, [snap.peer_config]);

  useEffect(() => {
    if (!portFocusedRef.current) setPortText(String(snap.port));
  }, [snap.port]);

  useEffect(() => {
    if (!keyFocusedRef.current) setKeyText(snap.key);
  }, [snap.key]);

  useEffect(() => {
    if (!copied) return;
    const t = window.setTimeout(() => setCopied(null), 1300);
    return () => window.clearTimeout(t);
  }, [copied]);

  useEffect(() => {
    if (!popover) return;
    const onKey = (e: KeyboardEvent) => {
      if (e.key === "Escape") setPopover(false);
    };
    window.addEventListener("keydown", onKey);
    return () => window.removeEventListener("keydown", onKey);
  }, [popover]);

  const commitIp = async () => {
    ipFocusedRef.current = false;
    if (ipCancelRef.current) {
      ipCancelRef.current = false;
      setIpText(snap.peer_config);
      setIpErr(null);
      return;
    }
    const trimmed = ipText.trim();
    if (trimmed === snap.peer_config.trim()) {
      setIpText(snap.peer_config);
      setIpErr(null);
      return;
    }
    const r = await onCmd({ cmd: "set_peer_addr", peer: trimmed });
    if (r.ok) {
      setIpErr(null);
    } else {
      setIpErr(r.error || "格式不对");
    }
  };

  const handleAddPeer = async () => {
    const trimmed = addText.trim();
    if (!trimmed) {
      setAddErr("请输入对方 IP");
      return;
    }
    setAdding(true);
    try {
      const r = await onCmd({ cmd: "add_peer", addr: trimmed });
      if (r.ok) {
        setAddText("");
        setAddErr(null);
      } else {
        setAddErr(r.error || "地址无效");
      }
    } finally {
      setAdding(false);
    }
  };

  const handleRemovePeer = async (peer: PeerSnapshot) => {
    await onCmd({
      cmd: "remove_peer",
      id: peer.id,
      addr: peer.config_addr || undefined,
    });
  };

  const handleTogglePeerPause = async (peer: PeerSnapshot, nextPaused: boolean) => {
    if (!nextPaused && snap.paused && normalizePeersCount <= 1) {
      await onCmd({ cmd: "set_pause", paused: false });
      if (peer.paused) {
        await onCmd({ cmd: "set_peer_pause", id: peer.id, paused: false });
      }
      return;
    }
    await onCmd({ cmd: "set_peer_pause", id: peer.id, paused: nextPaused });
  };

  const handleReconnectPeer = async (dp: DisconnectedPeer) => {
    await onCmd({
      cmd: "reconnect_peer",
      id: dp.id,
      addr: dp.addr || undefined,
    });
  };

  const handleForgetDisconnectedPeer = async (dp: DisconnectedPeer) => {
    await onCmd({
      cmd: "forget_disconnected_peer",
      id: dp.id,
      addr: dp.addr || undefined,
    });
  };

  const commitPort = async () => {
    portFocusedRef.current = false;
    if (portCancelRef.current) {
      portCancelRef.current = false;
      setPortText(String(snap.port));
      setPortErr(null);
      return;
    }
    const trimmed = portText.trim();
    if (trimmed === String(snap.port)) {
      setPortText(String(snap.port));
      setPortErr(null);
      return;
    }
    const parsed = Number(trimmed);
    if (!Number.isInteger(parsed) || parsed < 1 || parsed > 65535) {
      setPortErr("端口须为 1～65535");
      return;
    }
    const r = await onCmd({ cmd: "set_port", port: parsed });
    if (r.ok) {
      setPortErr(null);
    } else {
      setPortErr(r.error || "端口无效");
    }
  };

  const commitKey = async () => {
    keyFocusedRef.current = false;
    setKeyFocused(false);
    if (keyCancelRef.current) {
      keyCancelRef.current = false;
      setKeyText(snap.key);
      setKeyErr(null);
      return;
    }
    const cleaned = keyText.replace(/\s+/g, "").toLowerCase();
    if (cleaned === snap.key.toLowerCase()) {
      setKeyText(snap.key);
      setKeyErr(null);
      return;
    }
    const r = await onCmd({ cmd: "set_key", key: cleaned });
    if (r.ok) {
      setKeyErr(null);
    } else {
      setKeyErr(r.error || "须为 64 位十六进制");
    }
  };

  const handleCopy = async (which: "key" | "ip", value: string) => {
    if (!value) return;
    const ok = await copyText(value, which === "key");
    if (ok) setCopied(which);
  };

  const handleRotate = async () => {
    setPopover(false);
    setKeyErr(null);
    await onCmd({ cmd: "rotate_key" });
  };

  const supportsMulti = Boolean(snap.supports_multi);
  const summary = getPauseSummary(snap);
  const { peers, connPeers, connCount, anyConnected, pausedConnCount, allConnPeersPaused, effectivePaused, partialPaused } =
    summary;
  const normalizePeersCount = peers.length;
  const disconnectedPeers = snap.disconnected_peers ?? [];
  const hasBlocked = disconnectedPeers.length > 0;
  const anyUsb = connPeers.length > 0 ? connPeers.some((p) => p.via_usb) : snap.via_usb;
  const isMultiStrip = peers.length >= 2;
  const primaryPeer = peers[0];

  const primaryIp = snap.local_ips[0] || "未检测到";
  const singlePeerConnected = primaryPeer ? primaryPeer.connected : false;
  const singlePeerUsb = primaryPeer ? primaryPeer.via_usb : false;
  const singlePeerPaused = singlePeerConnected && Boolean(snap.paused || primaryPeer?.paused);
  const singlePeerInfo = primaryPeer
    ? peerAddrDisplay(primaryPeer)
    : { text: "下方添加对方 IP", isErr: false };
  const connErrShort = !singlePeerConnected ? shortConnError(primaryPeer?.last_error ?? snap.last_error) : "";
  const chCls = !singlePeerConnected
    ? connErrShort
      ? "err"
      : "off"
    : singlePeerPaused
      ? "pause"
      : singlePeerUsb
        ? "usb"
        : "";
  const chText = !singlePeerConnected
    ? connErrShort || "等待连接"
    : singlePeerPaused
      ? "已暂停"
      : singlePeerUsb
        ? "USB 线直连"
        : "局域网直连";

  const multiDotCls = !anyConnected ? "off" : effectivePaused ? "pause" : anyUsb ? "usb" : "on";

  const localNumStr = padNodeNum(snap.local_num);
  const peerNumStr = padNodeNum(primaryPeer?.num ?? snap.peer_num);
  const atPeerLimit = peers.length >= MAX_PEERS;

  return (
    <div className="page-body">
      {/* Topology Section: Classic 2-node band (<=1 peer) vs Compact multi-node strip (>=2 peers) */}
      {isMultiStrip ? (
        <section className="topo-multi">
          <div className="topo-multi-head">
            <div className="topo-multi-st">
              <span className={`dot ${multiDotCls}`} />
              {!anyConnected ? (
                <span>{`等待连接 · ${peers.length} 台对端`}</span>
              ) : snap.paused ? (
                <span>{`全部暂停 · ${connCount} 台在线`}</span>
              ) : allConnPeersPaused ? (
                <span>
                  已暂停 · <span className="st-amber">{`${pausedConnCount} 台暂停`}</span>
                </span>
              ) : partialPaused ? (
                <span>
                  {`已连 ${connCount} 台 · `}
                  <span className="st-amber">{`${pausedConnCount} 台暂停`}</span>
                </span>
              ) : (
                <span>{`已连 ${connCount} / ${peers.length} 台`}</span>
              )}
            </div>
            <div className="bridge-enc">
              <span className="enc-dot">
                <ShieldIcon size={10} />
              </span>
              <span>端到端加密</span>
            </div>
          </div>

          <div className="topo-strip">
            <div className="topo-chip local">
              <div className="topo-chip-top">
                <span className="mon-num">{localNumStr}</span>
                <span className="mon-badge">本机</span>
              </div>
              <div className="topo-chip-body">
                <div className="topo-chip-name" title={snap.local_name}>
                  {snap.local_name}
                </div>
                <div className="topo-chip-ip">{primaryIp}</div>
              </div>
            </div>

            {peers.map((peer) => {
              const addrInfo = peerAddrDisplay(peer);
              const peerPaused = peer.connected && Boolean(snap.paused || peer.paused);
              return (
                <div
                  key={peer.id || peer.config_addr}
                  className={`topo-chip ${peerPaused ? "paused" : peer.via_usb ? "usb" : ""} ${!peer.connected ? "off" : ""}`}
                >
                  <div className="topo-chip-top">
                    <span className="mon-num">{padNodeNum(peer.num)}</span>
                    {!peer.connected ? (
                      <span className="mon-badge off">离线</span>
                    ) : peerPaused ? (
                      <span className="mon-badge pause">
                        <span className="dot pause" />
                        <span>已暂停</span>
                      </span>
                    ) : peer.via_usb ? (
                      <span className="mon-badge usb">
                        <UsbIcon size={10} />
                        <span>USB</span>
                      </span>
                    ) : (
                      <span className="mon-badge on">
                        <span className="dot ink-dot" />
                        <span>在线</span>
                      </span>
                    )}
                  </div>
                  <div className="topo-chip-body">
                    <div className="topo-chip-name" title={peer.name}>
                      {peer.name}
                    </div>
                    <div className={`topo-chip-ip ${addrInfo.isErr ? "err" : ""}`} title={peer.last_error || addrInfo.text}>
                      {addrInfo.text}
                    </div>
                  </div>
                </div>
              );
            })}
          </div>
        </section>
      ) : (
        <section className="topo-band">
          <div className="node-plate local">
            <div className="mon-top">
              <span className="mon-num">{localNumStr}</span>
              <span className="mon-badge">本机</span>
            </div>
            <div>
              <div className="node-name" title={snap.local_name}>
                {snap.local_name}
              </div>
              <div className="node-ip">{primaryIp}</div>
            </div>
          </div>

          <div className="bridge-mid">
            <div className="bridge-line-wrap">
              <div className={`bridge-line ${chCls}`} />
              <div className={`bridge-orb ${chCls}`}>
                {singlePeerPaused ? (
                  <PauseIcon size={14} />
                ) : singlePeerUsb ? (
                  <UsbIcon size={15} />
                ) : (
                  <ConnIcon size={15} />
                )}
              </div>
            </div>
            <div
              className={`bridge-ch ${chCls}`}
              title={connErrShort ? primaryPeer?.last_error || snap.last_error : undefined}
            >
              {chText}
            </div>
            <div className="bridge-enc">
              <span className="enc-dot">
                <ShieldIcon size={10} />
              </span>
              <span>端到端加密</span>
            </div>
          </div>

          <div
            className={`node-plate ${singlePeerPaused ? "paused" : singlePeerUsb ? "usb" : ""} ${!singlePeerConnected ? "off" : ""}`}
          >
            <div className="mon-top">
              <span className="mon-num">{peerNumStr}</span>
              {!singlePeerConnected ? (
                <span className="mon-badge off">离线</span>
              ) : singlePeerPaused ? (
                <span className="mon-badge pause">
                  <span className="dot pause" />
                  <span>已暂停</span>
                </span>
              ) : singlePeerUsb ? (
                <span className="mon-badge usb">
                  <UsbIcon size={10} />
                  <span>USB 直连</span>
                </span>
              ) : (
                <span className="mon-badge on">
                  <span className="dot ink-dot" />
                  <span>已连接</span>
                </span>
              )}
            </div>
            <div>
              <div className="node-name" title={primaryPeer?.name || "等待加入"}>
                {primaryPeer?.name || "等待加入"}
              </div>
              <div className={`node-ip ${singlePeerInfo.isErr ? "err" : ""}`}>{singlePeerInfo.text}</div>
            </div>
          </div>
        </section>
      )}

      {/* Accessibility Alert Strip (macOS when missing permission) */}
      {snap.accessibility_granted === false && (
        <div className="acc-banner" role="alert">
          <div className="acc-banner-l">
            <span className="dot warn" />
            <span>未授予「辅助功能」权限</span>
          </div>
          <button
            type="button"
            className="ed-btn sm primary"
            onClick={() => void onCmd({ cmd: "request_accessibility" })}
          >
            前往授权
          </button>
        </div>
      )}

      {/* Flat Hairline Table Form */}
      <section className="flat-table">
        {supportsMulti ? (
          <>
            <div className="flat-row">
              <div className="row-stack">
                <span className="row-t">添加电脑</span>
                <span className={`row-s ${addErr || portErr ? "err" : ""}`}>
                  {addErr ||
                    portErr ||
                    (atPeerLimit
                      ? `已达上限 ${MAX_PEERS} 台`
                      : snap.supports_port_edit
                        ? "填 IP，默认 47900"
                        : "填一台，连上自动发现")}
                </span>
              </div>
              <div className="row-r">
                <input
                  className={`ed-input add-peer-in ${snap.supports_port_edit ? "with-port" : ""} ${addErr ? "err" : ""}`}
                  value={addText}
                  disabled={atPeerLimit || adding}
                  placeholder={atPeerLimit ? "已达数量上限" : "输入对方 IP"}
                  aria-label="添加对方 IP"
                  onChange={(e) => {
                    setAddText(e.target.value);
                    if (addErr) setAddErr(null);
                  }}
                  onKeyDown={(e) => {
                    if (e.key === "Enter") {
                      e.preventDefault();
                      void handleAddPeer();
                    }
                    if (e.key === "Escape") {
                      e.preventDefault();
                      setAddText("");
                      setAddErr(null);
                      (e.target as HTMLInputElement).blur();
                    }
                  }}
                />
                <button
                  type="button"
                  className="ed-btn primary"
                  disabled={atPeerLimit || adding || addText.trim() === ""}
                  onClick={() => void handleAddPeer()}
                >
                  <PlusIcon size={12} />
                  <span>添加</span>
                </button>
                {snap.supports_port_edit && (
                  <input
                    className={`ed-input port-in ${portErr ? "err" : ""}`}
                    value={portText}
                    placeholder="47900"
                    aria-label="监听端口"
                    onFocus={() => {
                      portCancelRef.current = false;
                      portFocusedRef.current = true;
                    }}
                    onChange={(e) => {
                      setPortText(e.target.value);
                      if (portErr) setPortErr(null);
                    }}
                    onKeyDown={(e) => {
                      if (e.key === "Enter") {
                        e.preventDefault();
                        (e.target as HTMLInputElement).blur();
                      }
                      if (e.key === "Escape") {
                        e.preventDefault();
                        portCancelRef.current = true;
                        setPortText(String(snap.port));
                        setPortErr(null);
                        (e.target as HTMLInputElement).blur();
                      }
                    }}
                    onBlur={() => void commitPort()}
                  />
                )}
              </div>
            </div>

            {peers.length > 0 && (
              <div className={`peer-list ${hasBlocked ? "has-blocked" : ""}`} role="list" aria-label="已联机电脑列表">
                {peers.map((peer) => {
                  const addrInfo = peerAddrDisplay(peer);
                  const sourceLabel = peerSourceLabel(peer.source);
                  const isPeerPaused = peer.connected && Boolean(snap.paused || peer.paused);
                  const globalLocksRow = snap.paused && peers.length >= 2;
                  return (
                    <div key={peer.id || peer.config_addr} className="peer-row" role="listitem">
                      <div className="peer-row-l">
                        <span className="mon-num">{padNodeNum(peer.num)}</span>
                        <div className="peer-row-info">
                          <div className="peer-row-head">
                            <span className="peer-row-name" title={peer.name}>
                              {peer.name}
                            </span>
                            {sourceLabel && <span className={`peer-tag ${peer.source}`}>{sourceLabel}</span>}
                          </div>
                          <span
                            className={`peer-row-addr ${addrInfo.isErr ? "err" : ""}`}
                            title={peer.last_error || addrInfo.text}
                          >
                            {addrInfo.text}
                          </span>
                        </div>
                      </div>
                      <div className="peer-row-r">
                        {!peer.connected ? (
                          <span className="mon-badge off">离线</span>
                        ) : isPeerPaused ? (
                          <span className="mon-badge pause">
                            <span className="dot pause" />
                            <span>已暂停</span>
                          </span>
                        ) : peer.via_usb ? (
                          <span className="mon-badge usb">
                            <UsbIcon size={11} />
                            <span>USB</span>
                          </span>
                        ) : (
                          <span className="mon-badge on">
                            <span className="dot ink-dot" />
                            <span>在线</span>
                          </span>
                        )}
                        {peer.connected &&
                          (globalLocksRow ? (
                            <button
                              type="button"
                              className="ed-btn xs"
                              disabled
                              title="已开启全部暂停，请点右上角全部继续"
                              aria-label={`${peer.name} 已随全部暂停`}
                            >
                              <PauseIcon size={12} />
                              <span>暂停</span>
                            </button>
                          ) : isPeerPaused ? (
                            <button
                              type="button"
                              className="ed-btn xs pause-active"
                              title={`恢复与 ${peer.name} 共享`}
                              aria-label={`继续 ${peer.name}`}
                              onClick={() => void handleTogglePeerPause(peer, false)}
                            >
                              <PlayIcon size={12} />
                              <span>继续</span>
                            </button>
                          ) : (
                            <button
                              type="button"
                              className="ed-btn xs subtle"
                              title={`暂停与 ${peer.name} 共享`}
                              aria-label={`暂停 ${peer.name}`}
                              onClick={() => void handleTogglePeerPause(peer, true)}
                            >
                              <PauseIcon size={12} />
                              <span>暂停</span>
                            </button>
                          ))}
                        <button
                          type="button"
                          className="ed-btn icon-only peer-rm-btn"
                          title="断开且不自动重连"
                          aria-label={`断开 ${peer.name}`}
                          onClick={() => void handleRemovePeer(peer)}
                        >
                          <WinCloseIcon size={12} />
                        </button>
                      </div>
                    </div>
                  );
                })}
              </div>
            )}

            {hasBlocked && (
              <div className="blocked-wrap" role="region" aria-label="已手动断开的设备">
                <div className="blocked-box">
                  {disconnectedPeers.map((dp) => (
                    <div key={dp.id || dp.addr} className="blocked-row">
                      <div className="blocked-l">
                        <span className="dot off" />
                        <span
                          className="blocked-name"
                          title={dp.addr ? `${dp.name} (${stripPort(dp.addr)})` : dp.name}
                        >
                          {dp.name}
                        </span>
                        <span className="peer-tag muted">已断开</span>
                        <span className="blocked-note">不自动重连</span>
                      </div>
                      <div className="blocked-r">
                        <button
                          type="button"
                          className="ed-btn reconn-btn"
                          title={dp.addr ? `重新连接 ${stripPort(dp.addr)}` : `允许 ${dp.name} 重新连入`}
                          aria-label={`重连 ${dp.name}`}
                          onClick={() => void handleReconnectPeer(dp)}
                        >
                          <RefreshIcon size={12} />
                          <span>重连</span>
                        </button>
                        <button
                          type="button"
                          className="ed-btn icon-only blocked-clear-btn"
                          title="隐藏此条记录"
                          aria-label={`清除 ${dp.name} 记录`}
                          onClick={() => void handleForgetDisconnectedPeer(dp)}
                        >
                          <WinCloseIcon size={12} />
                        </button>
                      </div>
                    </div>
                  ))}
                </div>
              </div>
            )}
          </>
        ) : (
          <div className="flat-row">
            <div className="row-stack">
              <span className="row-t">对方 IP</span>
              <span className={`row-s ${ipErr || portErr ? "err" : ""}`}>
                {ipErr || portErr || (snap.supports_port_edit ? "填一台即可，默认 47900" : "填一台即可")}
              </span>
            </div>
            <div className="row-r">
              <input
                className={`ed-input ${snap.supports_port_edit ? "ip-with-port" : ""} ${ipErr ? "err" : ""}`}
                value={ipText}
                placeholder="留空等对方连入"
                onFocus={() => {
                  ipCancelRef.current = false;
                  ipFocusedRef.current = true;
                }}
                onChange={(e) => {
                  setIpText(e.target.value);
                  if (ipErr) setIpErr(null);
                }}
                onKeyDown={(e) => {
                  if (e.key === "Enter") {
                    e.preventDefault();
                    (e.target as HTMLInputElement).blur();
                  }
                  if (e.key === "Escape") {
                    e.preventDefault();
                    ipCancelRef.current = true;
                    setIpText(snap.peer_config);
                    setIpErr(null);
                    (e.target as HTMLInputElement).blur();
                  }
                }}
                onBlur={() => void commitIp()}
              />
              {snap.supports_port_edit && (
                <input
                  className={`ed-input port-in ${portErr ? "err" : ""}`}
                  value={portText}
                  placeholder="47900"
                  aria-label="监听端口"
                  onFocus={() => {
                    portCancelRef.current = false;
                    portFocusedRef.current = true;
                  }}
                  onChange={(e) => {
                    setPortText(e.target.value);
                    if (portErr) setPortErr(null);
                  }}
                  onKeyDown={(e) => {
                    if (e.key === "Enter") {
                      e.preventDefault();
                      (e.target as HTMLInputElement).blur();
                    }
                    if (e.key === "Escape") {
                      e.preventDefault();
                      portCancelRef.current = true;
                      setPortText(String(snap.port));
                      setPortErr(null);
                      (e.target as HTMLInputElement).blur();
                    }
                  }}
                  onBlur={() => void commitPort()}
                />
              )}
            </div>
          </div>
        )}

        <div className="flat-row">
          <div className="row-stack">
            <span className="row-t">配对密钥</span>
            <span className={`row-s ${keyErr ? "err" : ""}`}>
              {keyErr || (supportsMulti ? "所有电脑须相同" : "两台须相同")}
            </span>
          </div>
          <div className="row-r">
            <input
              className={`ed-input key-in ${keyErr ? "err" : ""}`}
              value={keyFocused ? keyText : shortKey(keyErr ? keyText : snap.key)}
              onFocus={(e) => {
                keyCancelRef.current = false;
                keyFocusedRef.current = true;
                setKeyFocused(true);
                if (!keyErr) setKeyText(snap.key);
                const el = e.currentTarget;
                window.requestAnimationFrame(() => el.select());
              }}
              onChange={(e) => {
                setKeyText(e.target.value);
                if (keyErr) setKeyErr(null);
              }}
              onKeyDown={(e) => {
                if (e.key === "Enter") {
                  e.preventDefault();
                  (e.target as HTMLInputElement).blur();
                }
                if (e.key === "Escape") {
                  e.preventDefault();
                  keyCancelRef.current = true;
                  setKeyText(snap.key);
                  setKeyErr(null);
                  (e.target as HTMLInputElement).blur();
                }
              }}
              onBlur={() => void commitKey()}
            />
            <button
              type="button"
              className={`ed-btn icon-only ${copied === "key" ? "copied" : ""}`}
              title={copied === "key" ? "已复制密钥" : "复制配对密钥"}
              aria-label="复制配对密钥"
              onClick={() => void handleCopy("key", snap.key)}
            >
              {copied === "key" ? <CheckIcon size={13} /> : <CopyIcon size={13} />}
            </button>

            <div className="pop-anchor">
              <button
                type="button"
                className={`ed-btn icon-only ${popover ? "active-accent" : ""}`}
                title="更换新密钥"
                aria-label="更换新密钥"
                onClick={() => setPopover((p) => !p)}
              >
                <RefreshIcon size={13} />
              </button>

              {popover && (
                <>
                  <div className="pop-backdrop" onClick={() => setPopover(false)} />
                  <div className="ed-popover" role="dialog" aria-label="确认更换密钥">
                    <div className="pop-title">{supportsMulti ? "换新后各台须重贴" : "换新后两台须重贴"}</div>
                    <div className="pop-actions">
                      <button type="button" className="ed-btn sm" onClick={() => setPopover(false)}>
                        取消
                      </button>
                      <button type="button" className="ed-btn sm danger" onClick={() => void handleRotate()}>
                        换新
                      </button>
                    </div>
                  </div>
                </>
              )}
            </div>
          </div>
        </div>

        <div className="flat-row">
          <div className="row-stack">
            <span className="row-t">本机 IP</span>
            <span className="row-s">局域网地址</span>
          </div>
          <div className="row-r">
            <span
              className="mono-val"
              title={snap.local_ips.join(" / ")}
              style={{
                marginRight: 6,
                maxWidth: 168,
                overflow: "hidden",
                textOverflow: "ellipsis",
                whiteSpace: "nowrap",
              }}
            >
              {primaryIp}
            </span>
            <button
              type="button"
              className={`ed-btn ${copied === "ip" ? "copied" : ""}`}
              disabled={snap.local_ips.length === 0}
              onClick={() => void handleCopy("ip", snap.local_ips[0] || "")}
            >
              {copied === "ip" ? <CheckIcon size={13} /> : <CopyIcon size={13} />}
              <span>{copied === "ip" ? "已复制" : "复制"}</span>
            </button>
          </div>
        </div>
      </section>

      <div className="page-foot">
        <span className="foot-left">
          <span className="enc-dot">
            <ShieldIcon size={10} />
          </span>
          <span>ChaCha20-Poly1305 端到端加密</span>
        </span>
        <span className="mono-muted">TCP / UDP · {snap.port}</span>
      </div>
    </div>
  );
};
