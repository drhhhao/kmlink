import AppKit
import Foundation
import KMLinkCore

/// Thread-safe state mirror for non-MainActor worker callbacks.
private final class ConfigBox: @unchecked Sendable {
    private let lock = NSLock()
    private var cfg: KMConfig
    private var desk: Desk
    private var dpis: [UInt32]
    private var orientations: [UInt16]
    private var hiddenMonitors: [KMRect]
    private var hiddenDpis: [UInt32]
    private var hiddenOrientations: [UInt16]
    private var paused = false
    private var peerCaps: [String: UInt32] = [:]
    private var peerNames: [String: String] = [:]

    init(
        cfg: KMConfig,
        desk: Desk,
        dpis: [UInt32],
        orientations: [UInt16] = [],
        hiddenMonitors: [KMRect] = [],
        hiddenDpis: [UInt32] = [],
        hiddenOrientations: [UInt16] = []
    ) {
        self.cfg = cfg
        self.desk = desk
        self.dpis = dpis
        self.orientations = orientations
        self.hiddenMonitors = hiddenMonitors
        self.hiddenDpis = hiddenDpis
        self.hiddenOrientations = hiddenOrientations
    }

    func getConfig() -> KMConfig { lock.lock(); defer { lock.unlock() }; return cfg }
    func setConfig(_ c: KMConfig) { lock.lock(); cfg = c; lock.unlock() }
    func getDeskAndDPIs() -> (Desk, [UInt32]) { lock.lock(); defer { lock.unlock() }; return (desk, dpis) }
    func getHiddenMonitorsAndDPIs() -> ([KMRect], [UInt32]) {
        lock.lock(); defer { lock.unlock() }; return (hiddenMonitors, hiddenDpis)
    }
    func getOrientations() -> ([UInt16], [UInt16]) {
        lock.lock(); defer { lock.unlock() }; return (orientations, hiddenOrientations)
    }
    func setDeskAndDPIs(
        _ d: Desk,
        _ p: [UInt32],
        orientations o: [UInt16] = [],
        hidden: [KMRect] = [],
        hiddenDpis hd: [UInt32] = [],
        hiddenOrientations ho: [UInt16] = []
    ) {
        lock.lock()
        desk = d
        dpis = p
        orientations = o
        hiddenMonitors = hidden
        hiddenDpis = hd
        hiddenOrientations = ho
        lock.unlock()
    }
    func isPaused() -> Bool { lock.lock(); defer { lock.unlock() }; return paused }
    func setPaused(_ p: Bool) { lock.lock(); paused = p; lock.unlock() }
    func isConnected() -> Bool { lock.lock(); defer { lock.unlock() }; return !peerCaps.isEmpty }
    func hasUnpausedConnectedPeer() -> Bool {
        lock.lock()
        defer { lock.unlock() }
        return peerCaps.keys.contains { !cfg.isPeerPaused($0) }
    }
    func anyPeerSupportsFiles() -> Bool {
        lock.lock()
        defer { lock.unlock() }
        return peerCaps.contains { ($0.value & KMProto.capFiles) != 0 && !cfg.isPeerPaused($0.key) }
    }
    func setPeerConnected(nodeId: String, name: String, caps: UInt32) {
        lock.lock()
        peerCaps[nodeId] = caps
        peerNames[nodeId] = name
        lock.unlock()
    }
    func setPeerDisconnected(nodeId: String) {
        lock.lock()
        peerCaps.removeValue(forKey: nodeId)
        lock.unlock()
    }
    func peerName(for nodeId: String) -> String {
        lock.lock()
        defer { lock.unlock() }
        return peerNames[nodeId] ?? nodeId
    }
}

/// Snapshot view model of a single peer for WebBridge / UI serialization.
struct PeerSnapshotRecord: Sendable {
    let id: String
    let num: UInt8
    let name: String
    let configAddr: String
    let addr: String
    let connected: Bool
    let viaUsb: Bool
    let source: String // "configured" | "discovered" | "inbound"
    let appVersion: String
    let caps: UInt32
    let supportsMulti: Bool
    let supportsUpd: Bool
    let supportsMonitorShield: Bool
    let supportsRotate: Bool
    let supportsCalibrate: Bool
    let monitors: [KMRect]
    let dpis: [UInt32]
    let orientations: [UInt16]
    let hiddenMonitors: [KMRect]
    let hiddenDpis: [UInt32]
    let hiddenOrientations: [UInt16]
    let monitorsKnown: Bool
    let pos: NodePos
    let driving: Bool
    let drivenBy: Bool
    let kbdOut: Bool
    let paused: Bool
    let lastError: String
}

struct PendingRotationRecord: Sendable {
    let nodeId: String
    let nodeNum: UInt8
    let nodeName: String
    let roleLabel: String
    let orientation: UInt16
    let prevOrientation: UInt16
    let expiresAtMs: UInt64
    let totalMs: UInt32
}

struct DisconnectedPeerRecord: Sendable {
    let id: String
    let name: String
    let addr: String
    let source: String
}

/// Central controller wiring NetEngine, MacInputController, MacInjector, MacAudioEngine, FileTransferEngine, and MacClipboardSync.
@MainActor
final class KMLinkController {
    var config: KMConfig { didSet { scheduleStateNotify() } }
    var connected: Bool = false { didSet { scheduleStateNotify() } }
    var paused: Bool = false { didSet { scheduleStateNotify() } }
    var driving: Bool = false { didSet { scheduleStateNotify() } }
    var driven: Bool = false { didSet { scheduleStateNotify() } }
    var kbdOut: Bool = false { didSet { scheduleStateNotify() } }
    var kbdIn: Bool = false { didSet { scheduleStateNotify() } }
    var accessibilityGranted: Bool = false { didSet { scheduleStateNotify() } }

    var peerName: String = "" { didSet { scheduleStateNotify() } }
    var peerAddr: String = "" { didSet { scheduleStateNotify() } }
    var peerApp: String = "" { didSet { scheduleStateNotify() } }
    var peerCaps: UInt32 = 0 { didSet { scheduleStateNotify() } }
    var peerMonitors: [KMRect] = [] { didSet { scheduleStateNotify() } }
    var peerDPIs: [UInt32] = [] { didSet { scheduleStateNotify() } }
    var localMonitors: [KMRect] = [] { didSet { scheduleStateNotify() } }
    var localDPIs: [UInt32] = [] { didSet { scheduleStateNotify() } }
    var localOrientations: [UInt16] = [] { didSet { scheduleStateNotify() } }
    var localHiddenMonitors: [KMRect] = [] { didSet { scheduleStateNotify() } }
    var localHiddenDPIs: [UInt32] = [] { didSet { scheduleStateNotify() } }
    var localHiddenOrientations: [UInt16] = [] { didSet { scheduleStateNotify() } }
    var pendingRotation: PendingRotationRecord? { didSet { scheduleStateNotify() } }
    private var pendingRotTask: Task<Void, Never>?
    private let calibrateOverlay = MacCalibrateOverlay()
    private var calibSeq: UInt64 = 0
    private var currentDisplayMapper: DisplayLayoutMapper = DisplayLayoutMapper.identity(desk: Desk(monitors: [KMRect(l: 0, t: 0, r: 1920, b: 1080)]))
    var localIPs: [String] = [] { didSet { scheduleStateNotify() } }
    var lastError: String = "" { didSet { scheduleStateNotify() } }
    var audioHint: String = "" { didSet { scheduleStateNotify() } }
    var fileProgress: FileProgress? { didSet { scheduleStateNotify() } }
    var pendingFileOffer: FileSummary? { didSet { scheduleStateNotify() } }
    var logs: [KMLogger.Entry] = [] { didSet { scheduleStateNotify() } }

    // Multi-PC state
    private struct DiscoveredPeer {
        let nodeId: String
        var name: String
        var addrs: [String]
    }
    private var connectedPeers: [String: PeerInfo] = [:]
    private var discoveredPeers: [String: DiscoveredPeer] = [:]
    private var peersCache: [String: CachedPeerInfo] = [:]
    private var peerErrors: [String: String] = [:]
    private var drivingTargetId: String?
    private var drivenByNodeId: String?
    private var kbdOutTargetId: String?
    private var kbdInNodeId: String?

    var onStatusVisualChanged: (() -> Void)?
    var onStateChanged: (() -> Void)?

    private var stateNotifyScheduled = false

    private func scheduleStateNotify() {
        guard !stateNotifyScheduled else { return }
        stateNotifyScheduled = true
        Task { @MainActor [weak self] in
            guard let self else { return }
            self.stateNotifyScheduled = false
            self.onStateChanged?()
        }
    }

    private let box: ConfigBox
    private let net: NetEngine
    private let input: MacInputController
    private let injector: MacInjector
    private let audio: MacAudioEngine
    private let files: FileTransferEngine
    private let clipboard: MacClipboardSync
    private let displays: MacDisplayMonitor
    private let netBridge: NetBridge
    private var initialDisplayMapper: DisplayLayoutMapper

    private let configURL: URL?
    let firstRun: Bool

    init(configURL: URL? = nil, overridePeer: String? = nil, overrideKey: String? = nil, overridePort: UInt16? = nil, overrideSide: Side? = nil) {
        let targetURL = configURL ?? KMConfig.configFileURL()
        self.configURL = targetURL
        var (cfg, isFirst) = KMConfig.loadOrCreate(at: targetURL)
        var modified = false
        if let p = overridePeer {
            let trimmed = p.trimmingCharacters(in: .whitespacesAndNewlines)
            cfg.peer = trimmed
            if trimmed.isEmpty {
                cfg.peers = []
            } else if cfg.peers.isEmpty {
                cfg.peers = [PeerCfg(addr: trimmed)]
            } else {
                cfg.peers[0].addr = trimmed
            }
            modified = true
        }
        if let k = overrideKey { cfg.key = k; modified = true }
        if let port = overridePort { cfg.port = port; modified = true }
        if let side = overrideSide {
            cfg.layout.side = side
            cfg.layout.rev = KMConfig.nextRev(cfg.layout.rev)
            modified = true
        }
        if cfg.canvas.nodes[cfg.nodeId] == nil {
            cfg.canvas.nodes[cfg.nodeId] = NodePos(x: 0, y: 0, scale: 1.0)
            modified = true
        }
        if modified {
            try? cfg.save(to: targetURL)
        }

        let dispSnap = MacDisplayMonitor.currentSnapshot()
        let split = KMConfig.splitMonitorsFull(
            monitors: dispSnap.desk.monitors,
            dpis: dispSnap.dpis,
            orientations: dispSnap.orientations,
            hiddenKeys: cfg.hiddenMonitors
        )
        self.firstRun = isFirst
        self.config = cfg
        self.peersCache = PeerCacheStore.load()
        self.localMonitors = split.activeDesk.monitors
        self.localDPIs = split.activeDpis
        self.localOrientations = split.activeOrientations
        self.localHiddenMonitors = split.hiddenMonitors
        self.localHiddenDPIs = split.hiddenDpis
        self.localHiddenOrientations = split.hiddenOrientations
        self.localIPs = localIPv4Addresses()
        self.accessibilityGranted = MacInputController.checkAccessibility(prompt: false)
        self.logs = KMLogger.shared.recentEntries()
        self.initialDisplayMapper = dispSnap.mapper
        self.currentDisplayMapper = dispSnap.mapper

        self.box = ConfigBox(
            cfg: cfg,
            desk: split.activeDesk,
            dpis: split.activeDpis,
            orientations: split.activeOrientations,
            hiddenMonitors: split.hiddenMonitors,
            hiddenDpis: split.hiddenDpis,
            hiddenOrientations: split.hiddenOrientations
        )
        self.net = NetEngine()
        self.input = MacInputController()
        self.injector = MacInjector()
        self.injector.setDisplayMapper(dispSnap.mapper)
        self.audio = MacAudioEngine()
        self.files = FileTransferEngine()
        self.clipboard = MacClipboardSync()
        self.displays = MacDisplayMonitor()
        self.netBridge = NetBridge(box: self.box)

        wireSubsystems()
    }

