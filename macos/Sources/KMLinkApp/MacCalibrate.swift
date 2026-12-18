import AppKit
import CoreGraphics
import Foundation
import KMLinkCore

/// Native AppKit/CoreGraphics full-screen calibration overlay supporting:
/// 1. Cross-PC calibration (Host / Peer) with automatic facing-monitor lock & monitor switcher on multi-monitor Macs.
/// 2. Single-PC multi-monitor calibration (LocalMulti) aligning two displays on the same Mac via `CGConfigureDisplayOrigin`.
@MainActor
final class MacCalibrateOverlay {
    enum Role { case host, peer, localMulti }

    var onSync: ((String, Msg) -> Void)?
    var onApply: ((String, CalibrationResult, UInt64) -> Void)?
    var onCancel: ((String, UInt64) -> Void)?
    var onApplyLocalMonitors: (([KMRect]) -> Void)?

    private var window: CalibrateWindow?
    private var view: CalibrateCanvasView?
    private(set) var activePeerId: String?

    var isActive: Bool { window != nil }

    func startLocalMulti(
        localDesk: Desk,
        mapper: DisplayLayoutMapper,
        axis rawAxis: CalibrationAxis?
    ) -> String? {
        guard localDesk.monitors.count >= 2 else {
            return "至少需要 2 块显示器才能执行同机多屏校准"
        }
        close()
        let monAIdx = localDesk.monitors.firstIndex(where: { $0.l == 0 && $0.t == 0 }) ?? 0
        let monBIdx = (monAIdx + 1) % localDesk.monitors.count
        let ma = localDesk.monitors[monAIdx]
        let mb = localDesk.monitors[monBIdx]
        let initSide = Self.inferPairSide(ma, mb)
        let axis = rawAxis ?? (initSide.isHorizontal ? .horizontal : .vertical)
        let side = axis.normalizeSide(initSide)
        let state = CalibState(
            role: .localMulti,
            sessionId: 0,
            peerId: "",
            peerName: "",
            localNum: 1,
            localName: "",
            localDesk: localDesk,
            localPos: NodePos(),
            peerDesk: Desk(),
            peerPos: NodePos(),
            mapper: mapper,
            monIdx: monAIdx,
            monBIdx: monBIdx,
            axis: axis,
            dual: false,
            side: side,
            localA: Self.defaultCenter(ma, axis: axis),
            localB: Self.defaultCenter(mb, axis: axis),
            localTouched: false,
            peerA: 0,
            peerB: 0,
            peerTouched: false,
            activeLine: 0
        )
        present(state: state)
        return nil
    }

    func startHost(
        sessionId: UInt64,
        peerId: String,
        peerName: String,
        localDesk: Desk,
        localPos: NodePos,
        peerDesk: Desk,
        peerPos: NodePos,
        mapper: DisplayLayoutMapper,
        axis: CalibrationAxis,
        dual: Bool,
        side rawSide: Side
    ) -> Msg {
        close()
        let side = axis.normalizeSide(rawSide)
        let monIdx = CalibrationMath.facingMonitorIndex(desk: localDesk, side: side)
        let peerMonIdx = CalibrationMath.facingMonitorIndex(desk: peerDesk, side: side.opposite)
        let lr = Self.monitorRect(localDesk, idx: monIdx)
        let pr = Self.monitorRect(peerDesk, idx: peerMonIdx)
        let (la, lb) = Self.defaultLines(rect: lr, axis: axis)
        let (pa, pb) = Self.defaultLines(rect: pr, axis: axis)
        let state = CalibState(
            role: .host,
            sessionId: sessionId,
            peerId: peerId,
            peerName: peerName,
            localNum: 1,
            localName: "",
            localDesk: localDesk,
            localPos: localPos,
            peerDesk: peerDesk,
            peerPos: peerPos,
            mapper: mapper,
            monIdx: monIdx,
            monBIdx: 0,
            axis: axis,
            dual: dual,
            side: side,
            localA: la,
            localB: lb,
            localTouched: false,
            peerA: pa,
            peerB: pb,
            peerTouched: false,
            activeLine: 0
        )
        present(state: state)
        return .calibrate(
            sessionId: sessionId,
            action: "start",
            axis: axis.rawValue,
            dual: dual,
            side: side.rawValue,
            peerA: pa,
            peerB: pb,
            peerTouched: false,
            activeLine: 0
        )
    }

