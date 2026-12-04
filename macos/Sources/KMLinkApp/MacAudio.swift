import AudioToolbox
import CoreAudio
import Foundation
import KMLinkCore

/// Multi-PC bidirectional system audio engine for macOS (CAP_AUDIO + CAP_MULTI):
/// - Generalized routing via `Msg.audioRoute(target: "off" | "all" | "<node_id>", rev)` + legacy `Msg.audio` bridge.
/// - Multi-stream Playback (Peers -> Mac): per-`sid` AudioJitter buffers summed with soft-clipping to `[-1.0, 1.0]`.
/// - Capture (Mac -> target or all): macOS 14.2+ CoreAudio Process Tap excluding KMLink's own PID (zero echo loop!).
/// - Safe local speaker mute ONLY when `target != "all"`, `target != myNodeId`, and fresh `AudioAck` from `target` is active.
final class MacAudioEngine: @unchecked Sendable {
    private static let gateThreshold: Float = 1e-4
    private static let gateHangPackets: UInt32 = 40 // 200ms
    private static let ackIntervalSec: TimeInterval = 1.0
    private static let ackStaleSec: TimeInterval = 3.0
    private static let playIdleSec: TimeInterval = 2.0
    private static let streamPruneSec: TimeInterval = 5.0
    private static let maxRevAheadMs: UInt64 = 24 * 3600 * 1000

    var currentConfig: (@Sendable () -> KMConfig)?
    var isPaused: (@Sendable () -> Bool)?
    var onSendMsg: (@Sendable (String, Msg) -> Void)?
    var onSendAudioPacket: (@Sendable (UInt64, Data) -> Bool)?
    /// Adopted audio route `(target, rev, fromNodeId)`.
    var onAdoptAudioRoute: (@Sendable (String, UInt64, String?) -> Void)?
    var onStatusChanged: (@Sendable (String) -> Void)?

    private struct AudioPeer {
        let nodeId: String
        let sid: UInt64
        let peerId: UInt64
        let caps: UInt32
        var supportsMulti: Bool { (caps & KMProto.capMulti) != 0 }
        var lastSentRoute: (target: String, rev: UInt64)?
        var lastSentLegacy: (mode: AudioMode, rev: UInt64)?
        var ackPlayingAt: Date?
    }

    private struct PeerStream {
        let nodeId: String
        let jitter: AudioJitter
        var lastRxAt: Date
    }

    private let instanceId: UInt64
    private let lock = NSLock()
    private var running = false
    private var ctlThread: Thread?

    private var peers: [String: AudioPeer] = [:]
    private var lastAckSentAt: Date?
    private var lastHint: String = ""

    // Playback state (multi-stream mixer)
    private let playLock = NSLock()
    private var playActive = false
    private var playUnit: AudioComponentInstance?
    private var playRunning = false
    private var peerStreams: [UInt64: PeerStream] = [:]
    private var mixScratch: [Float] = [Float](repeating: 0, count: 4096)
    private var lastAnyRxAt: Date?
    private var playOpenFailed = false

    // Capture state (macOS 14.2+ Process Tap)
    private let capLock = NSLock()
    private var capRunning = false
    private var capTargetSids: [UInt64] = []
    private var capTapID: AudioObjectID = kAudioObjectUnknown
    private var capAggID: AudioObjectID = kAudioObjectUnknown
    private var capProcID: AudioDeviceIOProcID?
    private var capSeq: UInt32 = 0
    private var capQuiet: UInt32 = gateHangPackets
    private var capResampler = StereoResampler(srcRate: 48_000)
    private var capAccum: [Float] = []
    private var capSendOK = false
    private var capRetryAfter: Date?

    // Local speaker mute state (only when routing strictly to a single remote peer)
    private var mutedByUs = false
    private var mutedDeviceID: AudioObjectID = kAudioObjectUnknown

    init(instanceId: UInt64 = KMProto.instanceId) {
        self.instanceId = instanceId
    }

    func start() {
        lock.lock()
        if running { lock.unlock(); return }
        running = true
        lock.unlock()

        let t = Thread { [weak self] in self?.runControlLoop() }
        t.name = "kmlink-audio-ctl"
        ctlThread = t
        t.start()
    }

    func stop() {
        lock.lock()
        running = false
        peers.removeAll()
        lock.unlock()

        unmuteIfNeeded()
        stopCapture()
        stopPlayback()
    }

