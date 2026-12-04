import CryptoKit
import Foundation

/// Session keys derived from PSK + X25519 DH + nonce_c + nonce_s via HKDF-SHA256.
/// Matches Rust `kmlink::crypto::derive` byte-for-byte.
public struct SessionKeys: Sendable {
    public let c2s: Data
    public let s2c: Data
    public let udpC2S: Data
    public let udpS2C: Data
    public let audioC2S: Data
    public let audioS2C: Data
    public let fileTicket: Data
}

public enum KMCrypto {
    public static func random32() -> Data {
        var bytes = [UInt8](repeating: 0, count: 32)
        let status = SecRandomCopyBytes(kSecRandomDefault, bytes.count, &bytes)
        if status != errSecSuccess {
            for i in 0..<bytes.count {
                bytes[i] = UInt8.random(in: 0...255)
            }
        }
        return Data(bytes)
    }

    public static func newKeyHex() -> String {
        random32().map { String(format: "%02x", $0) }.joined()
    }

    public static func parseKeyHex(_ hex: String) -> Data? {
        let trimmed = hex.trimmingCharacters(in: .whitespacesAndNewlines)
        guard trimmed.count == 64 else { return nil }
        var out = Data(capacity: 32)
        var idx = trimmed.startIndex
        for _ in 0..<32 {
            let next = trimmed.index(idx, offsetBy: 2)
            guard let byte = UInt8(trimmed[idx..<next], radix: 16) else { return nil }
            out.append(byte)
            idx = next
        }
        return out
    }

    public struct Ephemeral: Sendable {
        private let privateKey: Curve25519.KeyAgreement.PrivateKey
        public let publicKeyBytes: Data

        public init() {
            let sk = Curve25519.KeyAgreement.PrivateKey()
            self.privateKey = sk
            self.publicKeyBytes = sk.publicKey.rawRepresentation
        }

        /// Computes X25519 shared secret; returns nil for invalid or low-order public key.
        public func agree(peerPublicKeyBytes: Data) -> Data? {
            guard peerPublicKeyBytes.count == 32 else { return nil }
            guard let peerPub = try? Curve25519.KeyAgreement.PublicKey(rawRepresentation: peerPublicKeyBytes) else {
                return nil
            }
            guard let shared = try? privateKey.sharedSecretFromKeyAgreement(with: peerPub) else {
                return nil
            }
            let dh = shared.withUnsafeBytes { Data($0) }
            guard dh.count == 32, dh.contains(where: { $0 != 0 }) else {
                return nil
            }
            return dh
        }
    }

    public static func derive(psk: Data, dh: Data, nonceC: Data, nonceS: Data) -> SessionKeys {
        precondition(psk.count == 32 && dh.count == 32 && nonceC.count == 32 && nonceS.count == 32)
        var salt = Data(capacity: 64)
        salt.append(nonceC)
        salt.append(nonceS)

        var ikm = Data(capacity: 64)
        ikm.append(psk)
        ikm.append(dh)
        let inputKey = SymmetricKey(data: ikm)

        func expand(_ info: String) -> Data {
            let derived = HKDF<SHA256>.deriveKey(
                inputKeyMaterial: inputKey,
                salt: salt,
                info: Data(info.utf8),
                outputByteCount: 32
            )
            return derived.withUnsafeBytes { Data($0) }
        }

        return SessionKeys(
            c2s: expand("kmlink c2s"),
            s2c: expand("kmlink s2c"),
            udpC2S: expand("kmlink udp c2s"),
            udpS2C: expand("kmlink udp s2c"),
            audioC2S: expand("kmlink audio c2s"),
            audioS2C: expand("kmlink audio s2c"),
            fileTicket: expand("kmlink file ticket")
        )
    }

