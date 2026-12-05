import AppKit
import KMLinkCore
import WebKit

/// Native macOS Settings window hosting the shared React WKWebView with native traffic lights.
@MainActor
final class KMSettingsWindow: NSWindow {
    private(set) var lastLeftMouseDownEvent: NSEvent?

    override var canBecomeKey: Bool { true }
    override var canBecomeMain: Bool { true }

    override func sendEvent(_ event: NSEvent) {
        if event.type == .leftMouseDown {
            lastLeftMouseDownEvent = event
        }
        super.sendEvent(event)
    }
}

/// Lightweight NSViewController embedding the tray WKWebView inside native NSPopover.
@MainActor
private final class TrayWebViewController: NSViewController {
    private let webView: WKWebView
    private var initialSize: NSSize

    init(webView: WKWebView, initialSize: NSSize) {
        self.webView = webView
        self.initialSize = initialSize
        super.init(nibName: nil, bundle: nil)
    }

    @available(*, unavailable)
    required init?(coder: NSCoder) {
        fatalError("init(coder:) has not been implemented")
    }

    override func loadView() {
        let container = NSView(frame: NSRect(origin: .zero, size: initialSize))
        container.wantsLayer = true
        webView.frame = container.bounds
        webView.autoresizingMask = [.width, .height]
        container.addSubview(webView)
        self.view = container
        self.preferredContentSize = initialSize
    }

    func updateBackground(_ color: NSColor) {
        view.wantsLayer = true
        view.layer?.backgroundColor = color.cgColor
    }
}

@MainActor
final class MenuBarAppDelegate: NSObject, NSApplicationDelegate, NSWindowDelegate, NSPopoverDelegate, WebBridgeHost {
    private static let settingsSize = NSSize(width: 780, height: 520)
    private static let settingsMinSize = NSSize(width: 680, height: 460)
    private static let trayWidth: CGFloat = 332

    private let controller: KMLinkController
    private lazy var bridge = WebBridge(controller: controller, host: self)

    private var statusItem: NSStatusItem?
    private var appearanceObservation: NSKeyValueObservation?

    // Settings window & cold-start ready gate
    private var settingsWindow: KMSettingsWindow?
    private var settingsWebView: WKWebView?
    private var settingsReady = false
    private var settingsPendingShow = false
    private var settingsShowGen: UInt64 = 0

    // Native NSPopover & tray WKWebView
    private var popover: NSPopover?
    private var trayViewController: TrayWebViewController?
    private var trayWebView: WKWebView?
    private var trayReady = false
    private var trayPendingShow = false
    private var trayShowGen: UInt64 = 0
    private var trayHeight: CGFloat = 256

    init(controller: KMLinkController) {
        self.controller = controller
        super.init()
    }

    func applicationDidFinishLaunching(_ notification: Notification) {
        NSApp.setActivationPolicy(.accessory)
        setupMainMenu()
        setupStatusItem()
        observeSystemAppearance()

        controller.onStatusVisualChanged = { [weak self] in
            self?.refreshStatusIcon()
        }
        controller.onStateChanged = { [weak self] in
            self?.bridge.broadcastSnapshot()
        }
        controller.start()
        refreshStatusIcon()

        let isAutostart = CommandLine.arguments.contains("--autostart")
        if controller.firstRun || !isAutostart || !controller.accessibilityGranted {
            openSettingsWindow()
        }
    }

    func applicationShouldHandleReopen(_ sender: NSApplication, hasVisibleWindows flag: Bool) -> Bool {
        openSettingsWindow()
        return true
    }

    func applicationWillTerminate(_ notification: Notification) {
        appearanceObservation?.invalidate()
        controller.stop()
    }

    // MARK: - Hidden Main Menu (enables Cmd+C/V/X/A/Z/W/M/Q in LSUIElement WKWebView)

