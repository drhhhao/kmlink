import ApplicationServices
import CoreGraphics
import Darwin
import Foundation
import KMLinkCore

/// Controlling-side global input hook (CGEventTap) + multi-PC cross-screen & keyboard-follow state machine on macOS.
/// Supports:
/// - Multi-PC 2D canvas crossing (Home -> Peer B -> Peer C chaining -> Return Home)
/// - Coexistence while Driven (local physical mouse/keyboard pass straight through without Yield/Active eviction)
/// - CAP_KBD independent keyboard follow across N peers (Home <-> KbdOut, Peer C -> Peer B switching)
/// - Dedicated `cursorLock` (`cursorLock` -> `lock`) eliminating cursor hide/show races
/// - Pause / force-return hotkey (ignoring autorepeat and modified chords)
final class MacInputController: @unchecked Sendable {
    private static let yieldCooldownSec: TimeInterval = 0.5
    private static let activeMoveThreshold: Double = 24.0
    private static let activeIdleSec: TimeInterval = 0.300
    private static let activeThrottleSec: TimeInterval = 0.5
    private static let kbdCooldownSec: TimeInterval = 2.0
    private static let rearmDelaySec: TimeInterval = 0.35

    /// Send a protocol message to a specific peer `nodeId`.
    var onSendMsg: (@Sendable (String, Msg) -> Void)?
    /// Broadcast `Msg.active(epoch: 0)` to all connected CAP_KBD peers.
    var onBroadcastActive: (@Sendable () -> Void)?
    /// Send a mouse move packet to a specific peer `nodeId`.
    var onSendMove: (@Sendable (String, UInt32, UInt32, Int32, Int32) -> Void)?
    /// Currently driven target `nodeId`, or `nil` when back home.
    var onDrivingChanged: (@Sendable (String?) -> Void)?
    /// Currently keyboard-forwarded target `nodeId`, or `nil` when home.
    var onKbdOutChanged: (@Sendable (String?) -> Void)?
    var onTogglePause: (@Sendable () -> Void)?
    var onAccessibilityChanged: (@Sendable (Bool) -> Void)?

    private struct ConnectedPeerState {
        let nodeId: String
        var desk: Desk
        var caps: UInt32
    }

    // Strict lock hierarchy: ALWAYS acquire `cursorLock` BEFORE `lock` (never reverse).
    private let cursorLock = NSLock()
    private var cursorHidden = false

    private let lock = NSLock()
    private var running = false
    private var tapThread: Thread?
    private var tapRunLoop: CFRunLoop?
    private var eventTap: CFMachPort?
    private var accessibilityGranted = false

    // Shared state
    private var config = KMConfig()
    private var localDesk = Desk()
    private var displayMapper = DisplayLayoutMapper.identity(desk: Desk(monitors: [KMRect(l: 0, t: 0, r: 1920, b: 1080)]))
    private var peers: [String: ConnectedPeerState] = [:]
    private var canvasNodes: [String: NodePos] = [:]
    private var paused = false
    private var driven = false
    private var drivenNodeId: String?
    private var drivenEpoch: UInt32 = 0
    private var kbdIn = false
    private var kbdInNodeId: String?
    private var kbdInEpoch: UInt32 = 0

    // Driving & keyboard-only forwarding state
    private var drivingTargetId: String?
    private var kbdOutTargetId: String?
    private var epoch: UInt32 = 0
    private var kbdOutEpoch: UInt32 = 0
    private var moveSeq: UInt32 = 0
    private var vcursor = VirtualCursor(pos: KMPoint(0, 0))
    private var exitPoint = KMPoint(0, 0)
    private var exitSide: Side = .right
    private var drivingScaleX: Double = 1.0
    private var drivingScaleY: Double = 1.0
    private var peerButtonsHeld: Set<MouseButton> = []
    private var peerKeysHeld: Set<WinKey> = []

    // Edge guard & Active tracking
    private var disarmedSide: Side?
    private var returnedAt: TimeInterval = 0
    private var lastRestoreWarpAt: TimeInterval = 0
    private var lastHomeLoc: CGPoint?
    private var yieldCooldownUntil: TimeInterval = 0
    private var kbdCooldownUntil: TimeInterval = 0
    private var lastActiveSentAt: TimeInterval = 0
    private var homeMoveAccum: Double = 0
    private var homeMoveAccumAt: TimeInterval = 0
    private var hotkeySwallowedDown = false

    /// Reads high-precision pointer deltas from a CGEvent (preserves subpixel trackpad movement
    /// where integer delta fields can truncate to 0).
    private static func eventMouseDelta(_ event: CGEvent) -> (Double, Double) {
        var dx = event.getDoubleValueField(.mouseEventDeltaX)
        var dy = event.getDoubleValueField(.mouseEventDeltaY)
        if dx == 0 {
            dx = Double(event.getIntegerValueField(.mouseEventDeltaX))
        }
        if dy == 0 {
            dy = Double(event.getIntegerValueField(.mouseEventDeltaY))
        }
        return (dx, dy)
    }

    // Modifier tracking for .flagsChanged
    private var lastModifierFlags: UInt64 = 0

    // Device-dependent CGEventFlags masks (IOKit/IOLLEvent.h)
    private static let maskLControl: UInt64 = 0x0000_0001
    private static let maskLShift: UInt64   = 0x0000_0002
    private static let maskRShift: UInt64   = 0x0000_0004
    private static let maskLCommand: UInt64 = 0x0000_0008
    private static let maskRCommand: UInt64 = 0x0000_0010
    private static let maskLOption: UInt64  = 0x0000_0020
    private static let maskROption: UInt64  = 0x0000_0040
    private static let maskRControl: UInt64 = 0x0000_2000

    init() {
        Self.enableBackgroundCursorHiding()
    }

