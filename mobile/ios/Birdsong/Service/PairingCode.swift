import Foundation

/// The pairing code the Mac shows, as a QR code and as text under it.
///
/// The format comes from the sync layer (`crates/sync/src/pairing.rs`,
/// docs/sync-protocol.md): `BIRDSONG1:` and the RFC 4648 base32 (no padding) of
///
///     version (1) | pairing id (16) | secret (32) | hub sign key (32) | hub dh key (32)
///     | expires at (8, big endian, unix seconds)
///     | relay URL, P2P hint, Mac name (each u16 big-endian length + UTF-8)
///
/// The app reads it here only to check it and to show the Mac's name. The Rust core
/// decodes it again and does the pairing. The code holds a one-time secret, so the
/// app never logs or stores it.
struct PairingCode: Sendable, Hashable {
    static let prefix = "BIRDSONG1:"
    private static let fixedLength = 1 + 16 + 32 + 32 + 32 + 8

    /// The cleaned text to hand to the core: prefix, then upper-case base32.
    let payload: String
    /// The Mac's name, shown while pairing.
    let macName: String
    /// The relay the Mac uses, or `nil` when it set none.
    let relayURL: String?
    let expiresAt: Date

    func isExpired(now: Date = .now) -> Bool { now > expiresAt }

    /// Reads a scanned QR payload or a typed code. Lower case, spaces, line breaks
    /// and dashes are accepted. Returns `nil` when the text is not a Birdsong code.
    static func parse(_ text: String) -> PairingCode? {
        let trimmed = text.trimmingCharacters(in: .whitespacesAndNewlines)
        guard trimmed.uppercased().hasPrefix(prefix) else { return nil }
        let body = trimmed.dropFirst(prefix.count)
            .filter { !$0.isWhitespace && $0 != "-" && $0 != "\u{2010}" && $0 != "\u{2013}" }
            .uppercased()
        guard let bytes = base32Decode(body), bytes.count >= fixedLength + 6, bytes[0] == 1 else { return nil }
        var at = 1 + 16 + 32 + 32 + 32
        var expires: UInt64 = 0
        for _ in 0..<8 {
            expires = expires << 8 | UInt64(bytes[at])
            at += 1
        }
        var strings: [String] = []
        for _ in 0..<3 {
            guard at + 2 <= bytes.count else { return nil }
            let len = Int(bytes[at]) << 8 | Int(bytes[at + 1])
            at += 2
            guard at + len <= bytes.count, let s = String(bytes: bytes[at..<at + len], encoding: .utf8) else { return nil }
            strings.append(s)
            at += len
        }
        let name = strings[2].trimmingCharacters(in: .whitespacesAndNewlines)
        return PairingCode(payload: prefix + body,
                           macName: name.isEmpty ? "your Mac" : name,
                           relayURL: strings[0].isEmpty ? nil : strings[0],
                           expiresAt: Date(timeIntervalSince1970: TimeInterval(expires)))
    }

    /// RFC 4648 base32 without padding. `nil` on a character outside the alphabet
    /// or a length no encoder makes.
    static func base32Decode(_ text: String) -> [UInt8]? {
        let alphabet = Array("ABCDEFGHIJKLMNOPQRSTUVWXYZ234567".utf8)
        var lookup = [UInt8](repeating: 0xFF, count: 256)
        for (i, c) in alphabet.enumerated() { lookup[Int(c)] = UInt8(i) }
        var out: [UInt8] = []
        out.reserveCapacity(text.utf8.count * 5 / 8)
        var buffer: UInt32 = 0
        var bits = 0
        for c in text.utf8 {
            let v = lookup[Int(c)]
            guard v != 0xFF else { return nil }
            buffer = buffer << 5 | UInt32(v)
            bits += 5
            if bits >= 8 {
                bits -= 8
                out.append(UInt8((buffer >> UInt32(bits)) & 0xFF))
            }
        }
        // Leftover bits must be padding zeros, and fewer than 5.
        guard bits < 5, buffer & ((1 << UInt32(bits)) - 1) == 0 else { return nil }
        return out
    }
}

/// What the app shows after the exchange with the Mac: compare `code` with the
/// code on the Mac, then confirm or cancel.
struct PairingConfirmation: Sendable, Hashable {
    var macName: String
    /// Six digits.
    var code: String

    /// "123 456".
    var formattedCode: String {
        guard code.count == 6 else { return code }
        return "\(code.prefix(3)) \(code.suffix(3))"
    }
}