    private func wireSubsystems() {
        netBridge.owner = self
        net.delegate = netBridge

        // Injector (Issue #2: no lastPhysicalInputMs / localBusy; Multi-PC: per-peer driven/kbdIn/yield)
        injector.isPaused = { [box] in box.isPaused() }
        injector.isPeerPaused = { [box] nodeId in box.getConfig().isPeerPaused(nodeId) }
        injector.currentInputConfig = { [box] in box.getConfig().input }
        injector.onDrivenChanged = { [weak self, weak input] isDriven, nodeId, ep in
            input?.setDriven(isDriven, nodeId: nodeId, epoch: ep)
            Task { @MainActor [weak self] in
                guard let self else { return }
                self.drivenByNodeId = isDriven ? nodeId : nil
                self.driven = isDriven
                self.onStatusVisualChanged?()
            }
        }
        injector.onKbdInChanged = { [weak self, weak input] active, nodeId, ep in
            input?.setKbdIn(active, nodeId: nodeId, epoch: ep)
            Task { @MainActor [weak self] in
                guard let self else { return }
                self.kbdInNodeId = active ? nodeId : nil
                self.kbdIn = active
                self.onStatusVisualChanged?()
            }
        }
        injector.onYieldRequested = { [weak net] targetNodeId, ep in
            net?.send(to: targetNodeId, msg: .yield(epoch: ep))
        }

        // Input capture (targeted send + broadcast Active + multi-peer driving/kbdOut)
        input.onSendMsg = { [weak net] targetNodeId, msg in
            net?.send(to: targetNodeId, msg: msg)
        }
        input.onBroadcastActive = { [weak net] in
            net?.broadcast(.active(epoch: 0), requireCaps: KMProto.capKbd, skipPaused: true)
        }
        input.onSendMove = { [weak net] targetNodeId, ep, seq, x, y in
            net?.sendMove(to: targetNodeId, epoch: ep, seq: seq, x: x, y: y)
        }
        input.onDrivingChanged = { [weak self] targetNodeId in
            Task { @MainActor [weak self] in
                guard let self else { return }
                self.drivingTargetId = targetNodeId
                self.driving = (targetNodeId != nil)
                self.onStatusVisualChanged?()
            }
        }
        input.onKbdOutChanged = { [weak self] targetNodeId in
            Task { @MainActor [weak self] in
                guard let self else { return }
                self.kbdOutTargetId = targetNodeId
                self.kbdOut = (targetNodeId != nil)
                self.onStatusVisualChanged?()
            }
        }
        input.onTogglePause = { [weak self] in
            Task { @MainActor [weak self] in
                self?.togglePause()
            }
        }
        input.onAccessibilityChanged = { [weak self] granted in
            Task { @MainActor [weak self] in
                self?.accessibilityGranted = granted
                self?.onStatusVisualChanged?()
            }
        }

        // Audio (Multi-PC AudioRoute + multi-stream mixer + legacy bridge)
        audio.currentConfig = { [box] in box.getConfig() }
        audio.isPaused = { [box] in box.isPaused() }
        audio.onSendMsg = { [weak net] targetNodeId, msg in
            net?.send(to: targetNodeId, msg: msg)
        }
        audio.onSendAudioPacket = { [weak net] sid, plain in
            net?.sendAudioPacket(sid: sid, plain: plain) ?? false
        }
        audio.onAdoptAudioRoute = { [weak self] target, rev, fromNodeId in
            Task { @MainActor [weak self] in
                self?.handlePeerAudioRouteAdopted(target: target, rev: rev, fromNodeId: fromNodeId)
            }
        }
        audio.onStatusChanged = { [weak self] hint in
            Task { @MainActor [weak self] in
                self?.audioHint = hint
            }
        }

        // File transfer (per-peer KMLF links)
        files.currentConfig = { [box] in box.getConfig() }
        files.onSendFileDial = { [weak net] targetNodeId in
            net?.send(to: targetNodeId, msg: .fileDial)
        }
        files.onFilesFetched = { [weak clipboard, box] sourceNodeId, urls, _ in
            let fromName = box.peerName(for: sourceNodeId)
            clipboard?.applyIncomingFiles(fromNodeId: sourceNodeId, fromName: fromName, urls: urls)
        }
        files.onProgressChanged = { [weak self] prog in
            Task { @MainActor [weak self] in
                self?.fileProgress = prog
                self?.onStatusVisualChanged?()
            }
        }
        files.onPendingOfferChanged = { [weak self] offer in
            Task { @MainActor [weak self] in
                self?.pendingFileOffer = offer
                self?.onStatusVisualChanged?()
            }
        }

        // Clipboard (direct origin-to-all broadcast + 40ms nodeId tie-break)
        clipboard.currentConfig = { [box] in box.getConfig().clipboard }
        clipboard.currentLocalNodeId = { [box] in box.getConfig().nodeId }
        clipboard.isConnectedAndActive = { [box] in box.hasUnpausedConnectedPeer() && !box.isPaused() }
        clipboard.peerSupportsFiles = { [box] in box.anyPeerSupportsFiles() }
        clipboard.onSendText = { [weak net] text in
            net?.cancelAllClips()
            net?.broadcast(.clipText(text: text), skipPaused: true)
        }
        clipboard.onSendStream = { [weak net] fmt, raw in
            net?.broadcastClipStream(format: fmt, raw: raw, skipPaused: true)
        }
        clipboard.onSendFiles = { [weak files, weak net, weak clipboard] urls in
            let filesRef = files
            let netRef = net
            let clipRef = clipboard
            DispatchQueue.global(qos: .userInitiated).async {
                if let summary = filesRef?.registerLocalFiles(urls: urls) {
                    netRef?.cancelAllClips()
                    netRef?.broadcast(summary.toMsg(), requireCaps: KMProto.capFiles, skipPaused: true)
                } else {
                    clipRef?.forgetSynced()
                    netRef?.broadcast(.clipForget, skipPaused: true)
                }
            }
        }
        clipboard.onRetireLocalFiles = { [weak files] in
            files?.retireLocalOffers()
        }
        clipboard.onSendForget = { [weak net] in
            net?.broadcast(.clipForget, skipPaused: true)
        }

        // Displays
        displays.onDisplaysChanged = { [weak self, box, weak input, weak injector, weak net] dispSnap in
            let hiddenKeys = box.getConfig().hiddenMonitors
            let split = KMConfig.splitMonitorsFull(
                monitors: dispSnap.desk.monitors,
                dpis: dispSnap.dpis,
                orientations: dispSnap.orientations,
                hiddenKeys: hiddenKeys
            )
            box.setDeskAndDPIs(
                split.activeDesk,
                split.activeDpis,
                orientations: split.activeOrientations,
                hidden: split.hiddenMonitors,
                hiddenDpis: split.hiddenDpis,
                hiddenOrientations: split.hiddenOrientations
            )
            injector?.setDisplayMapper(dispSnap.mapper)
            input?.updateLocalDesk(split.activeDesk, mapper: dispSnap.mapper)
            net?.sendHelloAndState()
            Task { @MainActor [weak self] in
                self?.currentDisplayMapper = dispSnap.mapper
                self?.localMonitors = split.activeDesk.monitors
                self?.localDPIs = split.activeDpis
                self?.localOrientations = split.activeOrientations
                self?.localHiddenMonitors = split.hiddenMonitors
                self?.localHiddenDPIs = split.hiddenDpis
                self?.localHiddenOrientations = split.hiddenOrientations
            }
        }

        // Cross-screen calibration overlay callbacks
        calibrateOverlay.onSync = { [weak self] peerId, msg in
            self?.net.send(to: peerId, msg: msg)
        }
        calibrateOverlay.onCancel = { [weak self] peerId, sid in
            self?.net.send(
                to: peerId,
                msg: .calibrate(sessionId: sid, action: "cancel", axis: "", dual: false, side: "", peerA: 0, peerB: 0, peerTouched: false, activeLine: 0)
            )
        }
        calibrateOverlay.onApply = { [weak self] peerId, res, sid in
            guard let self else { return }
            self.net.send(
                to: peerId,
                msg: .calibrate(sessionId: sid, action: "apply", axis: "", dual: false, side: "", peerA: 0, peerB: 0, peerTouched: false, activeLine: 0)
            )
            _ = self.setCanvasNode(id: peerId, x: res.peerPos.x, y: res.peerPos.y, scale: res.peerPos.scale)
        }
        calibrateOverlay.onApplyLocalMonitors = { [weak self] newRects in
            guard let self else { return }
            if let err = MacDisplayMonitor.setMonitorsPositions(mapper: self.currentDisplayMapper, newWireRects: newRects) {
                kmlog("写入本机多屏校准排布失败：\(err)")
            } else {
                kmlog("本机多屏相对位置校准已写入系统")
            }
        }

        KMLogger.shared.onAppend = { [weak self] entry in
            Task { @MainActor [weak self] in
                guard let self else { return }
                self.logs.append(entry)
                if self.logs.count > 250 {
                    let excess = self.logs.count - 250
                    self.logs.removeFirst(excess)
                }
            }
        }
    }

    func start() {
        let cfg = box.getConfig()
        let (desk, _) = box.getDeskAndDPIs()
        let peersDesc = cfg.peers.isEmpty ? "等待连入" : cfg.peers.map(\.addr).joined(separator: ", ")
        kmlog("kmlink \(KMProto.appVersion) 启动：本机 \(cfg.name) (id=\(cfg.nodeId))，端口 \(cfg.port)，对端 \(peersDesc)")
        displays.startObserving()
        injector.start()
        audio.start()
        input.start(config: cfg, localDesk: desk, displayMapper: initialDisplayMapper)
        clipboard.start()
        net.start()
    }

    func stop() {
        displays.stopObserving()
        clipboard.stop()
        files.stop()
        audio.stop()
        input.stop()
        injector.stop()
        net.stop()
        kmlog("kmlink 已退出")
    }

    func togglePause() {
        if !paused, !connectedPeers.isEmpty, connectedPeers.keys.allSatisfy({ config.isPeerPaused($0) }) {
            for nid in Array(connectedPeers.keys) {
                _ = setPeerPause(id: nid, paused: false)
            }
            return
        }
        setPaused(!paused)
    }

    func setPeerPause(id rawId: String, paused value: Bool) -> String? {
        let id = rawId.trimmingCharacters(in: .whitespacesAndNewlines)
        guard !id.isEmpty else { return "无效设备 ID" }
        let rev = KMConfig.nextRev(config.peerPauseRev(id))
        config.setPeerPaused(id: id, paused: value, rev: rev)
        box.setConfig(config)
        try? config.save(to: configURL)
        input.updateConfig(config)
        if value {
            injector.evictPeer(nodeId: id)
        } else {
            clipboard.forgetSynced()
        }
        if let live = connectedPeers[id], (live.caps & KMProto.capPeerPause) != 0 {
            net.send(to: id, msg: .peerPause(paused: value, rev: rev))
        }
        kmlog("\(value ? "已暂停" : "已恢复")与 \(id) 的共享")
        onStatusVisualChanged?()
        return nil
    }

    func setPaused(_ value: Bool) {
        guard paused != value else { return }
        paused = value
        box.setPaused(paused)
        // Issue #2 invariant: call input.setPaused BEFORE injector.releaseAll() so Yield(drivenEpoch) is emitted cleanly.
        input.setPaused(paused)
        if paused {
            injector.releaseAll()
        } else {
            clipboard.forgetSynced()
        }
        kmlog(paused ? "已暂停共享" : "已恢复共享")
        onStatusVisualChanged?()
    }

    func setLocalName(_ name: String) {
        let clean = KMProto.sanitizeName(name)
        guard !clean.isEmpty else { return }
        config.name = clean
        box.setConfig(config)
        try? config.save(to: configURL)
        net.sendHelloAndState(cfg: config)
        onStatusVisualChanged?()
    }

    func renamePeer(_ name: String) -> Bool {
        guard let primary = primaryConnectedPeer() else { return false }
        return renamePeer(id: primary.nodeId, name: name) == nil
    }

    func renamePeer(id: String, name: String) -> String? {
        let clean = KMProto.sanitizeName(name)
        guard !clean.isEmpty else { return "名字不能为空" }
        if id == config.nodeId {
            setLocalName(clean)
            return nil
        }
        guard connectedPeers[id] != nil else { return "对方未连接" }
        net.send(to: id, msg: .rename(name: clean))
        return nil
    }