    static func checkAccessibility(prompt: Bool) -> Bool {
        if prompt {
            let opts = ["AXTrustedCheckOptionPrompt": true] as CFDictionary
            return AXIsProcessTrustedWithOptions(opts)
        }
        return AXIsProcessTrusted()
    }

    private static func enableBackgroundCursorHiding() {
        typealias CGSDefaultConnFn = @convention(c) () -> UInt32
        typealias CGSSetPropFn = @convention(c) (UInt32, UInt32, CFString, CFTypeRef) -> Int32
        guard let handle = dlopen("/System/Library/Frameworks/CoreGraphics.framework/CoreGraphics", RTLD_LAZY) else {
            return
        }
        defer { dlclose(handle) }
        guard let connSym = dlsym(handle, "_CGSDefaultConnection"),
              let propSym = dlsym(handle, "CGSSetConnectionProperty") else {
            return
        }
        let getConn = unsafeBitCast(connSym, to: CGSDefaultConnFn.self)
        let setProp = unsafeBitCast(propSym, to: CGSSetPropFn.self)
        let cid = getConn()
        _ = setProp(cid, cid, "SetsCursorInBackground" as CFString, kCFBooleanTrue)
    }

    func start(config: KMConfig, localDesk: Desk, displayMapper: DisplayLayoutMapper? = nil) {
        lock.lock()
        self.config = config
        self.canvasNodes = config.canvas.nodes
        self.localDesk = localDesk
        if let mapper = displayMapper {
            self.displayMapper = mapper
        }
        if running {
            lock.unlock()
            return
        }
        running = true
        lock.unlock()

        let t = Thread { [weak self] in self?.runEventTapLoop() }
        t.name = "kmlink-input-tap"
        t.qualityOfService = .userInteractive
        tapThread = t
        t.start()
    }

    func stop() {
        lock.lock()
        running = false
        let rl = tapRunLoop
        let wasDriving = drivingTargetId != nil
        let wasKbdOut = kbdOutTargetId != nil
        lock.unlock()

        if wasDriving {
            forceReturnHome(reason: "程序退出")
        }
        if wasKbdOut {
            stopKbdOut(reason: "程序退出", cooldown: false)
        }
        if let rl {
            CFRunLoopStop(rl)
        }
    }

    func updateConfig(_ cfg: KMConfig) {
        lock.lock()
        self.config = cfg
        self.canvasNodes = cfg.canvas.nodes
        let shouldReturn = drivingTargetId != nil && (!cfg.share.mouse || cfg.isPeerPaused(drivingTargetId!))
        let shouldStopKbd = kbdOutTargetId != nil && (!cfg.share.keyboard || (!cfg.input.kbdFollow && cfg.share.mouse) || cfg.isPeerPaused(kbdOutTargetId!))
        lock.unlock()
        if shouldReturn {
            forceReturnHome(reason: "共享设置或对端暂停已更新")
        }
        if shouldStopKbd {
            stopKbdOut(reason: "共享设置或对端暂停已更新", cooldown: false)
        }
    }

    func updateLocalDesk(_ desk: Desk, mapper: DisplayLayoutMapper? = nil) {
        lock.lock()
        self.localDesk = desk
        if let mapper {
            self.displayMapper = mapper
        }
        lock.unlock()
    }

    func setPeerUp(nodeId: String, desk: Desk, caps: UInt32) {
        lock.lock()
        self.peers[nodeId] = ConnectedPeerState(nodeId: nodeId, desk: desk, caps: caps)
        lock.unlock()
    }

    func setPeerDown(nodeId: String) {
        lock.lock()
        self.peers.removeValue(forKey: nodeId)
        let wasDrivingThis = (drivingTargetId == nodeId)
        let wasKbdOutThis = (kbdOutTargetId == nodeId)
        lock.unlock()
        if wasDrivingThis {
            forceReturnHome(reason: "连接断开")
        }
        if wasKbdOutThis {
            stopKbdOut(reason: "连接断开", cooldown: false)
        }
    }

    func setPaused(_ p: Bool) {
        lock.lock()
        self.paused = p
        let wasDriving = drivingTargetId != nil
        let wasKbdOut = kbdOutTargetId != nil
        let wasDriven = driven
        let curDrivenNode = drivenNodeId
        let curDrivenEpoch = drivenEpoch
        let wasKbdIn = kbdIn
        let curKbdInNode = kbdInNodeId
        let curKbdInEpoch = kbdInEpoch
        lock.unlock()
        if p {
            if wasDriving { forceReturnHome(reason: "已暂停共享") }
            if wasKbdOut { stopKbdOut(reason: "已暂停共享", cooldown: false) }
            // Issue #2 fix: explicit pause while driven must yield cleanly to the controlling peer.
            if wasDriven, let nid = curDrivenNode {
                onSendMsg?(nid, .yield(epoch: curDrivenEpoch))
            }
            if wasKbdIn, let nid = curKbdInNode {
                onSendMsg?(nid, .yield(epoch: curKbdInEpoch))
            }
        }
    }

    func setDriven(_ isDriven: Bool, nodeId: String?, epoch ep: UInt32) {
        lock.lock()
        self.driven = isDriven
        self.drivenNodeId = isDriven ? nodeId : nil
        self.drivenEpoch = isDriven ? ep : 0
        if !isDriven {
            self.returnedAt = ProcessInfo.processInfo.systemUptime
        }
        let wasDriving = drivingTargetId != nil
        let wasKbdOut = kbdOutTargetId != nil
        lock.unlock()
        if isDriven {
            if wasDriving { forceReturnHome(reason: "对端接管") }
            if wasKbdOut { stopKbdOut(reason: "对端接管", cooldown: false) }
        }
    }

    func setKbdIn(_ active: Bool, nodeId: String?, epoch ep: UInt32) {
        lock.lock()
        self.kbdIn = active
        self.kbdInNodeId = active ? nodeId : nil
        self.kbdInEpoch = active ? ep : 0
        lock.unlock()
    }

