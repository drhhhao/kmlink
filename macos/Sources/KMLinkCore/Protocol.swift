import Foundation
import zlib

public enum KMProto {
    public static let protoVersion: UInt32 = 2
    public static let appVersion: String = "0.2.6-mac"

    public static let capKbd: UInt32 = 1
    public static let capAudio: UInt32 = 2
    public static let capUpdate: UInt32 = 4
    public static let capShare: UInt32 = 8
    public static let capFiles: UInt32 = 16
    public static let capMulti: UInt32 = 32
    public static let capPeerPause: UInt32 = 64
    public static let capMonitorShield: UInt32 = 128
    public static let capDisplayOrient: UInt32 = 256
    public static let capDisplayRotate: UInt32 = 512
    public static let capCalibrate: UInt32 = 1024
    /// macOS client capabilities: reports display orientations & supports interactive calibration overlay (rotation is read-only on macOS).
    public static let caps: UInt32 = capKbd | capAudio | capShare | capFiles | capMulti | capPeerPause | capMonitorShield | capDisplayOrient | capCalibrate
    public static let maxPeers: Int = 8

    public static let magic = Data("KML2".utf8)
    public static let magicV1 = Data("KML1".utf8)
    public static let fileMagic = Data("KMLF".utf8)
    public static let injectMark: Int64 = 0x4B4D_4C4E

    public static let frameMsg: UInt8 = 0
    public static let frameChunk: UInt8 = 1
    public static let frameEnd: UInt8 = 2
    public static let frameAbort: UInt8 = 3

    public static let chunkSize: Int = 16 * 1024
    public static let maxMonitors: Int = 16
    public static let maxCoord: Int32 = 1 << 20
    public static let maxName: Int = 64
    public static let minDPI: UInt32 = 48
    public static let maxDPI: UInt32 = 960

    public static let cfDIB: UInt32 = 8
    public static let cfUnicodeText: UInt32 = 13
    public static let cfDIBV5: UInt32 = 17

    public static let instanceId: UInt64 = {
        let bytes = KMCrypto.random32()
        var v: UInt64 = 0
        _ = bytes.withUnsafeBytes { ptr in
            memcpy(&v, ptr.baseAddress!, 8)
        }
        return UInt64(littleEndian: v) | 1
    }()

    public static func sanitizeOrientation(_ deg: UInt16) -> UInt16 {
        switch deg {
        case 90, 180, 270: return deg
        default: return 0
        }
    }

    public static func sanitizeDeskOrient(
        monitors: [KMRect],
        dpis: [UInt32],
        orientations: [UInt16]
    ) -> ([KMRect], [UInt32], [UInt16]) {
        func clampCoord(_ x: Int32) -> Int32 {
            min(max(x, -maxCoord), maxCoord)
        }
        var ms: [KMRect] = []
        var ds: [UInt32] = []
        var os: [UInt16] = []
        for (i, r) in monitors.enumerated() {
            let sr = KMRect(l: clampCoord(r.l), t: clampCoord(r.t), r: clampCoord(r.r), b: clampCoord(r.b))
            if sr.r <= sr.l || sr.b <= sr.t { continue }
            if ms.count == maxMonitors { break }
            ms.append(sr)
            if i < dpis.count && ds.count + 1 == ms.count {
                ds.append(min(max(dpis[i], minDPI), maxDPI))
            }
            if i < orientations.count && os.count + 1 == ms.count {
                os.append(sanitizeOrientation(orientations[i]))
            }
        }
        return (ms, ds, os)
    }

    public static func sanitizeDesk(monitors: [KMRect], dpis: [UInt32]) -> ([KMRect], [UInt32]) {
        let (ms, ds, _) = sanitizeDeskOrient(monitors: monitors, dpis: dpis, orientations: [])
        return (ms, ds)
    }

    public static func sanitizeName(_ s: String) -> String {
        if s.count <= maxName { return s }
        return String(s.prefix(maxName))
    }
}

public enum MouseButton: String, Codable, Equatable, Hashable, CaseIterable, Sendable {
    case left = "Left"
    case right = "Right"
    case middle = "Middle"
    case x1 = "X1"
    case x2 = "X2"
}

/// Wire gossip descriptor for peer mesh auto-discovery (matches Rust `PeerGossip`).
public struct PeerGossip: Codable, Equatable, Hashable, Sendable {
    public var nodeId: String
    public var name: String
    public var addrs: [String]

