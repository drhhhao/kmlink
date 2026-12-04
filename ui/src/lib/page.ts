import type { AppSnapshot, PageId } from "../types/kmlink";

/**
 * 严格解析页面名称（兼容旧版 settings.rs 的 mouse/kbd/audio/clip 别名）。
 * 空值或未知名称返回 null，供调用方回落到首次启动默认页判定。
 */
export function parsePageStrict(raw: string | null | undefined): PageId | null {
  switch ((raw || "").trim().toLowerCase()) {
    case "space":
    case "mouse":
      return "space";
    case "share":
    case "kbd":
    case "audio":
    case "clip":
      return "share";
    case "conn":
      return "conn";
    case "general":
      return "general";
    case "logs":
      return "logs";
    default:
      return null;
  }
}

/**
 * 计算设置窗口初始页（与旧版 settings.rs 保持一致）：
 * 1. 若 URL `?page=` 或启动参数/环境变量 `meta.initial_page` 显式指定了有效页面，优先使用；
 * 2. 否则若为首次未配对状态（未连接、非 USB 直连且未配置对方地址），默认打开 `"conn"` 页以便直接查看配对密钥与填写对方 IP；
 * 3. 其余情况默认打开 `"space"` 页。
 */
export function resolveInitialPage(
  urlPage: string | null | undefined,
  metaInitialPage: string | null | undefined,
  snap: Pick<AppSnapshot, "connected" | "via_usb" | "peer_config">
): PageId {
  const explicit = parsePageStrict(urlPage) ?? parsePageStrict(metaInitialPage);
  if (explicit) return explicit;
  if (!snap.connected && !snap.via_usb && snap.peer_config.trim() === "") {
    return "conn";
  }
  return "space";
}