    /// Derives separate directional keys for KMLF file transfer channel (matches `crypto::derive_file`).
    public static func deriveFile(psk: Data, dh: Data, nonceC: Data, nonceS: Data) -> (c2s: Data, s2c: Data) {
        precondition(psk.count == 32 && dh.count == 32 && nonceC.count == 32 && nonceS.count == 32)
        var salt = Data(capacity: 64)
        salt.append(nonceC)
        salt.append(nonceS)

        var ikm = Data(capacity: 64)
        ikm.append(psk)
        ikm.append(dh)
        let inputKey = SymmetricKey(data: ikm)

        func expand(_ info: String) -> Data {
            let derived = HKDF<SHA256>.deriveKey(
                inputKeyMaterial: inputKey,
                salt: salt,
                info: Data(info.utf8),
                outputByteCount: 32
            )
            return derived.withUnsafeBytes { Data($0) }
        }
        return (expand("kmlink file c2s"), expand("kmlink file s2c"))
    }

    public static let audioCounter0: UInt64 = 1 << 63

    public static func isAudioPacket(_ packet: Data) -> Bool {
        packet.count >= 8 && (packet[packet.startIndex + 7] & 0x80) != 0
    }

    fileprivate static func makeNonce(_ counter: UInt64) -> ChaChaPoly.Nonce {
        var bytes = [UInt8](repeating: 0, count: 12)
        var le = counter.littleEndian
        withUnsafeBytes(of: &le) { src in
            for i in 0..<8 {
                bytes[4 + i] = src[i]
            }
        }
        return try! ChaChaPoly.Nonce(data: bytes)
    }
}

/// TCP direction encryptor (counter strictly starts at 0 and increments by 1 per frame).
public struct Sealer: Sendable {
    private let key: SymmetricKey
    public private(set) var counter: UInt64 = 0

    public init(keyBytes: Data) {
        self.key = SymmetricKey(data: keyBytes)
    }

    public mutating func seal(_ plaintext: Data) -> Data? {
        let (next, overflow) = counter.addingReportingOverflow(1)
        if overflow { return nil }
        let nonce = KMCrypto.makeNonce(counter)
        counter = next
        guard let box = try? ChaChaPoly.seal(plaintext, using: key, nonce: nonce) else {
            return nil
        }
        var out = Data(capacity: box.ciphertext.count + 16)
        out.append(box.ciphertext)
        out.append(box.tag)
        return out
    }
}

/// TCP direction decryptor (counter strictly increments on successful decryption).
public struct Opener: Sendable {
    private let key: SymmetricKey
    public private(set) var counter: UInt64 = 0

    public init(keyBytes: Data) {
        self.key = SymmetricKey(data: keyBytes)
    }

    public mutating func open(_ ciphertextWithTag: Data) -> Data? {
        guard ciphertextWithTag.count >= 16 else { return nil }
        let (next, overflow) = counter.addingReportingOverflow(1)
        if overflow { return nil }
        let nonce = KMCrypto.makeNonce(counter)
        let split = ciphertextWithTag.count - 16
        let ct = ciphertextWithTag.prefix(split)
        let tag = ciphertextWithTag.suffix(16)
        guard let box = try? ChaChaPoly.SealedBox(nonce: nonce, ciphertext: ct, tag: tag),
              let plain = try? ChaChaPoly.open(box, using: key) else {
            return nil
        }
        counter = next
        return plain
    }
}

/// UDP mouse packet encryptor: [u64 LE counter][ciphertext + 16B tag].
public struct UdpSealer: Sendable {
    private let key: SymmetricKey
    private var counter: UInt64 = 0

    public init(keyBytes: Data) {
        self.key = SymmetricKey(data: keyBytes)
    }

    public mutating func seal(_ plaintext: Data) -> Data? {
        let c = counter
        let (next, overflow) = c.addingReportingOverflow(1)
        if overflow { return nil }
        counter = next
        let nonce = KMCrypto.makeNonce(c)
        guard let box = try? ChaChaPoly.seal(plaintext, using: key, nonce: nonce) else {
            return nil
        }
        var packet = Data(capacity: 8 + box.ciphertext.count + 16)
        var le = c.littleEndian
        withUnsafeBytes(of: &le) { packet.append(contentsOf: $0) }
        packet.append(box.ciphertext)
        packet.append(box.tag)
        return packet
    }
}

