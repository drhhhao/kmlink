import CoreGraphics
import Foundation
import KMLinkCore

private var passed = 0
private var failed = 0

@MainActor
private func check(_ cond: Bool, _ msg: String, file: String = #fileID, line: Int = #line) {
    if !cond {
        fputs("  FAIL [\(file):\(line)] \(msg)\n", stderr)
        failed += 1
    }
}

@MainActor
private func runTest(_ name: String, _ body: () -> Void) {
    let before = failed
    body()
    if failed == before {
        passed += 1
        print("  PASS \(name)")
    } else {
        print("  FAIL \(name)")
    }
}

print("Running KMLinkCore self-tests...")

runTest("crypto_derive_and_roundtrip") {
    let psk = Data(repeating: 7, count: 32)
    let dh = Data(repeating: 5, count: 32)
    let nc = Data(repeating: 1, count: 32)
    let ns = Data(repeating: 2, count: 32)

    let k1 = KMCrypto.derive(psk: psk, dh: dh, nonceC: nc, nonceS: ns)
    let k2 = KMCrypto.derive(psk: psk, dh: dh, nonceC: nc, nonceS: ns)
    check(k1.c2s == k2.c2s, "deterministic c2s")
    check(k1.udpS2C == k2.udpS2C, "deterministic udpS2C")

    let allKeys = [k1.c2s, k1.s2c, k1.udpC2S, k1.udpS2C, k1.audioC2S, k1.audioS2C, k1.fileTicket]
    check(Set(allKeys).count == allKeys.count, "all derived keys distinct")

    let a = KMCrypto.Ephemeral()
    let b = KMCrypto.Ephemeral()
    let s1 = a.agree(peerPublicKeyBytes: b.publicKeyBytes)
    let s2 = b.agree(peerPublicKeyBytes: a.publicKeyBytes)
    check(s1 != nil && s1 == s2, "x25519 agreement")
    check(KMCrypto.Ephemeral().agree(peerPublicKeyBytes: Data(repeating: 0, count: 32)) == nil, "low-order key rejected")

    var sealer = Sealer(keyBytes: k1.c2s)
    var opener = Opener(keyBytes: k1.c2s)
    let ct0 = sealer.seal(Data("hello".utf8))!
    let ct1 = sealer.seal(Data("world".utf8))!
    check(opener.open(ct1) == nil, "out-of-order rejected")
    var tampered = ct0
    tampered[0] ^= 1
    check(opener.open(tampered) == nil, "tamper rejected")
    check(opener.open(ct0) == Data("hello".utf8), "counter preserved after tamper")
    check(opener.open(ct0) == nil, "replay rejected")
    check(opener.open(ct1) == Data("world".utf8), "second frame opens")

    var wrongDir = Opener(keyBytes: k1.s2c)
    check(wrongDir.open(sealer.seal(Data("x".utf8))!) == nil, "direction isolation")
}

runTest("udp_crypto_monotonic") {
    let key = Data(repeating: 9, count: 32)
    var s = UdpSealer(keyBytes: key)
    var o = UdpOpener(keyBytes: key)
    let p0 = s.seal(Data("0".utf8))!
    let p1 = s.seal(Data("1".utf8))!
    let p2 = s.seal(Data("2".utf8))!
    let p3 = s.seal(Data("3".utf8))!

    check(o.open(p2) == Data("2".utf8), "skip lost packets")
    check(o.open(p0) == nil, "reject old p0")
    check(o.open(p1) == nil, "reject old p1")
    check(o.open(p2) == nil, "reject replay p2")
    check(o.open(p3) == Data("3".utf8), "accept newer p3")
}

runTest("protocol_rust_wire_format") {
    // Legacy v0.1.5 Rust Hello (no node_id / listen_port / lan_ips)
    let rustHello = #"{"type":"Hello","ver":2,"name":"工位电脑","monitors":[{"l":0,"t":0,"r":2560,"b":1440}],"udp_port":47900,"id":99,"dpis":[144],"caps":31,"num":2,"app":"0.1.5"}"#
    var frame = Data([KMProto.frameMsg])
    frame.append(Data(rustHello.utf8))

    if case let .msg(.hello(ver, name, monitors, udpPort, id, dpis, caps, num, app, nodeId, listenPort, lanIps, hidMons, hidDpis, _, _)) = FrameCodec.decode(frame) {
        check(ver == 2 && name == "工位电脑" && monitors == [KMRect(l: 0, t: 0, r: 2560, b: 1440)], "hello fields")
        check(udpPort == 47900 && id == 99 && dpis == [144] && caps == 31 && num == 2 && app == "0.1.5", "hello metadata")
        check(nodeId == "" && listenPort == 0 && lanIps.isEmpty && hidMons.isEmpty && hidDpis.isEmpty, "legacy hello multi defaults")
    } else {
        check(false, "decode Rust Hello JSON")
    }

    let msgs: [Msg] = [
        .layout(side: .left, offset: -120, scale: 1.5, rev: 1700000000000),
        .enter(epoch: 3, x: 10, y: 200, prev: 0),
        .leave(epoch: 3),
        .button(epoch: 3, x: 50, y: 60, button: .right, down: true),
        .wheel(epoch: 3, x: 50, y: 60, delta: -120, horizontal: false),
        .key(epoch: 3, scan: 0x1E, ext: false, vk: 0x41, down: true),
        .yield(epoch: 3),
        .move(epoch: 3, seq: 88, x: 100, y: 200),
        .clipText(text: "你好 Mac & Win"),
        .clipForget,
        .clipStart(id: 5, format: 8, rawLen: 4096),
        .share(mouse: true, kbd: false, rev: 42),
        .ping(t: 123456),
        .pong(t: 123456),
        .peers(peers: [PeerGossip(nodeId: "aabbccdd11223344", name: "WinB", addrs: ["192.168.1.20:47900"])]),
        .canvas(rev: 777, nodes: ["a": NodePos(x: 0, y: 0, scale: 1.0), "b": NodePos(x: 1920, y: -40, scale: 0.75)]),
        .audioRoute(target: "all", rev: 888),
        .peerPause(paused: true, rev: 999),
        .setMonitorHidden(key: "-546,-2160,3294,0", hidden: true, restoreAll: false),
    ]
    for m in msgs {
        let encoded = FrameCodec.encodeMsg(m)
        if case let .msg(decoded) = FrameCodec.decode(encoded) {
            check(decoded == m, "roundtrip \(m)")
        } else {
            check(false, "decode \(m)")
        }
    }

    let mv = UdpMsg.move(epoch: 7, seq: 99, x: -5, y: 2160, t: 123_456)
    let raw = mv.encode()
    check(raw.count == 21, "udp move 21 bytes")
    check(UdpMsg.decode(raw) == mv, "udp move roundtrip")
    check(UdpMsg.decode(raw.prefix(17)) == .move(epoch: 7, seq: 99, x: -5, y: 2160, t: 0), "udp legacy 17 bytes")
    check(UdpMsg.decode(UdpMsg.hi.encode()) == .hi, "udp hi")
}

