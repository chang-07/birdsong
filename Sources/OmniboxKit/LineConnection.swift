import Foundation
import Network

/// A one-shot box so a continuation can be resumed by whichever of several
/// callbacks fires first, without ever being resumed twice.
final class ContinuationBox<T: Sendable>: @unchecked Sendable {
    private let lock = NSLock()
    private var continuation: CheckedContinuation<T, Error>?

    init(_ continuation: CheckedContinuation<T, Error>) {
        self.continuation = continuation
    }

    func resume(returning value: T) {
        lock.lock()
        let pending = continuation
        continuation = nil
        lock.unlock()
        pending?.resume(returning: value)
    }

    func resume(throwing error: Error) {
        lock.lock()
        let pending = continuation
        continuation = nil
        lock.unlock()
        pending?.resume(throwing: error)
    }
}

public struct NetworkError: LocalizedError {
    public let message: String
    public init(_ message: String) { self.message = message }
    public var errorDescription: String? { message }
}

/// A TLS socket with the line-and-literal reading that both IMAP and SMTP
/// need. Buffers whatever the network hands over and serves it up a line or a
/// byte-count at a time.
public actor LineConnection {
    private let connection: NWConnection
    private var buffer = Data()
    private var atEnd = false

    public init(host: String, port: UInt16, useTLS: Bool) {
        let parameters: NWParameters = useTLS ? .tls : .tcp
        parameters.allowLocalEndpointReuse = true
        connection = NWConnection(
            host: NWEndpoint.Host(host),
            port: NWEndpoint.Port(rawValue: port) ?? 993,
            using: parameters
        )
    }

    public func connect() async throws {
        try await withCheckedThrowingContinuation { (continuation: CheckedContinuation<Void, Error>) in
            let box = ContinuationBox(continuation)
            connection.stateUpdateHandler = { state in
                switch state {
                case .ready:
                    box.resume(returning: ())
                case .failed(let error):
                    box.resume(throwing: error)
                case .cancelled:
                    box.resume(throwing: NetworkError("connection cancelled"))
                case .waiting(let error):
                    // Surfaces unreachable hosts and TLS trust failures rather
                    // than hanging until the user gives up.
                    box.resume(throwing: error)
                default:
                    break
                }
            }
            connection.start(queue: .global(qos: .utility))
        }
    }

    public func write(_ text: String) async throws {
        try await write(Data(text.utf8))
    }

    public func write(_ data: Data) async throws {
        try await withCheckedThrowingContinuation { (continuation: CheckedContinuation<Void, Error>) in
            let box = ContinuationBox(continuation)
            connection.send(content: data, completion: .contentProcessed { error in
                if let error { box.resume(throwing: error) } else { box.resume(returning: ()) }
            })
        }
    }

    /// Read one CRLF-terminated line, without the terminator.
    public func readLine() async throws -> String {
        while true {
            if let index = buffer.firstIndex(of: 0x0A) {
                var end = index
                if end > buffer.startIndex, buffer[buffer.index(before: end)] == 0x0D {
                    end = buffer.index(before: end)
                }
                let line = buffer[buffer.startIndex..<end]
                buffer = buffer[buffer.index(after: index)...]
                return String(decoding: line, as: UTF8.self)
            }
            if atEnd {
                guard !buffer.isEmpty else { throw NetworkError("connection closed by server") }
                let line = buffer
                buffer = Data()
                return String(decoding: line, as: UTF8.self)
            }
            try await fill()
        }
    }

    /// Read exactly `count` bytes — how IMAP literals are consumed.
    public func read(count: Int) async throws -> Data {
        guard count > 0 else { return Data() }
        while buffer.count < count {
            if atEnd { throw NetworkError("connection closed mid-literal") }
            try await fill()
        }
        let index = buffer.index(buffer.startIndex, offsetBy: count)
        let chunk = buffer[buffer.startIndex..<index]
        buffer = buffer[index...]
        return Data(chunk)
    }

    private func fill() async throws {
        let chunk: Data? = try await withCheckedThrowingContinuation { continuation in
            let box = ContinuationBox(continuation)
            connection.receive(minimumIncompleteLength: 1, maximumLength: 1 << 16) { data, _, isComplete, error in
                if let error {
                    box.resume(throwing: error)
                } else if let data, !data.isEmpty {
                    box.resume(returning: data)
                } else if isComplete {
                    box.resume(returning: nil)
                } else {
                    box.resume(returning: Data())
                }
            }
        }
        if let chunk {
            buffer.append(chunk)
        } else {
            atEnd = true
        }
    }

    public func close() {
        connection.cancel()
    }
}
