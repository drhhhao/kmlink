import CryptoKit
import Darwin
import Foundation
import zlib

// MARK: - Manifest & Validation (wire-compatible with Windows `files/mod.rs`)

public struct FileManifestItem: Codable, Equatable, Sendable {
    /// Relative path separated by `\` (Windows separator for cross-platform compatibility).
    public let p: String
    /// File size in bytes (0 for directories).
    public let s: UInt64
    /// Windows FILETIME (100ns ticks since 1601-01-01; 0 for directories).
    public let m: UInt64
    /// Windows attributes bitmask (KEEP_ATTRS: 0x1 RO, 0x2 Hidden, 0x20 Archive).
    public let a: UInt32
    /// True if directory.
    public let d: Bool

    public init(p: String, s: UInt64, m: UInt64, a: UInt32, d: Bool) {
        self.p = p
        self.s = s
        self.m = m
        self.a = a
        self.d = d
    }
}

public struct FileManifest: Codable, Equatable, Sendable {
    public let items: [FileManifestItem]
    public let bytes: UInt64
    public let count: UInt32

    public init(items: [FileManifestItem]) {
        self.items = items
        self.bytes = items.reduce(0) { $0 &+ $1.s }
        self.count = UInt32(items.count)
    }

    public var topLevelItems: [FileManifestItem] {
        items.filter { !$0.p.contains("\\") }
    }

    /// Deterministic echo-suppression digest matching Rust `std::hash::DefaultHasher` (SipHash-1-3(0,0))
    /// over `"kmlink files"` and sorted `(p.lowercased(), size, mtime)` tuples.
    public func digest() -> UInt64 {
        let sorted: [(p: String, s: UInt64, m: UInt64)] = items
            .map { ($0.p.lowercased(), $0.d ? UInt64(0) : $0.s, $0.d ? UInt64(0) : $0.m) }
            .sorted { a, b in
                if a.p != b.p {
                    return a.p.utf8.lexicographicallyPrecedes(b.p.utf8)
                }
                if a.s != b.s { return a.s < b.s }
                return a.m < b.m
            }
        var buf = Data()
        buf.reserveCapacity(32 + sorted.count * 32)
        buf.append(contentsOf: "kmlink files".utf8)
        buf.append(0xff)
        appendU64LE(&buf, UInt64(sorted.count))
        for (p, s, m) in sorted {
            buf.append(contentsOf: p.utf8)
            buf.append(0xff)
            appendU64LE(&buf, s)
            appendU64LE(&buf, m)
        }
        return Self.sipHash13(buf)
    }

    @inline(__always)
    private static func rotl64(_ x: UInt64, _ b: UInt64) -> UInt64 {
        (x &<< b) | (x &>> (64 &- b))
    }

    private static func sipHash13(_ data: Data) -> UInt64 {
        var v0: UInt64 = 0x736f_6d65_7073_6575
        var v1: UInt64 = 0x646f_7261_6e64_6f6d
        var v2: UInt64 = 0x6c79_6765_6e65_7261
        var v3: UInt64 = 0x7465_6462_7974_6573

        @inline(__always)
        func sipRound() {
            v0 = v0 &+ v1
            v1 = rotl64(v1, 13)
            v1 ^= v0
            v0 = rotl64(v0, 32)
            v2 = v2 &+ v3
            v3 = rotl64(v3, 16)
            v3 ^= v2
            v0 = v0 &+ v3
            v3 = rotl64(v3, 21)
            v3 ^= v0
            v2 = v2 &+ v1
            v1 = rotl64(v1, 17)
            v1 ^= v2
            v2 = rotl64(v2, 32)
        }

        let n = data.count
        let fullBlocks = n / 8
        var processedTail = false
        data.withUnsafeBytes { raw in
            guard let base = raw.bindMemory(to: UInt8.self).baseAddress else { return }
            for i in 0..<fullBlocks {
                var m: UInt64 = 0
                memcpy(&m, base.advanced(by: i * 8), 8)
                m = UInt64(littleEndian: m)
                v3 ^= m
                sipRound()
                v0 ^= m
            }
            var b = (UInt64(n) & 0xff) << 56
            let remStart = fullBlocks * 8
            for j in 0..<(n - remStart) {
                b |= UInt64(base[remStart + j]) << UInt64(8 * j)
            }
            v3 ^= b
            sipRound()
            v0 ^= b
            processedTail = true
        }
        if !processedTail {
            let b: UInt64 = 0
            v3 ^= b
            sipRound()
            v0 ^= b
        }
        v2 ^= 0xff
        sipRound()
        sipRound()
        sipRound()
        return v0 ^ v1 ^ v2 ^ v3
    }

    public func summary(mid: Data) -> FileSummary {
        let tops = topLevelItems
        let dirs = tops.filter { $0.d }.count
        let topName = tops.count == 1 ? String(tops[0].p.prefix(64)) : ""
        return FileSummary(
            mid: FileTransferUtil.hex(mid),
            count: count,
            bytes: bytes,
            tops: UInt32(tops.count),
            dirs: UInt32(dirs),
            top: topName,
            digest: digest()
        )
    }
}

public enum FileTransferUtil {
    public static let maxItems = 10_000
    public static let maxListRaw = 16 << 20
    public static let maxPathUnits = 259
    public static let maxComponent = 255
    public static let blockSize = 64 * 1024
    public static let maxReqLen: UInt32 = 1 << 20

    private static let windowsEpochDeltaSec: Double = 11_644_473_600.0

    public static func newMid() -> Data {
        KMCrypto.random32().prefix(16)
    }

    public static func hex(_ data: Data) -> String {
        data.map { String(format: "%02x", $0) }.joined()
    }

    public static func parseMid(_ s: String) -> Data? {
        guard s.count == 32 else { return nil }
        var out = Data(capacity: 16)
        var idx = s.startIndex
        for _ in 0..<16 {
            let next = s.index(idx, offsetBy: 2)
            guard let b = UInt8(s[idx..<next], radix: 16) else { return nil }
            out.append(b)
            idx = next
        }
        return out
    }

    public static func filetime(from date: Date) -> UInt64 {
        let secs = date.timeIntervalSince1970 + windowsEpochDeltaSec
        guard secs > 0 else { return 0 }
        return UInt64(secs * 10_000_000.0)
    }

    public static func date(fromFiletime ft: UInt64) -> Date? {
        guard ft > 0 else { return nil }
        let secs = Double(ft) / 10_000_000.0 - windowsEpochDeltaSec
        return Date(timeIntervalSince1970: secs)
    }

    private static let forbiddenChars: Set<Character> = ["<", ">", ":", "\"", "|", "?", "*", "/", "\\"]
    private static let reservedNames: Set<String> = ["CON", "PRN", "AUX", "NUL", "CONIN$", "CONOUT$"]

    public static func componentOK(_ comp: String) -> Bool {
        if comp.isEmpty || comp == "." || comp == ".." { return false }
        if comp.hasSuffix(".") || comp.hasSuffix(" ") { return false }
        if comp.utf16.count > maxComponent { return false }
        for ch in comp {
            if forbiddenChars.contains(ch) { return false }
            for scalar in ch.unicodeScalars {
                let v = scalar.value
                if v < 0x20 || (0x202A...0x202E).contains(v) || (0x2066...0x2069).contains(v) {
                    return false
                }
            }
        }
        let base = String(comp.split(separator: ".", omittingEmptySubsequences: false).first ?? "")
            .trimmingCharacters(in: CharacterSet(charactersIn: " "))
            .uppercased()
        if reservedNames.contains(base) { return false }
        for prefix in ["COM", "LPT"] {
            if base.hasPrefix(prefix) {
                let rest = base.dropFirst(prefix.count)
                if rest.count == 1, let c = rest.first, (c.isASCII && c.isNumber) || "¹²³".contains(c) {
                    return false
                }
            }
        }
        return true
    }