    func handleYield(nodeId: String, epoch targetEpoch: UInt32) {
        lock.lock()
        let matchDriving = drivingTargetId == nodeId && (targetEpoch == 0 || targetEpoch == epoch)
        let matchKbd = kbdOutTargetId == nodeId && (targetEpoch == 0 || targetEpoch == kbdOutEpoch)
        let now = ProcessInfo.processInfo.systemUptime
        if matchDriving {
            yieldCooldownUntil = now + Self.yieldCooldownSec
        }
        if matchKbd {
            kbdCooldownUntil = now + Self.kbdCooldownSec
        }
        lock.unlock()

        if matchDriving {
            forceReturnHome(reason: "对端请求放手")
        }
        if matchKbd {
            stopKbdOut(reason: "对端收回键盘", cooldown: false)
        }
    }

    func handlePeerStale(nodeId: String) {
        lock.lock()
        let wasKbdOutThis = (kbdOutTargetId == nodeId)
        lock.unlock()
        if wasKbdOutThis {
            stopKbdOut(reason: "对端无响应", cooldown: false)
        }
    }

    func goHome(nodeId: String) {
        lock.lock()
        let drivingThis = (drivingTargetId == nodeId)
        lock.unlock()
        if drivingThis {
            forceReturnHome(reason: "对端无响应，自动回到本机")
        }
    }

    /// Peer reports its physical mouse is active (CAP_KBD): redirect keyboard when Home or switching KbdOut.
    /// Issue #2 invariant: NEVER interrupt active `Driving` (no cursor bounce, no kbdOut split, no epoch==0 eviction).
    func handlePeerActive(nodeId: String, epoch _: UInt32) {
        let now = ProcessInfo.processInfo.systemUptime
        let curFlags = CGEventSource.flagsState(.combinedSessionState).rawValue
        lock.lock()
        if drivingTargetId != nil {
            lock.unlock()
            return
        }
        guard let peer = peers[nodeId],
              !paused, !driven,
              !config.isPeerPaused(nodeId),
              kbdFollowEnabledLocked(forCaps: peer.caps),
              now >= kbdCooldownUntil else {
            lock.unlock()
            return
        }
        if kbdOutTargetId == nodeId {
            lock.unlock()
            return
        }

        // If kbdOut was pointing at another peer C, switch seamlessly from C -> B
        let oldKbdTarget = kbdOutTargetId
        let oldKbdEpoch = kbdOutEpoch

        epoch &+= 1
        if epoch == 0 { epoch = 1 }
        let newEpoch = epoch
        kbdOutTargetId = nodeId
        kbdOutEpoch = newEpoch
        peerKeysHeld.removeAll()
        lastModifierFlags = curFlags
        lock.unlock()

        if let oldId = oldKbdTarget {
            onSendMsg?(oldId, .kbdLeave(epoch: oldKbdEpoch))
        }
        onSendMsg?(nodeId, .kbdEnter(epoch: newEpoch, prev: 0))
        onKbdOutChanged?(nodeId)
        kmlog("键盘跟随：已将本机键盘转往 \(nodeId)")
    }

    private func kbdFollowEnabledLocked(forCaps caps: UInt32) -> Bool {
        (caps & KMProto.capKbd) != 0 && config.share.keyboard && (config.input.kbdFollow || !config.share.mouse)
    }

    // MARK: - Event Tap Thread

    private func runEventTapLoop() {
        let eventTypes: [CGEventType] = [
            .mouseMoved,
            .leftMouseDown,
            .leftMouseUp,
            .leftMouseDragged,
            .rightMouseDown,
            .rightMouseUp,
            .rightMouseDragged,
            .otherMouseDown,
            .otherMouseUp,
            .otherMouseDragged,
            .scrollWheel,
            .keyDown,
            .keyUp,
            .flagsChanged,
        ]
        let mask: CGEventMask = eventTypes.reduce(0) { $0 | (CGEventMask(1) << $1.rawValue) }

        while true {
            lock.lock()
            let stillRunning = running
            lock.unlock()
            if !stillRunning { break }

            let trusted = Self.checkAccessibility(prompt: false)
            updateAccessibilityState(trusted)
            if !trusted {
                Thread.sleep(forTimeInterval: 1.5)
                continue
            }

            let userInfo = Unmanaged.passUnretained(self).toOpaque()
            guard let tap = CGEvent.tapCreate(
                tap: .cgSessionEventTap,
                place: .headInsertEventTap,
                options: .defaultTap,
                eventsOfInterest: mask,
                callback: Self.tapCallback,
                userInfo: userInfo
            ) else {
                kmlog("CGEventTap 创建失败（请确认已授予辅助功能权限），2 秒后重试")
                updateAccessibilityState(false)
                Thread.sleep(forTimeInterval: 2.0)
                continue
            }

            let source = CFMachPortCreateRunLoopSource(kCFAllocatorDefault, tap, 0)
            let rl = CFRunLoopGetCurrent()
            lock.lock()
            self.eventTap = tap
            self.tapRunLoop = rl
            lock.unlock()

            CFRunLoopAddSource(rl, source, .commonModes)
            CGEvent.tapEnable(tap: tap, enable: true)
            kmlog("全局键鼠事件监听已启动（CGEventTap）")
            updateAccessibilityState(true)

            CFRunLoopRun()

            CGEvent.tapEnable(tap: tap, enable: false)
            CFRunLoopRemoveSource(rl, source, .commonModes)
            lock.lock()
            self.eventTap = nil
            self.tapRunLoop = nil
            lock.unlock()
        }
    }

    private func updateAccessibilityState(_ granted: Bool) {
        lock.lock()
        let changed = (granted != accessibilityGranted)
        accessibilityGranted = granted
        lock.unlock()
        if changed {
            onAccessibilityChanged?(granted)
        }
    }

