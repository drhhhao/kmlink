import Foundation

/// Floating-point display bounds in macOS Quartz global point space (+X right, +Y down).
public struct QuartzRect: Equatable, Sendable {
    public let l: Double
    public let t: Double
    public let r: Double
    public let b: Double

    public var w: Double { r - l }
    public var h: Double { b - t }

    public init(l: Double, t: Double, r: Double, b: Double) {
        self.l = l
        self.t = t
        self.r = r
        self.b = b
    }

    public func contains(x: Double, y: Double) -> Bool {
        x >= l && x < r && y >= t && y < b
    }

    public func distSquared(toX x: Double, y: Double) -> Double {
        let cx = min(max(x, l), r)
        let cy = min(max(y, t), b)
        let dx = x - cx
        let dy = y - cy
        return dx * dx + dy * dy
    }
}

/// Raw display metadata queried from macOS CoreGraphics, kept free of CoreGraphics types
/// so `KMLinkCore` and `KMLinkSelfTest` can validate physical resolution & multi-monitor math directly.
public struct MacDisplayDescriptor: Equatable, Sendable {
    public let quartz: QuartzRect
    public let curModeW: Int
    public let curModeH: Int
    public let curPixelW: Int
    public let curPixelH: Int
    public let nativePixels: [(Int, Int)]
    public let orientation: UInt16

    public init(
        quartz: QuartzRect,
        curModeW: Int,
        curModeH: Int,
        curPixelW: Int,
        curPixelH: Int,
        nativePixels: [(Int, Int)] = [],
        orientation: UInt16 = 0
    ) {
        self.quartz = quartz
        self.curModeW = curModeW
        self.curModeH = curModeH
        self.curPixelW = curPixelW
        self.curPixelH = curPixelH
        self.nativePixels = nativePixels
        self.orientation = KMProto.sanitizeOrientation(orientation)
    }

    public static func == (lhs: MacDisplayDescriptor, rhs: MacDisplayDescriptor) -> Bool {
        guard lhs.quartz == rhs.quartz,
              lhs.curModeW == rhs.curModeW,
              lhs.curModeH == rhs.curModeH,
              lhs.curPixelW == rhs.curPixelW,
              lhs.curPixelH == rhs.curPixelH,
              lhs.orientation == rhs.orientation,
              lhs.nativePixels.count == rhs.nativePixels.count else {
            return false
        }
        for (a, b) in zip(lhs.nativePixels, rhs.nativePixels) {
            if a.0 != b.0 || a.1 != b.1 { return false }
        }
        return true
    }
}

/// One macOS display paired with its physical-pixel wire rectangle and Quartz-to-wire scale factors.
public struct MappedDisplay: Equatable, Sendable {
    public let quartz: QuartzRect
    public let wire: KMRect
    public let dpi: UInt32
    public let orientation: UInt16
    public let scaleX: Double
    public let scaleY: Double

    public init(quartz: QuartzRect, wire: KMRect, dpi: UInt32, orientation: UInt16 = 0) {
        self.quartz = quartz
        self.wire = wire
        self.dpi = dpi
        self.orientation = KMProto.sanitizeOrientation(orientation)
        self.scaleX = quartz.w > 0 ? Double(wire.w) / quartz.w : 1.0
        self.scaleY = quartz.h > 0 ? Double(wire.h) / quartz.h : 1.0
    }
}

/// Bidirectional coordinate mapper between macOS Quartz logical points and KMLink physical-pixel
/// wire coordinates (matching Windows Per-Monitor-DPI-Aware V2 physical pixels and effective DPI).
public struct DisplayLayoutMapper: Equatable, Sendable {
    public let entries: [MappedDisplay]

    public var desk: Desk {
        Desk(monitors: entries.map(\.wire))
    }

    public var dpis: [UInt32] {
        entries.map(\.dpi)
    }

    public var orientations: [UInt16] {
        entries.map(\.orientation)
    }

    public init(entries: [MappedDisplay]) {
        self.entries = entries
    }

    /// Identity 1:1 fallback mapper (96 DPI) for tests or when CoreGraphics returns no displays.
    public static func identity(desk: Desk) -> DisplayLayoutMapper {
        let items = desk.monitors.map { m in
            MappedDisplay(
                quartz: QuartzRect(l: Double(m.l), t: Double(m.t), r: Double(m.r), b: Double(m.b)),
                wire: m,
                dpi: 96
            )
        }
        return DisplayLayoutMapper(entries: items)
    }