    func setShare(mouse: Bool? = nil, keyboard: Bool? = nil) {
        if let m = mouse { config.share.mouse = m }
        if let k = keyboard { config.share.keyboard = k }
        config.share.rev = KMConfig.nextRev(config.share.rev)
        persistAndApply(sendShare: true)
    }

    func setLayout(side: Side? = nil, offset: Int32? = nil, scale: Double? = nil) {
        if let s = side { config.layout.side = s }
        if let o = offset { config.layout.offset = o }
        if let sc = scale { config.layout.scale = sc }
        config.layout.rev = KMConfig.nextRev(config.layout.rev)

        // Keep primary peer's 2D canvas position in sync with legacy layout edit
        let (_, _, localPos, peerRecs) = buildPeerRecords()
        if let primary = peerRecs.first {
            let localId = config.nodeId
            let curLayout = config.layout.layout
            let localDesk = Desk(monitors: localMonitors.isEmpty ? [KMRect(l: 0, t: 0, r: 1512, b: 982)] : localMonitors)
            let pDesk = Desk(monitors: primary.monitors.isEmpty ? [KMRect(l: 0, t: 0, r: 1920, b: 1080)] : primary.monitors)
            config.canvas.nodes[localId] = localPos
            config.canvas.nodes[primary.id] = CanvasLayout.peerPosFromLayout(
                mePos: localPos,
                mine: localDesk,
                peer: pDesk,
                layout: curLayout
            )
            config.canvas.rev = KMConfig.nextRev(config.canvas.rev)
        }
        persistAndApply(sendLayout: true, sendCanvas: true)
    }

    func setCanvas(nodes: [String: NodePos]) {
        var sanitized: [String: NodePos] = [:]
        for (k, v) in nodes {
            let cleanId = KMProto.sanitizeName(k.trimmingCharacters(in: .whitespacesAndNewlines))
            guard !cleanId.isEmpty else { continue }
            sanitized[cleanId] = v.sanitized()
        }
        if sanitized[config.nodeId] == nil {
            sanitized[config.nodeId] = config.canvas.nodes[config.nodeId] ?? NodePos(x: 0, y: 0, scale: 1.0)
        }
        config.canvas.nodes = sanitized
        config.canvas.rev = KMConfig.nextRev(config.canvas.rev)
        syncLegacyLayoutFromCanvas()
        persistAndApply(sendLayout: true, sendCanvas: true)
    }

    func setCanvasNode(id: String, x: Int32, y: Int32, scale: Double) -> String? {
        let cleanId = id.trimmingCharacters(in: .whitespacesAndNewlines)
        guard !cleanId.isEmpty else { return "无效设备 ID" }
        let localId = config.nodeId
        if config.canvas.nodes[localId] == nil {
            config.canvas.nodes[localId] = NodePos(x: 0, y: 0, scale: 1.0)
        }
        config.canvas.nodes[cleanId] = NodePos(x: x, y: y, scale: scale).sanitized()
        config.canvas.rev = KMConfig.nextRev(config.canvas.rev)
        syncLegacyLayoutFromCanvas()
        persistAndApply(sendLayout: true, sendCanvas: true)
        return nil
    }

    func addPeer(addr rawAddr: String) -> String? {
        let trimmed = rawAddr.trimmingCharacters(in: .whitespacesAndNewlines)
        guard !trimmed.isEmpty else { return "请输入对方 IP 地址" }
        let hostPart = trimmed.components(separatedBy: ":").first ?? trimmed
        if hostPart.lowercased() == "localhost" || hostPart == "127.0.0.1" || localIPs.contains(hostPart) {
            return "这是本机地址"
        }
        let defaultPort = config.port
        guard let resolved = PosixNet.resolveIPv4(peer: trimmed, defaultPort: defaultPort) else {
            return "无法解析地址：\(trimmed)"
        }
        let targetIP = PosixNet.ipString(resolved.sin_addr)
        let targetPort = UInt16(bigEndian: resolved.sin_port)
        let isDup = config.peers.contains { p in
            if p.addr.lowercased() == trimmed.lowercased() { return true }
            if let existing = PosixNet.resolveIPv4(peer: p.addr, defaultPort: defaultPort) {
                return PosixNet.ipString(existing.sin_addr) == targetIP
                    && UInt16(bigEndian: existing.sin_port) == targetPort
            }
            return false
        }
        if isDup {
            return "该地址已在列表中"
        }
        if config.peers.count >= KMProto.maxPeers {
            return "最多支持 \(KMProto.maxPeers) 台对方电脑"
        }
        config.unblockPeer(nodeId: "", addr: trimmed)
        config.peers.append(PeerCfg(addr: trimmed))
        config.syncLegacyPeerField()
        persistAndApply()
        net.wakeDialer()
        kmlog("已添加对端地址：\(trimmed)")
        return nil
    }

    func removePeer(id rawId: String, addr rawAddr: String?) {
        let id = rawId.trimmingCharacters(in: .whitespacesAndNewlines)
        let addr = rawAddr?.trimmingCharacters(in: .whitespacesAndNewlines) ?? ""
        let cfgAddrFromId = id.hasPrefix("cfg:") ? String(id.dropFirst(4)) : ""

        func hostOf(_ s: String) -> String {
            s.split(separator: ":").first.map(String.init) ?? s
        }

        // 1) Collect all matching nodeIds and addrs BEFORE mutating config.peers
        var removedNodeIds: Set<String> = []
        var removedAddrs: Set<String> = []
        if !id.isEmpty && !id.hasPrefix("cfg:") {
            removedNodeIds.insert(id)
        }
        if !addr.isEmpty { removedAddrs.insert(addr) }
        if !cfgAddrFromId.isEmpty { removedAddrs.insert(cfgAddrFromId) }

        let defaultPort = config.port
        let addrMatches: (String, String) -> Bool = { a, b in
            if a.isEmpty || b.isEmpty { return false }
            if a.lowercased() == b.lowercased() { return true }
            if let sa = PosixNet.resolveIPv4(peer: a, defaultPort: defaultPort),
               let sb = PosixNet.resolveIPv4(peer: b, defaultPort: defaultPort) {
                return PosixNet.ipString(sa.sin_addr) == PosixNet.ipString(sb.sin_addr)
                    && UInt16(bigEndian: sa.sin_port) == UInt16(bigEndian: sb.sin_port)
            }
            return false
        }

        for p in config.peers {
            let matchById = !id.isEmpty && !p.nodeId.isEmpty && p.nodeId == id
            let matchByAddr = addrMatches(p.addr, addr) || addrMatches(p.addr, cfgAddrFromId)
            if matchById || matchByAddr {
                if !p.nodeId.isEmpty { removedNodeIds.insert(p.nodeId) }
                if !p.addr.isEmpty { removedAddrs.insert(p.addr) }
            }
        }

        let targetHosts = Set(removedAddrs.map(hostOf).filter { !$0.isEmpty })
        for (nid, live) in connectedPeers {
            if removedNodeIds.contains(nid) || targetHosts.contains(live.peerIP) {
                removedNodeIds.insert(nid)
            }
        }

        // 2) Record BlockedPeer entries (using dialable ip:listenPort) BEFORE removing state
        for nid in removedNodeIds {
            let live = connectedPeers[nid]
            let cfgPeer = config.peers.first { $0.nodeId == nid }
            let cached = peersCache[nid]
            let dialAddr: String = {
                if let l = live { return "\(l.peerIP):\(l.listenPort)" }
                if let cp = cfgPeer, !cp.addr.isEmpty { return cp.addr }
                if let d = discoveredPeers[nid]?.addrs.first, !d.isEmpty { return d }
                return cached?.lastAddr ?? ""
            }()
            let dispName: String = {
                if let l = live, !l.name.isEmpty { return l.name }
                if let cp = cfgPeer, !cp.name.isEmpty { return cp.name }
                if let d = discoveredPeers[nid], !d.name.isEmpty { return d.name }
                if let c = cached, !c.name.isEmpty { return c.name }
                return dialAddr.isEmpty ? nid : dialAddr
            }()
            let src: String = {
                if cfgPeer != nil { return "configured" }
                if let l = live { return l.source }
                return "discovered"
            }()
            let entry = BlockedPeer(nodeId: nid, name: dispName, addr: dialAddr, source: src, hidden: false)
            if let idx = config.blockedPeers.firstIndex(where: { $0.nodeId == nid }) {
                config.blockedPeers[idx] = entry
            } else {
                config.blockedPeers.append(entry)
            }
        }
        for a in removedAddrs where !config.blockedPeers.contains(where: { !$0.addr.isEmpty && addrMatches($0.addr, a) }) {
            let entry = BlockedPeer(nodeId: "", name: a, addr: a, source: "configured", hidden: false)
            config.blockedPeers.append(entry)
        }

        // 3) Remove from configured peers list
        config.peers.removeAll { p in
            (!p.nodeId.isEmpty && removedNodeIds.contains(p.nodeId))
                || removedAddrs.contains(where: { addrMatches(p.addr, $0) })
        }
        config.syncLegacyPeerField()

        // 4) Synchronously clean local state & subsystems so immediate CmdReply.snapshot never leaks removed peer
        for nid in removedNodeIds {
            let live = connectedPeers.removeValue(forKey: nid)
            discoveredPeers.removeValue(forKey: nid)
            peerErrors.removeValue(forKey: nid)
            box.setPeerDisconnected(nodeId: nid)
            input.setPeerDown(nodeId: nid)
            if let sid = live?.sid {
                injector.endSession(sid)
                audio.sessionDown(nodeId: nid, sid: sid)
                files.sessionDown(nodeId: nid, sid: sid)
            }
            if drivingTargetId == nid { drivingTargetId = nil; driving = false }
            if drivenByNodeId == nid { drivenByNodeId = nil; driven = false }
            if kbdOutTargetId == nid { kbdOutTargetId = nil; kbdOut = false }
            if kbdInNodeId == nid { kbdInNodeId = nil; kbdIn = false }

            config.canvas.nodes.removeValue(forKey: nid)
            if config.audio.target == nid {
                config.audio.setTarget("off")
                config.audio.mode = .off
                config.audio.rev = KMConfig.nextRev(config.audio.rev)
            }
            if config.audio.lastTarget == nid {
                config.audio.lastTarget = "all"
                mirrorLegacyAudioLastFromTarget()
            }
            net.disconnectPeer(nodeId: nid, reason: "已手动断开，不自动重连")
        }
        for a in removedAddrs {
            peerErrors.removeValue(forKey: a)
            config.canvas.nodes.removeValue(forKey: "cfg:\(a)")
        }

        syncPrimaryPeerFields()
        // Do NOT broadcast Canvas node deletions to remaining peers (prevents 3-PC LWW auto-place ping-pong).
        persistAndApply(sendCanvas: false)
    }

    func reconnectPeer(id rawId: String, addr rawAddr: String?) -> String? {
        let id = rawId.trimmingCharacters(in: .whitespacesAndNewlines)
        let addr = rawAddr?.trimmingCharacters(in: .whitespacesAndNewlines) ?? ""
        let cfgAddr = id.hasPrefix("cfg:") ? String(id.dropFirst(4)) : ""
        let matchIdx = config.blockedPeers.firstIndex { b in
            (!id.isEmpty && !b.nodeId.isEmpty && b.nodeId == id)
                || (!addr.isEmpty && b.addr == addr)
                || (!cfgAddr.isEmpty && b.addr == cfgAddr)
        }
        guard let idx = matchIdx else { return "未找到已断开的设备" }
        let entry = config.blockedPeers.remove(at: idx)
        let targetAddr = !entry.addr.isEmpty ? entry.addr : (!addr.isEmpty ? addr : cfgAddr)
        if entry.source == "configured" && !targetAddr.isEmpty {
            let hostOnly = targetAddr.split(separator: ":").first.map(String.init) ?? targetAddr
            if !config.peers.contains(where: { $0.nodeId == entry.nodeId || $0.addr == targetAddr || $0.addr == hostOnly })
                && config.peers.count < KMProto.maxPeers {
                config.peers.append(PeerCfg(addr: targetAddr, nodeId: entry.nodeId, name: entry.name))
                config.syncLegacyPeerField()
            }
        } else if !entry.nodeId.isEmpty && !targetAddr.isEmpty {
            discoveredPeers[entry.nodeId] = DiscoveredPeer(nodeId: entry.nodeId, name: entry.name, addrs: [targetAddr])
        }
        persistAndApply()
        net.reconnectGossipPeer(nodeId: entry.nodeId, name: entry.name, addr: targetAddr)
        kmlog("正在重新连接：\(entry.name.isEmpty ? targetAddr : entry.name)")
        return nil
    }