    private static let tapCallback: CGEventTapCallBack = { _, type, event, userInfo in
        guard let userInfo else { return Unmanaged.passUnretained(event) }
        let controller = Unmanaged<MacInputController>.fromOpaque(userInfo).takeUnretainedValue()
        return controller.handleTapEvent(type: type, event: event)
    }

    private func handleTapEvent(type: CGEventType, event: CGEvent) -> Unmanaged<CGEvent>? {
        if type == .tapDisabledByTimeout || type == .tapDisabledByUserInput {
            lock.lock()
            let tap = eventTap
            lock.unlock()
            if let tap {
                CGEvent.tapEnable(tap: tap, enable: true)
            }
            return Unmanaged.passUnretained(event)
        }

        // Ignore our own injected events
        if event.getIntegerValueField(.eventSourceUserData) == KMProto.injectMark {
            return Unmanaged.passUnretained(event)
        }

        lock.lock()
        let isDriving = drivingTargetId != nil
        let isKbdOut = kbdOutTargetId != nil
        let isDriven = driven
        let cfg = config
        lock.unlock()

        // 1) Pause hotkey (Issue #2 fix: ignore autorepeat and modified chords)
        if type == .keyDown || type == .keyUp {
            let kc = UInt16(event.getIntegerValueField(.keyboardEventKeycode))
            if kc == cfg.input.pauseHotkeyCode {
                if type == .keyDown {
                    let isRepeat = event.getIntegerValueField(.keyboardEventAutorepeat) != 0
                    let hasModifiers = !event.flags.intersection([.maskCommand, .maskControl, .maskAlternate, .maskShift]).isEmpty
                    if !hasModifiers {
                        lock.lock()
                        hotkeySwallowedDown = true
                        lock.unlock()
                        if !isRepeat {
                            if isDriving {
                                forceReturnHome(reason: "按下热键回到本机")
                            } else if isKbdOut {
                                stopKbdOut(reason: "按下热键收回键盘", cooldown: true)
                            } else {
                                onTogglePause?()
                            }
                        }
                        return nil
                    }
                } else {
                    lock.lock()
                    let wasSwallowed = hotkeySwallowedDown
                    hotkeySwallowedDown = false
                    lock.unlock()
                    if wasSwallowed {
                        return nil
                    }
                }
            }
        }

        // 2) Driven by peer (Issue #2 fix): physical Mac mouse/keyboard pass straight through without Yield/Active!
        if isDriven {
            return Unmanaged.passUnretained(event)
        }

        // 3) Driving mode: forward to target peer; only swallow if handled (don't swallow local keys when !share.keyboard)
        if isDriving {
            return handleEventWhileDriving(type: type, event: event, cfg: cfg)
                ? nil
                : Unmanaged.passUnretained(event)
        }

        // 4) Keyboard-only forwarding mode (CAP_KBD): swallow & forward keyboard, keep local mouse active
        if isKbdOut && (type == .keyDown || type == .keyUp || type == .flagsChanged) {
            forwardKeyboardOnly(type: type, event: event, cfg: cfg)
            return nil
        }

        // 5) Home mode (Issue #2 fix): check edge crossing BEFORE home mouse activity so kbdOut -> driving is seamless
        if type == .mouseMoved {
            if checkAndEnterPeer(event: event) {
                return nil
            }
        }

        // 6) Local mouse activity announces Active (and reclaims keyboard if in kbdOut)
        if isMouseEvent(type) {
            handleHomeMouseActivity(type: type, event: event)
        }
        return Unmanaged.passUnretained(event)
    }

    private func isMouseEvent(_ type: CGEventType) -> Bool {
        switch type {
        case .mouseMoved, .leftMouseDown, .rightMouseDown, .otherMouseDown,
             .leftMouseDragged, .rightMouseDragged, .otherMouseDragged, .scrollWheel:
            return true
        default:
            return false
        }
    }

    private func handleHomeMouseActivity(type: CGEventType, event: CGEvent) {
        let now = ProcessInfo.processInfo.systemUptime
        var activeTriggered = false
        switch type {
        case .leftMouseDown, .rightMouseDown, .otherMouseDown, .scrollWheel:
            activeTriggered = true
        case .mouseMoved, .leftMouseDragged, .rightMouseDragged, .otherMouseDragged:
            let (dx, dy) = Self.eventMouseDelta(event)
            lock.lock()
            // Ignore warp-contaminated deltas immediately after showAndRestoreCursor warps the cursor.
            if (now - lastRestoreWarpAt) < 0.15 {
                lock.unlock()
                return
            }
            // Issue #2 fix: 300ms idle reset + 24px threshold matching Windows ACTIVE_MOVE_PX / ACTIVE_IDLE_MS
            if (now - homeMoveAccumAt) > Self.activeIdleSec {
                homeMoveAccum = 0
            }
            homeMoveAccumAt = now
            homeMoveAccum += hypot(dx, dy)
            if homeMoveAccum >= Self.activeMoveThreshold {
                homeMoveAccum = 0
                activeTriggered = true
            }
            lock.unlock()
        default:
            break
        }

        guard activeTriggered else { return }

        var needStopKbd = false
        var sendActive = false

        lock.lock()
        if kbdOutTargetId != nil {
            needStopKbd = true
        }
        let anyKbdPeer = peers.values.contains { ($0.caps & KMProto.capKbd) != 0 && !config.isPeerPaused($0.nodeId) }
        if anyKbdPeer && !paused && !kbdIn {
            if (now - lastActiveSentAt) >= Self.activeThrottleSec {
                lastActiveSentAt = now
                sendActive = true
            }
        }
        lock.unlock()

        if needStopKbd {
            stopKbdOut(reason: "本机鼠标活动，收回键盘", cooldown: false)
        }
        if sendActive {
            onBroadcastActive?()
        }
    }

