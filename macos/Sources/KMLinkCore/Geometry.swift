import Foundation

/// Screen point in global display coordinates (Quartz points on macOS, physical pixels on Windows).
public struct KMPoint: Codable, Equatable, Hashable, Sendable {
    public var x: Int32
    public var y: Int32

    public init(_ x: Int32, _ y: Int32) {
        self.x = x
        self.y = y
    }
}

/// Half-open rectangle: [l, r) x [t, b). Matches Rust `geom::Rect` JSON representation.
public struct KMRect: Codable, Equatable, Hashable, Sendable {
    public var l: Int32
    public var t: Int32
    public var r: Int32
    public var b: Int32

    public init(l: Int32, t: Int32, r: Int32, b: Int32) {
        self.l = l
        self.t = t
        self.r = r
        self.b = b
    }

    public var w: Int32 {
        let diff = Int64(r) - Int64(l)
        return Int32(min(max(diff, 0), Int64(Int32.max)))
    }

    public var h: Int32 {
        let diff = Int64(b) - Int64(t)
        return Int32(min(max(diff, 0), Int64(Int32.max)))
    }

    public func contains(_ p: KMPoint) -> Bool {
        p.x >= l && p.x < r && p.y >= t && p.y < b
    }

    public func clamp(_ p: KMPoint) -> KMPoint {
        let maxR = max(l, r &- (r > Int32.min ? 1 : 0))
        let maxB = max(t, b &- (b > Int32.min ? 1 : 0))
        return KMPoint(
            min(max(p.x, l), maxR),
            min(max(p.y, t), maxB)
        )
    }

    public var center: KMPoint {
        KMPoint(
            Int32(Int64(l) + Int64(w) / 2),
            Int32(Int64(t) + Int64(h) / 2)
        )
    }

    fileprivate func dist2(_ p: KMPoint) -> Int64 {
        let c = clamp(p)
        let dx = Int64(c.x) - Int64(p.x)
        let dy = Int64(c.y) - Int64(p.y)
        let (dx2, ov1) = dx.multipliedReportingOverflow(by: dx)
        let (dy2, ov2) = dy.multipliedReportingOverflow(by: dy)
        if ov1 || ov2 { return Int64.max }
        let (sum, ov3) = dx2.addingReportingOverflow(dy2)
        return ov3 ? Int64.max : sum
    }
}

public enum Side: String, Codable, CaseIterable, Equatable, Hashable, Sendable {
    case left
    case right
    case top
    case bottom

    public var opposite: Side {
        switch self {
        case .left: return .right
        case .right: return .left
        case .top: return .bottom
        case .bottom: return .top
        }
    }

    public var isHorizontal: Bool {
        self == .left || self == .right
    }

    public var labelZh: String {
        switch self {
        case .left: return "左侧"
        case .right: return "右侧"
        case .top: return "上方"
        case .bottom: return "下方"
        }
    }
}

/// A desktop composed of one or more monitors. Exact port of Rust `geom::Desk`.
public struct Desk: Codable, Equatable, Sendable {
    public var monitors: [KMRect]

    public init(monitors: [KMRect] = []) {
        self.monitors = monitors
    }

    public var isEmpty: Bool { monitors.isEmpty }

    public var bounds: KMRect {
        guard let first = monitors.first else {
            return KMRect(l: 0, t: 0, r: 1, b: 1)
        }
        return monitors.dropFirst().reduce(first) { a, m in
            KMRect(l: min(a.l, m.l), t: min(a.t, m.t), r: max(a.r, m.r), b: max(a.b, m.b))
        }
    }

    public func contains(_ p: KMPoint) -> Bool {
        monitors.contains { $0.contains(p) }
    }

    public func clamp(_ p: KMPoint) -> KMPoint {
        if contains(p) || monitors.isEmpty { return p }
        guard let m = monitors.min(by: { $0.dist2(p) < $1.dist2(p) }) else { return p }
        return m.clamp(p)
    }

    public func clampFrom(_ from: KMPoint, _ p: KMPoint) -> KMPoint {
        if contains(p) || monitors.isEmpty { return p }
        if let m = monitors.first(where: { $0.contains(from) }) {
            return m.clamp(p)
        }
        return clamp(p)
    }