    func handleRemote(
        fromId: String,
        localName: String,
        localNum: UInt8,
        localDesk: Desk,
        mapper: DisplayLayoutMapper,
        msg: Msg
    ) {
        guard case let .calibrate(sessionId, action, axisStr, dual, sideStr, peerA, peerB, peerTouched, activeLine) = msg else {
            return
        }
        switch action {
        case "start":
            close()
            let ax = CalibrationAxis.parse(axisStr)
            let sd = ax.normalizeSide(Side(rawValue: sideStr) ?? .right)
            let monIdx = CalibrationMath.facingMonitorIndex(desk: localDesk, side: sd.opposite)
            let r = Self.monitorRect(localDesk, idx: monIdx)
            let (defA, defB) = Self.defaultLines(rect: r, axis: ax)
            let (lo, hi) = Self.axisSpan(rect: r, axis: ax)
            let la = (peerA >= lo && peerA < hi) ? peerA : defA
            var lb = (peerB >= lo && peerB < hi) ? peerB : defB
            if abs(lb - la) < CalibrationMath.minDualGap { lb = defB }
            let state = CalibState(
                role: .peer,
                sessionId: sessionId,
                peerId: fromId,
                peerName: "",
                localNum: localNum,
                localName: localName,
                localDesk: localDesk,
                localPos: NodePos(),
                peerDesk: Desk(),
                peerPos: NodePos(),
                mapper: mapper,
                monIdx: monIdx,
                monBIdx: 0,
                axis: ax,
                dual: dual,
                side: sd,
                localA: la,
                localB: lb,
                localTouched: false,
                peerA: 0,
                peerB: 0,
                peerTouched: false,
                activeLine: min(activeLine, 1)
            )
            present(state: state)
        case "update":
            guard let v = view, v.state.role != .localMulti, v.state.peerId == fromId, v.state.sessionId == sessionId else { return }
            if v.state.role == .host {
                v.state.peerA = peerA
                v.state.peerB = peerB
                if peerTouched { v.state.peerTouched = true }
            } else {
                let ax = CalibrationAxis.parse(axisStr)
                let sd = ax.normalizeSide(Side(rawValue: sideStr) ?? v.state.side)
                let changed = ax != v.state.axis
                v.state.axis = ax
                v.state.dual = dual
                v.state.side = sd
                v.state.activeLine = min(activeLine, 1)
                if changed {
                    v.state.monIdx = CalibrationMath.facingMonitorIndex(desk: v.state.localDesk, side: sd.opposite)
                }
                let r = Self.monitorRect(v.state.localDesk, idx: v.state.monIdx)
                let (lo, hi) = Self.axisSpan(rect: r, axis: ax)
                if changed || (peerA >= lo && peerA < hi) {
                    v.state.localA = min(max(peerA, lo + 4), hi - 5)
                }
                if changed || (peerB >= lo && peerB < hi) {
                    v.state.localB = min(max(peerB, lo + 4), hi - 5)
                }
                if !peerTouched { v.state.localTouched = false }
            }
            v.needsDisplay = true
        case "apply", "cancel":
            if let v = view, v.state.role != .localMulti, v.state.peerId == fromId, (sessionId == 0 || v.state.sessionId == sessionId) {
                close()
            }
        default:
            break
        }
    }

    func cancelAndNotify() {
        guard let v = view else { return }
        let isLocal = v.state.role == .localMulti
        let peerId = v.state.peerId
        let sid = v.state.sessionId
        close()
        if !isLocal {
            onCancel?(peerId, sid)
        }
    }

    func close() {
        window?.orderOut(nil)
        window = nil
        view = nil
        activePeerId = nil
    }

    private func present(state: CalibState) {
        let unionFrame = NSScreen.screens.reduce(NSRect.zero) { acc, s in
            acc.isEmpty ? s.frame : acc.union(s.frame)
        }
        let frame = unionFrame.isEmpty ? (NSScreen.main?.frame ?? NSRect(x: 0, y: 0, width: 1440, height: 900)) : unionFrame
        let win = CalibrateWindow(
            contentRect: frame,
            styleMask: [.borderless],
            backing: .buffered,
            defer: false
        )
        win.isOpaque = false
        win.backgroundColor = .clear
        win.level = .screenSaver
        win.collectionBehavior = [.canJoinAllSpaces, .fullScreenAuxiliary]
        win.ignoresMouseEvents = false
        win.acceptsMouseMovedEvents = true

        let canvas = CalibrateCanvasView(frame: NSRect(origin: .zero, size: frame.size), screenOrigin: frame.origin, state: state)
        canvas.onSync = { [weak self] peerId, msg in self?.onSync?(peerId, msg) }
        canvas.onApply = { [weak self] peerId, res, sid in
            self?.close()
            self?.onApply?(peerId, res, sid)
        }
        canvas.onApplyLocal = { [weak self] rects in
            self?.close()
            self?.onApplyLocalMonitors?(rects)
        }
        canvas.onCancel = { [weak self] peerId, sid, isLocal in
            self?.close()
            if !isLocal { self?.onCancel?(peerId, sid) }
        }
        win.contentView = canvas
        win.makeKeyAndOrderFront(nil)
        win.makeFirstResponder(canvas)
        if state.role != .peer {
            NSApp.activate(ignoringOtherApps: true)
        }
        self.window = win
        self.view = canvas
        self.activePeerId = state.role == .localMulti ? nil : state.peerId
    }

    static func monitorRect(_ desk: Desk, idx: Int) -> KMRect {
        if idx >= 0 && idx < desk.monitors.count { return desk.monitors[idx] }
        return desk.monitors.first ?? KMRect(l: 0, t: 0, r: 1920, b: 1080)
    }

    static func inferPairSide(_ a: KMRect, _ b: KMRect) -> Side {
        let acx = Double(a.l) + Double(a.w) * 0.5
        let acy = Double(a.t) + Double(a.h) * 0.5
        let bcx = Double(b.l) + Double(b.w) * 0.5
        let bcy = Double(b.t) + Double(b.h) * 0.5
        let nx = (bcx - acx) / (Double(max(1, a.w + b.w)) * 0.5)
        let ny = (bcy - acy) / (Double(max(1, a.h + b.h)) * 0.5)
        if abs(nx) >= abs(ny) { return nx >= 0 ? .right : .left }
        return ny >= 0 ? .bottom : .top
    }

    static func defaultCenter(_ r: KMRect, axis: CalibrationAxis) -> Int32 {
        axis == .horizontal ? (r.t + r.h / 2) : (r.l + r.w / 2)
    }

    static func defaultLines(rect r: KMRect, axis: CalibrationAxis) -> (Int32, Int32) {
        let lo = axis == .horizontal ? r.t : r.l
        let len = max(Int32(200), axis == .horizontal ? r.h : r.w)
        let a = lo + Int32((Double(len) * 0.30).rounded())
        let bPos = max(lo + Int32((Double(len) * 0.70).rounded()), a + CalibrationMath.minDualGap)
        return (a, min(bPos, lo + len - 12))
    }

    static func axisSpan(rect r: KMRect, axis: CalibrationAxis) -> (Int32, Int32) {
        axis == .horizontal ? (r.t, r.b) : (r.l, r.r)
    }
}

