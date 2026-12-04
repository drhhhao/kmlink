import React from "react";
import ReactDOM from "react-dom/client";
import "./styles/tokens.css";
import "./styles/app.css";
import "./styles/tray.css";
import "./styles/multi.css";
import { SettingsApp } from "./components/SettingsApp";
import { TrayApp } from "./components/TrayApp";

const params = new URLSearchParams(window.location.search);
const mode = params.get("window") === "tray" ? "tray" : "settings";

// 禁用非开发模式下的右键默认菜单与 F5 / Ctrl+R / F3 / F7 / Ctrl+F / Ctrl+P 浏览器快捷键
// （使用冒泡阶段，不影响通用页捕获阶段的热键录制）
window.addEventListener("contextmenu", (e) => {
  if (!(e.target instanceof HTMLInputElement)) {
    e.preventDefault();
  }
});

if (!import.meta.env.DEV) {
  window.addEventListener("keydown", (e) => {
    const mod = e.ctrlKey || e.metaKey;
    if (
      e.key === "F5" ||
      e.key === "F3" ||
      e.key === "F7" ||
      (mod && ["r", "R", "f", "F", "p", "P"].includes(e.key))
    ) {
      e.preventDefault();
    }
  });
}

ReactDOM.createRoot(document.getElementById("root")!).render(
  <React.StrictMode>{mode === "tray" ? <TrayApp /> : <SettingsApp />}</React.StrictMode>
);