runTest("multi_pc_protocol_rust_wire_compat") {
    check((KMProto.caps & KMProto.capMulti) == KMProto.capMulti, "CAPS includes CAP_MULTI (32)")

    // Exact Rust multi-PC Hello JSON
    let rustHelloMulti = #"{"type":"Hello","ver":2,"name":"工位Win","monitors":[{"l":0,"t":0,"r":3840,"b":2160}],"udp_port":47900,"id":1234,"dpis":[144],"caps":63,"num":1,"app":"0.2.0","node_id":"0123456789abcdef","listen_port":47900,"lan_ips":["192.168.1.104","10.0.0.5"]}"#
    var fHello = Data([KMProto.frameMsg]); fHello.append(Data(rustHelloMulti.utf8))
    if case let .msg(.hello(ver, name, _, _, _, _, caps, _, _, nodeId, listenPort, lanIps, _, _, _, _)) = FrameCodec.decode(fHello) {
        check(ver == 2 && name == "工位Win" && (caps & KMProto.capMulti) != 0, "multi hello base")
        check(nodeId == "0123456789abcdef" && listenPort == 47900 && lanIps == ["192.168.1.104", "10.0.0.5"], "multi hello extensions")
    } else {
        check(false, "decode Rust multi Hello JSON")
    }

    // Exact Rust Peers JSON
    let rustPeers = #"{"type":"Peers","peers":[{"node_id":"aaaa1111bbbb2222","name":"MacPro","addrs":["192.168.1.125:47900"]}]}"#
    var fPeers = Data([KMProto.frameMsg]); fPeers.append(Data(rustPeers.utf8))
    if case let .msg(.peers(list)) = FrameCodec.decode(fPeers) {
        check(list.count == 1 && list[0].nodeId == "aaaa1111bbbb2222" && list[0].name == "MacPro" && list[0].addrs == ["192.168.1.125:47900"], "decode Rust Peers")
    } else {
        check(false, "decode Rust Peers JSON")
    }

    // Exact Rust Canvas JSON
    let rustCanvas = #"{"type":"Canvas","rev":1700000123456,"nodes":{"n1":{"x":0,"y":0,"scale":1.0},"n2":{"x":1920,"y":120,"scale":0.5}}}"#
    var fCanvas = Data([KMProto.frameMsg]); fCanvas.append(Data(rustCanvas.utf8))
    if case let .msg(.canvas(rev, nodes)) = FrameCodec.decode(fCanvas) {
        check(rev == 1700000123456 && nodes["n1"] == NodePos(x: 0, y: 0, scale: 1.0) && nodes["n2"] == NodePos(x: 1920, y: 120, scale: 0.5), "decode Rust Canvas")
    } else {
        check(false, "decode Rust Canvas JSON")
    }

    // Exact Rust AudioRoute JSON
    let rustAudio = #"{"type":"AudioRoute","target":"aaaa1111bbbb2222","rev":555}"#
    var fAudio = Data([KMProto.frameMsg]); fAudio.append(Data(rustAudio.utf8))
    if case let .msg(.audioRoute(target, rev)) = FrameCodec.decode(fAudio) {
        check(target == "aaaa1111bbbb2222" && rev == 555, "decode Rust AudioRoute")
    } else {
        check(false, "decode Rust AudioRoute JSON")
    }

    // Exact Rust PeerPause JSON + CAP_PEER_PAUSE
    check((KMProto.caps & KMProto.capPeerPause) == KMProto.capPeerPause, "CAPS includes CAP_PEER_PAUSE (64)")
    check((KMProto.caps & KMProto.capMonitorShield) == KMProto.capMonitorShield, "CAPS includes CAP_MONITOR_SHIELD (128)")
    let rustPeerPause = #"{"type":"PeerPause","paused":true,"rev":777888}"#
    var fPeerPause = Data([KMProto.frameMsg]); fPeerPause.append(Data(rustPeerPause.utf8))
    if case let .msg(.peerPause(paused, rev)) = FrameCodec.decode(fPeerPause) {
        check(paused == true && rev == 777888, "decode Rust PeerPause")
    } else {
        check(false, "decode Rust PeerPause JSON")
    }

    // Exact Rust SetMonitorHidden + Hello.hidden_monitors JSON interop
    let rustSetHidden = #"{"type":"SetMonitorHidden","key":"-546,-2160,3294,0","hidden":true,"restore_all":false}"#
    var fSetHidden = Data([KMProto.frameMsg]); fSetHidden.append(Data(rustSetHidden.utf8))
    if case let .msg(.setMonitorHidden(key, hidden, restoreAll)) = FrameCodec.decode(fSetHidden) {
        check(key == "-546,-2160,3294,0" && hidden == true && restoreAll == false, "decode Rust SetMonitorHidden")
    } else {
        check(false, "decode Rust SetMonitorHidden JSON")
    }

    let rustHelloHidden = #"{"type":"Hello","ver":2,"name":"GEJUNJIE","monitors":[{"l":0,"t":0,"r":2560,"b":1600}],"udp_port":47900,"id":9,"dpis":[192],"caps":255,"num":1,"app":"0.2.3","node_id":"7aba35abd76ab952","listen_port":47900,"lan_ips":[],"hidden_monitors":[{"l":-546,"t":-2160,"r":3294,"b":0}],"hidden_dpis":[144]}"#
    var fHelloHidden = Data([KMProto.frameMsg]); fHelloHidden.append(Data(rustHelloHidden.utf8))
    if case let .msg(.hello(_, name, mons, _, _, dpis, _, _, _, _, _, _, hidMons, hidDpis, _, _)) = FrameCodec.decode(fHelloHidden) {
        check(name == "GEJUNJIE" && mons.count == 1 && dpis == [192] && hidMons == [KMRect(l: -546, t: -2160, r: 3294, b: 0)] && hidDpis == [144], "decode Rust Hello with hidden_monitors")
    } else {
        check(false, "decode Rust Hello with hidden_monitors")
    }

    // Verify Swift encoder produces exact Rust serde keys
    check(KMProto.appVersion == "0.2.6-mac", "appVersion bumped to 0.2.6-mac")
    let encodedHello = FrameCodec.encodeMsg(.hello(
        ver: 2, name: "Mac", monitors: [KMRect(l: 0, t: 0, r: 1512, b: 982)],
        udpPort: 47900, id: 7, dpis: [96], caps: KMProto.caps, num: 1, app: KMProto.appVersion,
        nodeId: "fedcba9876543210", listenPort: 47900, lanIps: ["192.168.1.50"]
    )).dropFirst(1)
    if let obj = try? JSONSerialization.jsonObject(with: Data(encodedHello)) as? [String: Any] {
        check((obj["type"] as? String) == "Hello", "swift hello type tag")
        check((obj["app"] as? String) == KMProto.appVersion, "swift hello app version")
        check((obj["node_id"] as? String) == "fedcba9876543210", "swift hello node_id key")
        check((obj["listen_port"] as? Int) == 47900, "swift hello listen_port key")
        check((obj["lan_ips"] as? [String]) == ["192.168.1.50"], "swift hello lan_ips key")
    } else {
        check(false, "parse encoded Swift Hello JSON")
    }
}

