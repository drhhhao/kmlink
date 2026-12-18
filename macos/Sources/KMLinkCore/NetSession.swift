import Darwin
import Foundation

public struct PeerInfo: Sendable {
    public let sid: UInt64
    public let nodeId: String
    public let name: String
    public let addr: String
    public let peerIP: String
    public let peerPort: UInt16
    public let listenPort: UInt16
    public let lanIps: [String]
    public let desk: Desk
    public let dpis: [UInt32]
    public let orientations: [UInt16]
    public let hiddenMonitors: [KMRect]
    public let hiddenDpis: [UInt32]
    public let hiddenOrientations: [UInt16]
    public let caps: UInt32
    public let app: String
    public let num: UInt8
    public let peerId: UInt64
    public let isClient: Bool
    public let viaUsb: Bool
    public let source: String
    public let fileTicket: Data

    public init(
        sid: UInt64,
        nodeId: String,
        name: String,
        addr: String,
        peerIP: String,
        peerPort: UInt16,
        listenPort: UInt16,
        lanIps: [String],
        desk: Desk,
        dpis: [UInt32],
        orientations: [UInt16] = [],
        hiddenMonitors: [KMRect] = [],
        hiddenDpis: [UInt32] = [],
        hiddenOrientations: [UInt16] = [],
        caps: UInt32,
        app: String,
        num: UInt8,
        peerId: UInt64,
        isClient: Bool,
        viaUsb: Bool,
        source: String,
        fileTicket: Data
    ) {
        self.sid = sid
        self.nodeId = nodeId
        self.name = name
        self.addr = addr
        self.peerIP = peerIP
        self.peerPort = peerPort
        self.listenPort = listenPort
        self.lanIps = lanIps
        self.desk = desk
        self.dpis = dpis
        self.orientations = orientations
        self.hiddenMonitors = hiddenMonitors
        self.hiddenDpis = hiddenDpis
        self.hiddenOrientations = hiddenOrientations
        self.caps = caps
        self.app = app
        self.num = num
        self.peerId = peerId
        self.isClient = isClient
        self.viaUsb = viaUsb
        self.source = source
        self.fileTicket = fileTicket
    }
}

public struct FileSummary: Equatable, Sendable {
    public let mid: String
    public let count: UInt32
    public let bytes: UInt64
    public let tops: UInt32
    public let dirs: UInt32
    public let top: String
    public let digest: UInt64

    public init(mid: String, count: UInt32, bytes: UInt64, tops: UInt32, dirs: UInt32, top: String, digest: UInt64) {
        self.mid = mid
        self.count = count
        self.bytes = bytes
        self.tops = tops
        self.dirs = dirs
        self.top = top
        self.digest = digest
    }

    public func toMsg() -> Msg {
        .clipFiles(mid: mid, count: count, bytes: bytes, tops: tops, dirs: dirs, top: top, digest: digest)
    }

    public var displayLabel: String {
        if tops == 1 && !top.isEmpty { return top }
        if dirs == 0 { return "\(tops) 个文件" }
        if dirs == tops { return "\(tops) 个文件夹" }
        return "\(tops) 项"
    }
}

public protocol NetSessionDelegate: AnyObject, Sendable {
    func localDeskAndDPIs() -> (Desk, [UInt32])
    func localHiddenMonitorsAndDPIs() -> ([KMRect], [UInt32])
    func localOrientations() -> ([UInt16], [UInt16])
    func currentConfig() -> KMConfig
    func netDidConnect(_ peer: PeerInfo)
    func netDidDisconnect(nodeId: String, sid: UInt64, reason: String)
    func netDidError(addr: String, message: String)
    func netDidDetectDuplicateNodeId(peerIP: String)
    func netDidReceiveLayout(nodeId: String, layout: Layout, rev: UInt64)
    func netDidReceiveCanvas(fromNodeId: String, rev: UInt64, nodes: [String: NodePos])
    func netDidReceivePeers(fromNodeId: String, peers: [PeerGossip])
    func netDidReceiveShare(fromNodeId: String, mouse: Bool, keyboard: Bool, rev: UInt64)
    func netDidReceiveRename(fromNodeId: String, name: String)
    func netDidResolveNum(_ num: UInt8)
    func netDidReceiveEnter(nodeId: String, sid: UInt64, epoch: UInt32, x: Int32, y: Int32, prev: UInt32)
    func netDidReceiveLeave(nodeId: String, sid: UInt64, epoch: UInt32)
    func netDidReceiveMove(nodeId: String, sid: UInt64, epoch: UInt32, seq: UInt32, x: Int32, y: Int32, t: UInt32)
    func netDidReceiveButton(nodeId: String, sid: UInt64, epoch: UInt32, x: Int32, y: Int32, button: MouseButton, down: Bool)
    func netDidReceiveWheel(nodeId: String, sid: UInt64, epoch: UInt32, x: Int32, y: Int32, delta: Int32, horizontal: Bool)
    func netDidReceiveKey(nodeId: String, sid: UInt64, epoch: UInt32, scan: UInt16, ext: Bool, vk: UInt16, down: Bool)
    func netDidReceiveYield(nodeId: String, epoch: UInt32)
    func netDidReceiveActive(nodeId: String, epoch: UInt32)
    func netDidReceiveKbdEnter(nodeId: String, sid: UInt64, epoch: UInt32, prev: UInt32)
    func netDidReceiveKbdLeave(nodeId: String, sid: UInt64, epoch: UInt32)
    func netDidReceiveAudioMode(nodeId: String, sid: UInt64, peerId: UInt64, mode: String, rev: UInt64)
    func netDidReceiveAudioRoute(nodeId: String, sid: UInt64, target: String, rev: UInt64)
    func netDidReceiveAudioAck(nodeId: String, sid: UInt64, playing: Bool)
    func netDidReceiveAudioPacket(nodeId: String, sid: UInt64, plain: Data, arriveUs: UInt32)
    func netDidReceiveClipFiles(fromNodeId: String, summary: FileSummary)
    func netDidReceiveFileDial(nodeId: String, sid: UInt64)
    func netDidAcceptFileSocket(fd: Int32) -> Bool
    func netDidStale(nodeId: String, sid: UInt64)
    func netDidGoHome(nodeId: String, sid: UInt64)
    func netDidReceiveClipText(fromNodeId: String, text: String)
    func netDidReceiveClipImage(fromNodeId: String, dib: Data, format: UInt32)
    func netDidReceiveClipForget(fromNodeId: String)
    func netDidReceivePeerPause(fromNodeId: String, paused: Bool, rev: UInt64)
    func netDidReceiveSetMonitorHidden(fromNodeId: String, key: String, hidden: Bool, restoreAll: Bool)
    func netDidReceiveCalibrate(fromNodeId: String, msg: Msg)
    func netDidReceiveCalibrateLocal(fromNodeId: String, axis: String)
}

public extension NetSessionDelegate {
    func localHiddenMonitorsAndDPIs() -> ([KMRect], [UInt32]) { ([], []) }
    func localOrientations() -> ([UInt16], [UInt16]) { ([], []) }
    func netDidError(addr: String, message: String) {}
    func netDidDetectDuplicateNodeId(peerIP: String) {}
    func netDidReceiveLayout(nodeId: String, layout: Layout, rev: UInt64) {}
    func netDidReceiveCanvas(fromNodeId: String, rev: UInt64, nodes: [String: NodePos]) {}
    func netDidReceivePeers(fromNodeId: String, peers: [PeerGossip]) {}
    func netDidReceiveShare(fromNodeId: String, mouse: Bool, keyboard: Bool, rev: UInt64) {}
    func netDidReceiveRename(fromNodeId: String, name: String) {}
    func netDidResolveNum(_ num: UInt8) {}
    func netDidReceiveEnter(nodeId: String, sid: UInt64, epoch: UInt32, x: Int32, y: Int32, prev: UInt32) {}
    func netDidReceiveLeave(nodeId: String, sid: UInt64, epoch: UInt32) {}
    func netDidReceiveMove(nodeId: String, sid: UInt64, epoch: UInt32, seq: UInt32, x: Int32, y: Int32, t: UInt32) {}
    func netDidReceiveButton(nodeId: String, sid: UInt64, epoch: UInt32, x: Int32, y: Int32, button: MouseButton, down: Bool) {}
    func netDidReceiveWheel(nodeId: String, sid: UInt64, epoch: UInt32, x: Int32, y: Int32, delta: Int32, horizontal: Bool) {}
    func netDidReceiveKey(nodeId: String, sid: UInt64, epoch: UInt32, scan: UInt16, ext: Bool, vk: UInt16, down: Bool) {}
    func netDidReceiveYield(nodeId: String, epoch: UInt32) {}
    func netDidReceiveActive(nodeId: String, epoch: UInt32) {}
    func netDidReceiveKbdEnter(nodeId: String, sid: UInt64, epoch: UInt32, prev: UInt32) {}
    func netDidReceiveKbdLeave(nodeId: String, sid: UInt64, epoch: UInt32) {}
    func netDidReceiveAudioMode(nodeId: String, sid: UInt64, peerId: UInt64, mode: String, rev: UInt64) {}
    func netDidReceiveAudioRoute(nodeId: String, sid: UInt64, target: String, rev: UInt64) {}
    func netDidReceiveAudioAck(nodeId: String, sid: UInt64, playing: Bool) {}
    func netDidReceiveAudioPacket(nodeId: String, sid: UInt64, plain: Data, arriveUs: UInt32) {}
    func netDidReceiveClipFiles(fromNodeId: String, summary: FileSummary) {}
    func netDidReceiveFileDial(nodeId: String, sid: UInt64) {}
    func netDidAcceptFileSocket(fd: Int32) -> Bool { false }
    func netDidStale(nodeId: String, sid: UInt64) {}
    func netDidGoHome(nodeId: String, sid: UInt64) {}
    func netDidReceiveClipText(fromNodeId: String, text: String) {}
    func netDidReceiveClipImage(fromNodeId: String, dib: Data, format: UInt32) {}
    func netDidReceiveClipForget(fromNodeId: String) {}
    func netDidReceivePeerPause(fromNodeId: String, paused: Bool, rev: UInt64) {}
    func netDidReceiveSetMonitorHidden(fromNodeId: String, key: String, hidden: Bool, restoreAll: Bool) {}
    func netDidReceiveCalibrate(fromNodeId: String, msg: Msg) {}
    func netDidReceiveCalibrateLocal(fromNodeId: String, axis: String) {}
}

/// Full multi-session KML2 TCP + UDP encrypted mesh networking engine (up to 8 peers / 9 machines).
/// Backward-compatible wire-for-wire with v0.1.5 2-PC peers and multi-PC CAP_MULTI peers.
public final class NetEngine: @unchecked Sendable {
    private static let maxFrame = 4 * 1024 * 1024
    private static let maxFirstFrame = 64 * 1024
    private static let maxPlain = maxFrame - 16
    private static let handshakeTimeoutSec: Double = 2.0
    private static let readTimeoutSec: Int = 6
    private static let writeTimeoutSec: Int = 5
    private static let dialTimeoutMs: Int32 = 2000
    private static let tieWindowSec: Double = 2.0
    private static let aliveWindowSec: Double = 2.0
    private static let staleAfterSec: Double = 1.5
    private static let goHomeAfterSec: Double = 2.5
    private static let udpStaleSec: Double = 2.5
    private static let moveGapSec: Double = 0.002
    private static let repairAfterSec: Double = 0.100
    private static let repairForSec: Double = 3.0
    private static let maxRevAheadMs: UInt64 = 24 * 3600 * 1000
    private static let udpMinPkt = 8 + 1 + 16
    private static let udpMaxPkt = 64
    private static let audioMinPkt = 8 + 10 + 16
    private static let audioMaxPkt = 1232