    public func onOuterEdge(side: Side, point p: KMPoint) -> Bool {
        guard let m = monitors.first(where: { $0.contains(p) }) else { return false }
        let atEdge: Bool
        let beyond: KMPoint
        switch side {
        case .left:
            atEdge = p.x <= m.l
            beyond = KMPoint(p.x > Int32.min ? p.x - 1 : Int32.min, p.y)
        case .right:
            let edge = m.r > Int32.min ? m.r - 1 : Int32.min
            atEdge = p.x >= edge
            beyond = KMPoint(p.x < Int32.max ? p.x + 1 : Int32.max, p.y)
        case .top:
            atEdge = p.y <= m.t
            beyond = KMPoint(p.x, p.y > Int32.min ? p.y - 1 : Int32.min)
        case .bottom:
            let edge = m.b > Int32.min ? m.b - 1 : Int32.min
            atEdge = p.y >= edge
            beyond = KMPoint(p.x, p.y < Int32.max ? p.y + 1 : Int32.max)
        }
        return atEdge && !contains(beyond)
    }

    public func edgeOnBounds(side: Side, point p: KMPoint) -> Bool {
        guard let m = monitors.first(where: { $0.contains(p) }) else { return false }
        let b = bounds
        switch side {
        case .left: return m.l == b.l
        case .right: return m.r == b.r
        case .top: return m.t == b.t
        case .bottom: return m.b == b.b
        }
    }

    public func parkPoint() -> KMPoint {
        if let main = monitors.first(where: { $0.contains(KMPoint(0, 0)) }) ?? monitors.first {
            return main.center
        }
        return KMPoint(0, 0)
    }
}

/// Relative placement of peer desktop from local perspective. Exact port of Rust `geom::Layout`.
public struct Layout: Codable, Equatable, Sendable {
    public var side: Side
    public var offset: Int32
    public var scale: Double

    public init(side: Side = .right, offset: Int32 = 0, scale: Double = 1.0) {
        self.side = side
        self.offset = offset
        self.scale = scale
    }

    public var safeScale: Double {
        (scale.isFinite && scale > 0.01) ? scale : 1.0
    }

    public func mirrored() -> Layout {
        let s = safeScale
        let off = (-Double(offset) / s).rounded()
        let clampedOff = Int32(min(max(off, Double(Int32.min)), Double(Int32.max)))
        return Layout(side: side.opposite, offset: clampedOff, scale: 1.0 / s)
    }

    public func exitToPeer(mine: Desk, peer: Desk, point p: KMPoint) -> KMPoint? {
        guard !mine.isEmpty, !peer.isEmpty, mine.onOuterEdge(side: side, point: p) else {
            return nil
        }
        let me = mine.bounds
        let pb = peer.bounds
        let s = safeScale
        let o = Double(offset)
        let alongMine = side.isHorizontal ? Double(p.y) : Double(p.x)
        let startMine = (side.isHorizontal ? Double(me.t) : Double(me.l)) + o
        let lenPeer = side.isHorizontal ? pb.h : pb.w
        let base = side.isHorizontal ? pb.t : pb.l
        guard lenPeer > 0 else { return nil }

        let raw = (alongMine - startMine) / s
        if (raw < 0.0 || raw >= Double(lenPeer)) && !mine.edgeOnBounds(side: side, point: p) {
            return nil
        }
        let alongPeerRel = min(max(raw, 0.0), Double(lenPeer - 1))
        let a = saturatingAdd(base, Int32(floor(alongPeerRel)))
        let probe: KMPoint
        switch side {
        case .right: probe = KMPoint(pb.l, a)
        case .left: probe = KMPoint(saturatingSub(pb.r, 1), a)
        case .bottom: probe = KMPoint(a, pb.t)
        case .top: probe = KMPoint(a, saturatingSub(pb.b, 1))
        }
        return edgePointFacing(desk: peer, side: side.opposite, probe: probe)
    }