    public init(nodeId: String, name: String, addrs: [String]) {
        self.nodeId = nodeId
        self.name = name
        self.addrs = addrs
    }

    private enum CodingKeys: String, CodingKey {
        case nodeId = "node_id"
        case name
        case addrs
    }
}

public enum Msg: Equatable, Sendable {
    case hello(
        ver: UInt32,
        name: String,
        monitors: [KMRect],
        udpPort: UInt16,
        id: UInt64,
        dpis: [UInt32],
        caps: UInt32,
        num: UInt8,
        app: String,
        nodeId: String = "",
        listenPort: UInt16 = 0,
        lanIps: [String] = [],
        hiddenMonitors: [KMRect] = [],
        hiddenDpis: [UInt32] = [],
        orientations: [UInt16] = [],
        hiddenOrientations: [UInt16] = []
    )
    case layout(side: Side, offset: Int32, scale: Double, rev: UInt64)
    case enter(epoch: UInt32, x: Int32, y: Int32, prev: UInt32)
    case leave(epoch: UInt32)
    case button(epoch: UInt32, x: Int32, y: Int32, button: MouseButton, down: Bool)
    case wheel(epoch: UInt32, x: Int32, y: Int32, delta: Int32, horizontal: Bool)
    case key(epoch: UInt32, scan: UInt16, ext: Bool, vk: UInt16, down: Bool)
    case yield(epoch: UInt32)
    case move(epoch: UInt32, seq: UInt32, x: Int32, y: Int32)
    case clipText(text: String)
    case clipForget
    case clipStart(id: UInt32, format: UInt32, rawLen: UInt32)
    case clipNote(kind: UInt8, detail: String)
    case ping(t: UInt64)
    case pong(t: UInt64)
    case active(epoch: UInt32)
    case kbdEnter(epoch: UInt32, prev: UInt32)
    case kbdLeave(epoch: UInt32)
    case audio(mode: String, rev: UInt64)
    case share(mouse: Bool, kbd: Bool, rev: UInt64)
    case audioAck(playing: Bool)
    case rename(name: String)
    case kbdTip
    case update(version: String)
    case updTip(version: String)
    case clipFiles(mid: String, count: UInt32, bytes: UInt64, tops: UInt32, dirs: UInt32, top: String, digest: UInt64)
    case fileDial
    // Multi-PC extensions (CAP_MULTI)
    case peers(peers: [PeerGossip])
    case canvas(rev: UInt64, nodes: [String: NodePos])
    case audioRoute(target: String, rev: UInt64)
    case peerPause(paused: Bool, rev: UInt64)
    case setMonitorHidden(key: String, hidden: Bool, restoreAll: Bool)
    case setMonitorOrientation(key: String, orientation: UInt16, revertAfterMs: UInt32)
    case confirmMonitorOrientation(keep: Bool)
    case calibrate(
        sessionId: UInt64,
        action: String,
        axis: String,
        dual: Bool,
        side: String,
        peerA: Int32,
        peerB: Int32,
        peerTouched: Bool,
        activeLine: UInt8
    )
    case calibrateLocal(axis: String)
    case unknown(String)
}

extension Msg: Codable {
    private enum CodingKeys: String, CodingKey {
        case type
        case ver, name, monitors, udpPort = "udp_port", id, dpis, caps, num, app
        case nodeId = "node_id", listenPort = "listen_port", lanIps = "lan_ips"
        case hiddenMonitors = "hidden_monitors", hiddenDpis = "hidden_dpis"
        case orientations, hiddenOrientations = "hidden_orientations"
        case orientation, revertAfterMs = "revert_after_ms", keep
        case sessionId = "session_id", action, axis, dual
        case peerA = "peer_a", peerB = "peer_b", peerTouched = "peer_touched", activeLine = "active_line"
        case side, offset, scale, rev
        case epoch, x, y, prev
        case button, down
        case delta, horizontal
        case scan, ext, vk
        case seq
        case text
        case format, rawLen = "raw_len"
        case kind, detail
        case t
        case mode
        case mouse, kbd
        case playing
        case version
        case mid, count, bytes, tops, dirs, top, digest
        case peers, nodes, target, paused
        case key, hidden, restoreAll = "restore_all"
    }