    public weak var delegate: NetSessionDelegate?
    private let instanceId: UInt64
    private let lock = NSLock()
    private var running = false
    private var nextSessionId: UInt64 = 1

    // Multi-session registry keyed by nodeId (+ sid -> nodeId index)
    private var sessions: [String: ActiveSession] = [:]
    private var sidToNodeId: [UInt64: String] = [:]
    private var lastGlobalSig: GlobalNetSig?
    private var listenerFD: Int32 = -1
    private var boundListenerPort: UInt16 = 0
    private var udpFD: Int32 = -1
    private var udpBoundPort: UInt16 = 0

    // Self-connection detection
    private var sentNonces: [(nonce: Data, at: Date, hit: Bool)] = []
    private var selfBlockedPeers: [String: Date] = [:]

    // Gossip & Dialer state
    private struct GossipEntry {
        var nodeId: String
        var name: String
        var addrs: [String]
        var nextTryAt: Date
        var backoffSec: Double
    }
    private var gossipPeers: [String: GossipEntry] = [:]
    private var dialingKeys: Set<String> = []
    private var cfgDialNextAt: [String: Date] = [:]

    // Outbound mouse mover (targeted by nodeId)
    private let moveCond = NSCondition()
    private var pendingMove: (nodeId: String, msg: UdpMsg)?
    private var lastMoveSentAt: Date?
    private var lastMoveInfo: (nodeId: String, sid: UInt64, msg: UdpMsg, at: Date, repaired: Bool)?
    private let dialWakeCond = NSCondition()
    private var dialWakeFlag = false

    private var clipGen: UInt64 = 0

    private struct OutClipJob {
        var id: UInt32 = 0
        let format: UInt32
        let rawLen: UInt32
        let compressed: Data
        var headerSent: Bool = false
        var offset: Int = 0
    }

    private struct GlobalNetSig: Equatable {
        let key: Data?
        let port: UInt16

        init(_ cfg: KMConfig) {
            self.key = cfg.keyBytes
            self.port = cfg.port
        }
    }

    private final class ActiveSession: @unchecked Sendable {
        let id: UInt64
        let nodeId: String
        let started: Date
        let nonceC: Data
        let peerIP: String
        let peerIPv4: in_addr
        let peerPort: UInt16
        let peerId: UInt64
        let isClient: Bool
        let viaUsb: Bool
        let source: String
        let fileTicket: Data
        let globalSig: GlobalNetSig
        let fd: Int32

        // Mutable peer metadata protected by engine lock
        var name: String
        var caps: UInt32
        var listenPort: UInt16
        var lanIps: [String]

        // Per-session outbound TCP queue & writer thread synchronization
        let txCond = NSCondition()
        var txMsgs: [Msg] = []
        var txClipJob: OutClipJob?
        var txAbort: UInt32?
        var nextClipId: UInt32 = UInt32.random(in: 1...10000)
        var sealer: Sealer
        var closed = false
        var writerStarted = false
        var writerFinished = false

        let udpLock = NSLock()
        var udpSealer: UdpSealer
        var udpOpener: UdpOpener
        var udpAddr: sockaddr_in?
        var udpLearned = false
        var udpLastAt: Date?

        let audioTxLock = NSLock()
        var audioSealer: AudioSealer
        let audioRxLock = NSLock()
        var audioOpener: AudioOpener

        let rxClockLock = NSLock()
        var lastRxAt: Date
        var staled = false
        var homed = false

        init(
            id: UInt64,
            nodeId: String,
            name: String,
            caps: UInt32,
            listenPort: UInt16,
            lanIps: [String],
            nonceC: Data,
            peerIP: String,
            peerIPv4: in_addr,
            peerPort: UInt16,
            peerId: UInt64,
            isClient: Bool,
            viaUsb: Bool,
            source: String,
            fileTicket: Data,
            globalSig: GlobalNetSig,
            fd: Int32,
            sealer: Sealer,
            udpSealer: UdpSealer,
            udpOpener: UdpOpener,
            audioSealer: AudioSealer,
            audioOpener: AudioOpener,
            udpPort: UInt16
        ) {
            self.id = id
            self.nodeId = nodeId
            self.name = name
            self.caps = caps
            self.listenPort = listenPort
            self.lanIps = lanIps
            self.started = Date()
            self.nonceC = nonceC
            self.peerIP = peerIP
            self.peerIPv4 = peerIPv4
            self.peerPort = peerPort
            self.peerId = peerId
            self.isClient = isClient
            self.viaUsb = viaUsb
            self.source = source
            self.fileTicket = fileTicket
            self.globalSig = globalSig
            self.fd = fd
            self.sealer = sealer
            self.udpSealer = udpSealer
            self.udpOpener = udpOpener
            self.audioSealer = audioSealer
            self.audioOpener = audioOpener
            var addr = sockaddr_in()
            addr.sin_len = UInt8(MemoryLayout<sockaddr_in>.size)
            addr.sin_family = sa_family_t(AF_INET)
            addr.sin_port = udpPort.bigEndian
            addr.sin_addr = peerIPv4
            self.udpAddr = addr
            self.lastRxAt = Date()
        }

        func enqueue(_ msg: Msg) {
            txCond.lock()
            if !closed {
                if case .clipText = msg {
                    dropClipLocked()
                }
                txMsgs.append(msg)
                txCond.signal()
            }
            txCond.unlock()
        }

        func enqueueMoveFallback(_ msg: Msg) {
            txCond.lock()
            if !closed {
                txMsgs.removeAll { if case .move = $0 { return true }; return false }
                txMsgs.append(msg)
                txCond.signal()
            }
            txCond.unlock()
        }

        func enqueueClipStream(format: UInt32, rawLen: UInt32, compressed: Data) {
            txCond.lock()
            if !closed {
                dropClipLocked()
                txClipJob = OutClipJob(format: format, rawLen: rawLen, compressed: compressed)
                txCond.signal()
            }
            txCond.unlock()
        }

        func cancelClip() {
            txCond.lock()
            if !closed {
                dropClipLocked()
                txCond.signal()
            }
            txCond.unlock()
        }

        private func dropClipLocked() {
            if let job = txClipJob, job.headerSent {
                txAbort = job.id
            }
            txClipJob = nil
        }

        func closeSocket() {
            txCond.lock()
            let already = closed
            closed = true
            txMsgs.removeAll()
            txClipJob = nil
            txAbort = nil
            txCond.broadcast()
            txCond.unlock()
            if !already {
                _ = Darwin.shutdown(fd, SHUT_RDWR)
            }
        }

        func startWriter(onFail: @escaping @Sendable (ActiveSession) -> Void) {
            txCond.lock()
            if closed || writerStarted {
                txCond.unlock()
                return
            }
            writerStarted = true
            txCond.unlock()

            let t = Thread { [self] in
                self.runWriterLoop(onFail: onFail)
            }
            t.name = "kmlink-tcp-\(id)"
            t.start()
        }

        func waitWriterStopped() {
            txCond.lock()
            while writerStarted && !writerFinished {
                _ = txCond.wait(until: Date().addingTimeInterval(0.5))
            }
            txCond.unlock()
        }

        private func runWriterLoop(onFail: @escaping @Sendable (ActiveSession) -> Void) {
            defer {
                txCond.lock()
                writerFinished = true
                txCond.broadcast()
                txCond.unlock()
            }

            while true {
                txCond.lock()
                while !closed && txMsgs.isEmpty && txAbort == nil && txClipJob == nil {
                    txCond.wait()
                }
                if closed {
                    txCond.unlock()
                    return
                }

                var frames: [Data] = []
                if !txMsgs.isEmpty {
                    for m in txMsgs {
                        frames.append(FrameCodec.encodeMsg(m))
                    }
                    txMsgs.removeAll(keepingCapacity: true)
                }
                if let ab = txAbort {
                    txAbort = nil
                    frames.append(FrameCodec.encodeAbort(id: ab))
                }
                if var job = txClipJob {
                    if !job.headerSent {
                        nextClipId &+= 1
                        if nextClipId == 0 { nextClipId = 1 }
                        job.id = nextClipId
                        job.headerSent = true
                        frames.append(FrameCodec.encodeMsg(.clipStart(id: job.id, format: job.format, rawLen: job.rawLen)))
                        txClipJob = job
                    } else if job.offset < job.compressed.count {
                        let end = min(job.offset + KMProto.chunkSize, job.compressed.count)
                        let slice = job.compressed[job.offset..<end]
                        frames.append(FrameCodec.encodeChunk(id: job.id, offset: UInt32(job.offset), data: Data(slice)))
                        job.offset = end
                        txClipJob = job
                    } else {
                        frames.append(FrameCodec.encodeEnd(id: job.id, total: UInt32(job.compressed.count)))
                        txClipJob = nil
                    }
                }
                txCond.unlock()

                let ok: Bool = autoreleasepool {
                    for plain in frames {
                        if plain.count > NetEngine.maxPlain { return false }
                        guard let ct = sealer.seal(plain) else { return false }
                        var wire = Data(capacity: 4 + ct.count)
                        appendLE(&wire, UInt32(ct.count))
                        wire.append(ct)
                        if !PosixNet.writeAll(fd: fd, data: wire) {
                            return false
                        }
                    }
                    return true
                }
                if !ok {
                    closeSocket()
                    onFail(self)
                    return
                }
            }
        }

        func isUdpLive(now: Date = Date()) -> Bool {
            udpLock.lock()
            defer { udpLock.unlock() }
            if udpLearned, let last = udpLastAt, now.timeIntervalSince(last) > NetEngine.udpStaleSec {
                udpLearned = false
            }
            return udpLearned
        }

        func heardUdp(from addr: sockaddr_in, now: Date = Date()) {
            udpLock.lock()
            udpAddr = addr
            udpLearned = true
            udpLastAt = now
            udpLock.unlock()
        }

        func sendUdp(fd: Int32, msg: UdpMsg) {
            guard fd >= 0 else { return }
            udpLock.lock()
            guard var addr = udpAddr, let pkt = udpSealer.seal(msg.encode()) else {
                udpLock.unlock()
                return
            }
            udpLock.unlock()
            _ = pkt.withUnsafeBytes { ptr in
                withUnsafePointer(to: &addr) { aPtr in
                    aPtr.withMemoryRebound(to: sockaddr.self, capacity: 1) { sa in
                        Darwin.sendto(fd, ptr.baseAddress, pkt.count, 0, sa, socklen_t(MemoryLayout<sockaddr_in>.size))
                    }
                }
            }
        }
    }

    public init(instanceId: UInt64 = KMProto.instanceId) {
        self.instanceId = instanceId
        _ = signal(SIGPIPE, SIG_IGN)
    }

