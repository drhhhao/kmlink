import AppKit
import CoreGraphics
import Foundation
import KMLinkCore

/// Driven-side input injector on macOS: converts peer protocol messages into Quartz CGEvents
/// tagged with `KMProto.injectMark`, with smooth WiFi cursor playout, proper drag events,
/// click-state tracking (double/triple click), multi-peer session tracking, and full modifier/key release safety.
final class MacInjector: @unchecked Sendable {
    private static let maxHeldKeys = 64

    var isPaused: (@Sendable () -> Bool)?
    var isPeerPaused: (@Sendable (String) -> Bool)?
    var currentInputConfig: (@Sendable () -> InputConfig)?
    /// (isDriven, driverNodeId, epoch)
    var onDrivenChanged: (@Sendable (Bool, String?, UInt32) -> Void)?
    /// (isKbdIn, kbdNodeId, epoch)
    var onKbdInChanged: (@Sendable (Bool, String?, UInt32) -> Void)?
    /// (targetNodeId, epoch)
    var onYieldRequested: (@Sendable (String, UInt32) -> Void)?

    private let cond = NSCondition()
    private var running = false

    private var activeSid: UInt64?
    private var activeNodeId: String?
    private var epoch: UInt32 = 0
    private var active = false

    private var kbdSid: UInt64?
    private var kbdNodeId: String?
    private var kbdEpoch: UInt32?

    private var seq: UInt32 = 0
    private var cursorPos = CGPoint(x: 0, y: 0)
    private var displayMapper = DisplayLayoutMapper.identity(desk: Desk(monitors: [KMRect(l: 0, t: 0, r: 1920, b: 1080)]))

    private var heldKeys: [UInt16] = []
    private var heldModifiers: Set<MacModifierKind> = []
    private var capsLockActive = false
    private var heldButtons: Set<MouseButton> = []
    private var playout = SmoothPlayout()

    // Click count tracking for macOS double/triple-click support
    private var lastClickButton: MouseButton?
    private var lastClickTime: TimeInterval = 0
    private var lastClickPos = CGPoint.zero
    private var clickState: Int64 = 1

    private let eventSource: CGEventSource?

    init() {
        let src = CGEventSource(stateID: .hidSystemState)
        // Issue #2 fix: prevent injected events from triggering macOS's 250ms local HID suppression window.
        src?.localEventsSuppressionInterval = 0.0
        self.eventSource = src
    }

    func setDisplayMapper(_ mapper: DisplayLayoutMapper) {
        cond.lock()
        displayMapper = mapper
        cond.unlock()
    }

    private func wireToQuartzLocked(x: Int32, y: Int32) -> CGPoint {
        let (qx, qy) = displayMapper.wireToQuartz(KMPoint(x, y))
        return CGPoint(x: qx, y: qy)
    }

    func start() {
        cond.lock()
        if running {
            cond.unlock()
            return
        }
        running = true
        cond.unlock()

        let t = Thread { [weak self] in self?.runPlayoutLoop() }
        t.name = "kmlink-inject-play"
        t.qualityOfService = .userInteractive
        t.start()
    }

    func stop() {
        releaseAll()
        cond.lock()
        running = false
        cond.broadcast()
        cond.unlock()
    }

    func endSession(_ endedSid: UInt64) {
        var clearedActive = false
        var clearedKbd = false

        cond.lock()
        let matchActive = active && activeSid == endedSid
        let matchKbd = kbdEpoch != nil && kbdSid == endedSid
        if matchActive || matchKbd {
            releaseLocked()
        }
        if matchActive {
            active = false
            activeSid = nil
            activeNodeId = nil
            playout.reset()
            clearedActive = true
        }
        if matchKbd {
            kbdEpoch = nil
            kbdSid = nil
            kbdNodeId = nil
            clearedKbd = true
        }
        cond.unlock()

        if clearedActive { onDrivenChanged?(false, nil, 0) }
        if clearedKbd { onKbdInChanged?(false, nil, 0) }
    }

    func stale(_ targetSid: UInt64) {
        cond.lock()
        if (active && activeSid == targetSid) || (kbdEpoch != nil && kbdSid == targetSid) {
            releaseLocked()
        }
        cond.unlock()
    }

    func releaseAll() {
        cond.lock()
        let hadActive = active
        let hadKbd = kbdEpoch != nil
        releaseLocked()
        active = false
        activeSid = nil
        activeNodeId = nil
        kbdEpoch = nil
        kbdSid = nil
        kbdNodeId = nil
        playout.reset()
        cond.unlock()
        if hadActive { onDrivenChanged?(false, nil, 0) }
        if hadKbd { onKbdInChanged?(false, nil, 0) }
    }