    public init(from decoder: Decoder) throws {
        let c = try decoder.container(keyedBy: CodingKeys.self)
        let type = try c.decode(String.self, forKey: .type)
        switch type {
        case "Hello":
            self = .hello(
                ver: try c.decode(UInt32.self, forKey: .ver),
                name: try c.decode(String.self, forKey: .name),
                monitors: try c.decode([KMRect].self, forKey: .monitors),
                udpPort: try c.decode(UInt16.self, forKey: .udpPort),
                id: try c.decodeIfPresent(UInt64.self, forKey: .id) ?? 0,
                dpis: try c.decodeIfPresent([UInt32].self, forKey: .dpis) ?? [],
                caps: try c.decodeIfPresent(UInt32.self, forKey: .caps) ?? 0,
                num: try c.decodeIfPresent(UInt8.self, forKey: .num) ?? 0,
                app: try c.decodeIfPresent(String.self, forKey: .app) ?? "",
                nodeId: try c.decodeIfPresent(String.self, forKey: .nodeId) ?? "",
                listenPort: try c.decodeIfPresent(UInt16.self, forKey: .listenPort) ?? 0,
                lanIps: try c.decodeIfPresent([String].self, forKey: .lanIps) ?? [],
                hiddenMonitors: try c.decodeIfPresent([KMRect].self, forKey: .hiddenMonitors) ?? [],
                hiddenDpis: try c.decodeIfPresent([UInt32].self, forKey: .hiddenDpis) ?? [],
                orientations: try c.decodeIfPresent([UInt16].self, forKey: .orientations) ?? [],
                hiddenOrientations: try c.decodeIfPresent([UInt16].self, forKey: .hiddenOrientations) ?? []
            )
        case "Layout":
            self = .layout(
                side: try c.decode(Side.self, forKey: .side),
                offset: try c.decode(Int32.self, forKey: .offset),
                scale: try c.decode(Double.self, forKey: .scale),
                rev: try c.decode(UInt64.self, forKey: .rev)
            )
        case "Enter":
            self = .enter(
                epoch: try c.decode(UInt32.self, forKey: .epoch),
                x: try c.decode(Int32.self, forKey: .x),
                y: try c.decode(Int32.self, forKey: .y),
                prev: try c.decodeIfPresent(UInt32.self, forKey: .prev) ?? 0
            )
        case "Leave":
            self = .leave(epoch: try c.decode(UInt32.self, forKey: .epoch))
        case "Button":
            self = .button(
                epoch: try c.decode(UInt32.self, forKey: .epoch),
                x: try c.decode(Int32.self, forKey: .x),
                y: try c.decode(Int32.self, forKey: .y),
                button: try c.decode(MouseButton.self, forKey: .button),
                down: try c.decode(Bool.self, forKey: .down)
            )
        case "Wheel":
            self = .wheel(
                epoch: try c.decode(UInt32.self, forKey: .epoch),
                x: try c.decode(Int32.self, forKey: .x),
                y: try c.decode(Int32.self, forKey: .y),
                delta: try c.decode(Int32.self, forKey: .delta),
                horizontal: try c.decode(Bool.self, forKey: .horizontal)
            )
        case "Key":
            self = .key(
                epoch: try c.decode(UInt32.self, forKey: .epoch),
                scan: try c.decode(UInt16.self, forKey: .scan),
                ext: try c.decode(Bool.self, forKey: .ext),
                vk: try c.decode(UInt16.self, forKey: .vk),
                down: try c.decode(Bool.self, forKey: .down)
            )
        case "Yield":
            self = .yield(epoch: try c.decodeIfPresent(UInt32.self, forKey: .epoch) ?? 0)
        case "Move":
            self = .move(
                epoch: try c.decode(UInt32.self, forKey: .epoch),
                seq: try c.decode(UInt32.self, forKey: .seq),
                x: try c.decode(Int32.self, forKey: .x),
                y: try c.decode(Int32.self, forKey: .y)
            )
        case "ClipText":
            self = .clipText(text: try c.decode(String.self, forKey: .text))
        case "ClipForget":
            self = .clipForget
        case "ClipStart":
            self = .clipStart(
                id: try c.decode(UInt32.self, forKey: .id),
                format: try c.decode(UInt32.self, forKey: .format),
                rawLen: try c.decode(UInt32.self, forKey: .rawLen)
            )
        case "ClipNote":
            self = .clipNote(
                kind: try c.decode(UInt8.self, forKey: .kind),
                detail: try c.decode(String.self, forKey: .detail)
            )
        case "Ping":
            self = .ping(t: try c.decode(UInt64.self, forKey: .t))
        case "Pong":
            self = .pong(t: try c.decode(UInt64.self, forKey: .t))
        case "Active":
            self = .active(epoch: try c.decodeIfPresent(UInt32.self, forKey: .epoch) ?? 0)
        case "KbdEnter":
            self = .kbdEnter(
                epoch: try c.decode(UInt32.self, forKey: .epoch),
                prev: try c.decodeIfPresent(UInt32.self, forKey: .prev) ?? 0
            )
        case "KbdLeave":
            self = .kbdLeave(epoch: try c.decode(UInt32.self, forKey: .epoch))
        case "Audio":
            self = .audio(
                mode: try c.decode(String.self, forKey: .mode),
                rev: try c.decode(UInt64.self, forKey: .rev)
            )
        case "Share":
            self = .share(
                mouse: try c.decode(Bool.self, forKey: .mouse),
                kbd: try c.decode(Bool.self, forKey: .kbd),
                rev: try c.decode(UInt64.self, forKey: .rev)
            )
        case "AudioAck":
            self = .audioAck(playing: try c.decode(Bool.self, forKey: .playing))
        case "Rename":
            self = .rename(name: try c.decode(String.self, forKey: .name))
        case "KbdTip":
            self = .kbdTip
        case "Update":
            self = .update(version: try c.decode(String.self, forKey: .version))
        case "UpdTip":
            self = .updTip(version: try c.decode(String.self, forKey: .version))
        case "ClipFiles":
            self = .clipFiles(
                mid: try c.decode(String.self, forKey: .mid),
                count: try c.decode(UInt32.self, forKey: .count),
                bytes: try c.decode(UInt64.self, forKey: .bytes),
                tops: try c.decode(UInt32.self, forKey: .tops),
                dirs: try c.decode(UInt32.self, forKey: .dirs),
                top: try c.decode(String.self, forKey: .top),
                digest: try c.decode(UInt64.self, forKey: .digest)
            )
        case "FileDial":
            self = .fileDial
        case "Peers":
            self = .peers(peers: try c.decodeIfPresent([PeerGossip].self, forKey: .peers) ?? [])
        case "Canvas":
            self = .canvas(
                rev: try c.decode(UInt64.self, forKey: .rev),
                nodes: try c.decode([String: NodePos].self, forKey: .nodes)
            )
        case "AudioRoute":
            self = .audioRoute(
                target: try c.decode(String.self, forKey: .target),
                rev: try c.decode(UInt64.self, forKey: .rev)
            )
        case "PeerPause":
            self = .peerPause(
                paused: try c.decode(Bool.self, forKey: .paused),
                rev: try c.decode(UInt64.self, forKey: .rev)
            )
        case "SetMonitorHidden":
            self = .setMonitorHidden(
                key: try c.decodeIfPresent(String.self, forKey: .key) ?? "",
                hidden: try c.decodeIfPresent(Bool.self, forKey: .hidden) ?? false,
                restoreAll: try c.decodeIfPresent(Bool.self, forKey: .restoreAll) ?? false
            )
        case "SetMonitorOrientation":
            self = .setMonitorOrientation(
                key: try c.decodeIfPresent(String.self, forKey: .key) ?? "",
                orientation: try c.decodeIfPresent(UInt16.self, forKey: .orientation) ?? 0,
                revertAfterMs: try c.decodeIfPresent(UInt32.self, forKey: .revertAfterMs) ?? 15_000
            )
        case "ConfirmMonitorOrientation":
            self = .confirmMonitorOrientation(
                keep: try c.decodeIfPresent(Bool.self, forKey: .keep) ?? false
            )
        case "Calibrate":
            self = .calibrate(
                sessionId: try c.decodeIfPresent(UInt64.self, forKey: .sessionId) ?? 0,
                action: try c.decodeIfPresent(String.self, forKey: .action) ?? "",
                axis: try c.decodeIfPresent(String.self, forKey: .axis) ?? "horizontal",
                dual: try c.decodeIfPresent(Bool.self, forKey: .dual) ?? false,
                side: try c.decodeIfPresent(String.self, forKey: .side) ?? "right",
                peerA: try c.decodeIfPresent(Int32.self, forKey: .peerA) ?? 0,
                peerB: try c.decodeIfPresent(Int32.self, forKey: .peerB) ?? 0,
                peerTouched: try c.decodeIfPresent(Bool.self, forKey: .peerTouched) ?? false,
                activeLine: try c.decodeIfPresent(UInt8.self, forKey: .activeLine) ?? 0
            )
        case "CalibrateLocal":
            self = .calibrateLocal(
                axis: try c.decodeIfPresent(String.self, forKey: .axis) ?? ""
            )
        default:
            self = .unknown(type)
        }
    }