    private func setupMainMenu() {
        let mainMenu = NSMenu()

        let appMenuItem = NSMenuItem()
        let appMenu = NSMenu()
        appMenu.addItem(withTitle: "退出 KMLink", action: #selector(NSApplication.terminate(_:)), keyEquivalent: "q")
        appMenuItem.submenu = appMenu
        mainMenu.addItem(appMenuItem)

        let editMenuItem = NSMenuItem()
        let editMenu = NSMenu(title: "编辑")
        editMenu.addItem(withTitle: "撤销", action: Selector(("undo:")), keyEquivalent: "z")
        let redoItem = NSMenuItem(title: "重做", action: Selector(("redo:")), keyEquivalent: "Z")
        redoItem.keyEquivalentModifierMask = [.command, .shift]
        editMenu.addItem(redoItem)
        editMenu.addItem(.separator())
        editMenu.addItem(withTitle: "剪切", action: #selector(NSText.cut(_:)), keyEquivalent: "x")
        editMenu.addItem(withTitle: "拷贝", action: #selector(NSText.copy(_:)), keyEquivalent: "c")
        editMenu.addItem(withTitle: "粘贴", action: #selector(NSText.paste(_:)), keyEquivalent: "v")
        editMenu.addItem(withTitle: "全选", action: #selector(NSText.selectAll(_:)), keyEquivalent: "a")
        editMenuItem.submenu = editMenu
        mainMenu.addItem(editMenuItem)

        let winMenuItem = NSMenuItem()
        let winMenu = NSMenu(title: "窗口")
        winMenu.addItem(withTitle: "关闭", action: #selector(NSWindow.performClose(_:)), keyEquivalent: "w")
        winMenu.addItem(withTitle: "最小化", action: #selector(NSWindow.performMiniaturize(_:)), keyEquivalent: "m")
        winMenu.addItem(withTitle: "缩放", action: #selector(NSWindow.performZoom(_:)), keyEquivalent: "")
        winMenuItem.submenu = winMenu
        mainMenu.addItem(winMenuItem)

        NSApp.mainMenu = mainMenu
    }

    // MARK: - Appearance Observation

    private func observeSystemAppearance() {
        appearanceObservation = NSApp.observe(\.effectiveAppearance, options: [.new]) { [weak self] _, _ in
            Task { @MainActor [weak self] in
                self?.handleAppearanceChanged()
            }
        }
    }

    private func isEffectiveDark() -> Bool {
        if let forced = WebBridge.forcedThemeDark() {
            return forced
        }
        return NSApp.effectiveAppearance.bestMatch(from: [.darkAqua, .aqua]) == .darkAqua
    }

    private func surfaceColor(dark: Bool) -> NSColor {
        if dark {
            return NSColor(srgbRed: 0x15 / 255.0, green: 0x16 / 255.0, blue: 0x11 / 255.0, alpha: 1.0)
        }
        return NSColor(srgbRed: 0xFF / 255.0, green: 0xFF / 255.0, blue: 0xFF / 255.0, alpha: 1.0)
    }

    private func applySurfaceTheme(dark: Bool) {
        let color = surfaceColor(dark: dark)
        settingsWindow?.backgroundColor = color
        settingsWindow?.appearance = NSAppearance(named: dark ? .darkAqua : .aqua)
        trayViewController?.updateBackground(color)
        popover?.appearance = NSAppearance(named: dark ? .darkAqua : .aqua)
    }

    private func handleAppearanceChanged() {
        let dark = isEffectiveDark()
        applySurfaceTheme(dark: dark)
        bridge.broadcastTheme(dark: dark)
    }

    // MARK: - Menu Bar Status Item

    private func setupStatusItem() {
        let item = NSStatusBar.system.statusItem(withLength: NSStatusItem.squareLength)
        if let btn = item.button {
            btn.image = makeMenuBarIcon(connected: false, paused: false, warn: false)
            btn.target = self
            btn.action = #selector(togglePopover(_:))
            btn.sendAction(on: [.leftMouseUp, .rightMouseUp])
        }
        self.statusItem = item
    }

    private func refreshStatusIcon() {
        guard let btn = statusItem?.button else { return }
        let warn = !controller.accessibilityGranted
        btn.image = makeMenuBarIcon(connected: controller.connected, paused: controller.paused, warn: warn)
        if warn {
            btn.toolTip = "KMLink · 需要辅助功能权限"
        } else if controller.paused {
            btn.toolTip = "KMLink · 已暂停共享"
        } else if controller.connected {
            btn.toolTip = "KMLink · 已连接 \(controller.peerName)"
        } else {
            btn.toolTip = "KMLink · 等待连接"
        }
    }

    /// Custom 18x18 template menu bar icon echoing Scheme A geometric KM✦ rounded square.
    private func makeMenuBarIcon(connected: Bool, paused: Bool, warn: Bool) -> NSImage {
        let sz = NSSize(width: 18, height: 18)
        let img = NSImage(size: sz, flipped: true) { _ in
            let s: CGFloat = 18.0 / 128.0
            func pt(_ x: CGFloat, _ y: CGFloat) -> NSPoint { NSPoint(x: x * s, y: y * s) }

            let alpha: CGFloat = (connected && !paused && !warn) ? 1.0 : 0.62
            NSColor.black.withAlphaComponent(alpha).setStroke()
            NSColor.black.withAlphaComponent(alpha).setFill()

            let box = NSBezierPath(
                roundedRect: NSRect(x: 9 * s, y: 9 * s, width: 110 * s, height: 110 * s),
                xRadius: 28 * s,
                yRadius: 28 * s
            )
            box.lineWidth = 10.5 * s
            box.stroke()

            let kPath = NSBezierPath()
            kPath.move(to: pt(29, 45))
            kPath.line(to: pt(29, 93))
            kPath.move(to: pt(50, 46.5))
            kPath.line(to: pt(32, 69))
            kPath.line(to: pt(51, 91.5))
            kPath.lineWidth = 10.0 * s
            kPath.lineCapStyle = .round
            kPath.lineJoinStyle = .round
            kPath.stroke()

            let mPath = NSBezierPath()
            mPath.move(to: pt(60, 91.5))
            mPath.line(to: pt(60, 49))
            mPath.line(to: pt(72, 73))
            mPath.line(to: pt(84, 49))
            mPath.line(to: pt(84, 91.5))
            mPath.lineWidth = 9.6 * s
            mPath.lineCapStyle = .round
            mPath.lineJoinStyle = .round
            mPath.stroke()

            // Fresh 4-point sparkle star ✦ at top-right
            let star = NSBezierPath()
            star.move(to: pt(97.5, 19))
            star.curve(to: pt(112, 33.5), controlPoint1: pt(99.8, 29.5), controlPoint2: pt(101.5, 31.2))
            star.curve(to: pt(97.5, 48), controlPoint1: pt(101.5, 35.8), controlPoint2: pt(99.8, 37.5))
            star.curve(to: pt(83, 33.5), controlPoint1: pt(95.2, 37.5), controlPoint2: pt(93.5, 35.8))
            star.curve(to: pt(97.5, 19), controlPoint1: pt(93.5, 31.2), controlPoint2: pt(95.2, 29.5))
            star.close()
            star.fill()

            if paused || warn {
                NSColor.black.setStroke()
                let slash = NSBezierPath()
                slash.move(to: pt(20, 108))
                slash.line(to: pt(108, 20))
                slash.lineWidth = 9.5 * s
                slash.lineCapStyle = .round
                slash.stroke()
            }
            return true
        }
        img.isTemplate = true
        return img
    }

    // MARK: - Native NSPopover Tray Control Center

    private func ensureTrayPopover() {
        if popover != nil && trayWebView != nil { return }
        let initH: CGFloat = controller.config.audio.mode != .off ? 306 : 254
        trayHeight = initH
        let size = NSSize(width: Self.trayWidth, height: initH)
        let wv = bridge.makeWebView(windowKind: "tray", frame: NSRect(origin: .zero, size: size))
        let vc = TrayWebViewController(webView: wv, initialSize: size)
        vc.updateBackground(surfaceColor(dark: isEffectiveDark()))

        let pop = NSPopover()
        pop.behavior = .transient
        pop.animates = true
        pop.delegate = self
        pop.contentSize = size
        pop.contentViewController = vc
        pop.appearance = NSAppearance(named: isEffectiveDark() ? .darkAqua : .aqua)

        self.trayWebView = wv
        self.trayViewController = vc
        self.popover = pop
    }

    @objc private func togglePopover(_ sender: AnyObject?) {
        if let pop = popover, pop.isShown {
            pop.performClose(sender)
            return
        }
        if trayPendingShow {
            trayPendingShow = false
            trayShowGen &+= 1
            return
        }

        controller.refreshLocalIPs()
        ensureTrayPopover()
        let dark = isEffectiveDark()
        applySurfaceTheme(dark: dark)

        if trayReady {
            showTrayNow()
            return
        }

        trayPendingShow = true
        trayShowGen &+= 1
        let expected = trayShowGen
        Task { @MainActor [weak self] in
            try? await Task.sleep(nanoseconds: 350_000_000)
            guard let self, self.trayPendingShow, self.trayShowGen == expected else { return }
            self.trayPendingShow = false
            self.trayReady = true
            self.showTrayNow()
        }
    }

    private func showTrayNow() {
        guard let btn = statusItem?.button, let pop = popover else { return }
        let dark = isEffectiveDark()
        applySurfaceTheme(dark: dark)
        pop.contentSize = NSSize(width: Self.trayWidth, height: trayHeight)
        bridge.broadcastSnapshot()
        bridge.broadcastTheme(dark: dark)
        bridge.emitEvent(to: trayWebView, name: "kmlink:tray-opened")
        if !pop.isShown {
            pop.show(relativeTo: btn.bounds, of: btn, preferredEdge: .minY)
        }
        NSApp.activate(ignoringOtherApps: true)
    }

    func popoverDidClose(_ notification: Notification) {
        trayPendingShow = false
        trayShowGen &+= 1
    }

    // MARK: - Native Settings NSWindow (Resizable, default 780×520, min 680×460, Native Traffic Lights)

    private func ensureSettingsWindow() {
        if settingsWindow != nil && settingsWebView != nil { return }
        let dark = isEffectiveDark()
        let rect = NSRect(origin: .zero, size: Self.settingsSize)
        let win = KMSettingsWindow(
            contentRect: rect,
            styleMask: [.titled, .closable, .miniaturizable, .resizable, .fullSizeContentView],
            backing: .buffered,
            defer: false
        )
        win.title = "KMLink"
        win.titleVisibility = .hidden
        win.titlebarAppearsTransparent = true
        win.isMovableByWindowBackground = false
        win.minSize = Self.settingsMinSize
        win.contentMinSize = Self.settingsMinSize
        win.collectionBehavior = [.fullScreenNone]
        win.standardWindowButton(.zoomButton)?.isEnabled = true
        win.isOpaque = true
        win.backgroundColor = surfaceColor(dark: dark)
        win.appearance = NSAppearance(named: dark ? .darkAqua : .aqua)
        win.hasShadow = true
        win.isReleasedWhenClosed = false
        win.delegate = self

        let wv = bridge.makeWebView(windowKind: "settings", frame: rect)
        wv.autoresizingMask = [.width, .height]
        win.contentView = wv
        win.center()

        self.settingsWebView = wv
        self.settingsWindow = win
    }

    @objc func openSettingsWindow() {
        popover?.performClose(nil)
        controller.refreshLocalIPs()
        ensureSettingsWindow()

        if settingsReady {
            showSettingsNow(isReopen: true)
            return
        }

        if settingsPendingShow { return }
        settingsPendingShow = true
        settingsShowGen &+= 1
        let expected = settingsShowGen
        Task { @MainActor [weak self] in
            try? await Task.sleep(nanoseconds: 400_000_000)
            guard let self, self.settingsPendingShow, self.settingsShowGen == expected else { return }
            self.settingsPendingShow = false
            self.settingsReady = true
            self.showSettingsNow(isReopen: false)
        }
    }

    private func showSettingsNow(isReopen: Bool) {
        guard let win = settingsWindow else { return }
        let dark = isEffectiveDark()
        applySurfaceTheme(dark: dark)
        bridge.broadcastTheme(dark: dark)
        bridge.broadcastSnapshot()
        if win.isMiniaturized { win.deminiaturize(nil) }
        win.makeKeyAndOrderFront(nil)
        NSApp.activate(ignoringOtherApps: true)
        if isReopen {
            bridge.emitEvent(to: settingsWebView, name: "kmlink:settings-shown")
        }
    }

    func windowShouldClose(_ sender: NSWindow) -> Bool {
        if sender === settingsWindow {
            settingsPendingShow = false
            settingsShowGen &+= 1
            sender.orderOut(nil)
            return false
        }
        return true
    }

    // MARK: - WebBridgeHost

    func webBridgeIsDark() -> Bool {
        isEffectiveDark()
    }

    func webBridgeInitialPage() -> String? {
        if !controller.accessibilityGranted {
            return "conn"
        }
        return nil
    }

    func webBridgeMinimizeSettings() {
        settingsWindow?.miniaturize(nil)
    }

    func webBridgeCloseSettings() {
        settingsPendingShow = false
        settingsShowGen &+= 1
        settingsWindow?.orderOut(nil)
    }

    func webBridgeStartWindowDrag() {
        guard let win = settingsWindow, (NSEvent.pressedMouseButtons & 1) != 0 else { return }
        let event: NSEvent?
        if let cur = NSApp.currentEvent, cur.type == .leftMouseDown {
            event = cur
        } else {
            event = win.lastLeftMouseDownEvent
        }
        if let event {
            win.performDrag(with: event)
        }
    }

    func webBridgeHideTray() {
        trayPendingShow = false
        trayShowGen &+= 1
        popover?.performClose(nil)
    }

    func webBridgeOpenSettings() {
        openSettingsWindow()
    }

    func webBridgeResizeTray(height: CGFloat) {
        let clamped = ceil(min(max(height, 200), 560))
        guard abs(clamped - trayHeight) >= 0.5 else { return }
        trayHeight = clamped
        let size = NSSize(width: Self.trayWidth, height: clamped)
        trayViewController?.preferredContentSize = size
        popover?.contentSize = size
    }

    func webBridgeWindowReady(label: String, height: CGFloat?) {
        if label == "tray" {
            if let h = height, h > 100 {
                trayHeight = ceil(min(max(h, 200), 560))
                let size = NSSize(width: Self.trayWidth, height: trayHeight)
                trayViewController?.preferredContentSize = size
                popover?.contentSize = size
            }
            trayReady = true
            if trayPendingShow {
                trayPendingShow = false
                trayShowGen &+= 1
                showTrayNow()
            }
        } else {
            settingsReady = true
            if settingsPendingShow {
                settingsPendingShow = false
                settingsShowGen &+= 1
                showSettingsNow(isReopen: false)
            }
        }
    }

    func webBridgeSyncTheme(dark: Bool) {
        let effective = WebBridge.forcedThemeDark() ?? dark
        applySurfaceTheme(dark: effective)
    }

    func webBridgeQuit() {
        popover?.performClose(nil)
        NSApp.terminate(nil)
    }
}
