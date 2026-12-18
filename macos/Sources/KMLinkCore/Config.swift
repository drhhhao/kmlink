import Foundation

public struct LayoutConfig: Codable, Equatable, Sendable {
    public var side: Side
    public var offset: Int32
    public var scale: Double
    public var rev: UInt64

    public init(side: Side = .right, offset: Int32 = 0, scale: Double = 1.0, rev: UInt64 = 0) {
        self.side = side
        self.offset = offset
        self.scale = scale
        self.rev = rev
    }

    public var layout: Layout {
        get { Layout(side: side, offset: offset, scale: scale) }
        set {
            side = newValue.side
            offset = newValue.offset
            scale = newValue.scale
        }
    }
}

public struct PeerCfg: Codable, Equatable, Hashable, Sendable {
    public var addr: String
    public var nodeId: String
    public var name: String

    public init(addr: String, nodeId: String = "", name: String = "") {
        self.addr = addr
        self.nodeId = nodeId
        self.name = name
    }

    private enum CodingKeys: String, CodingKey {
        case addr
        case nodeId = "node_id"
        case name
    }

    public init(from decoder: Decoder) throws {
        let c = try decoder.container(keyedBy: CodingKeys.self)
        self.addr = try c.decodeIfPresent(String.self, forKey: .addr) ?? ""
        self.nodeId = try c.decodeIfPresent(String.self, forKey: .nodeId) ?? ""
        self.name = try c.decodeIfPresent(String.self, forKey: .name) ?? ""
    }
}

public struct BlockedPeer: Codable, Equatable, Hashable, Sendable {
    public var nodeId: String
    public var name: String
    public var addr: String
    public var source: String
    public var hidden: Bool

    public init(
        nodeId: String = "",
        name: String = "",
        addr: String = "",
        source: String = "discovered",
        hidden: Bool = false
    ) {
        self.nodeId = nodeId
        self.name = name
        self.addr = addr
        self.source = source
        self.hidden = hidden
    }

    private enum CodingKeys: String, CodingKey {
        case nodeId = "node_id"
        case name, addr, source, hidden
    }

    public init(from decoder: Decoder) throws {
        let c = try decoder.container(keyedBy: CodingKeys.self)
        self.nodeId = try c.decodeIfPresent(String.self, forKey: .nodeId) ?? ""
        self.name = try c.decodeIfPresent(String.self, forKey: .name) ?? ""
        self.addr = try c.decodeIfPresent(String.self, forKey: .addr) ?? ""
        self.source = try c.decodeIfPresent(String.self, forKey: .source) ?? "discovered"
        self.hidden = try c.decodeIfPresent(Bool.self, forKey: .hidden) ?? false
    }
}

public struct CanvasConfig: Codable, Equatable, Sendable {
    public var rev: UInt64
    public var nodes: [String: NodePos]

    public init(rev: UInt64 = 0, nodes: [String: NodePos] = [:]) {
        self.rev = rev
        self.nodes = nodes
    }

    private enum CodingKeys: String, CodingKey {
        case rev, nodes
    }

    public init(from decoder: Decoder) throws {
        let c = try decoder.container(keyedBy: CodingKeys.self)
        self.rev = try c.decodeIfPresent(UInt64.self, forKey: .rev) ?? 0
        self.nodes = try c.decodeIfPresent([String: NodePos].self, forKey: .nodes) ?? [:]
    }
}

public struct ShareConfig: Codable, Equatable, Sendable {
    public var mouse: Bool
    public var keyboard: Bool
    public var rev: UInt64

    public init(mouse: Bool = true, keyboard: Bool = true, rev: UInt64 = 0) {
        self.mouse = mouse
        self.keyboard = keyboard
        self.rev = rev
    }
}

public struct InputConfig: Codable, Equatable, Sendable {
    public var speed: Double
    /// Smart modifier mapping: true swaps Win Ctrl <-> Mac Command; false maps physically 1:1.
    public var smartModifiers: Bool
    /// macOS CGKeyCode for pause / force-return hotkey (default 0x64 = F8).
    public var pauseHotkeyCode: UInt16
    /// Reverse vertical/horizontal wheel direction for natural scrolling preference.
    public var invertWheel: Bool
    /// Keyboard follows last active mouse across machines (CAP_KBD).
    public var kbdFollow: Bool