    public func encode(to encoder: Encoder) throws {
        var c = encoder.container(keyedBy: CodingKeys.self)
        switch self {
        case let .hello(ver, name, monitors, udpPort, id, dpis, caps, num, app, nodeId, listenPort, lanIps, hiddenMonitors, hiddenDpis, orientations, hiddenOrientations):
            try c.encode("Hello", forKey: .type)
            try c.encode(ver, forKey: .ver)
            try c.encode(name, forKey: .name)
            try c.encode(monitors, forKey: .monitors)
            try c.encode(udpPort, forKey: .udpPort)
            try c.encode(id, forKey: .id)
            try c.encode(dpis, forKey: .dpis)
            try c.encode(caps, forKey: .caps)
            try c.encode(num, forKey: .num)
            try c.encode(app, forKey: .app)
            try c.encode(nodeId, forKey: .nodeId)
            try c.encode(listenPort, forKey: .listenPort)
            try c.encode(lanIps, forKey: .lanIps)
            if !hiddenMonitors.isEmpty {
                try c.encode(hiddenMonitors, forKey: .hiddenMonitors)
            }
            if !hiddenDpis.isEmpty {
                try c.encode(hiddenDpis, forKey: .hiddenDpis)
            }
            if !orientations.isEmpty {
                try c.encode(orientations, forKey: .orientations)
            }
            if !hiddenOrientations.isEmpty {
                try c.encode(hiddenOrientations, forKey: .hiddenOrientations)
            }
        case let .layout(side, offset, scale, rev):
            try c.encode("Layout", forKey: .type)
            try c.encode(side, forKey: .side)
            try c.encode(offset, forKey: .offset)
            try c.encode(scale, forKey: .scale)
            try c.encode(rev, forKey: .rev)
        case let .enter(epoch, x, y, prev):
            try c.encode("Enter", forKey: .type)
            try c.encode(epoch, forKey: .epoch)
            try c.encode(x, forKey: .x)
            try c.encode(y, forKey: .y)
            try c.encode(prev, forKey: .prev)
        case let .leave(epoch):
            try c.encode("Leave", forKey: .type)
            try c.encode(epoch, forKey: .epoch)
        case let .button(epoch, x, y, button, down):
            try c.encode("Button", forKey: .type)
            try c.encode(epoch, forKey: .epoch)
            try c.encode(x, forKey: .x)
            try c.encode(y, forKey: .y)
            try c.encode(button, forKey: .button)
            try c.encode(down, forKey: .down)
        case let .wheel(epoch, x, y, delta, horizontal):
            try c.encode("Wheel", forKey: .type)
            try c.encode(epoch, forKey: .epoch)
            try c.encode(x, forKey: .x)
            try c.encode(y, forKey: .y)
            try c.encode(delta, forKey: .delta)
            try c.encode(horizontal, forKey: .horizontal)
        case let .key(epoch, scan, ext, vk, down):
            try c.encode("Key", forKey: .type)
            try c.encode(epoch, forKey: .epoch)
            try c.encode(scan, forKey: .scan)
            try c.encode(ext, forKey: .ext)
            try c.encode(vk, forKey: .vk)
            try c.encode(down, forKey: .down)
        case let .yield(epoch):
            try c.encode("Yield", forKey: .type)
            try c.encode(epoch, forKey: .epoch)
        case let .move(epoch, seq, x, y):
            try c.encode("Move", forKey: .type)
            try c.encode(epoch, forKey: .epoch)
            try c.encode(seq, forKey: .seq)
            try c.encode(x, forKey: .x)
            try c.encode(y, forKey: .y)
        case let .clipText(text):
            try c.encode("ClipText", forKey: .type)
            try c.encode(text, forKey: .text)
        case .clipForget:
            try c.encode("ClipForget", forKey: .type)
        case let .clipStart(id, format, rawLen):
            try c.encode("ClipStart", forKey: .type)
            try c.encode(id, forKey: .id)
            try c.encode(format, forKey: .format)
            try c.encode(rawLen, forKey: .rawLen)
        case let .clipNote(kind, detail):
            try c.encode("ClipNote", forKey: .type)
            try c.encode(kind, forKey: .kind)
            try c.encode(detail, forKey: .detail)
        case let .ping(t):
            try c.encode("Ping", forKey: .type)
            try c.encode(t, forKey: .t)
        case let .pong(t):
            try c.encode("Pong", forKey: .type)
            try c.encode(t, forKey: .t)
        case let .active(epoch):
            try c.encode("Active", forKey: .type)
            try c.encode(epoch, forKey: .epoch)
        case let .kbdEnter(epoch, prev):
            try c.encode("KbdEnter", forKey: .type)
            try c.encode(epoch, forKey: .epoch)
            try c.encode(prev, forKey: .prev)
        case let .kbdLeave(epoch):
            try c.encode("KbdLeave", forKey: .type)
            try c.encode(epoch, forKey: .epoch)
        case let .audio(mode, rev):
            try c.encode("Audio", forKey: .type)
            try c.encode(mode, forKey: .mode)
            try c.encode(rev, forKey: .rev)
        case let .share(mouse, kbd, rev):
            try c.encode("Share", forKey: .type)
            try c.encode(mouse, forKey: .mouse)
            try c.encode(kbd, forKey: .kbd)
            try c.encode(rev, forKey: .rev)
        case let .audioAck(playing):
            try c.encode("AudioAck", forKey: .type)
            try c.encode(playing, forKey: .playing)
        case let .rename(name):
            try c.encode("Rename", forKey: .type)
            try c.encode(name, forKey: .name)
        case .kbdTip:
            try c.encode("KbdTip", forKey: .type)
        case let .update(version):
            try c.encode("Update", forKey: .type)
            try c.encode(version, forKey: .version)
        case let .updTip(version):
            try c.encode("UpdTip", forKey: .type)
            try c.encode(version, forKey: .version)
        case let .clipFiles(mid, count, bytes, tops, dirs, top, digest):
            try c.encode("ClipFiles", forKey: .type)
            try c.encode(mid, forKey: .mid)
            try c.encode(count, forKey: .count)
            try c.encode(bytes, forKey: .bytes)
            try c.encode(tops, forKey: .tops)
            try c.encode(dirs, forKey: .dirs)
            try c.encode(top, forKey: .top)
            try c.encode(digest, forKey: .digest)
        case .fileDial:
            try c.encode("FileDial", forKey: .type)
        case let .peers(peers):
            try c.encode("Peers", forKey: .type)
            try c.encode(peers, forKey: .peers)
        case let .canvas(rev, nodes):
            try c.encode("Canvas", forKey: .type)
            try c.encode(rev, forKey: .rev)
            try c.encode(nodes, forKey: .nodes)
        case let .audioRoute(target, rev):
            try c.encode("AudioRoute", forKey: .type)
            try c.encode(target, forKey: .target)
            try c.encode(rev, forKey: .rev)
        case let .peerPause(paused, rev):
            try c.encode("PeerPause", forKey: .type)
            try c.encode(paused, forKey: .paused)
            try c.encode(rev, forKey: .rev)
        case let .setMonitorHidden(key, hidden, restoreAll):
            try c.encode("SetMonitorHidden", forKey: .type)
            try c.encode(key, forKey: .key)
            try c.encode(hidden, forKey: .hidden)
            try c.encode(restoreAll, forKey: .restoreAll)
        case let .setMonitorOrientation(key, orientation, revertAfterMs):
            try c.encode("SetMonitorOrientation", forKey: .type)
            try c.encode(key, forKey: .key)
            try c.encode(orientation, forKey: .orientation)
            try c.encode(revertAfterMs, forKey: .revertAfterMs)
        case let .confirmMonitorOrientation(keep):
            try c.encode("ConfirmMonitorOrientation", forKey: .type)
            try c.encode(keep, forKey: .keep)
        case let .calibrate(sessionId, action, axis, dual, side, peerA, peerB, peerTouched, activeLine):
            try c.encode("Calibrate", forKey: .type)
            try c.encode(sessionId, forKey: .sessionId)
            try c.encode(action, forKey: .action)
            try c.encode(axis, forKey: .axis)
            try c.encode(dual, forKey: .dual)
            try c.encode(side, forKey: .side)
            try c.encode(peerA, forKey: .peerA)
            try c.encode(peerB, forKey: .peerB)
            try c.encode(peerTouched, forKey: .peerTouched)
            try c.encode(activeLine, forKey: .activeLine)
        case let .calibrateLocal(axis):
            try c.encode("CalibrateLocal", forKey: .type)
            try c.encode(axis, forKey: .axis)
        case let .unknown(name):
            try c.encode(name, forKey: .type)
        }
    }
}