    func setMonitorHidden(nodeId rawNodeId: String, key rawKey: String, hidden: Bool) -> String? {
        let targetId = rawNodeId.trimmingCharacters(in: .whitespacesAndNewlines)
        let key = rawKey.trimmingCharacters(in: .whitespacesAndNewlines)
        if targetId.isEmpty || targetId == config.nodeId {
            return applyLocalMonitorHidden(key: key, hidden: hidden, restoreAll: false)
        }
        guard let peer = connectedPeers[targetId] else {
            return "未连接对方"
        }
        guard (peer.caps & KMProto.capMonitorShield) != 0 else {
            return "对方版本过旧，不支持远程屏蔽屏幕"
        }
        kmlog("请求对端 \(peer.name) \(hidden ? "屏蔽" : "恢复")屏幕 \(key)")
        net.send(to: targetId, msg: .setMonitorHidden(key: key, hidden: hidden, restoreAll: false))
        return nil
    }

    func restoreAllMonitors() -> String? {
        if let err = applyLocalMonitorHidden(key: "", hidden: false, restoreAll: true) {
            return err
        }
        for (pid, peer) in connectedPeers {
            if !peer.hiddenMonitors.isEmpty && (peer.caps & KMProto.capMonitorShield) != 0 {
                kmlog("请求对端 \(peer.name) 恢复全部已屏蔽屏幕")
                net.send(to: pid, msg: .setMonitorHidden(key: "", hidden: false, restoreAll: true))
            }
        }
        return nil
    }

    func setMonitorOrientation(nodeId rawNodeId: String, key rawKey: String, orientation rawDeg: UInt16) -> String? {
        let targetId = rawNodeId.trimmingCharacters(in: .whitespacesAndNewlines)
        let key = rawKey.trimmingCharacters(in: .whitespacesAndNewlines)
        let deg = KMProto.sanitizeOrientation(rawDeg)
        if targetId.isEmpty || targetId == config.nodeId {
            return "macOS 仅识别朝向"
        }
        guard let peer = connectedPeers[targetId] else {
            return "未连接对方"
        }
        guard (peer.caps & KMProto.capDisplayRotate) != 0 else {
            return "该设备仅支持自动识别朝向"
        }
        let prevDeg = peer.desk.monitors.enumerated()
            .first(where: { KMConfig.monitorKey($0.element) == key })
            .flatMap { $0.offset < peer.orientations.count ? peer.orientations[$0.offset] : nil } ?? 0
        let roleLabel = key.hasPrefix("0,0,") ? "主屏" : "副屏"
        let (_, _, _, recs) = buildPeerRecords()
        let peerNum = recs.first(where: { $0.id == targetId })?.num ?? 2
        let revertMs: UInt32 = 15_000
        net.send(to: targetId, msg: .setMonitorOrientation(key: key, orientation: deg, revertAfterMs: revertMs))
        pendingRotation = PendingRotationRecord(
            nodeId: targetId,
            nodeNum: peerNum,
            nodeName: peer.name,
            roleLabel: roleLabel,
            orientation: deg,
            prevOrientation: prevDeg,
            expiresAtMs: KMConfig.nowMs() &+ UInt64(revertMs),
            totalMs: revertMs
        )
        pendingRotTask?.cancel()
        pendingRotTask = Task { @MainActor [weak self] in
            try? await Task.sleep(nanoseconds: UInt64(revertMs + 400) * 1_000_000)
            guard !Task.isCancelled else { return }
            self?.pendingRotation = nil
        }
        return nil
    }

    func confirmMonitorOrientation(nodeId rawNodeId: String, keep: Bool) {
        let targetId = rawNodeId.trimmingCharacters(in: .whitespacesAndNewlines)
        let effId = targetId.isEmpty ? (pendingRotation?.nodeId ?? "") : targetId
        pendingRotTask?.cancel()
        pendingRotTask = nil
        pendingRotation = nil
        if !effId.isEmpty && effId != config.nodeId {
            net.send(to: effId, msg: .confirmMonitorOrientation(keep: keep))
        }
    }

    func startCalibration(peerId rawPeerId: String, axis rawAxis: String?, dual: Bool?) -> String? {
        let pid = rawPeerId.trimmingCharacters(in: .whitespacesAndNewlines)
        guard let peer = connectedPeers[pid] else { return "目标电脑未在线" }
        guard (peer.caps & KMProto.capCalibrate) != 0 else { return "对方版本较旧，请升级后再校准" }
        let localDesk = Desk(monitors: localMonitors)
        let localPos = config.canvas.nodes[config.nodeId] ?? NodePos()
        let peerDesk = peer.desk.isEmpty ? Desk(monitors: [KMRect(l: 0, t: 0, r: 1920, b: 1080)]) : peer.desk
        let peerPos = config.canvas.nodes[pid] ?? CanvasLayout.peerPosFromLayout(
            mePos: localPos,
            mine: localDesk,
            peer: peerDesk,
            layout: config.layout.layout
        )
        let curLayout = CanvasLayout.layoutFromCanvas(mePos: localPos, mine: localDesk, peerPos: peerPos, peer: peerDesk)
        let initAxis: CalibrationAxis = rawAxis.map(CalibrationAxis.parse) ?? (curLayout.side.isHorizontal ? .horizontal : .vertical)
        calibSeq &+= 1
        let sid = (KMConfig.nowMs() << 12) ^ calibSeq
        let startMsg = calibrateOverlay.startHost(
            sessionId: sid,
            peerId: pid,
            peerName: peer.name,
            localDesk: localDesk,
            localPos: localPos,
            peerDesk: peerDesk,
            peerPos: peerPos,
            mapper: currentDisplayMapper,
            axis: initAxis,
            dual: dual ?? false,
            side: curLayout.side
        )
        net.send(to: pid, msg: startMsg)
        return nil
    }

    func startLocalCalibration(nodeId rawNodeId: String, axis rawAxis: String?) -> String? {
        let tid = rawNodeId.trimmingCharacters(in: .whitespacesAndNewlines)
        if tid.isEmpty || tid == config.nodeId {
            let ax = rawAxis.map(CalibrationAxis.parse)
            return calibrateOverlay.startLocalMulti(
                localDesk: Desk(monitors: localMonitors),
                mapper: currentDisplayMapper,
                axis: ax
            )
        }
        guard let peer = connectedPeers[tid] else { return "目标电脑未在线" }
        guard (peer.caps & KMProto.capCalibrate) != 0 else { return "对方版本较旧，不支持多屏校准" }
        guard peer.desk.monitors.count >= 2 else { return "该电脑仅有 1 块活跃屏幕" }
        net.send(to: tid, msg: .calibrateLocal(axis: rawAxis ?? ""))
        return nil
    }

    func cancelCalibration() {
        calibrateOverlay.cancelAndNotify()
    }

    fileprivate func handlePeerCalibrateLocal(axis: String) {
        let ax = axis.trimmingCharacters(in: .whitespacesAndNewlines).isEmpty ? nil : CalibrationAxis.parse(axis)
        if let err = calibrateOverlay.startLocalMulti(
            localDesk: Desk(monitors: localMonitors),
            mapper: currentDisplayMapper,
            axis: ax
        ) {
            kmlog("对端请求启动本机多屏校准失败：\(err)")
        }
    }

    fileprivate func handlePeerCalibrate(fromNodeId: String, msg: Msg) {
        let (localNum, _, _, _) = buildPeerRecords()
        calibrateOverlay.handleRemote(
            fromId: fromNodeId,
            localName: config.name,
            localNum: localNum,
            localDesk: Desk(monitors: localMonitors),
            mapper: currentDisplayMapper,
            msg: msg
        )
    }

    fileprivate func handlePeerSetMonitorHidden(fromNodeId: String, key: String, hidden: Bool, restoreAll: Bool) {
        if let err = applyLocalMonitorHidden(key: key, hidden: hidden, restoreAll: restoreAll) {
            kmlog("对端 \(fromNodeId) 请求调整本机屏幕屏蔽被拒绝：\(err)")
        }
    }

    private func applyLocalMonitorHidden(key: String, hidden: Bool, restoreAll: Bool) -> String? {
        let dispSnap = MacDisplayMonitor.currentSnapshot()
        let allDesk = dispSnap.desk
        let allDpis = dispSnap.dpis
        var nextHidden = config.hiddenMonitors
        if restoreAll {
            if nextHidden.isEmpty { return nil }
            nextHidden.removeAll()
        } else {
            let k = key.trimmingCharacters(in: .whitespacesAndNewlines)
            guard !k.isEmpty else { return "缺少显示器标识" }
            if hidden {
                let exists = allDesk.monitors.contains { KMConfig.monitorKey($0) == k }
                guard exists else { return "未找到该显示器" }
                let remaining = allDesk.monitors.filter {
                    let mk = KMConfig.monitorKey($0)
                    return mk != k && !nextHidden.contains(mk)
                }.count
                guard remaining > 0 else { return "至少保留 1 块活跃屏幕" }
                nextHidden.insert(k)
            } else {
                nextHidden.remove(k)
            }
        }
        guard nextHidden != config.hiddenMonitors else { return nil }
        config.hiddenMonitors = nextHidden
        box.setConfig(config)
        try? config.save(to: configURL)

        let split = KMConfig.splitMonitorsFull(
            monitors: allDesk.monitors,
            dpis: allDpis,
            orientations: dispSnap.orientations,
            hiddenKeys: nextHidden
        )
        box.setDeskAndDPIs(
            split.activeDesk,
            split.activeDpis,
            orientations: split.activeOrientations,
            hidden: split.hiddenMonitors,
            hiddenDpis: split.hiddenDpis,
            hiddenOrientations: split.hiddenOrientations
        )
        currentDisplayMapper = dispSnap.mapper
        localMonitors = split.activeDesk.monitors
        localDPIs = split.activeDpis
        localOrientations = split.activeOrientations
        localHiddenMonitors = split.hiddenMonitors
        localHiddenDPIs = split.hiddenDpis
        localHiddenOrientations = split.hiddenOrientations
        injector.setDisplayMapper(dispSnap.mapper)
        input.updateConfig(config)
        input.updateLocalDesk(split.activeDesk, mapper: dispSnap.mapper)
        net.sendHelloAndState(cfg: config)
        kmlog("本机屏幕屏蔽已更新：活跃 \(split.activeDesk.monitors.count) 块，已屏蔽 \(split.hiddenMonitors.count) 块")
        return nil
    }

    func forgetDisconnectedPeer(id rawId: String, addr rawAddr: String?) -> String? {
        let id = rawId.trimmingCharacters(in: .whitespacesAndNewlines)
        let addr = rawAddr?.trimmingCharacters(in: .whitespacesAndNewlines) ?? ""
        let cfgAddr = id.hasPrefix("cfg:") ? String(id.dropFirst(4)) : ""
        var matched = false
        var keep: [BlockedPeer] = []
        for var b in config.blockedPeers {
            let hit = (!id.isEmpty && !b.nodeId.isEmpty && b.nodeId == id)
                || (!addr.isEmpty && b.addr == addr)
                || (!cfgAddr.isEmpty && b.addr == cfgAddr)
            if hit {
                matched = true
                if !b.nodeId.isEmpty {
                    b.hidden = true
                    keep.append(b)
                }
            } else {
                keep.append(b)
            }
        }
        guard matched else { return "未找到已断开的设备" }
        config.blockedPeers = keep
        persistAndApply()
        return nil
    }

