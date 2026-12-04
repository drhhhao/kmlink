/** 与后台 `ipc::hotkey_ok` / `settings::hotkey_ok` 完全一致的功能键校验。 */
export function hotkeyOk(vk: number): boolean {
  return vk === 0x91 || vk === 0x13 || vk === 0x2d || vk === 0x90 || (vk >= 0x70 && vk <= 0x87);
}

export function hotkeyName(vk: number): string {
  switch (vk) {
    case 0x91:
      return "Scroll Lock";
    case 0x13:
      return "Pause";
    case 0x2d:
      return "Insert";
    case 0x90:
      return "Num Lock";
    default:
      if (vk >= 0x70 && vk <= 0x87) {
        return `F${vk - 0x6f}`;
      }
      return `键 0x${vk.toString(16).toUpperCase().padStart(2, "0")}`;
  }
}

/** 将 DOM KeyboardEvent.code / keyCode 映射为 Windows 虚拟键码（用于录键）。 */
export function domEventToVk(code: string, keyCode?: number): number | null {
  switch (code) {
    case "ScrollLock":
      return 0x91;
    case "Pause":
      return 0x13;
    case "Insert":
      return 0x2d;
    case "NumLock":
      return 0x90;
    default: {
      const m = /^F(\d{1,2})$/.exec(code);
      if (m) {
        const n = Number(m[1]);
        if (n >= 1 && n <= 24) return 0x6f + n;
      }
      if (typeof keyCode === "number" && hotkeyOk(keyCode)) {
        return keyCode;
      }
      return null;
    }
  }
}
