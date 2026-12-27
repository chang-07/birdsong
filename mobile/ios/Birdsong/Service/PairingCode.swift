import Foundation

/// The code the Mac shows to pair a phone.
///
/// The Mac shows it two ways: as a QR code that holds
/// `birdsong://pair?v=1&code=K7QM-2XPA-9HFD&mac=Studio%20Mac`, and as the
/// 12-character code itself for typing in. The code uses Crockford base 32
/// (no I, L, O or U), so a mistyped O or I is read as 0 or 1.
///
/// This is a placeholder format for the app shell. The sync layer owns the real
/// format (key material, relay address) and will replace `parse`.
struct PairingCode: Sendable, Hashable {
    static let length = 12
    private static let alphabet = Set("0123456789ABCDEFGHJKMNPQRSTVWXYZ")

    /// Twelve characters, upper case, no separators.
    let value: String
    /// The Mac's name when the QR code carries it.
    let macName: String?

    /// "K7QM-2XPA-9HFD".
    var formatted: String {
        stride(from: 0, to: value.count, by: 4).map { i in
            let start = value.index(value.startIndex, offsetBy: i)
            let end = value.index(start, offsetBy: 4, limitedBy: value.endIndex) ?? value.endIndex
            return String(value[start..<end])
        }.joined(separator: "-")
    }

    /// Reads a scanned QR payload or a typed code. Returns `nil` when it is neither.
    static func parse(_ text: String) -> PairingCode? {
        let trimmed = text.trimmingCharacters(in: .whitespacesAndNewlines)
        if trimmed.lowercased().hasPrefix("birdsong://") {
            guard let comps = URLComponents(string: trimmed), comps.host == "pair",
                  let raw = comps.queryItems?.first(where: { $0.name == "code" })?.value,
                  let code = normalize(raw)
            else { return nil }
            let mac = comps.queryItems?.first(where: { $0.name == "mac" })?.value
            return PairingCode(value: code, macName: mac?.isEmpty == false ? mac : nil)
        }
        guard let code = normalize(trimmed) else { return nil }
        return PairingCode(value: code, macName: nil)
    }

    /// Upper case, separators removed, O→0 and I/L→1. `nil` if the result is not a code.
    static func normalize(_ raw: String) -> String? {
        var out = ""
        for ch in raw.uppercased() {
            switch ch {
            case "-", " ", "\u{2010}", "\u{2013}": continue
            case "O": out.append("0")
            case "I", "L": out.append("1")
            default:
                guard alphabet.contains(ch) else { return nil }
                out.append(ch)
            }
        }
        return out.count == length ? out : nil
    }
}