public enum UdpMsg: Equatable, Sendable {
    case hi
    case move(epoch: UInt32, seq: UInt32, x: Int32, y: Int32, t: UInt32)

    public func encode() -> Data {
        switch self {
        case .hi:
            return Data([0])
        case let .move(epoch, seq, x, y, t):
            var out = Data(capacity: 21)
            out.append(1)
            appendLE(&out, epoch)
            appendLE(&out, seq)
            appendLE(&out, UInt32(bitPattern: x))
            appendLE(&out, UInt32(bitPattern: y))
            appendLE(&out, t)
            return out
        }
    }

    public static func decode(_ data: Data) -> UdpMsg? {
        guard let first = data.first else { return nil }
        switch first {
        case 0:
            return .hi
        case 1 where data.count >= 17:
            let epoch = readU32LE(data, at: 1)
            let seq = readU32LE(data, at: 5)
            let x = Int32(bitPattern: readU32LE(data, at: 9))
            let y = Int32(bitPattern: readU32LE(data, at: 13))
            let t = data.count >= 21 ? readU32LE(data, at: 17) : 0
            return .move(epoch: epoch, seq: seq, x: x, y: y, t: t)
        default:
            return nil
        }
    }
}

public enum Frame: Equatable, Sendable {
    case msg(Msg)
    case chunk(id: UInt32, offset: UInt32, data: Data)
    case end(id: UInt32, total: UInt32)
    case abort(id: UInt32)
}