runTest("config_multi_pc_migration_and_cache") {
    let legacyJSON = #"{"name":"OldMac","port":47900,"peer":"192.168.1.88","key":"00112233445566778899aabbccddeeff00112233445566778899aabbccddeeff","audio":{"mode":"both","last":"both","rev":10,"volume":0.8}}"#
    let fm = FileManager.default
    let tmpDir = fm.temporaryDirectory.appendingPathComponent("kmlink-cfg-test-\(UUID().uuidString)")
    try? fm.createDirectory(at: tmpDir, withIntermediateDirectories: true)
    defer { try? fm.removeItem(at: tmpDir) }

    let cfgURL = tmpDir.appendingPathComponent("config.json")
    try? Data(legacyJSON.utf8).write(to: cfgURL)

    let (cfg, isFirst) = KMConfig.loadOrCreate(at: cfgURL)
    check(!isFirst, "loaded existing legacy config")
    check(cfg.nodeId.count == 16, "auto-generated 16-hex node_id")
    check(cfg.peers.count == 1 && cfg.peers[0].addr == "192.168.1.88", "migrated peer -> peers[0]")
    check(cfg.audio.target == "all" && cfg.audio.lastTarget == "all", "migrated audio.mode=both -> target=all")

    // Reload and verify node_id was persisted identically
    var mutableCfg = cfg
    mutableCfg.setPeerPaused(id: "1122334455667788", paused: true, rev: 12345)
    mutableCfg.hiddenMonitors = ["-546,-2160,3294,0"]
    mutableCfg.blockedPeers = [
        BlockedPeer(nodeId: "9988776655443322", name: "WinB", addr: "192.168.1.99:47900", source: "discovered", hidden: false),
        BlockedPeer(nodeId: "", name: "", addr: "10.20.30.40:47900", source: "configured", hidden: false),
    ]
    try? mutableCfg.save(to: cfgURL)
    let (reloaded, _) = KMConfig.loadOrCreate(at: cfgURL)
    check(reloaded.nodeId == cfg.nodeId, "persisted node_id stable across reloads")
    check(reloaded.hiddenMonitors == ["-546,-2160,3294,0"], "persisted hiddenMonitors roundtrip")
    let m4k = KMRect(l: -546, t: -2160, r: 3294, b: 0)
    let mLap = KMRect(l: 0, t: 0, r: 2560, b: 1600)
    let split1 = KMConfig.splitMonitorsByHidden(monitors: [m4k, mLap], dpis: [144, 192], hiddenKeys: ["-546,-2160,3294,0"])
    check(split1.activeDesk.monitors == [mLap] && split1.hiddenMonitors == [m4k] && split1.hiddenDpis == [144], "splitMonitorsByHidden hides secondary")
    let splitAll = KMConfig.splitMonitorsByHidden(monitors: [m4k, mLap], dpis: [144, 192], hiddenKeys: ["-546,-2160,3294,0", "0,0,2560,1600"])
    check(splitAll.activeDesk.monitors == [m4k, mLap] && splitAll.hiddenMonitors.isEmpty, "splitMonitorsByHidden keeps at least 1 active")
    check(reloaded.isPeerPaused("1122334455667788") && reloaded.peerPauseRev("1122334455667788") == 12345, "persisted pausedPeers roundtrip")
    check(reloaded.isPeerBlocked(nodeId: "9988776655443322") && !reloaded.isPeerBlocked(nodeId: "1122334455667788"), "persisted blockedPeers roundtrip")
    check(reloaded.isPeerBlocked(nodeId: "abcdef0123456789", addr: "10.20.30.40:47900"), "ip-only blocked peer blocks inbound real nodeId")
    check(!reloaded.isPeerBlocked(nodeId: "abcdef0123456789", addr: "192.168.1.99:47900"), "nodeId-bound blocked peer does not block different nodeId on reassigned IP")

    // Verify peers.json cache roundtrip
    let cacheURL = tmpDir.appendingPathComponent("peers.json")
    let sampleCache: [String: CachedPeerInfo] = [
        "1122334455667788": CachedPeerInfo(
            name: "WinWork",
            monitors: [KMRect(l: 0, t: 0, r: 2560, b: 1440)],
            dpis: [144],
            lastAddr: "192.168.1.88:47900"
        )
    ]
    PeerCacheStore.save(sampleCache, to: cacheURL)
    let loadedCache = PeerCacheStore.load(from: cacheURL)
    check(loadedCache == sampleCache, "peers.json cache roundtrip")
}

runTest("raw_deflate_roundtrip") {
    let samples: [Data] = [
        Data(),
        Data([42]),
        Data(repeating: 0x41, count: 128 * 1024),
        Data((0..<50000).map { UInt8(($0 * 31 ^ ($0 >> 3)) & 0xFF) }),
    ]
    for raw in samples {
        guard let comp = RawDeflate.compress(raw, level: 1),
              let decomp = RawDeflate.decompress(comp, expectedLen: raw.count) else {
            check(false, "deflate/inflate len \(raw.count)")
            return
        }
        check(decomp == raw, "raw deflate roundtrip len \(raw.count)")
        if raw.count > 1 {
            check(RawDeflate.decompress(comp, expectedLen: raw.count - 1) == nil, "reject wrong len")
        }
    }
}

runTest("geometry_cross_and_return") {
    let a = Desk(monitors: [KMRect(l: 0, t: 0, r: 1920, b: 1080)])
    let b = Desk(monitors: [KMRect(l: 0, t: 0, r: 3840, b: 2160)])
    let l = Layout(side: .left, offset: 0, scale: 0.5)

    let mirrored = l.mirrored()
    check(mirrored.side == .right && mirrored.offset == 0 && abs(mirrored.scale - 2.0) < 1e-9, "mirror roundtrip")
    check(l.exitToPeer(mine: a, peer: b, point: KMPoint(0, 540)) == KMPoint(3839, 1080), "exitToPeer scale")
    check(l.returnToMe(mine: a, peer: b, point: KMPoint(3839, 1080)) == KMPoint(0, 540), "returnToMe scale")

    var vc = VirtualCursor(pos: KMPoint(5, 500))
    let same = Desk(monitors: [KMRect(l: 0, t: 0, r: 1920, b: 1080)])
    let right = Layout(side: .right, offset: 0, scale: 1.0)
    check(vc.step(dx: -3, dy: 0, speed: 1.0, layout: right, mine: same, peer: same) == .moved(KMPoint(2, 500)), "vc step move")
    check(vc.step(dx: -10, dy: 4, speed: 1.0, layout: right, mine: same, peer: same) == .returnToMe(KMPoint(1919, 504)), "vc step return")
}

runTest("geometry_3node_crossing_and_abc_chaining") {
    // A (1920x1080 @ 0,0,1.0) -- B (2560x1440 @ 1920,0,0.75 => canvas 1920x1080) -- C (1920x1080 @ 3840,0,1.0)
    let deskA = Desk(monitors: [KMRect(l: 0, t: 0, r: 1920, b: 1080)])
    let deskB = Desk(monitors: [KMRect(l: 0, t: 0, r: 2560, b: 1440)])
    let deskC = Desk(monitors: [KMRect(l: 0, t: 0, r: 1920, b: 1080)])

    let nodeA = CanvasNode(id: "nodeA", desk: deskA, pos: NodePos(x: 0, y: 0, scale: 1.0))
    let nodeB = CanvasNode(id: "nodeB", desk: deskB, pos: NodePos(x: 1920, y: 0, scale: 0.75))
    let nodeC = CanvasNode(id: "nodeC", desk: deskC, pos: NodePos(x: 3840, y: 0, scale: 1.0))
    let all = [nodeA, nodeB, nodeC]

    // 1) A -> B right edge crossing with scale 0.75
    let crossAB = CanvasLayout.findCrossing(from: nodeA, side: .right, point: KMPoint(1919, 540), candidates: [nodeB, nodeC])
    check(crossAB == CrossingResult(targetId: "nodeB", entryPoint: KMPoint(0, 720), exitSide: .right), "A->B scaled crossing")

    // 2) While driving B, pushing right past x=2559 chains directly into C!
    var vcB = VirtualCursor(pos: KMPoint(2555, 720))
    let stepBC = vcB.stepMulti(dx: 10, dy: 0, speed: 1.0, current: nodeB, localId: "nodeA", allNodes: all, allowCross: true)
    check(stepBC == .switchPeer(targetId: "nodeC", entry: KMPoint(0, 540), exitSide: .right), "B->C direct chaining")

    // 3) Dragging with mouse button held (allowCross = false) must NOT cross
    var vcDrag = VirtualCursor(pos: KMPoint(2555, 720))
    let stepDrag = vcDrag.stepMulti(dx: 10, dy: 0, speed: 1.0, current: nodeB, localId: "nodeA", allNodes: all, allowCross: false)
    check(stepDrag == .moved(KMPoint(2559, 720)), "allowCross=false stays clamped on B")

    // 4) While driving C, pushing left chains back to B
    var vcC = VirtualCursor(pos: KMPoint(2, 540))
    let stepCB = vcC.stepMulti(dx: -10, dy: 0, speed: 1.0, current: nodeC, localId: "nodeA", allNodes: all, allowCross: true)
    check(stepCB == .switchPeer(targetId: "nodeB", entry: KMPoint(2559, 720), exitSide: .left), "C->B chaining back")

    // 5) While driving B, pushing left returns home to A (entering A's right edge)
    var vcBack = VirtualCursor(pos: KMPoint(3, 720))
    let stepBA = vcBack.stepMulti(dx: -10, dy: 0, speed: 1.0, current: nodeB, localId: "nodeA", allNodes: all, allowCross: true)
    check(stepBA == .returnHome(point: KMPoint(1919, 540), homeSide: .right), "B->A return home")

    // 6) Legacy Layout <-> Canvas NodePos roundtrip & autoPlace
    let legacyL = Layout(side: .left, offset: 120, scale: 0.5)
    let pPos = CanvasLayout.peerPosFromLayout(mePos: NodePos(x: 0, y: 0, scale: 1.0), mine: deskA, peer: deskB, layout: legacyL)
    let roundL = CanvasLayout.layoutFromCanvas(mePos: NodePos(x: 0, y: 0, scale: 1.0), mine: deskA, peerPos: pPos, peer: deskB)
    check(roundL.side == .left && roundL.offset == 120 && abs(roundL.scale - 0.5) < 1e-6, "layout <-> canvas roundtrip")

    let autoP = CanvasLayout.autoPlace(
        existing: ["nodeA": nodeA.pos, "nodeB": nodeB.pos],
        desks: ["nodeA": deskA, "nodeB": deskB]
    )
    check(autoP == NodePos(x: 3840, y: 0, scale: 1.0), "autoPlace appends flush at max_r")
}