    // MARK: - Canvas Topology Snapshot (must hold `lock`)

    private func buildCanvasNodesLocked() -> (local: CanvasNode, peers: [CanvasNode], all: [CanvasNode]) {
        let localId = config.nodeId
        let localPos = canvasNodes[localId] ?? NodePos(x: 0, y: 0, scale: 1.0)
        let localNode = CanvasNode(id: localId, desk: localDesk, pos: localPos)

        var peerNodes: [CanvasNode] = []
        peerNodes.reserveCapacity(peers.count)
        let sortedPeerIds = peers.keys.sorted()
        for pid in sortedPeerIds {
            if config.isPeerPaused(pid) { continue }
            guard let ps = peers[pid], !ps.desk.isEmpty else { continue }
            let pos: NodePos
            if let existing = canvasNodes[pid] {
                pos = existing
            } else if peers.count == 1 {
                pos = CanvasLayout.peerPosFromLayout(mePos: localPos, mine: localDesk, peer: ps.desk, layout: config.layout.layout)
            } else {
                var tmpMap: [String: NodePos] = [localId: localPos]
                var tmpDesks: [String: Desk] = [localId: localDesk]
                for pn in peerNodes {
                    tmpMap[pn.id] = pn.pos
                    tmpDesks[pn.id] = pn.desk
                }
                pos = CanvasLayout.autoPlace(existing: tmpMap, desks: tmpDesks)
            }
            peerNodes.append(CanvasNode(id: pid, desk: ps.desk, pos: pos))
        }

        var all = [localNode]
        all.append(contentsOf: peerNodes)
        return (localNode, peerNodes, all)
    }

    // MARK: - Home -> Driving

    private func checkAndEnterPeer(event: CGEvent) -> Bool {
        let loc = event.location
        let now = ProcessInfo.processInfo.systemUptime
        var (dx, dy) = Self.eventMouseDelta(event)

        lock.lock()
        let prevLoc = lastHomeLoc
        lastHomeLoc = loc
        guard !peers.isEmpty, !paused, !driven, config.share.mouse, !localDesk.isEmpty else {
            lock.unlock()
            return false
        }
        if now < yieldCooldownUntil {
            lock.unlock()
            return false
        }
        // Apple trackpad drivers (mouseEventSubtype == 3) mix CGWarpMouseCursorPosition displacement
        // into the next 1-2 mouseMoved deltas; ignore spurious huge deltas right after restoring home.
        if (now - lastRestoreWarpAt) < 0.08 && hypot(dx, dy) > 150.0 {
            lock.unlock()
            return false
        }

        // Slow subpixel trackpad movement can report delta=(0, 0) even as `loc` advances across the edge.
        if dx == 0 && dy == 0, let prev = prevLoc {
            dx = loc.x - prev.x
            dy = loc.y - prev.y
        }

        // Map Quartz logical point location into physical-pixel wire space (edge-aware for HiDPI/trackpads).
        let pt = displayMapper.quartzToWire(x: loc.x, y: loc.y, dx: dx, dy: dy)
        let clamped = localDesk.clamp(pt)
        if let ds = disarmedSide {
            if !localDesk.onOuterEdge(side: ds, point: clamped) || (now - returnedAt) >= Self.rearmDelaySec {
                disarmedSide = nil
            }
        }

        // Determine candidate exit sides based on mouse movement delta
        var pushSides: [Side] = []
        let hSide: Side? = dx > 0 ? .right : (dx < 0 ? .left : nil)
        let vSide: Side? = dy > 0 ? .bottom : (dy < 0 ? .top : nil)
        if abs(dx) >= abs(dy) {
            if let h = hSide { pushSides.append(h) }
            if let v = vSide { pushSides.append(v) }
        } else {
            if let v = vSide { pushSides.append(v) }
            if let h = hSide { pushSides.append(h) }
        }
        guard !pushSides.isEmpty else {
            lock.unlock()
            return false
        }

        let (localNode, peerNodes, _) = buildCanvasNodesLocked()
        var found: CrossingResult?
        for side in pushSides {
            if side == disarmedSide { continue }
            guard localDesk.onOuterEdge(side: side, point: clamped) else { continue }
            if let cross = CanvasLayout.findCrossing(from: localNode, side: side, point: clamped, candidates: peerNodes) {
                found = cross
                break
            }
        }
        guard let crossing = found else {
            lock.unlock()
            return false
        }

        // Seamless kbdOut handoff if entering the same peer, or stop kbdOut on another peer
        var prevEpoch: UInt32 = 0
        var leaveOtherKbd: (nodeId: String, epoch: UInt32)?
        let wasKbdOut = (kbdOutTargetId != nil)
        if let curKbdId = kbdOutTargetId {
            if curKbdId == crossing.targetId {
                prevEpoch = kbdOutEpoch
            } else {
                leaveOtherKbd = (curKbdId, kbdOutEpoch)
                peerKeysHeld.removeAll()
            }
            kbdOutTargetId = nil
        } else {
            peerKeysHeld.removeAll()
        }

        epoch &+= 1
        if epoch == 0 { epoch = 1 }
        let newEpoch = epoch
        moveSeq = 0
        drivingTargetId = crossing.targetId
        vcursor = VirtualCursor(pos: crossing.entryPoint)
        exitPoint = clamped
        exitSide = crossing.exitSide
        let (sx, sy) = displayMapper.deltaScale(atQuartzX: loc.x, y: loc.y)
        drivingScaleX = sx
        drivingScaleY = sy
        peerButtonsHeld.removeAll()
        lastModifierFlags = event.flags.rawValue
        lock.unlock()

        if let oldKbd = leaveOtherKbd {
            onSendMsg?(oldKbd.nodeId, .kbdLeave(epoch: oldKbd.epoch))
        }
        hideAndFreezeCursor(expectedEpoch: newEpoch)
        onSendMsg?(crossing.targetId, .enter(epoch: newEpoch, x: crossing.entryPoint.x, y: crossing.entryPoint.y, prev: prevEpoch))
        if wasKbdOut { onKbdOutChanged?(nil) }
        onDrivingChanged?(crossing.targetId)
        return true
    }