    func evictPeer(nodeId: String) {
        var clearedActive = false
        var clearedKbd = false
        var yieldEp: UInt32?

        cond.lock()
        let matchActive = active && activeNodeId == nodeId
        let matchKbd = kbdEpoch != nil && kbdNodeId == nodeId
        if matchActive || matchKbd {
            releaseLocked()
        }
        if matchActive {
            yieldEp = epoch
            active = false
            activeSid = nil
            activeNodeId = nil
            playout.reset()
            clearedActive = true
        }
        if matchKbd {
            if yieldEp == nil { yieldEp = kbdEpoch }
            kbdEpoch = nil
            kbdSid = nil
            kbdNodeId = nil
            clearedKbd = true
        }
        cond.unlock()

        if clearedActive { onDrivenChanged?(false, nil, 0) }
        if clearedKbd { onKbdInChanged?(false, nil, 0) }
        if let ep = yieldEp {
            onYieldRequested?(nodeId, ep)
        }
    }

    func enter(nodeId: String, sid targetSid: UInt64, epoch newEpoch: UInt32, x: Int32, y: Int32, prev: UInt32 = 0) {
        let paused = (isPaused?() ?? false) || (isPeerPaused?(nodeId) ?? false)
        var yieldPeers: [(String, UInt32)] = []
        var clearedKbd = false

        cond.lock()
        if paused {
            let wasActiveSame = active && activeSid == targetSid
            let wasKbdSame = kbdEpoch != nil && kbdSid == targetSid
            if wasActiveSame || wasKbdSame {
                releaseLocked()
            }
            if wasActiveSame {
                active = false
                activeSid = nil
                activeNodeId = nil
                playout.reset()
            }
            if wasKbdSame {
                kbdEpoch = nil
                kbdSid = nil
                kbdNodeId = nil
            }
            cond.unlock()
            if wasActiveSame { onDrivenChanged?(false, nil, 0) }
            if wasKbdSame { onKbdInChanged?(false, nil, 0) }
            onYieldRequested?(nodeId, newEpoch)
            return
        }

        // If another peer was actively driving us, release its held inputs and yield it
        if active, let prevSid = activeSid, prevSid != targetSid {
            let oldNode = activeNodeId
            let oldEp = epoch
            releaseLocked()
            active = false
            activeSid = nil
            activeNodeId = nil
            playout.reset()
            if let oldNode {
                yieldPeers.append((oldNode, oldEp))
            }
        }

        // If another peer held kbdIn, release and yield it
        if let curKbdEp = kbdEpoch, let curKbdSid = kbdSid, curKbdSid != targetSid {
            let oldKbdNode = kbdNodeId
            releaseLocked()
            kbdEpoch = nil
            kbdSid = nil
            kbdNodeId = nil
            clearedKbd = true
            if let oldKbdNode {
                yieldPeers.append((oldKbdNode, curKbdEp))
            }
        }

        let carry = prev != 0 && kbdSid == targetSid && kbdEpoch == prev
        if !carry && ((active && epoch != newEpoch) || !heldKeys.isEmpty || !heldButtons.isEmpty) {
            releaseLocked()
        }
        if kbdEpoch != nil {
            kbdEpoch = nil
            kbdSid = nil
            kbdNodeId = nil
            clearedKbd = true
        }

        playout.reset()
        activeSid = targetSid
        activeNodeId = nodeId
        epoch = newEpoch
        active = true
        seq = 0
        let pt = wireToQuartzLocked(x: x, y: y)
        cursorPos = pt
        injectMoveLocked(to: pt, forceWarp: true)
        cond.unlock()

        for (ynode, yep) in yieldPeers {
            onYieldRequested?(ynode, yep)
        }
        if clearedKbd { onKbdInChanged?(false, nil, 0) }
        onDrivenChanged?(true, nodeId, newEpoch)
    }

