import Foundation

/// A plain file log for the encryption layer.
///
/// Crypto failures are quiet by nature — a swallowed request means messages
/// simply never decrypt, with nothing on screen to say why. This writes to
/// ~/Library/Application Support/Omnibox/crypto.log in every build, not only
/// debug ones, because the interesting failures happen in the release bundle.
public enum CryptoLog {
    private static let lock = NSLock()

    public static var fileURL: URL {
        let base = FileManager.default
            .urls(for: .applicationSupportDirectory, in: .userDomainMask).first
            ?? URL(fileURLWithPath: NSHomeDirectory())
        return base.appendingPathComponent("Omnibox/crypto.log")
    }

    public static func write(_ message: String) {
        lock.lock(); defer { lock.unlock() }

        let stamp = ISO8601DateFormatter().string(from: Date())
        let line = "[\(stamp)] \(message)\n"
        guard let data = line.data(using: .utf8) else { return }

        let url = fileURL
        try? FileManager.default.createDirectory(
            at: url.deletingLastPathComponent(), withIntermediateDirectories: true
        )

        if let handle = try? FileHandle(forWritingTo: url) {
            defer { try? handle.close() }
            _ = try? handle.seekToEnd()
            try? handle.write(contentsOf: data)
        } else {
            try? data.write(to: url)
        }
    }

    /// Start a fresh log, so a diagnosis is not read against stale history.
    public static func reset() {
        lock.lock(); defer { lock.unlock() }
        try? FileManager.default.removeItem(at: fileURL)
    }
}