private final class CalibrateWindow: NSWindow {
    override var canBecomeKey: Bool { true }
    override var canBecomeMain: Bool { true }
}

private struct CalibState {
    var role: MacCalibrateOverlay.Role
    var sessionId: UInt64
    var peerId: String
    var peerName: String
    var localNum: UInt8
    var localName: String
    var localDesk: Desk
    var localPos: NodePos
    var peerDesk: Desk
    var peerPos: NodePos
    var mapper: DisplayLayoutMapper
    var monIdx: Int
    var monBIdx: Int
    var axis: CalibrationAxis
    var dual: Bool
    var side: Side
    var localA: Int32
    var localB: Int32
    var localTouched: Bool
    var peerA: Int32
    var peerB: Int32
    var peerTouched: Bool
    var activeLine: UInt8
}

private final class CalibrateCanvasView: NSView {
    enum BtnId: Equatable { case axisH, axisV, single, dual, switchMon, reset, cancel, finish }

    var state: CalibState
    var onSync: ((String, Msg) -> Void)?
    var onApply: ((String, CalibrationResult, UInt64) -> Void)?
    var onApplyLocal: (([KMRect]) -> Void)?
    var onCancel: ((String, UInt64, Bool) -> Void)?

    private let screenOrigin: CGPoint
    private var btns: [(id: BtnId, rect: CGRect)] = []
    private var hoverBtn: BtnId?
    private var dragging = false
    private var lastSync = Date.distantPast

    init(frame: NSRect, screenOrigin: CGPoint, state: CalibState) {
        self.screenOrigin = screenOrigin
        self.state = state
        super.init(frame: frame)
    }

    @available(*, unavailable)
    required init?(coder: NSCoder) { fatalError() }

    override var acceptsFirstResponder: Bool { true }
    override var isFlipped: Bool { true }

    private var primaryQuartzHeight: CGFloat {
        CGFloat(NSScreen.screens.first?.frame.height ?? bounds.height)
    }

    private func viewToQuartz(_ pt: CGPoint) -> (Double, Double) {
        let screenX = Double(screenOrigin.x + pt.x)
        let cocoaY = Double(screenOrigin.y + (bounds.height - pt.y))
        let qy = Double(primaryQuartzHeight) - cocoaY
        return (screenX, qy)
    }

    private func quartzToView(x: Double, y: Double) -> CGPoint {
        let vx = CGFloat(x) - screenOrigin.x
        let cocoaY = primaryQuartzHeight - CGFloat(y)
        let vy = bounds.height - (cocoaY - screenOrigin.y)
        return CGPoint(x: vx, y: vy)
    }

    private func viewRectForMonitor(_ idx: Int) -> CGRect {
        let m = MacCalibrateOverlay.monitorRect(state.localDesk, idx: idx)
        if let entry = state.mapper.entries.first(where: { $0.wire == m }) {
            let tl = quartzToView(x: entry.quartz.l, y: entry.quartz.t)
            let br = quartzToView(x: entry.quartz.r, y: entry.quartz.b)
            return CGRect(x: min(tl.x, br.x), y: min(tl.y, br.y), width: abs(br.x - tl.x), height: abs(br.y - tl.y))
        }
        return bounds
    }

    private func wireCoordToViewCoord(_ wire: Int32, monIdx: Int) -> CGFloat {
        let m = MacCalibrateOverlay.monitorRect(state.localDesk, idx: monIdx)
        let pt: KMPoint = state.axis == .horizontal ? KMPoint(m.l + m.w / 2, wire) : KMPoint(wire, m.t + m.h / 2)
        let (qx, qy) = state.mapper.wireToQuartz(pt)
        let v = quartzToView(x: qx, y: qy)
        return state.axis == .horizontal ? v.y : v.x
    }

    private func viewPointToWireCoord(_ pt: CGPoint) -> Int32 {
        let (qx, qy) = viewToQuartz(pt)
        let w = state.mapper.quartzToWire(x: qx, y: qy)
        return state.axis == .horizontal ? w.y : w.x
    }

    private func preview() -> CalibrationResult {
        CalibrationMath.solve(
            mine: state.localDesk,
            myPos: state.localPos,
            peer: state.peerDesk,
            peerPos: state.peerPos,
            axis: state.axis,
            side: state.side,
            localA: state.localA,
            peerA: state.peerA,
            dual: state.dual ? (state.localB, state.peerB) : nil
        )
    }

    override func draw(_ dirtyRect: NSRect) {
        guard let ctx = NSGraphicsContext.current?.cgContext else { return }
        let scrim = NSColor(srgbRed: 21/255, green: 22/255, blue: 17/255, alpha: 0.42).cgColor
        let vrA = viewRectForMonitor(state.monIdx)
        ctx.setFillColor(scrim)
        ctx.fill(vrA)
        if state.role == .localMulti {
            let vrB = viewRectForMonitor(state.monBIdx)
            ctx.fill(vrB)
            let nearEndA = (state.axis == .horizontal && state.side == .right) || (state.axis == .vertical && state.side == .bottom)
            drawLine(ctx: ctx, monIdx: state.monIdx, vr: vrA, coord: state.localA, isSecond: false, nearEnd: nearEndA, dualLabel: false, active: true)
            drawLine(ctx: ctx, monIdx: state.monBIdx, vr: vrB, coord: state.localB, isSecond: false, nearEnd: !nearEndA, dualLabel: false, active: true)
            drawBar(ctx: ctx, vrA: vrA)
            return
        }

        let facing = state.role == .host ? state.side : state.side.opposite
        let nearEnd = state.axis == .horizontal ? (facing == .right) : (facing == .bottom)
        drawLine(ctx: ctx, monIdx: state.monIdx, vr: vrA, coord: state.localA, isSecond: false, nearEnd: nearEnd, dualLabel: state.dual, active: !state.dual || state.activeLine == 0)
        if state.dual {
            drawLine(ctx: ctx, monIdx: state.monIdx, vr: vrA, coord: state.localB, isSecond: true, nearEnd: nearEnd, dualLabel: true, active: state.activeLine == 1)
            drawDelta(ctx: ctx, vr: vrA, nearEnd: nearEnd)
        }
        drawBar(ctx: ctx, vrA: vrA)
    }