    func sessionUp(nodeId: String, sid: UInt64, peerId: UInt64, caps: UInt32) {
        lock.lock()
        if (caps & KMProto.capAudio) == 0 {
            peers.removeValue(forKey: nodeId)
        } else {
            let prev = peers[nodeId]
            if prev?.sid == sid {
                peers[nodeId] = AudioPeer(
                    nodeId: nodeId,
                    sid: sid,
                    peerId: peerId,
                    caps: caps,
                    lastSentRoute: prev?.lastSentRoute,
                    lastSentLegacy: prev?.lastSentLegacy,
                    ackPlayingAt: prev?.ackPlayingAt
                )
            } else {
                peers[nodeId] = AudioPeer(
                    nodeId: nodeId,
                    sid: sid,
                    peerId: peerId,
                    caps: caps,
                    lastSentRoute: nil,
                    lastSentLegacy: nil,
                    ackPlayingAt: nil
                )
            }
        }
        lock.unlock()
    }

    func sessionDown(nodeId: String, sid: UInt64) {
        var remaining = 0
        lock.lock()
        if peers[nodeId]?.sid == sid {
            peers.removeValue(forKey: nodeId)
        }
        remaining = peers.count
        lock.unlock()

        playLock.lock()
        peerStreams.removeValue(forKey: sid)
        playLock.unlock()

        if remaining == 0 {
            unmuteIfNeeded()
            stopCapture()
            stopPlayback()
        }
    }

    /// Legacy 2-PC `Msg.audio(mode, rev)` bridged into unified `AudioRoute`.
    func handlePeerAudioMode(nodeId: String, sid: UInt64, peerId: UInt64, modeStr: String, rev: UInt64) {
        let nowMs = KMConfig.nowMs()
        guard rev <= nowMs + Self.maxRevAheadMs else { return }
        guard let cfg = currentConfig?() else { return }

        let localMode = AudioMode.parse(modeStr).mirrored()
        let mappedTarget: String
        switch localMode {
        case .off: mappedTarget = "off"
        case .both: mappedTarget = "all"
        case .here: mappedTarget = cfg.nodeId
        case .there: mappedTarget = nodeId
        }

        let cur = cfg.audio
        let adopt = rev > cur.rev || (rev == cur.rev && mappedTarget != cur.target && instanceId < peerId)
        if adopt {
            lock.lock()
            if var p = peers[nodeId], p.sid == sid {
                p.lastSentLegacy = (localMode, rev)
                peers[nodeId] = p
            }
            lock.unlock()
            onAdoptAudioRoute?(mappedTarget, rev, nodeId)
            kmlog("声音：同步旧版对端模式 → \(localMode.labelZh) (\(mappedTarget))")
        } else if cur.target != mappedTarget {
            lock.lock()
            if var p = peers[nodeId], p.sid == sid {
                p.lastSentLegacy = nil
                peers[nodeId] = p
            }
            lock.unlock()
        }
    }

    /// Multi-PC `Msg.audioRoute(target, rev)` LWW gossip sync.
    func handlePeerAudioRoute(nodeId: String, sid: UInt64, target rawTarget: String, rev: UInt64) {
        let nowMs = KMConfig.nowMs()
        guard rev <= nowMs + Self.maxRevAheadMs else { return }
        guard let cfg = currentConfig?() else { return }

        let clean = rawTarget.trimmingCharacters(in: .whitespacesAndNewlines)
        let target = clean.isEmpty ? "off" : clean
        let cur = cfg.audio
        let adopt = rev > cur.rev || (rev == cur.rev && target != cur.target && cfg.nodeId < nodeId)
        if adopt {
            lock.lock()
            if var p = peers[nodeId], p.sid == sid {
                p.lastSentRoute = (target, rev)
                peers[nodeId] = p
            }
            lock.unlock()
            onAdoptAudioRoute?(target, rev, nodeId)
            kmlog("声音：同步多机路由 → \(target)")
        } else if cur.target != target {
            lock.lock()
            if var p = peers[nodeId], p.sid == sid {
                p.lastSentRoute = nil
                peers[nodeId] = p
            }
            lock.unlock()
        }
    }

    func handlePeerAudioAck(nodeId: String, sid: UInt64, playing: Bool) {
        lock.lock()
        if var p = peers[nodeId], p.sid == sid {
            p.ackPlayingAt = playing ? Date() : nil
            peers[nodeId] = p
        }
        lock.unlock()
    }