    // MARK: - Driving & KbdOut Forwarding

    private func forwardKeyboardOnly(type: CGEventType, event: CGEvent, cfg: KMConfig) {
        guard cfg.share.keyboard else { return }
        switch type {
        case .keyDown, .keyUp:
            let kc = UInt16(event.getIntegerValueField(.keyboardEventKeycode))
            guard let wk = KeyMap.macToWin(macKeyCode: kc, smartModifiers: cfg.input.smartModifiers) else { return }
            let down = (type == .keyDown)
            lock.lock()
            guard let targetId = kbdOutTargetId else { lock.unlock(); return }
            let curEpoch = kbdOutEpoch
            if down { peerKeysHeld.insert(wk) } else { peerKeysHeld.remove(wk) }
            lock.unlock()
            onSendMsg?(targetId, .key(epoch: curEpoch, scan: wk.scan, ext: wk.ext, vk: wk.vk, down: down))

        case .flagsChanged:
            let kc = UInt16(event.getIntegerValueField(.keyboardEventKeycode))
            let newFlags = event.flags.rawValue
            lock.lock()
            guard let targetId = kbdOutTargetId else { lock.unlock(); return }
            let curEpoch = kbdOutEpoch
            let prevFlags = lastModifierFlags
            lastModifierFlags = newFlags
            lock.unlock()

            if kc == KeyMap.kVK_CapsLock {
                let alphaMask = CGEventFlags.maskAlphaShift.rawValue
                guard (newFlags & alphaMask) != (prevFlags & alphaMask),
                      let wk = KeyMap.macToWin(macKeyCode: kc, smartModifiers: cfg.input.smartModifiers) else {
                    return
                }
                // macOS emits a single flagsChanged per CapsLock state flip; Windows toggles on KEY_DOWN.
                // Send a complete tap without storing CapsLock in peerKeysHeld so it never gets stuck.
                onSendMsg?(targetId, .key(epoch: curEpoch, scan: wk.scan, ext: wk.ext, vk: wk.vk, down: true))
                onSendMsg?(targetId, .key(epoch: curEpoch, scan: wk.scan, ext: wk.ext, vk: wk.vk, down: false))
                return
            }

            let down = modifierIsDown(keyCode: kc, newFlags: newFlags, prevFlags: prevFlags)
            guard let wk = KeyMap.macToWin(macKeyCode: kc, smartModifiers: cfg.input.smartModifiers) else { return }
            lock.lock()
            if down { peerKeysHeld.insert(wk) } else { peerKeysHeld.remove(wk) }
            lock.unlock()
            onSendMsg?(targetId, .key(epoch: curEpoch, scan: wk.scan, ext: wk.ext, vk: wk.vk, down: down))
        default:
            break
        }
    }