    public func start() {
        lock.lock()
        if running {
            lock.unlock()
            return
        }
        running = true
        if let cfg = delegate?.currentConfig() {
            lastGlobalSig = GlobalNetSig(cfg)
        }
        lock.unlock()

        let port = delegate?.currentConfig().port ?? KMConfig.defaultPort
        bindUdp(port: port)

        spawnThread(name: "kmlink-listener") { [weak self] in self?.runListener() }
        spawnThread(name: "kmlink-dialer") { [weak self] in self?.runDialer() }
        spawnThread(name: "kmlink-udp") { [weak self] in self?.runUdp() }
        spawnThread(name: "kmlink-out") { [weak self] in self?.runOut() }
    }

    public func stop() {
        lock.lock()
        running = false
        let allSessions = Array(sessions.values)
        sessions.removeAll()
        sidToNodeId.removeAll()
        gossipPeers.removeAll()
        let lfd = listenerFD
        listenerFD = -1
        boundListenerPort = 0
        let ufd = udpFD
        udpFD = -1
        udpBoundPort = 0
        lock.unlock()

        for s in allSessions {
            s.closeSocket()
        }
        if lfd >= 0 { Darwin.close(lfd) }
        if ufd >= 0 { Darwin.close(ufd) }

        moveCond.lock()
        moveCond.broadcast()
        moveCond.unlock()

        wakeDialer()
    }

    public func isConnected() -> Bool {
        lock.lock()
        defer { lock.unlock() }
        return !sessions.isEmpty
    }

    public func connectedCount() -> Int {
        lock.lock()
        defer { lock.unlock() }
        return sessions.count
    }

    public func connectedNodeIds() -> [String] {
        lock.lock()
        defer { lock.unlock() }
        return Array(sessions.keys).sorted()
    }

    // MARK: - Targeted & Broadcast Send APIs

    public func send(to nodeId: String, msg: Msg) {
        lock.lock()
        let sess = sessions[nodeId]
        lock.unlock()
        sess?.enqueue(msg)
    }

    public func send(toSid sid: UInt64, msg: Msg) {
        lock.lock()
        let sess = sidToNodeId[sid].flatMap { sessions[$0] }
        lock.unlock()
        sess?.enqueue(msg)
    }

    public func broadcast(_ msg: Msg, requireCaps: UInt32 = 0, excludeNodeId: String? = nil, skipPaused: Bool = false) {
        let pausedSet = skipPaused ? (delegate?.currentConfig().pausedPeers ?? []) : []
        lock.lock()
        let targets = sessions.values.filter { s in
            if let ex = excludeNodeId, s.nodeId == ex { return false }
            if skipPaused && pausedSet.contains(s.nodeId) { return false }
            if requireCaps != 0 && (s.caps & requireCaps) != requireCaps { return false }
            return true
        }
        lock.unlock()
        for s in targets {
            s.enqueue(msg)
        }
    }

    /// Legacy compatibility overload: broadcasts to all connected sessions.
    public func send(_ msg: Msg) {
        broadcast(msg)
    }

    public func sendMove(to nodeId: String, epoch: UInt32, seq: UInt32, x: Int32, y: Int32) {
        moveCond.lock()
        pendingMove = (nodeId, .move(epoch: epoch, seq: seq, x: x, y: y, t: SmoothClock.stamp()))
        moveCond.signal()
        moveCond.unlock()
    }

    /// Legacy compatibility overload: sends move to the first connected session.
    public func sendMove(epoch: UInt32, seq: UInt32, x: Int32, y: Int32) {
        lock.lock()
        let firstId = sessions.keys.sorted().first
        lock.unlock()
        if let id = firstId {
            sendMove(to: id, epoch: epoch, seq: seq, x: x, y: y)
        }
    }

    /// Encrypts and transmits one UDP audio PCM packet directly (never falls back to TCP).
    public func sendAudioPacket(sid: UInt64, plain: Data) -> Bool {
        lock.lock()
        let sess = sidToNodeId[sid].flatMap { sessions[$0] }
        let ufd = udpFD
        lock.unlock()
        guard let sess, sess.id == sid, ufd >= 0, sess.isUdpLive() else { return false }
        return transmitAudioPacket(sess: sess, udpFD: ufd, plain: plain)
    }

    public func sendAudioPacket(to nodeId: String, plain: Data) -> Bool {
        lock.lock()
        let sess = sessions[nodeId]
        let ufd = udpFD
        lock.unlock()
        guard let sess, ufd >= 0, sess.isUdpLive() else { return false }
        return transmitAudioPacket(sess: sess, udpFD: ufd, plain: plain)
    }

    private func transmitAudioPacket(sess: ActiveSession, udpFD ufd: Int32, plain: Data) -> Bool {
        sess.udpLock.lock()
        guard var addr = sess.udpAddr else {
            sess.udpLock.unlock()
            return false
        }
        sess.udpLock.unlock()

        sess.audioTxLock.lock()
        let pkt = sess.audioSealer.seal(plain)
        sess.audioTxLock.unlock()
        guard let pkt else { return false }

        let sent = pkt.withUnsafeBytes { ptr in
            withUnsafePointer(to: &addr) { aPtr in
                aPtr.withMemoryRebound(to: sockaddr.self, capacity: 1) { sa in
                    Darwin.sendto(ufd, ptr.baseAddress, pkt.count, 0, sa, socklen_t(MemoryLayout<sockaddr_in>.size))
                }
            }
        }
        return sent == pkt.count
    }

    public func broadcastClipStream(format: UInt32, raw: Data, skipPaused: Bool = false) {
        guard !raw.isEmpty else { return }
        guard let compressed = RawDeflate.compress(raw, level: 1) else {
            kmlog("剪贴板压缩失败")
            return
        }
        let pausedSet = skipPaused ? (delegate?.currentConfig().pausedPeers ?? []) : []
        lock.lock()
        let targets = sessions.values.filter { !skipPaused || !pausedSet.contains($0.nodeId) }
        lock.unlock()
        for s in targets {
            s.enqueueClipStream(format: format, rawLen: UInt32(raw.count), compressed: compressed)
        }
    }

    public func sendClipStream(format: UInt32, raw: Data) {
        broadcastClipStream(format: format, raw: raw)
    }

    public func cancelAllClips() {
        lock.lock()
        clipGen &+= 1
        let targets = Array(sessions.values)
        lock.unlock()
        for s in targets {
            s.cancelClip()
        }
    }

    public func cancelClip() {
        cancelAllClips()
    }

    public func disconnectPeer(nodeId: String, reason: String = "已移除该电脑") {
        lock.lock()
        gossipPeers.removeValue(forKey: nodeId)
        let sess = sessions[nodeId]
        lock.unlock()
        if let sess {
            endSession(sess, reason: reason)
        }
    }

    public func disconnectAll(reason: String) {
        lock.lock()
        let all = Array(sessions.values)
        lock.unlock()
        for s in all {
            endSession(s, reason: reason)
        }
    }

    public func removeGossipPeer(nodeId: String) {
        lock.lock()
        gossipPeers.removeValue(forKey: nodeId)
        lock.unlock()
    }

    public func reconnectGossipPeer(nodeId: String, name: String, addr: String) {
        let cleanId = nodeId.trimmingCharacters(in: .whitespacesAndNewlines)
        let cleanAddr = addr.trimmingCharacters(in: .whitespacesAndNewlines)
        lock.lock()
        cfgDialNextAt.removeAll()
        if !cleanId.isEmpty && !cleanAddr.isEmpty {
            gossipPeers[cleanId] = GossipEntry(
                nodeId: cleanId,
                name: name.isEmpty ? cleanAddr : name,
                addrs: [cleanAddr],
                nextTryAt: Date(),
                backoffSec: 2.0
            )
        }
        lock.unlock()
        wakeDialer()
    }

    public func notifyConfigChanged() {
        guard let cfg = delegate?.currentConfig() else { return }
        let newSig = GlobalNetSig(cfg)
        var resetAll: [ActiveSession] = []
        var needRebindPort = false
        var lfdToClose: Int32 = -1

        lock.lock()
        cfgDialNextAt.removeAll()
        if lastGlobalSig != newSig {
            let oldPort = lastGlobalSig?.port ?? boundListenerPort
            lastGlobalSig = newSig
            resetAll = Array(sessions.values)
            if oldPort != cfg.port {
                needRebindPort = true
                lfdToClose = listenerFD
                listenerFD = -1
                boundListenerPort = 0
            }
        }
        lock.unlock()

        if !resetAll.isEmpty {
            for s in resetAll {
                endSession(s, reason: "连接配置已修改，正在重连")
            }
        }
        if needRebindPort {
            if lfdToClose >= 0 { Darwin.close(lfdToClose) }
            bindUdp(port: cfg.port)
        }
        if resetAll.isEmpty {
            sendHelloAndState(cfg: cfg)
        }
        wakeDialer()
    }

    public func sendHelloAndState(cfg: KMConfig? = nil) {
        guard let cfg = cfg ?? delegate?.currentConfig() else { return }
        broadcast(makeHello(cfg: cfg))
        broadcast(.share(mouse: cfg.share.mouse, kbd: cfg.share.keyboard, rev: cfg.share.rev), requireCaps: KMProto.capShare)
        if !cfg.canvas.nodes.isEmpty {
            broadcast(.canvas(rev: cfg.canvas.rev, nodes: cfg.canvas.nodes), requireCaps: KMProto.capMulti)
        }
        // Send legacy Layout to non-CAP_MULTI peers
        lock.lock()
        let legacyPeers = sessions.values.filter { ($0.caps & KMProto.capMulti) == 0 }
        lock.unlock()
        for s in legacyPeers {
            s.enqueue(.layout(side: cfg.layout.side, offset: cfg.layout.offset, scale: cfg.layout.scale, rev: cfg.layout.rev))
        }
    }

    public func broadcastGossipPeers() {
        struct GossipSnap {
            let sess: ActiveSession
            let nodeId: String
            let name: String
            let peerIP: String
            let listenPort: UInt16
            let lanIps: [String]
        }
        lock.lock()
        let multiPeers: [GossipSnap] = sessions.values.compactMap { s in
            guard (s.caps & KMProto.capMulti) != 0 && !s.nodeId.hasPrefix("legacy:") else { return nil }
            return GossipSnap(
                sess: s,
                nodeId: s.nodeId,
                name: s.name,
                peerIP: s.peerIP,
                listenPort: s.listenPort,
                lanIps: s.lanIps
            )
        }
        lock.unlock()
        guard multiPeers.count >= 2 else { return }
        for target in multiPeers {
            var list: [PeerGossip] = []
            for other in multiPeers where other.nodeId != target.nodeId {
                var addrs: [String] = ["\(other.peerIP):\(other.listenPort)"]
                for ip in other.lanIps {
                    let a = "\(ip):\(other.listenPort)"
                    if !addrs.contains(a) { addrs.append(a) }
                }
                list.append(PeerGossip(nodeId: other.nodeId, name: other.name, addrs: addrs))
            }
            target.sess.enqueue(.peers(peers: list))
        }
    }

    public func wakeDialer() {
        dialWakeCond.lock()
        dialWakeFlag = true
        dialWakeCond.broadcast()
        dialWakeCond.unlock()
    }

    private func isRunning() -> Bool {
        lock.lock()
        defer { lock.unlock() }
        return running
    }

