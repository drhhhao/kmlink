import AppKit
import CoreFoundation
import Foundation
import KMLinkCore
import WebKit

// MARK: - Wire DTOs (1:1 aligned with kmlink/ui/src/types/kmlink.ts & Contract #8)

private struct WireMonitorInfo: Encodable {
    let l: Int32
    let t: Int32
    let r: Int32
    let b: Int32
    let dpi: UInt32?
    let primary: Bool
    let key: String
    let hidden: Bool
    let orientation: UInt16
}

private struct WirePendingRotation: Encodable {
    let node_id: String
    let node_num: UInt8
    let node_name: String
    let role_label: String
    let orientation: UInt16
    let prev_orientation: UInt16
    let expires_at_ms: UInt64
    let total_ms: UInt32
}

private struct WireLayoutState: Encodable {
    let side: String
    let offset: Int32
    let scale: Double
}

private struct WireCanvasSnapshot: Encodable {
    let rev: UInt64
    let local_pos: NodePos
}

private struct WirePeerSnapshot: Encodable {
    let id: String
    let num: UInt8
    let name: String
    let config_addr: String
    let addr: String
    let connected: Bool
    let via_usb: Bool
    let source: String
    let app_version: String
    let caps: UInt32
    let supports_multi: Bool
    let supports_upd: Bool
    let supports_monitor_shield: Bool
    let supports_rotate: Bool
    let supports_calibrate: Bool
    let monitors: [WireMonitorInfo]
    let hidden_monitors: [WireMonitorInfo]
    let monitors_known: Bool
    let pos: NodePos
    let driving: Bool
    let driven_by: Bool
    let kbd_out: Bool
    let paused: Bool
    let last_error: String
}

private struct WireDisconnectedPeer: Encodable {
    let id: String
    let name: String
    let addr: String
    let source: String
}

private struct WireUpdateInfo: Encodable {
    let state: String
    let version: String
    let pct: UInt8
    let error: String
}

private struct WireLogEntry: Encodable {
    let id: UInt64
    let timestamp: String
    let message: String
}

private struct WireFileProgress: Encodable {
    let label: String
    let done_bytes: UInt64
    let total_bytes: UInt64
}

private struct WirePendingFileOffer: Encodable {
    let label: String
    let bytes: UInt64
}

private struct WireHotkeyOption: Encodable {
    let code: UInt16
    let label: String
}

private struct WireAppSnapshot: Encodable {
    let daemon_running: Bool
    let app_version: String

    let connected: Bool
    let paused: Bool
    let via_usb: Bool
    let peer_name: String
    let peer_addr: String
    let peer_app: String
    let peer_upd: Bool
    let last_error: String
    let kbd_out: Bool

    let local_name: String
    let local_ips: [String]
    let port: UInt16
    let me_one: Bool
    let local_num: UInt8
    let peer_num: UInt8

    let peer_config: String
    let key: String

    let local_monitors: [WireMonitorInfo]
    let local_hidden_monitors: [WireMonitorInfo]
    let peer_monitors: [WireMonitorInfo]
    let peer_known: Bool
    let layout: WireLayoutState

    let share_mouse: Bool
    let share_keyboard: Bool
    let mouse_speed: Double
    let kbd_follow: Bool

    let audio_enabled: Bool
    let audio_slot: Int
    let audio_last_slot: Int
    let audio_hint: String
    let audio_volume: Float

    let clip_enabled: Bool
    let clip_files: Bool
    let clip_notify: Bool
    let clip_images: Bool

    let autostart: Bool
    let hotkey_vk: UInt16
    let hotkey_label: String

    let update: WireUpdateInfo

    // macOS platform capabilities & diagnostics
    let platform: String
    let accessibility_granted: Bool
    let invert_wheel: Bool
    let smart_modifiers: Bool
    let max_file_auto_fetch_mb: UInt32
    let hotkey_options: [WireHotkeyOption]
    let supports_autostart: Bool
    let supports_updater: Bool
    let supports_clip_notify: Bool
    let supports_clip_images: Bool
    let supports_port_edit: Bool
    let supports_logs_tab: Bool
    let file_progress: WireFileProgress?
    let pending_file_offer: WirePendingFileOffer?
    let logs: [WireLogEntry]

    // Multi-PC extensions (Contract #8)
    let local_id: String
    let connected_count: UInt32
    let supports_multi: Bool
    let canvas: WireCanvasSnapshot
    let peers: [WirePeerSnapshot]
    let disconnected_peers: [WireDisconnectedPeer]
    let audio_target: String
    let audio_last_target: String
    let supports_local_rotate: Bool
    let pending_rotation: WirePendingRotation?
}

private struct WireCmdReply: Encodable {
    let ok: Bool
    let error: String?
    let snapshot: WireAppSnapshot?
}

private struct WireInitialMeta: Encodable {
    let dark: Bool
    let theme_locked: Bool
    let initial_page: String?
    let daemon_mode: Bool
    let platform: String
}

// MARK: - Local Asset URL Scheme Handler (kmlink-app://app/...)

@MainActor
final class LocalWebSchemeHandler: NSObject, WKURLSchemeHandler {
    static let scheme = "kmlink-app"
    private let webRoot: URL

    init(webRoot: URL) {
        self.webRoot = webRoot.standardizedFileURL
        super.init()
    }