runTest("smooth_playout_wraparound") {
    var p = SmoothPlayout()
    let base = Int64(UInt32.max) - 3000
    for i in 0..<5 {
        let s = UInt32(truncatingIfNeeded: base + Int64(i) * 2000)
        let t = Int64(10_000 + i * 2000)
        p.push(now: t, raw: s, item: SmoothItem(epoch: 1, seq: UInt32(i + 1), x: Int32(i * 10), y: 0))
        let (got, _) = p.poll(now: t)
        check(got?.seq == UInt32(i + 1), "smooth seq \(i + 1)")
    }
    p.flush()
    check(!p.isPending, "smooth flush")
}

runTest("keymap_smart_and_physical") {
    check(KeyMap.winToMac(scan: 0x1D, ext: false, vk: 0xA2, smartModifiers: true) == KeyMap.kVK_Command, "smart LCtrl->Cmd")
    check(KeyMap.winToMac(scan: 0x5B, ext: true, vk: 0x5B, smartModifiers: true) == KeyMap.kVK_Control, "smart LWin->Ctrl")
    check(KeyMap.macToWin(macKeyCode: KeyMap.kVK_Command, smartModifiers: true) == WinKey(scan: 0x1D, ext: false, vk: 0xA2), "smart Cmd->LCtrl")
    check(KeyMap.macToWin(macKeyCode: KeyMap.kVK_Control, smartModifiers: true) == WinKey(scan: 0x5B, ext: true, vk: 0x5B), "smart Ctrl->LWin")

    check(KeyMap.winToMac(scan: 0x1D, ext: false, vk: 0xA2, smartModifiers: false) == KeyMap.kVK_Control, "phys LCtrl->Ctrl")
    check(KeyMap.winToMac(scan: 0x5B, ext: true, vk: 0x5B, smartModifiers: false) == KeyMap.kVK_Command, "phys LWin->Cmd")
    check(KeyMap.macToWin(macKeyCode: KeyMap.kVK_Command, smartModifiers: false) == WinKey(scan: 0x5B, ext: true, vk: 0x5B), "phys Cmd->LWin")

    check(KeyMap.winToMac(scan: 0x2E, ext: false, vk: 0x43, smartModifiers: true) == KeyMap.kVK_ANSI_C, "letter C win->mac")
    check(KeyMap.macToWin(macKeyCode: KeyMap.kVK_ANSI_C, smartModifiers: true) == WinKey(scan: 0x2E, ext: false, vk: 0x43), "letter C mac->win")
}

runTest("dib_png_roundtrip") {
    let w = 4, h = 4
    var rgba = Data(count: w * h * 4)
    for i in 0..<(w * h) {
        rgba[i * 4 + 0] = 200
        rgba[i * 4 + 1] = 100
        rgba[i * 4 + 2] = 50
        rgba[i * 4 + 3] = 255
    }
    let provider = CGDataProvider(data: rgba as CFData)!
    let cg = CGImage(
        width: w, height: h,
        bitsPerComponent: 8, bitsPerPixel: 32, bytesPerRow: w * 4,
        space: CGColorSpaceCreateDeviceRGB(),
        bitmapInfo: CGBitmapInfo(rawValue: CGImageAlphaInfo.last.rawValue),
        provider: provider, decode: nil, shouldInterpolate: false, intent: .defaultIntent
    )!
    guard let dib = DibCodec.cgImageToDIB(cg),
          let info = DibCodec.parseHeader(dib),
          let png = DibCodec.dibToPNG(dib) else {
        check(false, "dib/png roundtrip")
        return
    }
    check(info.width == 4 && info.height == 4 && info.bitCount == 32 && info.bitsOffset == 40 && info.bitsLen == 64, "dib info")
    check(png.count > 20 && png.prefix(4) == Data([0x89, 0x50, 0x4E, 0x47]), "png magic")

    // Verify 32-bit BITMAPV5HEADER with BI_BITFIELDS (3), top-down, opaque all-zero alpha -> PNG + TIFF
    var v5 = Data(count: 124 + 4 * 4)
    func putU32(_ buf: inout Data, _ off: Int, _ val: UInt32) {
        var le = val.littleEndian
        withUnsafeBytes(of: &le) { bytes in
            buf.replaceSubrange(off..<(off + 4), with: bytes)
        }
    }
    func putU16(_ buf: inout Data, _ off: Int, _ val: UInt16) {
        var le = val.littleEndian
        withUnsafeBytes(of: &le) { bytes in
            buf.replaceSubrange(off..<(off + 2), with: bytes)
        }
    }
    putU32(&v5, 0, 124) // BITMAPV5HEADER
    putU32(&v5, 4, 2) // width
    putU32(&v5, 8, UInt32(bitPattern: Int32(-2))) // top-down height = -2
    putU16(&v5, 12, 1) // planes
    putU16(&v5, 14, 32) // bitCount
    putU32(&v5, 16, 3) // BI_BITFIELDS
    putU32(&v5, 40, 0x00FF_0000) // R mask
    putU32(&v5, 44, 0x0000_FF00) // G mask
    putU32(&v5, 48, 0x0000_00FF) // B mask
    putU32(&v5, 52, 0xFF00_0000) // A mask (all zero in pixels -> promoted to opaque 255)
    for px in 0..<4 {
        let base = 124 + px * 4
        v5[base + 0] = 0x33 // B
        v5[base + 1] = 0x66 // G
        v5[base + 2] = 0xCC // R
        v5[base + 3] = 0x00 // A=0 (XRGB screenshot convention)
    }
    if let imgs = DibCodec.dibToPasteboardImages(v5) {
        check(imgs.png.prefix(4) == Data([0x89, 0x50, 0x4E, 0x47]), "dibv5 bitfields -> png")
        check(imgs.tiff != nil && imgs.tiff!.count > 20, "dibv5 bitfields -> lzw tiff")
        if let roundDib = DibCodec.imageDataToDIB(imgs.png) {
            check(roundDib.count == 40 + 16, "dibv5 decoded dimensions 2x2")
            // Check bottom-left pixel (row 0 in bottom-up DIB) has B=0x33, G=0x66, R=0xCC, A=0xFF
            check(roundDib[40] == 0x33 && roundDib[41] == 0x66 && roundDib[42] == 0xCC && roundDib[43] == 0xFF, "dibv5 rgb & opaque alpha preserved")
        } else {
            check(false, "re-decode dibv5 png")
        }
    } else {
        check(false, "dibToPasteboardImages on BITMAPV5HEADER BI_BITFIELDS")
    }

    // Verify 16-bit BI_BITFIELDS RGB565 (40-byte header + 12-byte masks + 2x1 pixels padded to 4 bytes)
    var rgb565 = Data(count: 40 + 12 + 4)
    putU32(&rgb565, 0, 40)
    putU32(&rgb565, 4, 2)
    putU32(&rgb565, 8, 1)
    putU16(&rgb565, 12, 1)
    putU16(&rgb565, 14, 16)
    putU32(&rgb565, 16, 3) // BI_BITFIELDS
    putU32(&rgb565, 40, 0xF800) // R5
    putU32(&rgb565, 44, 0x07E0) // G6
    putU32(&rgb565, 48, 0x001F) // B5
    putU16(&rgb565, 52, 0xF800) // pure red
    putU16(&rgb565, 54, 0x001F) // pure blue
    if let png16 = DibCodec.dibToPNG(rgb565), let d16 = DibCodec.imageDataToDIB(png16) {
        check(d16[40] == 0 && d16[41] == 0 && d16[42] == 255 && d16[43] == 255, "rgb565 pixel 0 red")
        check(d16[44] == 255 && d16[45] == 0 && d16[46] == 0 && d16[47] == 255, "rgb565 pixel 1 blue")
    } else {
        check(false, "16-bit rgb565 bitfields decode")
    }

    // Verify transparent PNG / macOS window screenshot flattens onto white (never pitch black on Windows CF_DIB)
    let transRGBA = Data([
        0, 0, 0, 0,       // pixel 0: fully transparent -> white (B=255, G=255, R=255, A=255)
        255, 0, 0, 128,   // pixel 1: ~50% red over white -> light red (R=255, G~127, B~127, A=255)
    ])
    let transProvider = CGDataProvider(data: transRGBA as CFData)!
    let transCG = CGImage(
        width: 2, height: 1,
        bitsPerComponent: 8, bitsPerPixel: 32, bytesPerRow: 8,
        space: CGColorSpaceCreateDeviceRGB(),
        bitmapInfo: CGBitmapInfo(rawValue: CGImageAlphaInfo.last.rawValue),
        provider: transProvider, decode: nil, shouldInterpolate: false, intent: .defaultIntent
    )!
    if let transDib = DibCodec.cgImageToDIB(transCG), transDib.count == 40 + 8 {
        check(transDib[40] == 255 && transDib[41] == 255 && transDib[42] == 255 && transDib[43] == 255, "transparent pixel flattens to opaque white")
        check(transDib[46] == 255 && transDib[45] >= 120 && transDib[45] <= 135 && transDib[44] >= 120 && transDib[44] <= 135 && transDib[47] == 255, "semi-transparent pixel blends smoothly over white")
    } else {
        check(false, "transparent cgImageToDIB conversion")
    }
}