    public static func validate(_ m: FileManifest) -> Bool {
        guard !m.items.isEmpty, m.items.count <= maxItems, Int(m.count) == m.items.count else {
            return false
        }
        var total: UInt64 = 0
        var seen: [String: Bool] = [:]
        seen.reserveCapacity(m.items.count)

        for it in m.items {
            guard it.p.utf16.count <= maxPathUnits else { return false }
            let comps = it.p.split(separator: "\\", omittingEmptySubsequences: false).map(String.init)
            for c in comps {
                guard componentOK(c) else { return false }
            }
            if it.d && it.s != 0 { return false }
            let (nextTotal, ov) = total.addingReportingOverflow(it.s)
            if ov { return false }
            total = nextTotal

            let key = it.p.lowercased()
            if comps.count > 1 {
                let parent = comps.dropLast().joined(separator: "\\").lowercased()
                guard seen[parent] == true else { return false }
            }
            if seen[key] != nil { return false }
            seen[key] = it.d
        }
        return total == m.bytes
    }
}

/// Scans macOS local file URLs into a validated Windows-compatible FileManifest + local path table.
public enum FileScanner {
    public struct Scanned: Sendable {
        public let manifest: FileManifest
        public let urls: [URL]
    }

    public static func expand(urls topURLs: [URL]) -> Scanned? {
        let fm = FileManager.default
        let deadline = Date().addingTimeInterval(10.0)
        var items: [FileManifestItem] = []
        var paths: [URL] = []
        var topNames: Set<String> = []

        func renamed(_ name: String, _ n: Int, isDir: Bool) -> String {
            if !isDir, let dot = name.lastIndex(of: "."), dot != name.startIndex {
                let stem = name[..<dot]
                let ext = name[name.index(after: dot)...]
                return "\(stem) (\(n)).\(ext)"
            }
            return "\(name) (\(n))"
        }

        func pushItem(rel: String, url: URL, isDir: Bool, size: UInt64, mtime: UInt64, hidden: Bool) -> Bool {
            guard items.count < FileTransferUtil.maxItems else {
                kmlog("文件：选中文件数量超过上限（\(FileTransferUtil.maxItems) 项），跳过同步")
                return false
            }
            guard Date() < deadline else {
                kmlog("文件：扫描目录超时，跳过同步")
                return false
            }
            guard rel.utf16.count <= FileTransferUtil.maxPathUnits else {
                kmlog("文件：路径过长（> \(FileTransferUtil.maxPathUnits) 字符），跳过同步：\(rel)")
                return false
            }
            let attrs: UInt32 = hidden ? 0x2 : 0
            items.append(FileManifestItem(p: rel, s: isDir ? 0 : size, m: isDir ? 0 : mtime, a: attrs, d: isDir))
            paths.append(url)
            return true
        }

        func walkDir(rel: String, dirURL: URL) -> Bool {
            guard let children = try? fm.contentsOfDirectory(
                at: dirURL,
                includingPropertiesForKeys: [.isDirectoryKey, .isSymbolicLinkKey, .fileSizeKey, .contentModificationDateKey, .isHiddenKey],
                options: []
            ) else {
                kmlog("文件：无法读取目录内容，跳过同步：\(dirURL.path)")
                return false
            }

            var subdirs: [(String, URL, Bool)] = []
            for child in children {
                guard let rv = try? child.resourceValues(forKeys: [.isDirectoryKey, .isSymbolicLinkKey, .fileSizeKey, .contentModificationDateKey, .isHiddenKey]) else {
                    kmlog("文件：无法读取文件属性，跳过同步：\(child.path)")
                    return false
                }
                if rv.isSymbolicLink == true { continue }
                let name = child.lastPathComponent.precomposedStringWithCanonicalMapping
                if name == ".DS_Store" || name == "Icon\r" { continue }
                guard FileTransferUtil.componentOK(name) else {
                    kmlog("文件：目录包含 Windows 不支持的文件名「\(name)」，跳过同步")
                    return false
                }
                let childRel = "\(rel)\\\(name)"
                let hidden = rv.isHidden == true
                if rv.isDirectory == true {
                    subdirs.append((childRel, child, hidden))
                } else {
                    let sz = UInt64(max(rv.fileSize ?? 0, 0))
                    let mt = rv.contentModificationDate.map { FileTransferUtil.filetime(from: $0) } ?? 0
                    guard pushItem(rel: childRel, url: child, isDir: false, size: sz, mtime: mt, hidden: hidden) else { return false }
                }
            }
            for (sRel, sURL, hidden) in subdirs {
                guard pushItem(rel: sRel, url: sURL, isDir: true, size: 0, mtime: 0, hidden: hidden) else { return false }
                guard walkDir(rel: sRel, dirURL: sURL) else { return false }
            }
            return true
        }

        for rawTop in topURLs {
            let nsTop = rawTop as NSURL
            let top = nsTop.isFileReferenceURL() ? (nsTop.filePathURL ?? rawTop) : rawTop
            guard top.isFileURL else { continue }
            guard let rv = try? top.resourceValues(forKeys: [.isDirectoryKey, .isSymbolicLinkKey, .fileSizeKey, .contentModificationDateKey, .isHiddenKey]) else {
                kmlog("文件：无法读取文件属性，跳过同步：\(top.path)")
                return nil
            }
            if rv.isSymbolicLink == true { continue }
            let rawName = top.lastPathComponent.precomposedStringWithCanonicalMapping
            if rawName == ".DS_Store" || rawName == "Icon\r" { continue }
            guard FileTransferUtil.componentOK(rawName) else {
                kmlog("文件：文件名「\(rawName)」含 Windows 不支持的字符或保留名，跳过同步")
                return nil
            }
            let isDir = rv.isDirectory == true
            var useName = rawName
            var dup = 1
            while topNames.contains(useName.lowercased()) {
                dup += 1
                useName = renamed(rawName, dup, isDir: isDir)
            }
            topNames.insert(useName.lowercased())

            let sz = UInt64(max(rv.fileSize ?? 0, 0))
            let mt = rv.contentModificationDate.map { FileTransferUtil.filetime(from: $0) } ?? 0
            let hidden = rv.isHidden == true
            guard pushItem(rel: useName, url: top, isDir: isDir, size: sz, mtime: mt, hidden: hidden) else { return nil }
            if isDir {
                guard walkDir(rel: useName, dirURL: top) else { return nil }
            }
        }

        guard !items.isEmpty else {
            kmlog("文件：选中项无可同步的普通文件或文件夹（已忽略符号链接与系统元数据），跳过同步")
            return nil
        }
        let man = FileManifest(items: items)
        guard FileTransferUtil.validate(man) else { return nil }
        return Scanned(manifest: man, urls: paths)
    }
}

// MARK: - Binary KMLF Framing (exact match with `files/conn.rs`)

public enum FileFrame: Equatable, Sendable {
    public static let ver: UInt8 = 1
    public static let errGone: UInt8 = 1
    public static let errRead: UInt8 = 3
    public static let errChanged: UInt8 = 4
    public static let errExpired: UInt8 = 5
    public static let errBadReq: UInt8 = 6

    case hello(ver: UInt8, id: UInt64, ticket: Data)
    case ping(UInt32)
    case pong(UInt32)
    case listReq(rid: UInt32, mid: Data)
    case list(rid: UInt32, seq: UInt16, last: Bool, z: Data)
    case req(rid: UInt32, mid: Data, index: UInt32, offset: UInt64, len: UInt32)
    case data(rid: UInt32, offset: UInt64, bytes: Data)
    case err(rid: UInt32, code: UInt8)
    case cancel(rid: UInt32, mid: Data)