    public init(
        speed: Double = 1.0,
        smartModifiers: Bool = true,
        pauseHotkeyCode: UInt16 = 0x64,
        invertWheel: Bool = false,
        kbdFollow: Bool = true
    ) {
        self.speed = speed
        self.smartModifiers = smartModifiers
        self.pauseHotkeyCode = pauseHotkeyCode
        self.invertWheel = invertWheel
        self.kbdFollow = kbdFollow
    }

    private enum CodingKeys: String, CodingKey {
        case speed, smartModifiers, pauseHotkeyCode, invertWheel, kbdFollow
    }

    public init(from decoder: Decoder) throws {
        let c = try decoder.container(keyedBy: CodingKeys.self)
        self.speed = try c.decodeIfPresent(Double.self, forKey: .speed) ?? 1.0
        self.smartModifiers = try c.decodeIfPresent(Bool.self, forKey: .smartModifiers) ?? true
        self.pauseHotkeyCode = try c.decodeIfPresent(UInt16.self, forKey: .pauseHotkeyCode) ?? 0x64
        self.invertWheel = try c.decodeIfPresent(Bool.self, forKey: .invertWheel) ?? false
        self.kbdFollow = try c.decodeIfPresent(Bool.self, forKey: .kbdFollow) ?? true
    }
}

public struct ClipboardConfig: Codable, Equatable, Sendable {
    public var enabled: Bool
    public var images: Bool
    public var files: Bool
    public var maxTextKB: UInt32
    public var maxImageMB: UInt32
    /// Maximum total size (MB) to auto-prefetch incoming copied files into local pasteboard cache.
    public var maxFileAutoFetchMB: UInt32

    public init(
        enabled: Bool = true,
        images: Bool = true,
        files: Bool = true,
        maxTextKB: UInt32 = 1024,
        maxImageMB: UInt32 = 32,
        maxFileAutoFetchMB: UInt32 = 200
    ) {
        self.enabled = enabled
        self.images = images
        self.files = files
        self.maxTextKB = maxTextKB
        self.maxImageMB = maxImageMB
        self.maxFileAutoFetchMB = maxFileAutoFetchMB
    }

    private enum CodingKeys: String, CodingKey {
        case enabled, images, files, maxTextKB, maxImageMB, maxFileAutoFetchMB
    }

    public init(from decoder: Decoder) throws {
        let c = try decoder.container(keyedBy: CodingKeys.self)
        self.enabled = try c.decodeIfPresent(Bool.self, forKey: .enabled) ?? true
        self.images = try c.decodeIfPresent(Bool.self, forKey: .images) ?? true
        self.files = try c.decodeIfPresent(Bool.self, forKey: .files) ?? true
        self.maxTextKB = try c.decodeIfPresent(UInt32.self, forKey: .maxTextKB) ?? 1024
        self.maxImageMB = try c.decodeIfPresent(UInt32.self, forKey: .maxImageMB) ?? 32
        self.maxFileAutoFetchMB = try c.decodeIfPresent(UInt32.self, forKey: .maxFileAutoFetchMB) ?? 200
    }
}

/// Audio routing mode from local machine's perspective (matches Rust `config::AudioMode`).
public enum AudioMode: String, Codable, CaseIterable, Equatable, Sendable {
    case off
    /// Receive & play peer audio locally (do not send local audio).
    case here
    /// Send local audio to peer & mute local speakers when peer confirms playback.
    case there
    /// Mix and play both machines' audio on both sides.
    case both

    public static func parse(_ s: String) -> AudioMode {
        AudioMode(rawValue: s.trimmingCharacters(in: .whitespacesAndNewlines).lowercased()) ?? .off
    }

    public var sendsLocal: Bool { self == .there || self == .both }
    public var playsPeer: Bool { self == .here || self == .both }