    private func drawLine(ctx: CGContext, monIdx: Int, vr: CGRect, coord: Int32, isSecond: Bool, nearEnd: Bool, dualLabel: Bool, active: Bool) {
        let pos = wireCoordToViewCoord(coord, monIdx: monIdx)
        let lime = NSColor(srgbRed: 192/255, green: 1.0, blue: 80/255, alpha: 1.0)
        let sky = NSColor(srgbRed: 127/255, green: 220/255, blue: 247/255, alpha: 1.0)
        let ink = NSColor(srgbRed: 21/255, green: 22/255, blue: 17/255, alpha: 1.0)
        let ivory = NSColor(srgbRed: 246/255, green: 243/255, blue: 234/255, alpha: 1.0)
        let color = isSecond ? sky : lime

        ctx.saveGState()
        if state.axis == .horizontal {
            ctx.setFillColor(ink.withAlphaComponent(0.88).cgColor)
            ctx.fill(CGRect(x: vr.minX, y: pos - 2.5, width: vr.width, height: 5.0))
            ctx.setFillColor(color.cgColor)
            ctx.fill(CGRect(x: vr.minX, y: pos - 1.25, width: vr.width, height: 2.5))
        } else {
            ctx.setFillColor(ink.withAlphaComponent(0.88).cgColor)
            ctx.fill(CGRect(x: pos - 2.5, y: vr.minY, width: 5.0, height: vr.height))
            ctx.setFillColor(color.cgColor)
            ctx.fill(CGRect(x: pos - 1.25, y: vr.minY, width: 2.5, height: vr.height))
        }
        ctx.restoreGState()

        let m = MacCalibrateOverlay.monitorRect(state.localDesk, idx: monIdx)
        let rel = state.axis == .horizontal ? (coord - m.t) : (coord - m.l)
        let badge = dualLabel ? (isSecond ? "B" : "A") : (state.axis == .horizontal ? "↕" : "↔")
        let label = dualLabel
            ? (state.axis == .horizontal ? "Y \(rel)px" : "X \(rel)px")
            : (state.axis == .horizontal ? "对齐线 Y \(rel)px" : "竖线 X \(rel)px")
        let attrs: [NSAttributedString.Key: Any] = [
            .font: NSFont.monospacedSystemFont(ofSize: 11, weight: .semibold),
            .foregroundColor: ivory,
        ]
        let txtSize = (label as NSString).size(withAttributes: attrs)
        let pillW = 6 + 16 + 6 + txtSize.width + 10
        let pillH: CGFloat = 24
        let pillRect: CGRect
        if state.axis == .horizontal {
            let px = nearEnd ? max(vr.minX + 18, vr.maxX - pillW - 18) : vr.minX + 18
            pillRect = CGRect(x: px, y: pos - pillH / 2, width: pillW, height: pillH)
        } else {
            let py = nearEnd ? max(vr.minY + 18, vr.maxY - pillH - 18) : vr.minY + 18
            pillRect = CGRect(x: pos - pillW / 2, y: py, width: pillW, height: pillH)
        }
        let path = NSBezierPath(roundedRect: pillRect, xRadius: pillH / 2, yRadius: pillH / 2)
        ink.withAlphaComponent(0.95).setFill()
        path.fill()
        color.withAlphaComponent(active ? 1.0 : 0.72).setStroke()
        path.lineWidth = active ? 1.8 : 1.2
        path.stroke()

        let badgeRect = CGRect(x: pillRect.minX + 5, y: pillRect.midY - 8, width: 16, height: 16)
        color.setFill()
        NSBezierPath(ovalIn: badgeRect).fill()
        let bAttrs: [NSAttributedString.Key: Any] = [.font: NSFont.systemFont(ofSize: 10, weight: .bold), .foregroundColor: ink]
        let bSz = (badge as NSString).size(withAttributes: bAttrs)
        (badge as NSString).draw(at: CGPoint(x: badgeRect.midX - bSz.width / 2, y: badgeRect.midY - bSz.height / 2), withAttributes: bAttrs)
        (label as NSString).draw(at: CGPoint(x: badgeRect.maxX + 6, y: pillRect.midY - txtSize.height / 2), withAttributes: attrs)
    }