runTest("utf16le_codec") {
    let s = "Hello 键鼠共用 🚀"
    let encoded = DibCodec.encodeUTF16LE(s)
    check(DibCodec.decodeUTF16LEUntilNul(encoded) == s, "utf16le exact")
    var withNul = encoded
    withNul.append(contentsOf: [0, 0, 0x41, 0])
    check(DibCodec.decodeUTF16LEUntilNul(withNul) == s, "utf16le stops at nul")
}

runTest("net_engine_loopback_session") {
    let keyHex = KMCrypto.newKeyHex()
    let portA: UInt16 = 48911
    let portB: UInt16 = 48912

    let cfgA = KMConfig(nodeId: "aaaa000000000001", name: "MacServer", port: portA, peer: "", key: keyHex)
    let cfgB = KMConfig(nodeId: "bbbb000000000002", name: "MacClient", port: portB, peer: "127.0.0.1:\(portA)", key: keyHex)

    final class MockDelegate: NetSessionDelegate, @unchecked Sendable {
        let cfg: KMConfig
        let lock = NSLock()
        var connectedPeer: PeerInfo?
        var receivedText: String?
        var receivedImage: Data?
        var receivedMove: (Int32, Int32)?
        let connectedSem = DispatchSemaphore(value: 0)
        let clipSem = DispatchSemaphore(value: 0)
        let imgSem = DispatchSemaphore(value: 0)
        let moveSem = DispatchSemaphore(value: 0)

        init(cfg: KMConfig) { self.cfg = cfg }
        func localDeskAndDPIs() -> (Desk, [UInt32]) { (Desk(monitors: [KMRect(l: 0, t: 0, r: 1920, b: 1080)]), [96]) }
        func currentConfig() -> KMConfig { cfg }
        func netDidConnect(_ peer: PeerInfo) {
            lock.lock(); connectedPeer = peer; lock.unlock()
            connectedSem.signal()
        }
        func netDidDisconnect(nodeId _: String, sid _: UInt64, reason _: String) {}
        func netDidReceiveMove(nodeId _: String, sid _: UInt64, epoch _: UInt32, seq _: UInt32, x: Int32, y: Int32, t _: UInt32) {
            lock.lock(); receivedMove = (x, y); lock.unlock()
            moveSem.signal()
        }
        func netDidReceiveClipText(fromNodeId _: String, text: String) {
            lock.lock(); receivedText = text; lock.unlock()
            clipSem.signal()
        }
        func netDidReceiveClipImage(fromNodeId _: String, dib: Data, format _: UInt32) {
            lock.lock(); receivedImage = dib; lock.unlock()
            imgSem.signal()
        }
    }

    let delA = MockDelegate(cfg: cfgA)
    let delB = MockDelegate(cfg: cfgB)
    let engA = NetEngine(instanceId: 1001)
    let engB = NetEngine(instanceId: 2002)
    engA.delegate = delA
    engB.delegate = delB

    engA.start()
    Thread.sleep(forTimeInterval: 0.15)
    engB.start()
    engB.wakeDialer()
    defer {
        engB.stop()
        engA.stop()
    }

    check(delA.connectedSem.wait(timeout: .now() + 5) == .success, "server connected")
    check(delB.connectedSem.wait(timeout: .now() + 5) == .success, "client connected")
    check(delA.connectedPeer?.name == "MacClient", "server saw client name")
    check(delB.connectedPeer?.name == "MacServer", "client saw server name")

    engB.send(.clipText(text: "kmlink-loopback-ok"))
    check(delA.clipSem.wait(timeout: .now() + 3) == .success, "clip text received")
    check(delA.receivedText == "kmlink-loopback-ok", "clip text content matches")

    let bigText = String(repeating: "跨平台剪贴板测试1234", count: 2000)
    engB.sendClipStream(format: KMProto.cfUnicodeText, raw: DibCodec.encodeUTF16LE(bigText))
    check(delA.clipSem.wait(timeout: .now() + 5) == .success, "streamed big text received")
    check(delA.receivedText == bigText, "streamed big text matches")

    engB.sendMove(epoch: 1, seq: 1, x: 456, y: 789)
    check(delA.moveSem.wait(timeout: .now() + 3) == .success, "move received")
    check(delA.receivedMove?.0 == 456 && delA.receivedMove?.1 == 789, "move coords match")
}