    func handleIncomingPacket(nodeId: String, sid: UInt64, plain: Data, arriveUs: UInt32) {
        if let cfg = currentConfig?(), cfg.isPeerPaused(nodeId) { return }
        lock.lock()
        let match = peers[nodeId]?.sid == sid
        lock.unlock()
        guard match else { return }

        guard let (hdr, pcmBytes) = AudioWire.decode(plain) else { return }

        var needStartUnit = false
        let now = Date()
        playLock.lock()
        guard playActive else {
            playLock.unlock()
            return
        }
        let nowMs = UInt64(max(SmoothClock.nowUs(), 0)) / 1000
        if var stream = peerStreams[sid] {
            stream.jitter.push(header: hdr, pcmBytes: pcmBytes, arriveUs: arriveUs, nowMs: nowMs)
            stream.lastRxAt = now
            peerStreams[sid] = stream
        } else {
            let j = AudioJitter()
            j.push(header: hdr, pcmBytes: pcmBytes, arriveUs: arriveUs, nowMs: nowMs)
            peerStreams[sid] = PeerStream(nodeId: nodeId, jitter: j, lastRxAt: now)
        }
        lastAnyRxAt = now
        if !playRunning {
            needStartUnit = true
        }
        playLock.unlock()

        if needStartUnit {
            ensureOutputUnitRunning()
        }
    }

    // MARK: - Control Loop (200ms)

    private func runControlLoop() {
        while true {
            lock.lock()
            let still = running
            let peerSnapshot = Array(peers.values)
            lock.unlock()
            if !still { break }

            let cfg = currentConfig?() ?? KMConfig()
            let paused = isPaused?() ?? false
            let activePeers = peerSnapshot.filter { !cfg.isPeerPaused($0.nodeId) }
            let pausedSids = Set(peerSnapshot.filter { cfg.isPeerPaused($0.nodeId) }.map(\.sid))
            if !pausedSids.isEmpty {
                playLock.lock()
                for sid in pausedSids {
                    peerStreams.removeValue(forKey: sid)
                }
                playLock.unlock()
            }
            let myNodeId = cfg.nodeId
            let target = cfg.audio.target.isEmpty ? "off" : cfg.audio.target
            let effectiveTarget = (activePeers.isEmpty || paused) ? "off" : target

            // 1) Sync AudioRoute (CAP_MULTI) or bridged legacy Audio mode over TCP
            for p in peerSnapshot {
                if p.supportsMulti {
                    var needSend = false
                    lock.lock()
                    if var curP = peers[p.nodeId], curP.sid == p.sid {
                        if curP.lastSentRoute?.target != target || curP.lastSentRoute?.rev != cfg.audio.rev {
                            curP.lastSentRoute = (target, cfg.audio.rev)
                            peers[p.nodeId] = curP
                            needSend = true
                        }
                    }
                    lock.unlock()
                    if needSend {
                        onSendMsg?(p.nodeId, .audioRoute(target: target, rev: cfg.audio.rev))
                    }
                } else {
                    let legacyMode: AudioMode
                    if target == "off" {
                        legacyMode = .off
                    } else if target == "all" {
                        legacyMode = .both
                    } else if target == myNodeId {
                        legacyMode = .here
                    } else if target == p.nodeId {
                        legacyMode = .there
                    } else {
                        legacyMode = .off
                    }
                    var needSend = false
                    lock.lock()
                    if var curP = peers[p.nodeId], curP.sid == p.sid {
                        if curP.lastSentLegacy?.mode != legacyMode || curP.lastSentLegacy?.rev != cfg.audio.rev {
                            curP.lastSentLegacy = (legacyMode, cfg.audio.rev)
                            peers[p.nodeId] = curP
                            needSend = true
                        }
                    }
                    lock.unlock()
                    if needSend {
                        onSendMsg?(p.nodeId, .audio(mode: legacyMode.rawValue, rev: cfg.audio.rev))
                    }
                }
            }

            // 2) Playback lifecycle (Sink when target == myNodeId or target == "all")
            let isSink = (effectiveTarget == myNodeId || effectiveTarget == "all")
            if isSink {
                enablePlayback()
                let now = Date()
                playLock.lock()
                // Prune long-idle peer jitter streams
                peerStreams = peerStreams.filter { now.timeIntervalSince($0.value.lastRxAt) <= Self.streamPruneSec }
                let allEmpty = peerStreams.values.allSatisfy { $0.jitter.depthFrames == 0 }
                let shouldCloseIdle = playRunning
                    && (lastAnyRxAt.map { now.timeIntervalSince($0) > Self.playIdleSec } ?? true)
                    && allEmpty
                let canPlay = !playOpenFailed
                playLock.unlock()
                if shouldCloseIdle {
                    closeOutputUnit()
                }

                // Send AudioAck every 1s to all audio peers
                lock.lock()
                let ackDue = lastAckSentAt.map { now.timeIntervalSince($0) >= Self.ackIntervalSec } ?? true
                if ackDue { lastAckSentAt = now }
                lock.unlock()
                if ackDue {
                    for p in activePeers {
                        onSendMsg?(p.nodeId, .audioAck(playing: canPlay))
                    }
                }
            } else {
                stopPlayback()
            }

            // 3) Capture lifecycle (Sender when effectiveTarget != "off" && effectiveTarget != myNodeId)
            var sendSids: [UInt64] = []
            if effectiveTarget == "all" {
                sendSids = activePeers.map(\.sid)
            } else if effectiveTarget != "off" && effectiveTarget != myNodeId {
                if let targetPeer = activePeers.first(where: { $0.nodeId == effectiveTarget }) {
                    sendSids = [targetPeer.sid]
                }
            }

            if !sendSids.isEmpty {
                ensureCaptureRunning(targetSids: sendSids)
            } else {
                stopCapture()
            }

            // 4) Safe local output mute: ONLY when strictly routing to a single remote peer with fresh AudioAck
            var targetAckFresh = false
            if effectiveTarget != "off" && effectiveTarget != "all" && effectiveTarget != myNodeId && !cfg.isPeerPaused(effectiveTarget) {
                lock.lock()
                if let tp = peers[effectiveTarget], let ackAt = tp.ackPlayingAt {
                    targetAckFresh = Date().timeIntervalSince(ackAt) < Self.ackStaleSec
                }
                lock.unlock()
            }
            capLock.lock()
            let sendingOK = capRunning && !capTargetSids.isEmpty && capSendOK
            capLock.unlock()

            if targetAckFresh && sendingOK {
                muteIfNeeded()
            } else {
                unmuteIfNeeded()
            }

            Thread.sleep(forTimeInterval: 0.2)
        }
    }