    private func drawDelta(ctx: CGContext, vr: CGRect, nearEnd: Bool) {
        let gap = abs(state.localB - state.localA)
        guard gap >= 36 else { return }
        let pA = wireCoordToViewCoord(state.localA, monIdx: state.monIdx)
        let pB = wireCoordToViewCoord(state.localB, monIdx: state.monIdx)
        let lo = min(pA, pB), hi = max(pA, pB), mid = (lo + hi) * 0.5
        let ink = NSColor(srgbRed: 21/255, green: 22/255, blue: 17/255, alpha: 0.92)
        let ivory = NSColor(srgbRed: 246/255, green: 243/255, blue: 234/255, alpha: 1.0)

        ctx.saveGState()
        ctx.setStrokeColor(ivory.withAlphaComponent(0.72).cgColor)
        ctx.setLineWidth(1.5)
        ctx.setLineDash(phase: 0, lengths: [5, 4])
        let anchor: CGFloat
        if state.axis == .horizontal {
            anchor = nearEnd ? vr.maxX - 74 : vr.minX + 74
            ctx.move(to: CGPoint(x: anchor, y: lo + 14))
            ctx.addLine(to: CGPoint(x: anchor, y: hi - 14))
        } else {
            anchor = nearEnd ? vr.maxY - 74 : vr.minY + 74
            ctx.move(to: CGPoint(x: lo + 14, y: anchor))
            ctx.addLine(to: CGPoint(x: hi - 14, y: anchor))
        }
        ctx.strokePath()
        ctx.restoreGState()

        let text = "Δ \(gap)px"
        let attrs: [NSAttributedString.Key: Any] = [.font: NSFont.monospacedSystemFont(ofSize: 10.5, weight: .semibold), .foregroundColor: ivory]
        let sz = (text as NSString).size(withAttributes: attrs)
        let pw = sz.width + 16, ph: CGFloat = 22
        let rect = state.axis == .horizontal
            ? CGRect(x: anchor - pw / 2, y: mid - ph / 2, width: pw, height: ph)
            : CGRect(x: mid - pw / 2, y: anchor - ph / 2, width: pw, height: ph)
        let p = NSBezierPath(roundedRect: rect, xRadius: ph / 2, yRadius: ph / 2)
        ink.setFill(); p.fill()
        ivory.withAlphaComponent(0.28).setStroke(); p.lineWidth = 1; p.stroke()
        (text as NSString).draw(at: CGPoint(x: rect.midX - sz.width / 2, y: rect.midY - sz.height / 2), withAttributes: attrs)
    }

