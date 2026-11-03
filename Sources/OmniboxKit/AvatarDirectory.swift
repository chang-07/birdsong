import AppKit
import Observation
import CryptoKit

/// Profile pictures, resolved and cached in one place.
///
/// Matrix media lives behind authenticated endpoints on modern homeservers, so
/// AsyncImage cannot fetch it — the request needs the account's bearer token.
/// Connectors register a source (URL + token) per handle as they learn them;
/// views ask for an image and get the cache or a load kicked off. Images land
/// in a small disk cache so relaunches do not refetch a hundred avatars.
@MainActor
@Observable
public final class AvatarDirectory {
    public static let shared = AvatarDirectory()

    public struct Source: Equatable, Sendable {
        public let url: URL
        public let bearer: String?

        public init(url: URL, bearer: String?) {
            self.url = url
            self.bearer = bearer
        }
    }

    private var sources: [String: Source] = [:]
    public private(set) var images: [String: NSImage] = [:]
    private var inFlight: Set<String> = []

    private let cacheDirectory: URL

    private init() {
        let base = FileManager.default
            .urls(for: .applicationSupportDirectory, in: .userDomainMask).first
            ?? URL(fileURLWithPath: NSHomeDirectory())
        cacheDirectory = base.appendingPathComponent("Omnibox/avatars")
        try? FileManager.default.createDirectory(at: cacheDirectory, withIntermediateDirectories: true)
    }

    /// Called by connectors whenever they learn where a handle's picture lives.
    public func register(handle: String, url: URL, bearer: String?) {
        let source = Source(url: url, bearer: bearer)
        guard sources[handle] != source else { return }
        sources[handle] = source
        images.removeValue(forKey: handle)
        ensureLoaded(handle)
    }

    public func register(handle: String, imageData: Data) {
        guard images[handle] == nil, let image = NSImage(data: imageData) else { return }
        images[handle] = image
    }

    public func image(for handle: String) -> NSImage? {
        images[handle]
    }

    /// Load a handle's picture if a source is known and nothing is cached yet.
    public func ensureLoaded(_ handle: String) {
        guard images[handle] == nil, let source = sources[handle],
              !inFlight.contains(handle) else { return }

        // Disk first: cheap, and survives relaunches.
        if source.url.isFileURL {
            if let image = NSImage(contentsOf: source.url) { images[handle] = image }
            return
        }
        let file = cacheDirectory.appendingPathComponent(Self.cacheKey(source.url))
        if let data = try? Data(contentsOf: file), let image = NSImage(data: data) {
            images[handle] = image
            return
        }

        inFlight.insert(handle)
        Task {
            defer { inFlight.remove(handle) }

            var request = URLRequest(url: source.url)
            request.timeoutInterval = 20
            if let bearer = source.bearer {
                request.setValue("Bearer \(bearer)", forHTTPHeaderField: "Authorization")
            }
            guard let (data, response) = try? await URLSession.shared.data(for: request),
                  (200..<300).contains((response as? HTTPURLResponse)?.statusCode ?? 0),
                  let image = NSImage(data: data) else { return }

            try? data.write(to: file)
            images[handle] = image
        }
    }

    private static func cacheKey(_ url: URL) -> String {
        Insecure.SHA1.hash(data: Data(url.absoluteString.utf8))
            .map { String(format: "%02x", $0) }.joined()
    }
}