    public func encode() -> Data {
        var out = Data()
        switch self {
        case let .hello(ver, id, ticket):
            out.reserveCapacity(42)
            out.append(1)
            out.append(ver)
            appendU64LE(&out, id)
            out.append(ticket.prefix(32))
        case let .ping(t):
            out.reserveCapacity(5)
            out.append(2)
            appendLE(&out, t)
        case let .pong(t):
            out.reserveCapacity(5)
            out.append(3)
            appendLE(&out, t)
        case let .listReq(rid, mid):
            out.reserveCapacity(21)
            out.append(4)
            appendLE(&out, rid)
            out.append(mid.prefix(16))
        case let .list(rid, seq, last, z):
            out.reserveCapacity(8 + z.count)
            out.append(5)
            appendLE(&out, rid)
            appendU16LE(&out, seq)
            out.append(last ? 1 : 0)
            out.append(z)
        case let .req(rid, mid, index, offset, len):
            out.reserveCapacity(37)
            out.append(6)
            appendLE(&out, rid)
            out.append(mid.prefix(16))
            appendLE(&out, index)
            appendU64LE(&out, offset)
            appendLE(&out, len)
        case let .data(rid, offset, bytes):
            out.reserveCapacity(13 + bytes.count)
            out.append(7)
            appendLE(&out, rid)
            appendU64LE(&out, offset)
            out.append(bytes)
        case let .err(rid, code):
            out.reserveCapacity(6)
            out.append(9)
            appendLE(&out, rid)
            out.append(code)
        case let .cancel(rid, mid):
            out.reserveCapacity(21)
            out.append(10)
            appendLE(&out, rid)
            out.append(mid.prefix(16))
        }
        return out
    }

    public static func decode(_ b: Data) -> FileFrame? {
        guard let t = b.first else { return nil }
        switch t {
        case 1 where b.count == 42:
            return .hello(ver: b[1], id: readU64LE(b, at: 2), ticket: Data(b[10..<42]))
        case 2 where b.count == 5:
            return .ping(readU32LE(b, at: 1))
        case 3 where b.count == 5:
            return .pong(readU32LE(b, at: 1))
        case 4 where b.count == 21:
            return .listReq(rid: readU32LE(b, at: 1), mid: Data(b[5..<21]))
        case 5 where b.count >= 8 && (b.count - 8) <= FileTransferUtil.blockSize:
            let rid = readU32LE(b, at: 1)
            let seq = readU16LE(b, at: 5)
            let last = b[7] != 0
            return .list(rid: rid, seq: seq, last: last, z: Data(b.dropFirst(8)))
        case 6 where b.count == 37:
            return .req(
                rid: readU32LE(b, at: 1),
                mid: Data(b[5..<21]),
                index: readU32LE(b, at: 21),
                offset: readU64LE(b, at: 25),
                len: readU32LE(b, at: 33)
            )
        case 7 where b.count > 13 && (b.count - 13) <= FileTransferUtil.blockSize:
            return .data(rid: readU32LE(b, at: 1), offset: readU64LE(b, at: 5), bytes: Data(b.dropFirst(13)))
        case 9 where b.count == 6:
            return .err(rid: readU32LE(b, at: 1), code: b[5])
        case 10 where b.count == 21:
            return .cancel(rid: readU32LE(b, at: 1), mid: Data(b[5..<21]))
        default:
            return nil
        }
    }
}

// MARK: - Multi-Peer KMLF Encrypted File Transfer Engine

public struct FileProgress: Equatable, Sendable {
    public let label: String
    public let doneBytes: UInt64
    public let totalBytes: UInt64
    public let active: Bool

    public init(label: String, doneBytes: UInt64, totalBytes: UInt64, active: Bool) {
        self.label = label
        self.doneBytes = doneBytes
        self.totalBytes = totalBytes
        self.active = active
    }
}

public final class FileTransferEngine: @unchecked Sendable {
    public var currentConfig: (@Sendable () -> KMConfig)?
    /// Sends Msg::FileDial to the specified target `nodeId`.
    public var onSendFileDial: (@Sendable (String) -> Void)?
    /// Called when files from `sourceNodeId` finish downloading to local cache.
    public var onFilesFetched: (@Sendable (String, [URL], FileSummary) -> Void)?
    public var onProgressChanged: (@Sendable (FileProgress?) -> Void)?
    public var onPendingOfferChanged: (@Sendable (FileSummary?) -> Void)?

    private struct MainSess: Sendable {
        let sid: UInt64
        let nodeId: String
        let isClient: Bool
        let peerIP: String
        let peerPort: UInt16
        let peerId: UInt64
        let ticket: Data
    }

    private struct LocalOffer {
        let mid: Data
        let scanned: FileScanner.Scanned
        var current: Bool
        let created: Date
        var lastReq: Date
        var compressedManifest: Data?
    }

    private final class FileConn: @unchecked Sendable {
        let id: UInt64
        let nodeId: String
        let fd: Int32
        private let txCond = NSCondition()
        private var ctlQ: [Data] = []
        private var dataQ: [Data] = []
        private var closed = false
        private var writerFinished = false

        init(id: UInt64, nodeId: String, fd: Int32) {
            self.id = id
            self.nodeId = nodeId
            self.fd = fd
        }

        func isAlive() -> Bool {
            txCond.lock(); defer { txCond.unlock() }; return !closed
        }

        func sendCtl(_ frame: FileFrame) {
            txCond.lock()
            if !closed {
                ctlQ.append(frame.encode())
                txCond.signal()
            }
            txCond.unlock()
        }

        func sendData(_ frame: FileFrame) -> Bool {
            txCond.lock()
            while !closed && dataQ.count >= 6 {
                _ = txCond.wait(until: Date().addingTimeInterval(0.1))
            }
            if closed {
                txCond.unlock()
                return false
            }
            dataQ.append(frame.encode())
            txCond.signal()
            txCond.unlock()
            return true
        }

        func close() {
            txCond.lock()
            let was = closed
            closed = true
            ctlQ.removeAll()
            dataQ.removeAll()
            txCond.broadcast()
            txCond.unlock()
            if !was {
                _ = Darwin.shutdown(fd, SHUT_RDWR)
            }
        }

        func waitWriterFinished() {
            txCond.lock()
            while !writerFinished {
                _ = txCond.wait(until: Date().addingTimeInterval(0.5))
            }
            txCond.unlock()
        }

        func runWriter(sealer initialSealer: Sealer, onLost: @escaping @Sendable (String, UInt64, String) -> Void) {
            defer {
                txCond.lock()
                writerFinished = true
                txCond.broadcast()
                txCond.unlock()
            }
            var sealer = initialSealer
            var nextPing = Date().addingTimeInterval(1.0)
            while true {
                let keepGoing = autoreleasepool { () -> Bool in
                    var batch: [Data] = []
                    txCond.lock()
                    while !closed && ctlQ.isEmpty && dataQ.isEmpty {
                        let now = Date()
                        if now >= nextPing { break }
                        _ = txCond.wait(until: nextPing)
                    }
                    if closed {
                        txCond.unlock()
                        return false
                    }
                    if Date() >= nextPing {
                        nextPing = Date().addingTimeInterval(1.0)
                        let t = UInt32(truncatingIfNeeded: SmoothClock.nowUs())
                        batch.append(FileFrame.ping(t).encode())
                    }
                    if !ctlQ.isEmpty {
                        batch.append(contentsOf: ctlQ)
                        ctlQ.removeAll(keepingCapacity: true)
                    }
                    if let d = dataQ.first {
                        dataQ.removeFirst()
                        batch.append(d)
                        txCond.broadcast()
                    }
                    txCond.unlock()

                    for plain in batch {
                        guard let ct = sealer.seal(plain) else {
                            close()
                            onLost(nodeId, id, "加密失败")
                            return false
                        }
                        var wire = Data(capacity: 4 + ct.count)
                        appendLE(&wire, UInt32(ct.count))
                        wire.append(ct)
                        if !PosixNet.writeAll(fd: fd, data: wire) {
                            close()
                            onLost(nodeId, id, "写通道失败")
                            return false
                        }
                    }
                    return true
                }
                if !keepGoing { return }
            }
        }
    }