    private func setHint(_ msg: String) {
        lock.lock()
        let changed = msg != lastHint
        lastHint = msg
        lock.unlock()
        if changed {
            onStatusChanged?(msg)
        }
    }

    // MARK: - CoreAudio Multi-Stream Playback (48kHz Stereo Float32)

    private func enablePlayback() {
        playLock.lock()
        if !playActive {
            playActive = true
            playOpenFailed = false
            peerStreams.removeAll()
            kmlog("声音：已准备好播放对端声音")
        }
        playLock.unlock()
    }

    private func stopPlayback() {
        playLock.lock()
        let wasActive = playActive
        playActive = false
        peerStreams.removeAll()
        playLock.unlock()
        closeOutputUnit()
        if wasActive {
            kmlog("声音：已停止播放对端声音")
        }
    }

    private func ensureOutputUnitRunning() {
        playLock.lock()
        if playRunning || !playActive {
            playLock.unlock()
            return
        }
        playLock.unlock()

        var desc = AudioComponentDescription(
            componentType: kAudioUnitType_Output,
            componentSubType: kAudioUnitSubType_DefaultOutput,
            componentManufacturer: kAudioUnitManufacturer_Apple,
            componentFlags: 0,
            componentFlagsMask: 0
        )
        guard let comp = AudioComponentFindNext(nil, &desc) else {
            playLock.lock(); playOpenFailed = true; playLock.unlock()
            return
        }
        var unit: AudioComponentInstance?
        guard AudioComponentInstanceNew(comp, &unit) == noErr, let au = unit else {
            playLock.lock(); playOpenFailed = true; playLock.unlock()
            return
        }

        var asbd = AudioStreamBasicDescription(
            mSampleRate: Double(AudioWire.sampleRate),
            mFormatID: kAudioFormatLinearPCM,
            mFormatFlags: kAudioFormatFlagIsFloat | kAudioFormatFlagIsPacked,
            mBytesPerPacket: 8,
            mFramesPerPacket: 1,
            mBytesPerFrame: 8,
            mChannelsPerFrame: 2,
            mBitsPerChannel: 32,
            mReserved: 0
        )
        var status = AudioUnitSetProperty(
            au,
            kAudioUnitProperty_StreamFormat,
            kAudioUnitScope_Input,
            0,
            &asbd,
            UInt32(MemoryLayout<AudioStreamBasicDescription>.size)
        )
        var cb = AURenderCallbackStruct(
            inputProc: Self.renderCallback,
            inputProcRefCon: Unmanaged.passUnretained(self).toOpaque()
        )
        if status == noErr {
            status = AudioUnitSetProperty(
                au,
                kAudioUnitProperty_SetRenderCallback,
                kAudioUnitScope_Input,
                0,
                &cb,
                UInt32(MemoryLayout<AURenderCallbackStruct>.size)
            )
        }
        if status == noErr { status = AudioUnitInitialize(au) }
        if status == noErr { status = AudioOutputUnitStart(au) }

        if status == noErr {
            playLock.lock()
            if playActive {
                playUnit = au
                playRunning = true
                playOpenFailed = false
                playLock.unlock()
            } else {
                playLock.unlock()
                AudioOutputUnitStop(au)
                AudioUnitUninitialize(au)
                AudioComponentInstanceDispose(au)
            }
        } else {
            AudioComponentInstanceDispose(au)
            playLock.lock(); playOpenFailed = true; playLock.unlock()
            kmlog("声音：打开音频输出失败（OSStatus \(status)）")
        }
    }

