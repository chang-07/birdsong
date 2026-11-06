import Foundation

public enum ReadRequests {
    public static func directory(in dataDirectory: URL) -> URL {
        dataDirectory.appendingPathComponent("requests", isDirectory: true)
    }

    public static func enqueue(_ conversationIDs: [String], in dataDirectory: URL) throws {
        guard !conversationIDs.isEmpty else { return }
        let dir = directory(in: dataDirectory)
        try FileManager.default.createDirectory(at: dir, withIntermediateDirectories: true)
        let data = try JSONEncoder().encode(conversationIDs)
        let tmp = dir.appendingPathComponent(".\(UUID().uuidString).tmp")
        try data.write(to: tmp)
        try FileManager.default.moveItem(at: tmp, to: dir.appendingPathComponent("read-\(UUID().uuidString).json"))
    }

    public static func drain(in dataDirectory: URL) -> [String] {
        let dir = directory(in: dataDirectory)
        guard let files = try? FileManager.default.contentsOfDirectory(at: dir, includingPropertiesForKeys: nil) else { return [] }
        var ids: [String] = []
        for file in files where file.lastPathComponent.hasPrefix("read-") && file.pathExtension == "json" {
            if let data = try? Data(contentsOf: file), let list = try? JSONDecoder().decode([String].self, from: data) {
                ids += list
            }
            try? FileManager.default.removeItem(at: file)
        }
        var seen = Set<String>()
        return ids.filter { seen.insert($0).inserted }
    }
}