    private final class PeerFileLink: @unchecked Sendable {
        let nodeId: String
        var mainSess: MainSess
        let connCond = NSCondition()
        var activeConn: FileConn?
        var connInstalledAt: Date?

        init(mainSess: MainSess) {
            self.nodeId = mainSess.nodeId
            self.mainSess = mainSess
        }

        func closeConn(reason: String) {
            connCond.lock()
            let c = activeConn
            activeConn = nil
            connInstalledAt = nil
            connCond.broadcast()
            connCond.unlock()
            if let c {
                c.close()
                kmlog("文件[\(nodeId)]：关闭文件通道（\(reason)）")
            }
        }
    }

    private struct CancelKey: Hashable, Sendable {
        let connId: UInt64
        let rid: UInt32
        let mid: Data
    }

    private struct FileErrCode: Error, Sendable {
        let code: UInt8
    }

    private final class ListWaiter: @unchecked Sendable {
        let connId: UInt64
        var compressed = Data()
        var expectedSeq: UInt16 = 0
        var result: Result<Data, FileErrCode>?
        let sem = DispatchSemaphore(value: 0)

        init(connId: UInt64) { self.connId = connId }
    }

    private final class BlockWaiter: @unchecked Sendable {
        let connId: UInt64
        let expectedOffset: UInt64
        let expectedLen: Int
        var buffer: Data
        var result: Result<Data, FileErrCode>?
        let sem = DispatchSemaphore(value: 0)

        init(connId: UInt64, expectedOffset: UInt64, expectedLen: Int) {
            self.connId = connId
            self.expectedOffset = expectedOffset
            self.expectedLen = expectedLen
            self.buffer = Data()
            self.buffer.reserveCapacity(expectedLen)
        }
    }

    private let instanceId: UInt64
    private let lock = NSLock()
    private var links: [String: PeerFileLink] = [:]
    private var nextConnId: UInt64 = 1
    private var nextRid: UInt32 = 1

    private var offers: [LocalOffer] = []
    private var listWaiters: [UInt32: ListWaiter] = [:]
    private var blockWaiters: [UInt32: BlockWaiter] = [:]
    private var cancelledServes: Set<CancelKey> = []

    private var pendingOffer: (sourceNodeId: String, summary: FileSummary)?
    private var fetchCancelled = false
    private var fetchGen: UInt64 = 0

    public init(instanceId: UInt64 = KMProto.instanceId) {
        self.instanceId = instanceId
        cleanupOldCache()
    }

    public func sessionUp(peer: PeerInfo) {
        let sess = MainSess(
            sid: peer.sid,
            nodeId: peer.nodeId,
            isClient: peer.isClient,
            peerIP: peer.peerIP,
            peerPort: peer.peerPort,
            peerId: peer.peerId,
            ticket: peer.fileTicket
        )

        var oldLinkToClose: PeerFileLink?
        var clearPending = false

        lock.lock()
        if let existing = links[peer.nodeId] {
            let restarted = existing.mainSess.peerId != 0 && peer.peerId != 0 && existing.mainSess.peerId != peer.peerId
            existing.mainSess = sess
            if restarted {
                oldLinkToClose = existing
                if pendingOffer?.sourceNodeId == peer.nodeId {
                    pendingOffer = nil
                    clearPending = true
                }
            }
        } else {
            links[peer.nodeId] = PeerFileLink(mainSess: sess)
        }
        lock.unlock()

        oldLinkToClose?.closeConn(reason: "对方重启")
        if clearPending {
            onPendingOfferChanged?(nil)
        }
    }

    public func sessionDown(nodeId: String, sid: UInt64) {
        var removed: PeerFileLink?
        var clearPending = false

        lock.lock()
        if let link = links[nodeId], link.mainSess.sid == sid {
            removed = links.removeValue(forKey: nodeId)
            if pendingOffer?.sourceNodeId == nodeId {
                pendingOffer = nil
                clearPending = true
            }
        }
        lock.unlock()

        if let removed {
            removed.closeConn(reason: "主会话断开")
            if clearPending {
                onPendingOfferChanged?(nil)
                onProgressChanged?(nil)
            }
        }
    }

    public func stop() {
        cancelCurrentFetch()
        lock.lock()
        let all = Array(links.values)
        links.removeAll()
        lock.unlock()
        for link in all {
            link.closeConn(reason: "程序退出")
        }
    }

    /// Registers Mac-copied files to be served to ANY authenticated peer holding the 128-bit `mid`.
    public func registerLocalFiles(urls: [URL]) -> FileSummary? {
        guard let scanned = FileScanner.expand(urls: urls) else {
            return nil
        }
        let mid = FileTransferUtil.newMid()
        let summary = scanned.manifest.summary(mid: mid)
        let now = Date()

        lock.lock()
        offers.removeAll { now.timeIntervalSince($0.created) > 86400 || (!$0.current && now.timeIntervalSince($0.lastReq) > 600) }
        for i in offers.indices where offers[i].current {
            offers[i].current = false
            offers[i].lastReq = now
        }
        while offers.count > 2 {
            offers.removeFirst()
        }
        offers.append(LocalOffer(mid: mid, scanned: scanned, current: true, created: now, lastReq: now, compressedManifest: nil))
        lock.unlock()

        kmlog("文件：已登记本机复制清单（\(summary.displayLabel)，共 \(summary.count) 项，\(formatBytes(summary.bytes))）")
        return summary
    }

    public func retireLocalOffers() {
        let now = Date()
        lock.lock()
        for i in offers.indices where offers[i].current {
            offers[i].current = false
            offers[i].lastReq = now
        }
        lock.unlock()
    }

    /// Called when peer `nodeId` sends Msg::FileDial (we are the main session client -> dial KMLF!).
    /// If our cached file connection is older than 1.5s, treat it as stale/half-open and force a redial.
    public func handleFileDial(nodeId: String, sid: UInt64) {
        lock.lock()
        let link = links[nodeId]
        let sess = link?.mainSess
        lock.unlock()
        guard let link, let sess, sess.sid == sid, sess.isClient else { return }

        var staleConn: FileConn?
        link.connCond.lock()
        if let c = link.activeConn, c.isAlive() {
            let age = link.connInstalledAt.map { Date().timeIntervalSince($0) } ?? 999.0
            if age < 1.5 {
                link.connCond.unlock()
                return
            }
            staleConn = c
            link.activeConn = nil
            link.connInstalledAt = nil
            link.connCond.broadcast()
        }
        link.connCond.unlock()

        if let staleConn {
            kmlog("文件[\(nodeId)]：收到对端重拨请求，关闭疑似半开的旧文件通道")
            staleConn.close()
        }

        DispatchQueue.global(qos: .userInitiated).async { [weak self] in
            _ = self?.dialFileConn(link: link, sess: sess)
        }
    }

    /// Called by NetEngine listener when an inbound TCP connection starts with `KMLF`.
    /// Runs handshake first and matches `(peerId, ticket)` against all active sessions!
    public func acceptInbound(fd: Int32) -> Bool {
        lock.lock()
        let hasAny = !links.isEmpty
        lock.unlock()
        guard hasAny else { return false }

        DispatchQueue.global(qos: .userInitiated).async { [weak self] in
            guard let self else { Darwin.close(fd); return }
            if !self.handshakeInboundFileConn(fd: fd) {
                Darwin.close(fd)
            }
        }
        return true
    }

    /// Called when peer `fromNodeId` sends Msg::ClipFiles.
    public func handleRemoteClipFiles(fromNodeId: String, summary: FileSummary) {
        lock.lock()
        pendingOffer = (fromNodeId, summary)
        lock.unlock()
        onPendingOfferChanged?(summary)

        let cfg = currentConfig?().clipboard ?? ClipboardConfig()
        guard cfg.enabled && cfg.files else { return }
        let limitBytes = UInt64(cfg.maxFileAutoFetchMB) * 1024 * 1024
        if summary.bytes <= limitBytes {
            kmlog("文件：收到对端文件摘要「\(summary.displayLabel)」（\(formatBytes(summary.bytes))），自动拉取中…")
            startFetch(sourceNodeId: fromNodeId, summary: summary)
        } else {
            kmlog("文件：收到对端文件「\(summary.displayLabel)」（\(formatBytes(summary.bytes))，超过自动预取上限 \(cfg.maxFileAutoFetchMB) MB，可在菜单栏/设置中手动下载）")
        }
    }

