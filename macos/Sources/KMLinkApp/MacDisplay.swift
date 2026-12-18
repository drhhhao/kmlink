import CoreGraphics
import Foundation
import KMLinkCore

/// Snapshot of active macOS displays in KMLink physical-pixel wire coordinates paired with
/// a bidirectional Quartz-point <-> wire-pixel coordinate mapper.
struct MacDisplaySnapshot: Sendable {
    let desk: Desk
    let dpis: [UInt32]
    let orientations: [UInt16]
    let mapper: DisplayLayoutMapper
}

/// Queries macOS active displays (resolving native physical resolution & HiDPI scaling to match
/// Windows Per-Monitor-DPI-Aware coordinates) and observes display reconfiguration events.
final class MacDisplayMonitor: @unchecked Sendable {
    private static let kDisplayModeNativeFlag: UInt32 = 0x0200_0000

    private let lock = NSLock()
    private var callbackRegistered = false
    var onDisplaysChanged: (@Sendable (MacDisplaySnapshot) -> Void)?

    /// Queries active displays and builds a physical-pixel `DisplayLayoutMapper`.
    static func currentSnapshot() -> MacDisplaySnapshot {
        var displayCount: UInt32 = 0
        guard CGGetActiveDisplayList(0, nil, &displayCount) == .success, displayCount > 0 else {
            let fallback = DisplayLayoutMapper.identity(desk: Desk(monitors: [KMRect(l: 0, t: 0, r: 1920, b: 1080)]))
            return MacDisplaySnapshot(desk: fallback.desk, dpis: fallback.dpis, orientations: fallback.orientations, mapper: fallback)
        }
        let maxCount = min(Int(displayCount), KMProto.maxMonitors)
        var displays = [CGDirectDisplayID](repeating: 0, count: maxCount)
        var actual: UInt32 = 0
        guard CGGetActiveDisplayList(UInt32(maxCount), &displays, &actual) == .success, actual > 0 else {
            let fallback = DisplayLayoutMapper.identity(desk: Desk(monitors: [KMRect(l: 0, t: 0, r: 1920, b: 1080)]))
            return MacDisplaySnapshot(desk: fallback.desk, dpis: fallback.dpis, orientations: fallback.orientations, mapper: fallback)
        }

        let modeOpts = [kCGDisplayShowDuplicateLowResolutionModes: kCFBooleanTrue] as CFDictionary
        var descriptors: [MacDisplayDescriptor] = []
        descriptors.reserveCapacity(Int(actual))

        for i in 0..<Int(actual) {
            let id = displays[i]
            let b = CGDisplayBounds(id)
            guard b.size.width > 0.5, b.size.height > 0.5 else { continue }
            let qRect = QuartzRect(
                l: Double(b.origin.x),
                t: Double(b.origin.y),
                r: Double(b.origin.x + b.size.width),
                b: Double(b.origin.y + b.size.height)
            )
            let curMode = CGDisplayCopyDisplayMode(id)
            let curModeW = curMode?.width ?? Int(b.size.width.rounded())
            let curModeH = curMode?.height ?? Int(b.size.height.rounded())
            let curPixelW = curMode?.pixelWidth ?? curModeW
            let curPixelH = curMode?.pixelHeight ?? curModeH

            var nativePixels: [(Int, Int)] = []
            if let allModes = CGDisplayCopyAllDisplayModes(id, modeOpts) as? [CGDisplayMode] {
                for m in allModes where (m.ioFlags & kDisplayModeNativeFlag) != 0 {
                    if m.pixelWidth > 0 && m.pixelHeight > 0 {
                        nativePixels.append((m.pixelWidth, m.pixelHeight))
                    }
                }
            }

            let rawRot = Int(CGDisplayRotation(id).rounded())
            let normRot = ((rawRot % 360) + 360) % 360
            let orientation = KMProto.sanitizeOrientation(UInt16(normRot))

            descriptors.append(MacDisplayDescriptor(
                quartz: qRect,
                curModeW: curModeW,
                curModeH: curModeH,
                curPixelW: curPixelW,
                curPixelH: curPixelH,
                nativePixels: nativePixels,
                orientation: orientation
            ))
        }

        let mapper = DisplayLayoutMapper.build(displays: descriptors)
        return MacDisplaySnapshot(desk: mapper.desk, dpis: mapper.dpis, orientations: mapper.orientations, mapper: mapper)
    }