runTest("net_engine_3node_mesh_loopback") {
    let keyHex = KMCrypto.newKeyHex()
    let portA: UInt16 = 48941
    let portB: UInt16 = 48942
    let portC: UInt16 = 48943

    let idA = "aaaa000000000001"
    let idB = "bbbb000000000002"
    let idC = "cccc000000000003"

    let cfgA = KMConfig(nodeId: idA, name: "HubA", port: portA, peer: "", key: keyHex)
    let cfgB = KMConfig(nodeId: idB, name: "NodeB", port: portB, peer: "127.0.0.1:\(portA)", key: keyHex)
    let cfgC = KMConfig(nodeId: idC, name: "NodeC", port: portC, peer: "127.0.0.1:\(portA)", key: keyHex)

    final class MeshDelegate: NetSessionDelegate, @unchecked Sendable {
        let cfg: KMConfig
        let lock = NSLock()
        var connectedIds: Set<String> = []
        var texts: [String] = []
        var lastMove: (Int32, Int32)?
        var gossipSeen: [String] = []
        let connSem = DispatchSemaphore(value: 0)
        let textSem = DispatchSemaphore(value: 0)
        let moveSem = DispatchSemaphore(value: 0)

        init(cfg: KMConfig) { self.cfg = cfg }
        func localDeskAndDPIs() -> (Desk, [UInt32]) { (Desk(monitors: [KMRect(l: 0, t: 0, r: 1920, b: 1080)]), [96]) }
        func currentConfig() -> KMConfig { cfg }
        func netDidConnect(_ peer: PeerInfo) {
            var inserted = false
            lock.lock()
            if !connectedIds.contains(peer.nodeId) {
                connectedIds.insert(peer.nodeId)
                inserted = true
            }
            lock.unlock()
            if inserted { connSem.signal() }
        }
        func netDidDisconnect(nodeId _: String, sid _: UInt64, reason _: String) {}
        func netDidReceivePeers(fromNodeId _: String, peers: [PeerGossip]) {
            lock.lock()
            for p in peers where !gossipSeen.contains(p.nodeId) {
                gossipSeen.append(p.nodeId)
            }
            lock.unlock()
        }
        func netDidReceiveClipText(fromNodeId _: String, text: String) {
            lock.lock(); texts.append(text); lock.unlock()
            textSem.signal()
        }
        func netDidReceiveMove(nodeId _: String, sid _: UInt64, epoch _: UInt32, seq _: UInt32, x: Int32, y: Int32, t _: UInt32) {
            lock.lock(); lastMove = (x, y); lock.unlock()
            moveSem.signal()
        }
    }

    let delA = MeshDelegate(cfg: cfgA)
    let delB = MeshDelegate(cfg: cfgB)
    let delC = MeshDelegate(cfg: cfgC)
    let engA = NetEngine(instanceId: 4001)
    let engB = NetEngine(instanceId: 4002)
    let engC = NetEngine(instanceId: 4003)
    engA.delegate = delA
    engB.delegate = delB
    engC.delegate = delC

    engA.start()
    Thread.sleep(forTimeInterval: 0.15)
    engB.start()
    engC.start()
    engB.wakeDialer()
    engC.wakeDialer()
    defer {
        engC.stop(); engB.stop(); engA.stop()
    }

    check(delA.connSem.wait(timeout: .now() + 5) == .success, "A accepted first peer")
    check(delA.connSem.wait(timeout: .now() + 5) == .success, "A accepted second peer")
    check(delB.connSem.wait(timeout: .now() + 5) == .success, "B connected to A")
    check(delC.connSem.wait(timeout: .now() + 5) == .success, "C connected to A")
    check(engA.connectedCount() == 2, "A holds 2 simultaneous peer sessions")

    // Targeted send A -> B only
    engA.send(to: idB, msg: .clipText(text: "secret-for-B"))
    check(delB.textSem.wait(timeout: .now() + 3) == .success, "B received targeted text")
    check(delC.textSem.wait(timeout: .now() + 0.3) == .timedOut, "C did not receive B's targeted text")

    // Broadcast A -> B & C
    engA.broadcast(.clipText(text: "hello-mesh"))
    check(delB.textSem.wait(timeout: .now() + 3) == .success, "B received broadcast text")
    check(delC.textSem.wait(timeout: .now() + 3) == .success, "C received broadcast text")

    // Targeted move A -> C
    engA.sendMove(to: idC, epoch: 1, seq: 1, x: 777, y: 888)
    check(delC.moveSem.wait(timeout: .now() + 3) == .success, "C received targeted move")
    delC.lock.lock()
    let cMove = delC.lastMove
    delC.lock.unlock()
    check(cMove?.0 == 777 && cMove?.1 == 888, "C move coords match")

    // Gossip auto-mesh: B (< C) should auto-dial C via gossip from A!
    check(delB.connSem.wait(timeout: .now() + 6) == .success, "B auto-meshed to C via gossip")
    check(delC.connSem.wait(timeout: .now() + 6) == .success, "C accepted gossip mesh from B")
}

runTest("net_engine_duplicate_node_id_auto_heal") {
    let keyHex = KMCrypto.newKeyHex()
    let portSrv: UInt16 = 48951
    let portCli: UInt16 = 48952
    let clonedId = "deadbeefcafebabe"

    final class DupDelegate: NetSessionDelegate, @unchecked Sendable {
        let lock = NSLock()
        var cfg: KMConfig
        var healed = false
        let healedSem = DispatchSemaphore(value: 0)
        let connSem = DispatchSemaphore(value: 0)

        init(cfg: KMConfig) { self.cfg = cfg }
        func localDeskAndDPIs() -> (Desk, [UInt32]) { (Desk(monitors: [KMRect(l: 0, t: 0, r: 1920, b: 1080)]), [96]) }
        func currentConfig() -> KMConfig { lock.lock(); defer { lock.unlock() }; return cfg }
        func netDidConnect(_ peer: PeerInfo) { connSem.signal() }
        func netDidDisconnect(nodeId _: String, sid _: UInt64, reason _: String) {}
        func netDidDetectDuplicateNodeId(peerIP _: String) {
            lock.lock()
            cfg.nodeId = KMConfig.newNodeId()
            healed = true
            lock.unlock()
            healedSem.signal()
        }
    }

    // Server has LARGER instanceId (6002), Client has SMALLER instanceId (6001):
    // Server MUST reply Hello before closing so smaller-instanceId Client detects the cloned node_id and regenerates!
    let delSrv = DupDelegate(cfg: KMConfig(nodeId: clonedId, name: "ClonedSrv", port: portSrv, peer: "", key: keyHex))
    let delCli = DupDelegate(cfg: KMConfig(nodeId: clonedId, name: "ClonedCli", port: portCli, peer: "127.0.0.1:\(portSrv)", key: keyHex))
    let engSrv = NetEngine(instanceId: 6002)
    let engCli = NetEngine(instanceId: 6001)
    engSrv.delegate = delSrv
    engCli.delegate = delCli

    engSrv.start()
    Thread.sleep(forTimeInterval: 0.15)
    engCli.start()
    engCli.wakeDialer()
    defer {
        engCli.stop()
        engSrv.stop()
    }

    check(delCli.healedSem.wait(timeout: .now() + 5) == .success, "smaller-instanceId client detected cloned node_id")
    delCli.lock.lock()
    let cliNewId = delCli.cfg.nodeId
    delCli.lock.unlock()
    check(cliNewId != clonedId && cliNewId.count == 16, "client regenerated fresh 16-hex node_id")

    // Trigger immediate redial with healed node_id -> should connect cleanly!
    engCli.notifyConfigChanged()
    check(delSrv.connSem.wait(timeout: .now() + 5) == .success, "server accepted healed client")
    check(delCli.connSem.wait(timeout: .now() + 5) == .success, "healed client connected to server")
}

runTest("audio_crypto_sliding_window") {
    let key = Data(repeating: 0x33, count: 32)
    var tx = AudioSealer(keyBytes: key)
    var rx = AudioOpener(keyBytes: key)
    let pkts = (0..<100).map { i in tx.seal(Data([UInt8(i)]))! }
    check(pkts.allSatisfy { KMCrypto.isAudioPacket($0) }, "all audio packets have MSB=1")
    check(rx.open(pkts[5]) == Data([5]), "open pkt 5")
    check(rx.open(pkts[3]) == Data([3]), "out-of-order pkt 3 accepted")
    check(rx.open(pkts[3]) == nil, "replay pkt 3 rejected")
    check(rx.open(pkts[5]) == nil, "replay pkt 5 rejected")
    check(rx.open(pkts[90]) == Data([90]), "jump ahead to 90")
    check(rx.open(pkts[20]) == nil, "outside 64 window rejected")
    check(rx.open(pkts[40]) == Data([40]), "inside 64 window accepted")
    check(rx.open(pkts[40]) == nil, "replay pkt 40 rejected")

    var mSealer = UdpSealer(keyBytes: key)
    let mousePkt = mSealer.seal(Data("move".utf8))!
    check(!KMCrypto.isAudioPacket(mousePkt), "mouse pkt has MSB=0")
    var aOpener = AudioOpener(keyBytes: key)
    check(aOpener.open(mousePkt) == nil, "audio opener rejects mouse pkt")
}

