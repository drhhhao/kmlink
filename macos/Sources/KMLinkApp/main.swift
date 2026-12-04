import AppKit
import Foundation
import KMLinkCore

private struct CLIOptions {
    var mode: String = "gui" // "gui" | "cli" | "keygen"
    var configPath: String?
    var peer: String?
    var key: String?
    var port: UInt16?
    var side: Side?
}

private func parseArgs(_ args: [String]) -> CLIOptions {
    var opts = CLIOptions()
    var i = 1
    while i < args.count {
        let a = args[i]
        switch a {
        case "keygen":
            opts.mode = "keygen"
        case "--cli", "--console":
            opts.mode = "cli"
        case "--config":
            if i + 1 < args.count { i += 1; opts.configPath = args[i] }
        case "--peer":
            if i + 1 < args.count { i += 1; opts.peer = args[i] }
        case "--key":
            if i + 1 < args.count { i += 1; opts.key = args[i] }
        case "--port":
            if i + 1 < args.count { i += 1; opts.port = UInt16(args[i]) }
        case "--side":
            if i + 1 < args.count { i += 1; opts.side = Side(rawValue: args[i].lowercased()) }
        default:
            break
        }
        i += 1
    }
    return opts
}

private let opts = parseArgs(CommandLine.arguments)
private let configURL = opts.configPath.map { URL(fileURLWithPath: $0) }

switch opts.mode {
case "keygen":
    print(KMCrypto.newKeyHex())
    exit(0)

case "cli":
    KMLogger.shared.echoToStdout = true
    MainActor.assumeIsolated {
        let controller = KMLinkController(
            configURL: configURL,
            overridePeer: opts.peer,
            overrideKey: opts.key,
            overridePort: opts.port,
            overrideSide: opts.side
        )
        controller.start()
        signal(SIGINT) { _ in exit(0) }
        signal(SIGTERM) { _ in exit(0) }
        RunLoop.main.run()
    }

default:
    MainActor.assumeIsolated {
        let app = NSApplication.shared
        let controller = KMLinkController(
            configURL: configURL,
            overridePeer: opts.peer,
            overrideKey: opts.key,
            overridePort: opts.port,
            overrideSide: opts.side
        )
        let delegate = MenuBarAppDelegate(controller: controller)
        app.delegate = delegate
        app.run()
    }
}