    public func fetchPendingManual() {
        lock.lock()
        let offer = pendingOffer
        lock.unlock()
        guard let offer else { return }
        startFetch(sourceNodeId: offer.sourceNodeId, summary: offer.summary)
    }

    public func cancelCurrentFetch() {
        lock.lock()
        fetchCancelled = true
        fetchGen &+= 1
        let offer = pendingOffer
        let link = offer.flatMap { links[$0.sourceNodeId] }
        lock.unlock()

        if let link, let midHex = offer?.summary.mid, let mid = FileTransferUtil.parseMid(midHex) {
            link.connCond.lock()
            let conn = link.activeConn
            link.connCond.unlock()
            conn?.sendCtl(.cancel(rid: 0, mid: mid))
        }
        onProgressChanged?(nil)
    }

    // MARK: - Handshake & Connection Management

    private func ensureFileConn(nodeId: String, timeoutSec: Double = 8.0) -> FileConn? {
        let deadline = Date().addingTimeInterval(timeoutSec)
        var lastAsked: Date?

        while Date() < deadline {
            lock.lock()
            let link = links[nodeId]
            let sess = link?.mainSess
            lock.unlock()
            guard let link, let sess else { return nil }

            link.connCond.lock()
            if let c = link.activeConn, c.isAlive() {
                link.connCond.unlock()
                return c
            }
            link.connCond.unlock()

            if sess.isClient {
                if let c = dialFileConn(link: link, sess: sess) {
                    return c
                }
                Thread.sleep(forTimeInterval: 0.3)
            } else {
                if lastAsked == nil || Date().timeIntervalSince(lastAsked!) >= 1.5 {
                    lastAsked = Date()
                    onSendFileDial?(nodeId)
                }
                link.connCond.lock()
                if link.activeConn?.isAlive() != true {
                    _ = link.connCond.wait(until: min(deadline, Date().addingTimeInterval(0.3)))
                }
                link.connCond.unlock()
            }
        }
        return nil
    }

    @discardableResult
    private func dialFileConn(link: PeerFileLink, sess: MainSess) -> FileConn? {
        guard let sa = PosixNet.resolveIPv4(peer: sess.peerIP, defaultPort: sess.peerPort) else { return nil }
        guard let fd = PosixNet.connectTimeout(addr: sa, timeoutMs: 2000) else { return nil }
        if handshakeOutboundFileConn(fd: fd, link: link, sess: sess) {
            link.connCond.lock()
            let c = link.activeConn
            link.connCond.unlock()
            return c
        }
        Darwin.close(fd)
        return nil
    }

    private func handshakeOutboundFileConn(fd: Int32, link: PeerFileLink, sess: MainSess) -> Bool {
        guard let cfg = currentConfig?(), let psk = cfg.keyBytes else { return false }
        PosixNet.configureTcpSocket(fd: fd, sndBuf: 64 * 1024, timeoutSec: 2)

        let eph = KMCrypto.Ephemeral()
        let myNonce = KMCrypto.random32()
        var hsOut = Data(capacity: 68)
        hsOut.append(KMProto.fileMagic)
        hsOut.append(myNonce)
        hsOut.append(eph.publicKeyBytes)

        guard PosixNet.writeAll(fd: fd, data: hsOut),
              let hsIn = PosixNet.readExact(fd: fd, count: 68),
              hsIn.prefix(4) == KMProto.fileMagic else { return false }

        let nonceC = myNonce
        let nonceS = Data(hsIn[4..<36])
        let peerPub = Data(hsIn[36..<68])
        guard let dh = eph.agree(peerPublicKeyBytes: peerPub) else { return false }

        let (c2s, s2c) = KMCrypto.deriveFile(psk: psk, dh: dh, nonceC: nonceC, nonceS: nonceS)
        var sealer = Sealer(keyBytes: c2s)
        var opener = Opener(keyBytes: s2c)

        let helloFrame = FileFrame.hello(ver: FileFrame.ver, id: instanceId, ticket: sess.ticket).encode()
        guard sendEnc(fd: fd, sealer: &sealer, plain: helloFrame),
              let first = readEnc(fd: fd, opener: &opener, maxLen: 256),
              case let .hello(ver, id, ticket) = FileFrame.decode(first),
              ver == FileFrame.ver, id != instanceId, id == sess.peerId, ticket == sess.ticket else {
            kmlog("文件连接 Hello 校验失败（主动）")
            return false
        }

        installFileConn(fd: fd, link: link, sealer: sealer, opener: opener, isClient: true)
        return true
    }

    private func handshakeInboundFileConn(fd: Int32) -> Bool {
        guard let cfg = currentConfig?(), let psk = cfg.keyBytes else { return false }
        PosixNet.configureTcpSocket(fd: fd, sndBuf: 64 * 1024, timeoutSec: 2)

        let eph = KMCrypto.Ephemeral()
        let myNonce = KMCrypto.random32()
        var hsOut = Data(capacity: 68)
        hsOut.append(KMProto.fileMagic)
        hsOut.append(myNonce)
        hsOut.append(eph.publicKeyBytes)

        // KMLF magic was already consumed by NetEngine listener
        guard let rest = PosixNet.readExact(fd: fd, count: 64),
              PosixNet.writeAll(fd: fd, data: hsOut) else { return false }

        let nonceC = Data(rest[0..<32])
        let nonceS = myNonce
        let peerPub = Data(rest[32..<64])
        guard let dh = eph.agree(peerPublicKeyBytes: peerPub) else { return false }

        let (c2s, s2c) = KMCrypto.deriveFile(psk: psk, dh: dh, nonceC: nonceC, nonceS: nonceS)
        var sealer = Sealer(keyBytes: s2c)
        var opener = Opener(keyBytes: c2s)

        guard let first = readEnc(fd: fd, opener: &opener, maxLen: 256),
              case let .hello(ver, id, ticket) = FileFrame.decode(first),
              ver == FileFrame.ver, id != instanceId else {
            kmlog("文件连接 Hello 解码失败（被动）")
            return false
        }

        // Match (peerId, ticket) against all active main sessions!
        lock.lock()
        let matched: (link: PeerFileLink, ticket: Data)? = links.values
            .first { $0.mainSess.peerId == id && $0.mainSess.ticket == ticket }
            .map { ($0, $0.mainSess.ticket) }
        lock.unlock()

        guard let matched else {
            kmlog("文件连接未匹配到有效主会话（id=\(id)）")
            return false
        }

        let helloReply = FileFrame.hello(ver: FileFrame.ver, id: instanceId, ticket: matched.ticket).encode()
        guard sendEnc(fd: fd, sealer: &sealer, plain: helloReply) else { return false }

        installFileConn(fd: fd, link: matched.link, sealer: sealer, opener: opener, isClient: false)
        return true
    }

    private func sendEnc(fd: Int32, sealer: inout Sealer, plain: Data) -> Bool {
        guard let ct = sealer.seal(plain) else { return false }
        var w = Data(capacity: 4 + ct.count)
        appendLE(&w, UInt32(ct.count))
        w.append(ct)
        return PosixNet.writeAll(fd: fd, data: w)
    }

    private func readEnc(fd: Int32, opener: inout Opener, maxLen: Int) -> Data? {
        guard let lb = PosixNet.readExact(fd: fd, count: 4) else { return nil }
        let n = Int(readU32LE(lb, at: 0))
        guard n >= 16 && n <= maxLen else { return nil }
        guard let ct = PosixNet.readExact(fd: fd, count: n) else { return nil }
        return opener.open(ct)
    }