    func buildDisconnectedPeers() -> [DisconnectedPeerRecord] {
        var out: [DisconnectedPeerRecord] = []
        for b in config.blockedPeers where !b.hidden {
            if !b.nodeId.isEmpty && connectedPeers[b.nodeId] != nil { continue }
            let recId = !b.nodeId.isEmpty ? b.nodeId : "cfg:\(b.addr)"
            let dispName = !b.name.isEmpty ? b.name : (!b.addr.isEmpty ? b.addr : recId)
            out.append(DisconnectedPeerRecord(id: recId, name: dispName, addr: b.addr, source: b.source))
        }
        return out
    }

    func setLegacyPeerAddr(_ rawAddr: String) -> String? {
        let trimmed = rawAddr.trimmingCharacters(in: .whitespacesAndNewlines)
        let hostPart = trimmed.components(separatedBy: ":").first ?? trimmed
        if !hostPart.isEmpty && (hostPart.lowercased() == "localhost" || hostPart == "127.0.0.1" || localIPs.contains(hostPart)) {
            return "这是本机地址"
        }
        if trimmed.isEmpty {
            if let first = config.peers.first {
                let targetId = first.nodeId
                config.peers.removeFirst()
                if !targetId.isEmpty {
                    net.disconnectPeer(nodeId: targetId, reason: "已清空对端地址")
                }
            }
            config.syncLegacyPeerField()
            persistAndApply()
            return nil
        }
        config.unblockPeer(nodeId: "", addr: trimmed)
        if config.peers.isEmpty {
            config.peers = [PeerCfg(addr: trimmed)]
        } else {
            if config.peers[0].addr != trimmed {
                let oldId = config.peers[0].nodeId
                config.peers[0] = PeerCfg(addr: trimmed)
                if !oldId.isEmpty {
                    net.disconnectPeer(nodeId: oldId, reason: "对端地址已修改")
                }
            }
        }
        config.syncLegacyPeerField()
        persistAndApply()
        net.wakeDialer()
        return nil
    }

    func setAudioTarget(_ rawTarget: String) -> String? {
        let t = rawTarget.trimmingCharacters(in: .whitespacesAndNewlines)
        let (_, _, _, peerRecs) = buildPeerRecords()
        let valid = (t == "off" || t == "all" || t == config.nodeId || peerRecs.contains { $0.id == t })
        guard valid else { return "无效的播放目标" }

        let currentlyEnabled = (config.audio.target != "off" && !config.audio.target.isEmpty)
        if t == "off" {
            config.audio.setTarget("off")
            config.audio.mode = .off
            config.audio.rev = KMConfig.nextRev(config.audio.rev)
        } else if currentlyEnabled {
            config.audio.setTarget(t)
            config.audio.rev = KMConfig.nextRev(config.audio.rev)
            mirrorLegacyAudioModeFromTarget()
        } else {
            config.audio.lastTarget = t
            mirrorLegacyAudioLastFromTarget()
        }
        persistAndApply()
        return nil
    }

    func setAudioToggle(_ enabled: Bool) {
        if enabled {
            let nextTarget = config.audio.onTarget
            config.audio.setTarget(nextTarget)
        } else {
            config.audio.setTarget("off")
        }
        config.audio.rev = KMConfig.nextRev(config.audio.rev)
        mirrorLegacyAudioModeFromTarget()
        persistAndApply()
    }

    func setAudioSlot(_ slot: Int) {
        let clamped = min(max(slot, 0), 3)
        let (localNum, _, _, peerRecs) = buildPeerRecords()
        let target: String
        switch clamped {
        case 0:
            target = "off"
        case 3:
            target = "all"
        default:
            if UInt8(clamped) == localNum {
                target = config.nodeId
            } else {
                target = peerRecs.first(where: { $0.num == UInt8(clamped) })?.id ?? peerRecs.first?.id ?? config.nodeId
            }
        }
        let currentlyEnabled = (config.audio.target != "off" && !config.audio.target.isEmpty)
        if clamped == 0 || currentlyEnabled {
            config.audio.setTarget(target)
            config.audio.rev = KMConfig.nextRev(config.audio.rev)
            mirrorLegacyAudioModeFromTarget()
        } else {
            config.audio.lastTarget = target
            mirrorLegacyAudioLastFromTarget()
        }
        persistAndApply()
    }

    func setAudioMode(_ mode: AudioMode) {
        let localId = config.nodeId
        config.audio.setMode(mode)
        switch mode {
        case .off: config.audio.setTarget("off")
        case .both: config.audio.setTarget("all")
        case .here: config.audio.setTarget(localId)
        case .there:
            let primaryId = primaryConnectedPeer()?.nodeId ?? config.peers.first?.nodeId ?? ""
            config.audio.setTarget(primaryId.isEmpty ? "all" : primaryId)
        }
        config.audio.rev = KMConfig.nextRev(config.audio.rev)
        persistAndApply()
    }

    func setAudioVolume(_ vol: Float) {
        config.audio.volume = min(max(vol, 0.0), 1.0)
        persistAndApply()
    }

    func fetchPendingFiles() {
        files.fetchPendingManual()
    }

    func cancelFileFetch() {
        files.cancelCurrentFetch()
    }

    func applySettings(_ updated: KMConfig) {
        let old = config
        var next = updated
        if next.layout.layout != old.layout.layout {
            next.layout.rev = KMConfig.nextRev(old.layout.rev)
        }
        if next.share.mouse != old.share.mouse || next.share.keyboard != old.share.keyboard {
            next.share.rev = KMConfig.nextRev(old.share.rev)
        }
        if next.audio.target != old.audio.target {
            next.audio.rev = KMConfig.nextRev(old.audio.rev)
        }
        config = next
        persistAndApply(
            sendLayout: next.layout.layout != old.layout.layout,
            sendShare: next.share.mouse != old.share.mouse || next.share.keyboard != old.share.keyboard,
            reconnectCheck: true
        )
    }

    func regenerateKey() {
        config.key = KMCrypto.newKeyHex()
        config.blockedPeers.removeAll()
        persistAndApply(reconnectCheck: true)
    }

    func refreshLocalIPs() {
        localIPs = localIPv4Addresses()
    }

    func requestAccessibilityPermission() {
        accessibilityGranted = MacInputController.checkAccessibility(prompt: true)
        if !accessibilityGranted,
           let url = URL(string: "x-apple.systempreferences:com.apple.preference.security?Privacy_Accessibility") {
            NSWorkspace.shared.open(url)
        }
        onStatusVisualChanged?()
    }

    // MARK: - Unified Peer View Builder (for WebBridge & Canvas helpers)

    func buildPeerRecords() -> (localNum: UInt8, meOne: Bool, localPos: NodePos, peers: [PeerSnapshotRecord]) {
        let localPos = config.canvas.nodes[config.nodeId] ?? NodePos(x: 0, y: 0, scale: 1.0)
        let localDesk = Desk(monitors: localMonitors.isEmpty ? [KMRect(l: 0, t: 0, r: 1512, b: 982)] : localMonitors)

        struct RawPeer {
            let id: String
            let name: String
            let configAddr: String
            let addr: String
            let connected: Bool
            let viaUsb: Bool
            let source: String
            let appVersion: String
            let caps: UInt32
            let monitors: [KMRect]
            let dpis: [UInt32]
            let orientations: [UInt16]
            let hiddenMonitors: [KMRect]
            let hiddenDpis: [UInt32]
            let hiddenOrientations: [UInt16]
            let monitorsKnown: Bool
            let lastError: String
        }

        var rawList: [RawPeer] = []
        var seenIds: Set<String> = []

        // 1) Configured peers first
        for cfgPeer in config.peers {
            let addrClean = cfgPeer.addr.trimmingCharacters(in: .whitespacesAndNewlines)
            let matchedLive: PeerInfo? = {
                if !cfgPeer.nodeId.isEmpty, let live = connectedPeers[cfgPeer.nodeId] {
                    return live
                }
                let cfgHost = addrClean.split(separator: ":").first.map(String.init) ?? addrClean
                return connectedPeers.values.first { !seenIds.contains($0.nodeId) && $0.peerIP == cfgHost }
            }()

            if let live = matchedLive {
                seenIds.insert(live.nodeId)
                rawList.append(RawPeer(
                    id: live.nodeId,
                    name: live.name,
                    configAddr: addrClean,
                    addr: live.addr,
                    connected: true,
                    viaUsb: live.viaUsb,
                    source: "configured",
                    appVersion: live.app,
                    caps: live.caps,
                    monitors: live.desk.monitors,
                    dpis: live.dpis,
                    orientations: live.orientations,
                    hiddenMonitors: live.hiddenMonitors,
                    hiddenDpis: live.hiddenDpis,
                    hiddenOrientations: live.hiddenOrientations,
                    monitorsKnown: !live.desk.isEmpty,
                    lastError: ""
                ))
            } else {
                let synthId = cfgPeer.nodeId.isEmpty ? "cfg:\(addrClean)" : cfgPeer.nodeId
                if seenIds.contains(synthId) { continue }
                seenIds.insert(synthId)
                let cached = peersCache[synthId]
                let displayName = !cfgPeer.name.isEmpty ? cfgPeer.name
                    : (cached?.name.isEmpty == false ? cached!.name : (addrClean.isEmpty ? "对方电脑" : addrClean))
                let mons = cached?.monitors ?? []
                let dpis = cached?.dpis ?? []
                let err = peerErrors[addrClean] ?? peerErrors[synthId] ?? ""
                rawList.append(RawPeer(
                    id: synthId,
                    name: displayName,
                    configAddr: addrClean,
                    addr: "",
                    connected: false,
                    viaUsb: false,
                    source: "configured",
                    appVersion: "",
                    caps: 0,
                    monitors: mons,
                    dpis: dpis,
                    orientations: cached?.orientations ?? [],
                    hiddenMonitors: cached?.hiddenMonitors ?? [],
                    hiddenDpis: cached?.hiddenDpis ?? [],
                    hiddenOrientations: cached?.hiddenOrientations ?? [],
                    monitorsKnown: !mons.isEmpty,
                    lastError: err
                ))
            }
        }

        // 2) Connected peers not listed in config.peers (discovered or inbound)
        for nid in connectedPeers.keys.sorted() where !seenIds.contains(nid) {
            guard let live = connectedPeers[nid] else { continue }
            seenIds.insert(nid)
            rawList.append(RawPeer(
                id: live.nodeId,
                name: live.name,
                configAddr: "",
                addr: live.addr,
                connected: true,
                viaUsb: live.viaUsb,
                source: live.source,
                appVersion: live.app,
                caps: live.caps,
                monitors: live.desk.monitors,
                dpis: live.dpis,
                orientations: live.orientations,
                hiddenMonitors: live.hiddenMonitors,
                hiddenDpis: live.hiddenDpis,
                hiddenOrientations: live.hiddenOrientations,
                monitorsKnown: !live.desk.isEmpty,
                lastError: ""
            ))
        }

        // 3) Gossip-discovered offline peers
        for nid in discoveredPeers.keys.sorted() where !seenIds.contains(nid) {
            guard let disc = discoveredPeers[nid] else { continue }
            seenIds.insert(nid)
            let cached = peersCache[nid]
            let mons = cached?.monitors ?? []
            let dpis = cached?.dpis ?? []
            rawList.append(RawPeer(
                id: nid,
                name: disc.name.isEmpty ? (cached?.name ?? nid) : disc.name,
                configAddr: "",
                addr: disc.addrs.first ?? "",
                connected: false,
                viaUsb: false,
                source: "discovered",
                appVersion: "",
                caps: KMProto.capMulti,
                monitors: mons,
                dpis: dpis,
                orientations: cached?.orientations ?? [],
                hiddenMonitors: cached?.hiddenMonitors ?? [],
                hiddenDpis: cached?.hiddenDpis ?? [],
                hiddenOrientations: cached?.hiddenOrientations ?? [],
                monitorsKnown: !mons.isEmpty,
                lastError: peerErrors[nid] ?? ""
            ))
        }

        // Deterministic display numbering 1..9 (#6)
        let localNum: UInt8
        let meOne: Bool
        var numMap: [String: UInt8] = [:]
        if rawList.count <= 1 {
            if config.num == 1 || config.num == 2 {
                localNum = config.num
                meOne = (config.num == 1)
            } else {
                meOne = (config.layout.side == .right || config.layout.side == .bottom)
                localNum = meOne ? 1 : 2
            }
            if let only = rawList.first {
                numMap[only.id] = (localNum == 1) ? 2 : 1
            }
        } else {
            var allIds = [config.nodeId]
            allIds.append(contentsOf: rawList.map(\.id))
            let sortedIds = allIds.sorted()
            for (idx, id) in sortedIds.enumerated() {
                numMap[id] = UInt8(min(idx + 1, 9))
            }
            localNum = numMap[config.nodeId] ?? 1
            meOne = (localNum == 1)
        }

        // Resolve canvas positions (using saved canvas positions, or fallback from layout / autoPlace)
        var placed: [String: NodePos] = [config.nodeId: localPos]
        var desksMap: [String: Desk] = [config.nodeId: localDesk]
        var results: [PeerSnapshotRecord] = []
        results.reserveCapacity(rawList.count)

        for r in rawList {
            let pDesk = Desk(monitors: r.monitors.isEmpty ? [KMRect(l: 0, t: 0, r: 1920, b: 1080)] : r.monitors)
            let pos: NodePos
            if let saved = config.canvas.nodes[r.id] {
                pos = saved
            } else if rawList.count == 1 {
                pos = CanvasLayout.peerPosFromLayout(mePos: localPos, mine: localDesk, peer: pDesk, layout: config.layout.layout)
            } else {
                pos = CanvasLayout.autoPlace(existing: placed, desks: desksMap)
            }
            placed[r.id] = pos
            desksMap[r.id] = pDesk

            results.append(PeerSnapshotRecord(
                id: r.id,
                num: numMap[r.id] ?? 2,
                name: r.name,
                configAddr: r.configAddr,
                addr: r.addr,
                connected: r.connected,
                viaUsb: r.viaUsb,
                source: r.source,
                appVersion: r.appVersion,
                caps: r.caps,
                supportsMulti: (r.caps & KMProto.capMulti) != 0,
                supportsUpd: (r.caps & KMProto.capUpdate) != 0,
                supportsMonitorShield: r.connected && (r.caps & KMProto.capMonitorShield) != 0,
                supportsRotate: r.connected && (r.caps & KMProto.capDisplayRotate) != 0,
                supportsCalibrate: r.connected && (r.caps & KMProto.capCalibrate) != 0,
                monitors: r.monitors,
                dpis: r.dpis,
                orientations: r.orientations,
                hiddenMonitors: r.hiddenMonitors,
                hiddenDpis: r.hiddenDpis,
                hiddenOrientations: r.hiddenOrientations,
                monitorsKnown: r.monitorsKnown,
                pos: pos,
                driving: drivingTargetId == r.id,
                drivenBy: drivenByNodeId == r.id,
                kbdOut: kbdOutTargetId == r.id,
                paused: config.isPeerPaused(r.id),
                lastError: r.lastError
            ))
        }

        return (localNum, meOne, localPos, results)
    }

