import React, { useRef } from "react";
import type { AppSnapshot, UiCmd } from "../types/kmlink";
import { ArchPillGroup, ArchSegmented, ArchSlider, ArchSwitch } from "./Controls";
import { AudioIcon, ClipIcon, KbdIcon, MouseIcon } from "../lib/icons";
import { buildAudioTargetInfo, makeAudioSelectCmd, normalizePeers } from "../lib/geom";

interface SharePageProps {
  snap: AppSnapshot;
  onCmd: (cmd: UiCmd) => Promise<{ ok: boolean; error?: string }>;
}

export const SharePage: React.FC<SharePageProps> = ({ snap, onCmd }) => {
  const peers = normalizePeers(snap);
  const isMulti = peers.length >= 2;
  const audioInfo = buildAudioTargetInfo(snap);
  const isMac = snap.platform === "macos";
  const lastVolPush = useRef(0);

  const handleVolumeInput = (v: number) => {
    const now = performance.now();
    if (now - lastVolPush.current >= 150) {
      lastVolPush.current = now;
      void onCmd({ cmd: "set_audio_volume", volume: v });
    }
  };

  const fileProg = snap.file_progress ?? null;
  const filePct =
    fileProg && fileProg.total_bytes > 0
      ? Math.min(100, Math.round((fileProg.done_bytes * 100) / fileProg.total_bytes))
      : 0;

  return (
    <div className="page-body">
      <div className="share-list">
        {/* Group 1: Mouse */}
        <section className="sec-block">
          <div className="sec-head">
            <div className="sec-head-l">
              <span className={`pastel-badge sm ${snap.share_mouse ? "sky" : "off"}`}>
                <MouseIcon size={13} />
              </span>
              <div className="row-inline">
                <span className="row-t">鼠标</span>
                <span className="row-s">推过边缘即跨屏</span>
              </div>
            </div>
            <ArchSwitch
              checked={snap.share_mouse}
              ariaLabel="鼠标共享"
              onChange={(v) => void onCmd({ cmd: "set_share", mouse: v })}
            />
          </div>
          <div className={`sec-row ${!snap.share_mouse ? "muted" : ""}`}>
            <div className="row-inline">
              <span className="row-t">移动速度</span>
              <span className="row-s">对方屏幕速度</span>
            </div>
            <ArchSlider
              min={isMac ? 0.3 : 0.5}
              max={isMac ? 3.0 : 2.0}
              step={0.05}
              tickAt={1.0}
              value={snap.mouse_speed}
              ariaLabel="鼠标移动速度"
              format={(v) => `${v.toFixed(1)}×`}
              onCommit={(v) => onCmd({ cmd: "set_mouse_speed", speed: v })}
            />
          </div>
          {snap.invert_wheel !== undefined && (
            <div className={`sec-row ${!snap.share_mouse ? "muted" : ""}`}>
              <div className="row-inline">
                <span className="row-t">反转滚轮</span>
                <span className="row-s">适配自然滚动</span>
              </div>
              <ArchSwitch
                checked={snap.invert_wheel}
                ariaLabel="反转滚轮"
                onChange={(v) => void onCmd({ cmd: "set_invert_wheel", enabled: v })}
              />
            </div>
          )}
        </section>

        {/* Group 2: Keyboard */}
        <section className="sec-block">
          <div className="sec-head">
            <div className="sec-head-l">
              <span className={`pastel-badge sm ${snap.share_keyboard ? "coral" : "off"}`}>
                <KbdIcon size={13} />
              </span>
              <div className="row-inline">
                <span className="row-t">键盘</span>
                <span className="row-s">同步输入到对方</span>
              </div>
            </div>
            <ArchSwitch
              checked={snap.share_keyboard}
              ariaLabel="键盘共享"
              onChange={(v) => void onCmd({ cmd: "set_share", keyboard: v })}
            />
          </div>
          <div className={`sec-row ${!snap.share_keyboard ? "muted" : ""}`}>
            <div className="row-inline">
              <span className="row-t">跟随鼠标</span>
              <span className="row-s">切屏自动带入</span>
            </div>
            <ArchSwitch
              checked={snap.kbd_follow}
              ariaLabel="键盘跟随鼠标"
              onChange={(v) => void onCmd({ cmd: "set_kbd_follow", enabled: v })}
            />
          </div>
          {snap.smart_modifiers !== undefined && (
            <div className={`sec-row ${!snap.share_keyboard ? "muted" : ""}`}>
              <div className="row-inline">
                <span className="row-t">修饰键互换</span>
                <span className="row-s">Ctrl 与 ⌘ 互换</span>
              </div>
              <ArchSwitch
                checked={snap.smart_modifiers}
                ariaLabel="修饰键互换"
                onChange={(v) => void onCmd({ cmd: "set_smart_modifiers", enabled: v })}
              />
            </div>
          )}
        </section>

        {/* Group 3: Audio */}
        <section className="sec-block">
          <div className="sec-head">
            <div className="sec-head-l">
              <span className={`pastel-badge sm ${snap.audio_enabled ? "pink" : "off"}`}>
                <AudioIcon size={13} />
              </span>
              <div className="row-inline">
                <span className="row-t">声音</span>
                <span className="row-s">{isMulti ? "多台声音互通" : "两台声音互通"}</span>
              </div>
            </div>
            <ArchSwitch
              checked={snap.audio_enabled}
              ariaLabel="声音互通"
              onChange={(v) => void onCmd({ cmd: "set_audio_toggle", enabled: v })}
            />
          </div>
          <div className={`sec-row tall ${audioInfo.usePills ? "audio-row-wrap" : ""} ${!snap.audio_enabled ? "muted" : ""}`}>
            <div className="row-inline">
              <span className="row-t">播放位置</span>
              <span className="row-s">{audioInfo.rowHint}</span>
            </div>
            {audioInfo.usePills ? (
              <ArchPillGroup
                options={audioInfo.shareOptions}
                value={audioInfo.selectedValue}
                ariaLabel="声音播放位置"
                onChange={(val) => void onCmd(makeAudioSelectCmd(snap, val))}
              />
            ) : (
              <ArchSegmented
                options={audioInfo.shareOptions}
                value={audioInfo.selectedValue}
                ariaLabel="声音播放位置"
                onChange={(val) => void onCmd(makeAudioSelectCmd(snap, val))}
              />
            )}
          </div>
          <div className={`sec-row ${!snap.audio_enabled ? "muted" : ""}`}>
            <div className="row-inline">
              <span className="row-t">对方音量</span>
              <span className="row-s">{isMulti ? "远程传来的音量" : "对方传来的音量"}</span>
            </div>
            <ArchSlider
              min={0}
              max={1}
              step={0.01}
              tickAt={0.5}
              value={snap.audio_volume}
              ariaLabel="对方音量"
              format={(v) => `${Math.round(v * 100)}%`}
              onInput={handleVolumeInput}
              onCommit={(v) => onCmd({ cmd: "set_audio_volume", volume: v })}
            />
          </div>
        </section>

        {/* Group 4: Clipboard */}
        <section className="sec-block">
          <div className="sec-head">
            <div className="sec-head-l">
              <span className={`pastel-badge sm ${snap.clip_enabled ? "lavender" : "off"}`}>
                <ClipIcon size={13} />
              </span>
              <div className="row-inline">
                <span className="row-t">剪贴板</span>
                <span className="row-s">{isMulti ? "多台复制粘贴" : "两边复制粘贴"}</span>
              </div>
            </div>
            <ArchSwitch
              checked={snap.clip_enabled}
              ariaLabel="剪贴板同步"
              onChange={(v) => void onCmd({ cmd: "set_clipboard", enabled: v })}
            />
          </div>
          {snap.supports_clip_images && (
            <div className={`sec-row ${!snap.clip_enabled ? "muted" : ""}`}>
              <div className="row-inline">
                <span className="row-t">同步图片</span>
                <span className="row-s">复制图片互传</span>
              </div>
              <ArchSwitch
                checked={snap.clip_images}
                ariaLabel="同步图片"
                onChange={(v) => void onCmd({ cmd: "set_clipboard", images: v })}
              />
            </div>
          )}
          <div className={`sec-row ${!snap.clip_enabled ? "muted" : ""}`}>
            <div className="row-inline">
              <span className="row-t">同步文件</span>
              <span className="row-s">粘贴时传文件</span>
            </div>
            <ArchSwitch
              checked={snap.clip_files}
              ariaLabel="同步文件"
              onChange={(v) => void onCmd({ cmd: "set_clipboard", files: v })}
            />
          </div>
          {snap.supports_clip_notify !== false && (
            <div className={`sec-row ${!snap.clip_enabled ? "muted" : ""}`}>
              <div className="row-inline">
                <span className="row-t">复制提示</span>
                <span className="row-s">复制后弹提示</span>
              </div>
              <ArchSwitch
                checked={snap.clip_notify}
                ariaLabel="复制提示"
                onChange={(v) => void onCmd({ cmd: "set_clipboard", notify: v })}
              />
            </div>
          )}
          {fileProg ? (
            <div className="sec-row">
              <div className="row-inline">
                <span className="row-t">接收中</span>
                <span className="row-s" title={fileProg.label}>
                  {fileProg.label}
                </span>
              </div>
              <div className="prog-wrap">
                <div className="prog-bar" style={{ width: 84 }}>
                  <div className="prog-fill" style={{ width: `${Math.max(4, filePct)}%` }} />
                </div>
                <button
                  type="button"
                  className="ed-btn sm"
                  onClick={() => void onCmd({ cmd: "cancel_file_fetch" })}
                >
                  取消
                </button>
              </div>
            </div>
          ) : snap.pending_file_offer ? (
            <div className="sec-row">
              <div className="row-inline">
                <span className="row-t">待拉取文件</span>
                <span className="row-s" title={snap.pending_file_offer.label}>
                  {snap.pending_file_offer.label}
                </span>
              </div>
              <button
                type="button"
                className="ed-btn sm primary"
                onClick={() => void onCmd({ cmd: "fetch_pending_files" })}
              >
                下载并复制
              </button>
            </div>
          ) : null}
        </section>
      </div>
    </div>
  );
};