    public func mirrored() -> AudioMode {
        switch self {
        case .here: return .there
        case .there: return .here
        default: return self
        }
    }

    public var labelZh: String {
        switch self {
        case .off: return "关闭"
        case .here: return "本机听"
        case .there: return "对方听"
        case .both: return "两台放"
        }
    }
}

public struct AudioConfig: Codable, Equatable, Sendable {
    public var mode: AudioMode
    public var last: AudioMode
    public var rev: UInt64
    /// Remote audio playback volume (0.0 ... 1.0).
    public var volume: Float
    /// Multi-PC audio routing target: "off" | "all" | "<node_id>".
    public var target: String
    /// Last non-off multi-PC audio target: "all" | "<node_id>".
    public var lastTarget: String

    public init(
        mode: AudioMode = .off,
        last: AudioMode = .both,
        rev: UInt64 = 0,
        volume: Float = 1.0,
        target: String = "off",
        lastTarget: String = "all"
    ) {
        self.mode = mode
        self.last = last
        self.rev = rev
        self.volume = volume
        self.target = target
        self.lastTarget = lastTarget
    }

    public mutating func setMode(_ m: AudioMode) {
        mode = m
        if m != .off { last = m }
    }

    public var onMode: AudioMode {
        last == .off ? .both : last
    }

    public mutating func setTarget(_ t: String) {
        let clean = t.trimmingCharacters(in: .whitespacesAndNewlines)
        target = clean.isEmpty ? "off" : clean
        if target != "off" {
            lastTarget = target
        }
    }

    public var onTarget: String {
        (lastTarget.isEmpty || lastTarget == "off") ? "all" : lastTarget
    }

    private enum CodingKeys: String, CodingKey {
        case mode, last, rev, volume, target
        case lastTarget = "last_target"
    }

    public init(from decoder: Decoder) throws {
        let c = try decoder.container(keyedBy: CodingKeys.self)
        self.mode = try c.decodeIfPresent(AudioMode.self, forKey: .mode) ?? .off
        self.last = try c.decodeIfPresent(AudioMode.self, forKey: .last) ?? .both
        self.rev = try c.decodeIfPresent(UInt64.self, forKey: .rev) ?? 0
        self.volume = try c.decodeIfPresent(Float.self, forKey: .volume) ?? 1.0
        if let t = try c.decodeIfPresent(String.self, forKey: .target), !t.isEmpty {
            self.target = t
        } else {
            switch self.mode {
            case .off: self.target = "off"
            case .both: self.target = "all"
            case .here, .there: self.target = ""
            }
        }
        if let lt = try c.decodeIfPresent(String.self, forKey: .lastTarget), !lt.isEmpty {
            self.lastTarget = lt
        } else {
            self.lastTarget = (self.target != "off" && !self.target.isEmpty) ? self.target : "all"
        }
    }
}

public struct KMConfig: Codable, Equatable, Sendable {
    public static let defaultPort: UInt16 = 47900

    public var nodeId: String
    public var name: String
    public var port: UInt16
    public var peer: String
    public var peers: [PeerCfg]
    public var key: String
    public var layout: LayoutConfig
    public var canvas: CanvasConfig
    public var input: InputConfig
    public var clipboard: ClipboardConfig
    public var audio: AudioConfig
    public var share: ShareConfig
    public var num: UInt8
    public var pausedPeers: Set<String>
    public var pausedPeerRevs: [String: UInt64]
    public var blockedPeers: [BlockedPeer]
    public var hiddenMonitors: Set<String>