    static func currentDeskAndDPIs() -> (Desk, [UInt32]) {
        let snap = currentSnapshot()
        return (snap.desk, snap.dpis)
    }

    /// Updates macOS display positions permanently via CoreGraphics for single-PC multi-monitor calibration.
    static func setMonitorsPositions(mapper: DisplayLayoutMapper, newWireRects: [KMRect]) -> String? {
        var displayCount: UInt32 = 0
        guard CGGetActiveDisplayList(0, nil, &displayCount) == .success, displayCount > 1 else {
            return "本机未检测到多块显示器"
        }
        let maxCount = min(Int(displayCount), KMProto.maxMonitors)
        var displays = [CGDirectDisplayID](repeating: 0, count: maxCount)
        var actual: UInt32 = 0
        guard CGGetActiveDisplayList(UInt32(maxCount), &displays, &actual) == .success, actual > 1 else {
            return "无法枚举显示器"
        }
        var config: CGDisplayConfigRef?
        guard CGBeginDisplayConfiguration(&config) == .success, let cfg = config else {
            return "系统拒绝开启显示配置"
        }
        for (i, entry) in mapper.entries.enumerated() where i < newWireRects.count {
            let nw = newWireRects[i]
            let dxWire = Double(nw.l - entry.wire.l)
            let dyWire = Double(nw.t - entry.wire.t)
            if abs(dxWire) < 0.5 && abs(dyWire) < 0.5 { continue }
            let newQX = Int32((entry.quartz.l + dxWire / max(entry.scaleX, 0.1)).rounded())
            let newQY = Int32((entry.quartz.t + dyWire / max(entry.scaleY, 0.1)).rounded())
            // Match CGDirectDisplayID by Quartz bounds origin
            for j in 0..<Int(actual) {
                let id = displays[j]
                let b = CGDisplayBounds(id)
                if abs(Double(b.origin.x) - entry.quartz.l) <= 2.0 && abs(Double(b.origin.y) - entry.quartz.t) <= 2.0 {
                    CGConfigureDisplayOrigin(cfg, id, newQX, newQY)
                    break
                }
            }
        }
        let err = CGCompleteDisplayConfiguration(cfg, .permanently)
        if err != .success {
            CGCancelDisplayConfiguration(cfg)
            return "应用多屏排布失败（\(err.rawValue)）"
        }
        return nil
    }

    func startObserving() {
        lock.lock()
        defer { lock.unlock() }
        guard !callbackRegistered else { return }
        let userInfo = Unmanaged.passUnretained(self).toOpaque()
        CGDisplayRegisterReconfigurationCallback(Self.reconfigCallback, userInfo)
        callbackRegistered = true
    }

    func stopObserving() {
        lock.lock()
        defer { lock.unlock() }
        guard callbackRegistered else { return }
        let userInfo = Unmanaged.passUnretained(self).toOpaque()
        CGDisplayRemoveReconfigurationCallback(Self.reconfigCallback, userInfo)
        callbackRegistered = false
    }

    private static let reconfigCallback: CGDisplayReconfigurationCallBack = { _, flags, userInfo in
        guard !flags.contains(.beginConfigurationFlag), let userInfo else { return }
        let monitor = Unmanaged<MacDisplayMonitor>.fromOpaque(userInfo).takeUnretainedValue()
        let snap = MacDisplayMonitor.currentSnapshot()
        monitor.onDisplaysChanged?(snap)
    }
}