    func kbdEnter(nodeId: String, sid targetSid: UInt64, epoch newEpoch: UInt32, prev: UInt32) {
        let paused = (isPaused?() ?? false) || (isPeerPaused?(nodeId) ?? false)
        var yieldPeers: [(String, UInt32)] = []
        var clearedActive = false

        cond.lock()
        if paused {
            let wasActiveSame = active && activeSid == targetSid
            let wasKbdSame = kbdEpoch != nil && kbdSid == targetSid
            if wasActiveSame || wasKbdSame {
                releaseLocked()
            }
            if wasActiveSame {
                active = false
                activeSid = nil
                activeNodeId = nil
                playout.reset()
            }
            if wasKbdSame {
                kbdEpoch = nil
                kbdSid = nil
                kbdNodeId = nil
            }
            cond.unlock()
            if wasActiveSame { onDrivenChanged?(false, nil, 0) }
            if wasKbdSame { onKbdInChanged?(false, nil, 0) }
            onYieldRequested?(nodeId, newEpoch)
            return
        }

        // Do not let a kbd-only peer hijack an active mouse+kbd driver from a different machine
        if active, let curActiveSid = activeSid, curActiveSid != targetSid {
            cond.unlock()
            onYieldRequested?(nodeId, newEpoch)
            return
        }

        // If a different peer held kbdIn, release and yield it
        if let oldKbdEp = kbdEpoch, let oldKbdSid = kbdSid, oldKbdSid != targetSid {
            let oldKbdNode = kbdNodeId
            releaseLocked()
            kbdEpoch = nil
            kbdSid = nil
            kbdNodeId = nil
            if let oldKbdNode {
                yieldPeers.append((oldKbdNode, oldKbdEp))
            }
        }

        let carry = prev != 0 && active && activeSid == targetSid && epoch == prev
        if active && activeSid == targetSid {
            if carry {
                releaseButtonsOnlyLocked()
            } else {
                releaseLocked()
            }
            active = false
            activeSid = nil
            activeNodeId = nil
            playout.reset()
            clearedActive = true
        } else if !carry && (!heldKeys.isEmpty || !heldButtons.isEmpty) {
            releaseLocked()
        }

        kbdSid = targetSid
        kbdNodeId = nodeId
        kbdEpoch = newEpoch
        cond.unlock()

        for (ynode, yep) in yieldPeers {
            onYieldRequested?(ynode, yep)
        }
        if clearedActive { onDrivenChanged?(false, nil, 0) }
        onKbdInChanged?(true, nodeId, newEpoch)
    }

    func kbdLeave(sid targetSid: UInt64, epoch targetEpoch: UInt32) {
        cond.lock()
        guard kbdSid == targetSid, kbdEpoch == targetEpoch else {
            cond.unlock()
            return
        }
        releaseLocked()
        kbdEpoch = nil
        kbdSid = nil
        kbdNodeId = nil
        cond.unlock()
        onKbdInChanged?(false, nil, 0)
    }

    func leave(sid targetSid: UInt64, epoch targetEpoch: UInt32) {
        cond.lock()
        guard active, activeSid == targetSid, epoch == targetEpoch else {
            cond.unlock()
            return
        }
        releaseLocked()
        active = false
        activeSid = nil
        activeNodeId = nil
        playout.reset()
        cond.unlock()

        onDrivenChanged?(false, nil, 0)
    }

    func moved(sid targetSid: UInt64, epoch targetEpoch: UInt32, seq newSeq: UInt32, x: Int32, y: Int32, t: UInt32) {
        cond.lock()
        guard active, activeSid == targetSid, epoch == targetEpoch, newSeq > seq else {
            cond.unlock()
            return
        }
        if t == 0 {
            seq = newSeq
            let pt = wireToQuartzLocked(x: x, y: y)
            cursorPos = pt
            injectMoveLocked(to: pt, forceWarp: false)
            cond.unlock()
            return
        }
        let now = SmoothClock.nowUs()
        playout.push(now: now, raw: t, item: SmoothItem(epoch: targetEpoch, seq: newSeq, x: x, y: y))
        _ = pollPlayoutLocked(now: now)
        if playout.isPending {
            cond.signal()
        }
        cond.unlock()
    }

    func button(sid targetSid: UInt64, epoch targetEpoch: UInt32, x: Int32, y: Int32, button: MouseButton, down: Bool) {
        cond.lock()
        guard active, activeSid == targetSid, epoch == targetEpoch else {
            cond.unlock()
            return
        }
        playout.flush()
        let pt = wireToQuartzLocked(x: x, y: y)
        cursorPos = pt
        injectMoveLocked(to: pt, forceWarp: false)

        if down {
            let now = ProcessInfo.processInfo.systemUptime
            let dist = hypot(pt.x - lastClickPos.x, pt.y - lastClickPos.y)
            if lastClickButton == button && (now - lastClickTime) <= 0.5 && dist <= 5.0 {
                clickState = min(clickState + 1, 3)
            } else {
                clickState = 1
            }
            lastClickButton = button
            lastClickTime = now
            lastClickPos = pt
            heldButtons.insert(button)
        } else {
            heldButtons.remove(button)
        }

        postButtonLocked(button: button, down: down, at: pt, clickCount: clickState)
        cond.unlock()
    }