    public func returnToMe(mine: Desk, peer: Desk, point p: KMPoint) -> KMPoint? {
        guard !mine.isEmpty, !peer.isEmpty, peer.onOuterEdge(side: side.opposite, point: p) else {
            return nil
        }
        let me = mine.bounds
        let pb = peer.bounds
        let s = safeScale
        let o = Double(offset)
        let alongPeer = side.isHorizontal ? Double(p.y - pb.t) : Double(p.x - pb.l)
        let alongMine = alongPeer * s + o + (side.isHorizontal ? Double(me.t) : Double(me.l))
        let lo = side.isHorizontal ? me.t : me.l
        let hi = side.isHorizontal ? me.b : me.r
        guard hi > lo else { return nil }

        let rawD = floor(alongMine)
        let raw = Int32(min(max(rawD, Double(Int32.min)), Double(Int32.max)))
        if (raw < lo || raw >= hi) && !peer.edgeOnBounds(side: side.opposite, point: p) {
            return nil
        }
        let a = min(max(raw, lo), hi - 1)
        let probe: KMPoint
        switch side {
        case .right: probe = KMPoint(saturatingSub(me.r, 1), a)
        case .left: probe = KMPoint(me.l, a)
        case .bottom: probe = KMPoint(a, saturatingSub(me.b, 1))
        case .top: probe = KMPoint(a, me.t)
        }
        return edgePointFacing(desk: mine, side: side, probe: probe)
    }
}

// MARK: - Multi-PC 2D Canvas Geometry

/// Top-left position & uniform scale of a machine's desktop bounding box in shared 2D canvas units.
/// Wire-compatible with Rust `NodePos { x: i32, y: i32, scale: f64 }`.
public struct NodePos: Codable, Equatable, Hashable, Sendable {
    public var x: Int32
    public var y: Int32
    public var scale: Double

    public init(x: Int32 = 0, y: Int32 = 0, scale: Double = 1.0) {
        self.x = x
        self.y = y
        self.scale = scale
    }

    public var safeScale: Double {
        (scale.isFinite && scale > 0.01) ? scale : 1.0
    }

    public func sanitized() -> NodePos {
        let clampedX = min(max(x, -KMProto.maxCoord), KMProto.maxCoord)
        let clampedY = min(max(y, -KMProto.maxCoord), KMProto.maxCoord)
        let clampedS = (scale.isFinite && scale > 0.01) ? min(max(scale, 0.25), 4.0) : 1.0
        return NodePos(x: clampedX, y: clampedY, scale: clampedS)
    }
}

public struct CanvasRect: Equatable, Sendable {
    public var l: Double
    public var t: Double
    public var r: Double
    public var b: Double

    public init(l: Double, t: Double, r: Double, b: Double) {
        self.l = l
        self.t = t
        self.r = r
        self.b = b
    }

    public var w: Double { max(0.0, r - l) }
    public var h: Double { max(0.0, b - t) }
}

public struct CanvasNode: Equatable, Sendable {
    public let id: String
    public let desk: Desk
    public let pos: NodePos

    public init(id: String, desk: Desk, pos: NodePos) {
        self.id = id
        self.desk = desk
        self.pos = pos
    }

    public var boundsCanvas: CanvasRect {
        let b = desk.bounds
        let s = pos.safeScale
        return CanvasRect(
            l: Double(pos.x),
            t: Double(pos.y),
            r: Double(pos.x) + Double(b.w) * s,
            b: Double(pos.y) + Double(b.h) * s
        )
    }

    public func monitorRectCanvas(_ m: KMRect) -> CanvasRect {
        let b = desk.bounds
        let s = pos.safeScale
        return CanvasRect(
            l: Double(pos.x) + Double(m.l - b.l) * s,
            t: Double(pos.y) + Double(m.t - b.t) * s,
            r: Double(pos.x) + Double(m.r - b.l) * s,
            b: Double(pos.y) + Double(m.b - b.t) * s
        )
    }
}

public struct CrossingResult: Equatable, Sendable {
    public let targetId: String
    public let entryPoint: KMPoint
    public let exitSide: Side

    public init(targetId: String, entryPoint: KMPoint, exitSide: Side) {
        self.targetId = targetId
        self.entryPoint = entryPoint
        self.exitSide = exitSide
    }
}

public enum CanvasLayout {
    /// Tolerance in canvas units to handle fractional `w * scale` rounding across seams.
    public static let seamTol: Double = 2.0