    private func closeOutputUnit() {
        playLock.lock()
        let au = playUnit
        playUnit = nil
        playRunning = false
        playLock.unlock()
        if let au {
            AudioOutputUnitStop(au)
            AudioUnitUninitialize(au)
            AudioComponentInstanceDispose(au)
        }
    }

    @inline(__always)
    private static func softClip(_ x: Float) -> Float {
        let a = abs(x)
        if a <= 0.85 { return x }
        let shaped = 0.85 + 0.15 * tanhf((a - 0.85) / 0.15)
        let clamped = min(shaped, 1.0)
        return x < 0 ? -clamped : clamped
    }

    private static let renderCallback: AURenderCallback = { refCon, _, _, _, inNumberFrames, ioData in
        let engine = Unmanaged<MacAudioEngine>.fromOpaque(refCon).takeUnretainedValue()
        guard let ioData else { return noErr }
        let bufList = UnsafeMutableAudioBufferListPointer(ioData)
        guard let first = bufList.first, let mData = first.mData else { return noErr }
        let ptr = mData.assumingMemoryBound(to: Float.self)
        let frames = Int(inNumberFrames)
        let sampleCount = frames * 2
        let vol = min(max(engine.currentConfig?().audio.volume ?? 1.0, 0.0), 1.0)
        let nowMs = UInt64(max(SmoothClock.nowUs(), 0)) / 1000

        for i in 0..<sampleCount {
            ptr[i] = 0
        }

        engine.playLock.lock()
        if engine.peerStreams.count == 1, let only = engine.peerStreams.values.first {
            only.jitter.pull(into: ptr, frameCount: frames, volume: vol, nowMs: nowMs)
        } else if engine.peerStreams.count > 1 {
            if engine.mixScratch.count < sampleCount {
                engine.mixScratch = [Float](repeating: 0, count: sampleCount)
            }
            for stream in engine.peerStreams.values {
                engine.mixScratch.withUnsafeMutableBufferPointer { scratch in
                    guard let base = scratch.baseAddress else { return }
                    stream.jitter.pull(into: base, frameCount: frames, volume: 1.0, nowMs: nowMs)
                    for i in 0..<sampleCount {
                        ptr[i] += base[i]
                    }
                }
            }
            for i in 0..<sampleCount {
                ptr[i] = MacAudioEngine.softClip(ptr[i] * vol)
            }
        }
        engine.playLock.unlock()
        return noErr
    }

    // MARK: - CoreAudio System Capture (macOS 14.2+ Process Tap)

    private func ensureCaptureRunning(targetSids: [UInt64]) {
        capLock.lock()
        if capTargetSids != targetSids {
            capTargetSids = targetSids
            capSendOK = false
        }
        if capRunning {
            capLock.unlock()
            return
        }
        if let retry = capRetryAfter, Date() < retry {
            capLock.unlock()
            return
        }
        capLock.unlock()

        guard #available(macOS 14.2, *) else {
            setHint("系统音频采集需要 macOS 14.2+")
            capLock.lock()
            capRetryAfter = Date().addingTimeInterval(30)
            capLock.unlock()
            return
        }