    private func drawBar(ctx: CGContext, vrA: CGRect) {
        btns.removeAll()
        let ink = NSColor(srgbRed: 21/255, green: 22/255, blue: 17/255, alpha: 0.95)
        let ivory = NSColor(srgbRed: 246/255, green: 243/255, blue: 234/255, alpha: 1.0)
        let muted = NSColor(srgbRed: 178/255, green: 178/255, blue: 164/255, alpha: 1.0)
        let lime = NSColor(srgbRed: 192/255, green: 1.0, blue: 80/255, alpha: 1.0)
        let ghost = NSColor(srgbRed: 38/255, green: 40/255, blue: 32/255, alpha: 1.0)
        let ghostHov = NSColor(srgbRed: 52/255, green: 54/255, blue: 44/255, alpha: 1.0)

        let yA = wireCoordToViewCoord(state.localA, monIdx: state.monIdx)
        let yB = wireCoordToViewCoord(state.localB, monIdx: state.monIdx)
        let avoidTop = state.axis == .horizontal && ((yA - vrA.minY) < 120 || (state.role != .localMulti && state.dual && (yB - vrA.minY) < 120))

        if state.role == .peer {
            let guide = state.dual ? "分别对齐 A、B 两条线" : (state.axis == .horizontal ? "拖动对齐青柠标尺线" : "拖动对齐青柠竖线")
            let nudge = state.axis == .horizontal ? "↑↓ 1px" : "←→ 1px"
            let numTag = String(format: "%02d %@", max(1, Int(state.localNum)), state.localName)
            let hasMulti = state.localDesk.monitors.count >= 2
            let barW: CGFloat = hasMulti ? 464 : 390, barH: CGFloat = 36
            let bx = vrA.midX - barW / 2
            let by = avoidTop ? vrA.maxY - barH - 28 : vrA.minY + 20
            let r = CGRect(x: bx, y: by, width: barW, height: barH)
            let bp = NSBezierPath(roundedRect: r, xRadius: barH / 2, yRadius: barH / 2)
            ink.setFill(); bp.fill()
            ivory.withAlphaComponent(0.22).setStroke(); bp.lineWidth = 1; bp.stroke()

            lime.setFill()
            NSBezierPath(ovalIn: CGRect(x: r.minX + 14, y: r.midY - 4, width: 8, height: 8)).fill()
            let a1: [NSAttributedString.Key: Any] = [.font: NSFont.systemFont(ofSize: 12, weight: .semibold), .foregroundColor: ivory]
            let a2: [NSAttributedString.Key: Any] = [.font: NSFont.systemFont(ofSize: 12, weight: .semibold), .foregroundColor: lime]
            let a3: [NSAttributedString.Key: Any] = [.font: NSFont.monospacedSystemFont(ofSize: 11, weight: .medium), .foregroundColor: muted]
            (numTag as NSString).draw(at: CGPoint(x: r.minX + 28, y: r.midY - 8), withAttributes: a1)
            (guide as NSString).draw(at: CGPoint(x: r.minX + 132, y: r.midY - 8), withAttributes: a2)
            let escRect = CGRect(x: r.maxX - 44, y: r.minY + 6, width: 34, height: barH - 12)
            if hasMulti {
                let swRect = CGRect(x: escRect.minX - 66, y: r.minY + 6, width: 60, height: barH - 12)
                let sp = NSBezierPath(roundedRect: swRect, xRadius: (barH - 12) / 2, yRadius: (barH - 12) / 2)
                (hoverBtn == .switchMon ? ghostHov : ghost).setFill(); sp.fill()
                ("屏 \(state.monIdx + 1)/\(state.localDesk.monitors.count)" as NSString).draw(at: CGPoint(x: swRect.minX + 8, y: swRect.midY - 7), withAttributes: a1)
                btns.append((.switchMon, swRect))
                (nudge as NSString).draw(at: CGPoint(x: swRect.minX - 58, y: r.midY - 7), withAttributes: a3)
            } else {
                (nudge as NSString).draw(at: CGPoint(x: escRect.minX - 56, y: r.midY - 7), withAttributes: a3)
            }
            let ep = NSBezierPath(roundedRect: escRect, xRadius: (barH - 12) / 2, yRadius: (barH - 12) / 2)
            (hoverBtn == .cancel ? ghostHov : ghost).setFill(); ep.fill()
            ("Esc" as NSString).draw(at: CGPoint(x: escRect.minX + 7, y: escRect.midY - 7), withAttributes: a3)
            btns.append((.cancel, escRect))
            return
        }

        let showSwitch = (state.role == .host && state.localDesk.monitors.count >= 2)
            || (state.role == .localMulti && state.localDesk.monitors.count >= 3)
        let baseW: CGFloat = state.role == .localMulti ? 456 : 536
        let barW: CGFloat = baseW + (showSwitch ? 74 : 0), barH: CGFloat = 80
        let bx = vrA.midX - barW / 2
        let by = avoidTop ? vrA.maxY - barH - 28 : vrA.minY + 20
        let r = CGRect(x: bx, y: by, width: barW, height: barH)
        let bp = NSBezierPath(roundedRect: r, xRadius: 14, yRadius: 14)
        ink.setFill(); bp.fill()
        ivory.withAlphaComponent(0.20).setStroke(); bp.lineWidth = 1; bp.stroke()

        let row1Y = r.minY + 11, bh: CGFloat = 28
        func drawSeg(x: CGFloat, w: CGFloat, items: [(BtnId, String, Bool)]) {
            let sr = CGRect(x: x, y: row1Y, width: w, height: bh)
            ghost.setFill(); NSBezierPath(roundedRect: sr, xRadius: bh / 2, yRadius: bh / 2).fill()
            let half = w / 2
            for (idx, item) in items.enumerated() {
                let ir = CGRect(x: x + CGFloat(idx) * half, y: row1Y, width: half, height: bh)
                if item.2 {
                    lime.setFill()
                    NSBezierPath(roundedRect: ir.insetBy(dx: 2, dy: 2), xRadius: (bh - 4) / 2, yRadius: (bh - 4) / 2).fill()
                } else if hoverBtn == item.0 {
                    ghostHov.setFill()
                    NSBezierPath(roundedRect: ir.insetBy(dx: 2, dy: 2), xRadius: (bh - 4) / 2, yRadius: (bh - 4) / 2).fill()
                }
                let attrs: [NSAttributedString.Key: Any] = [
                    .font: NSFont.systemFont(ofSize: 12, weight: item.2 ? .bold : .semibold),
                    .foregroundColor: item.2 ? ink : ivory,
                ]
                let sz = (item.1 as NSString).size(withAttributes: attrs)
                (item.1 as NSString).draw(at: CGPoint(x: ir.midX - sz.width / 2, y: ir.midY - sz.height / 2), withAttributes: attrs)
                btns.append((item.0, ir))
            }
        }

        drawSeg(x: r.minX + 14, w: 96, items: [
            (.axisH, "水平", state.axis == .horizontal),
            (.axisV, "垂直", state.axis == .vertical),
        ])
        var curX = r.minX + 118
        if state.role == .host {
            drawSeg(x: curX, w: 96, items: [(.single, "单线", !state.dual), (.dual, "双线", state.dual)])
            curX += 104
        }
        if showSwitch {
            let swR = CGRect(x: curX, y: row1Y, width: 68, height: bh)
            (hoverBtn == .switchMon ? ghostHov : ghost).setFill()
            NSBezierPath(roundedRect: swR, xRadius: bh / 2, yRadius: bh / 2).fill()
            let lbl = state.role == .localMulti
                ? "屏 \(state.monIdx + 1)↔\(state.monBIdx + 1)"
                : "屏 \(state.monIdx + 1)/\(state.localDesk.monitors.count)"
            let attrs: [NSAttributedString.Key: Any] = [.font: NSFont.systemFont(ofSize: 12, weight: .semibold), .foregroundColor: ivory]
            let sz = (lbl as NSString).size(withAttributes: attrs)
            (lbl as NSString).draw(at: CGPoint(x: swR.midX - sz.width / 2, y: swR.midY - sz.height / 2), withAttributes: attrs)
            btns.append((.switchMon, swR))
        }

        let finR = CGRect(x: r.maxX - 14 - 96, y: row1Y, width: 96, height: bh)
        let canR = CGRect(x: finR.minX - 7 - 76, y: row1Y, width: 76, height: bh)
        let resR = CGRect(x: canR.minX - 7 - 54, y: row1Y, width: 54, height: bh)
        for (id, rect, title, primary) in [
            (BtnId.reset, resR, "重置", false),
            (BtnId.cancel, canR, "取消 Esc", false),
            (BtnId.finish, finR, "✓ 完成校准", true),
        ] {
            let p = NSBezierPath(roundedRect: rect, xRadius: bh / 2, yRadius: bh / 2)
            (primary ? lime : (hoverBtn == id ? ghostHov : ghost)).setFill(); p.fill()
            let attrs: [NSAttributedString.Key: Any] = [
                .font: NSFont.systemFont(ofSize: 12, weight: primary ? .bold : .semibold),
                .foregroundColor: primary ? ink : ivory,
            ]
            let sz = (title as NSString).size(withAttributes: attrs)
            (title as NSString).draw(at: CGPoint(x: rect.midX - sz.width / 2, y: rect.midY - sz.height / 2), withAttributes: attrs)
            btns.append((id, rect))
        }

        ctx.setFillColor(ivory.withAlphaComponent(0.10).cgColor)
        ctx.fill(CGRect(x: r.minX + 14, y: row1Y + bh + 8, width: barW - 28, height: 1))

        let statusText: String
        if state.role == .localMulti {
            if let res = CalibrationMath.solveLocalMonitors(
                monitors: state.localDesk.monitors,
                idxA: state.monIdx,
                idxB: state.monBIdx,
                axis: state.axis,
                side: state.side,
                lineA: state.localA,
                lineB: state.localB
            ) {
                let sign = res.offset >= 0 ? "+" : ""
                statusText = "本机双屏 · 偏移 \(sign)\(res.offset)px · 写入系统排布"
            } else {
                statusText = "拖动两块屏的标尺线对齐"
            }
        } else {
            let pv = preview()
            let sign = pv.offset >= 0 ? "+" : ""
            if !state.localTouched && !state.peerTouched {
                statusText = "点击或拖动两屏标尺对齐 · \(state.peerName)"
            } else if state.localTouched && !state.peerTouched {
                statusText = "本机已定点 · 请在对方屏对齐"
            } else if pv.dualSolved {
                statusText = String(format: "偏移 %@%dpx · 比例 %.2f×", sign, pv.offset, pv.relScale)
            } else {
                statusText = "已对齐 · 偏移 \(sign)\(pv.offset)px"
            }
        }
        let nudgeText = state.axis == .horizontal ? "↑↓ / 滚轮微调 1px" : "←→ / 滚轮微调 1px"
        let r2y = row1Y + bh + 22
        lime.setFill()
        NSBezierPath(ovalIn: CGRect(x: r.minX + 14, y: r2y - 3.5, width: 7, height: 7)).fill()
        let sAttrs: [NSAttributedString.Key: Any] = [.font: NSFont.systemFont(ofSize: 11, weight: .medium), .foregroundColor: lime]
        (statusText as NSString).draw(at: CGPoint(x: r.minX + 28, y: r2y - 7), withAttributes: sAttrs)
        let nAttrs: [NSAttributedString.Key: Any] = [.font: NSFont.monospacedSystemFont(ofSize: 11, weight: .medium), .foregroundColor: muted]
        let nSz = (nudgeText as NSString).size(withAttributes: nAttrs)
        (nudgeText as NSString).draw(at: CGPoint(x: r.maxX - 14 - nSz.width, y: r2y - 7), withAttributes: nAttrs)
    }

