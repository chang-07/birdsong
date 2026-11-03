import Foundation

protocol SMTPTransport: Actor {
    func connect() async throws
    func write(_ text: String) async throws
    func write(_ data: Data) async throws
    func readLine() async throws -> String
    func close() async
}

extension LineConnection: SMTPTransport {}

actor StartTLSConnection: SMTPTransport {
    private let task: URLSessionStreamTask
    private var buffer = Data()
    private var atEnd = false

    init(host: String, port: UInt16) {
        task = URLSession.shared.streamTask(withHostName: host, port: Int(port))
    }

    func connect() async throws { task.resume() }

    func startTLS() { task.startSecureConnection() }

    func write(_ text: String) async throws { try await write(Data(text.utf8)) }

    func write(_ data: Data) async throws {
        try await task.write(data, timeout: 60)
    }

    func readLine() async throws -> String {
        while true {
            if let index = buffer.firstIndex(of: 0x0A) {
                var end = index
                if end > buffer.startIndex, buffer[buffer.index(before: end)] == 0x0D {
                    end = buffer.index(before: end)
                }
                let line = buffer[buffer.startIndex..<end]
                buffer = Data(buffer[buffer.index(after: index)...])
                return String(decoding: line, as: UTF8.self)
            }
            if atEnd { throw NetworkError("connection closed by server") }
            let (data, eof) = try await task.readData(ofMinLength: 1, maxLength: 1 << 16, timeout: 60)
            if let data { buffer.append(data) }
            if eof { atEnd = true }
        }
    }

    func close() { task.closeWrite(); task.cancel() }
}