    private func installFileConn(fd: Int32, link: PeerFileLink, sealer: Sealer, opener: Opener, isClient: Bool) {
        PosixNet.setTimeouts(fd: fd, readSec: 6, writeSec: 5)

        lock.lock()
        let cid = nextConnId
        nextConnId += 1
        lock.unlock()

        let conn = FileConn(id: cid, nodeId: link.nodeId, fd: fd)
        link.connCond.lock()
        let old = link.activeConn
        link.activeConn = conn
        link.connInstalledAt = Date()
        link.connCond.broadcast()
        link.connCond.unlock()
        old?.close()

        kmlog("文件[\(link.nodeId)]：KMLF 加密文件通道已建立（\(isClient ? "主动" : "被动")）")

        let txSealer = sealer
        let rxOpener = opener
        let wThread = Thread { [weak self] in
            let owner = self
            conn.runWriter(sealer: txSealer) { nid, lostId, why in
                owner?.onConnLost(nodeId: nid, id: lostId, reason: why)
            }
        }
        wThread.name = "kmlink-fconn-tx-\(cid)"
        wThread.start()

        let rThread = Thread { [weak self] in
            self?.runFileReader(conn: conn, opener: rxOpener)
        }
        rThread.name = "kmlink-fconn-rx-\(cid)"
        rThread.start()
    }

    private func runFileReader(conn: FileConn, opener initialOpener: Opener) {
        var opener = initialOpener
        defer {
            conn.close()
            conn.waitWriterFinished()
            Darwin.close(conn.fd)
        }

        let maxCT = FileTransferUtil.blockSize + 64 + 16
        while conn.isAlive() {
            let keepGoing = autoreleasepool { () -> Bool in
                guard let lb = PosixNet.readExact(fd: conn.fd, count: 4) else {
                    onConnLost(nodeId: conn.nodeId, id: conn.id, reason: "连接断开或超时")
                    return false
                }
                let len = Int(readU32LE(lb, at: 0))
                guard len >= 16 && len <= maxCT,
                      let ct = PosixNet.readExact(fd: conn.fd, count: len),
                      let plain = opener.open(ct),
                      let frame = FileFrame.decode(plain) else {
                    onConnLost(nodeId: conn.nodeId, id: conn.id, reason: "帧校验失败")
                    return false
                }

                switch frame {
                case let .ping(t):
                    conn.sendCtl(.pong(t))
                case .pong, .hello:
                    break
                case let .listReq(rid, mid):
                    serveListReq(conn: conn, rid: rid, mid: mid)
                case let .req(rid, mid, index, offset, reqLen):
                    serveDataReq(conn: conn, rid: rid, mid: mid, index: index, offset: offset, len: reqLen)
                case let .cancel(rid, mid):
                    markServeCancelled(connId: conn.id, rid: rid, mid: mid)
                case let .list(rid, seq, last, z):
                    handleListChunk(rid: rid, seq: seq, last: last, z: z)
                case let .data(rid, offset, bytes):
                    handleDataChunk(rid: rid, offset: offset, bytes: bytes)
                case let .err(rid, code):
                    handleErrFrame(rid: rid, code: code)
                }
                return true
            }
            if !keepGoing { return }
        }
    }

    private func onConnLost(nodeId: String, id: UInt64, reason: String) {
        lock.lock()
        let link = links[nodeId]
        lock.unlock()

        var wasCurrent = false
        var c: FileConn?
        if let link {
            link.connCond.lock()
            if link.activeConn?.id == id {
                wasCurrent = true
                c = link.activeConn
                link.activeConn = nil
                link.connInstalledAt = nil
                link.connCond.broadcast()
            }
            link.connCond.unlock()
        }
        c?.close()

        // Wake any pending fetch waiters tied to this lost connection
        lock.lock()
        cancelledServes = cancelledServes.filter { $0.connId != id }
        for (_, w) in listWaiters where w.connId == id {
            if w.result == nil {
                w.result = .failure(FileErrCode(code: FileFrame.errRead))
                w.sem.signal()
            }
        }
        for (_, w) in blockWaiters where w.connId == id {
            if w.result == nil {
                w.result = .failure(FileErrCode(code: FileFrame.errRead))
                w.sem.signal()
            }
        }
        lock.unlock()

        if wasCurrent {
            kmlog("文件[\(nodeId)]：KMLF 通道断开（\(reason)）")
        }
    }

    // MARK: - Serving (Mac -> any authenticated peer holding `mid`)

    private func serveListReq(conn: FileConn, rid: UInt32, mid: Data) {
        let compressed: Data? = {
            lock.lock()
            defer { lock.unlock() }
            let now = Date()
            guard let idx = offers.firstIndex(where: { $0.mid == mid }) else { return nil }
            offers[idx].lastReq = now
            if let cached = offers[idx].compressedManifest { return cached }
            guard let json = try? JSONEncoder().encode(offers[idx].scanned.manifest),
                  let z = RawDeflate.compress(json, level: 6) else { return nil }
            offers[idx].compressedManifest = z
            return z
        }()

        guard let z = compressed else {
            conn.sendCtl(.err(rid: rid, code: FileFrame.errExpired))
            return
        }
        if z.isEmpty {
            conn.sendCtl(.list(rid: rid, seq: 0, last: true, z: Data()))
            return
        }
        var off = 0
        var seq: UInt16 = 0
        while off < z.count {
            let end = min(off + FileTransferUtil.blockSize, z.count)
            let last = end >= z.count
            conn.sendCtl(.list(rid: rid, seq: seq, last: last, z: Data(z[off..<end])))
            off = end
            seq &+= 1
        }
    }

    private func markServeCancelled(connId: UInt64, rid: UInt32, mid: Data) {
        lock.lock()
        if cancelledServes.count > 256 {
            cancelledServes.removeAll(keepingCapacity: true)
        }
        cancelledServes.insert(CancelKey(connId: connId, rid: rid, mid: mid))
        lock.unlock()
    }

    private func isServeCancelled(connId: UInt64, rid: UInt32, mid: Data) -> Bool {
        lock.lock()
        defer { lock.unlock() }
        return cancelledServes.contains(CancelKey(connId: connId, rid: rid, mid: mid))
            || cancelledServes.contains(CancelKey(connId: connId, rid: 0, mid: mid))
    }

    private func serveDataReq(conn: FileConn, rid: UInt32, mid: Data, index: UInt32, offset: UInt64, len: UInt32) {
        let target: (url: URL, item: FileManifestItem)? = {
            lock.lock()
            defer { lock.unlock() }
            guard let idx = offers.firstIndex(where: { $0.mid == mid }) else { return nil }
            offers[idx].lastReq = Date()
            let i = Int(index)
            guard i >= 0 && i < offers[idx].scanned.manifest.items.count else { return nil }
            return (offers[idx].scanned.urls[i], offers[idx].scanned.manifest.items[i])
        }()

        guard let (url, item) = target else {
            conn.sendCtl(.err(rid: rid, code: FileFrame.errExpired))
            return
        }
        guard !item.d, len > 0, len <= FileTransferUtil.maxReqLen,
              offset <= item.s, offset + UInt64(len) <= item.s else {
            conn.sendCtl(.err(rid: rid, code: FileFrame.errBadReq))
            return
        }

        DispatchQueue.global(qos: .utility).async { [weak self] in
            guard let self else { return }
            guard let fh = try? FileHandle(forReadingFrom: url) else {
                conn.sendCtl(.err(rid: rid, code: FileManager.default.fileExists(atPath: url.path) ? FileFrame.errRead : FileFrame.errGone))
                return
            }
            defer { try? fh.close() }
            do {
                try fh.seek(toOffset: offset)
                var curOff = offset
                let end = offset + UInt64(len)
                while curOff < end {
                    if self.isServeCancelled(connId: conn.id, rid: rid, mid: mid) || !conn.isAlive() {
                        return
                    }
                    let want = Int(min(UInt64(FileTransferUtil.blockSize), end - curOff))
                    guard let chunk = try fh.read(upToCount: want), chunk.count == want else {
                        conn.sendCtl(.err(rid: rid, code: FileFrame.errChanged))
                        return
                    }
                    if !conn.sendData(.data(rid: rid, offset: curOff, bytes: chunk)) {
                        return
                    }
                    curOff += UInt64(want)
                }
            } catch {
                conn.sendCtl(.err(rid: rid, code: FileFrame.errRead))
            }
        }
    }