    private func makeHello(cfg: KMConfig) -> Msg {
        let (desk, dpis) = delegate?.localDeskAndDPIs() ?? (Desk(), [])
        let (hiddenMonitors, hiddenDpis) = delegate?.localHiddenMonitorsAndDPIs() ?? ([], [])
        let (orientations, hiddenOrientations) = delegate?.localOrientations() ?? ([], [])
        lock.lock()
        let uport = udpBoundPort != 0 ? udpBoundPort : cfg.port
        lock.unlock()
        return .hello(
            ver: KMProto.protoVersion,
            name: cfg.name,
            monitors: desk.monitors,
            udpPort: uport,
            id: instanceId,
            dpis: dpis,
            caps: KMProto.caps,
            num: cfg.num,
            app: KMProto.appVersion,
            nodeId: cfg.nodeId,
            listenPort: cfg.port,
            lanIps: localIPv4Addresses(),
            hiddenMonitors: hiddenMonitors,
            hiddenDpis: hiddenDpis,
            orientations: orientations,
            hiddenOrientations: hiddenOrientations
        )
    }

    private func bindUdp(port: UInt16) {
        let fd = Darwin.socket(AF_INET, SOCK_DGRAM, 0)
        guard fd >= 0 else { return }
        var one: Int32 = 1
        _ = setsockopt(fd, SOL_SOCKET, SO_REUSEADDR, &one, socklen_t(MemoryLayout<Int32>.size))
        var rcvBuf: Int32 = 256 * 1024
        _ = setsockopt(fd, SOL_SOCKET, SO_RCVBUF, &rcvBuf, socklen_t(MemoryLayout<Int32>.size))
        var addr = sockaddr_in()
        addr.sin_len = UInt8(MemoryLayout<sockaddr_in>.size)
        addr.sin_family = sa_family_t(AF_INET)
        addr.sin_port = port.bigEndian
        addr.sin_addr = in_addr(s_addr: INADDR_ANY.bigEndian)
        let rc = withUnsafePointer(to: &addr) { ptr in
            ptr.withMemoryRebound(to: sockaddr.self, capacity: 1) { sa in
                Darwin.bind(fd, sa, socklen_t(MemoryLayout<sockaddr_in>.size))
            }
        }
        if rc == 0 {
            lock.lock()
            let old = udpFD
            udpFD = fd
            udpBoundPort = port
            lock.unlock()
            if old >= 0 { Darwin.close(old) }
            kmlog("UDP 端口 \(port) 绑定成功")
        } else {
            let err = String(cString: strerror(errno))
            Darwin.close(fd)
            kmlog("UDP 端口 \(port) 绑定失败：\(err)（鼠标移动将回落到 TCP）")
        }
    }

    // MARK: - Threads

    private func runListener() {
        while isRunning() {
            let port = delegate?.currentConfig().port ?? KMConfig.defaultPort
            let fd = Darwin.socket(AF_INET, SOCK_STREAM, 0)
            guard fd >= 0 else {
                Thread.sleep(forTimeInterval: 2.0)
                continue
            }
            var one: Int32 = 1
            _ = setsockopt(fd, SOL_SOCKET, SO_REUSEADDR, &one, socklen_t(MemoryLayout<Int32>.size))
            var addr = sockaddr_in()
            addr.sin_len = UInt8(MemoryLayout<sockaddr_in>.size)
            addr.sin_family = sa_family_t(AF_INET)
            addr.sin_port = port.bigEndian
            addr.sin_addr = in_addr(s_addr: INADDR_ANY.bigEndian)
            let bindRc = withUnsafePointer(to: &addr) { ptr in
                ptr.withMemoryRebound(to: sockaddr.self, capacity: 1) { sa in
                    Darwin.bind(fd, sa, socklen_t(MemoryLayout<sockaddr_in>.size))
                }
            }
            guard bindRc == 0, Darwin.listen(fd, 16) == 0 else {
                let msg = "TCP 端口 \(port) 监听失败：\(String(cString: strerror(errno)))"
                kmlog(msg)
                delegate?.netDidError(addr: "", message: msg)
                Darwin.close(fd)
                Thread.sleep(forTimeInterval: 5.0)
                continue
            }

            lock.lock()
            listenerFD = fd
            boundListenerPort = port
            lock.unlock()
            kmlog("TCP 监听端口 \(port)")

            while isRunning() {
                var peerAddr = sockaddr_in()
                var addrLen = socklen_t(MemoryLayout<sockaddr_in>.size)
                let clientFD = withUnsafeMutablePointer(to: &peerAddr) { ptr in
                    ptr.withMemoryRebound(to: sockaddr.self, capacity: 1) { sa in
                        Darwin.accept(fd, sa, &addrLen)
                    }
                }
                if clientFD < 0 {
                    if !isRunning() { break }
                    if errno == EINTR { continue }
                    lock.lock()
                    let closedByRebind = (listenerFD != fd)
                    lock.unlock()
                    if closedByRebind { break }
                    Thread.sleep(forTimeInterval: 0.1)
                    continue
                }
                let pAddr = peerAddr
                spawnThread(name: "kmlink-inbound") { [weak self] in
                    self?.handleConnection(fd: clientFD, peerAddr: pAddr, dialedAddr: nil, dialedSource: "inbound")
                }
            }
            lock.lock()
            if listenerFD == fd {
                listenerFD = -1
                boundListenerPort = 0
                lock.unlock()
                Darwin.close(fd)
            } else {
                lock.unlock()
            }
        }
    }

    private func runDialer() {
        while isRunning() {
            let jitter = Double.random(in: 0...0.4)
            dialWakeCond.lock()
            if !dialWakeFlag {
                _ = dialWakeCond.wait(until: Date().addingTimeInterval(1.8 + jitter))
            }
            dialWakeFlag = false
            dialWakeCond.unlock()
            if !isRunning() { break }

            guard let cfg = delegate?.currentConfig() else { continue }
            guard cfg.keyBytes != nil else {
                if !cfg.peers.isEmpty || !cfg.peer.isEmpty {
                    delegate?.netDidError(addr: "", message: "密钥无效（需要 64 位十六进制）")
                }
                continue
            }

            let now = Date()

            // 1) Configured peers (dial every 2s if unconnected)
            let configuredList: [PeerCfg] = cfg.peers.isEmpty && !cfg.peer.isEmpty
                ? [PeerCfg(addr: cfg.peer)]
                : cfg.peers

            for p in configuredList {
                let addrStr = p.addr.trimmingCharacters(in: .whitespacesAndNewlines)
                if addrStr.isEmpty { continue }
                if isSelfBlocked(peer: addrStr) { continue }
                if isPeerConnected(nodeId: p.nodeId, addrStr: addrStr, defaultPort: cfg.port) { continue }

                let key = "cfg:\(addrStr)"
                lock.lock()
                let canDial = !dialingKeys.contains(key) && sessions.count < KMProto.maxPeers
                    && (cfgDialNextAt[addrStr].map { now >= $0 } ?? true)
                if canDial {
                    dialingKeys.insert(key)
                    cfgDialNextAt[addrStr] = now.addingTimeInterval(2.0)
                }
                lock.unlock()

                if canDial {
                    let defaultPort = cfg.port
                    spawnThread(name: "kmlink-dial") { [weak self] in
                        defer { self?.finishDialKey(key) }
                        self?.dialAddress(addrStr: addrStr, defaultPort: defaultPort, source: "configured")
                    }
                }
            }

            // 2) Gossip-discovered peers (tie-break + exponential backoff 2s..30s)
            var dueGossip: [(nodeId: String, addrs: [String])] = []
            lock.lock()
            let curCount = sessions.count
            if curCount < KMProto.maxPeers {
                for (nid, entry) in gossipPeers {
                    if nid == cfg.nodeId || sessions[nid] != nil { continue }
                    let key = "gossip:\(nid)"
                    if dialingKeys.contains(key) { continue }
                    if now >= entry.nextTryAt {
                        dialingKeys.insert(key)
                        dueGossip.append((nid, entry.addrs))
                    }
                }
            }
            lock.unlock()

            for item in dueGossip {
                let key = "gossip:\(item.nodeId)"
                let defaultPort = cfg.port
                spawnThread(name: "kmlink-dial-gossip") { [weak self] in
                    defer { self?.finishDialKey(key) }
                    self?.dialGossipPeer(nodeId: item.nodeId, addrs: item.addrs, defaultPort: defaultPort)
                }
            }
        }
    }

    private func finishDialKey(_ key: String) {
        lock.lock()
        dialingKeys.remove(key)
        lock.unlock()
    }

    private func isPeerConnected(nodeId: String, addrStr: String, defaultPort: UInt16) -> Bool {
        let resolved = PosixNet.resolveIPv4(peer: addrStr, defaultPort: defaultPort)
        lock.lock()
        defer { lock.unlock() }
        if !nodeId.isEmpty && sessions[nodeId] != nil {
            return true
        }
        if let sa = resolved {
            let ip = PosixNet.ipString(sa.sin_addr)
            let port = UInt16(bigEndian: sa.sin_port)
            for s in sessions.values {
                if s.peerIP == ip && (s.listenPort == port || s.peerPort == port) {
                    return true
                }
            }
        }
        return false
    }

    private func dialAddress(addrStr: String, defaultPort: UInt16, source: String) {
        guard let resolved = PosixNet.resolveIPv4(peer: addrStr, defaultPort: defaultPort) else {
            delegate?.netDidError(addr: addrStr, message: "无法解析对方地址：\(addrStr)")
            return
        }
        guard let fd = PosixNet.connectTimeout(addr: resolved, timeoutMs: Self.dialTimeoutMs) else {
            let ipStr = PosixNet.ipString(resolved.sin_addr)
            let port = UInt16(bigEndian: resolved.sin_port)
            delegate?.netDidError(addr: addrStr, message: "连接 \(ipStr):\(port) 失败")
            return
        }
        handleConnection(fd: fd, peerAddr: resolved, dialedAddr: addrStr, dialedSource: source)
    }

    private func dialGossipPeer(nodeId: String, addrs: [String], defaultPort: UInt16) {
        var connectedFD: (fd: Int32, sa: sockaddr_in, addr: String)?
        for addrStr in addrs {
            if !isRunning() { return }
            if isSelfBlocked(peer: addrStr) { continue }
            guard let sa = PosixNet.resolveIPv4(peer: addrStr, defaultPort: defaultPort) else { continue }
            if let fd = PosixNet.connectTimeout(addr: sa, timeoutMs: Self.dialTimeoutMs) {
                connectedFD = (fd, sa, addrStr)
                break
            }
        }
        if let hit = connectedFD {
            lock.lock()
            if var e = gossipPeers[nodeId] {
                e.backoffSec = 2.0
                e.nextTryAt = Date().addingTimeInterval(2.0)
                gossipPeers[nodeId] = e
            }
            lock.unlock()
            handleConnection(fd: hit.fd, peerAddr: hit.sa, dialedAddr: hit.addr, dialedSource: "discovered")
        } else {
            lock.lock()
            if var e = gossipPeers[nodeId] {
                let nextBackoff = min(max(e.backoffSec * 2.0, 2.0), 30.0)
                e.backoffSec = nextBackoff
                e.nextTryAt = Date().addingTimeInterval(nextBackoff)
                gossipPeers[nodeId] = e
            }
            lock.unlock()
        }
    }