    func webView(_ webView: WKWebView, start urlSchemeTask: any WKURLSchemeTask) {
        guard let url = urlSchemeTask.request.url else {
            urlSchemeTask.didFailWithError(NSError(domain: NSURLErrorDomain, code: NSURLErrorBadURL))
            return
        }

        var rawPath = url.path
        if rawPath.isEmpty || rawPath == "/" {
            rawPath = "/index.html"
        }
        let relPath = rawPath.hasPrefix("/") ? String(rawPath.dropFirst()) : rawPath
        let target = webRoot.appendingPathComponent(relPath).standardizedFileURL
        let rootPrefix = webRoot.path.hasSuffix("/") ? webRoot.path : (webRoot.path + "/")

        guard target.path == webRoot.path || target.path.hasPrefix(rootPrefix),
              let data = try? Data(contentsOf: target) else {
            let body = Data("Not Found".utf8)
            if let resp = HTTPURLResponse(
                url: url,
                statusCode: 404,
                httpVersion: "HTTP/1.1",
                headerFields: [
                    "Content-Type": "text/plain; charset=utf-8",
                    "Content-Length": "\(body.count)",
                ]
            ) {
                urlSchemeTask.didReceive(resp)
                urlSchemeTask.didReceive(body)
                urlSchemeTask.didFinish()
            } else {
                urlSchemeTask.didFailWithError(NSError(domain: NSURLErrorDomain, code: NSURLErrorFileDoesNotExist))
            }
            return
        }

        let mime = Self.mimeType(for: target.pathExtension)
        if let resp = HTTPURLResponse(
            url: url,
            statusCode: 200,
            httpVersion: "HTTP/1.1",
            headerFields: [
                "Content-Type": mime,
                "Content-Length": "\(data.count)",
                "Cache-Control": "no-cache",
            ]
        ) {
            urlSchemeTask.didReceive(resp)
            urlSchemeTask.didReceive(data)
            urlSchemeTask.didFinish()
        } else {
            urlSchemeTask.didFailWithError(NSError(domain: NSURLErrorDomain, code: NSURLErrorUnknown))
        }
    }

    func webView(_ webView: WKWebView, stop urlSchemeTask: any WKURLSchemeTask) {
        // Local reads complete synchronously above.
    }

    private static func mimeType(for ext: String) -> String {
        switch ext.lowercased() {
        case "html", "htm": return "text/html; charset=utf-8"
        case "js", "mjs": return "application/javascript; charset=utf-8"
        case "css": return "text/css; charset=utf-8"
        case "json": return "application/json; charset=utf-8"
        case "svg": return "image/svg+xml"
        case "png": return "image/png"
        case "jpg", "jpeg": return "image/jpeg"
        case "ico": return "image/x-icon"
        case "woff2": return "font/woff2"
        case "woff": return "font/woff"
        case "ttf": return "font/ttf"
        default: return "application/octet-stream"
        }
    }
}

// MARK: - Retain-Cycle-Free Script Message Forwarder

@MainActor
private final class WeakScriptMessageHandler: NSObject, WKScriptMessageHandler {
    weak var target: (any WKScriptMessageHandler)?

    init(target: any WKScriptMessageHandler) {
        self.target = target
        super.init()
    }

    func userContentController(_ userContentController: WKUserContentController, didReceive message: WKScriptMessage) {
        target?.userContentController(userContentController, didReceive: message)
    }
}

// MARK: - Host Callbacks Protocol

@MainActor
protocol WebBridgeHost: AnyObject {
    func webBridgeIsDark() -> Bool
    func webBridgeInitialPage() -> String?
    func webBridgeMinimizeSettings()
    func webBridgeCloseSettings()
    func webBridgeStartWindowDrag()
    func webBridgeHideTray()
    func webBridgeOpenSettings()
    func webBridgeResizeTray(height: CGFloat)
    func webBridgeWindowReady(label: String, height: CGFloat?)
    func webBridgeSyncTheme(dark: Bool)
    func webBridgeQuit()
}

// MARK: - Shared React Frontend Bridge for macOS WKWebView

@MainActor
final class WebBridge: NSObject, WKScriptMessageHandler, WKNavigationDelegate {
    private static let handlerName = "kmlink"
    private static let concealedPasteboardType = NSPasteboard.PasteboardType("org.nspasteboard.ConcealedType")
    private static let transientPasteboardType = NSPasteboard.PasteboardType("org.nspasteboard.TransientType")

    private let controller: KMLinkController
    private weak var host: (any WebBridgeHost)?
    private let webRoot: URL?
    private let devServerURL: URL?
    private let encoder = JSONEncoder()

    private struct WeakWebView {
        weak var view: WKWebView?
    }
    private var webViews: [WeakWebView] = []

    init(controller: KMLinkController, host: any WebBridgeHost) {
        self.controller = controller
        self.host = host
        if let rawDev = ProcessInfo.processInfo.environment["KMLINK_DEV_URL"],
           let url = URL(string: rawDev), !rawDev.isEmpty {
            self.devServerURL = url
        } else {
            self.devServerURL = nil
        }
        self.webRoot = Self.resolveWebRoot()
        super.init()
    }

    /// Creates a configured WKWebView for `"settings"` or `"tray"` and loads the shared React app.
    func makeWebView(windowKind: String, frame: NSRect) -> WKWebView {
        let cfg = WKWebViewConfiguration()
        cfg.defaultWebpagePreferences.allowsContentJavaScript = true
        let ucc = WKUserContentController()
        ucc.add(WeakScriptMessageHandler(target: self), name: Self.handlerName)
        cfg.userContentController = ucc

        if let root = webRoot {
            cfg.setURLSchemeHandler(LocalWebSchemeHandler(webRoot: root), forURLScheme: LocalWebSchemeHandler.scheme)
        }

        let wv = WKWebView(frame: frame, configuration: cfg)
        wv.navigationDelegate = self
        wv.setValue(false, forKey: "drawsBackground")
        wv.allowsBackForwardNavigationGestures = false
        wv.allowsMagnification = false
        #if DEBUG
        if #available(macOS 13.3, *) {
            wv.isInspectable = true
        }
        #endif