    // MARK: - Internal Helpers

    private func primaryConnectedPeer() -> PeerInfo? {
        for p in config.peers {
            if !p.nodeId.isEmpty, let live = connectedPeers[p.nodeId] {
                return live
            }
        }
        return connectedPeers.keys.sorted().first.flatMap { connectedPeers[$0] }
    }

    private func allKnownDesks() -> [String: Desk] {
        var map: [String: Desk] = [:]
        map[config.nodeId] = Desk(monitors: localMonitors.isEmpty ? [KMRect(l: 0, t: 0, r: 1512, b: 982)] : localMonitors)
        for (nid, info) in connectedPeers where !info.desk.isEmpty {
            map[nid] = info.desk
        }
        for (nid, cached) in peersCache where map[nid] == nil && !cached.monitors.isEmpty {
            map[nid] = Desk(monitors: cached.monitors)
        }
        return map
    }

    private func syncLegacyLayoutFromCanvas() {
        let localPos = config.canvas.nodes[config.nodeId] ?? NodePos(x: 0, y: 0, scale: 1.0)
        let localDesk = Desk(monitors: localMonitors.isEmpty ? [KMRect(l: 0, t: 0, r: 1512, b: 982)] : localMonitors)
        let primaryId = primaryConnectedPeer()?.nodeId
            ?? config.peers.first.map { $0.nodeId.isEmpty ? "cfg:\($0.addr)" : $0.nodeId }
        guard let pid = primaryId, let pPos = config.canvas.nodes[pid] else { return }
        let pDesk = allKnownDesks()[pid] ?? Desk(monitors: [KMRect(l: 0, t: 0, r: 1920, b: 1080)])
        config.layout.layout = CanvasLayout.layoutFromCanvas(mePos: localPos, mine: localDesk, peerPos: pPos, peer: pDesk)
        config.layout.rev = KMConfig.nextRev(config.layout.rev)
    }

    private func mirrorLegacyAudioModeFromTarget() {
        let t = config.audio.target
        if t.isEmpty || t == "off" {
            config.audio.mode = .off
        } else if t == "all" {
            config.audio.setMode(.both)
        } else if t == config.nodeId {
            config.audio.setMode(.here)
        } else {
            config.audio.setMode(.there)
        }
    }

    private func mirrorLegacyAudioLastFromTarget() {
        let t = config.audio.lastTarget
        if t == "all" {
            config.audio.last = .both
        } else if t == config.nodeId {
            config.audio.last = .here
        } else if !t.isEmpty && t != "off" {
            config.audio.last = .there
        }
    }

    private func syncPrimaryPeerFields() {
        let primary = primaryConnectedPeer()
        connected = !connectedPeers.isEmpty
        if let p = primary {
            peerName = p.name
            peerAddr = p.addr
            peerApp = p.app
            peerCaps = p.caps
            peerMonitors = p.desk.monitors
            peerDPIs = p.dpis
            lastError = ""
        } else {
            peerCaps = 0
            peerAddr = ""
            peerApp = ""
            if let firstCfg = config.peers.first {
                let cid = firstCfg.nodeId.isEmpty ? "cfg:\(firstCfg.addr)" : firstCfg.nodeId
                if let cached = peersCache[cid] {
                    peerName = cached.name
                    peerMonitors = cached.monitors
                    peerDPIs = cached.dpis
                } else {
                    peerName = firstCfg.name
                }
            }
        }
    }

    private func persistAndApply(
        sendLayout: Bool = false,
        sendCanvas: Bool = false,
        sendShare: Bool = false,
        reconnectCheck: Bool = false
    ) {
        box.setConfig(config)
        try? config.save(to: configURL)
        input.updateConfig(config)
        if reconnectCheck {
            net.notifyConfigChanged()
        } else {
            if sendCanvas && !config.canvas.nodes.isEmpty {
                net.broadcast(.canvas(rev: config.canvas.rev, nodes: config.canvas.nodes), requireCaps: KMProto.capMulti)
            }
            if sendLayout {
                // Send legacy Layout to non-CAP_MULTI peers
                for (nid, info) in connectedPeers where (info.caps & KMProto.capMulti) == 0 {
                    net.send(to: nid, msg: .layout(side: config.layout.side, offset: config.layout.offset, scale: config.layout.scale, rev: config.layout.rev))
                }
            }
            if sendShare {
                net.broadcast(.share(mouse: config.share.mouse, kbd: config.share.keyboard, rev: config.share.rev), requireCaps: KMProto.capShare)
            }
        }
        onStatusVisualChanged?()
    }

    // MARK: - Internal Net Callbacks

    fileprivate func handleNetConnect(_ peer: PeerInfo) {
        let isNewConnect = (connectedPeers[peer.nodeId]?.sid != peer.sid)
        connectedPeers[peer.nodeId] = peer
        discoveredPeers.removeValue(forKey: peer.nodeId)
        peerErrors.removeValue(forKey: peer.nodeId)
        peerErrors.removeValue(forKey: peer.peerIP)

        box.setPeerConnected(nodeId: peer.nodeId, name: peer.name, caps: peer.caps)
        input.setPeerUp(nodeId: peer.nodeId, desk: peer.desk, caps: peer.caps)
        audio.sessionUp(nodeId: peer.nodeId, sid: peer.sid, peerId: peer.peerId, caps: peer.caps)
        files.sessionUp(peer: peer)
        if isNewConnect {
            clipboard.forgetSynced()
        }

        // Update persistent peer cache (peers.json + legacy peer.json)
        let cached = CachedPeerInfo(
            name: peer.name,
            monitors: peer.desk.monitors,
            dpis: peer.dpis,
            orientations: peer.orientations,
            hiddenMonitors: peer.hiddenMonitors,
            hiddenDpis: peer.hiddenDpis,
            hiddenOrientations: peer.hiddenOrientations,
            lastAddr: "\(peer.peerIP):\(peer.listenPort)"
        )
        peersCache[peer.nodeId] = cached
        PeerCacheStore.save(peersCache)
        if primaryConnectedPeer()?.nodeId == peer.nodeId {
            PeerCacheStore.savePrimaryLegacy(cached)
        }

        // Backfill nodeId/name into matching configured peer entry & migrate cfg:<addr> canvas/pause keys if present
        var cfgChanged = false
        var migratedPause = false
        if config.isPeerBlocked(nodeId: peer.nodeId, addr: peer.peerIP) {
            config.unblockPeer(nodeId: peer.nodeId, addr: peer.peerIP)
            cfgChanged = true
        }
        for i in config.peers.indices {
            let p = config.peers[i]
            let host = p.addr.split(separator: ":").first.map(String.init) ?? p.addr
            if p.nodeId == peer.nodeId || (p.nodeId.isEmpty && host == peer.peerIP) {
                let oldSynthKey = "cfg:\(p.addr)"
                if let oldPos = config.canvas.nodes.removeValue(forKey: oldSynthKey), config.canvas.nodes[peer.nodeId] == nil {
                    config.canvas.nodes[peer.nodeId] = oldPos
                    cfgChanged = true
                }
                if config.pausedPeers.remove(oldSynthKey) != nil {
                    let oldRev = config.pausedPeerRevs.removeValue(forKey: oldSynthKey) ?? 0
                    if !config.isPeerPaused(peer.nodeId) {
                        config.setPeerPaused(id: peer.nodeId, paused: true, rev: max(oldRev, config.peerPauseRev(peer.nodeId)))
                    }
                    migratedPause = true
                    cfgChanged = true
                } else if config.pausedPeerRevs.removeValue(forKey: oldSynthKey) != nil {
                    cfgChanged = true
                }
                if config.peers[i].nodeId != peer.nodeId || config.peers[i].name != peer.name {
                    config.peers[i].nodeId = peer.nodeId
                    config.peers[i].name = peer.name
                    cfgChanged = true
                }
                peerErrors.removeValue(forKey: p.addr)
            }
        }

        // Migrate legacy `audio.mode == .there` if target was empty
        if config.audio.target.isEmpty && config.audio.mode == .there {
            config.audio.target = peer.nodeId
            config.audio.lastTarget = peer.nodeId
            cfgChanged = true
        }

        // Ensure local exists on 2D canvas. Do NOT bump canvas.rev on speculative connect-time auto-placement:
        // CAP_MULTI peers sync via Msg.canvas LWW (and a node receiving Canvas without itself auto-places + bumps rev in handlePeerCanvas).
        let localId = config.nodeId
        if config.canvas.nodes[localId] == nil {
            config.canvas.nodes[localId] = NodePos(x: 0, y: 0, scale: 1.0)
            cfgChanged = true
        }
        if (peer.caps & KMProto.capMulti) == 0, config.canvas.nodes[peer.nodeId] == nil {
            let localPos = config.canvas.nodes[localId] ?? NodePos(x: 0, y: 0, scale: 1.0)
            let curLayout = config.layout.layout
            let localDesk = Desk(monitors: localMonitors.isEmpty ? [KMRect(l: 0, t: 0, r: 1512, b: 982)] : localMonitors)
            config.canvas.nodes[peer.nodeId] = CanvasLayout.peerPosFromLayout(
                mePos: localPos,
                mine: localDesk,
                peer: peer.desk.isEmpty ? Desk(monitors: [KMRect(l: 0, t: 0, r: 1920, b: 1080)]) : peer.desk,
                layout: curLayout
            )
            cfgChanged = true
        }

        if cfgChanged {
            box.setConfig(config)
            try? config.save(to: configURL)
            input.updateConfig(config)
        }

        if (peer.caps & KMProto.capMulti) != 0 {
            net.send(to: peer.nodeId, msg: .canvas(rev: config.canvas.rev, nodes: config.canvas.nodes))
        }
        if migratedPause, (peer.caps & KMProto.capPeerPause) != 0 {
            net.send(to: peer.nodeId, msg: .peerPause(paused: true, rev: config.peerPauseRev(peer.nodeId)))
        }

        syncPrimaryPeerFields()
        onStatusVisualChanged?()
    }