    private func runUdp() {
        var buf = [UInt8](repeating: 0, count: 2048)
        while isRunning() {
            lock.lock()
            let fd = udpFD
            lock.unlock()
            if fd < 0 {
                Thread.sleep(forTimeInterval: 2.0)
                if let port = delegate?.currentConfig().port {
                    bindUdp(port: port)
                }
                continue
            }

            var src = sockaddr_in()
            var srcLen = socklen_t(MemoryLayout<sockaddr_in>.size)
            let n = withUnsafeMutablePointer(to: &src) { ptr in
                ptr.withMemoryRebound(to: sockaddr.self, capacity: 1) { sa in
                    Darwin.recvfrom(fd, &buf, buf.count, 0, sa, &srcLen)
                }
            }
            if n <= 0 {
                if !isRunning() { break }
                if errno == EINTR || errno == EAGAIN { continue }
                Thread.sleep(forTimeInterval: 0.02)
                continue
            }
            let isAudio = n >= 8 && (buf[7] & 0x80) != 0
            let okLen = isAudio ? (n >= Self.audioMinPkt && n <= Self.audioMaxPkt) : (n >= Self.udpMinPkt && n <= Self.udpMaxPkt)
            if !okLen { continue }

            lock.lock()
            let allSessions = Array(sessions.values)
            lock.unlock()
            guard !allSessions.isEmpty else { continue }

            // Demux: prefer sessions matching source IPv4, fallback scan remaining <=8 sessions (NAT/multi-NIC/localhost)
            let srcIP = src.sin_addr.s_addr
            var candidates: [ActiveSession] = []
            candidates.reserveCapacity(allSessions.count)
            for s in allSessions where s.peerIPv4.s_addr == srcIP {
                candidates.append(s)
            }
            for s in allSessions where s.peerIPv4.s_addr != srcIP {
                candidates.append(s)
            }

            autoreleasepool {
                let pkt = Data(buf[0..<n])
                if isAudio {
                    let arriveUs = UInt32(truncatingIfNeeded: SmoothClock.nowUs())
                    for sess in candidates {
                        sess.audioRxLock.lock()
                        let plain = sess.audioOpener.open(pkt)
                        sess.audioRxLock.unlock()
                        if let plain {
                            sess.heardUdp(from: src)
                            delegate?.netDidReceiveAudioPacket(nodeId: sess.nodeId, sid: sess.id, plain: plain, arriveUs: arriveUs)
                            return
                        }
                    }
                    return
                }

                for sess in candidates {
                    sess.udpLock.lock()
                    let plain = sess.udpOpener.open(pkt)
                    sess.udpLock.unlock()
                    if let plain {
                        sess.heardUdp(from: src)
                        if case let .move(epoch, seq, x, y, t) = UdpMsg.decode(plain) {
                            delegate?.netDidReceiveMove(nodeId: sess.nodeId, sid: sess.id, epoch: epoch, seq: seq, x: x, y: y, t: t)
                        }
                        return
                    }
                }
            }
        }
    }

    private func runOut() {
        var nextTick = Date().addingTimeInterval(1.0)
        while isRunning() {
            let now = Date()
            var wake = nextTick
            moveCond.lock()
            if pendingMove != nil {
                let target = (lastMoveSentAt ?? now).addingTimeInterval(Self.moveGapSec)
                if target < wake { wake = target }
            } else if let lm = lastMoveInfo, !lm.repaired {
                let target = lm.at.addingTimeInterval(Self.repairAfterSec)
                if target < wake { wake = target }
            }
            if wake > now {
                _ = moveCond.wait(until: wake)
            }
            let pending = pendingMove
            moveCond.unlock()
            if !isRunning() { break }

            let curNow = Date()
            let isTick = curNow >= nextTick
            lock.lock()
            let allSessions = Array(sessions.values)
            let sessionMap = sessions
            let ufd = udpFD
            lock.unlock()

            // Dispatch latest targeted mouse move / repair
            var toSend: (sess: ActiveSession, msg: UdpMsg)?
            moveCond.lock()
            if let lm = lastMoveInfo {
                let targetSess = sessionMap[lm.nodeId]
                if targetSess == nil || targetSess?.id != lm.sid || curNow.timeIntervalSince(lm.at) >= Self.repairForSec {
                    lastMoveInfo = nil
                }
            }
            if let p = pending {
                if let targetSess = sessionMap[p.nodeId] {
                    if lastMoveSentAt == nil || curNow.timeIntervalSince(lastMoveSentAt!) >= Self.moveGapSec {
                        pendingMove = nil
                        lastMoveSentAt = curNow
                        lastMoveInfo = (p.nodeId, targetSess.id, p.msg, curNow, false)
                        toSend = (targetSess, p.msg)
                    }
                } else {
                    pendingMove = nil
                }
            } else if var lm = lastMoveInfo, let targetSess = sessionMap[lm.nodeId], targetSess.id == lm.sid {
                let age = curNow.timeIntervalSince(lm.at)
                if age < Self.repairForSec && ((!lm.repaired && age >= Self.repairAfterSec) || isTick) {
                    lm.repaired = true
                    lastMoveInfo = lm
                    lastMoveSentAt = curNow
                    toSend = (targetSess, lm.msg)
                }
            }
            moveCond.unlock()

            if let sendItem = toSend {
                sendMovePacket(sess: sendItem.sess, udpFD: ufd, msg: sendItem.msg)
            }

            for sess in allSessions {
                checkStale(sess: sess, now: curNow)
            }

            if isTick {
                nextTick = curNow.addingTimeInterval(1.0)
                let curCfg = delegate?.currentConfig()
                let curGlobalSig = curCfg.map { GlobalNetSig($0) }
                for sess in allSessions {
                    if let sig = curGlobalSig, sig != sess.globalSig {
                        endSession(sess, reason: "配置已更改，重新连接")
                    } else {
                        sess.enqueue(.ping(t: KMConfig.nowMs()))
                        sess.sendUdp(fd: ufd, msg: .hi)
                    }
                }
            }
        }
    }

    private func sendMovePacket(sess: ActiveSession, udpFD: Int32, msg: UdpMsg) {
        guard case let .move(epoch, seq, x, y, _) = msg else { return }
        let udpBound = udpFD >= 0
        let udpLive = sess.isUdpLive()
        if udpBound {
            sess.sendUdp(fd: udpFD, msg: msg)
        }
        if !(udpBound && udpLive) {
            sess.enqueueMoveFallback(.move(epoch: epoch, seq: seq, x: x, y: y))
        }
    }

    private func checkStale(sess: ActiveSession, now: Date) {
        sess.rxClockLock.lock()
        let idle = now.timeIntervalSince(sess.lastRxAt)
        var fireStale = false
        var fireHome = false
        if !sess.staled && idle >= Self.staleAfterSec {
            sess.staled = true
            fireStale = true
        }
        if !sess.homed && idle >= Self.goHomeAfterSec {
            sess.homed = true
            fireHome = true
        }
        sess.rxClockLock.unlock()

        if fireStale {
            delegate?.netDidStale(nodeId: sess.nodeId, sid: sess.id)
        }
        if fireHome {
            delegate?.netDidGoHome(nodeId: sess.nodeId, sid: sess.id)
        }
    }

    // MARK: - Handshake & Session Reader