    /// Finds the adjacent neighbor crossed when moving off `from`'s outer `side` at `point`.
    /// Priority 1: adjacent candidate covering the exact mapped `along` coordinate.
    /// Priority 2 (when `edgeOnBounds` and non-empty seam overlap): nearest overlapping neighbor along that side.
    public static func findCrossing(
        from: CanvasNode,
        side: Side,
        point p: KMPoint,
        candidates: [CanvasNode]
    ) -> CrossingResult? {
        guard !from.desk.isEmpty, from.desk.onOuterEdge(side: side, point: p) else {
            return nil
        }

        let fb = from.desk.bounds
        let fs = from.pos.safeScale
        let fr = from.boundsCanvas
        let alongCanvas = side.isHorizontal
            ? (Double(from.pos.y) + Double(p.y - fb.t) * fs)
            : (Double(from.pos.x) + Double(p.x - fb.l) * fs)
        let fromLo = side.isHorizontal ? fr.t : fr.l
        let fromHi = side.isHorizontal ? fr.b : fr.r
        let onBounds = from.desk.edgeOnBounds(side: side, point: p)

        var bestP1: (gap: Double, id: String, pt: KMPoint)?
        var bestP2: (dist: Double, gap: Double, id: String, pt: KMPoint)?

        for cand in candidates {
            if cand.id == from.id || cand.desk.isEmpty { continue }
            let cr = cand.boundsCanvas
            let gap: Double
            switch side {
            case .right: gap = abs(cr.l - fr.r)
            case .left: gap = abs(cr.r - fr.l)
            case .bottom: gap = abs(cr.t - fr.b)
            case .top: gap = abs(cr.b - fr.t)
            }
            guard gap <= seamTol else { continue }

            let cb = cand.desk.bounds
            let cs = cand.pos.safeScale
            let lenCand = side.isHorizontal ? cb.h : cb.w
            guard lenCand > 0 else { continue }
            let baseCand = side.isHorizontal ? cb.t : cb.l
            let candLo = side.isHorizontal ? cr.t : cr.l
            let candHi = side.isHorizontal ? cr.b : cr.r

            let rawRel = (alongCanvas - candLo) / cs
            if rawRel >= 0.0 && rawRel < Double(lenCand) {
                let clampedRel = min(max(rawRel, 0.0), Double(lenCand - 1))
                let a = saturatingAdd(baseCand, Int32(floor(clampedRel)))
                let probe = facingProbe(bounds: cb, exitSide: side, along: a)
                if let entry = edgePointFacing(desk: cand.desk, side: side.opposite, probe: probe) {
                    if let cur = bestP1 {
                        if gap < cur.gap - 1e-6 || (abs(gap - cur.gap) <= 1e-6 && cand.id < cur.id) {
                            bestP1 = (gap, cand.id, entry)
                        }
                    } else {
                        bestP1 = (gap, cand.id, entry)
                    }
                }
            } else if onBounds {
                // Priority 2: require non-empty seam overlap between bounding spans
                let overlap = min(fromHi, candHi) - max(fromLo, candLo)
                guard overlap > 0.0 else { continue }
                let dist = alongCanvas < candLo ? (candLo - alongCanvas) : (alongCanvas > candHi ? (alongCanvas - candHi) : 0.0)
                let clampedRel = min(max(rawRel, 0.0), Double(lenCand - 1))
                let a = saturatingAdd(baseCand, Int32(floor(clampedRel)))
                let probe = facingProbe(bounds: cb, exitSide: side, along: a)
                if let entry = edgePointFacing(desk: cand.desk, side: side.opposite, probe: probe) {
                    if let cur = bestP2 {
                        let betterDist = dist < cur.dist - 1e-6
                        let sameDist = abs(dist - cur.dist) <= 1e-6
                        let betterGap = gap < cur.gap - 1e-6
                        let sameGap = abs(gap - cur.gap) <= 1e-6
                        if betterDist || (sameDist && (betterGap || (sameGap && cand.id < cur.id))) {
                            bestP2 = (dist, gap, cand.id, entry)
                        }
                    } else {
                        bestP2 = (dist, gap, cand.id, entry)
                    }
                }
            }
        }

        if let p1 = bestP1 {
            return CrossingResult(targetId: p1.id, entryPoint: p1.pt, exitSide: side)
        }
        if let p2 = bestP2 {
            return CrossingResult(targetId: p2.id, entryPoint: p2.pt, exitSide: side)
        }
        return nil
    }