    public init(
        nodeId: String = KMConfig.newNodeId(),
        name: String = Self.defaultComputerName(),
        port: UInt16 = defaultPort,
        peer: String = "",
        peers: [PeerCfg]? = nil,
        key: String = KMCrypto.newKeyHex(),
        layout: LayoutConfig = LayoutConfig(),
        canvas: CanvasConfig = CanvasConfig(),
        input: InputConfig = InputConfig(),
        clipboard: ClipboardConfig = ClipboardConfig(),
        audio: AudioConfig = AudioConfig(),
        share: ShareConfig = ShareConfig(),
        num: UInt8 = 0,
        pausedPeers: Set<String> = [],
        pausedPeerRevs: [String: UInt64] = [:],
        blockedPeers: [BlockedPeer] = [],
        hiddenMonitors: Set<String> = []
    ) {
        let cleanNodeId = nodeId.trimmingCharacters(in: .whitespacesAndNewlines)
        self.nodeId = cleanNodeId.isEmpty ? Self.newNodeId() : cleanNodeId
        self.name = name
        self.port = port
        let trimmedPeer = peer.trimmingCharacters(in: .whitespacesAndNewlines)
        if let providedPeers = peers {
            self.peers = providedPeers
            self.peer = providedPeers.first?.addr ?? trimmedPeer
        } else if !trimmedPeer.isEmpty {
            self.peers = [PeerCfg(addr: trimmedPeer)]
            self.peer = trimmedPeer
        } else {
            self.peers = []
            self.peer = ""
        }
        self.key = key
        self.layout = layout
        self.canvas = canvas
        self.input = input
        self.clipboard = clipboard
        self.audio = audio
        self.share = share
        self.num = num
        self.pausedPeers = pausedPeers
        self.pausedPeerRevs = pausedPeerRevs
        self.blockedPeers = blockedPeers
        self.hiddenMonitors = hiddenMonitors
    }

    private enum CodingKeys: String, CodingKey {
        case nodeId = "node_id"
        case name, port, peer, peers, key, layout, canvas, input, clipboard, audio, share, num
        case pausedPeers = "paused_peers"
        case pausedPeerRevs = "paused_peer_revs"
        case blockedPeers = "blocked_peers"
        case hiddenMonitors = "hidden_monitors"
    }

    public init(from decoder: Decoder) throws {
        let c = try decoder.container(keyedBy: CodingKeys.self)
        let rawNodeId = (try c.decodeIfPresent(String.self, forKey: .nodeId) ?? "").trimmingCharacters(in: .whitespacesAndNewlines)
        self.nodeId = rawNodeId.isEmpty ? Self.newNodeId() : KMProto.sanitizeName(rawNodeId)
        self.name = try c.decodeIfPresent(String.self, forKey: .name) ?? Self.defaultComputerName()
        self.port = try c.decodeIfPresent(UInt16.self, forKey: .port) ?? Self.defaultPort
        self.peer = (try c.decodeIfPresent(String.self, forKey: .peer) ?? "").trimmingCharacters(in: .whitespacesAndNewlines)
        if let decodedPeers = try c.decodeIfPresent([PeerCfg].self, forKey: .peers) {
            self.peers = decodedPeers
        } else if !self.peer.isEmpty {
            self.peers = [PeerCfg(addr: self.peer)]
        } else {
            self.peers = []
        }
        self.key = try c.decodeIfPresent(String.self, forKey: .key) ?? KMCrypto.newKeyHex()
        self.layout = try c.decodeIfPresent(LayoutConfig.self, forKey: .layout) ?? LayoutConfig()
        self.canvas = try c.decodeIfPresent(CanvasConfig.self, forKey: .canvas) ?? CanvasConfig()
        self.input = try c.decodeIfPresent(InputConfig.self, forKey: .input) ?? InputConfig()
        self.clipboard = try c.decodeIfPresent(ClipboardConfig.self, forKey: .clipboard) ?? ClipboardConfig()
        var aud = try c.decodeIfPresent(AudioConfig.self, forKey: .audio) ?? AudioConfig()
        if aud.target.isEmpty {
            if aud.mode == .here {
                aud.target = self.nodeId
                aud.lastTarget = self.nodeId
            } else if aud.mode == .off {
                aud.target = "off"
            }
        }
        self.audio = aud
        self.share = try c.decodeIfPresent(ShareConfig.self, forKey: .share) ?? ShareConfig()
        self.num = try c.decodeIfPresent(UInt8.self, forKey: .num) ?? 0
        self.pausedPeers = try c.decodeIfPresent(Set<String>.self, forKey: .pausedPeers) ?? []
        self.pausedPeerRevs = try c.decodeIfPresent([String: UInt64].self, forKey: .pausedPeerRevs) ?? [:]
        self.blockedPeers = try c.decodeIfPresent([BlockedPeer].self, forKey: .blockedPeers) ?? []
        self.hiddenMonitors = Set(try c.decodeIfPresent([String].self, forKey: .hiddenMonitors) ?? [])
    }