    private func handleConnection(fd: Int32, peerAddr: sockaddr_in, dialedAddr: String?, dialedSource: String) {
        var ownsFD = true
        defer { if ownsFD { Darwin.close(fd) } }

        guard let cfg = delegate?.currentConfig(), let psk = cfg.keyBytes else {
            return
        }
        let isClient = dialedAddr != nil
        let peerIP = PosixNet.ipString(peerAddr.sin_addr)
        let peerPort = UInt16(bigEndian: peerAddr.sin_port)
        let errAddr = dialedAddr ?? peerIP

        PosixNet.configureTcpSocket(fd: fd, sndBuf: 64 * 1024, timeoutSec: Int(Self.handshakeTimeoutSec))

        // Step 1: KML2 Plaintext Handshake
        let eph = KMCrypto.Ephemeral()
        let myNonce = KMCrypto.random32()
        var hsOut = Data(capacity: 68)
        hsOut.append(KMProto.magic)
        hsOut.append(myNonce)
        hsOut.append(eph.publicKeyBytes)

        let nonceC: Data
        let nonceS: Data
        let peerPubKey: Data

        if isClient {
            rememberSentNonce(myNonce)
            guard PosixNet.writeAll(fd: fd, data: hsOut) else {
                delegate?.netDidError(addr: errAddr, message: "发送握手失败（\(peerIP)）")
                return
            }
            guard let hsIn = PosixNet.readExact(fd: fd, count: 68) else {
                if checkNonceHit(myNonce), let dp = dialedAddr {
                    markSelfBlocked(peer: dp)
                } else {
                    delegate?.netDidError(addr: errAddr, message: "与 \(peerIP) 握手失败：连接断开")
                }
                return
            }
            let magic = hsIn.prefix(4)
            if magic == KMProto.magicV1 {
                delegate?.netDidError(addr: errAddr, message: "对方版本太旧，请升级对方 kmlink")
                return
            }
            guard magic == KMProto.magic else {
                delegate?.netDidError(addr: errAddr, message: "握手魔数不匹配")
                return
            }
            nonceC = myNonce
            nonceS = Data(hsIn[4..<36])
            peerPubKey = Data(hsIn[36..<68])
        } else {
            guard let magic = PosixNet.readExact(fd: fd, count: 4) else { return }
            if magic == KMProto.fileMagic {
                if delegate?.netDidAcceptFileSocket(fd: fd) == true {
                    ownsFD = false
                }
                return
            }
            if magic == KMProto.magicV1 {
                delegate?.netDidError(addr: errAddr, message: "对方版本太旧，请升级对方 kmlink")
                return
            }
            guard magic == KMProto.magic else { return }
            guard let rest = PosixNet.readExact(fd: fd, count: 64) else { return }
            let nc = Data(rest[0..<32])
            if checkReflectedNonce(nc) {
                kmlog("拒绝自连握手（\(peerIP)）")
                return
            }
            guard PosixNet.writeAll(fd: fd, data: hsOut) else { return }
            nonceC = nc
            nonceS = myNonce
            peerPubKey = Data(rest[32..<64])
        }

        guard let dh = eph.agree(peerPublicKeyBytes: peerPubKey) else {
            delegate?.netDidError(addr: errAddr, message: "对方 X25519 临时公钥无效")
            return
        }

        let keys = KMCrypto.derive(psk: psk, dh: dh, nonceC: nonceC, nonceS: nonceS)
        var tx = Sealer(keyBytes: isClient ? keys.c2s : keys.s2c)
        var rx = Opener(keyBytes: isClient ? keys.s2c : keys.c2s)
        let utx = UdpSealer(keyBytes: isClient ? keys.udpC2S : keys.udpS2C)
        let urx = UdpOpener(keyBytes: isClient ? keys.udpS2C : keys.udpC2S)
        let atx = AudioSealer(keyBytes: isClient ? keys.audioC2S : keys.audioS2C)
        let arx = AudioOpener(keyBytes: isClient ? keys.audioS2C : keys.audioC2S)

        func sendInitialFrames() -> Bool {
            // Do not send legacy Layout before inspecting peerCaps (prevents clobbering 3-PC Canvas on CAP_MULTI peers).
            let msgs: [Msg] = [
                makeHello(cfg: cfg),
                .share(mouse: cfg.share.mouse, kbd: cfg.share.keyboard, rev: cfg.share.rev),
            ]
            for m in msgs {
                guard let ct = tx.seal(FrameCodec.encodeMsg(m)) else { return false }
                var frame = Data(capacity: 4 + ct.count)
                appendLE(&frame, UInt32(ct.count))
                frame.append(ct)
                if !PosixNet.writeAll(fd: fd, data: frame) { return false }
            }
            return true
        }

        func sendSingleFrame(_ m: Msg) -> Bool {
            guard let ct = tx.seal(FrameCodec.encodeMsg(m)) else { return false }
            var frame = Data(capacity: 4 + ct.count)
            appendLE(&frame, UInt32(ct.count))
            frame.append(ct)
            return PosixNet.writeAll(fd: fd, data: frame)
        }

        if isClient {
            if !sendInitialFrames() {
                delegate?.netDidError(addr: errAddr, message: "发送 Hello 失败")
                return
            }
        }

        // Read and authenticate first frame (Hello)
        guard let firstPlain = readEncryptedFrame(fd: fd, opener: &rx, maxLen: Self.maxFirstFrame) else {
            delegate?.netDidError(addr: errAddr, message: "认证失败：配对密钥不一致或连接中断")
            return
        }
        guard case let .msg(firstMsg) = FrameCodec.decode(firstPlain),
              case let .hello(ver, rawName, _, udpPort, peerId, _, peerCaps, _, _, rawNodeId, rawListenPort, rawLanIps, _, _, _, _) = firstMsg else {
            kmlog("首帧不是 Hello，断开")
            return
        }
        guard ver == KMProto.protoVersion else {
            delegate?.netDidError(addr: errAddr, message: "对方协议版本 \(ver) 与本机 \(KMProto.protoVersion) 不兼容")
            return
        }
        if peerId == instanceId {
            if let dp = dialedAddr { markSelfBlocked(peer: dp) }
            delegate?.netDidError(addr: errAddr, message: "对方地址指向本机")
            return
        }

        let trimmedNodeId = rawNodeId.trimmingCharacters(in: .whitespacesAndNewlines)
        // Cloned-config auto-heal (#6): same persistent node_id from another instance.
        // If we are the server, send our Hello first so the smaller-instanceId client detects the conflict and heals.
        if !trimmedNodeId.isEmpty && trimmedNodeId == cfg.nodeId && peerId != instanceId {
            kmlog("检测到相同 node_id（\(trimmedNodeId)）来自 \(peerIP)，自动修复节点 ID")
            if !isClient {
                _ = sendSingleFrame(makeHello(cfg: cfg))
            }
            if instanceId < peerId {
                delegate?.netDidDetectDuplicateNodeId(peerIP: peerIP)
            }
            return
        }

        if !isClient {
            if !sendInitialFrames() {
                kmlog("回复 Hello 失败")
                return
            }
        }

        PosixNet.setTimeouts(fd: fd, readSec: Self.readTimeoutSec, writeSec: Self.writeTimeoutSec)

        let peerNodeId = trimmedNodeId.isEmpty ? "legacy:\(peerIP)" : KMProto.sanitizeName(trimmedNodeId)
        let peerListenPort: UInt16 = rawListenPort > 0 ? rawListenPort : (isClient ? peerPort : cfg.port)
        let cleanName = KMProto.sanitizeName(rawName)
        let latestCfg = delegate?.currentConfig() ?? cfg
        let resolvedSource = resolveSource(dialedSource: dialedSource, peerNodeId: peerNodeId, peerIP: peerIP, cfg: latestCfg)
        if resolvedSource != "configured" && latestCfg.isPeerBlocked(nodeId: peerNodeId, addr: peerIP) {
            kmlog("拒绝已手动断开的对端自动重连：\(cleanName) (\(peerIP), id=\(peerNodeId))")
            return
        }

        lock.lock()
        let sid = nextSessionId
        nextSessionId += 1
        lock.unlock()

        let sess = ActiveSession(
            id: sid,
            nodeId: peerNodeId,
            name: cleanName,
            caps: peerCaps,
            listenPort: peerListenPort,
            lanIps: rawLanIps,
            nonceC: nonceC,
            peerIP: peerIP,
            peerIPv4: peerAddr.sin_addr,
            peerPort: peerPort,
            peerId: peerId,
            isClient: isClient,
            viaUsb: false,
            source: resolvedSource,
            fileTicket: keys.fileTicket,
            globalSig: GlobalNetSig(cfg),
            fd: fd,
            sealer: tx,
            udpSealer: utx,
            udpOpener: urx,
            audioSealer: atx,
            audioOpener: arx,
            udpPort: udpPort
        )

        if let rejectReason = installSession(sess) {
            kmlog("与 \(peerIP) 的新连接被让位：\(rejectReason)")
            sess.closeSocket()
            return
        }

        // Start per-session writer thread; ensure we wait for it to stop before closing `fd`.
        sess.startWriter { [weak self] failedSess in
            kmlog("TCP 发送失败（\(failedSess.peerIP)），断开会话")
            self?.endSession(failedSess, reason: "发送失败")
        }
        defer {
            sess.closeSocket()
            sess.waitWriterStopped()
        }

        kmlog("已连接 \(cleanName) (\(peerIP):\(peerPort), id=\(peerNodeId), \(isClient ? "主动" : "被动"))")

        var clipRx = IncomingClipState()
        var clipSeen = currentClipGen()
        handleMessage(sess: sess, msg: firstMsg, clipRx: &clipRx)

        // Exchange multi-PC peer gossip right after Hello; send legacy Layout only to non-CAP_MULTI peers
        if (peerCaps & KMProto.capPeerPause) != 0 {
            sess.enqueue(.peerPause(paused: latestCfg.isPeerPaused(peerNodeId), rev: latestCfg.peerPauseRev(peerNodeId)))
        }
        if (peerCaps & KMProto.capMulti) != 0 {
            broadcastGossipPeers()
        } else {
            sess.enqueue(.layout(side: latestCfg.layout.side, offset: latestCfg.layout.offset, scale: latestCfg.layout.scale, rev: latestCfg.layout.rev))
        }

        var disconnectReason = "连接关闭"
        while isRunning() {
            let keepGoing = autoreleasepool { () -> Bool in
                guard let plain = readEncryptedFrame(fd: fd, opener: &rx, maxLen: Self.maxFrame) else {
                    disconnectReason = "连接断开或超过 6 秒无数据"
                    return false
                }
                if !isCurrent(sess) {
                    disconnectReason = "已被新连接替换"
                    return false
                }
                sess.rxClockLock.lock()
                sess.lastRxAt = Date()
                sess.staled = false
                sess.homed = false
                sess.rxClockLock.unlock()

                let g = currentClipGen()
                if g != clipSeen {
                    clipSeen = g
                    clipRx.reset()
                }

                switch FrameCodec.decode(plain) {
                case let .msg(m):
                    handleMessage(sess: sess, msg: m, clipRx: &clipRx)
                case let .chunk(id, offset, data):
                    if !clipRx.feed(id: id, offset: offset, data: data) {
                        sess.enqueue(.clipForget)
                    }
                case let .end(id, total):
                    let hadStream = clipRx.isActive(id: id)
                    if let finished = clipRx.finish(id: id, total: total) {
                        if finished.format == KMProto.cfUnicodeText {
                            let text = DibCodec.decodeUTF16LEUntilNul(finished.raw)
                            if !text.isEmpty {
                                delegate?.netDidReceiveClipText(fromNodeId: sess.nodeId, text: text)
                            }
                        } else {
                            delegate?.netDidReceiveClipImage(fromNodeId: sess.nodeId, dib: finished.raw, format: finished.format)
                        }
                    } else if hadStream, delegate?.currentConfig().isPeerPaused(sess.nodeId) != true {
                        sess.enqueue(.clipForget)
                    }
                case let .abort(id):
                    clipRx.abort(id: id)
                case nil:
                    kmlog("忽略无法解析的帧（\(plain.count) 字节）")
                }

                if clipRx.expireIfStalled() {
                    sess.enqueue(.clipForget)
                }
                return true
            }
            if !keepGoing { break }
        }

        endSession(sess, reason: disconnectReason)
    }

    private func resolveSource(dialedSource: String, peerNodeId: String, peerIP: String, cfg: KMConfig) -> String {
        for p in cfg.peers {
            if !p.nodeId.isEmpty && p.nodeId == peerNodeId { return "configured" }
            let host = p.addr.split(separator: ":").first.map(String.init) ?? p.addr
            if host == peerIP { return "configured" }
        }
        return dialedSource
    }

    private func installSession(_ newSess: ActiveSession) -> String? {
        var oldToClose: ActiveSession?
        lock.lock()
        if let old = sessions[newSess.nodeId] {
            if old.peerId != 0 && newSess.peerId != 0 && old.peerId == newSess.peerId {
                // Same process (simultaneous dial/accept): deterministic nonce_c tie-break
                let oldAge = Date().timeIntervalSince(old.started)
                if oldAge < Self.tieWindowSec && !old.nonceC.lexicographicallyPrecedes(newSess.nonceC) && old.nonceC != newSess.nonceC {
                    lock.unlock()
                    return "让位给已有连接"
                }
            } else if old.peerId != 0 && newSess.peerId != 0 && old.peerId != newSess.peerId {
                // Different process claiming same node_id
                old.rxClockLock.lock()
                let oldIdle = Date().timeIntervalSince(old.lastRxAt)
                old.rxClockLock.unlock()
                if old.peerIP != newSess.peerIP && oldIdle < Self.aliveWindowSec {
                    lock.unlock()
                    return "重复节点 ID 冲突（\(old.peerIP)）"
                }
            }
            sidToNodeId.removeValue(forKey: old.id)
            oldToClose = old
        } else if sessions.count >= KMProto.maxPeers {
            lock.unlock()
            return "已达最大连接数（\(KMProto.maxPeers) 台）"
        }

        sessions[newSess.nodeId] = newSess
        sidToNodeId[newSess.id] = newSess.nodeId
        lock.unlock()

        oldToClose?.closeSocket()
        return nil
    }

    private func endSession(_ sess: ActiveSession, reason: String) {
        sess.closeSocket()
        var wasActive = false
        var sessName = ""
        lock.lock()
        if sessions[sess.nodeId]?.id == sess.id {
            sessName = sess.name
            sessions.removeValue(forKey: sess.nodeId)
            sidToNodeId.removeValue(forKey: sess.id)
            wasActive = true
        }
        lock.unlock()

        guard wasActive else { return }
        kmlog("与 \(sessName) (\(sess.peerIP):\(sess.peerPort)) 断开：\(reason)")
        delegate?.netDidDisconnect(nodeId: sess.nodeId, sid: sess.id, reason: reason)
        broadcastGossipPeers()
        wakeDialer()
    }

    private func isCurrent(_ sess: ActiveSession) -> Bool {
        lock.lock()
        defer { lock.unlock() }
        return sessions[sess.nodeId]?.id == sess.id
    }

    private func currentClipGen() -> UInt64 {
        lock.lock()
        defer { lock.unlock() }
        return clipGen
    }

