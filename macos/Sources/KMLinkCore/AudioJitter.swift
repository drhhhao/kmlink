import Foundation

/// Audio UDP wire format + adaptive jitter buffer + PLC.
/// Wire-compatible with Windows `kmlink::jitter` (48kHz stereo 16-bit PCM, 5ms = 240 frames per packet).
public enum AudioWire {
    public static let sampleRate: Int = 48_000
    public static let framesPerPacket: Int = 240
    public static let channels: Int = 2
    public static let samplesPerPacket: Int = framesPerPacket * channels // 480
    public static let headerSize: Int = 10
    public static let codecPCM16: UInt8 = 0
    public static let flagStart: UInt8 = 1
    public static let maxPlainSize: Int = headerSize + samplesPerPacket * 2 // 970

    public struct Header: Equatable, Sendable {
        public let codec: UInt8
        public let flags: UInt8
        public let seq: UInt32
        public let sendUs: UInt32

        public init(codec: UInt8, flags: UInt8, seq: UInt32, sendUs: UInt32) {
            self.codec = codec
            self.flags = flags
            self.seq = seq
            self.sendUs = sendUs
        }
    }

    public static func encodePCM(seq: UInt32, flags: UInt8, sendUs: UInt32, pcm: [Float]) -> Data {
        var out = Data(capacity: headerSize + pcm.count * 2)
        out.append(codecPCM16)
        out.append(flags)
        appendLE(&out, seq)
        appendLE(&out, sendUs)
        for s in pcm {
            let clamped = min(max(s, -1.0), 1.0)
            let v = Int16((clamped * 32767.0).rounded())
            var le = v.littleEndian
            withUnsafeBytes(of: &le) { out.append(contentsOf: $0) }
        }
        return out
    }

    public static func decode(_ data: Data) -> (Header, Data)? {
        guard data.count >= headerSize else { return nil }
        let codec = data[data.startIndex]
        let flags = data[data.startIndex + 1]
        let seq = readU32LE(data, at: 2)
        let sendUs = readU32LE(data, at: 6)
        let payload = data.dropFirst(headerSize)
        guard codec == codecPCM16 && payload.count == samplesPerPacket * 2 else { return nil }
        return (Header(codec: codec, flags: flags, seq: seq, sendUs: sendUs), Data(payload))
    }
}

/// Adaptive jitter buffer with mirrored PLC and smooth fade-in/out (port of `jitter.rs`).
public final class AudioJitter: @unchecked Sendable {
    private static let msFrames = AudioWire.sampleRate / 1000 // 48
    private static let slots = 128 // 640ms
    private static let fadeFrames = 2 * msFrames // 96 frames (2ms)
    private static let fadeStep: Float = 1.0 / Float(fadeFrames)
    private static let targetCap = (slots - 8) * AudioWire.framesPerPacket
    private static let dropCap = (slots - 4) * AudioWire.framesPerPacket
    private static let endGapMs: UInt64 = 100
    private static let histFrames = AudioWire.framesPerPacket
    private static let plcHold = AudioWire.framesPerPacket
    private static let plcDecay = 2 * AudioWire.framesPerPacket

    private var pcm: [Int16]
    private var seqs: [UInt32]
    private var valid: [Bool]
    private var starts: [Bool]

    private var nextSeq: UInt32 = 0
    private var pos: Int = 0
    private var newestSeq: UInt32 = 0
    private var anyPacket = false
    private var buffering = true

    private var env: Float = 0.0
    private var hist: [Float]
    private var histW: Int = 0
    private var histN: Int = 0
    private var plcBuf: [Float] = []
    private var plcN: Int = 0
    private var plcOff: Int = 0
    private var plcBack = true
    private var plcG0: Float = 0.0
    private var plcG: Float = 0.0
    private var xf: Int = 0
    private var skip = false
    private var gapOpen = false
    private var lastPushMs: UInt64 = 0

