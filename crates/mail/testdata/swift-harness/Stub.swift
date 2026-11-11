import Foundation
public struct Attachment: Hashable, Codable, Sendable {
    public let filename: String
    public let mimeType: String
    public let size: Int
    public init(filename: String, mimeType: String, size: Int) { self.filename = filename; self.mimeType = mimeType; self.size = size }
}