    /// Resolves a macOS display's true physical pixel dimensions and effective Windows-equivalent DPI.
    ///
    /// - Non-HiDPI 1x modes report their active pixel size (`dpi = 96`).
    /// - HiDPI modes (including fractional supersampled modes like "Looks like 2560x1440" on a 4K panel
    ///   where CoreGraphics creates a 5120x2880 backing store) match the panel's native physical mode
    ///   when aspect ratios agree within 3%, yielding `3840x2160 · 150%` (`dpi = 144`) instead of
    ///   an inflated 5K framebuffer or shrunk 1920x1080 logical box.
    public static func resolvePhysicalSize(_ d: MacDisplayDescriptor) -> (w: Int32, h: Int32, dpi: UInt32) {
        let lw = max(1.0, d.quartz.w)
        let lh = max(1.0, d.quartz.h)
        let logicalW = max(1, Int(lw.rounded()))
        let logicalH = max(1, Int(lh.rounded()))
        let landscape = lw >= lh

        func orient(_ w: Int, _ h: Int) -> (Int, Int) {
            guard w > 0, h > 0 else { return (logicalW, logicalH) }
            if logicalW != logicalH && ((w >= h) != landscape) {
                return (h, w)
            }
            return (w, h)
        }

        let (curPW, curPH) = orient(d.curPixelW, d.curPixelH)
        let (curMW, curMH) = orient(d.curModeW, d.curModeH)
        let isHiDPI = (d.curPixelW > 0 && d.curPixelH > 0 && d.curModeW > 0 && d.curModeH > 0)
            && (curPW > curMW || curPH > curMH)

        var physW = logicalW
        var physH = logicalH

        if isHiDPI {
            let logicalAspect = lw / lh
            var bestNative: (Int, Int)?
            var bestArea = 0
            for (rawNW, rawNH) in d.nativePixels {
                let (nw, nh) = orient(rawNW, rawNH)
                guard nw >= logicalW, nh >= logicalH else { continue }
                let aspect = Double(nw) / Double(nh)
                let diff = abs(aspect / logicalAspect - 1.0)
                if diff <= 0.03 {
                    let area = nw * nh
                    if area > bestArea {
                        bestArea = area
                        bestNative = (nw, nh)
                    }
                }
            }
            if let best = bestNative {
                physW = best.0
                physH = best.1
            } else if curPW >= logicalW && curPH >= logicalH {
                physW = curPW
                physH = curPH
            }
        } else if curPW > 0 && curPH > 0 {
            physW = curPW
            physH = curPH
        }

        let scale = Double(physW) / lw
        let rawDpi = Int((96.0 * scale).rounded())
        let clampedDpi = UInt32(min(max(rawDpi, 48), 960))
        return (Int32(min(physW, 1 << 19)), Int32(min(physH, 1 << 19)), clampedDpi)
    }