public enum FrameCodec {
    public static func encodeMsg(_ m: Msg) -> Data {
        var out = Data([KMProto.frameMsg])
        let json = (try? JSONEncoder().encode(m)) ?? Data("{}".utf8)
        out.append(json)
        return out
    }

    public static func encodeChunk(id: UInt32, offset: UInt32, data: Data) -> Data {
        var out = Data(capacity: 9 + data.count)
        out.append(KMProto.frameChunk)
        appendLE(&out, id)
        appendLE(&out, offset)
        out.append(data)
        return out
    }

    public static func encodeEnd(id: UInt32, total: UInt32) -> Data {
        var out = Data(capacity: 9)
        out.append(KMProto.frameEnd)
        appendLE(&out, id)
        appendLE(&out, total)
        return out
    }

    public static func encodeAbort(id: UInt32) -> Data {
        var out = Data(capacity: 5)
        out.append(KMProto.frameAbort)
        appendLE(&out, id)
        return out
    }

    public static func decode(_ data: Data) -> Frame? {
        guard let first = data.first else { return nil }
        switch first {
        case KMProto.frameMsg:
            let payload = data.dropFirst(1)
            guard let msg = try? JSONDecoder().decode(Msg.self, from: payload) else { return nil }
            return .msg(msg)
        case KMProto.frameChunk where data.count >= 9:
            return .chunk(id: readU32LE(data, at: 1), offset: readU32LE(data, at: 5), data: Data(data.dropFirst(9)))
        case KMProto.frameEnd where data.count >= 9:
            return .end(id: readU32LE(data, at: 1), total: readU32LE(data, at: 5))
        case KMProto.frameAbort where data.count >= 5:
            return .abort(id: readU32LE(data, at: 1))
        default:
            return nil
        }
    }
}