/// UDP mouse packet decryptor: accepts strictly increasing counter.
public struct UdpOpener: Sendable {
    private let key: SymmetricKey
    private var maxSeen: UInt64?

    public init(keyBytes: Data) {
        self.key = SymmetricKey(data: keyBytes)
    }

    public mutating func open(_ packet: Data) -> Data? {
        guard packet.count >= 8 + 16 else { return nil }
        let c = packet.withUnsafeBytes { ptr -> UInt64 in
            var v: UInt64 = 0
            memcpy(&v, ptr.baseAddress!, 8)
            return UInt64(littleEndian: v)
        }
        if let m = maxSeen, c <= m {
            return nil
        }
        let nonce = KMCrypto.makeNonce(c)
        let body = packet.dropFirst(8)
        let split = body.count - 16
        let ct = body.prefix(split)
        let tag = body.suffix(16)
        guard let box = try? ChaChaPoly.SealedBox(nonce: nonce, ciphertext: ct, tag: tag),
              let plain = try? ChaChaPoly.open(box, using: key) else {
            return nil
        }
        maxSeen = c
        return plain
    }
}

/// UDP audio packet encryptor: counter starts at 2^63 (MSB = 1) to demux from mouse packets.
public struct AudioSealer: Sendable {
    private let key: SymmetricKey
    private var counter: UInt64 = KMCrypto.audioCounter0

    public init(keyBytes: Data) {
        self.key = SymmetricKey(data: keyBytes)
    }

    public mutating func seal(_ plaintext: Data) -> Data? {
        let c = counter
        let (next, overflow) = c.addingReportingOverflow(1)
        if overflow { return nil }
        counter = next
        let nonce = KMCrypto.makeNonce(c)
        guard let box = try? ChaChaPoly.seal(plaintext, using: key, nonce: nonce) else {
            return nil
        }
        var packet = Data(capacity: 8 + box.ciphertext.count + 16)
        var le = c.littleEndian
        withUnsafeBytes(of: &le) { packet.append(contentsOf: $0) }
        packet.append(box.ciphertext)
        packet.append(box.tag)
        return packet
    }
}

/// UDP audio packet decryptor with 64-packet sliding anti-replay window (allows out-of-order packets).
public struct AudioOpener: Sendable {
    private let key: SymmetricKey
    private var maxSeen: UInt64?
    private var seen: UInt64 = 0

    public init(keyBytes: Data) {
        self.key = SymmetricKey(data: keyBytes)
    }

    public mutating func open(_ packet: Data) -> Data? {
        guard packet.count >= 8 + 16 else { return nil }
        let c = packet.withUnsafeBytes { ptr -> UInt64 in
            var v: UInt64 = 0
            memcpy(&v, ptr.baseAddress!, 8)
            return UInt64(littleEndian: v)
        }
        guard c >= KMCrypto.audioCounter0 else { return nil }
        if let m = maxSeen, c <= m {
            let back = m - c
            if back >= 64 || ((seen >> back) & 1) != 0 {
                return nil
            }
        }
        let nonce = KMCrypto.makeNonce(c)
        let body = packet.dropFirst(8)
        let split = body.count - 16
        let ct = body.prefix(split)
        let tag = body.suffix(16)
        guard let box = try? ChaChaPoly.SealedBox(nonce: nonce, ciphertext: ct, tag: tag),
              let plain = try? ChaChaPoly.open(box, using: key) else {
            return nil
        }
        if let m = maxSeen {
            if c <= m {
                seen |= (1 << (m - c))
            } else {
                let ahead = c - m
                seen = ahead >= 64 ? 1 : ((seen << ahead) | 1)
                maxSeen = c
            }
        } else {
            seen = 1
            maxSeen = c
        }
        return plain
    }
}