    /// Builds a gap-free, overlap-free physical-pixel layout matching Quartz display adjacency.
    public static func build(displays: [MacDisplayDescriptor]) -> DisplayLayoutMapper {
        let valid = displays.filter { $0.quartz.w > 0.5 && $0.quartz.h > 0.5 }
        guard !valid.isEmpty else {
            return identity(desk: Desk(monitors: [KMRect(l: 0, t: 0, r: 1920, b: 1080)]))
        }

        struct Resolved {
            let quartz: QuartzRect
            let w: Int32
            let h: Int32
            let dpi: UInt32
            let orientation: UInt16
            var scaleX: Double { Double(w) / quartz.w }
            var scaleY: Double { Double(h) / quartz.h }
        }

        let resolved: [Resolved] = valid.map { d in
            let (pw, ph, dpi) = resolvePhysicalSize(d)
            return Resolved(quartz: d.quartz, w: pw, h: ph, dpi: dpi, orientation: d.orientation)
        }

        // Anchor primary display containing (0, 0), else index 0
        let anchorIdx = resolved.firstIndex {
            abs($0.quartz.l) <= 1.0 && abs($0.quartz.t) <= 1.0
        } ?? resolved.firstIndex {
            $0.quartz.contains(x: 0, y: 0)
        } ?? 0

        let s0 = resolved[anchorIdx].scaleX
        let uniformScale = resolved.allSatisfy {
            abs($0.scaleX - s0) < 0.015 && abs($0.scaleY - s0) < 0.015
        }

        var placed = [KMRect?](repeating: nil, count: resolved.count)

        if uniformScale {
            let anchor = resolved[anchorIdx]
            let anchorOriginX = anchor.quartz.l
            let anchorOriginY = anchor.quartz.t
            for i in 0..<resolved.count {
                let r = resolved[i]
                let wl = Int32(((r.quartz.l - anchorOriginX) * s0).rounded())
                let wt = Int32(((r.quartz.t - anchorOriginY) * s0).rounded())
                placed[i] = KMRect(l: wl, t: wt, r: wl + r.w, b: wt + r.h)
            }
        } else {
            // Mixed-DPI placement: place anchor at (0, 0), then attach touching neighbors along shared Quartz edges
            let a = resolved[anchorIdx]
            placed[anchorIdx] = KMRect(l: 0, t: 0, r: a.w, b: a.h)

            let edgeTol = 2.5
            var remaining = Set(0..<resolved.count)
            remaining.remove(anchorIdx)

            while !remaining.isEmpty {
                var bestIdx: Int?
                var bestRect: KMRect?

                for uIdx in remaining.sorted() {
                    let u = resolved[uIdx]
                    for pIdx in 0..<resolved.count {
                        guard let pWire = placed[pIdx] else { continue }
                        let p = resolved[pIdx]

                        let overlapY = min(u.quartz.b, p.quartz.b) - max(u.quartz.t, p.quartz.t)
                        let overlapX = min(u.quartz.r, p.quartz.r) - max(u.quartz.l, p.quartz.l)

                        if abs(u.quartz.l - p.quartz.r) <= edgeTol && overlapY > 0 {
                            let wl = pWire.r
                            let wt = pWire.t + Int32(((u.quartz.t - p.quartz.t) * p.scaleY).rounded())
                            bestIdx = uIdx
                            bestRect = KMRect(l: wl, t: wt, r: wl + u.w, b: wt + u.h)
                            break
                        } else if abs(u.quartz.r - p.quartz.l) <= edgeTol && overlapY > 0 {
                            let wl = pWire.l - u.w
                            let wt = pWire.t + Int32(((u.quartz.t - p.quartz.t) * p.scaleY).rounded())
                            bestIdx = uIdx
                            bestRect = KMRect(l: wl, t: wt, r: wl + u.w, b: wt + u.h)
                            break
                        } else if abs(u.quartz.t - p.quartz.b) <= edgeTol && overlapX > 0 {
                            let wt = pWire.b
                            let wl = pWire.l + Int32(((u.quartz.l - p.quartz.l) * p.scaleX).rounded())
                            bestIdx = uIdx
                            bestRect = KMRect(l: wl, t: wt, r: wl + u.w, b: wt + u.h)
                            break
                        } else if abs(u.quartz.b - p.quartz.t) <= edgeTol && overlapX > 0 {
                            let wt = pWire.t - u.h
                            let wl = pWire.l + Int32(((u.quartz.l - p.quartz.l) * p.scaleX).rounded())
                            bestIdx = uIdx
                            bestRect = KMRect(l: wl, t: wt, r: wl + u.w, b: wt + u.h)
                            break
                        }
                    }
                    if bestIdx != nil { break }
                }

                if let idx = bestIdx, var rect = bestRect {
                    rect = resolveOverlap(rect, against: placed.compactMap { $0 })
                    placed[idx] = rect
                    remaining.remove(idx)
                } else {
                    // Fallback for detached/corner-only display
                    let idx = remaining.sorted()[0]
                    let u = resolved[idx]
                    let wl = Int32(((u.quartz.l - a.quartz.l) * a.scaleX).rounded())
                    let wt = Int32(((u.quartz.t - a.quartz.t) * a.scaleY).rounded())
                    let rect = resolveOverlap(KMRect(l: wl, t: wt, r: wl + u.w, b: wt + u.h), against: placed.compactMap { $0 })
                    placed[idx] = rect
                    remaining.remove(idx)
                }
            }
        }

        var mapped: [MappedDisplay] = []
        mapped.reserveCapacity(resolved.count)
        for i in 0..<resolved.count {
            guard let wire = placed[i] else { continue }
            mapped.append(MappedDisplay(quartz: resolved[i].quartz, wire: wire, dpi: resolved[i].dpi, orientation: resolved[i].orientation))
        }
        mapped.sort { a, b in
            if a.wire.l != b.wire.l { return a.wire.l < b.wire.l }
            return a.wire.t < b.wire.t
        }
        return DisplayLayoutMapper(entries: mapped)
    }