    /// Computes a peer's 2D canvas `NodePos` from a legacy 2-PC `Layout` relative to `mePos`.
    public static func peerPosFromLayout(
        mePos: NodePos,
        mine: Desk,
        peer: Desk,
        layout: Layout
    ) -> NodePos {
        let mb = mine.bounds
        let pb = peer.bounds
        let ms = mePos.safeScale
        let ps = min(max(layout.safeScale * ms, 0.25), 4.0)
        let mw = Double(mb.w) * ms
        let mh = Double(mb.h) * ms
        let pw = Double(pb.w) * ps
        let ph = Double(pb.h) * ps
        let ml = Double(mePos.x)
        let mt = Double(mePos.y)
        let off = Double(layout.offset) * ms

        let px: Double
        let py: Double
        switch layout.side {
        case .right:
            px = ml + mw
            py = mt + off
        case .left:
            px = ml - pw
            py = mt + off
        case .bottom:
            px = ml + off
            py = mt + mh
        case .top:
            px = ml + off
            py = mt - ph
        }
        return NodePos(
            x: Int32(min(max(px.rounded(), Double(-KMProto.maxCoord)), Double(KMProto.maxCoord))),
            y: Int32(min(max(py.rounded(), Double(-KMProto.maxCoord)), Double(KMProto.maxCoord))),
            scale: ps
        )
    }

    /// Projects a pair of 2D canvas positions back to a legacy 2-PC `Layout` from local perspective.
    public static func layoutFromCanvas(
        mePos: NodePos,
        mine: Desk,
        peerPos: NodePos,
        peer: Desk
    ) -> Layout {
        let mr = CanvasNode(id: "me", desk: mine, pos: mePos).boundsCanvas
        let pr = CanvasNode(id: "peer", desk: peer, pos: peerPos).boundsCanvas
        let ms = mePos.safeScale
        let ps = peerPos.safeScale
        let relScale = min(max(ps / ms, 0.25), 4.0)

        let dRight = abs(pr.l - mr.r)
        let dLeft = abs(pr.r - mr.l)
        let dBottom = abs(pr.t - mr.b)
        let dTop = abs(pr.b - mr.t)

        let side: Side
        let minEdge = min(min(dRight, dLeft), min(dBottom, dTop))
        if minEdge <= seamTol {
            if dRight == minEdge { side = .right }
            else if dLeft == minEdge { side = .left }
            else if dBottom == minEdge { side = .bottom }
            else { side = .top }
        } else {
            let dx = (pr.l + pr.r) * 0.5 - (mr.l + mr.r) * 0.5
            let dy = (pr.t + pr.b) * 0.5 - (mr.t + mr.b) * 0.5
            if abs(dx) >= abs(dy) {
                side = dx >= 0 ? .right : .left
            } else {
                side = dy >= 0 ? .bottom : .top
            }
        }

        let rawOff = side.isHorizontal ? ((pr.t - mr.t) / ms) : ((pr.l - mr.l) / ms)
        let off = Int32(min(max(rawOff.rounded(), Double(-KMProto.maxCoord)), Double(KMProto.maxCoord)))
        return Layout(side: side, offset: off, scale: relScale)
    }

    /// Auto-places a new node flush to the right of all existing nodes (`max_r, y = 0, scale = 1.0`).
    public static func autoPlace(
        existing: [String: NodePos],
        desks: [String: Desk],
        fallbackDesk: Desk = Desk(monitors: [KMRect(l: 0, t: 0, r: 1920, b: 1080)])
    ) -> NodePos {
        guard !existing.isEmpty else {
            return NodePos(x: 0, y: 0, scale: 1.0)
        }
        var maxR: Double = -Double.greatestFiniteMagnitude
        for (id, pos) in existing {
            let d = (desks[id]?.isEmpty == false) ? desks[id]! : fallbackDesk
            let r = Double(pos.x) + Double(d.bounds.w) * pos.safeScale
            if r > maxR { maxR = r }
        }
        if !maxR.isFinite {
            return NodePos(x: 0, y: 0, scale: 1.0)
        }
        let x = Int32(min(max(maxR.rounded(), Double(-KMProto.maxCoord)), Double(KMProto.maxCoord)))
        return NodePos(x: x, y: 0, scale: 1.0)
    }

    private static func facingProbe(bounds cb: KMRect, exitSide: Side, along: Int32) -> KMPoint {
        switch exitSide {
        case .right: return KMPoint(cb.l, along)
        case .left: return KMPoint(saturatingSub(cb.r, 1), along)
        case .bottom: return KMPoint(along, cb.t)
        case .top: return KMPoint(along, saturatingSub(cb.b, 1))
        }
    }
}