        webViews.removeAll { $0.view == nil }
        webViews.append(WeakWebView(view: wv))
        loadFrontend(into: wv, windowKind: windowKind)
        return wv
    }

    private func loadFrontend(into webView: WKWebView, windowKind: String) {
        if let devURL = devServerURL {
            var comps = URLComponents(url: devURL, resolvingAgainstBaseURL: false)
            comps?.path = "/index.html"
            comps?.queryItems = [URLQueryItem(name: "window", value: windowKind)]
            if let finalURL = comps?.url {
                webView.load(URLRequest(url: finalURL))
                return
            }
        }
        if webRoot != nil,
           let url = URL(string: "\(LocalWebSchemeHandler.scheme)://app/index.html?window=\(windowKind)") {
            webView.load(URLRequest(url: url))
            return
        }
        let fallbackHTML = """
        <!doctype html>
        <html lang="zh-CN">
        <head><meta charset="utf-8"><style>
        body { font-family: -apple-system, BlinkMacSystemFont, "PingFang SC", sans-serif;
               margin: 0; padding: 24px; background: #FCFBF7; color: #1B201C; font-size: 13px; line-height: 1.6; }
        code { font-family: "SF Mono", Menlo, monospace; background: #EFECE3; padding: 2px 5px; border-radius: 4px; }
        </style></head>
        <body>
          <h3>未找到共享前端产物 (ui/dist)</h3>
          <p>请先在仓库根目录执行 <code>npm --prefix ui run build</code>，或运行 <code>macos/scripts/bundle.sh</code> 打包。</p>
        </body></html>
        """
        webView.loadHTMLString(fallbackHTML, baseURL: nil)
    }

    // MARK: - Pushing Events to WebViews

    func broadcastSnapshot() {
        let snap = buildSnapshot()
        guard let json = encodeJSON(snap) else { return }
        broadcastEvent(name: "kmlink:snapshot", jsonPayload: json)
    }

    func broadcastTheme(dark: Bool) {
        broadcastEvent(name: "kmlink:theme", jsonPayload: dark ? "true" : "false")
    }

    func emitEvent(to webView: WKWebView?, name: String, jsonPayload: String = "null") {
        guard let webView else { return }
        let safeName = encodeJSON(name) ?? "\"\""
        let js = "window.__KMLINK_MAC__&&window.__KMLINK_MAC__.receiveEvent(\(safeName),\(jsonPayload));"
        webView.evaluateJavaScript(js, completionHandler: nil)
    }

    private func broadcastEvent(name: String, jsonPayload: String) {
        webViews.removeAll { $0.view == nil }
        for box in webViews {
            emitEvent(to: box.view, name: name, jsonPayload: jsonPayload)
        }
    }

    // MARK: - WKNavigationDelegate

    func webView(
        _ webView: WKWebView,
        decidePolicyFor navigationAction: WKNavigationAction,
        decisionHandler: @escaping @MainActor @Sendable (WKNavigationActionPolicy) -> Void
    ) {
        guard let url = navigationAction.request.url else {
            decisionHandler(.allow)
            return
        }
        let scheme = (url.scheme ?? "").lowercased()
        if scheme == LocalWebSchemeHandler.scheme || scheme == "about" {
            decisionHandler(.allow)
            return
        }
        if let dev = devServerURL, url.host == dev.host, url.port == dev.port {
            decisionHandler(.allow)
            return
        }
        if scheme == "http" || scheme == "https" {
            NSWorkspace.shared.open(url)
        }
        decisionHandler(.cancel)
    }

    // MARK: - WKScriptMessageHandler

    func userContentController(_ userContentController: WKUserContentController, didReceive message: WKScriptMessage) {
        guard message.name == Self.handlerName,
              let webView = message.webView,
              let body = message.body as? [String: Any],
              let reqId = Self.jsonInt(body["id"]),
              let method = body["method"] as? String else {
            return
        }
        let args = (body["args"] as? [String: Any]) ?? [:]

        switch method {
        case "get_snapshot":
            replyOK(webView: webView, id: reqId, value: buildSnapshot())

        case "send_command":
            let cmdDict = (args["cmd"] as? [String: Any]) ?? [:]
            let reply = handleCommand(cmdDict)
            replyOK(webView: webView, id: reqId, value: reply)
            if reply.snapshot != nil {
                broadcastSnapshot()
            }

        case "get_initial_meta":
            let meta = WireInitialMeta(
                dark: host?.webBridgeIsDark() ?? false,
                theme_locked: Self.forcedThemeDark() != nil,
                initial_page: host?.webBridgeInitialPage(),
                daemon_mode: true,
                platform: "macos"
            )
            replyOK(webView: webView, id: reqId, value: meta)

        case "win_minimize":
            host?.webBridgeMinimizeSettings()
            replyNull(webView: webView, id: reqId)

        case "win_close":
            host?.webBridgeCloseSettings()
            replyNull(webView: webView, id: reqId)

        case "start_window_drag":
            host?.webBridgeStartWindowDrag()
            replyNull(webView: webView, id: reqId)

        case "hide_tray":
            host?.webBridgeHideTray()
            replyNull(webView: webView, id: reqId)

        case "open_settings_from_tray":
            host?.webBridgeOpenSettings()
            replyNull(webView: webView, id: reqId)

        case "resize_tray":
            if let h = Self.jsonDouble(args["height"]), h.isFinite {
                host?.webBridgeResizeTray(height: CGFloat(h))
            }
            replyNull(webView: webView, id: reqId)

        case "window_ready":
            let label = (args["label"] as? String) ?? "settings"
            let h = Self.jsonDouble(args["height"]).flatMap { $0.isFinite ? CGFloat($0) : nil }
            host?.webBridgeWindowReady(label: label, height: h)
            replyNull(webView: webView, id: reqId)

        case "copy_text":
            let text = (args["text"] as? String) ?? ""
            let secret = Self.jsonBool(args["secret"]) ?? false
            let ok = copyTextToPasteboard(text, secret: secret)
            replyOK(webView: webView, id: reqId, value: ok)

        case "sync_window_theme":
            if let dark = Self.jsonBool(args["dark"]) {
                host?.webBridgeSyncTheme(dark: dark)
            }
            replyNull(webView: webView, id: reqId)

        default:
            replyError(webView: webView, id: reqId, message: "Unknown bridge method: \(method)")
        }
    }

    // MARK: - Command Dispatch

    private func handleCommand(_ cmd: [String: Any]) -> WireCmdReply {
        guard let name = cmd["cmd"] as? String else {
            return WireCmdReply(ok: false, error: "缺少命令名", snapshot: nil)
        }

        switch name {
        case "get_snapshot":
            return WireCmdReply(ok: true, error: nil, snapshot: buildSnapshot())

        case "set_pause":
            if let p = Self.jsonBool(cmd["paused"]) {
                controller.setPaused(p)
            }
            return WireCmdReply(ok: true, error: nil, snapshot: buildSnapshot())

        case "set_peer_pause":
            let id = (cmd["id"] as? String) ?? ""
            guard let p = Self.jsonBool(cmd["paused"]) else {
                return WireCmdReply(ok: false, error: "参数无效", snapshot: nil)
            }
            if let err = controller.setPeerPause(id: id, paused: p) {
                return WireCmdReply(ok: false, error: err, snapshot: nil)
            }
            return WireCmdReply(ok: true, error: nil, snapshot: buildSnapshot())

        case "set_share":
            let m = Self.jsonBool(cmd["mouse"])
            let k = Self.jsonBool(cmd["keyboard"])
            controller.setShare(mouse: m, keyboard: k)
            return WireCmdReply(ok: true, error: nil, snapshot: buildSnapshot())

        case "set_mouse_speed":
            if let spd = Self.jsonDouble(cmd["speed"]), spd.isFinite {
                var c = controller.config
                c.input.speed = min(max(spd, 0.3), 3.0)
                controller.applySettings(c)
            }
            return WireCmdReply(ok: true, error: nil, snapshot: buildSnapshot())

        case "set_kbd_follow":
            if let en = Self.jsonBool(cmd["enabled"]) {
                var c = controller.config
                c.input.kbdFollow = en
                controller.applySettings(c)
            }
            return WireCmdReply(ok: true, error: nil, snapshot: buildSnapshot())

        case "set_invert_wheel":
            if let en = Self.jsonBool(cmd["enabled"]) {
                var c = controller.config
                c.input.invertWheel = en
                controller.applySettings(c)
            }
            return WireCmdReply(ok: true, error: nil, snapshot: buildSnapshot())

        case "set_smart_modifiers":
            if let en = Self.jsonBool(cmd["enabled"]) {
                var c = controller.config
                c.input.smartModifiers = en
                controller.applySettings(c)
            }
            return WireCmdReply(ok: true, error: nil, snapshot: buildSnapshot())

        case "set_audio_slot":
            if let slot = Self.jsonInt(cmd["slot"]) {
                controller.setAudioSlot(slot)
            }
            return WireCmdReply(ok: true, error: nil, snapshot: buildSnapshot())

        case "set_audio_target":
            let target = (cmd["target"] as? String) ?? ""
            if let err = controller.setAudioTarget(target) {
                return WireCmdReply(ok: false, error: err, snapshot: nil)
            }
            return WireCmdReply(ok: true, error: nil, snapshot: buildSnapshot())

        case "set_audio_toggle":
            if let en = Self.jsonBool(cmd["enabled"]) {
                controller.setAudioToggle(en)
            }
            return WireCmdReply(ok: true, error: nil, snapshot: buildSnapshot())

        case "set_audio_volume":
            if let v = Self.jsonDouble(cmd["volume"]), v.isFinite {
                controller.setAudioVolume(Float(min(max(v, 0.0), 1.0)))
            }
            return WireCmdReply(ok: true, error: nil, snapshot: buildSnapshot())

        case "set_clipboard":
            var c = controller.config
            if let en = Self.jsonBool(cmd["enabled"]) { c.clipboard.enabled = en }
            if let files = Self.jsonBool(cmd["files"]) { c.clipboard.files = files }
            if let images = Self.jsonBool(cmd["images"]) { c.clipboard.images = images }
            controller.applySettings(c)
            return WireCmdReply(ok: true, error: nil, snapshot: buildSnapshot())

        case "set_layout":
            let side = (cmd["side"] as? String).flatMap { Side(rawValue: $0.lowercased()) }
            let offset = Self.jsonInt(cmd["offset"]).map { Int32(clamping: $0) }
            let scale = Self.jsonDouble(cmd["scale"]).map { min(max($0, 0.25), 4.0) }
            controller.setLayout(side: side, offset: offset, scale: scale)
            return WireCmdReply(ok: true, error: nil, snapshot: buildSnapshot())

        case "set_canvas":
            guard let rawNodes = cmd["nodes"] as? [String: Any] else {
                return WireCmdReply(ok: false, error: "缺少画布节点数据", snapshot: nil)
            }
            var parsed: [String: NodePos] = [:]
            for (nid, val) in rawNodes {
                guard let obj = val as? [String: Any],
                      let x = Self.jsonDouble(obj["x"]), x.isFinite,
                      let y = Self.jsonDouble(obj["y"]), y.isFinite else {
                    continue
                }
                let sc = Self.jsonDouble(obj["scale"]) ?? 1.0
                let ix = Int32(min(max(x.rounded(), Double(-KMProto.maxCoord)), Double(KMProto.maxCoord)))
                let iy = Int32(min(max(y.rounded(), Double(-KMProto.maxCoord)), Double(KMProto.maxCoord)))
                parsed[nid] = NodePos(x: ix, y: iy, scale: sc).sanitized()
            }
            controller.setCanvas(nodes: parsed)
            return WireCmdReply(ok: true, error: nil, snapshot: buildSnapshot())

        case "set_canvas_node":
            guard let id = cmd["id"] as? String,
                  let x = Self.jsonDouble(cmd["x"]), x.isFinite,
                  let y = Self.jsonDouble(cmd["y"]), y.isFinite else {
                return WireCmdReply(ok: false, error: "参数无效", snapshot: nil)
            }
            let sc = Self.jsonDouble(cmd["scale"]) ?? 1.0
            let ix = Int32(min(max(x.rounded(), Double(-KMProto.maxCoord)), Double(KMProto.maxCoord)))
            let iy = Int32(min(max(y.rounded(), Double(-KMProto.maxCoord)), Double(KMProto.maxCoord)))
            if let err = controller.setCanvasNode(id: id, x: ix, y: iy, scale: sc) {
                return WireCmdReply(ok: false, error: err, snapshot: nil)
            }
            return WireCmdReply(ok: true, error: nil, snapshot: buildSnapshot())

        case "set_local_name":
            guard let raw = cmd["name"] as? String,
                  let clean = Self.cleanDeviceName(raw) else {
                return WireCmdReply(ok: false, error: "名字不能为空且最多 16 字", snapshot: nil)
            }
            controller.setLocalName(clean)
            return WireCmdReply(ok: true, error: nil, snapshot: buildSnapshot())

        case "rename_peer":
            guard let raw = cmd["name"] as? String,
                  let clean = Self.cleanDeviceName(raw) else {
                return WireCmdReply(ok: false, error: "名字不能为空且最多 16 字", snapshot: nil)
            }
            guard controller.renamePeer(clean) else {
                return WireCmdReply(ok: false, error: "未连接对方", snapshot: nil)
            }
            return WireCmdReply(ok: true, error: nil, snapshot: buildSnapshot())

        case "rename_peer_by_id":
            guard let id = cmd["id"] as? String, !id.isEmpty,
                  let raw = cmd["name"] as? String,
                  let clean = Self.cleanDeviceName(raw) else {
                return WireCmdReply(ok: false, error: "名字不能为空且最多 16 字", snapshot: nil)
            }
            if let err = controller.renamePeer(id: id, name: clean) {
                return WireCmdReply(ok: false, error: err, snapshot: nil)
            }
            return WireCmdReply(ok: true, error: nil, snapshot: buildSnapshot())

        case "set_peer_addr":
            let raw = (cmd["peer"] as? String) ?? ""
            if let err = controller.setLegacyPeerAddr(raw) {
                return WireCmdReply(ok: false, error: err, snapshot: nil)
            }
            return WireCmdReply(ok: true, error: nil, snapshot: buildSnapshot())

        case "add_peer":
            let raw = (cmd["addr"] as? String) ?? ""
            if let err = controller.addPeer(addr: raw) {
                return WireCmdReply(ok: false, error: err, snapshot: nil)
            }
            return WireCmdReply(ok: true, error: nil, snapshot: buildSnapshot())

        case "remove_peer":
            let id = (cmd["id"] as? String) ?? ""
            let addr = cmd["addr"] as? String
            controller.removePeer(id: id, addr: addr)
            return WireCmdReply(ok: true, error: nil, snapshot: buildSnapshot())

        case "reconnect_peer":
            let id = (cmd["id"] as? String) ?? ""
            let addr = cmd["addr"] as? String
            if let err = controller.reconnectPeer(id: id, addr: addr) {
                return WireCmdReply(ok: false, error: err, snapshot: nil)
            }
            return WireCmdReply(ok: true, error: nil, snapshot: buildSnapshot())

        case "forget_disconnected_peer":
            let id = (cmd["id"] as? String) ?? ""
            let addr = cmd["addr"] as? String
            if let err = controller.forgetDisconnectedPeer(id: id, addr: addr) {
                return WireCmdReply(ok: false, error: err, snapshot: nil)
            }
            return WireCmdReply(ok: true, error: nil, snapshot: buildSnapshot())

        case "set_monitor_hidden":
            let nodeId = (cmd["node_id"] as? String) ?? ""
            let key = (cmd["key"] as? String) ?? ""
            guard let hidden = Self.jsonBool(cmd["hidden"]) else {
                return WireCmdReply(ok: false, error: "参数无效", snapshot: nil)
            }
            if let err = controller.setMonitorHidden(nodeId: nodeId, key: key, hidden: hidden) {
                return WireCmdReply(ok: false, error: err, snapshot: nil)
            }
            return WireCmdReply(ok: true, error: nil, snapshot: buildSnapshot())

        case "restore_all_monitors":
            if let err = controller.restoreAllMonitors() {
                return WireCmdReply(ok: false, error: err, snapshot: nil)
            }
            return WireCmdReply(ok: true, error: nil, snapshot: buildSnapshot())

        case "set_monitor_orientation":
            let nodeId = (cmd["node_id"] as? String) ?? ""
            let key = (cmd["key"] as? String) ?? ""
            let deg = UInt16(max(0, min(360, Self.jsonInt(cmd["orientation"]) ?? 0)))
            if let err = controller.setMonitorOrientation(nodeId: nodeId, key: key, orientation: deg) {
                return WireCmdReply(ok: false, error: err, snapshot: nil)
            }
            return WireCmdReply(ok: true, error: nil, snapshot: buildSnapshot())

        case "confirm_monitor_orientation":
            let nodeId = (cmd["node_id"] as? String) ?? ""
            let keep = Self.jsonBool(cmd["keep"]) ?? false
            controller.confirmMonitorOrientation(nodeId: nodeId, keep: keep)
            return WireCmdReply(ok: true, error: nil, snapshot: buildSnapshot())

        case "start_calibration":
            let peerId = (cmd["peer_id"] as? String) ?? ""
            let axis = cmd["axis"] as? String
            let dual = Self.jsonBool(cmd["dual"])
            if let err = controller.startCalibration(peerId: peerId, axis: axis, dual: dual) {
                return WireCmdReply(ok: false, error: err, snapshot: nil)
            }
            return WireCmdReply(ok: true, error: nil, snapshot: buildSnapshot())

        case "start_local_calibration":
            let nodeId = (cmd["node_id"] as? String) ?? ""
            let axis = cmd["axis"] as? String
            if let err = controller.startLocalCalibration(nodeId: nodeId, axis: axis) {
                return WireCmdReply(ok: false, error: err, snapshot: nil)
            }
            return WireCmdReply(ok: true, error: nil, snapshot: buildSnapshot())

        case "cancel_calibration":
            controller.cancelCalibration()
            return WireCmdReply(ok: true, error: nil, snapshot: buildSnapshot())

        case "set_port":
            guard let p = Self.jsonInt(cmd["port"]), p >= 1, p <= 65535 else {
                return WireCmdReply(ok: false, error: "端口须为 1～65535", snapshot: nil)
            }
            var c = controller.config
            c.port = UInt16(p)
            controller.applySettings(c)
            return WireCmdReply(ok: true, error: nil, snapshot: buildSnapshot())

        case "set_key":
            let raw = (cmd["key"] as? String) ?? ""
            let cleaned = raw.filter { !$0.isWhitespace }.lowercased()
            guard KMCrypto.parseKeyHex(cleaned) != nil else {
                return WireCmdReply(ok: false, error: "须为 64 位十六进制", snapshot: nil)
            }
            var c = controller.config
            c.key = cleaned
            controller.applySettings(c)
            return WireCmdReply(ok: true, error: nil, snapshot: buildSnapshot())

        case "rotate_key":
            controller.regenerateKey()
            return WireCmdReply(ok: true, error: nil, snapshot: buildSnapshot())

        case "set_hotkey":
            guard let vk = Self.jsonInt(cmd["vk"]),
                  vk >= 0, vk <= Int(UInt16.max),
                  KeyMap.selectableHotkeys.contains(UInt16(vk)) else {
                return WireCmdReply(ok: false, error: "只能用功能键", snapshot: nil)
            }
            var c = controller.config
            c.input.pauseHotkeyCode = UInt16(vk)
            controller.applySettings(c)
            return WireCmdReply(ok: true, error: nil, snapshot: buildSnapshot())

        case "set_max_file_auto_fetch_mb":
            if let mb = Self.jsonInt(cmd["mb"]) {
                var c = controller.config
                c.clipboard.maxFileAutoFetchMB = UInt32(min(max(mb, 20), 1000))
                controller.applySettings(c)
            }
            return WireCmdReply(ok: true, error: nil, snapshot: buildSnapshot())

        case "request_accessibility":
            controller.requestAccessibilityPermission()
            return WireCmdReply(ok: true, error: nil, snapshot: buildSnapshot())

        case "fetch_pending_files":
            controller.fetchPendingFiles()
            return WireCmdReply(ok: true, error: nil, snapshot: buildSnapshot())

        case "cancel_file_fetch":
            controller.cancelFileFetch()
            return WireCmdReply(ok: true, error: nil, snapshot: buildSnapshot())

        case "open_settings":
            host?.webBridgeOpenSettings()
            return WireCmdReply(ok: true, error: nil, snapshot: buildSnapshot())

        case "open_config_dir":
            if let dir = KMLogger.appSupportDir() {
                NSWorkspace.shared.open(dir)
            }
            return WireCmdReply(ok: true, error: nil, snapshot: buildSnapshot())

        case "quit":
            host?.webBridgeQuit()
            return WireCmdReply(ok: true, error: nil, snapshot: nil)

        default:
            return WireCmdReply(ok: true, error: nil, snapshot: buildSnapshot())
        }
    }

    // MARK: - Snapshot Builder

    private func buildSnapshot() -> WireAppSnapshot {
        let cfg = controller.config
        let (localNum, meOne, localPos, peerRecs) = controller.buildPeerRecords()
        let connectedRecs = peerRecs.filter(\.connected)
        let primaryRec = connectedRecs.first ?? peerRecs.first
        let peerNum: UInt8 = primaryRec?.num ?? (meOne ? 2 : 1)

        let rawLocalMons = controller.localMonitors.isEmpty
            ? [KMRect(l: 0, t: 0, r: 1512, b: 982)]
            : controller.localMonitors
        let localPrimaryIdx = rawLocalMons.firstIndex(where: { $0.l == 0 && $0.t == 0 }) ?? 0
        let localMons = rawLocalMons.enumerated().map { idx, m in
            let dpi: UInt32? = (idx < controller.localDPIs.count && controller.localDPIs[idx] > 0) ? controller.localDPIs[idx] : nil
            let orient: UInt16 = idx < controller.localOrientations.count ? controller.localOrientations[idx] : 0
            return WireMonitorInfo(
                l: m.l, t: m.t, r: m.r, b: m.b,
                dpi: dpi,
                primary: idx == localPrimaryIdx,
                key: KMConfig.monitorKey(m),
                hidden: false,
                orientation: orient
            )
        }
        let localHiddenMons = controller.localHiddenMonitors.enumerated().map { idx, m in
            let dpi: UInt32? = (idx < controller.localHiddenDPIs.count && controller.localHiddenDPIs[idx] > 0) ? controller.localHiddenDPIs[idx] : nil
            let orient: UInt16 = idx < controller.localHiddenOrientations.count ? controller.localHiddenOrientations[idx] : 0
            return WireMonitorInfo(
                l: m.l, t: m.t, r: m.r, b: m.b,
                dpi: dpi,
                primary: false,
                key: KMConfig.monitorKey(m),
                hidden: true,
                orientation: orient
            )
        }

        let wirePeers: [WirePeerSnapshot] = peerRecs.map { rec in
            let rawMons = rec.monitorsKnown ? rec.monitors : [KMRect(l: 0, t: 0, r: 1920, b: 1080)]
            let pPrimaryIdx = rawMons.firstIndex(where: { $0.l == 0 && $0.t == 0 }) ?? 0
            let wMons = rawMons.enumerated().map { idx, m in
                let dpi: UInt32? = (idx < rec.dpis.count && rec.dpis[idx] > 0) ? rec.dpis[idx] : nil
                let orient: UInt16 = idx < rec.orientations.count ? rec.orientations[idx] : 0
                return WireMonitorInfo(
                    l: m.l, t: m.t, r: m.r, b: m.b,
                    dpi: dpi,
                    primary: idx == pPrimaryIdx,
                    key: KMConfig.monitorKey(m),
                    hidden: false,
                    orientation: orient
                )
            }
            let wHiddenMons = rec.hiddenMonitors.enumerated().map { idx, m in
                let dpi: UInt32? = (idx < rec.hiddenDpis.count && rec.hiddenDpis[idx] > 0) ? rec.hiddenDpis[idx] : nil
                let orient: UInt16 = idx < rec.hiddenOrientations.count ? rec.hiddenOrientations[idx] : 0
                return WireMonitorInfo(
                    l: m.l, t: m.t, r: m.r, b: m.b,
                    dpi: dpi,
                    primary: false,
                    key: KMConfig.monitorKey(m),
                    hidden: true,
                    orientation: orient
                )
            }
            return WirePeerSnapshot(
                id: rec.id,
                num: rec.num,
                name: rec.name,
                config_addr: rec.configAddr,
                addr: rec.addr,
                connected: rec.connected,
                via_usb: rec.viaUsb,
                source: rec.source,
                app_version: rec.appVersion,
                caps: rec.caps,
                supports_multi: rec.supportsMulti,
                supports_upd: rec.supportsUpd,
                supports_monitor_shield: rec.supportsMonitorShield,
                supports_rotate: rec.supportsRotate,
                supports_calibrate: rec.supportsCalibrate,
                monitors: wMons,
                hidden_monitors: wHiddenMons,
                monitors_known: rec.monitorsKnown,
                pos: rec.pos,
                driving: rec.driving,
                driven_by: rec.drivenBy,
                kbd_out: rec.kbdOut,
                paused: rec.paused,
                last_error: rec.lastError
            )
        }

        let wireDisconnectedPeers: [WireDisconnectedPeer] = controller.buildDisconnectedPeers().map {
            WireDisconnectedPeer(id: $0.id, name: $0.name, addr: $0.addr, source: $0.source)
        }

        let primaryWire = wirePeers.first(where: \.connected) ?? wirePeers.first
        let peerKnown = primaryWire?.monitors_known ?? !controller.peerMonitors.isEmpty
        let peerMons: [WireMonitorInfo] = primaryWire?.monitors ?? [
            WireMonitorInfo(l: 0, t: 0, r: 1920, b: 1080, dpi: nil, primary: true, key: "0,0,1920,1080", hidden: false, orientation: 0)
        ]

        // Audio target & legacy slot alignment
        let audioTarget = cfg.audio.target.isEmpty ? "off" : cfg.audio.target
        let audioLastTarget = cfg.audio.onTarget
        let audioEnabled = (audioTarget != "off")

        let slotForTarget: (String) -> Int = { t in
            if t == "off" || t.isEmpty { return 0 }
            if t == "all" { return 3 }
            if t == cfg.nodeId { return localNum <= 2 ? Int(localNum) : 1 }
            if let p = peerRecs.first(where: { $0.id == t }) {
                return p.num <= 2 ? Int(p.num) : 2
            }
            return 2
        }
        let audioSlot = audioEnabled ? slotForTarget(audioTarget) : 0
        let audioLastSlot = max(1, slotForTarget(audioLastTarget))

        let audioHint: String
        if !controller.audioHint.isEmpty {
            audioHint = controller.audioHint
        } else if !audioEnabled {
            audioHint = ""
        } else if audioTarget == "all" {
            audioHint = peerRecs.count <= 1 ? "两台都放" : "全部电脑放"
        } else if audioTarget == cfg.nodeId {
            audioHint = "全在 \(localNum) 号放"
        } else if let p = peerRecs.first(where: { $0.id == audioTarget }) {
            audioHint = "全在 \(p.num) 号放"
        } else {
            audioHint = ""
        }

        let fileProgress: WireFileProgress? = controller.fileProgress.map {
            WireFileProgress(label: $0.label, done_bytes: $0.doneBytes, total_bytes: $0.totalBytes)
        }
        let maxBytes = UInt64(cfg.clipboard.maxFileAutoFetchMB) * 1024 * 1024
        let pendingOffer: WirePendingFileOffer?
        if let offer = controller.pendingFileOffer, offer.bytes > maxBytes {
            pendingOffer = WirePendingFileOffer(label: offer.displayLabel, bytes: offer.bytes)
        } else {
            pendingOffer = nil
        }

        let shortVersion = KMProto.appVersion.replacingOccurrences(of: "-mac", with: "")
        let hotkeyOpts = KeyMap.selectableHotkeys.map {
            WireHotkeyOption(code: $0, label: KeyMap.hotkeyDisplayName($0))
        }
        let logItems = controller.logs.map {
            WireLogEntry(id: $0.id, timestamp: $0.timestamp, message: $0.message)
        }

        return WireAppSnapshot(
            daemon_running: true,
            app_version: shortVersion,
            connected: !connectedRecs.isEmpty,
            paused: controller.paused,
            via_usb: connectedRecs.contains(where: \.viaUsb),
            peer_name: primaryWire?.name ?? (controller.peerName.isEmpty ? "对方电脑" : controller.peerName),
            peer_addr: primaryWire?.addr ?? controller.peerAddr,
            peer_app: primaryWire?.app_version ?? controller.peerApp,
            peer_upd: primaryWire?.supports_upd ?? ((controller.peerCaps & KMProto.capUpdate) != 0),
            last_error: primaryWire?.last_error.isEmpty == false ? primaryWire!.last_error : controller.lastError,
            kbd_out: controller.kbdOut,
            local_name: cfg.name,
            local_ips: controller.localIPs,
            port: cfg.port,
            me_one: meOne,
            local_num: localNum,
            peer_num: peerNum,
            peer_config: cfg.peers.first?.addr ?? cfg.peer,
            key: cfg.key,
            local_monitors: localMons,
            local_hidden_monitors: localHiddenMons,
            peer_monitors: peerMons,
            peer_known: peerKnown,
            layout: WireLayoutState(
                side: cfg.layout.side.rawValue,
                offset: cfg.layout.offset,
                scale: cfg.layout.scale
            ),
            share_mouse: cfg.share.mouse,
            share_keyboard: cfg.share.keyboard,
            mouse_speed: cfg.input.speed,
            kbd_follow: cfg.input.kbdFollow,
            audio_enabled: audioEnabled,
            audio_slot: audioSlot,
            audio_last_slot: audioLastSlot,
            audio_hint: audioHint,
            audio_volume: cfg.audio.volume,
            clip_enabled: cfg.clipboard.enabled,
            clip_files: cfg.clipboard.files,
            clip_notify: false,
            clip_images: cfg.clipboard.images,
            autostart: false,
            hotkey_vk: cfg.input.pauseHotkeyCode,
            hotkey_label: KeyMap.hotkeyDisplayName(cfg.input.pauseHotkeyCode),
            update: WireUpdateInfo(state: "", version: "", pct: 0, error: ""),
            platform: "macos",
            accessibility_granted: controller.accessibilityGranted,
            invert_wheel: cfg.input.invertWheel,
            smart_modifiers: cfg.input.smartModifiers,
            max_file_auto_fetch_mb: cfg.clipboard.maxFileAutoFetchMB,
            hotkey_options: hotkeyOpts,
            supports_autostart: false,
            supports_updater: false,
            supports_clip_notify: false,
            supports_clip_images: true,
            supports_port_edit: true,
            supports_logs_tab: true,
            file_progress: fileProgress,
            pending_file_offer: pendingOffer,
            logs: logItems,
            local_id: cfg.nodeId,
            connected_count: UInt32(connectedRecs.count),
            supports_multi: true,
            canvas: WireCanvasSnapshot(rev: cfg.canvas.rev, local_pos: localPos),
            peers: wirePeers,
            disconnected_peers: wireDisconnectedPeers,
            audio_target: audioTarget,
            audio_last_target: audioLastTarget,
            supports_local_rotate: false,
            pending_rotation: controller.pendingRotation.map {
                WirePendingRotation(
                    node_id: $0.nodeId,
                    node_num: $0.nodeNum,
                    node_name: $0.nodeName,
                    role_label: $0.roleLabel,
                    orientation: $0.orientation,
                    prev_orientation: $0.prevOrientation,
                    expires_at_ms: $0.expiresAtMs,
                    total_ms: $0.totalMs
                )
            }
        )
    }

    // MARK: - Helpers

    private func copyTextToPasteboard(_ text: String, secret: Bool) -> Bool {
        let pb = NSPasteboard.general
        pb.clearContents()
        let ok = pb.setString(text, forType: .string)
        if secret {
            // Mark concealed so MacClipboardSync does not echo pairing key across the network.
            pb.setData(Data(), forType: Self.concealedPasteboardType)
            pb.setData(Data(), forType: Self.transientPasteboardType)
        }
        return ok
    }

    private func replyOK<T: Encodable>(webView: WKWebView, id: Int, value: T) {
        guard let json = encodeJSON(value) else {
            replyError(webView: webView, id: id, message: "JSON encode failed")
            return
        }
        let js = "window.__KMLINK_MAC__&&window.__KMLINK_MAC__.receiveReply(\(id),true,\(json),null);"
        webView.evaluateJavaScript(js, completionHandler: nil)
    }

    private func replyNull(webView: WKWebView, id: Int) {
        let js = "window.__KMLINK_MAC__&&window.__KMLINK_MAC__.receiveReply(\(id),true,null,null);"
        webView.evaluateJavaScript(js, completionHandler: nil)
    }

    private func replyError(webView: WKWebView, id: Int, message: String) {
        let errJSON = encodeJSON(message) ?? "\"error\""
        let js = "window.__KMLINK_MAC__&&window.__KMLINK_MAC__.receiveReply(\(id),false,null,\(errJSON));"
        webView.evaluateJavaScript(js, completionHandler: nil)
    }

    private func encodeJSON<T: Encodable>(_ value: T) -> String? {
        guard let data = try? encoder.encode(value),
              var str = String(data: data, encoding: .utf8) else {
            return nil
        }
        // Escape JS line/paragraph separators for safe inline JS evaluation.
        str = str.replacingOccurrences(of: "\u{2028}", with: "\\u2028")
        str = str.replacingOccurrences(of: "\u{2029}", with: "\\u2029")
        return str
    }

    static func forcedThemeDark() -> Bool? {
        guard let raw = ProcessInfo.processInfo.environment["KMLINK_THEME"]?.lowercased() else {
            return nil
        }
        if raw == "dark" { return true }
        if raw == "light" { return false }
        return nil
    }

    private static func cleanDeviceName(_ s: String) -> String? {
        let trimmed = s.trimmingCharacters(in: .whitespacesAndNewlines)
        guard !trimmed.isEmpty, trimmed.count <= 16 else { return nil }
        for scalar in trimmed.unicodeScalars {
            if scalar.value < 0x20 || scalar.value == 0x7f { return nil }
        }
        return trimmed
    }

    private static func resolveWebRoot() -> URL? {
        let fm = FileManager.default
        var candidates: [URL] = []

        if let envDir = ProcessInfo.processInfo.environment["KMLINK_WEB_DIR"], !envDir.isEmpty {
            candidates.append(URL(fileURLWithPath: envDir, isDirectory: true))
        }
        if let resDir = Bundle.main.resourceURL?.appendingPathComponent("web", isDirectory: true) {
            candidates.append(resDir)
        }
        let cwd = URL(fileURLWithPath: fm.currentDirectoryPath, isDirectory: true)
        candidates.append(cwd.appendingPathComponent("../ui/dist", isDirectory: true))
        candidates.append(cwd.appendingPathComponent("ui/dist", isDirectory: true))
        if let execDir = Bundle.main.executableURL?.deletingLastPathComponent() {
            var cur = execDir
            for _ in 0..<6 {
                candidates.append(cur.appendingPathComponent("ui/dist", isDirectory: true))
                cur = cur.deletingLastPathComponent()
            }
        }

        for dir in candidates {
            let std = dir.standardizedFileURL
            let idx = std.appendingPathComponent("index.html")
            if fm.fileExists(atPath: idx.path) {
                return std
            }
        }
        return nil
    }

    private static func jsonBool(_ v: Any?) -> Bool? {
        guard let n = v as? NSNumber, CFGetTypeID(n) == CFBooleanGetTypeID() else {
            return nil
        }
        return n.boolValue
    }

    private static func jsonInt(_ v: Any?) -> Int? {
        guard let n = v as? NSNumber, CFGetTypeID(n) != CFBooleanGetTypeID() else {
            return nil
        }
        return n.intValue
    }

    private static func jsonDouble(_ v: Any?) -> Double? {
        guard let n = v as? NSNumber, CFGetTypeID(n) != CFBooleanGetTypeID() else {
            return nil
        }
        return n.doubleValue
    }
}
