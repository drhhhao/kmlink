import Foundation

/// Thread-safe ring-buffer + file + optional stdout logger.
public final class KMLogger: @unchecked Sendable {
    public static let shared = KMLogger()

    public struct Entry: Identifiable, Sendable {
        public let id: UInt64
        public let timestamp: String
        public let message: String
    }

    private let lock = NSLock()
    private var entries: [Entry] = []
    private var nextId: UInt64 = 1
    private let maxEntries = 300
    private var fileHandle: FileHandle?
    private let dateFormatter: DateFormatter
    public var echoToStdout: Bool = false
    public var onAppend: (@Sendable (Entry) -> Void)?

    private init() {
        let df = DateFormatter()
        df.dateFormat = "HH:mm:ss.SSS"
        self.dateFormatter = df

        if let dir = Self.appSupportDir() {
            let logURL = dir.appendingPathComponent("kmlink.log")
            if !FileManager.default.fileExists(atPath: logURL.path) {
                FileManager.default.createFile(atPath: logURL.path, contents: nil)
            }
            if let fh = try? FileHandle(forWritingTo: logURL) {
                _ = try? fh.seekToEnd()
                self.fileHandle = fh
            }
        }
    }

    public static func appSupportDir() -> URL? {
        guard let base = FileManager.default.urls(for: .applicationSupportDirectory, in: .userDomainMask).first else {
            return nil
        }
        let dir = base.appendingPathComponent("kmlink", isDirectory: true)
        try? FileManager.default.createDirectory(at: dir, withIntermediateDirectories: true)
        return dir
    }

    public func log(_ message: String) {
        lock.lock()
        let ts = dateFormatter.string(from: Date())
        let entry = Entry(id: nextId, timestamp: ts, message: message)
        nextId += 1
        entries.append(entry)
        if entries.count > maxEntries {
            entries.removeFirst(entries.count - maxEntries)
        }
        let line = "[\(ts)] \(message)\n"
        if let data = line.data(using: .utf8) {
            try? fileHandle?.write(contentsOf: data)
        }
        let echo = echoToStdout
        let cb = onAppend
        lock.unlock()

        if echo {
            fputs(line, stdout)
            fflush(stdout)
        }
        cb?(entry)
    }

    public func recentEntries() -> [Entry] {
        lock.lock()
        defer { lock.unlock() }
        return entries
    }
}

public func kmlog(_ message: String) {
    KMLogger.shared.log(message)
}