private func edgePointFacing(desk: Desk, side: Side, probe: KMPoint) -> KMPoint? {
    let cands = desk.monitors.filter { m in
        side.isHorizontal ? (probe.y >= m.t && probe.y < m.b) : (probe.x >= m.l && probe.x < m.r)
    }
    switch side {
    case .right:
        return cands.max(by: { $0.r < $1.r }).map { KMPoint(max(saturatingSub($0.r, 1), $0.l), probe.y) }
    case .left:
        return cands.min(by: { $0.l < $1.l }).map { KMPoint($0.l, probe.y) }
    case .bottom:
        return cands.max(by: { $0.b < $1.b }).map { KMPoint(probe.x, max(saturatingSub($0.b, 1), $0.t)) }
    case .top:
        return cands.min(by: { $0.t < $1.t }).map { KMPoint(probe.x, $0.t) }
    }
}

private func saturatingAdd(_ a: Int32, _ b: Int32) -> Int32 {
    let sum = Int64(a) + Int64(b)
    return Int32(min(max(sum, Int64(Int32.min)), Int64(Int32.max)))
}

private func saturatingSub(_ a: Int32, _ b: Int32) -> Int32 {
    let diff = Int64(a) - Int64(b)
    return Int32(min(max(diff, Int64(Int32.min)), Int64(Int32.max)))
}

public enum CursorStep: Equatable, Sendable {
    case moved(KMPoint)
    case returnToMe(KMPoint)
}

public enum MultiCursorStep: Equatable, Sendable {
    case moved(KMPoint)
    /// Returning across an edge back onto the local machine (`homeSide` is the local edge entered through).
    case returnHome(point: KMPoint, homeSide: Side)
    /// Chaining directly from the currently driven peer onto another peer `targetId`.
    case switchPeer(targetId: String, entry: KMPoint, exitSide: Side)
}

/// Virtual cursor maintained on the controlling side while driving peer(s). Exact port of Rust `geom::VirtualCursor`.
public struct VirtualCursor: Sendable {
    public var pos: KMPoint
    private var remX: Double = 0.0
    private var remY: Double = 0.0

    public init(pos: KMPoint) {
        self.pos = pos
    }

    public mutating func step(
        dx: Double,
        dy: Double,
        speed: Double,
        layout: Layout,
        mine: Desk,
        peer: Desk,
        allowReturn: Bool = true
    ) -> CursorStep {
        let fx = dx * speed + remX
        let fy = dy * speed + remY
        let ix = trunc(fx)
        let iy = trunc(fy)
        remX = fx - ix
        remY = fy - iy
        let ix32 = Int32(min(max(ix, Double(Int32.min)), Double(Int32.max)))
        let iy32 = Int32(min(max(iy, Double(Int32.min)), Double(Int32.max)))
        let want = KMPoint(saturatingAdd(pos.x, ix32), saturatingAdd(pos.y, iy32))

        let towardMe: Bool
        switch layout.side {
        case .right: towardMe = want.x < pos.x
        case .left: towardMe = want.x > pos.x
        case .bottom: towardMe = want.y < pos.y
        case .top: towardMe = want.y > pos.y
        }

        let clamped = peer.clampFrom(pos, want)
        if allowReturn && towardMe && clamped != want {
            let edge: KMPoint
            switch layout.side {
            case .right, .left:
                edge = peer.clampFrom(pos, KMPoint(want.x, clamped.y))
            case .top, .bottom:
                edge = peer.clampFrom(pos, KMPoint(clamped.x, want.y))
            }
            if let back = layout.returnToMe(mine: mine, peer: peer, point: edge) {
                remX = 0
                remY = 0
                return .returnToMe(back)
            }
        }
        pos = clamped
        return .moved(clamped)
    }