    private static func resolveOverlap(_ candidate: KMRect, against existing: [KMRect]) -> KMRect {
        var r = candidate
        for _ in 0..<8 {
            var moved = false
            for o in existing {
                let ox = min(r.r, o.r) - max(r.l, o.l)
                let oy = min(r.b, o.b) - max(r.t, o.t)
                if ox > 0 && oy > 0 {
                    let pushL = o.l - r.r
                    let pushR = o.r - r.l
                    let pushT = o.t - r.b
                    let pushB = o.b - r.t
                    let bestH = abs(pushL) <= abs(pushR) ? pushL : pushR
                    let bestV = abs(pushT) <= abs(pushB) ? pushT : pushB
                    if abs(bestH) <= abs(bestV) {
                        r = KMRect(l: r.l + bestH, t: r.t, r: r.r + bestH, b: r.b)
                    } else {
                        r = KMRect(l: r.l, t: r.t + bestV, r: r.r, b: r.b + bestV)
                    }
                    moved = true
                }
            }
            if !moved { break }
        }
        return r
    }

    private func entryForQuartz(x: Double, y: Double) -> MappedDisplay? {
        if let hit = entries.first(where: { $0.quartz.contains(x: x, y: y) }) {
            return hit
        }
        return entries.min { $0.quartz.distSquared(toX: x, y: y) < $1.quartz.distSquared(toX: x, y: y) }
    }

    private func entryForWire(_ pt: KMPoint) -> MappedDisplay? {
        if let hit = entries.first(where: { $0.wire.contains(pt) }) {
            return hit
        }
        return entries.min { a, b in
            let ca = a.wire.clamp(pt)
            let cb = b.wire.clamp(pt)
            let da = Int64(pt.x - ca.x) * Int64(pt.x - ca.x) + Int64(pt.y - ca.y) * Int64(pt.y - ca.y)
            let db = Int64(pt.x - cb.x) * Int64(pt.x - cb.x) + Int64(pt.y - cb.y) * Int64(pt.y - cb.y)
            return da < db
        }
    }

    /// Maps a Quartz cursor location (logical points) into KMLink physical-pixel wire space.
    ///
    /// Edge-aware snapping handles two macOS HiDPI quirks:
    /// 1. Trackpads emit sub-point coordinates like `(0.6, y)` inside the leftmost point `[0, 1)`.
    /// 2. WindowServer often stops the cursor at integer `maxX - 1` (e.g. `1919.0` on a `1920` pt 2x screen)
    ///    where naive `floor(1919.0 * 2.0) = 3838` would sit 1 physical pixel shy of `3839`.
    public func quartzToWire(x: Double, y: Double, dx: Double = 0, dy: Double = 0) -> KMPoint {
        guard let e = entryForQuartz(x: x, y: y) else {
            return KMPoint(Int32(floor(x)), Int32(floor(y)))
        }
        let rawX = Double(e.wire.l) + (x - e.quartz.l) * e.scaleX
        let rawY = Double(e.wire.t) + (y - e.quartz.t) * e.scaleY
        var wx = min(max(Int32(floor(rawX)), e.wire.l), e.wire.r - 1)
        var wy = min(max(Int32(floor(rawY)), e.wire.t), e.wire.b - 1)

        if x < e.quartz.l + 1.0 && dx < 0 {
            wx = e.wire.l
        } else if x >= e.quartz.r - 1.0 && dx > 0 {
            wx = e.wire.r - 1
        }
        if y < e.quartz.t + 1.0 && dy < 0 {
            wy = e.wire.t
        } else if y >= e.quartz.b - 1.0 && dy > 0 {
            wy = e.wire.b - 1
        }
        return KMPoint(wx, wy)
    }

    /// Maps a KMLink physical-pixel wire point back into macOS Quartz logical points.
    public func wireToQuartz(_ pt: KMPoint) -> (x: Double, y: Double) {
        guard let e = entryForWire(pt) else {
            return (Double(pt.x), Double(pt.y))
        }
        let c = e.wire.clamp(pt)
        let qx = e.quartz.l + Double(c.x - e.wire.l) / e.scaleX
        let qy = e.quartz.t + Double(c.y - e.wire.t) / e.scaleY
        let clampedX = min(max(qx, e.quartz.l), max(e.quartz.l, e.quartz.r - 0.001))
        let clampedY = min(max(qy, e.quartz.t), max(e.quartz.t, e.quartz.b - 0.001))
        return (clampedX, clampedY)
    }

    /// Returns `(scaleX, scaleY)` for converting Quartz point pointer deltas to physical-pixel wire deltas.
    public func deltaScale(atQuartzX x: Double, y: Double) -> (sx: Double, sy: Double) {
        guard let e = entryForQuartz(x: x, y: y) else {
            return (1.0, 1.0)
        }
        return (e.scaleX, e.scaleY)
    }

    /// Returns the display scale factor at a wire coordinate (used for inward return nudging).
    public func scaleAtWire(_ pt: KMPoint) -> Double {
        guard let e = entryForWire(pt) else { return 1.0 }
        return max(e.scaleX, e.scaleY)
    }
}