/// RFC 1951 raw deflate / inflate using system libz (windowBits = -15),
/// matching Rust `miniz_oxide` raw deflate stream format.
public enum RawDeflate {
    public static func compress(_ raw: Data, level: Int32 = 1) -> Data? {
        var stream = z_stream()
        let initRc = deflateInit2_(
            &stream,
            level,
            Z_DEFLATED,
            -MAX_WBITS,
            8,
            Z_DEFAULT_STRATEGY,
            ZLIB_VERSION,
            Int32(MemoryLayout<z_stream>.size)
        )
        guard initRc == Z_OK else { return nil }
        defer { deflateEnd(&stream) }

        var output = Data()
        let chunkCap = 32 * 1024
        var outBuf = [UInt8](repeating: 0, count: chunkCap)

        let ok: Bool = raw.withUnsafeBytes { rawPtr in
            let base = rawPtr.bindMemory(to: Bytef.self).baseAddress
            var inOffset = 0
            while true {
                let remaining = raw.count - inOffset
                let step = min(remaining, Int(UInt32.max))
                let isLast = (inOffset + step) >= raw.count
                stream.next_in = (remaining > 0 && base != nil) ? UnsafeMutablePointer(mutating: base!.advanced(by: inOffset)) : nil
                stream.avail_in = uInt(step)

                let flush = isLast ? Z_FINISH : Z_NO_FLUSH
                while true {
                    let prevIn = Int(stream.avail_in)
                    let rc: Int32 = outBuf.withUnsafeMutableBytes { outPtr in
                        stream.next_out = outPtr.bindMemory(to: Bytef.self).baseAddress
                        stream.avail_out = uInt(chunkCap)
                        return deflate(&stream, flush)
                    }
                    let produced = chunkCap - Int(stream.avail_out)
                    if produced > 0 {
                        output.append(contentsOf: outBuf[0..<produced])
                    }
                    let consumed = prevIn - Int(stream.avail_in)
                    inOffset += consumed
                    if rc == Z_STREAM_END {
                        return true
                    }
                    if rc != Z_OK && rc != Z_BUF_ERROR {
                        return false
                    }
                    if isLast {
                        if rc == Z_BUF_ERROR && produced == 0 && consumed == 0 {
                            return false
                        }
                        continue
                    }
                    if stream.avail_in == 0 && stream.avail_out > 0 {
                        break
                    }
                    if produced == 0 && consumed == 0 {
                        return false
                    }
                }
                if isLast {
                    return false
                }
            }
        }
        return ok ? output : nil
    }