    /// Multi-node step supporting direct A -> B -> C chaining and returning home across any of B's 4 outer edges.
    public mutating func stepMulti(
        dx: Double,
        dy: Double,
        speed: Double,
        current: CanvasNode,
        localId: String,
        allNodes: [CanvasNode],
        allowCross: Bool = true
    ) -> MultiCursorStep {
        let fx = dx * speed + remX
        let fy = dy * speed + remY
        let ix = trunc(fx)
        let iy = trunc(fy)
        remX = fx - ix
        remY = fy - iy
        let ix32 = Int32(min(max(ix, Double(Int32.min)), Double(Int32.max)))
        let iy32 = Int32(min(max(iy, Double(Int32.min)), Double(Int32.max)))
        let want = KMPoint(saturatingAdd(pos.x, ix32), saturatingAdd(pos.y, iy32))

        let clamped = current.desk.clampFrom(pos, want)
        if allowCross && clamped != want {
            let overX = Int64(want.x) - Int64(clamped.x)
            let overY = Int64(want.y) - Int64(clamped.y)

            var probes: [(side: Side, edge: KMPoint)] = []
            let hProbe: (Side, KMPoint)? = overX != 0
                ? (overX > 0 ? .right : .left, current.desk.clampFrom(pos, KMPoint(want.x, clamped.y)))
                : nil
            let vProbe: (Side, KMPoint)? = overY != 0
                ? (overY > 0 ? .bottom : .top, current.desk.clampFrom(pos, KMPoint(clamped.x, want.y)))
                : nil

            if abs(overX) >= abs(overY) {
                if let h = hProbe { probes.append(h) }
                if let v = vProbe { probes.append(v) }
            } else {
                if let v = vProbe { probes.append(v) }
                if let h = hProbe { probes.append(h) }
            }

            for (side, edge) in probes {
                if let cross = CanvasLayout.findCrossing(from: current, side: side, point: edge, candidates: allNodes) {
                    remX = 0
                    remY = 0
                    if cross.targetId == localId {
                        return .returnHome(point: cross.entryPoint, homeSide: side.opposite)
                    } else {
                        return .switchPeer(targetId: cross.targetId, entry: cross.entryPoint, exitSide: side)
                    }
                }
            }
        }

        pos = clamped
        return .moved(clamped)
    }
}

// MARK: - Interactive Cross-Screen Calibration Math

public enum CalibrationAxis: String, Codable, Equatable, Sendable {
    case horizontal
    case vertical

    public static func parse(_ s: String) -> CalibrationAxis {
        s.trimmingCharacters(in: .whitespacesAndNewlines).lowercased() == "vertical" ? .vertical : .horizontal
    }

    public func matchesSide(_ side: Side) -> Bool {
        switch self {
        case .horizontal: return side.isHorizontal
        case .vertical: return !side.isHorizontal
        }
    }

    public func normalizeSide(_ current: Side) -> Side {
        if matchesSide(current) { return current }
        return self == .horizontal ? .right : .bottom
    }
}

public struct CalibrationResult: Equatable, Sendable {
    public let peerPos: NodePos
    public let layout: Layout
    public let offset: Int32
    public let relScale: Double
    public let dualSolved: Bool
}

public enum CalibrationMath {
    public static let minDualGap: Int32 = 64