    fileprivate func handleNetDisconnect(nodeId: String, sid: UInt64, reason: String) {
        guard connectedPeers[nodeId]?.sid == sid else { return }
        connectedPeers.removeValue(forKey: nodeId)
        box.setPeerDisconnected(nodeId: nodeId)
        injector.endSession(sid)
        input.setPeerDown(nodeId: nodeId)
        audio.sessionDown(nodeId: nodeId, sid: sid)
        files.sessionDown(nodeId: nodeId, sid: sid)
        clipboard.forgetSynced()

        if drivingTargetId == nodeId { drivingTargetId = nil; driving = false }
        if drivenByNodeId == nodeId { drivenByNodeId = nil; driven = false }
        if kbdOutTargetId == nodeId { kbdOutTargetId = nil; kbdOut = false }
        if kbdInNodeId == nodeId { kbdInNodeId = nil; kbdIn = false }

        peerErrors[nodeId] = reason
        syncPrimaryPeerFields()
        if connectedPeers.isEmpty {
            lastError = reason
        }
        onStatusVisualChanged?()
    }

    fileprivate func handleNetError(addr: String, message: String) {
        if !addr.isEmpty {
            peerErrors[addr] = message
        }
        if connectedPeers.isEmpty {
            lastError = message
        }
        onStatusVisualChanged?()
    }

    fileprivate func handleDuplicateNodeId(peerIP: String) {
        let oldId = config.nodeId
        let newId = KMConfig.newNodeId()
        kmlog("检测到与 \(peerIP) 节点 ID 冲突，自动重新生成本机 node_id：\(oldId) → \(newId)")
        if let oldPos = config.canvas.nodes.removeValue(forKey: oldId) {
            config.canvas.nodes[newId] = oldPos
        } else {
            config.canvas.nodes[newId] = NodePos(x: 0, y: 0, scale: 1.0)
        }
        if config.audio.target == oldId { config.audio.target = newId }
        if config.audio.lastTarget == oldId { config.audio.lastTarget = newId }
        config.nodeId = newId
        config.canvas.rev = KMConfig.nextRev(config.canvas.rev)
        box.setConfig(config)
        try? config.save(to: configURL)
        input.updateConfig(config)
        net.disconnectAll(reason: "节点 ID 已自动更新，正在重连")
        net.notifyConfigChanged()
        onStatusVisualChanged?()
    }

    fileprivate func handlePeerGossip(fromNodeId _: String, peers list: [PeerGossip]) {
        var changed = false
        for p in list {
            let nid = KMProto.sanitizeName(p.nodeId.trimmingCharacters(in: .whitespacesAndNewlines))
            if nid.isEmpty || nid == config.nodeId || connectedPeers[nid] != nil { continue }
            let blocked = p.addrs.isEmpty
                ? config.isPeerBlocked(nodeId: nid)
                : p.addrs.contains { config.isPeerBlocked(nodeId: nid, addr: $0) }
            if blocked { continue }
            if config.peers.contains(where: { $0.nodeId == nid }) { continue }
            if var existing = discoveredPeers[nid] {
                if existing.name != p.name || existing.addrs != p.addrs {
                    existing.name = p.name
                    existing.addrs = p.addrs
                    discoveredPeers[nid] = existing
                    changed = true
                }
            } else {
                discoveredPeers[nid] = DiscoveredPeer(nodeId: nid, name: p.name, addrs: p.addrs)
                changed = true
            }
        }
        if changed {
            scheduleStateNotify()
        }
    }

    fileprivate func handlePeerCanvas(fromNodeId: String, rev: UInt64, nodes: [String: NodePos]) {
        let adopt = rev > config.canvas.rev
            || (rev == config.canvas.rev && nodes != config.canvas.nodes && config.nodeId < fromNodeId)

        if adopt {
            var nextNodes = nodes
            var nextRev = rev
            var autoPlacedSelf = false
            if nextNodes[config.nodeId] == nil {
                nextNodes[config.nodeId] = CanvasLayout.autoPlace(existing: nextNodes, desks: allKnownDesks())
                nextRev = KMConfig.nextRev(nextRev)
                autoPlacedSelf = true
            }
            config.canvas = CanvasConfig(rev: nextRev, nodes: nextNodes)
            syncLegacyLayoutFromCanvas()
            box.setConfig(config)
            try? config.save(to: configURL)
            input.updateConfig(config)

            // Gossip-relay to other CAP_MULTI peers (and back to sender if we auto-placed ourselves)
            net.broadcast(
                .canvas(rev: nextRev, nodes: nextNodes),
                requireCaps: KMProto.capMulti,
                excludeNodeId: autoPlacedSelf ? nil : fromNodeId
            )
            // Bridge to any legacy peer
            for (nid, info) in connectedPeers where (info.caps & KMProto.capMulti) == 0 {
                net.send(to: nid, msg: .layout(side: config.layout.side, offset: config.layout.offset, scale: config.layout.scale, rev: config.layout.rev))
            }
            kmlog("已同步多机画布排布（\(nextNodes.count) 台，rev=\(nextRev)）")
        } else if config.canvas.rev > rev || (config.canvas.rev == rev && config.canvas.nodes != nodes) {
            net.send(to: fromNodeId, msg: .canvas(rev: config.canvas.rev, nodes: config.canvas.nodes))
        }
    }

    fileprivate func handlePeerLayout(nodeId: String, layout: KMLinkCore.Layout, rev: UInt64) {
        // Ignore legacy Layout from CAP_MULTI peers (they sync exclusively via Msg.canvas).
        if let live = connectedPeers[nodeId], (live.caps & KMProto.capMulti) != 0 {
            return
        }
        let peerId = connectedPeers[nodeId]?.peerId ?? 0
        let adopt = rev > config.layout.rev
            || (rev == config.layout.rev && config.layout.layout != layout && peerId != 0 && KMProto.instanceId < peerId)
        guard adopt else { return }

        config.layout.layout = layout
        config.layout.rev = rev
        // Bridge legacy Layout into 2D canvas
        let localId = config.nodeId
        let localPos = config.canvas.nodes[localId] ?? NodePos(x: 0, y: 0, scale: 1.0)
        let localDesk = Desk(monitors: localMonitors.isEmpty ? [KMRect(l: 0, t: 0, r: 1512, b: 982)] : localMonitors)
        let peerDesk = allKnownDesks()[nodeId] ?? Desk(monitors: [KMRect(l: 0, t: 0, r: 1920, b: 1080)])
        config.canvas.nodes[localId] = localPos
        config.canvas.nodes[nodeId] = CanvasLayout.peerPosFromLayout(mePos: localPos, mine: localDesk, peer: peerDesk, layout: layout)
        config.canvas.rev = KMConfig.nextRev(config.canvas.rev)

        box.setConfig(config)
        try? config.save(to: configURL)
        input.updateConfig(config)
        net.broadcast(.canvas(rev: config.canvas.rev, nodes: config.canvas.nodes), requireCaps: KMProto.capMulti, excludeNodeId: nodeId)
        kmlog("已同步对端排布：对方在本机\(layout.side.labelZh)，错开 \(layout.offset)")
    }

    fileprivate func handlePeerShare(fromNodeId: String, mouse: Bool, keyboard: Bool, rev: UInt64) {
        let adopt = rev > config.share.rev
            || (rev == config.share.rev && (config.share.mouse != mouse || config.share.keyboard != keyboard) && config.nodeId < fromNodeId)
        if adopt {
            config.share = ShareConfig(mouse: mouse, keyboard: keyboard, rev: rev)
            box.setConfig(config)
            try? config.save(to: configURL)
            input.updateConfig(config)
            net.broadcast(.share(mouse: mouse, kbd: keyboard, rev: rev), requireCaps: KMProto.capShare, excludeNodeId: fromNodeId)
            kmlog("已同步对端开关：鼠标\(mouse ? "开" : "关") 键盘\(keyboard ? "开" : "关")")
            onStatusVisualChanged?()
        } else if config.share.mouse != mouse || config.share.keyboard != keyboard {
            net.send(to: fromNodeId, msg: .share(mouse: config.share.mouse, kbd: config.share.keyboard, rev: config.share.rev))
        }
    }

    fileprivate func handlePeerAudioRouteAdopted(target: String, rev: UInt64, fromNodeId: String?) {
        config.audio.setTarget(target)
        config.audio.rev = rev
        mirrorLegacyAudioModeFromTarget()
        box.setConfig(config)
        try? config.save(to: configURL)
        // Gossip-relay to other CAP_MULTI peers
        net.broadcast(.audioRoute(target: target, rev: rev), requireCaps: KMProto.capMulti, excludeNodeId: fromNodeId)
        onStatusVisualChanged?()
    }

    fileprivate func handlePeerRename(_ newName: String) {
        config.name = newName
        box.setConfig(config)
        try? config.save(to: configURL)
        net.sendHelloAndState(cfg: config)
        kmlog("本机名已更新为：\(newName)")
    }

    fileprivate func handleResolvedNum(_ num: UInt8) {
        config.num = num
        box.setConfig(config)
        try? config.save(to: configURL)
        net.sendHelloAndState(cfg: config)
    }

    fileprivate func handlePeerPause(fromNodeId: String, paused: Bool, rev: UInt64) {
        let curPaused = config.isPeerPaused(fromNodeId)
        let curRev = config.peerPauseRev(fromNodeId)
        let adopt = rev > curRev || (rev == curRev && paused != curPaused && config.nodeId < fromNodeId)
        if adopt {
            config.setPeerPaused(id: fromNodeId, paused: paused, rev: rev)
            box.setConfig(config)
            try? config.save(to: configURL)
            input.updateConfig(config)
            if paused {
                injector.evictPeer(nodeId: fromNodeId)
            } else {
                clipboard.forgetSynced()
            }
            kmlog("已同步对端单机暂停：\(fromNodeId) → \(paused ? "已暂停" : "已恢复")")
            onStatusVisualChanged?()
        } else if curRev > rev || (curRev == rev && curPaused != paused) {
            net.send(to: fromNodeId, msg: .peerPause(paused: curPaused, rev: curRev))
        }
    }

    // MARK: - Fast-Path Non-MainActor Dispatch Helpers

    fileprivate nonisolated func dispatchEnter(nodeId: String, sid: UInt64, epoch: UInt32, x: Int32, y: Int32, prev: UInt32) {
        injector.enter(nodeId: nodeId, sid: sid, epoch: epoch, x: x, y: y, prev: prev)
    }

    fileprivate nonisolated func dispatchLeave(sid: UInt64, epoch: UInt32) {
        injector.leave(sid: sid, epoch: epoch)
    }

    fileprivate nonisolated func dispatchMove(sid: UInt64, epoch: UInt32, seq: UInt32, x: Int32, y: Int32, t: UInt32) {
        injector.moved(sid: sid, epoch: epoch, seq: seq, x: x, y: y, t: t)
    }

    fileprivate nonisolated func dispatchButton(sid: UInt64, epoch: UInt32, x: Int32, y: Int32, button: MouseButton, down: Bool) {
        injector.button(sid: sid, epoch: epoch, x: x, y: y, button: button, down: down)
    }

    fileprivate nonisolated func dispatchWheel(sid: UInt64, epoch: UInt32, x: Int32, y: Int32, delta: Int32, horizontal: Bool) {
        injector.wheel(sid: sid, epoch: epoch, x: x, y: y, delta: delta, horizontal: horizontal)
    }

    fileprivate nonisolated func dispatchKey(sid: UInt64, epoch: UInt32, scan: UInt16, ext: Bool, vk: UInt16, down: Bool) {
        injector.key(sid: sid, epoch: epoch, scan: scan, ext: ext, vk: vk, down: down)
    }