    private func setCoord(_ raw: Int32) {
        if state.role == .localMulti {
            let idx = state.activeLine == 0 ? state.monIdx : state.monBIdx
            let r = MacCalibrateOverlay.monitorRect(state.localDesk, idx: idx)
            let (lo, hi) = MacCalibrateOverlay.axisSpan(rect: r, axis: state.axis)
            let c = min(max(raw, lo + 4), hi - 5)
            if state.activeLine == 0 {
                state.localA = c; state.localTouched = true
            } else {
                state.localB = c; state.peerTouched = true
            }
            return
        }
        let r = MacCalibrateOverlay.monitorRect(state.localDesk, idx: state.monIdx)
        let (lo, hi) = MacCalibrateOverlay.axisSpan(rect: r, axis: state.axis)
        let c = min(max(raw, lo + 4), hi - 5)
        if !state.dual {
            state.localA = c
        } else if state.activeLine == 0 {
            var v = c
            if abs(state.localB - v) < CalibrationMath.minDualGap {
                v = v <= state.localB ? max(lo + 4, state.localB - CalibrationMath.minDualGap) : min(hi - 5, state.localB + CalibrationMath.minDualGap)
            }
            state.localA = v
        } else {
            var v = c
            if abs(v - state.localA) < CalibrationMath.minDualGap {
                v = v >= state.localA ? min(hi - 5, state.localA + CalibrationMath.minDualGap) : max(lo + 4, state.localA - CalibrationMath.minDualGap)
            }
            state.localB = v
        }
        state.localTouched = true
    }

    private func syncNow(force: Bool) {
        guard state.role != .localMulti else { return }
        let now = Date()
        if !force && now.timeIntervalSince(lastSync) < 0.025 { return }
        lastSync = now
        let msg: Msg = state.role == .host
            ? .calibrate(sessionId: state.sessionId, action: "update", axis: state.axis.rawValue, dual: state.dual, side: state.side.rawValue, peerA: state.peerA, peerB: state.peerB, peerTouched: state.peerTouched, activeLine: state.activeLine)
            : .calibrate(sessionId: state.sessionId, action: "update", axis: state.axis.rawValue, dual: state.dual, side: state.side.rawValue, peerA: state.localA, peerB: state.localB, peerTouched: state.localTouched, activeLine: state.activeLine)
        onSync?(state.peerId, msg)
    }

    override func mouseMoved(with event: NSEvent) {
        let pt = convert(event.locationInWindow, from: nil)
        let hit = btns.first(where: { $0.rect.contains(pt) })?.id
        if hit != hoverBtn { hoverBtn = hit; needsDisplay = true }
    }

    override func mouseDown(with event: NSEvent) {
        let pt = convert(event.locationInWindow, from: nil)
        if let hit = btns.first(where: { $0.rect.contains(pt) })?.id {
            handleBtn(hit)
            return
        }
        if state.role == .localMulti {
            let vrB = viewRectForMonitor(state.monBIdx)
            state.activeLine = vrB.contains(pt) ? 1 : 0
        } else if state.dual {
            let coord = viewPointToWireCoord(pt)
            state.activeLine = abs(coord - state.localB) < abs(coord - state.localA) ? 1 : 0
        } else {
            state.activeLine = 0
        }
        setCoord(viewPointToWireCoord(pt))
        dragging = true
        needsDisplay = true
        if state.role == .peer { syncNow(force: true) }
    }

    override func mouseDragged(with event: NSEvent) {
        guard dragging else { return }
        let pt = convert(event.locationInWindow, from: nil)
        setCoord(viewPointToWireCoord(pt))
        needsDisplay = true
        if state.role == .peer { syncNow(force: false) }
    }

    override func mouseUp(with event: NSEvent) {
        guard dragging else { return }
        dragging = false
        let pt = convert(event.locationInWindow, from: nil)
        setCoord(viewPointToWireCoord(pt))
        needsDisplay = true
        if state.role == .peer { syncNow(force: true) }
    }