    /// Handles an input event while driving a peer. Returns `true` to swallow locally, `false` to pass through locally.
    private func handleEventWhileDriving(type: CGEventType, event: CGEvent, cfg: KMConfig) -> Bool {
        switch type {
        case .mouseMoved, .leftMouseDragged, .rightMouseDragged, .otherMouseDragged:
            let (dx, dy) = Self.eventMouseDelta(event)
            if dx == 0 && dy == 0 { return true }

            lock.lock()
            guard let curTargetId = drivingTargetId else { lock.unlock(); return false }
            let (_, _, allNodes) = buildCanvasNodesLocked()
            guard let curNode = allNodes.first(where: { $0.id == curTargetId }) else {
                lock.unlock()
                forceReturnHome(reason: "目标排布已失效")
                return true
            }
            let allowCross = peerButtonsHeld.isEmpty
            let scaledDx = dx * drivingScaleX
            let scaledDy = dy * drivingScaleY
            let step = vcursor.stepMulti(
                dx: scaledDx,
                dy: scaledDy,
                speed: cfg.input.speed,
                current: curNode,
                localId: cfg.nodeId,
                allNodes: allNodes,
                allowCross: allowCross
            )
            let curEpoch = epoch
            switch step {
            case let .moved(p):
                moveSeq &+= 1
                let seq = moveSeq
                lock.unlock()
                onSendMove?(curTargetId, curEpoch, seq, p.x, p.y)

            case let .returnHome(backPt, homeSide):
                let nudged = nudgeInward(point: backPt, side: homeSide, desk: localDesk, mapper: displayMapper)
                lock.unlock()
                finishDriving(returnPoint: nudged, disarmed: homeSide)

            case let .switchPeer(nextId, entry, _):
                // Direct A -> B -> C chaining: leave B, bump epoch, enter C, keep local cursor hidden & parked
                let oldTargetId = curTargetId
                let oldEpoch = curEpoch
                epoch &+= 1
                if epoch == 0 { epoch = 1 }
                let newEpoch = epoch
                moveSeq = 0
                drivingTargetId = nextId
                vcursor = VirtualCursor(pos: entry)
                peerButtonsHeld.removeAll()
                peerKeysHeld.removeAll()
                lock.unlock()

                onSendMsg?(oldTargetId, .leave(epoch: oldEpoch))
                onSendMsg?(nextId, .enter(epoch: newEpoch, x: entry.x, y: entry.y, prev: 0))
                onDrivingChanged?(nextId)
                kmlog("跨屏接力：\(oldTargetId) → \(nextId)")
            }
            return true

        case .leftMouseDown, .leftMouseUp:
            forwardButton(.left, down: type == .leftMouseDown)
            return true
        case .rightMouseDown, .rightMouseUp:
            forwardButton(.right, down: type == .rightMouseDown)
            return true
        case .otherMouseDown, .otherMouseUp:
            let num = event.getIntegerValueField(.mouseEventButtonNumber)
            let btn: MouseButton = (num == 2) ? .middle : (num == 3 ? .x1 : .x2)
            forwardButton(btn, down: type == .otherMouseDown)
            return true

        case .scrollWheel:
            var dv = Int32(event.getIntegerValueField(.scrollWheelEventDeltaAxis1))
            var dh = Int32(event.getIntegerValueField(.scrollWheelEventDeltaAxis2))
            if dv == 0 && dh == 0 {
                let pv = event.getIntegerValueField(.scrollWheelEventPointDeltaAxis1)
                let ph = event.getIntegerValueField(.scrollWheelEventPointDeltaAxis2)
                dv = Int32(pv == 0 ? 0 : (pv > 0 ? max(1, pv / 10) : min(-1, pv / 10)))
                dh = Int32(ph == 0 ? 0 : (ph > 0 ? max(1, ph / 10) : min(-1, ph / 10)))
            }
            lock.lock()
            guard let targetId = drivingTargetId else { lock.unlock(); return false }
            let curEpoch = epoch
            let pos = vcursor.pos
            lock.unlock()

            let sign: Int32 = cfg.input.invertWheel ? -1 : 1
            if dv != 0 {
                onSendMsg?(targetId, .wheel(epoch: curEpoch, x: pos.x, y: pos.y, delta: dv * 40 * sign, horizontal: false))
            }
            if dh != 0 {
                onSendMsg?(targetId, .wheel(epoch: curEpoch, x: pos.x, y: pos.y, delta: -dh * 40 * sign, horizontal: true))
            }
            return true

        case .keyDown, .keyUp:
            let kc = UInt16(event.getIntegerValueField(.keyboardEventKeycode))
            let down = (type == .keyDown)
            guard let wk = KeyMap.macToWin(macKeyCode: kc, smartModifiers: cfg.input.smartModifiers) else {
                return cfg.share.keyboard
            }
            lock.lock()
            guard let targetId = drivingTargetId else { lock.unlock(); return false }
            let curEpoch = epoch
            if !cfg.share.keyboard {
                // Issue #2 fix: if keyboard sharing is off, only forward keyUp for keys already held on peer;
                // otherwise pass straight through to local Mac!
                if !down && peerKeysHeld.contains(wk) {
                    peerKeysHeld.remove(wk)
                    lock.unlock()
                    onSendMsg?(targetId, .key(epoch: curEpoch, scan: wk.scan, ext: wk.ext, vk: wk.vk, down: false))
                    return true
                }
                lock.unlock()
                return false
            }
            if down { peerKeysHeld.insert(wk) } else { peerKeysHeld.remove(wk) }
            lock.unlock()
            onSendMsg?(targetId, .key(epoch: curEpoch, scan: wk.scan, ext: wk.ext, vk: wk.vk, down: down))
            return true

        case .flagsChanged:
            let kc = UInt16(event.getIntegerValueField(.keyboardEventKeycode))
            let newFlags = event.flags.rawValue
            lock.lock()
            guard let targetId = drivingTargetId else { lock.unlock(); return false }
            let curEpoch = epoch
            let prevFlags = lastModifierFlags
            lastModifierFlags = newFlags
            lock.unlock()

            if kc == KeyMap.kVK_CapsLock {
                if !cfg.share.keyboard { return false }
                let alphaMask = CGEventFlags.maskAlphaShift.rawValue
                if (newFlags & alphaMask) != (prevFlags & alphaMask),
                   let wk = KeyMap.macToWin(macKeyCode: kc, smartModifiers: cfg.input.smartModifiers) {
                    onSendMsg?(targetId, .key(epoch: curEpoch, scan: wk.scan, ext: wk.ext, vk: wk.vk, down: true))
                    onSendMsg?(targetId, .key(epoch: curEpoch, scan: wk.scan, ext: wk.ext, vk: wk.vk, down: false))
                }
                return true
            }

            let down = modifierIsDown(keyCode: kc, newFlags: newFlags, prevFlags: prevFlags)
            guard let wk = KeyMap.macToWin(macKeyCode: kc, smartModifiers: cfg.input.smartModifiers) else {
                return cfg.share.keyboard
            }
            lock.lock()
            if !cfg.share.keyboard {
                if !down && peerKeysHeld.contains(wk) {
                    peerKeysHeld.remove(wk)
                    lock.unlock()
                    onSendMsg?(targetId, .key(epoch: curEpoch, scan: wk.scan, ext: wk.ext, vk: wk.vk, down: false))
                    return true
                }
                lock.unlock()
                return false
            }
            if down { peerKeysHeld.insert(wk) } else { peerKeysHeld.remove(wk) }
            lock.unlock()
            onSendMsg?(targetId, .key(epoch: curEpoch, scan: wk.scan, ext: wk.ext, vk: wk.vk, down: down))
            return true

        default:
            return true
        }
    }

    private func forwardButton(_ button: MouseButton, down: Bool) {
        lock.lock()
        guard let targetId = drivingTargetId else { lock.unlock(); return }
        let curEpoch = epoch
        let pos = vcursor.pos
        if down { peerButtonsHeld.insert(button) } else { peerButtonsHeld.remove(button) }
        lock.unlock()
        onSendMsg?(targetId, .button(epoch: curEpoch, x: pos.x, y: pos.y, button: button, down: down))
    }