    // Adaptive late tracking
    private var lateBase: UInt32?
    private var lateMin: Int64 = Int64.max
    private var lateMaxRecent: Int64 = 0
    private var lateWindowStartMs: UInt64 = 0
    private var targetFrames: Int
    private let minMs: Int = 35
    private let maxMs: Int = 300
    private let marginMs: Int = 10

    public private(set) var packetsReceived: UInt64 = 0
    public private(set) var underruns: UInt64 = 0

    public init(startMs: Int = 60) {
        self.pcm = [Int16](repeating: 0, count: Self.slots * AudioWire.samplesPerPacket)
        self.seqs = [UInt32](repeating: 0, count: Self.slots)
        self.valid = [Bool](repeating: false, count: Self.slots)
        self.starts = [Bool](repeating: false, count: Self.slots)
        self.hist = [Float](repeating: 0, count: Self.histFrames * AudioWire.channels)
        self.targetFrames = min(max(startMs, minMs), maxMs) * Self.msFrames
    }

    public func resetAll() {
        for i in valid.indices { valid[i] = false }
        nextSeq = 0
        pos = 0
        newestSeq = 0
        anyPacket = false
        buffering = true
        env = 0
        histW = 0
        histN = 0
        plcN = 0
        xf = 0
        skip = false
        gapOpen = false
        lateBase = nil
        lateMin = Int64.max
        lateMaxRecent = 0
    }

    public var depthFrames: Int {
        guard anyPacket else { return 0 }
        let d = Int32(bitPattern: newestSeq &- nextSeq)
        if d < 0 { return 0 }
        return (Int(d) + 1) * AudioWire.framesPerPacket - pos
    }

    public func push(header h: AudioWire.Header, pcmBytes: Data, arriveUs: UInt32, nowMs: UInt64) {
        guard pcmBytes.count == AudioWire.samplesPerPacket * 2 else { return }
        packetsReceived += 1
        lastPushMs = nowMs
        updateLate(arriveUs: arriveUs, sendUs: h.sendUs, nowMs: nowMs)

        let isStart = (h.flags & AudioWire.flagStart) != 0
        if gapOpen && isStart {
            if underruns > 0 { underruns -= 1 }
        }
        gapOpen = false

        let seq = h.seq
        if !anyPacket {
            anyPacket = true
            nextSeq = seq
            newestSeq = seq
            buffering = true
        }

        let d = Int32(bitPattern: seq &- nextSeq)
        if d < -Int32(Self.slots) || Int(d) >= Self.slots {
            for i in valid.indices { valid[i] = false }
            nextSeq = seq
            pos = 0
            newestSeq = seq
            buffering = true
            skip = false
        } else if d < 0 {
            if buffering && isStart {
                nextSeq = seq
                pos = 0
            } else {
                return
            }
        }

        let slot = Int(seq) % Self.slots
        if valid[slot] && seqs[slot] == seq { return }
        seqs[slot] = seq
        valid[slot] = true
        starts[slot] = isStart

        let baseOff = slot * AudioWire.samplesPerPacket
        pcmBytes.withUnsafeBytes { ptr in
            let b = ptr.bindMemory(to: UInt8.self).baseAddress!
            for k in 0..<AudioWire.samplesPerPacket {
                let lo = UInt16(b[k * 2])
                let hi = UInt16(b[k * 2 + 1])
                pcm[baseOff + k] = Int16(bitPattern: lo | (hi << 8))
            }
        }
        if Int32(bitPattern: seq &- newestSeq) > 0 {
            newestSeq = seq
        }
    }

    /// Fills `out` (interleaved stereo Float32, count = frameCount * 2).
    public func pull(into out: UnsafeMutablePointer<Float>, frameCount: Int, volume: Float, nowMs: UInt64) {
        if !buffering && !skip && depthFrames > min(targetFrames * 2 + 100 * Self.msFrames, Self.dropCap) {
            skip = true
        }
        let vol = min(max(volume, 0.0), 1.0)
        for f in 0..<frameCount {
            var l: Float = 0
            var r: Float = 0
            pullOneFrame(&l, &r, nowMs: nowMs)
            out[f * 2] = l * vol
            out[f * 2 + 1] = r * vol
        }
    }

