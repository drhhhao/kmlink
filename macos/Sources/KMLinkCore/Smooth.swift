import Foundation

/// Adaptive jitter buffer for smooth mouse cursor playout over WiFi.
/// Exact port of Rust `kmlink::smooth`.
public enum SmoothClock {
    private static let startNs: UInt64 = DispatchTime.now().uptimeNanoseconds

    /// Process monotonic clock in microseconds.
    public static func nowUs() -> Int64 {
        let cur = DispatchTime.now().uptimeNanoseconds
        return Int64((cur &- startNs) / 1000)
    }

    /// Wrapping microsecond timestamp for UdpMsg::Move (avoids 0 which means "no timestamp").
    public static func stamp() -> UInt32 {
        let u = UInt32(truncatingIfNeeded: nowUs())
        return u == 0 ? 1 : u
    }
}

public struct SmoothItem: Equatable, Sendable {
    public let epoch: UInt32
    public let seq: UInt32
    public let x: Int32
    public let y: Int32

    public init(epoch: UInt32, seq: UInt32, x: Int32, y: Int32) {
        self.epoch = epoch
        self.seq = seq
        self.x = x
        self.y = y
    }
}

public struct SmoothPlayout: Sendable {
    public static let maxDelay: Int64 = 10_000
    private static let lateN: Int = 256
    private static let binWidth: Int64 = 250
    private static let binCount: Int = Int(maxDelay / binWidth) + 1
    private static let pct: Int = 950
    private static let tau: Double = 12_000.0
    private static let minRate: Double = 0.5
    private static let maxRate: Double = 6.0
    private static let snapThreshold: Int64 = 120_000
    private static let windowUs: Int64 = 1_000_000
    private static let queueMax: Int = 256

    private struct Queued: Sendable {
        let s: Int64
        let item: SmoothItem
    }

    private struct MinWindow: Sendable {
        var start: Int64 = 0
        var cur: Int64?
        var prev: Int64?

        mutating func add(now: Int64, value: Int64) {
            if cur == nil && prev == nil {
                start = now
            }
            let age = now - start
            if age >= 2 * SmoothPlayout.windowUs {
                prev = nil
                cur = nil
                start = now
            } else if age >= SmoothPlayout.windowUs {
                prev = cur
                cur = nil
                start += SmoothPlayout.windowUs
            }
            cur = cur.map { min($0, value) } ?? value
        }

        func get() -> Int64? {
            switch (cur, prev) {
            case let (a?, b?): return min(a, b)
            case let (a?, nil): return a
            case let (nil, b?): return b
            case (nil, nil): return nil
            }
        }
    }

    private struct LateHist: Sendable {
        var ring: [UInt16] = []
        var head: Int = 0
        var bins: [UInt16] = [UInt16](repeating: 0, count: SmoothPlayout.binCount)

        mutating func add(_ late: Int64) {
            let clamped = min(max(late, 0), SmoothPlayout.maxDelay)
            let b = UInt16(clamped / SmoothPlayout.binWidth)
            if ring.count < SmoothPlayout.lateN {
                ring.append(b)
            } else {
                let old = ring[head]
                bins[Int(old)] -= 1
                ring[head] = b
                head = (head + 1) % SmoothPlayout.lateN
            }
            bins[Int(b)] += 1
        }

        func pct() -> Int64 {
            let n = ring.count
            if n == 0 { return 0 }
            let want = (n * SmoothPlayout.pct + 999) / 1000
            var acc = 0
            for (i, c) in bins.enumerated() {
                acc += Int(c)
                if acc >= want {
                    return i == 0 ? 0 : min(Int64(i + 1) * SmoothPlayout.binWidth, SmoothPlayout.maxDelay)
                }
            }
            return SmoothPlayout.maxDelay
        }

        mutating func clear() {
            ring.removeAll(keepingCapacity: true)
            head = 0
            for i in bins.indices { bins[i] = 0 }
        }
    }

    private var queue: [Queued] = []
    private var lastRaw: (UInt32, Int64)?
    private var base = MinWindow()
    private var late = LateHist()
    private var newest: Int64 = 0
    private var v: Double?
    private var vAt: Int64 = 0

    public init() {}

    public var delayUs: Int64 { late.pct() }
    public var isPending: Bool { !queue.isEmpty }

    private static func rateFor(_ err: Double) -> Double {
        min(max(1.0 + err / tau, minRate), maxRate)
    }

    public mutating func push(now: Int64, raw: UInt32, item: SmoothItem) {
        let s: Int64
        if let (r, e) = lastRaw {
            let delta = Int32(bitPattern: raw &- r)
            s = e + Int64(delta)
        } else {
            s = Int64(raw)
        }
        if lastRaw == nil || s >= lastRaw!.1 {
            lastRaw = (raw, s)
        }
        let off = now - s
        base.add(now: now, value: off)
        let b = base.get() ?? off
        late.add(off - b)

        if let curV = v, Double(s) <= curV {
            return
        }
        if queue.isEmpty {
            vAt = now
        }
        newest = (v == nil && queue.isEmpty) ? s : max(newest, s)

        var insertAt = queue.count
        while insertAt > 0 && queue[insertAt - 1].s > s {
            insertAt -= 1
        }
        queue.insert(Queued(s: s, item: item), at: insertAt)
        if queue.count > Self.queueMax {
            queue.removeFirst()
        }
    }

    public mutating func poll(now: Int64) -> (SmoothItem?, Int64?) {
        guard let front = queue.first?.s else { return (nil, nil) }
        let b = base.get() ?? 0
        let target = Double(now - b - delayUs)
        let adv: Double
        if let curV = v {
            if target - curV > Double(Self.snapThreshold) {
                adv = target
            } else {
                adv = curV + Double(max(now - vAt, 0)) * Self.rateFor(target - curV)
            }
        } else {
            adv = -Double.greatestFiniteMagnitude
        }
        let nextV = min(max(adv, min(target, Double(front))), Double(newest))
        v = nextV
        vAt = now

        var out: SmoothItem?
        while let q = queue.first, Double(q.s) <= nextV {
            out = q.item
            queue.removeFirst()
        }
        let wake: Int64? = queue.first.map { q in
            let dt = Int64(ceil((Double(q.s) - nextV) / Self.rateFor(target - nextV)))
            return now + min(max(dt, 200), 4_000)
        }
        return (out, wake)
    }

    public mutating func flush() {
        queue.removeAll(keepingCapacity: true)
        if v != nil {
            v = Double(newest)
        }
    }

    public mutating func reset() {
        queue.removeAll(keepingCapacity: true)
        lastRaw = nil
        base = MinWindow()
        late.clear()
        newest = 0
        v = nil
        vAt = 0
    }
}
