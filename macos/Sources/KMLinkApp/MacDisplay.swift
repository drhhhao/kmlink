import CoreGraphics
import Foundation
import KMLinkCore

/// Queries macOS active displays in Quartz global coordinates (points, top-left origin, +Y down)
/// and observes display reconfiguration events.
final class MacDisplayMonitor: @unchecked Sendable {
    private let lock = NSLock()
    private var callbackRegistered = false
    var onDisplaysChanged: (@Sendable (Desk, [UInt32]) -> Void)?

    /// Returns active displays in Quartz point coordinates and normalized 96 DPI per display
    /// (since Quartz points are already DPI-normalized 1:1 with CGEvent/CGWarp coordinates).
    static func currentDeskAndDPIs() -> (Desk, [UInt32]) {
        var displayCount: UInt32 = 0
        guard CGGetActiveDisplayList(0, nil, &displayCount) == .success, displayCount > 0 else {
            return (Desk(monitors: [KMRect(l: 0, t: 0, r: 1920, b: 1080)]), [96])
        }
        let maxCount = min(Int(displayCount), KMProto.maxMonitors)
        var displays = [CGDirectDisplayID](repeating: 0, count: maxCount)
        var actual: UInt32 = 0
        guard CGGetActiveDisplayList(UInt32(maxCount), &displays, &actual) == .success, actual > 0 else {
            return (Desk(monitors: [KMRect(l: 0, t: 0, r: 1920, b: 1080)]), [96])
        }

        var rects: [KMRect] = []
        var dpis: [UInt32] = []
        for i in 0..<Int(actual) {
            let id = displays[i]
            let b = CGDisplayBounds(id)
            let l = Int32(b.origin.x.rounded())
            let t = Int32(b.origin.y.rounded())
            let r = Int32((b.origin.x + b.size.width).rounded())
            let bt = Int32((b.origin.y + b.size.height).rounded())
            if r > l && bt > t {
                rects.append(KMRect(l: l, t: t, r: r, b: bt))
                dpis.append(96)
            }
        }
        if rects.isEmpty {
            return (Desk(monitors: [KMRect(l: 0, t: 0, r: 1920, b: 1080)]), [96])
        }
        return (Desk(monitors: rects), dpis)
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
        let (desk, dpis) = MacDisplayMonitor.currentDeskAndDPIs()
        monitor.onDisplaysChanged?(desk, dpis)
    }
}