    public static func monitorKey(_ r: KMRect) -> String {
        "\(r.l),\(r.t),\(r.r),\(r.b)"
    }

    /// Splits OS-reported monitors (with DPIs & orientations) into active & hidden sets, strictly keeping ≥ 1 active monitor.
    public static func splitMonitorsFull(
        monitors: [KMRect],
        dpis: [UInt32],
        orientations: [UInt16],
        hiddenKeys: Set<String>
    ) -> (
        activeDesk: Desk,
        activeDpis: [UInt32],
        activeOrientations: [UInt16],
        hiddenMonitors: [KMRect],
        hiddenDpis: [UInt32],
        hiddenOrientations: [UInt16]
    ) {
        let fullO: [UInt16] = monitors.indices.map { i in
            KMProto.sanitizeOrientation(i < orientations.count ? orientations[i] : 0)
        }
        if hiddenKeys.isEmpty || monitors.count <= 1 {
            return (Desk(monitors: monitors), dpis, fullO, [], [], [])
        }
        var actR: [KMRect] = []
        var actD: [UInt32] = []
        var actO: [UInt16] = []
        var hidR: [KMRect] = []
        var hidD: [UInt32] = []
        var hidO: [UInt16] = []
        for (i, r) in monitors.enumerated() {
            let d: UInt32 = i < dpis.count ? dpis[i] : 96
            let o: UInt16 = fullO[i]
            if hiddenKeys.contains(monitorKey(r)) {
                hidR.append(r)
                hidD.append(d)
                hidO.append(o)
            } else {
                actR.append(r)
                actD.append(d)
                actO.append(o)
            }
        }
        if actR.isEmpty {
            return (Desk(monitors: monitors), dpis, fullO, [], [], [])
        }
        return (Desk(monitors: actR), actD, actO, hidR, hidD, hidO)
    }

    /// Splits OS-reported monitors into active & hidden sets, strictly keeping at least 1 active monitor.
    public static func splitMonitorsByHidden(
        monitors: [KMRect],
        dpis: [UInt32],
        hiddenKeys: Set<String>
    ) -> (activeDesk: Desk, activeDpis: [UInt32], hiddenMonitors: [KMRect], hiddenDpis: [UInt32]) {
        let r = splitMonitorsFull(monitors: monitors, dpis: dpis, orientations: [], hiddenKeys: hiddenKeys)
        return (r.activeDesk, r.activeDpis, r.hiddenMonitors, r.hiddenDpis)
    }

    public func isPeerPaused(_ id: String) -> Bool {
        let clean = id.trimmingCharacters(in: .whitespacesAndNewlines)
        return !clean.isEmpty && pausedPeers.contains(clean)
    }

    public func peerPauseRev(_ id: String) -> UInt64 {
        let clean = id.trimmingCharacters(in: .whitespacesAndNewlines)
        return pausedPeerRevs[clean] ?? 0
    }

    public mutating func setPeerPaused(id: String, paused: Bool, rev: UInt64) {
        let clean = id.trimmingCharacters(in: .whitespacesAndNewlines)
        guard !clean.isEmpty else { return }
        if paused {
            pausedPeers.insert(clean)
        } else {
            pausedPeers.remove(clean)
        }
        pausedPeerRevs[clean] = rev
    }

    public func isPeerBlocked(nodeId: String, addr: String = "") -> Bool {
        let nid = nodeId.trimmingCharacters(in: .whitespacesAndNewlines)
        let host = addr.trimmingCharacters(in: .whitespacesAndNewlines)
            .split(separator: ":").first.map(String.init) ?? ""
        for b in blockedPeers {
            if !nid.isEmpty && !b.nodeId.isEmpty && b.nodeId == nid {
                return true
            }
            if !host.isEmpty && b.nodeId.isEmpty {
                let bh = b.addr.split(separator: ":").first.map(String.init) ?? b.addr
                if !bh.isEmpty && bh.lowercased() == host.lowercased() {
                    return true
                }
            }
        }
        return false
    }