    private func modifierIsDown(keyCode kc: UInt16, newFlags: UInt64, prevFlags: UInt64) -> Bool {
        switch kc {
        case KeyMap.kVK_Command:
            return (newFlags & Self.maskLCommand) != 0 || ((newFlags & CGEventFlags.maskCommand.rawValue) != 0 && (newFlags & Self.maskRCommand) == 0)
        case KeyMap.kVK_RightCommand:
            return (newFlags & Self.maskRCommand) != 0
        case KeyMap.kVK_Shift:
            return (newFlags & Self.maskLShift) != 0 || ((newFlags & CGEventFlags.maskShift.rawValue) != 0 && (newFlags & Self.maskRShift) == 0)
        case KeyMap.kVK_RightShift:
            return (newFlags & Self.maskRShift) != 0
        case KeyMap.kVK_Option:
            return (newFlags & Self.maskLOption) != 0 || ((newFlags & CGEventFlags.maskAlternate.rawValue) != 0 && (newFlags & Self.maskROption) == 0)
        case KeyMap.kVK_RightOption:
            return (newFlags & Self.maskROption) != 0
        case KeyMap.kVK_Control:
            return (newFlags & Self.maskLControl) != 0 || ((newFlags & CGEventFlags.maskControl.rawValue) != 0 && (newFlags & Self.maskRControl) == 0)
        case KeyMap.kVK_RightControl:
            return (newFlags & Self.maskRControl) != 0
        case KeyMap.kVK_CapsLock:
            return (newFlags & CGEventFlags.maskAlphaShift.rawValue) != 0
        default:
            return newFlags > prevFlags
        }
    }

    private func stopKbdOut(reason: String, cooldown: Bool) {
        lock.lock()
        guard let targetId = kbdOutTargetId else { lock.unlock(); return }
        kbdOutTargetId = nil
        let curEpoch = kbdOutEpoch
        peerKeysHeld.removeAll()
        if cooldown {
            kbdCooldownUntil = ProcessInfo.processInfo.systemUptime + Self.kbdCooldownSec
        }
        lock.unlock()

        onSendMsg?(targetId, .kbdLeave(epoch: curEpoch))
        onKbdOutChanged?(nil)
        kmlog("结束仅转发键盘：\(reason)")
    }

    private func forceReturnHome(reason: String) {
        lock.lock()
        guard drivingTargetId != nil else { lock.unlock(); return }
        let side = exitSide
        let back = nudgeInward(point: exitPoint, side: side, desk: localDesk, mapper: displayMapper)
        lock.unlock()
        kmlog("结束跨屏控制：\(reason)")
        finishDriving(returnPoint: back, disarmed: side)
    }

    private func finishDriving(returnPoint: KMPoint, disarmed: Side) {
        lock.lock()
        guard let targetId = drivingTargetId else { lock.unlock(); return }
        drivingTargetId = nil
        let curEpoch = epoch
        peerButtonsHeld.removeAll()
        peerKeysHeld.removeAll()
        disarmedSide = disarmed
        returnedAt = ProcessInfo.processInfo.systemUptime
        lock.unlock()

        onSendMsg?(targetId, .leave(epoch: curEpoch))
        showAndRestoreCursor(at: returnPoint)
        onDrivingChanged?(nil)
    }

    // Issue #2 fix: dedicated `cursorLock` (`cursorLock` -> `lock`) eliminates cross-thread cursor freeze/hide races.
    // Trackpad fix: do NOT call CGWarpMouseCursorPosition when entering driving mode.
    // On macOS, Apple Magic Trackpad & MacBook built-in Trackpad drivers (mouseEventSubtype == 3)
    // inject the CGWarp displacement (plus a multi-frame acceleration decay tail) directly into
    // subsequent mouseEventDeltaX/Y values even after CGAssociateMouseAndMouseCursorPosition(0).
    // Because warping from any edge to screen center always points opposite to the exit edge,
    // it caused VirtualCursor to bounce back home within 1 frame (~8ms). Decoupling with
    // CGAssociateMouseAndMouseCursorPosition(0) + CGDisplayHideCursor freezes the cursor with zero warp delta.
    private func hideAndFreezeCursor(expectedEpoch: UInt32) {
        cursorLock.lock()
        defer { cursorLock.unlock() }
        lock.lock()
        let shouldHide = (drivingTargetId != nil && epoch == expectedEpoch)
        lock.unlock()
        guard shouldHide else { return }

        CGAssociateMouseAndMouseCursorPosition(0)
        if !cursorHidden {
            CGDisplayHideCursor(CGMainDisplayID())
            cursorHidden = true
        }
    }

    private func showAndRestoreCursor(at pt: KMPoint) {
        cursorLock.lock()
        defer { cursorLock.unlock() }
        lock.lock()
        let shouldShow = (drivingTargetId == nil)
        let (qx, qy) = displayMapper.wireToQuartz(pt)
        let qpt = CGPoint(x: qx, y: qy)
        if shouldShow {
            lastRestoreWarpAt = ProcessInfo.processInfo.systemUptime
            lastHomeLoc = qpt
        }
        lock.unlock()
        guard shouldShow else { return }

        if let src = CGEventSource(stateID: .hidSystemState) {
            src.localEventsSuppressionInterval = 0.0
        }
        CGWarpMouseCursorPosition(qpt)
        CGAssociateMouseAndMouseCursorPosition(1)
        if cursorHidden {
            CGDisplayShowCursor(CGMainDisplayID())
            cursorHidden = false
        }
    }

    private func nudgeInward(point p: KMPoint, side: Side, desk: Desk, mapper: DisplayLayoutMapper) -> KMPoint {
        // Step at least 2 Quartz logical points inward so HiDPI edge-snap ([0, 1) pt) does not re-trigger immediately.
        let step = max(Int32(2), Int32(ceil(mapper.scaleAtWire(p) * 2.0)))
        let nudged: KMPoint
        switch side {
        case .right: nudged = KMPoint(p.x - step, p.y)
        case .left: nudged = KMPoint(p.x + step, p.y)
        case .bottom: nudged = KMPoint(p.x, p.y - step)
        case .top: nudged = KMPoint(p.x, p.y + step)
        }
        return desk.clamp(nudged)
    }
}