    private func handleMessage(sess: ActiveSession, msg: Msg, clipRx: inout IncomingClipState) {
        switch msg {
        case let .hello(_, rawName, rawMonitors, udpPort, peerId, rawDpis, caps, num, app, _, rawListenPort, rawLanIps, rawHiddenMons, rawHiddenDpis, rawOrients, rawHiddenOrients):
            let name = KMProto.sanitizeName(rawName)
            let (monitors, dpis, orientations) = KMProto.sanitizeDeskOrient(monitors: rawMonitors, dpis: rawDpis, orientations: rawOrients)
            let (hiddenMonitors, hiddenDpis, hiddenOrientations) = KMProto.sanitizeDeskOrient(monitors: rawHiddenMons, dpis: rawHiddenDpis, orientations: rawHiddenOrients)
            let desk = Desk(monitors: monitors)
            let listenPort: UInt16 = rawListenPort > 0 ? rawListenPort : sess.listenPort

            lock.lock()
            sess.name = name
            sess.caps = caps
            sess.listenPort = listenPort
            if !rawLanIps.isEmpty { sess.lanIps = rawLanIps }
            let peerCount = sessions.count
            lock.unlock()

            if let cfg = delegate?.currentConfig(), peerCount <= 1 {
                let resolved = KMConfig.resolveNum(mine: cfg.num, theirs: num, side: cfg.layout.side, myId: instanceId, peerId: peerId)
                if resolved != cfg.num {
                    delegate?.netDidResolveNum(resolved)
                }
            }
            sess.udpLock.lock()
            if !sess.udpLearned {
                var a = sockaddr_in()
                a.sin_len = UInt8(MemoryLayout<sockaddr_in>.size)
                a.sin_family = sa_family_t(AF_INET)
                a.sin_port = udpPort.bigEndian
                a.sin_addr = sess.peerIPv4
                sess.udpAddr = a
            }
            sess.udpLock.unlock()

            let info = PeerInfo(
                sid: sess.id,
                nodeId: sess.nodeId,
                name: name,
                addr: "\(sess.peerIP):\(sess.peerPort)",
                peerIP: sess.peerIP,
                peerPort: sess.peerPort,
                listenPort: listenPort,
                lanIps: rawLanIps,
                desk: desk,
                dpis: dpis,
                orientations: orientations,
                hiddenMonitors: hiddenMonitors,
                hiddenDpis: hiddenDpis,
                hiddenOrientations: hiddenOrientations,
                caps: caps,
                app: KMProto.sanitizeName(app),
                num: num,
                peerId: peerId,
                isClient: sess.isClient,
                viaUsb: sess.viaUsb,
                source: sess.source,
                fileTicket: sess.fileTicket
            )
            delegate?.netDidConnect(info)

        case let .peers(peerList):
            guard let cfg = delegate?.currentConfig() else { return }
            let now = Date()
            var addedNew = false
            lock.lock()
            for p in peerList {
                let nid = KMProto.sanitizeName(p.nodeId.trimmingCharacters(in: .whitespacesAndNewlines))
                if nid.isEmpty || nid == cfg.nodeId || p.addrs.isEmpty { continue }
                if p.addrs.contains(where: { cfg.isPeerBlocked(nodeId: nid, addr: $0) }) { continue }
                if var existing = gossipPeers[nid] {
                    existing.name = KMProto.sanitizeName(p.name)
                    for a in p.addrs where !existing.addrs.contains(a) {
                        existing.addrs.append(a)
                    }
                    gossipPeers[nid] = existing
                } else {
                    // Tie-break: lower nodeId dials immediately; higher nodeId waits 3s grace
                    let grace: TimeInterval = (cfg.nodeId < nid) ? 0.0 : 3.0
                    gossipPeers[nid] = GossipEntry(
                        nodeId: nid,
                        name: KMProto.sanitizeName(p.name),
                        addrs: p.addrs,
                        nextTryAt: now.addingTimeInterval(grace),
                        backoffSec: 2.0
                    )
                    addedNew = true
                }
            }
            lock.unlock()
            delegate?.netDidReceivePeers(fromNodeId: sess.nodeId, peers: peerList)
            if addedNew {
                wakeDialer()
            }

        case let .canvas(rev, rawNodes):
            let nowMs = KMConfig.nowMs()
            guard rev <= nowMs.saturatingAdding(Self.maxRevAheadMs) else { return }
            var cleanNodes: [String: NodePos] = [:]
            for (k, v) in rawNodes {
                let ck = KMProto.sanitizeName(k.trimmingCharacters(in: .whitespacesAndNewlines))
                guard !ck.isEmpty else { continue }
                cleanNodes[ck] = v.sanitized()
            }
            delegate?.netDidReceiveCanvas(fromNodeId: sess.nodeId, rev: rev, nodes: cleanNodes)

        case let .layout(side, offset, scale, rev):
            let nowMs = KMConfig.nowMs()
            guard rev <= nowMs.saturatingAdding(Self.maxRevAheadMs),
                  abs(Int64(offset)) <= Int64(KMProto.maxCoord),
                  scale.isFinite && scale > 0.0 && scale < 1000.0 else {
                return
            }
            let mine = Layout(side: side, offset: offset, scale: scale).mirrored()
            delegate?.netDidReceiveLayout(nodeId: sess.nodeId, layout: mine, rev: rev)

        case let .share(mouse, kbd, rev):
            let nowMs = KMConfig.nowMs()
            guard rev <= nowMs.saturatingAdding(Self.maxRevAheadMs) else { return }
            delegate?.netDidReceiveShare(fromNodeId: sess.nodeId, mouse: mouse, keyboard: kbd, rev: rev)

        case let .enter(epoch, x, y, prev):
            delegate?.netDidReceiveEnter(nodeId: sess.nodeId, sid: sess.id, epoch: epoch, x: x, y: y, prev: prev)
        case let .leave(epoch):
            delegate?.netDidReceiveLeave(nodeId: sess.nodeId, sid: sess.id, epoch: epoch)
        case let .move(epoch, seq, x, y):
            delegate?.netDidReceiveMove(nodeId: sess.nodeId, sid: sess.id, epoch: epoch, seq: seq, x: x, y: y, t: 0)
        case let .button(epoch, x, y, button, down):
            delegate?.netDidReceiveButton(nodeId: sess.nodeId, sid: sess.id, epoch: epoch, x: x, y: y, button: button, down: down)
        case let .wheel(epoch, x, y, delta, horizontal):
            delegate?.netDidReceiveWheel(nodeId: sess.nodeId, sid: sess.id, epoch: epoch, x: x, y: y, delta: delta, horizontal: horizontal)
        case let .key(epoch, scan, ext, vk, down):
            delegate?.netDidReceiveKey(nodeId: sess.nodeId, sid: sess.id, epoch: epoch, scan: scan, ext: ext, vk: vk, down: down)
        case let .yield(epoch):
            delegate?.netDidReceiveYield(nodeId: sess.nodeId, epoch: epoch)
        case let .active(epoch):
            delegate?.netDidReceiveActive(nodeId: sess.nodeId, epoch: epoch)
        case let .kbdEnter(epoch, prev):
            delegate?.netDidReceiveKbdEnter(nodeId: sess.nodeId, sid: sess.id, epoch: epoch, prev: prev)
        case let .kbdLeave(epoch):
            delegate?.netDidReceiveKbdLeave(nodeId: sess.nodeId, sid: sess.id, epoch: epoch)
        case let .audio(mode, rev):
            delegate?.netDidReceiveAudioMode(nodeId: sess.nodeId, sid: sess.id, peerId: sess.peerId, mode: mode, rev: rev)
        case let .audioRoute(target, rev):
            let nowMs = KMConfig.nowMs()
            guard rev <= nowMs.saturatingAdding(Self.maxRevAheadMs) else { return }
            delegate?.netDidReceiveAudioRoute(nodeId: sess.nodeId, sid: sess.id, target: target, rev: rev)
        case let .peerPause(paused, rev):
            let nowMs = KMConfig.nowMs()
            guard rev <= nowMs.saturatingAdding(Self.maxRevAheadMs) else { return }
            delegate?.netDidReceivePeerPause(fromNodeId: sess.nodeId, paused: paused, rev: rev)
        case let .audioAck(playing):
            delegate?.netDidReceiveAudioAck(nodeId: sess.nodeId, sid: sess.id, playing: playing)
        case let .clipFiles(mid, count, bytes, tops, dirs, top, digest):
            guard let cfg = delegate?.currentConfig() else { return }
            if cfg.isPeerPaused(sess.nodeId) { return }
            if cfg.clipboard.enabled && cfg.clipboard.files {
                let summary = FileSummary(mid: mid, count: count, bytes: bytes, tops: tops, dirs: dirs, top: KMProto.sanitizeName(top), digest: digest)
                delegate?.netDidReceiveClipFiles(fromNodeId: sess.nodeId, summary: summary)
            } else {
                sess.enqueue(.clipForget)
            }
        case .fileDial:
            delegate?.netDidReceiveFileDial(nodeId: sess.nodeId, sid: sess.id)
        case let .ping(t):
            sess.enqueue(.pong(t: t))
        case .pong:
            break
        case let .clipText(text):
            guard let cfg = delegate?.currentConfig() else { return }
            if cfg.isPeerPaused(sess.nodeId) { return }
            if cfg.clipboard.enabled,
               text.utf8.count <= Int(cfg.clipboard.maxTextKB) * 1024 {
                delegate?.netDidReceiveClipText(fromNodeId: sess.nodeId, text: text)
            } else {
                sess.enqueue(.clipForget)
            }
        case let .clipStart(id, format, rawLen):
            guard let cfg = delegate?.currentConfig() else {
                clipRx.reset()
                return
            }
            if cfg.isPeerPaused(sess.nodeId) {
                clipRx.reset()
                return
            }
            guard cfg.clipboard.enabled else {
                clipRx.reset()
                sess.enqueue(.clipForget)
                return
            }
            let maxBytes: Int
            if format == KMProto.cfUnicodeText {
                maxBytes = (Int(cfg.clipboard.maxTextKB) * 1024 + 1) * 2
            } else if cfg.clipboard.images && (format == KMProto.cfDIB || format == KMProto.cfDIBV5) {
                maxBytes = Int(cfg.clipboard.maxImageMB) * 1024 * 1024
            } else {
                clipRx.reset()
                sess.enqueue(.clipForget)
                return
            }
            if !clipRx.start(id: id, format: format, rawLen: Int(rawLen), maxBytes: maxBytes) {
                sess.enqueue(.clipForget)
            }
        case .clipForget:
            delegate?.netDidReceiveClipForget(fromNodeId: sess.nodeId)
        case let .rename(name):
            let clean = KMProto.sanitizeName(name.trimmingCharacters(in: .whitespacesAndNewlines))
            if !clean.isEmpty {
                delegate?.netDidReceiveRename(fromNodeId: sess.nodeId, name: clean)
            }
        case let .setMonitorHidden(key, hidden, restoreAll):
            delegate?.netDidReceiveSetMonitorHidden(fromNodeId: sess.nodeId, key: key, hidden: hidden, restoreAll: restoreAll)
        case .calibrate:
            delegate?.netDidReceiveCalibrate(fromNodeId: sess.nodeId, msg: msg)
        case let .calibrateLocal(axis):
            delegate?.netDidReceiveCalibrateLocal(fromNodeId: sess.nodeId, axis: axis)
        default:
            break
        }
    }