    override func scrollWheel(with event: NSEvent) {
        let step: Int32 = event.modifierFlags.contains(.shift) ? 10 : 1
        let d: Int32 = event.scrollingDeltaY > 0 ? -step : step
        let cur = state.activeLine == 0 ? state.localA : state.localB
        setCoord(cur + d)
        needsDisplay = true
        if state.role == .peer { syncNow(force: true) }
    }

    override func keyDown(with event: NSEvent) {
        let step: Int32 = event.modifierFlags.contains(.shift) ? 10 : 1
        switch event.keyCode {
        case 53:
            onCancel?(state.peerId, state.sessionId, state.role == .localMulti)
        case 36, 76:
            handleBtn(.finish)
        case 48:
            if state.dual || state.role == .localMulti {
                state.activeLine = 1 - state.activeLine
                needsDisplay = true
            }
        case 126 where state.axis == .horizontal:
            setCoord((state.activeLine == 0 ? state.localA : state.localB) - step)
            needsDisplay = true
            if state.role == .peer { syncNow(force: true) }
        case 125 where state.axis == .horizontal:
            setCoord((state.activeLine == 0 ? state.localA : state.localB) + step)
            needsDisplay = true
            if state.role == .peer { syncNow(force: true) }
        case 123 where state.axis == .vertical:
            setCoord((state.activeLine == 0 ? state.localA : state.localB) - step)
            needsDisplay = true
            if state.role == .peer { syncNow(force: true) }
        case 124 where state.axis == .vertical:
            setCoord((state.activeLine == 0 ? state.localA : state.localB) + step)
            needsDisplay = true
            if state.role == .peer { syncNow(force: true) }
        default:
            break
        }
    }

    private func handleBtn(_ id: BtnId) {
        switch id {
        case .cancel:
            onCancel?(state.peerId, state.sessionId, state.role == .localMulti)
        case .finish:
            if state.role == .host {
                onApply?(state.peerId, preview(), state.sessionId)
            } else if state.role == .localMulti,
                      let res = CalibrationMath.solveLocalMonitors(
                        monitors: state.localDesk.monitors,
                        idxA: state.monIdx,
                        idxB: state.monBIdx,
                        axis: state.axis,
                        side: state.side,
                        lineA: state.localA,
                        lineB: state.localB
                      ) {
                onApplyLocal?(res.rects)
            }
        case .switchMon:
            if state.role == .localMulti && state.localDesk.monitors.count >= 3 {
                let n = state.localDesk.monitors.count
                var nb = (state.monBIdx + 1) % n
                if nb == state.monIdx { nb = (nb + 1) % n }
                state.monBIdx = nb
                let ma = MacCalibrateOverlay.monitorRect(state.localDesk, idx: state.monIdx)
                let mb = MacCalibrateOverlay.monitorRect(state.localDesk, idx: state.monBIdx)
                state.side = state.axis.normalizeSide(MacCalibrateOverlay.inferPairSide(ma, mb))
                state.localB = MacCalibrateOverlay.defaultCenter(mb, axis: state.axis)
                needsDisplay = true
            } else if state.localDesk.monitors.count >= 2 {
                state.monIdx = (state.monIdx + 1) % state.localDesk.monitors.count
                let r = MacCalibrateOverlay.monitorRect(state.localDesk, idx: state.monIdx)
                let (la, lb) = MacCalibrateOverlay.defaultLines(rect: r, axis: state.axis)
                state.localA = la; state.localB = lb
                needsDisplay = true
                if state.role == .peer { syncNow(force: true) }
            }
        case .axisH where state.role != .peer && state.axis != .horizontal:
            switchAxis(.horizontal)
        case .axisV where state.role != .peer && state.axis != .vertical:
            switchAxis(.vertical)
        case .single where state.role == .host && state.dual:
            state.dual = false; state.activeLine = 0; needsDisplay = true; syncNow(force: true)
        case .dual where state.role == .host && !state.dual:
            state.dual = true; needsDisplay = true; syncNow(force: true)
        case .reset where state.role != .peer:
            switchAxis(state.axis)
        default:
            break
        }
    }

    private func switchAxis(_ axis: CalibrationAxis) {
        state.axis = axis
        if state.role == .localMulti {
            let ma = MacCalibrateOverlay.monitorRect(state.localDesk, idx: state.monIdx)
            let mb = MacCalibrateOverlay.monitorRect(state.localDesk, idx: state.monBIdx)
            state.side = axis.normalizeSide(MacCalibrateOverlay.inferPairSide(ma, mb))
            state.localA = MacCalibrateOverlay.defaultCenter(ma, axis: axis)
            state.localB = MacCalibrateOverlay.defaultCenter(mb, axis: axis)
            state.localTouched = false; state.peerTouched = false
            needsDisplay = true
            return
        }
        state.side = axis.normalizeSide(state.side)
        state.monIdx = CalibrationMath.facingMonitorIndex(desk: state.localDesk, side: state.side)
        let lr = MacCalibrateOverlay.monitorRect(state.localDesk, idx: state.monIdx)
        let pr = MacCalibrateOverlay.monitorRect(state.peerDesk, idx: CalibrationMath.facingMonitorIndex(desk: state.peerDesk, side: state.side.opposite))
        let (la, lb) = MacCalibrateOverlay.defaultLines(rect: lr, axis: axis)
        let (pa, pb) = MacCalibrateOverlay.defaultLines(rect: pr, axis: axis)
        state.localA = la; state.localB = lb
        state.peerA = pa; state.peerB = pb
        state.localTouched = false; state.peerTouched = false
        state.activeLine = 0
        needsDisplay = true
        syncNow(force: true)
    }
}