    public mutating func unblockPeer(nodeId: String, addr: String = "") {
        let nid = nodeId.trimmingCharacters(in: .whitespacesAndNewlines)
        let rawAddr = addr.trimmingCharacters(in: .whitespacesAndNewlines)
        let host = rawAddr.split(separator: ":").first.map(String.init) ?? ""
        blockedPeers.removeAll { b in
            if !nid.isEmpty && !b.nodeId.isEmpty && b.nodeId == nid {
                return true
            }
            if !rawAddr.isEmpty && !b.addr.isEmpty {
                let bh = b.addr.split(separator: ":").first.map(String.init) ?? b.addr
                if b.addr.lowercased() == rawAddr.lowercased() || (!host.isEmpty && bh.lowercased() == host.lowercased()) {
                    return true
                }
            }
            return false
        }
    }

    public var keyBytes: Data? {
        KMCrypto.parseKeyHex(key)
    }

    /// Generates a persistent 16-char lowercase hex node ID (distinct from per-process `instanceId`).
    public static func newNodeId() -> String {
        KMCrypto.random32().prefix(8).map { String(format: "%02x", $0) }.joined()
    }

    public mutating func syncLegacyPeerField() {
        peer = peers.first?.addr ?? ""
    }

    public static func defaultComputerName() -> String {
        let host = Host.current().localizedName ?? ProcessInfo.processInfo.hostName
        let clean = host.replacingOccurrences(of: ".local", with: "").trimmingCharacters(in: .whitespacesAndNewlines)
        return clean.isEmpty ? "Mac" : KMProto.sanitizeName(clean)
    }

    public static func configFileURL() -> URL? {
        KMLogger.appSupportDir()?.appendingPathComponent("config.json")
    }

    public static func loadOrCreate(at url: URL? = configFileURL()) -> (KMConfig, Bool) {
        if let url, let data = try? Data(contentsOf: url),
           let cfg = try? JSONDecoder().decode(KMConfig.self, from: data) {
            // Persist migrated node_id / peers if older config lacked them
            if let rawObj = try? JSONSerialization.jsonObject(with: data) as? [String: Any],
               (rawObj["node_id"] as? String)?.isEmpty != false || rawObj["peers"] == nil {
                try? cfg.save(to: url)
            }
            return (cfg, false)
        }
        let cfg = KMConfig()
        try? cfg.save(to: url)
        return (cfg, true)
    }

    public func save(to url: URL? = configFileURL()) throws {
        guard let url else { return }
        var copy = self
        if !copy.peers.isEmpty {
            copy.peer = copy.peers[0].addr
        } else {
            copy.peer = ""
        }
        let enc = JSONEncoder()
        enc.outputFormatting = [.prettyPrinted, .sortedKeys]
        let data = try enc.encode(copy)
        let tmp = url.appendingPathExtension("tmp")
        try data.write(to: tmp, options: .atomic)
        if FileManager.default.fileExists(atPath: url.path) {
            _ = try? FileManager.default.replaceItemAt(url, withItemAt: tmp)
        } else {
            try FileManager.default.moveItem(at: tmp, to: url)
        }
    }

    public static func nowMs() -> UInt64 {
        UInt64(Date().timeIntervalSince1970 * 1000.0)
    }

    public static func nextRev(_ prev: UInt64) -> UInt64 {
        max(nowMs(), prev &+ 1)
    }

    public static func resolveNum(mine: UInt8, theirs: UInt8, side: Side, myId: UInt64, peerId: UInt64) -> UInt8 {
        let ok: (UInt8) -> Bool = { $0 == 1 || $0 == 2 }
        switch (ok(mine), ok(theirs)) {
        case (true, true) where mine == theirs:
            return myId < peerId ? mine : (3 - mine)
        case (true, _):
            return mine
        case (false, true):
            return 3 - theirs
        case (false, false):
            return (side == .right || side == .bottom) ? 1 : 2
        }
    }
}