    func wheel(sid targetSid: UInt64, epoch targetEpoch: UInt32, x: Int32, y: Int32, delta: Int32, horizontal: Bool) {
        guard delta != 0 else { return }
        let invert = currentInputConfig?().invertWheel ?? false

        cond.lock()
        guard active, activeSid == targetSid, epoch == targetEpoch else {
            cond.unlock()
            return
        }
        playout.flush()
        let pt = wireToQuartzLocked(x: x, y: y)
        cursorPos = pt
        injectMoveLocked(to: pt, forceWarp: false)

        var lines = Int32((Double(delta) * 3.0 / 120.0).rounded())
        if lines == 0 { lines = delta > 0 ? 1 : -1 }
        if invert { lines = -lines }

        let v: Int32 = horizontal ? 0 : lines
        let h: Int32 = horizontal ? -lines : 0

        if let ev = CGEvent(
            scrollWheelEvent2Source: eventSource,
            units: .line,
            wheelCount: 2,
            wheel1: v,
            wheel2: h,
            wheel3: 0
        ) {
            ev.location = pt
            ev.flags = currentFlagsLocked()
            ev.setIntegerValueField(.eventSourceUserData, value: KMProto.injectMark)
            ev.post(tap: .cghidEventTap)
        }
        cond.unlock()
    }

    func key(sid targetSid: UInt64, epoch targetEpoch: UInt32, scan: UInt16, ext: Bool, vk: UInt16, down: Bool) {
        guard scan != 0 || vk != 0 else { return }
        let smart = currentInputConfig?().smartModifiers ?? true
        guard let macKC = KeyMap.winToMac(scan: scan, ext: ext, vk: vk, smartModifiers: smart) else {
            return
        }

        cond.lock()
        let activeKeyOk = active && activeSid == targetSid && epoch == targetEpoch
        let kbdKeyOk = kbdSid == targetSid && kbdEpoch == targetEpoch
        guard activeKeyOk || kbdKeyOk else {
            cond.unlock()
            return
        }
        if down && heldKeys.count >= Self.maxHeldKeys && !heldKeys.contains(macKC) {
            cond.unlock()
            return
        }

        if let mod = KeyMap.modifierKind(forMacKeyCode: macKC) {
            if mod == .capsLock {
                if down {
                    capsLockActive.toggle()
                }
            } else if down {
                heldModifiers.insert(mod)
            } else {
                heldModifiers.remove(mod)
            }
        }

        if down {
            if !heldKeys.contains(macKC) {
                heldKeys.append(macKC)
            }
        } else {
            heldKeys.removeAll { $0 == macKC }
        }

        postKeyLocked(macKeyCode: macKC, down: down)
        cond.unlock()
    }

    // MARK: - Playout Thread

    private func runPlayoutLoop() {
        cond.lock()
        while running {
            let now = SmoothClock.nowUs()
            let wake = pollPlayoutLocked(now: now)
            if let w = wake {
                let waitSec = Double(max(w - now, 0)) / 1_000_000.0
                _ = cond.wait(until: Date().addingTimeInterval(waitSec))
            } else {
                cond.wait()
            }
        }
        cond.unlock()
    }

    private func pollPlayoutLocked(now: Int64) -> Int64? {
        let (item, wake) = playout.poll(now: now)
        if let it = item, active, it.epoch == epoch, it.seq > seq {
            seq = it.seq
            let pt = wireToQuartzLocked(x: it.x, y: it.y)
            cursorPos = pt
            injectMoveLocked(to: pt, forceWarp: false)
        }
        return wake
    }

    // MARK: - Low-Level CGEvent Posting (must hold `cond`)

    private func currentFlagsLocked() -> CGEventFlags {
        var flags: CGEventFlags = []
        if heldModifiers.contains(.leftCommand) || heldModifiers.contains(.rightCommand) {
            flags.insert(.maskCommand)
        }
        if heldModifiers.contains(.leftShift) || heldModifiers.contains(.rightShift) {
            flags.insert(.maskShift)
        }
        if heldModifiers.contains(.leftOption) || heldModifiers.contains(.rightOption) {
            flags.insert(.maskAlternate)
        }
        if heldModifiers.contains(.leftControl) || heldModifiers.contains(.rightControl) {
            flags.insert(.maskControl)
        }
        if capsLockActive {
            flags.insert(.maskAlphaShift)
        }
        return flags
    }