    fileprivate nonisolated func dispatchYield(nodeId: String, epoch: UInt32) {
        input.handleYield(nodeId: nodeId, epoch: epoch)
    }

    fileprivate nonisolated func dispatchActive(nodeId: String, epoch: UInt32) {
        input.handlePeerActive(nodeId: nodeId, epoch: epoch)
    }

    fileprivate nonisolated func dispatchKbdEnter(nodeId: String, sid: UInt64, epoch: UInt32, prev: UInt32) {
        injector.kbdEnter(nodeId: nodeId, sid: sid, epoch: epoch, prev: prev)
    }

    fileprivate nonisolated func dispatchKbdLeave(sid: UInt64, epoch: UInt32) {
        injector.kbdLeave(sid: sid, epoch: epoch)
    }

    fileprivate nonisolated func dispatchAudioMode(nodeId: String, sid: UInt64, peerId: UInt64, mode: String, rev: UInt64) {
        audio.handlePeerAudioMode(nodeId: nodeId, sid: sid, peerId: peerId, modeStr: mode, rev: rev)
    }

    fileprivate nonisolated func dispatchAudioRoute(nodeId: String, sid: UInt64, target: String, rev: UInt64) {
        audio.handlePeerAudioRoute(nodeId: nodeId, sid: sid, target: target, rev: rev)
    }

    fileprivate nonisolated func dispatchAudioAck(nodeId: String, sid: UInt64, playing: Bool) {
        audio.handlePeerAudioAck(nodeId: nodeId, sid: sid, playing: playing)
    }

    fileprivate nonisolated func dispatchAudioPacket(nodeId: String, sid: UInt64, plain: Data, arriveUs: UInt32) {
        audio.handleIncomingPacket(nodeId: nodeId, sid: sid, plain: plain, arriveUs: arriveUs)
    }

    fileprivate nonisolated func dispatchSessionUp(_ peer: PeerInfo) {
        box.setPeerConnected(nodeId: peer.nodeId, name: peer.name, caps: peer.caps)
        files.sessionUp(peer: peer)
    }

    fileprivate nonisolated func dispatchClipFiles(fromNodeId: String, summary: FileSummary) {
        guard !box.getConfig().isPeerPaused(fromNodeId) else { return }
        if box.isPaused() {
            clipboard.forgetSynced()
            net.send(to: fromNodeId, msg: .clipForget)
            return
        }
        files.handleRemoteClipFiles(fromNodeId: fromNodeId, summary: summary)
    }

    fileprivate nonisolated func dispatchFileDial(nodeId: String, sid: UInt64) {
        files.handleFileDial(nodeId: nodeId, sid: sid)
    }

    fileprivate nonisolated func dispatchAcceptFileSocket(fd: Int32) -> Bool {
        files.acceptInbound(fd: fd)
    }

    fileprivate nonisolated func dispatchStale(nodeId: String, sid: UInt64) {
        injector.stale(sid)
        input.handlePeerStale(nodeId: nodeId)
    }

    fileprivate nonisolated func dispatchGoHome(nodeId: String) {
        input.goHome(nodeId: nodeId)
    }

    fileprivate nonisolated func dispatchClipText(fromNodeId: String, text: String) {
        guard !box.getConfig().isPeerPaused(fromNodeId) else { return }
        if box.isPaused() {
            clipboard.forgetSynced()
            net.send(to: fromNodeId, msg: .clipForget)
            return
        }
        let name = box.peerName(for: fromNodeId)
        clipboard.applyIncomingText(fromNodeId: fromNodeId, fromName: name, text: text)
    }

    fileprivate nonisolated func dispatchClipImage(fromNodeId: String, dib: Data) {
        guard !box.getConfig().isPeerPaused(fromNodeId) else { return }
        if box.isPaused() {
            clipboard.forgetSynced()
            net.send(to: fromNodeId, msg: .clipForget)
            return
        }
        let name = box.peerName(for: fromNodeId)
        clipboard.applyIncomingImage(fromNodeId: fromNodeId, fromName: name, dib: dib)
    }

    fileprivate nonisolated func dispatchClipForget() {
        clipboard.forgetSynced()
    }
}

private final class NetBridge: NetSessionDelegate, @unchecked Sendable {
    private let box: ConfigBox
    weak var owner: KMLinkController?

    init(box: ConfigBox) {
        self.box = box
    }

    func localDeskAndDPIs() -> (Desk, [UInt32]) { box.getDeskAndDPIs() }
    func localHiddenMonitorsAndDPIs() -> ([KMRect], [UInt32]) { box.getHiddenMonitorsAndDPIs() }
    func localOrientations() -> ([UInt16], [UInt16]) { box.getOrientations() }
    func currentConfig() -> KMConfig { box.getConfig() }

    func netDidConnect(_ peer: PeerInfo) {
        owner?.dispatchSessionUp(peer)
        Task { @MainActor [weak owner] in owner?.handleNetConnect(peer) }
    }

    func netDidDisconnect(nodeId: String, sid: UInt64, reason: String) {
        Task { @MainActor [weak owner] in owner?.handleNetDisconnect(nodeId: nodeId, sid: sid, reason: reason) }
    }

    func netDidError(addr: String, message: String) {
        Task { @MainActor [weak owner] in owner?.handleNetError(addr: addr, message: message) }
    }

    func netDidDetectDuplicateNodeId(peerIP: String) {
        Task { @MainActor [weak owner] in owner?.handleDuplicateNodeId(peerIP: peerIP) }
    }

    func netDidReceiveLayout(nodeId: String, layout: KMLinkCore.Layout, rev: UInt64) {
        Task { @MainActor [weak owner] in owner?.handlePeerLayout(nodeId: nodeId, layout: layout, rev: rev) }
    }

    func netDidReceiveCanvas(fromNodeId: String, rev: UInt64, nodes: [String: NodePos]) {
        Task { @MainActor [weak owner] in owner?.handlePeerCanvas(fromNodeId: fromNodeId, rev: rev, nodes: nodes) }
    }

    func netDidReceivePeers(fromNodeId: String, peers: [PeerGossip]) {
        Task { @MainActor [weak owner] in owner?.handlePeerGossip(fromNodeId: fromNodeId, peers: peers) }
    }

    func netDidReceiveShare(fromNodeId: String, mouse: Bool, keyboard: Bool, rev: UInt64) {
        Task { @MainActor [weak owner] in owner?.handlePeerShare(fromNodeId: fromNodeId, mouse: mouse, keyboard: keyboard, rev: rev) }
    }

    func netDidReceiveRename(fromNodeId _: String, name: String) {
        Task { @MainActor [weak owner] in owner?.handlePeerRename(name) }
    }

    func netDidResolveNum(_ num: UInt8) {
        Task { @MainActor [weak owner] in owner?.handleResolvedNum(num) }
    }

    func netDidReceiveEnter(nodeId: String, sid: UInt64, epoch: UInt32, x: Int32, y: Int32, prev: UInt32) {
        owner?.dispatchEnter(nodeId: nodeId, sid: sid, epoch: epoch, x: x, y: y, prev: prev)
    }

    func netDidReceiveLeave(nodeId _: String, sid: UInt64, epoch: UInt32) {
        owner?.dispatchLeave(sid: sid, epoch: epoch)
    }

    func netDidReceiveMove(nodeId _: String, sid: UInt64, epoch: UInt32, seq: UInt32, x: Int32, y: Int32, t: UInt32) {
        owner?.dispatchMove(sid: sid, epoch: epoch, seq: seq, x: x, y: y, t: t)
    }

    func netDidReceiveButton(nodeId _: String, sid: UInt64, epoch: UInt32, x: Int32, y: Int32, button: MouseButton, down: Bool) {
        owner?.dispatchButton(sid: sid, epoch: epoch, x: x, y: y, button: button, down: down)
    }

    func netDidReceiveWheel(nodeId _: String, sid: UInt64, epoch: UInt32, x: Int32, y: Int32, delta: Int32, horizontal: Bool) {
        owner?.dispatchWheel(sid: sid, epoch: epoch, x: x, y: y, delta: delta, horizontal: horizontal)
    }

    func netDidReceiveKey(nodeId _: String, sid: UInt64, epoch: UInt32, scan: UInt16, ext: Bool, vk: UInt16, down: Bool) {
        owner?.dispatchKey(sid: sid, epoch: epoch, scan: scan, ext: ext, vk: vk, down: down)
    }

    func netDidReceiveYield(nodeId: String, epoch: UInt32) {
        owner?.dispatchYield(nodeId: nodeId, epoch: epoch)
    }

    func netDidReceiveActive(nodeId: String, epoch: UInt32) {
        owner?.dispatchActive(nodeId: nodeId, epoch: epoch)
    }

    func netDidReceiveKbdEnter(nodeId: String, sid: UInt64, epoch: UInt32, prev: UInt32) {
        owner?.dispatchKbdEnter(nodeId: nodeId, sid: sid, epoch: epoch, prev: prev)
    }

    func netDidReceiveKbdLeave(nodeId _: String, sid: UInt64, epoch: UInt32) {
        owner?.dispatchKbdLeave(sid: sid, epoch: epoch)
    }

    func netDidReceiveAudioMode(nodeId: String, sid: UInt64, peerId: UInt64, mode: String, rev: UInt64) {
        owner?.dispatchAudioMode(nodeId: nodeId, sid: sid, peerId: peerId, mode: mode, rev: rev)
    }

    func netDidReceiveAudioRoute(nodeId: String, sid: UInt64, target: String, rev: UInt64) {
        owner?.dispatchAudioRoute(nodeId: nodeId, sid: sid, target: target, rev: rev)
    }

    func netDidReceiveAudioAck(nodeId: String, sid: UInt64, playing: Bool) {
        owner?.dispatchAudioAck(nodeId: nodeId, sid: sid, playing: playing)
    }

    func netDidReceiveAudioPacket(nodeId: String, sid: UInt64, plain: Data, arriveUs: UInt32) {
        owner?.dispatchAudioPacket(nodeId: nodeId, sid: sid, plain: plain, arriveUs: arriveUs)
    }

    func netDidReceiveClipFiles(fromNodeId: String, summary: FileSummary) {
        owner?.dispatchClipFiles(fromNodeId: fromNodeId, summary: summary)
    }

    func netDidReceiveFileDial(nodeId: String, sid: UInt64) {
        owner?.dispatchFileDial(nodeId: nodeId, sid: sid)
    }

    func netDidAcceptFileSocket(fd: Int32) -> Bool {
        owner?.dispatchAcceptFileSocket(fd: fd) ?? false
    }

    func netDidStale(nodeId: String, sid: UInt64) {
        owner?.dispatchStale(nodeId: nodeId, sid: sid)
    }

    func netDidGoHome(nodeId: String, sid _: UInt64) {
        owner?.dispatchGoHome(nodeId: nodeId)
    }

    func netDidReceiveClipText(fromNodeId: String, text: String) {
        owner?.dispatchClipText(fromNodeId: fromNodeId, text: text)
    }

    func netDidReceiveClipImage(fromNodeId: String, dib: Data, format _: UInt32) {
        owner?.dispatchClipImage(fromNodeId: fromNodeId, dib: dib)
    }

    func netDidReceivePeerPause(fromNodeId: String, paused: Bool, rev: UInt64) {
        Task { @MainActor [weak owner] in owner?.handlePeerPause(fromNodeId: fromNodeId, paused: paused, rev: rev) }
    }

    func netDidReceiveSetMonitorHidden(fromNodeId: String, key: String, hidden: Bool, restoreAll: Bool) {
        Task { @MainActor [weak owner] in
            owner?.handlePeerSetMonitorHidden(fromNodeId: fromNodeId, key: key, hidden: hidden, restoreAll: restoreAll)
        }
    }

    func netDidReceiveCalibrate(fromNodeId: String, msg: Msg) {
        Task { @MainActor [weak owner] in
            owner?.handlePeerCalibrate(fromNodeId: fromNodeId, msg: msg)
        }
    }

    func netDidReceiveCalibrateLocal(fromNodeId _: String, axis: String) {
        Task { @MainActor [weak owner] in
            owner?.handlePeerCalibrateLocal(axis: axis)
        }
    }

    func netDidReceiveClipForget(fromNodeId _: String) {
        owner?.dispatchClipForget()
    }
}