    // MARK: - Fetching (originating peer -> Mac)

    private func startFetch(sourceNodeId: String, summary: FileSummary) {
        lock.lock()
        fetchGen &+= 1
        let myGen = fetchGen
        fetchCancelled = false
        lock.unlock()

        DispatchQueue.global(qos: .userInitiated).async { [weak self] in
            self?.runFetch(sourceNodeId: sourceNodeId, summary: summary, gen: myGen)
        }
    }

    private func isFetchCancelled(gen: UInt64) -> Bool {
        lock.lock()
        defer { lock.unlock() }
        return fetchCancelled || fetchGen != gen
    }

    private func closeConnIfMatching(nodeId: String, connId: UInt64, reason: String) {
        lock.lock()
        let link = links[nodeId]
        lock.unlock()
        guard let link else { return }
        var toClose: FileConn?
        link.connCond.lock()
        if link.activeConn?.id == connId {
            toClose = link.activeConn
            link.activeConn = nil
            link.connInstalledAt = nil
            link.connCond.broadcast()
        }
        link.connCond.unlock()
        if let toClose {
            kmlog("文件[\(nodeId)]：重置文件通道（\(reason)）")
            toClose.close()
        }
    }

    private static func isPermanentFileError(_ code: UInt8) -> Bool {
        code == FileFrame.errGone || code == FileFrame.errChanged || code == FileFrame.errExpired || code == FileFrame.errBadReq
    }

    private func runFetch(sourceNodeId: String, summary: FileSummary, gen: UInt64) {
        guard let mid = FileTransferUtil.parseMid(summary.mid) else { return }
        onProgressChanged?(FileProgress(label: summary.displayLabel, doneBytes: 0, totalBytes: summary.bytes, active: true))

        var fetchedManifest: FileManifest?
        for attempt in 1...3 {
            if isFetchCancelled(gen: gen) {
                onProgressChanged?(nil)
                return
            }
            guard let conn = ensureFileConn(nodeId: sourceNodeId, timeoutSec: 10.0) else {
                if attempt == 3 {
                    kmlog("文件[\(sourceNodeId)]：建立 KMLF 连接失败")
                    onProgressChanged?(nil)
                    return
                }
                Thread.sleep(forTimeInterval: 0.25)
                continue
            }
            guard !isFetchCancelled(gen: gen) else { return }

            switch fetchManifest(conn: conn, mid: mid) {
            case let .success(man):
                fetchedManifest = man
            case let .failure(err):
                if Self.isPermanentFileError(err.code) || attempt == 3 {
                    kmlog("文件[\(sourceNodeId)]：拉取对端清单失败（code=\(err.code)）")
                    onProgressChanged?(nil)
                    return
                }
                closeConnIfMatching(nodeId: sourceNodeId, connId: conn.id, reason: "拉清单重试 \(attempt)/3")
                Thread.sleep(forTimeInterval: 0.25)
            }
            if fetchedManifest != nil { break }
        }

        guard let manifest = fetchedManifest else {
            onProgressChanged?(nil)
            return
        }
        guard FileTransferUtil.validate(manifest) else {
            kmlog("文件[\(sourceNodeId)]：对端清单校验未通过")
            onProgressChanged?(nil)
            return
        }

        guard let stageRoot = Self.cacheRootURL()?.appendingPathComponent(summary.mid, isDirectory: true) else {
            onProgressChanged?(nil)
            return
        }
        let fm = FileManager.default
        try? fm.removeItem(at: stageRoot)
        do {
            try fm.createDirectory(at: stageRoot, withIntermediateDirectories: true)
        } catch {
            kmlog("文件：创建缓存目录失败：\(error)")
            onProgressChanged?(nil)
            return
        }

        var doneBytes: UInt64 = 0
        var lastReport = Date()
        let reqChunk: UInt32 = 256 * 1024

        for (index, item) in manifest.items.enumerated() {
            if isFetchCancelled(gen: gen) {
                try? fm.removeItem(at: stageRoot)
                return
            }
            let relPath = item.p.replacingOccurrences(of: "\\", with: "/")
            let destURL = stageRoot.appendingPathComponent(relPath)

            if item.d {
                do {
                    try fm.createDirectory(at: destURL, withIntermediateDirectories: true)
                } catch {
                    try? fm.removeItem(at: stageRoot)
                    onProgressChanged?(nil)
                    return
                }
                continue
            }

            try? fm.createDirectory(at: destURL.deletingLastPathComponent(), withIntermediateDirectories: true)
            guard fm.createFile(atPath: destURL.path, contents: nil),
                  let fh = try? FileHandle(forWritingTo: destURL) else {
                try? fm.removeItem(at: stageRoot)
                onProgressChanged?(nil)
                return
            }

            var off: UInt64 = 0
            var fileOK = true
            while off < item.s {
                if isFetchCancelled(gen: gen) {
                    fileOK = false
                    break
                }
                let want = UInt32(min(UInt64(reqChunk), item.s - off))
                var chunkOK = false
                for attempt in 1...3 {
                    if isFetchCancelled(gen: gen) { break }
                    let outcome: Result<Data, FileErrCode> = autoreleasepool {
                        guard let curConn = ensureFileConn(nodeId: sourceNodeId, timeoutSec: 10.0) else {
                            return .failure(FileErrCode(code: FileFrame.errRead))
                        }
                        let res = fetchBlock(conn: curConn, mid: mid, index: UInt32(index), offset: off, len: want)
                        if case let .failure(err) = res, !Self.isPermanentFileError(err.code) {
                            closeConnIfMatching(nodeId: sourceNodeId, connId: curConn.id, reason: "分块重试 \(attempt)/3")
                        }
                        return res
                    }
                    switch outcome {
                    case let .success(block):
                        do {
                            try fh.write(contentsOf: block)
                            chunkOK = true
                        } catch {
                            chunkOK = false
                        }
                    case let .failure(err):
                        if Self.isPermanentFileError(err.code) {
                            kmlog("文件：对端返回不可恢复错误（code=\(err.code)，\(item.p)）")
                            chunkOK = false
                            break
                        }
                        if attempt < 3 {
                            Thread.sleep(forTimeInterval: 0.25)
                            continue
                        }
                    }
                    break
                }
                if !chunkOK {
                    fileOK = false
                    break
                }
                off += UInt64(want)
                doneBytes += UInt64(want)

                if Date().timeIntervalSince(lastReport) >= 0.2 {
                    lastReport = Date()
                    onProgressChanged?(FileProgress(label: summary.displayLabel, doneBytes: doneBytes, totalBytes: summary.bytes, active: true))
                }
            }
            try? fh.close()
            guard fileOK else {
                try? fm.removeItem(at: stageRoot)
                kmlog("文件：下载失败或已取消（\(item.p)）")
                onProgressChanged?(nil)
                return
            }
            if let mdate = FileTransferUtil.date(fromFiletime: item.m) {
                try? fm.setAttributes([.modificationDate: mdate], ofItemAtPath: destURL.path)
            }
        }

        let topURLs = manifest.topLevelItems.map { stageRoot.appendingPathComponent($0.p) }
        onProgressChanged?(nil)
        kmlog("文件：已拉取「\(summary.displayLabel)」（\(formatBytes(doneBytes))）并写入剪贴板，可直接 ⌘V 粘贴")
        onFilesFetched?(sourceNodeId, topURLs, summary)
    }