    private func updateLate(arriveUs: UInt32, sendUs: UInt32, nowMs: UInt64) {
        let diff = arriveUs &- sendUs
        if lateBase == nil || nowMs >= lateWindowStartMs + 60_000 {
            lateBase = diff
            lateMin = 0
            lateMaxRecent = 0
            lateWindowStartMs = nowMs
        }
        let v = Int64(Int32(bitPattern: diff &- (lateBase ?? diff)))
        if v < lateMin { lateMin = v }
        let lateUs = v - lateMin
        if lateUs > lateMaxRecent {
            lateMaxRecent = lateUs
            let desiredMs = min(max(Int(lateUs / 1000) + marginMs, minMs), maxMs)
            let desiredFrames = min(desiredMs * Self.msFrames, Self.targetCap)
            if desiredFrames > targetFrames {
                targetFrames = desiredFrames
            }
        }
    }

    private func slotOK(_ seq: UInt32) -> Bool {
        let i = Int(seq) % Self.slots
        return valid[i] && seqs[i] == seq
    }

    private func pullOneFrame(_ outL: inout Float, _ outR: inout Float, nowMs: UInt64) {
        if skip && env <= 0.0 {
            // Jump forward to keep latency bounded
            let wantPkts = max(targetFrames / AudioWire.framesPerPacket, 1)
            let targetNext = newestSeq &- UInt32(wantPkts - 1)
            if Int32(bitPattern: targetNext &- nextSeq) > 0 {
                while Int32(bitPattern: targetNext &- nextSeq) > 0 {
                    let i = Int(nextSeq) % Self.slots
                    if valid[i] && seqs[i] == nextSeq && starts[i] { break }
                    valid[i] = false
                    nextSeq &+= 1
                }
                pos = 0
            }
            skip = false
        }

        if buffering {
            let depth = depthFrames
            let shortEnd = depth > 0 && nowMs >= lastPushMs + Self.endGapMs
            if depth >= targetFrames || shortEnd {
                buffering = false
            } else {
                emitSilent(&outL, &outR)
                return
            }
        }

        if slotOK(nextSeq) {
            let slot = Int(nextSeq) % Self.slots
            let idx = slot * AudioWire.samplesPerPacket + pos * AudioWire.channels
            let vl = Float(pcm[idx]) / 32768.0
            let vr = Float(pcm[idx + 1]) / 32768.0
            pos += 1
            if pos >= AudioWire.framesPerPacket {
                valid[slot] = false
                nextSeq &+= 1
                pos = 0
            }
            emitReal(vl, vr, &outL, &outR)
            return
        }

        // Missing current packet: check if newer packets exist
        let behind = Int32(bitPattern: newestSeq &- nextSeq)
        if behind > 0 {
            pos += 1
            if pos >= AudioWire.framesPerPacket {
                nextSeq &+= 1
                pos = 0
            }
            emitSilent(&outL, &outR)
        } else {
            buffering = true
            gapOpen = true
            underruns += 1
            emitSilent(&outL, &outR)
        }
    }

    private func plcNext(_ outL: inout Float, _ outR: inout Float) {
        let n = plcBuf.count / AudioWire.channels
        guard n > 0 else { outL = 0; outR = 0; return }
        let i = n - 1 - min(plcOff, n - 1)
        outL = plcBuf[i * 2]
        outR = plcBuf[i * 2 + 1]
        if n > 1 {
            if plcBack {
                plcOff += 1
                if plcOff >= n - 1 { plcBack = false }
            } else {
                plcOff -= 1
                if plcOff == 0 { plcBack = true }
            }
        }
    }