    public static func solve(
        mine: Desk,
        myPos: NodePos,
        peer: Desk,
        peerPos: NodePos,
        axis: CalibrationAxis,
        side rawSide: Side,
        localA: Int32,
        peerA: Int32,
        dual: (localB: Int32, peerB: Int32)?
    ) -> CalibrationResult {
        let side = axis.normalizeSide(rawSide)
        let mb = mine.bounds
        let pb = peer.bounds
        let ms = myPos.sanitized().scale
        var ps = peerPos.sanitized().scale
        var dualSolved = false

        let ml = Double(myPos.x)
        let mt = Double(myPos.y)
        let mr = ml + Double(mb.w) * ms
        let mBot = mt + Double(mb.h) * ms

        let localAnchor: Double
        let peerAnchor: Double
        if let d = dual {
            let dm = Double(Int64(d.localB) - Int64(localA))
            let dp = Double(Int64(d.peerB) - Int64(peerA))
            if abs(dm) >= Double(minDualGap) && abs(dp) >= Double(minDualGap) {
                let ratio = abs(dm / dp)
                if ratio.isFinite && ratio > 0.01 {
                    ps = min(max(ms * ratio, 0.25), 4.0)
                    dualSolved = true
                }
                localAnchor = (Double(localA) + Double(d.localB)) * 0.5
                peerAnchor = (Double(peerA) + Double(d.peerB)) * 0.5
            } else {
                localAnchor = Double(localA)
                peerAnchor = Double(peerA)
            }
        } else {
            localAnchor = Double(localA)
            peerAnchor = Double(peerA)
        }

        let relScale = (min(max(ps / ms, 0.25), 4.0) * 100.0).rounded() / 100.0
        let psClean = min(max(ms * relScale, 0.25), 4.0)
        let pw = Double(pb.w) * psClean
        let ph = Double(pb.h) * psClean

        let newX: Int32
        let newY: Int32
        let offset: Int32
        switch axis {
        case .horizontal:
            let canvasAnchor = mt + (localAnchor - Double(mb.t)) * ms
            let rawY = canvasAnchor - (peerAnchor - Double(pb.t)) * psClean
            let x = (side == .left) ? (ml - pw) : mr
            newX = Int32(x.rounded())
            newY = Int32(rawY.rounded())
            offset = Int32(((rawY - mt) / ms).rounded())
        case .vertical:
            let canvasAnchor = ml + (localAnchor - Double(mb.l)) * ms
            let rawX = canvasAnchor - (peerAnchor - Double(pb.l)) * psClean
            let y = (side == .top) ? (mt - ph) : mBot
            newX = Int32(rawX.rounded())
            newY = Int32(y.rounded())
            offset = Int32(((rawX - ml) / ms).rounded())
        }

        let newPos = NodePos(x: newX, y: newY, scale: psClean)
        let layout = Layout(side: side, offset: offset, scale: relScale)
        return CalibrationResult(peerPos: newPos, layout: layout, offset: offset, relScale: relScale, dualSolved: dualSolved)
    }

    public static func facingMonitorIndex(desk: Desk, side: Side) -> Int {
        guard desk.monitors.count > 1 else { return 0 }
        let primaryIdx = desk.monitors.firstIndex(where: { $0.contains(KMPoint(0, 0)) }) ?? 0
        let b = desk.bounds
        var best: (area: Int64, idx: Int)?
        for (i, m) in desk.monitors.enumerated() {
            let touches: Bool
            switch side {
            case .right: touches = m.r == b.r
            case .left: touches = m.l == b.l
            case .bottom: touches = m.b == b.b
            case .top: touches = m.t == b.t
            }
            guard touches else { continue }
            let area = Int64(m.w) * Int64(m.h) + (i == primaryIdx ? 1 : 0)
            if best == nil || area > best!.area {
                best = (area, i)
            }
        }
        return best?.idx ?? primaryIdx
    }

    public struct LocalMonitorsResult: Equatable, Sendable {
        public let rects: [KMRect]
        public let offset: Int32
        public let side: Side
    }

    public static func solveLocalMonitors(
        monitors: [KMRect],
        idxA: Int,
        idxB: Int,
        axis: CalibrationAxis,
        side rawSide: Side,
        lineA: Int32,
        lineB: Int32
    ) -> LocalMonitorsResult? {
        guard monitors.count >= 2, idxA >= 0, idxB >= 0, idxA < monitors.count, idxB < monitors.count, idxA != idxB else {
            return nil
        }
        let side = axis.normalizeSide(rawSide)
        let ma = monitors[idxA]
        let mb = monitors[idxB]
        let newBX: Int32
        let newBY: Int32
        let offset: Int32
        switch axis {
        case .horizontal:
            let relB = lineB - mb.t
            newBY = lineA - relB
            newBX = (side == .left) ? (ma.l - mb.w) : ma.r
            offset = newBY - ma.t
        case .vertical:
            let relB = lineB - mb.l
            newBX = lineA - relB
            newBY = (side == .top) ? (ma.t - mb.h) : ma.b
            offset = newBX - ma.l
        }
        var rects = monitors
        rects[idxB] = KMRect(l: newBX, t: newBY, r: newBX + mb.w, b: newBY + mb.h)
        if let pIdx = monitors.firstIndex(where: { $0.l == 0 && $0.t == 0 }) {
            let dx = rects[pIdx].l
            let dy = rects[pIdx].t
            if dx != 0 || dy != 0 {
                rects = rects.map { KMRect(l: $0.l - dx, t: $0.t - dy, r: $0.r - dx, b: $0.b - dy) }
            }
        }
        return LocalMonitorsResult(rects: rects, offset: offset, side: side)
    }
}