runTest("audio_pcm_jitter_and_resampler") {
    let pcmIn = (0..<AudioWire.samplesPerPacket).map { i in Float(sin(Double(i) * 0.1)) * 0.5 }
    let encoded = AudioWire.encodePCM(seq: 7, flags: AudioWire.flagStart, sendUs: 50_000, pcm: pcmIn)
    check(encoded.count == AudioWire.maxPlainSize, "pcm16 packet is 970 bytes")
    guard let (hdr, _) = AudioWire.decode(encoded) else {
        check(false, "decode pcm16")
        return
    }
    check(hdr.codec == 0 && hdr.flags == 1 && hdr.seq == 7 && hdr.sendUs == 50_000, "audio header fields")

    let jitter = AudioJitter(startMs: 40)
    for s: UInt32 in 0..<15 {
        let p = AudioWire.encodePCM(seq: s, flags: s == 0 ? 1 : 0, sendUs: s * 5000, pcm: pcmIn)
        let (h, b) = AudioWire.decode(p)!
        jitter.push(header: h, pcmBytes: b, arriveUs: s * 5000 + 1000, nowMs: UInt64(s * 5))
    }
    var out = [Float](repeating: 0, count: 480)
    out.withUnsafeMutableBufferPointer { ptr in
        jitter.pull(into: ptr.baseAddress!, frameCount: 240, volume: 1.0, nowMs: 100)
    }
    let nonZero = out.contains { abs($0) > 0.01 }
    check(nonZero, "jitter outputs audio samples after buffering")

    var rs = StereoResampler(srcRate: 44_100, dstRate: 48_000)
    let src44 = [Float](repeating: 0.25, count: 441 * 2)
    var dst48: [Float] = []
    rs.process(interleaved: src44, into: &dst48)
    check(dst48.count >= 478 * 2 && dst48.count <= 482 * 2, "resampler 44.1k -> 48k frame count")
}

runTest("file_manifest_framing_and_kmlf_loopback") {
    let mid = FileTransferUtil.newMid()
    let ticket = Data(repeating: 0xAB, count: 32)
    let frames: [FileFrame] = [
        .hello(ver: 1, id: 12345, ticket: ticket),
        .ping(77),
        .pong(77),
        .listReq(rid: 1, mid: mid),
        .list(rid: 1, seq: 0, last: true, z: Data([1, 2, 3])),
        .req(rid: 2, mid: mid, index: 3, offset: 4096, len: 65536),
        .data(rid: 2, offset: 4096, bytes: Data(repeating: 0x5A, count: 1024)),
        .err(rid: 2, code: FileFrame.errChanged),
        .cancel(rid: 0, mid: mid),
    ]
    for f in frames {
        check(FileFrame.decode(f.encode()) == f, "file frame roundtrip \(f)")
    }

    check(!FileTransferUtil.componentOK("CON.txt"), "reject reserved CON.txt")
    check(!FileTransferUtil.componentOK("bad:name"), "reject colon")
    check(FileTransferUtil.componentOK("报告_2026.pdf"), "accept normal zh filename")

    // Verify FileScanner resolves Finder fileReferenceURLs and normalizes NFD filenames to NFC
    do {
        let fmNorm = FileManager.default
        let normDir = fmNorm.temporaryDirectory.appendingPathComponent("kmlink-norm-\(UUID().uuidString)")
        try? fmNorm.createDirectory(at: normDir, withIntermediateDirectories: true)
        defer { try? fmNorm.removeItem(at: normDir) }
        let nfdName = "cafe\u{0301}.txt"
        let nfcName = "caf\u{00E9}.txt"
        let nfdFile = normDir.appendingPathComponent(nfdName)
        try? Data("nfc-ok".utf8).write(to: nfdFile)
        let refURL = (nfdFile as NSURL).fileReferenceURL() ?? nfdFile
        if let scanned = FileScanner.expand(urls: [refURL]) {
            check(scanned.manifest.items.count == 1, "fileReferenceURL scanned 1 item")
            check(Array(scanned.manifest.items[0].p.utf8) == Array(nfcName.utf8), "manifest filename normalized to UTF-8 NFC")
            check((try? Data(contentsOf: scanned.urls[0])) == Data("nfc-ok".utf8), "resolved URL readable")
        } else {
            check(false, "FileScanner.expand on fileReferenceURL + NFD filename")
        }
    }

    // Exact cross-platform digest match with Rust `files::Manifest::digest()` (SipHash-1-3)
    let crossVec = FileManifest(items: [
        FileManifestItem(p: "sub\\b.bin", s: 5, m: 987_654_321, a: 0, d: false),
        FileManifestItem(p: "A.TXT", s: 12, m: 123_456_789, a: 0, d: false),
        FileManifestItem(p: "sub", s: 0, m: 0, a: 0, d: true),
    ])
    check(crossVec.digest() == 0x02ea_8388_e240_af9f, "FileManifest.digest matches Rust DefaultHasher SipHash-1-3 vector")

    let fm = FileManager.default
    let tmpDir = fm.temporaryDirectory.appendingPathComponent("kmlink-ft-test-\(UUID().uuidString)")
    try? fm.createDirectory(at: tmpDir.appendingPathComponent("sub"), withIntermediateDirectories: true)
    defer { try? fm.removeItem(at: tmpDir) }

    let sampleBytes = Data((0..<150_000).map { UInt8(($0 * 17) & 0xFF) })
    let fileA = tmpDir.appendingPathComponent("hello.txt")
    let fileB = tmpDir.appendingPathComponent("sub/big.bin")
    try? Data("Win<->Mac 文件传输成功!".utf8).write(to: fileA)
    try? sampleBytes.write(to: fileB)

    let keyHex = KMCrypto.newKeyHex()
    let portS: UInt16 = 48931
    let portC: UInt16 = 48932
    let cfgS = KMConfig(nodeId: "ffff000000000001", name: "FileSrv", port: portS, peer: "", key: keyHex)
    let cfgC = KMConfig(nodeId: "ffff000000000002", name: "FileCli", port: portC, peer: "127.0.0.1:\(portS)", key: keyHex)

    let ftS = FileTransferEngine(instanceId: 3001)
    let ftC = FileTransferEngine(instanceId: 3002)
    ftS.currentConfig = { cfgS }
    ftC.currentConfig = { cfgC }

    final class URLBox: @unchecked Sendable {
        let lock = NSLock()
        var urls: [URL] = []
        let sem = DispatchSemaphore(value: 0)
    }
    let urlBox = URLBox()
    ftC.onFilesFetched = { _, urls, _ in
        urlBox.lock.lock(); urlBox.urls = urls; urlBox.lock.unlock()
        urlBox.sem.signal()
    }

    final class FTNetDel: NetSessionDelegate, @unchecked Sendable {
        let cfg: KMConfig
        let ft: FileTransferEngine
        let connSem = DispatchSemaphore(value: 0)
        init(cfg: KMConfig, ft: FileTransferEngine) { self.cfg = cfg; self.ft = ft }
        func localDeskAndDPIs() -> (Desk, [UInt32]) { (Desk(monitors: [KMRect(l: 0, t: 0, r: 1920, b: 1080)]), [96]) }
        func currentConfig() -> KMConfig { cfg }
        func netDidConnect(_ peer: PeerInfo) { ft.sessionUp(peer: peer); connSem.signal() }
        func netDidDisconnect(nodeId: String, sid: UInt64, reason _: String) { ft.sessionDown(nodeId: nodeId, sid: sid) }
        func netDidReceiveClipFiles(fromNodeId: String, summary: FileSummary) { ft.handleRemoteClipFiles(fromNodeId: fromNodeId, summary: summary) }
        func netDidReceiveFileDial(nodeId: String, sid: UInt64) { ft.handleFileDial(nodeId: nodeId, sid: sid) }
        func netDidAcceptFileSocket(fd: Int32) -> Bool { ft.acceptInbound(fd: fd) }
    }

    let delS = FTNetDel(cfg: cfgS, ft: ftS)
    let delC = FTNetDel(cfg: cfgC, ft: ftC)
    let engS = NetEngine(instanceId: 3001)
    let engC = NetEngine(instanceId: 3002)
    engS.delegate = delS
    engC.delegate = delC
    ftS.onSendFileDial = { nid in engS.send(to: nid, msg: .fileDial) }
    ftC.onSendFileDial = { nid in engC.send(to: nid, msg: .fileDial) }

    engS.start()
    Thread.sleep(forTimeInterval: 0.15)
    engC.start()
    engC.wakeDialer()
    defer {
        ftC.stop(); ftS.stop(); engC.stop(); engS.stop()
    }

    check(delS.connSem.wait(timeout: .now() + 5) == .success, "ft server connected")
    check(delC.connSem.wait(timeout: .now() + 5) == .success, "ft client connected")

    guard let summary = ftS.registerLocalFiles(urls: [fileA, tmpDir.appendingPathComponent("sub")]) else {
        check(false, "registerLocalFiles")
        return
    }
    engS.broadcast(summary.toMsg())

    check(urlBox.sem.wait(timeout: .now() + 10) == .success, "client fetched files over KMLF")
    urlBox.lock.lock()
    let urls = urlBox.urls
    urlBox.lock.unlock()
    check(urls.count == 2, "fetched 2 top-level entries")
    if let root = urls.first?.deletingLastPathComponent() {
        let gotA = try? Data(contentsOf: root.appendingPathComponent("hello.txt"))
        let gotB = try? Data(contentsOf: root.appendingPathComponent("sub/big.bin"))
        check(gotA == Data("Win<->Mac 文件传输成功!".utf8), "fileA contents exact match")
        check(gotB == sampleBytes, "fileB 150KB binary contents exact match")
        try? fm.removeItem(at: root)
    }
}