    private func emitSilent(_ outL: inout Float, _ outR: inout Float) {
        if plcN == 0 {
            if xf > 0 && histN < Self.fadeFrames / 2 {
                plcG0 = plcG
            } else {
                plcBuf.removeAll(keepingCapacity: true)
                let n = histN
                for k in 0..<n {
                    let i = (histW + Self.histFrames - n + k) % Self.histFrames
                    plcBuf.append(hist[i * 2])
                    plcBuf.append(hist[i * 2 + 1])
                }
                plcOff = 0
                plcBack = true
                plcG0 = env
            }
        }
        let k = max(plcN - Self.plcHold, 0)
        plcG = k >= Self.plcDecay ? 0.0 : plcG0 * (1.0 - Float(k) / Float(Self.plcDecay))
        plcN += 1
        xf = 0
        if plcG <= 0.0 {
            env = 0.0
            outL = 0
            outR = 0
            return
        }
        var pl: Float = 0
        var pr: Float = 0
        plcNext(&pl, &pr)
        outL = pl * plcG
        outR = pr * plcG
    }

    private func emitReal(_ vl: Float, _ vr: Float, _ outL: inout Float, _ outR: inout Float) {
        if plcN > 0 {
            xf = plcG > 0.0 ? Self.fadeFrames : 0
            plcN = 0
            histN = 0
        }
        env = skip ? max(env - Self.fadeStep, 0.0) : min(env + Self.fadeStep, 1.0)
        if xf > 0 {
            let k = 1.0 - Float(xf) / Float(Self.fadeFrames)
            var pl: Float = 0
            var pr: Float = 0
            plcNext(&pl, &pr)
            outL = vl * env * k + pl * plcG * (1.0 - k)
            outR = vr * env * k + pr * plcG * (1.0 - k)
            xf -= 1
        } else {
            outL = vl * env
            outR = vr * env
        }
        hist[histW * 2] = vl
        hist[histW * 2 + 1] = vr
        histW = (histW + 1) % Self.histFrames
        histN = min(histN + 1, Self.histFrames)
    }
}

/// Simple stateful stereo linear resampler for converting arbitrary hardware sample rates to 48 kHz.
public struct StereoResampler: Sendable {
    private var srcRate: Double
    private let dstRate: Double
    private var frac: Double = 0.0
    private var prevL: Float = 0.0
    private var prevR: Float = 0.0
    private var hasPrev = false

    public init(srcRate: Double, dstRate: Double = Double(AudioWire.sampleRate)) {
        self.srcRate = srcRate
        self.dstRate = dstRate
    }

    public mutating func process(interleaved input: [Float], into output: inout [Float]) {
        let inFrames = input.count / 2
        guard inFrames > 0 else { return }
        if abs(srcRate - dstRate) < 1.0 {
            output.append(contentsOf: input)
            prevL = input[(inFrames - 1) * 2]
            prevR = input[(inFrames - 1) * 2 + 1]
            hasPrev = true
            return
        }
        let step = srcRate / dstRate
        if !hasPrev {
            prevL = input[0]
            prevR = input[1]
            hasPrev = true
        }
        var pos = frac
        while pos < Double(inFrames) {
            let idx = Int(floor(pos))
            let t = Float(pos - Double(idx))
            let l0: Float
            let r0: Float
            if idx <= 0 {
                l0 = idx == 0 ? input[0] : prevL
                r0 = idx == 0 ? input[1] : prevR
            } else {
                l0 = input[(idx - 1) * 2]
                r0 = input[(idx - 1) * 2 + 1]
            }
            let nextIdx = min(max(idx, 0), inFrames - 1)
            let l1 = input[nextIdx * 2]
            let r1 = input[nextIdx * 2 + 1]
            output.append(l0 + (l1 - l0) * t)
            output.append(r0 + (r1 - r0) * t)
            pos += step
        }
        frac = pos - Double(inFrames)
        prevL = input[(inFrames - 1) * 2]
        prevR = input[(inFrames - 1) * 2 + 1]
    }
}