    private func readEncryptedFrame(fd: Int32, opener: inout Opener, maxLen: Int) -> Data? {
        guard let lenBytes = PosixNet.readExact(fd: fd, count: 4) else { return nil }
        let len = Int(readU32LE(lenBytes, at: 0))
        guard len >= 16 && len <= maxLen else { return nil }
        guard let ct = PosixNet.readExact(fd: fd, count: len) else { return nil }
        return opener.open(ct)
    }

    // MARK: - Self-Connection Tracking

    private func rememberSentNonce(_ nonce: Data) {
        lock.lock()
        let now = Date()
        sentNonces.removeAll { now.timeIntervalSince($0.at) >= 10.0 }
        if sentNonces.count >= 32 { sentNonces.removeFirst() }
        sentNonces.append((nonce, now, false))
        lock.unlock()
    }

    private func checkReflectedNonce(_ nonce: Data) -> Bool {
        lock.lock()
        defer { lock.unlock() }
        let now = Date()
        for i in sentNonces.indices {
            if sentNonces[i].nonce == nonce && now.timeIntervalSince(sentNonces[i].at) < 10.0 {
                sentNonces[i].hit = true
                return true
            }
        }
        return false
    }

    private func checkNonceHit(_ nonce: Data) -> Bool {
        lock.lock()
        defer { lock.unlock() }
        return sentNonces.contains { $0.nonce == nonce && $0.hit }
    }

    private func markSelfBlocked(peer: String) {
        lock.lock()
        selfBlockedPeers[peer] = Date().addingTimeInterval(60.0)
        lock.unlock()
        delegate?.netDidError(addr: peer, message: "对方地址指向本机")
    }

    private func isSelfBlocked(peer: String) -> Bool {
        lock.lock()
        defer { lock.unlock() }
        if let until = selfBlockedPeers[peer] {
            if Date() < until { return true }
            selfBlockedPeers.removeValue(forKey: peer)
        }
        return false
    }

    private func spawnThread(name: String, _ block: @escaping @Sendable () -> Void) {
        let t = Thread { block() }
        t.name = name
        t.start()
    }
}

/// Incoming compressed clipboard stream state.
private struct IncomingClipState {
    struct Active {
        let id: UInt32
        let format: UInt32
        let rawLen: Int
        var compressed: Data
        var lastAt: Date
        var maxCompressed: Int { rawLen + rawLen / 16 + 4096 }
    }

    private var cur: Active?

    mutating func reset() { cur = nil }

    func isActive(id: UInt32) -> Bool {
        cur?.id == id
    }

    mutating func start(id: UInt32, format: UInt32, rawLen: Int, maxBytes: Int) -> Bool {
        cur = nil
        guard rawLen > 0, rawLen <= maxBytes else { return false }
        if format == KMProto.cfUnicodeText && rawLen % 2 != 0 { return false }
        cur = Active(id: id, format: format, rawLen: rawLen, compressed: Data(), lastAt: Date())
        return true
    }

    mutating func feed(id: UInt32, offset: UInt32, data: Data) -> Bool {
        guard var a = cur, a.id == id else { return true }
        guard Int(offset) == a.compressed.count else {
            cur = nil
            return false
        }
        a.compressed.append(data)
        if a.compressed.count > a.maxCompressed {
            cur = nil
            return false
        }
        a.lastAt = Date()
        cur = a
        return true
    }

    mutating func finish(id: UInt32, total: UInt32) -> (format: UInt32, raw: Data)? {
        guard let a = cur, a.id == id else { return nil }
        cur = nil
        guard Int(total) == a.compressed.count else { return nil }
        guard let raw = RawDeflate.decompress(a.compressed, expectedLen: a.rawLen) else { return nil }
        if a.format != KMProto.cfUnicodeText && DibCodec.parseHeader(raw) == nil {
            return nil
        }
        return (a.format, raw)
    }

    mutating func abort(id: UInt32) {
        if cur?.id == id { cur = nil }
    }

    mutating func expireIfStalled() -> Bool {
        if let a = cur, Date().timeIntervalSince(a.lastAt) >= 30.0 {
            cur = nil
            return true
        }
        return false
    }
}

private extension UInt64 {
    func saturatingAdding(_ other: UInt64) -> UInt64 {
        let (r, ov) = addingReportingOverflow(other)
        return ov ? UInt64.max : r
    }
}

/// Low-level POSIX IPv4 socket helpers.
public enum PosixNet {
    public static func ipString(_ addr: in_addr) -> String {
        var a = addr
        var buf = [CChar](repeating: 0, count: Int(INET_ADDRSTRLEN))
        _ = inet_ntop(AF_INET, &a, &buf, socklen_t(buf.count))
        let bytes = buf.prefix { $0 != 0 }.map { UInt8(bitPattern: $0) }
        return String(decoding: bytes, as: UTF8.self)
    }

    public static func resolveIPv4(peer: String, defaultPort: UInt16) -> sockaddr_in? {
        let trimmed = peer.trimmingCharacters(in: .whitespacesAndNewlines)
        guard !trimmed.isEmpty else { return nil }
        let host: String
        let port: UInt16
        if let colon = trimmed.lastIndex(of: ":"), !trimmed[..<colon].contains(":") {
            host = String(trimmed[..<colon])
            guard let p = UInt16(trimmed[trimmed.index(after: colon)...]), p > 0 else { return nil }
            port = p
        } else {
            host = trimmed
            port = defaultPort
        }

        // Literal IPv4 fast path
        var ipv4 = in_addr()
        if inet_pton(AF_INET, host, &ipv4) == 1 {
            var sa = sockaddr_in()
            sa.sin_len = UInt8(MemoryLayout<sockaddr_in>.size)
            sa.sin_family = sa_family_t(AF_INET)
            sa.sin_port = port.bigEndian
            sa.sin_addr = ipv4
            return sa
        }

        var hints = addrinfo()
        hints.ai_family = AF_INET
        hints.ai_socktype = SOCK_STREAM
        var res: UnsafeMutablePointer<addrinfo>?
        let rc = getaddrinfo(host, String(port), &hints, &res)
        guard rc == 0, let head = res else { return nil }
        defer { freeaddrinfo(head) }

        var ptr: UnsafeMutablePointer<addrinfo>? = head
        while let cur = ptr {
            if cur.pointee.ai_family == AF_INET, let sa = cur.pointee.ai_addr {
                return sa.withMemoryRebound(to: sockaddr_in.self, capacity: 1) { $0.pointee }
            }
            ptr = cur.pointee.ai_next
        }
        return nil
    }

    public static func connectTimeout(addr: sockaddr_in, timeoutMs: Int32) -> Int32? {
        let fd = Darwin.socket(AF_INET, SOCK_STREAM, 0)
        guard fd >= 0 else { return nil }

        var one: Int32 = 1
        _ = setsockopt(fd, SOL_SOCKET, SO_NOSIGPIPE, &one, socklen_t(MemoryLayout<Int32>.size))

        let flags = fcntl(fd, F_GETFL, 0)
        _ = fcntl(fd, F_SETFL, flags | O_NONBLOCK)

        var sa = addr
        let rc = withUnsafePointer(to: &sa) { ptr in
            ptr.withMemoryRebound(to: sockaddr.self, capacity: 1) { p in
                Darwin.connect(fd, p, socklen_t(MemoryLayout<sockaddr_in>.size))
            }
        }
        if rc != 0 && errno != EINPROGRESS {
            Darwin.close(fd)
            return nil
        }
        if rc != 0 {
            var pfd = pollfd(fd: fd, events: Int16(POLLOUT), revents: 0)
            let prc = Darwin.poll(&pfd, 1, timeoutMs)
            guard prc > 0 else {
                Darwin.close(fd)
                return nil
            }
            var err: Int32 = 0
            var errLen = socklen_t(MemoryLayout<Int32>.size)
            _ = getsockopt(fd, SOL_SOCKET, SO_ERROR, &err, &errLen)
            guard err == 0 else {
                Darwin.close(fd)
                return nil
            }
        }

        _ = fcntl(fd, F_SETFL, flags & ~O_NONBLOCK)
        return fd
    }

    public static func configureTcpSocket(fd: Int32, sndBuf: Int32, timeoutSec: Int) {
        var one: Int32 = 1
        _ = setsockopt(fd, IPPROTO_TCP, TCP_NODELAY, &one, socklen_t(MemoryLayout<Int32>.size))
        _ = setsockopt(fd, SOL_SOCKET, SO_NOSIGPIPE, &one, socklen_t(MemoryLayout<Int32>.size))
        var sb = sndBuf
        _ = setsockopt(fd, SOL_SOCKET, SO_SNDBUF, &sb, socklen_t(MemoryLayout<Int32>.size))
        setTimeouts(fd: fd, readSec: timeoutSec, writeSec: timeoutSec)
    }

    public static func setTimeouts(fd: Int32, readSec: Int, writeSec: Int) {
        var rtv = timeval(tv_sec: readSec, tv_usec: 0)
        var wtv = timeval(tv_sec: writeSec, tv_usec: 0)
        _ = setsockopt(fd, SOL_SOCKET, SO_RCVTIMEO, &rtv, socklen_t(MemoryLayout<timeval>.size))
        _ = setsockopt(fd, SOL_SOCKET, SO_SNDTIMEO, &wtv, socklen_t(MemoryLayout<timeval>.size))
    }

    public static func readExact(fd: Int32, count: Int) -> Data? {
        if count == 0 { return Data() }
        var out = Data(count: count)
        let ok = out.withUnsafeMutableBytes { ptr -> Bool in
            guard let base = ptr.baseAddress else { return false }
            var got = 0
            while got < count {
                let n = Darwin.recv(fd, base.advanced(by: got), count - got, 0)
                if n > 0 {
                    got += n
                } else if n < 0 && errno == EINTR {
                    continue
                } else {
                    return false
                }
            }
            return true
        }
        return ok ? out : nil
    }

    public static func writeAll(fd: Int32, data: Data) -> Bool {
        if data.isEmpty { return true }
        return data.withUnsafeBytes { ptr -> Bool in
            guard let base = ptr.baseAddress else { return false }
            var sent = 0
            while sent < data.count {
                let n = Darwin.send(fd, base.advanced(by: sent), data.count - sent, 0)
                if n > 0 {
                    sent += n
                } else if n < 0 && errno == EINTR {
                    continue
                } else {
                    return false
                }
            }
            return true
        }
    }
}

/// Returns local IPv4 addresses (excluding loopback/link-local) for display in settings UI & Hello gossip.
public func localIPv4Addresses() -> [String] {
    var result: [String] = []
    var ifaddr: UnsafeMutablePointer<ifaddrs>?
    guard getifaddrs(&ifaddr) == 0, let first = ifaddr else { return result }
    defer { freeifaddrs(first) }
    var ptr: UnsafeMutablePointer<ifaddrs>? = first
    while let cur = ptr {
        let flags = Int32(cur.pointee.ifa_flags)
        if (flags & IFF_UP) != 0, (flags & IFF_LOOPBACK) == 0,
           let sa = cur.pointee.ifa_addr, sa.pointee.sa_family == UInt8(AF_INET) {
            let sin = sa.withMemoryRebound(to: sockaddr_in.self, capacity: 1) { $0.pointee }
            let ip = PosixNet.ipString(sin.sin_addr)
            if !ip.hasPrefix("169.254.") && !ip.hasPrefix("198.18.") && !result.contains(ip) {
                result.append(ip)
            }
        }
        ptr = cur.pointee.ifa_next
    }
    return result
}