    public static func decompress(_ compressed: Data, expectedLen: Int) -> Data? {
        guard expectedLen >= 0 else { return nil }
        var stream = z_stream()
        let initRc = inflateInit2_(
            &stream,
            -MAX_WBITS,
            ZLIB_VERSION,
            Int32(MemoryLayout<z_stream>.size)
        )
        guard initRc == Z_OK else { return nil }
        defer { inflateEnd(&stream) }

        var output = Data(count: expectedLen)
        var dummyOut: UInt8 = 0
        var outOffset = 0

        let ok: Bool = compressed.withUnsafeBytes { inPtr in
            let inBase = inPtr.bindMemory(to: Bytef.self).baseAddress
            return output.withUnsafeMutableBytes { outPtr in
                let outBase = outPtr.bindMemory(to: Bytef.self).baseAddress
                return withUnsafeMutablePointer(to: &dummyOut) { dummyPtr in
                    var inOffset = 0
                    while true {
                        let inRem = compressed.count - inOffset
                        let inStep = min(inRem, Int(UInt32.max))
                        stream.next_in = (inRem > 0 && inBase != nil) ? UnsafeMutablePointer(mutating: inBase!.advanced(by: inOffset)) : nil
                        stream.avail_in = uInt(inStep)

                        let outRem = expectedLen - outOffset
                        if outRem > 0, let outBase {
                            stream.next_out = outBase.advanced(by: outOffset)
                            stream.avail_out = uInt(min(outRem, Int(UInt32.max)))
                        } else {
                            stream.next_out = dummyPtr
                            stream.avail_out = 1
                        }

                        let prevIn = Int(stream.avail_in)
                        let prevOut = Int(stream.avail_out)
                        let rc = inflate(&stream, Z_NO_FLUSH)
                        let consumed = prevIn - Int(stream.avail_in)
                        let produced = prevOut - Int(stream.avail_out)
                        inOffset += consumed
                        if outRem > 0 {
                            outOffset += produced
                        } else if produced > 0 {
                            return false
                        }

                        if rc == Z_STREAM_END {
                            return outOffset == expectedLen && inOffset == compressed.count
                        }
                        if rc == Z_OK {
                            if consumed == 0 && produced == 0 {
                                return false
                            }
                            continue
                        }
                        return false
                    }
                }
            }
        }
        return ok ? output : nil
    }
}

@inline(__always)
func appendLE(_ data: inout Data, _ value: UInt32) {
    var le = value.littleEndian
    withUnsafeBytes(of: &le) { data.append(contentsOf: $0) }
}

@inline(__always)
func readU32LE(_ data: Data, at offset: Int) -> UInt32 {
    data.withUnsafeBytes { ptr in
        var v: UInt32 = 0
        memcpy(&v, ptr.baseAddress!.advanced(by: offset), 4)
        return UInt32(littleEndian: v)
    }
}
