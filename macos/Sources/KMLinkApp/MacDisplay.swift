import CoreGraphics
import Foundation
import KMLinkCore

/// Snapshot of active macOS displays in KMLink physical-pixel wire coordinates paired with
/// a bidirectional Quartz-point <-> wire-pixel coordinate mapper.
struct MacDisplaySnapshot: Sendable {
    let desk: Desk
    let dpis: [UInt32]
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
            return MacDisplaySnapshot(desk: fallback.desk, dpis: fallback.dpis, mapper: fallback)
        }
        let maxCount = min(Int(displayCount), KMProto.maxMonitors)
        var displays = [CGDirectDisplayID](repeating: 0, count: maxCount)
        var actual: UInt32 = 0
        guard CGGetActiveDisplayList(UInt32(maxCount), &displays, &actual) == .success, actual > 0 else {
            let fallback = DisplayLayoutMapper.identity(desk: Desk(monitors: [KMRect(l: 0, t: 0, r: 1920, b: 1080)]))
            return MacDisplaySnapshot(desk: fallback.desk, dpis: fallback.dpis, mapper: fallback)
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

            descriptors.append(MacDisplayDescriptor(
                quartz: qRect,
                curModeW: curModeW,
                curModeH: curModeH,
                curPixelW: curPixelW,
                curPixelH: curPixelH,
                nativePixels: nativePixels
            ))
        }

        let mapper = DisplayLayoutMapper.build(displays: descriptors)
        return MacDisplaySnapshot(desk: mapper.desk, dpis: mapper.dpis, mapper: mapper)
    }

    static func currentDeskAndDPIs() -> (Desk, [UInt32]) {
        let snap = currentSnapshot()
        return (snap.desk, snap.dpis)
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
