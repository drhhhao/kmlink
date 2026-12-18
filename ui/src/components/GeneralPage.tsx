import React, { useEffect, useState } from "react";
import type { AppSnapshot, UiCmd } from "../types/kmlink";
import { ArchSwitch } from "./Controls";
import {
  BrandWordmark,
  ChevronRightIcon,
  DualScreenBridgeIllustration,
  MinusIcon,
  PlusIcon,
  RefreshIcon,
} from "../lib/icons";
import { domEventToVk } from "../lib/hotkey";

interface GeneralPageProps {
  snap: AppSnapshot;
  resetSeq?: number;
  onCmd: (cmd: UiCmd) => Promise<{ ok: boolean; error?: string }>;
}

export const GeneralPage: React.FC<GeneralPageProps> = ({ snap, resetSeq = 0, onCmd }) => {
  const [capturing, setCapturing] = useState(false);
  const [badKey, setBadKey] = useState(false);
  const [hotkeyMenuOpen, setHotkeyMenuOpen] = useState(false);

  useEffect(() => {
    setCapturing(false);
    setBadKey(false);
    setHotkeyMenuOpen(false);
  }, [resetSeq]);

  useEffect(() => {
    if (!badKey) return;
    const t = window.setTimeout(() => setBadKey(false), 1500);
    return () => window.clearTimeout(t);
  }, [badKey]);

  useEffect(() => {
    if (!hotkeyMenuOpen) return;
    const onKey = (e: KeyboardEvent) => {
      if (e.key === "Escape") setHotkeyMenuOpen(false);
    };
    window.addEventListener("keydown", onKey);
    return () => window.removeEventListener("keydown", onKey);
  }, [hotkeyMenuOpen]);

  useEffect(() => {
    if (!capturing) return;
    const onKeyDown = (e: KeyboardEvent) => {
      e.preventDefault();
      e.stopPropagation();
      if (e.code === "Escape") {
        setCapturing(false);
        setBadKey(false);
        return;
      }
      const vk = domEventToVk(e.code, e.keyCode);
      if (vk === null) {
        setBadKey(true);
        return;
      }
      setCapturing(false);
      setBadKey(false);
      void onCmd({ cmd: "set_hotkey", vk });
    };
    window.addEventListener("keydown", onKeyDown, true);
    return () => window.removeEventListener("keydown", onKeyDown, true);
  }, [capturing, onCmd]);

  const supportsAutostart = snap.supports_autostart !== false;
  const supportsUpdater = snap.supports_updater !== false;
  const hotkeyOptions = snap.hotkey_options;

  const u = snap.update;
  const isChecking = u.state === "checking";
  const isAvail = u.state === "avail";
  const isDown = u.state === "down";
  const isRestart = u.state === "restart";
  const isFail = u.state === "fail";
  const isDone = u.state === "done";
  const isLatest = u.state === "latest";

  let updSub = "已是最新";
  if (!supportsUpdater) {
    updSub = "局域网双端互通";
  } else if (!snap.daemon_running) {
    updSub = "后台未运行";
  } else if (isChecking) {
    updSub = "正在检查更新…";
  } else if (isAvail) {
    updSub = snap.connected && !snap.peer_upd ? "对方需手动更新" : "可一键更新两台";
  } else if (isDown) {
    updSub = "正在下载，完成后重连";
  } else if (isRestart) {
    updSub = "正在重启并自动重连";
  } else if (isFail) {
    const shortErr = (u.error.split("（")[0] || "").trim().slice(0, 12);
    updSub = shortErr || "检查失败，请重试";
  } else if (isDone) {
    updSub = `已更新到 v${u.version || snap.app_version}`;
  } else if (!isLatest) {
    updSub = "自动检查新版本";
  }

  const peerVerSub = !snap.connected
    ? "未连接"
    : !supportsUpdater
      ? `${snap.peer_name} · 局域网互通`
      : snap.peer_upd
        ? `${snap.peer_name} · 同步更新`
        : `${snap.peer_name} · 需手动更新`;

  const maxAutoMB = snap.max_file_auto_fetch_mb;

  return (
    <div className="page-body">
      <section className="flat-table flush">
        {supportsAutostart && (
          <div className="flat-row gen-top">
            <div className="row-stack">
              <span className="row-t">开机自启</span>
              <span className="row-s">登录后台待命</span>
            </div>
            <div className="row-r">
              <ArchSwitch
                checked={snap.autostart}
                ariaLabel="开机自启"
                onChange={(v) => void onCmd({ cmd: "set_autostart", enabled: v })}
              />
            </div>
          </div>
        )}

        {snap.accessibility_granted !== undefined && (
          <div className="flat-row gen-top">
            <div className="row-stack">
              <span className="row-t">辅助功能</span>
              <span className="row-s">用于跨屏控制键鼠</span>
            </div>
            <div className="row-r">
              {snap.accessibility_granted ? (
                <span className="perm-ok">
                  <span className="dot ink-dot" />
                  <span>已授权</span>
                </span>
              ) : (
                <button
                  type="button"
                  className="ed-btn sm primary"
                  onClick={() => void onCmd({ cmd: "request_accessibility" })}
                >
                  前往授权
                </button>
              )}
            </div>
          </div>
        )}

        <div className="flat-row gen-top">
          <div className="row-stack">
            <span className="row-t">暂停热键</span>
            {badKey ? (
              <span className="row-s err">只能用功能键</span>
            ) : capturing ? (
              <span className="row-s accent">按功能键，Esc 取消</span>
            ) : (
              <span className="row-s">暂停跨屏，再按恢复</span>
            )}
          </div>
          <div className="row-r">
            {hotkeyOptions && hotkeyOptions.length > 0 ? (
              <div className="pop-anchor">
                <button
                  type="button"
                  className={`keycap ${hotkeyMenuOpen ? "capturing" : ""}`}
                  onClick={() => setHotkeyMenuOpen((o) => !o)}
                >
                  {!hotkeyMenuOpen && <span className="keycap-dot" />}
                  <span>{snap.hotkey_label}</span>
                </button>
                {hotkeyMenuOpen && (
                  <>
                    <div className="pop-backdrop" onClick={() => setHotkeyMenuOpen(false)} />
                    <div className="hotkey-menu" role="menu" aria-label="选择暂停热键">
                      {hotkeyOptions.map((opt) => (
                        <button
                          key={opt.code}
                          type="button"
                          role="menuitem"
                          className={`hotkey-opt ${opt.code === snap.hotkey_vk ? "active" : ""}`}
                          onClick={() => {
                            setHotkeyMenuOpen(false);
                            void onCmd({ cmd: "set_hotkey", vk: opt.code });
                          }}
                        >
                          {opt.label}
                        </button>
                      ))}
                    </div>
                  </>
                )}
              </div>
            ) : (
              <button
                type="button"
                className={`keycap ${badKey ? "bad" : capturing ? "capturing" : ""}`}
                onClick={() => {
                  setBadKey(false);
                  setCapturing((c) => !c);
                }}
                onBlur={() => setCapturing(false)}
              >
                {!badKey && !capturing && <span className="keycap-dot" />}
                <span>{badKey ? "无效按键" : capturing ? "按下功能键…" : snap.hotkey_label}</span>
              </button>
            )}
          </div>
        </div>

        {maxAutoMB !== undefined && (
          <div className="flat-row compact">
            <div className="row-stack">
              <span className="row-t">文件自动预取</span>
              <span className="row-s">超限后手动拉取</span>
            </div>
            <div className="row-r">
              <div className="stepper">
                <button
                  type="button"
                  className="step-btn"
                  aria-label="减小预取上限"
                  disabled={maxAutoMB <= 20}
                  onClick={() =>
                    void onCmd({ cmd: "set_max_file_auto_fetch_mb", mb: Math.max(20, maxAutoMB - 20) })
                  }
                >
                  <MinusIcon size={12} />
                </button>
                <span className="step-val readonly" style={{ minWidth: 60 }}>
                  {maxAutoMB} MB
                </span>
                <button
                  type="button"
                  className="step-btn"
                  aria-label="增大预取上限"
                  disabled={maxAutoMB >= 1000}
                  onClick={() =>
                    void onCmd({ cmd: "set_max_file_auto_fetch_mb", mb: Math.min(1000, maxAutoMB + 20) })
                  }
                >
                  <PlusIcon size={12} />
                </button>
              </div>
            </div>
          </div>
        )}
      </section>

      <section className="lime-hero">
        <div className="lime-hero-l">
          <div>
            <div className="lime-hero-brand">
              <BrandWordmark height={24} color="#151611" />
              <span className="ver-pill-dark">v{snap.app_version}</span>
              {supportsUpdater && isAvail && u.version && <span className="ver-pill-new">新版 {u.version}</span>}
              {supportsUpdater && (isDown || isRestart) && u.version && (
                <span className="ver-pill-new">→ {u.version}</span>
              )}
            </div>
            <div className={`lime-hero-sub ${supportsUpdater && isFail ? "err" : ""}`}>{updSub}</div>
          </div>

          {supportsUpdater && (
            <div className="lime-hero-actions">
              {isDown ? (
                <div className="prog-wrap">
                  <div className="prog-bar">
                    <div className="prog-fill" style={{ width: `${Math.max(4, u.pct)}%` }} />
                  </div>
                  <span className="slider-val" style={{ minWidth: 32 }}>
                    {u.pct}%
                  </span>
                </div>
              ) : isChecking || isRestart ? (
                <button type="button" className="ed-btn sm ink-solid" disabled>
                  <RefreshIcon size={12} className="spin" />
                  <span>{isRestart ? "重启中" : "检查中"}</span>
                </button>
              ) : isAvail ? (
                <button
                  type="button"
                  className="ed-btn sm ink-solid"
                  disabled={!snap.daemon_running}
                  onClick={() => void onCmd({ cmd: "start_update" })}
                >
                  <span>{snap.connected && !snap.peer_upd ? "更新本机" : "更新两台"}</span>
                  <ChevronRightIcon size={11} />
                </button>
              ) : (
                <button
                  type="button"
                  className="ed-btn sm ink-solid"
                  disabled={!snap.daemon_running}
                  onClick={() => void onCmd({ cmd: "check_update" })}
                >
                  <RefreshIcon size={12} />
                  <span>{isFail ? "重试" : "检查更新"}</span>
                  <ChevronRightIcon size={11} />
                </button>
              )}
            </div>
          )}
        </div>

        <div className="lime-hero-art">
          <DualScreenBridgeIllustration />
        </div>
      </section>

      <section className="about-rows">
        <div className="flat-row compact">
          <div className="row-stack">
            <span className="row-t">对方版本</span>
            <span className="row-s">{peerVerSub}</span>
          </div>
          <span className="mono-val">{snap.connected && snap.peer_app ? `v${snap.peer_app}` : "—"}</span>
        </div>
        <div className="flat-row compact">
          <div className="row-stack">
            <span className="row-t">传输加密</span>
            <span className="row-s">两台间全程加密</span>
          </div>
          <span className="mono-muted">ChaCha20-Poly1305</span>
        </div>
        <div className="flat-row compact">
          <div className="row-stack">
            <span className="row-t">开源许可</span>
            <span className="row-s">本地直连零云端</span>
          </div>
          <span className="mono-muted">GPL-3.0</span>
        </div>
      </section>

      <div className="page-foot">
        <span>跟随系统浅深外观</span>
        <button type="button" className="foot-link" onClick={() => void onCmd({ cmd: "open_config_dir" })}>
          <span>打开配置目录</span>
          <ChevronRightIcon size={12} />
        </button>
      </div>
    </div>
  );
};