// MARK: - Cached Peer Monitors (`peers.json` + legacy `peer.json`)

public struct CachedPeerInfo: Codable, Equatable, Sendable {
    public var name: String
    public var monitors: [KMRect]
    public var dpis: [UInt32]
    public var orientations: [UInt16]
    public var hiddenMonitors: [KMRect]
    public var hiddenDpis: [UInt32]
    public var hiddenOrientations: [UInt16]
    public var lastAddr: String

    public init(
        name: String = "",
        monitors: [KMRect] = [],
        dpis: [UInt32] = [],
        orientations: [UInt16] = [],
        hiddenMonitors: [KMRect] = [],
        hiddenDpis: [UInt32] = [],
        hiddenOrientations: [UInt16] = [],
        lastAddr: String = ""
    ) {
        self.name = name
        self.monitors = monitors
        self.dpis = dpis
        self.orientations = orientations
        self.hiddenMonitors = hiddenMonitors
        self.hiddenDpis = hiddenDpis
        self.hiddenOrientations = hiddenOrientations
        self.lastAddr = lastAddr
    }

    private enum CodingKeys: String, CodingKey {
        case name, monitors, dpis, orientations
        case hiddenMonitors = "hidden_monitors"
        case hiddenDpis = "hidden_dpis"
        case hiddenOrientations = "hidden_orientations"
        case lastAddr = "last_addr"
    }

    public init(from decoder: Decoder) throws {
        let c = try decoder.container(keyedBy: CodingKeys.self)
        self.name = try c.decodeIfPresent(String.self, forKey: .name) ?? ""
        self.monitors = try c.decodeIfPresent([KMRect].self, forKey: .monitors) ?? []
        self.dpis = try c.decodeIfPresent([UInt32].self, forKey: .dpis) ?? []
        self.orientations = try c.decodeIfPresent([UInt16].self, forKey: .orientations) ?? []
        self.hiddenMonitors = try c.decodeIfPresent([KMRect].self, forKey: .hiddenMonitors) ?? []
        self.hiddenDpis = try c.decodeIfPresent([UInt32].self, forKey: .hiddenDpis) ?? []
        self.hiddenOrientations = try c.decodeIfPresent([UInt16].self, forKey: .hiddenOrientations) ?? []
        self.lastAddr = try c.decodeIfPresent(String.self, forKey: .lastAddr) ?? ""
    }
}

public enum PeerCacheStore {
    public static func peersFileURL() -> URL? {
        KMLogger.appSupportDir()?.appendingPathComponent("peers.json")
    }

    public static func legacyPeerFileURL() -> URL? {
        KMLogger.appSupportDir()?.appendingPathComponent("peer.json")
    }

    public static func load(from url: URL? = peersFileURL()) -> [String: CachedPeerInfo] {
        guard let url, let data = try? Data(contentsOf: url),
              let decoded = try? JSONDecoder().decode([String: CachedPeerInfo].self, from: data) else {
            return [:]
        }
        return decoded
    }

    public static func save(_ map: [String: CachedPeerInfo], to url: URL? = peersFileURL()) {
        guard let url else { return }
        let enc = JSONEncoder()
        enc.outputFormatting = [.prettyPrinted, .sortedKeys]
        guard let data = try? enc.encode(map) else { return }
        let tmp = url.appendingPathExtension("tmp")
        try? data.write(to: tmp, options: .atomic)
        if FileManager.default.fileExists(atPath: url.path) {
            _ = try? FileManager.default.replaceItemAt(url, withItemAt: tmp)
        } else {
            try? FileManager.default.moveItem(at: tmp, to: url)
        }
    }

    public static func savePrimaryLegacy(_ info: CachedPeerInfo, to url: URL? = legacyPeerFileURL()) {
        guard let url else { return }
        let enc = JSONEncoder()
        enc.outputFormatting = [.prettyPrinted, .sortedKeys]
        guard let data = try? enc.encode(info) else { return }
        try? data.write(to: url, options: .atomic)
    }
}
