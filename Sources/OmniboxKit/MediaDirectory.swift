import AppKit
import Observation
import CryptoKit

/// Fetches, decrypts, and caches message media (images).
///
/// Matrix media on Beeper is authenticated (a 307 to signed S3) and, in
/// encrypted rooms, the blob itself is AES-256-CTR encrypted with a key that
/// travels inside the event. AsyncImage can do none of this, so the connector
/// registers its bearer token per homeserver host and views ask this for a
/// decoded NSImage.
@MainActor
@Observable
public final class MediaDirectory {
    public static let shared = MediaDirectory()

    /// Bearer token per homeserver host, so a media URL can be authenticated.
    private var tokens: [String: String] = [:]
    public private(set) var images: [String: NSImage] = [:]
    private var inFlight: Set<String> = []
    private var failed: Set<String> = []
    /// Where each decoded attachment lives on disk, so it can be opened in
    /// Preview, revealed in Finder, or saved out at full resolution.
    private var paths: [String: URL] = [:]

    private let cacheDirectory: URL

    private init() {
        let base = FileManager.default
            .urls(for: .applicationSupportDirectory, in: .userDomainMask).first
            ?? URL(fileURLWithPath: NSHomeDirectory())
        cacheDirectory = base.appendingPathComponent("Omnibox/media")
        try? FileManager.default.createDirectory(at: cacheDirectory, withIntermediateDirectories: true)
    }

    public func setToken(_ token: String, forHost host: String) {
        tokens[host] = token
    }

    public func image(for attachment: Attachment) -> NSImage? {
        guard let url = attachment.url else { return nil }
        return images[url]
    }

    /// The decoded file on disk, once loaded — for Open in Preview / Save /
    /// Reveal in Finder, which all want a real file URL.
    public func fileURL(for attachment: Attachment) -> URL? {
        guard let url = attachment.url else { return nil }
        return paths[url]
    }

    /// Load and decode an image attachment if it is not already cached.
    public func ensureLoaded(_ attachment: Attachment) {
        guard attachment.isImage, let urlString = attachment.url,
              let url = URL(string: urlString),
              images[urlString] == nil, !inFlight.contains(urlString),
              !failed.contains(urlString) else { return }

        let file = cacheDirectory.appendingPathComponent(Self.cacheKey(urlString, mime: attachment.mimeType))
        if let data = try? Data(contentsOf: file), let image = Self.decode(data) {
            images[urlString] = image
            paths[urlString] = file
            return
        }

        guard let bearer = tokens[url.host ?? ""] else { return }
        inFlight.insert(urlString)
        let key = attachment.key
        let iv = attachment.iv

        Task {
            defer { inFlight.remove(urlString) }

            var request = URLRequest(url: url)
            request.timeoutInterval = 30
            request.setValue("Bearer \(bearer)", forHTTPHeaderField: "Authorization")
            // URLSession follows the 307 to S3 automatically, but the signed S3
            // URL must not carry our Matrix bearer — strip it on redirect.
            guard let (raw, response) = try? await Self.session.data(for: request),
                  (200..<300).contains((response as? HTTPURLResponse)?.statusCode ?? 0) else {
                failed.insert(urlString)
                return
            }

            let bytes = Self.decryptIfNeeded(raw, key: key, iv: iv) ?? raw
            guard let image = Self.decode(bytes) else { failed.insert(urlString); return }

            try? bytes.write(to: file)
            paths[urlString] = file
            images[urlString] = image
        }
    }

    /// Decode to an NSImage whose reported size matches its pixel grid, so
    /// SwiftUI downsamples from full resolution instead of upscaling a
    /// point-sized copy (which is what made inline images look soft).
    nonisolated static func decode(_ data: Data) -> NSImage? {
        guard let image = NSImage(data: data) else { return nil }
        if let rep = image.representations.first, rep.pixelsWide > 0, rep.pixelsHigh > 0 {
            image.size = NSSize(width: rep.pixelsWide, height: rep.pixelsHigh)
        }
        return image
    }

    /// Decrypt AES-256-CTR media using the JWK key and IV from the event.
    nonisolated static func decryptIfNeeded(_ data: Data, key: String?, iv: String?) -> Data? {
        guard let key, let iv,
              let keyData = SecretStorage.decodeBase64(key), keyData.count == 32,
              let ivData = SecretStorage.decodeBase64(iv), ivData.count == 16 else {
            return nil
        }
        return try? SecretStorage.aesCTR(data: data, key: keyData, iv: ivData)
    }

    private static func cacheKey(_ url: String, mime: String) -> String {
        let hash = Insecure.SHA1.hash(data: Data(url.utf8)).map { String(format: "%02x", $0) }.joined()
        return "\(hash).\(fileExtension(for: mime))"
    }

    /// A sensible extension so the cached file opens in Preview and shows the
    /// right icon in Finder.
    private static func fileExtension(for mime: String) -> String {
        switch mime {
        case "image/png": return "png"
        case "image/jpeg", "image/jpg": return "jpg"
        case "image/gif": return "gif"
        case "image/webp": return "webp"
        case "image/heic": return "heic"
        case "image/tiff": return "tiff"
        default: return "img"
        }
    }

    /// A redirect handler that drops the Authorization header when the request
    /// leaves the homeserver for signed object storage.
    private static let session: URLSession = {
        URLSession(configuration: .ephemeral, delegate: RedirectStripper(), delegateQueue: nil)
    }()
}

private final class RedirectStripper: NSObject, URLSessionTaskDelegate {
    func urlSession(
        _ session: URLSession, task: URLSessionTask,
        willPerformHTTPRedirection response: HTTPURLResponse, newRequest request: URLRequest,
        completionHandler: @escaping (URLRequest?) -> Void
    ) {
        var forwarded = request
        forwarded.setValue(nil, forHTTPHeaderField: "Authorization")
        completionHandler(forwarded)
    }
}