    private func allocRid() -> UInt32 {
        lock.lock()
        defer { lock.unlock() }
        nextRid &+= 1
        if nextRid == 0 { nextRid = 1 }
        return nextRid
    }

    private func fetchManifest(conn: FileConn, mid: Data) -> Result<FileManifest, FileErrCode> {
        let rid = allocRid()
        let waiter = ListWaiter(connId: conn.id)
        lock.lock()
        listWaiters[rid] = waiter
        lock.unlock()

        conn.sendCtl(.listReq(rid: rid, mid: mid))
        let waitRes = waiter.sem.wait(timeout: .now() + 15.0)

        lock.lock()
        let done = listWaiters.removeValue(forKey: rid)
        lock.unlock()

        guard waitRes == .success, let res = done?.result else {
            return .failure(FileErrCode(code: FileFrame.errRead))
        }
        switch res {
        case let .failure(err):
            return .failure(err)
        case let .success(compressed):
            guard let raw = inflateDynamic(compressed, maxLen: FileTransferUtil.maxListRaw),
                  let manifest = try? JSONDecoder().decode(FileManifest.self, from: raw) else {
                return .failure(FileErrCode(code: FileFrame.errBadReq))
            }
            return .success(manifest)
        }
    }

    private func fetchBlock(conn: FileConn, mid: Data, index: UInt32, offset: UInt64, len: UInt32) -> Result<Data, FileErrCode> {
        let rid = allocRid()
        let waiter = BlockWaiter(connId: conn.id, expectedOffset: offset, expectedLen: Int(len))
        lock.lock()
        blockWaiters[rid] = waiter
        lock.unlock()

        conn.sendCtl(.req(rid: rid, mid: mid, index: index, offset: offset, len: len))
        let waitRes = waiter.sem.wait(timeout: .now() + 20.0)

        lock.lock()
        let done = blockWaiters.removeValue(forKey: rid)
        lock.unlock()

        guard waitRes == .success, let res = done?.result else {
            return .failure(FileErrCode(code: FileFrame.errRead))
        }
        return res
    }

    private func handleListChunk(rid: UInt32, seq: UInt16, last: Bool, z: Data) {
        lock.lock()
        guard let w = listWaiters[rid] else { lock.unlock(); return }
        if seq != w.expectedSeq || w.compressed.count + z.count > FileTransferUtil.maxListRaw {
            w.result = .failure(FileErrCode(code: FileFrame.errBadReq))
            lock.unlock()
            w.sem.signal()
            return
        }
        w.compressed.append(z)
        w.expectedSeq &+= 1
        if last {
            w.result = .success(w.compressed)
            lock.unlock()
            w.sem.signal()
        } else {
            lock.unlock()
        }
    }

    private func handleDataChunk(rid: UInt32, offset: UInt64, bytes: Data) {
        lock.lock()
        guard let w = blockWaiters[rid] else { lock.unlock(); return }
        let curOff = w.expectedOffset + UInt64(w.buffer.count)
        guard offset == curOff && w.buffer.count + bytes.count <= w.expectedLen else {
            w.result = .failure(FileErrCode(code: FileFrame.errBadReq))
            lock.unlock()
            w.sem.signal()
            return
        }
        w.buffer.append(bytes)
        if w.buffer.count == w.expectedLen {
            w.result = .success(w.buffer)
            lock.unlock()
            w.sem.signal()
        } else {
            lock.unlock()
        }
    }

    private func handleErrFrame(rid: UInt32, code: UInt8) {
        lock.lock()
        if let w = listWaiters[rid], w.result == nil {
            w.result = .failure(FileErrCode(code: code))
            lock.unlock()
            w.sem.signal()
            return
        }
        if let w = blockWaiters[rid], w.result == nil {
            w.result = .failure(FileErrCode(code: code))
            lock.unlock()
            w.sem.signal()
            return
        }
        lock.unlock()
    }

    // MARK: - Helpers

    private static func cacheRootURL() -> URL? {
        guard let base = FileManager.default.urls(for: .cachesDirectory, in: .userDomainMask).first else { return nil }
        let dir = base.appendingPathComponent("kmlink/files", isDirectory: true)
        try? FileManager.default.createDirectory(at: dir, withIntermediateDirectories: true)
        return dir
    }

    private func cleanupOldCache() {
        guard let root = Self.cacheRootURL(),
              let items = try? FileManager.default.contentsOfDirectory(at: root, includingPropertiesForKeys: [.contentModificationDateKey]) else {
            return
        }
        let cutoff = Date().addingTimeInterval(-24 * 3600)
        for u in items {
            if let d = (try? u.resourceValues(forKeys: [.contentModificationDateKey]))?.contentModificationDate, d < cutoff {
                try? FileManager.default.removeItem(at: u)
            }
        }
    }

    private func formatBytes(_ b: UInt64) -> String {
        if b < 1024 { return "\(b) B" }
        if b < 1024 * 1024 { return String(format: "%.1f KB", Double(b) / 1024.0) }
        return String(format: "%.1f MB", Double(b) / (1024.0 * 1024.0))
    }
}

/// Inflates raw deflate data of unknown uncompressed length up to `maxLen`.
public func inflateDynamic(_ compressed: Data, maxLen: Int) -> Data? {
    var stream = z_stream()
    guard inflateInit2_(&stream, -MAX_WBITS, ZLIB_VERSION, Int32(MemoryLayout<z_stream>.size)) == Z_OK else {
        return nil
    }
    defer { inflateEnd(&stream) }

    var out = Data()
    let chunkCap = 32 * 1024
    var buf = [UInt8](repeating: 0, count: chunkCap)

    let ok: Bool = compressed.withUnsafeBytes { inPtr in
        let inBase = inPtr.bindMemory(to: Bytef.self).baseAddress
        var inOff = 0
        while true {
            let inRem = compressed.count - inOff
            let step = min(inRem, Int(UInt32.max))
            stream.next_in = (inRem > 0 && inBase != nil) ? UnsafeMutablePointer(mutating: inBase!.advanced(by: inOff)) : nil
            stream.avail_in = uInt(step)

            repeat {
                let rc: Int32 = buf.withUnsafeMutableBytes { outPtr in
                    stream.next_out = outPtr.bindMemory(to: Bytef.self).baseAddress
                    stream.avail_out = uInt(chunkCap)
                    return inflate(&stream, Z_NO_FLUSH)
                }
                let produced = chunkCap - Int(stream.avail_out)
                if produced > 0 {
                    if out.count + produced > maxLen { return false }
                    out.append(contentsOf: buf[0..<produced])
                }
                if rc == Z_STREAM_END { return true }
                if rc != Z_OK && rc != Z_BUF_ERROR { return false }
            } while stream.avail_out == 0

            let consumed = step - Int(stream.avail_in)
            inOff += consumed
            if consumed == 0 && inRem > 0 { return false }
            if inOff >= compressed.count { return false }
        }
    }
    return ok ? out : nil
}

@inline(__always)
private func appendU16LE(_ data: inout Data, _ value: UInt16) {
    var le = value.littleEndian
    withUnsafeBytes(of: &le) { data.append(contentsOf: $0) }
}

@inline(__always)
private func appendU64LE(_ data: inout Data, _ value: UInt64) {
    var le = value.littleEndian
    withUnsafeBytes(of: &le) { data.append(contentsOf: $0) }
}

@inline(__always)
private func readU16LE(_ data: Data, at offset: Int) -> UInt16 {
    data.withUnsafeBytes { ptr in
        var v: UInt16 = 0
        memcpy(&v, ptr.baseAddress!.advanced(by: offset), 2)
        return UInt16(littleEndian: v)
    }
}

@inline(__always)
private func readU64LE(_ data: Data, at offset: Int) -> UInt64 {
    data.withUnsafeBytes { ptr in
        var v: UInt64 = 0
        memcpy(&v, ptr.baseAddress!.advanced(by: offset), 8)
        return UInt64(littleEndian: v)
    }
}