        if let err = startProcessTapCapture(targetSids: targetSids) {
            setHint(err)
            kmlog("声音采集失败：\(err)")
            capLock.lock()
            capRetryAfter = Date().addingTimeInterval(3.0)
            capLock.unlock()
        } else {
            setHint("")
            kmlog("声音：已开启系统音频采集（排除本进程）")
        }
    }

    @available(macOS 14.2, *)
    private func startProcessTapCapture(targetSids: [UInt64]) -> String? {
        var excludeList: [AudioObjectID] = []
        var myPID = getpid()
        var procObj: AudioObjectID = kAudioObjectUnknown
        var propAddr = AudioObjectPropertyAddress(
            mSelector: kAudioHardwarePropertyTranslatePIDToProcessObject,
            mScope: kAudioObjectPropertyScopeGlobal,
            mElement: kAudioObjectPropertyElementMain
        )
        var outSize = UInt32(MemoryLayout<AudioObjectID>.size)
        let trStatus = AudioObjectGetPropertyData(
            AudioObjectID(kAudioObjectSystemObject),
            &propAddr,
            UInt32(MemoryLayout<pid_t>.size),
            &myPID,
            &outSize,
            &procObj
        )
        if trStatus == noErr && procObj != kAudioObjectUnknown {
            excludeList.append(procObj)
        }

        let tapDesc = CATapDescription(stereoGlobalTapButExcludeProcesses: excludeList)
        tapDesc.name = "KMLink System Audio Tap"
        tapDesc.isPrivate = true
        tapDesc.muteBehavior = .unmuted

        var tapID: AudioObjectID = kAudioObjectUnknown
        let tapStatus = AudioHardwareCreateProcessTap(tapDesc, &tapID)
        guard tapStatus == noErr, tapID != kAudioObjectUnknown else {
            return "需要「系统录音」权限（OSStatus \(tapStatus)）"
        }

        var tapFormat = AudioStreamBasicDescription()
        var fmtSize = UInt32(MemoryLayout<AudioStreamBasicDescription>.size)
        var fmtAddr = AudioObjectPropertyAddress(
            mSelector: kAudioTapPropertyFormat,
            mScope: kAudioObjectPropertyScopeGlobal,
            mElement: kAudioObjectPropertyElementMain
        )
        let fmtStatus = AudioObjectGetPropertyData(tapID, &fmtAddr, 0, nil, &fmtSize, &tapFormat)
        let tapSampleRate = (fmtStatus == noErr && tapFormat.mSampleRate > 0) ? tapFormat.mSampleRate : 48_000.0
        let tapChannels = (fmtStatus == noErr && tapFormat.mChannelsPerFrame > 0) ? Int(tapFormat.mChannelsPerFrame) : 2
        let isNonInterleaved = (fmtStatus == noErr) && ((tapFormat.mFormatFlags & kAudioFormatFlagIsNonInterleaved) != 0)

        let aggUID = "com.kmlink.audiotap.\(UUID().uuidString)"
        let tapEntry: [String: Any] = [
            kAudioSubTapUIDKey as String: tapDesc.uuid.uuidString,
            kAudioSubTapDriftCompensationKey as String: true,
        ]
        let aggDesc: [String: Any] = [
            kAudioAggregateDeviceNameKey as String: "KMLink Audio Tap Device",
            kAudioAggregateDeviceUIDKey as String: aggUID,
            kAudioAggregateDeviceIsPrivateKey as String: true,
            kAudioAggregateDeviceIsStackedKey as String: false,
            kAudioAggregateDeviceTapAutoStartKey as String: true,
            kAudioAggregateDeviceTapListKey as String: [tapEntry],
        ]
        var aggID: AudioObjectID = kAudioObjectUnknown
        let aggStatus = AudioHardwareCreateAggregateDevice(aggDesc as CFDictionary, &aggID)
        guard aggStatus == noErr, aggID != kAudioObjectUnknown else {
            AudioHardwareDestroyProcessTap(tapID)
            return "创建音频聚合设备失败（OSStatus \(aggStatus)）"
        }

        capLock.lock()
        capTapID = tapID
        capAggID = aggID
        capRunning = true
        capTargetSids = targetSids
        capSeq = 0
        capQuiet = Self.gateHangPackets
        capResampler = StereoResampler(srcRate: tapSampleRate, dstRate: Double(AudioWire.sampleRate))
        capAccum.removeAll(keepingCapacity: true)
        capSendOK = false
        capLock.unlock()

        var procID: AudioDeviceIOProcID?
        let ioStatus = AudioDeviceCreateIOProcIDWithBlock(&procID, aggID, nil) { [weak self] _, inInputData, _, _, _ in
            self?.handleCapturedAudio(
                bufferList: inInputData,
                channels: tapChannels,
                nonInterleaved: isNonInterleaved
            )
        }
        guard ioStatus == noErr, let pid = procID else {
            AudioHardwareDestroyAggregateDevice(aggID)
            AudioHardwareDestroyProcessTap(tapID)
            capLock.lock(); capRunning = false; capTargetSids.removeAll(); capAggID = kAudioObjectUnknown; capTapID = kAudioObjectUnknown; capLock.unlock()
            return "注册音频采集回调失败（OSStatus \(ioStatus)）"
        }

        let startStatus = AudioDeviceStart(aggID, pid)
        guard startStatus == noErr else {
            AudioDeviceDestroyIOProcID(aggID, pid)
            AudioHardwareDestroyAggregateDevice(aggID)
            AudioHardwareDestroyProcessTap(tapID)
            capLock.lock(); capRunning = false; capTargetSids.removeAll(); capAggID = kAudioObjectUnknown; capTapID = kAudioObjectUnknown; capLock.unlock()
            return "启动音频采集失败（OSStatus \(startStatus)）"
        }

        capLock.lock()
        capProcID = pid
        capLock.unlock()
        return nil
    }

    private func handleCapturedAudio(
        bufferList: UnsafePointer<AudioBufferList>,
        channels: Int,
        nonInterleaved: Bool
    ) {
        let abl = UnsafeMutableAudioBufferListPointer(UnsafeMutablePointer(mutating: bufferList))
        guard let first = abl.first, first.mDataByteSize > 0, let firstData = first.mData else { return }

        var stereoIn: [Float] = []
        if nonInterleaved && abl.count >= 2, let rData = abl[1].mData {
            let frames = Int(first.mDataByteSize) / MemoryLayout<Float>.size
            let lPtr = firstData.assumingMemoryBound(to: Float.self)
            let rPtr = rData.assumingMemoryBound(to: Float.self)
            stereoIn.reserveCapacity(frames * 2)
            for i in 0..<frames {
                stereoIn.append(lPtr[i])
                stereoIn.append(rPtr[i])
            }
        } else {
            let totalFloats = Int(first.mDataByteSize) / MemoryLayout<Float>.size
            let ch = max(Int(first.mNumberChannels), channels)
            let frames = totalFloats / max(ch, 1)
            let ptr = firstData.assumingMemoryBound(to: Float.self)
            stereoIn.reserveCapacity(frames * 2)
            if ch >= 2 {
                for i in 0..<frames {
                    stereoIn.append(ptr[i * ch])
                    stereoIn.append(ptr[i * ch + 1])
                }
            } else {
                for i in 0..<frames {
                    let s = ptr[i]
                    stereoIn.append(s)
                    stereoIn.append(s)
                }
            }
        }

        capLock.lock()
        guard capRunning, !capTargetSids.isEmpty else {
            capLock.unlock()
            return
        }
        let targets = capTargetSids
        capResampler.process(interleaved: stereoIn, into: &capAccum)

        var packetsToSend: [Data] = []
        var off = 0
        while capAccum.count - off >= AudioWire.samplesPerPacket {
            let slice = Array(capAccum[off..<(off + AudioWire.samplesPerPacket)])
            off += AudioWire.samplesPerPacket

            var peak: Float = 0
            for v in slice {
                let a = abs(v)
                if a > peak { peak = a }
            }

            var flags: UInt8 = 0
            if peak > Self.gateThreshold {
                if capQuiet >= Self.gateHangPackets {
                    flags = AudioWire.flagStart
                }
                capQuiet = 0
            } else if capQuiet < UInt32.max {
                capQuiet += 1
            }

            if capQuiet < Self.gateHangPackets {
                let pkt = AudioWire.encodePCM(seq: capSeq, flags: flags, sendUs: SmoothClock.stamp(), pcm: slice)
                capSeq &+= 1
                packetsToSend.append(pkt)
            }
        }
        if off > 0 {
            capAccum.removeFirst(off)
        }
        capLock.unlock()

        for pkt in packetsToSend {
            var anyOK = false
            for sid in targets {
                if onSendAudioPacket?(sid, pkt) == true {
                    anyOK = true
                }
            }
            capLock.lock()
            capSendOK = anyOK
            capLock.unlock()
        }
    }

    private func stopCapture() {
        capLock.lock()
        let wasActive = capRunning
        capRunning = false
        capTargetSids.removeAll()
        let agg = capAggID
        let tap = capTapID
        let proc = capProcID
        capAggID = kAudioObjectUnknown
        capTapID = kAudioObjectUnknown
        capProcID = nil
        capSendOK = false
        capAccum.removeAll()
        capLock.unlock()

        if let proc, agg != kAudioObjectUnknown {
            AudioDeviceStop(agg, proc)
            AudioDeviceDestroyIOProcID(agg, proc)
        }
        if agg != kAudioObjectUnknown {
            AudioHardwareDestroyAggregateDevice(agg)
        }
        if tap != kAudioObjectUnknown {
            if #available(macOS 14.2, *) {
                AudioHardwareDestroyProcessTap(tap)
            }
        }
        if wasActive {
            kmlog("声音：已停止系统音频采集")
        }
    }

    // MARK: - Default Output Device Mute / Unmute

    private func defaultOutputDeviceID() -> AudioObjectID {
        var devID: AudioObjectID = kAudioObjectUnknown
        var size = UInt32(MemoryLayout<AudioObjectID>.size)
        var addr = AudioObjectPropertyAddress(
            mSelector: kAudioHardwarePropertyDefaultOutputDevice,
            mScope: kAudioObjectPropertyScopeGlobal,
            mElement: kAudioObjectPropertyElementMain
        )
        let rc = AudioObjectGetPropertyData(AudioObjectID(kAudioObjectSystemObject), &addr, 0, nil, &size, &devID)
        return rc == noErr ? devID : kAudioObjectUnknown
    }

    private func getMute(device: AudioObjectID) -> Bool? {
        var val: UInt32 = 0
        var size = UInt32(MemoryLayout<UInt32>.size)
        var addr = AudioObjectPropertyAddress(
            mSelector: kAudioDevicePropertyMute,
            mScope: kAudioDevicePropertyScopeOutput,
            mElement: kAudioObjectPropertyElementMain
        )
        guard AudioObjectHasProperty(device, &addr) else { return nil }
        let rc = AudioObjectGetPropertyData(device, &addr, 0, nil, &size, &val)
        return rc == noErr ? (val != 0) : nil
    }

    private func setMute(device: AudioObjectID, muted: Bool) -> Bool {
        var val: UInt32 = muted ? 1 : 0
        let size = UInt32(MemoryLayout<UInt32>.size)
        var addr = AudioObjectPropertyAddress(
            mSelector: kAudioDevicePropertyMute,
            mScope: kAudioDevicePropertyScopeOutput,
            mElement: kAudioObjectPropertyElementMain
        )
        guard AudioObjectHasProperty(device, &addr) else { return false }
        return AudioObjectSetPropertyData(device, &addr, 0, nil, size, &val) == noErr
    }

    private func muteIfNeeded() {
        lock.lock()
        if mutedByUs { lock.unlock(); return }
        lock.unlock()

        let dev = defaultOutputDeviceID()
        guard dev != kAudioObjectUnknown else { return }
        if getMute(device: dev) == true { return }
        if setMute(device: dev, muted: true) {
            lock.lock()
            mutedByUs = true
            mutedDeviceID = dev
            lock.unlock()
            kmlog("声音：远程播放生效，已静音本机扬声器")
        }
    }

    private func unmuteIfNeeded() {
        lock.lock()
        guard mutedByUs else { lock.unlock(); return }
        let dev = mutedDeviceID != kAudioObjectUnknown ? mutedDeviceID : defaultOutputDeviceID()
        mutedByUs = false
        mutedDeviceID = kAudioObjectUnknown
        lock.unlock()

        if dev != kAudioObjectUnknown {
            _ = setMute(device: dev, muted: false)
            kmlog("声音：已恢复本机扬声器取消静音")
        }
    }
}