    private func injectMoveLocked(to pt: CGPoint, forceWarp: Bool) {
        let dragType: CGEventType
        let dragBtn: CGMouseButton
        if heldButtons.contains(.left) {
            dragType = .leftMouseDragged
            dragBtn = .left
        } else if heldButtons.contains(.right) {
            dragType = .rightMouseDragged
            dragBtn = .right
        } else if heldButtons.contains(.middle) || heldButtons.contains(.x1) || heldButtons.contains(.x2) {
            dragType = .otherMouseDragged
            dragBtn = .center
        } else {
            dragType = .mouseMoved
            dragBtn = .left
        }

        if forceWarp || dragType == .mouseMoved {
            CGWarpMouseCursorPosition(pt)
            // Issue #2 fix: clear WindowServer's 250ms post-warp local HID suppression timer
            // so the driven Mac's own mouse/trackpad/keyboard stay responsive immediately.
            CGAssociateMouseAndMouseCursorPosition(1)
        }

        if let ev = CGEvent(mouseEventSource: eventSource, mouseType: dragType, mouseCursorPosition: pt, mouseButton: dragBtn) {
            ev.flags = currentFlagsLocked()
            ev.setIntegerValueField(.eventSourceUserData, value: KMProto.injectMark)
            ev.post(tap: .cghidEventTap)
        }
    }

    private func postButtonLocked(button: MouseButton, down: Bool, at pt: CGPoint, clickCount: Int64) {
        let type: CGEventType
        let cgBtn: CGMouseButton
        var otherNumber: Int64?
        switch button {
        case .left:
            type = down ? .leftMouseDown : .leftMouseUp
            cgBtn = .left
        case .right:
            type = down ? .rightMouseDown : .rightMouseUp
            cgBtn = .right
        case .middle:
            type = down ? .otherMouseDown : .otherMouseUp
            cgBtn = .center
            otherNumber = 2
        case .x1:
            type = down ? .otherMouseDown : .otherMouseUp
            cgBtn = .center
            otherNumber = 3
        case .x2:
            type = down ? .otherMouseDown : .otherMouseUp
            cgBtn = .center
            otherNumber = 4
        }

        if let ev = CGEvent(mouseEventSource: eventSource, mouseType: type, mouseCursorPosition: pt, mouseButton: cgBtn) {
            ev.flags = currentFlagsLocked()
            ev.setIntegerValueField(.mouseEventClickState, value: clickCount)
            if let num = otherNumber {
                ev.setIntegerValueField(.mouseEventButtonNumber, value: num)
            }
            ev.setIntegerValueField(.eventSourceUserData, value: KMProto.injectMark)
            ev.post(tap: .cghidEventTap)
        }
    }

    private func postKeyLocked(macKeyCode kc: UInt16, down: Bool) {
        if let ev = CGEvent(keyboardEventSource: eventSource, virtualKey: CGKeyCode(kc), keyDown: down) {
            ev.flags = currentFlagsLocked()
            ev.setIntegerValueField(.eventSourceUserData, value: KMProto.injectMark)
            ev.post(tap: .cghidEventTap)
        }
    }

    private func releaseLocked() {
        let keys = heldKeys.reversed()
        heldKeys.removeAll(keepingCapacity: true)
        let mods = heldModifiers
        heldModifiers.removeAll(keepingCapacity: true)

        for kc in keys {
            postKeyLocked(macKeyCode: kc, down: false)
        }
        if !mods.isEmpty {
            let emptyFlags = currentFlagsLocked()
            for mod in mods {
                let kc: UInt16
                switch mod {
                case .leftCommand: kc = KeyMap.kVK_Command
                case .rightCommand: kc = KeyMap.kVK_RightCommand
                case .leftShift: kc = KeyMap.kVK_Shift
                case .rightShift: kc = KeyMap.kVK_RightShift
                case .leftOption: kc = KeyMap.kVK_Option
                case .rightOption: kc = KeyMap.kVK_RightOption
                case .leftControl: kc = KeyMap.kVK_Control
                case .rightControl: kc = KeyMap.kVK_RightControl
                case .capsLock: continue
                }
                if let ev = CGEvent(keyboardEventSource: eventSource, virtualKey: CGKeyCode(kc), keyDown: false) {
                    ev.flags = emptyFlags
                    ev.setIntegerValueField(.eventSourceUserData, value: KMProto.injectMark)
                    ev.post(tap: .cghidEventTap)
                }
            }
        }

        let btns = Array(heldButtons)
        heldButtons.removeAll(keepingCapacity: true)
        for b in btns {
            postButtonLocked(button: b, down: false, at: cursorPos, clickCount: 1)
        }
    }

    private func releaseButtonsOnlyLocked() {
        let btns = Array(heldButtons)
        heldButtons.removeAll(keepingCapacity: true)
        for b in btns {
            postButtonLocked(button: b, down: false, at: cursorPos, clickCount: 1)
        }
    }
}