runTest("display_mapper_hidpi_fractional_portrait_and_mixed_multi") {
    // 1. 4K monitor at 2x HiDPI (XG27UCG: UI Looks like 1920x1080, physical 3840x2160)
    let uhd2x = MacDisplayDescriptor(
        quartz: QuartzRect(l: 0, t: 0, r: 1920, b: 1080),
        curModeW: 1920, curModeH: 1080,
        curPixelW: 3840, curPixelH: 2160,
        nativePixels: [(3840, 2160)]
    )
    let m2x = DisplayLayoutMapper.build(displays: [uhd2x])
    check(m2x.desk.monitors == [KMRect(l: 0, t: 0, r: 3840, b: 2160)], "4K 2x resolves to 3840x2160")
    check(m2x.dpis == [192], "4K 2x dpi is 192 (200%)")
    check(m2x.quartzToWire(x: 0.6, y: 540.0, dx: -5.0, dy: 0) == KMPoint(0, 1080), "left subpixel edge snaps to 0")
    check(m2x.quartzToWire(x: 1919.0, y: 540.0, dx: 5.0, dy: 0) == KMPoint(3839, 1080), "right integer-pt edge snaps to 3839")
    check(m2x.quartzToWire(x: 960.0, y: 540.0) == KMPoint(1920, 1080), "center maps 2x accurately")
    let rtCenter = m2x.wireToQuartz(KMPoint(1920, 1080))
    check(abs(rtCenter.x - 960.0) < 0.01 && abs(rtCenter.y - 540.0) < 0.01, "wireToQuartz center roundtrip")
    let ds2x = m2x.deltaScale(atQuartzX: 100, y: 100)
    check(abs(ds2x.sx - 2.0) < 0.001 && abs(ds2x.sy - 2.0) < 0.001, "4K 2x delta scale is 2.0")

    // 2. 4K monitor at fractional supersampled HiDPI (Looks like 2560x1440 -> 5120x2880 framebuffer on 3840x2160 panel)
    let uhd15x = MacDisplayDescriptor(
        quartz: QuartzRect(l: 0, t: 0, r: 2560, b: 1440),
        curModeW: 2560, curModeH: 1440,
        curPixelW: 5120, curPixelH: 2880,
        nativePixels: [(3840, 2160)]
    )
    let m15x = DisplayLayoutMapper.build(displays: [uhd15x])
    check(m15x.desk.monitors == [KMRect(l: 0, t: 0, r: 3840, b: 2160)], "4K fractional HiDPI clamps to true 3840x2160")
    check(m15x.dpis == [144], "4K 2560x1440 logical resolves to 150% (144 DPI)")
    let ds15x = m15x.deltaScale(atQuartzX: 500, y: 500)
    check(abs(ds15x.sx - 1.5) < 0.001 && abs(ds15x.sy - 1.5) < 0.001, "4K 1.5x delta scale is 1.5")

    // 3. Portrait rotated 4K monitor
    let portrait = MacDisplayDescriptor(
        quartz: QuartzRect(l: 0, t: 0, r: 1080, b: 1920),
        curModeW: 1080, curModeH: 1920,
        curPixelW: 2160, curPixelH: 3840,
        nativePixels: [(3840, 2160)]
    )
    let mPort = DisplayLayoutMapper.build(displays: [portrait])
    check(mPort.desk.monitors == [KMRect(l: 0, t: 0, r: 2160, b: 3840)], "portrait 4K oriented to 2160x3840")
    check(mPort.dpis == [192], "portrait 4K dpi is 192")

    // 4. MacBook Pro 14" below-notch 16:10 mode does not stretch to full notch panel height
    let mbpNoNotch = MacDisplayDescriptor(
        quartz: QuartzRect(l: 0, t: 0, r: 1512, b: 945),
        curModeW: 1512, curModeH: 945,
        curPixelW: 3024, curPixelH: 1890,
        nativePixels: [(3024, 1964)]
    )
    let mNoNotch = DisplayLayoutMapper.build(displays: [mbpNoNotch])
    check(mNoNotch.desk.monitors == [KMRect(l: 0, t: 0, r: 3024, b: 1890)], "16:10 below-notch keeps 3024x1890")
    check(mNoNotch.dpis == [192], "16:10 below-notch dpi is 192")

    // 5. Mixed-DPI dual monitors (Retina 2x primary + 1080p 1x on left) stay seamless with zero overlap
    let mbp = MacDisplayDescriptor(
        quartz: QuartzRect(l: 0, t: 0, r: 1512, b: 982),
        curModeW: 1512, curModeH: 982,
        curPixelW: 3024, curPixelH: 1964,
        nativePixels: [(3024, 1964)]
    )
    let ext1080 = MacDisplayDescriptor(
        quartz: QuartzRect(l: -1920, t: 0, r: 0, b: 1080),
        curModeW: 1920, curModeH: 1080,
        curPixelW: 1920, curPixelH: 1080,
        nativePixels: [(1920, 1080)]
    )
    let mMix = DisplayLayoutMapper.build(displays: [mbp, ext1080])
    check(mMix.desk.monitors == [KMRect(l: -1920, t: 0, r: 0, b: 1080), KMRect(l: 0, t: 0, r: 3024, b: 1964)], "mixed DPI dual monitors flush at x=0")
    check(mMix.dpis == [96, 192], "mixed DPI values preserved per monitor")
    let qLeft = mMix.wireToQuartz(KMPoint(-960, 540))
    let qRight = mMix.wireToQuartz(KMPoint(1512, 982))
    check(abs(qLeft.x - (-960.0)) < 0.01 && abs(qLeft.y - 540.0) < 0.01, "1x left monitor wireToQuartz exact")
    check(abs(qRight.x - 756.0) < 0.01 && abs(qRight.y - 491.0) < 0.01, "2x right monitor wireToQuartz exact")
}

print("Summary: \(passed) passed, \(failed) failed")
exit(failed == 0 ? 0 : 1)
