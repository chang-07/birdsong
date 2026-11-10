import Foundation
import SQLite3

private let SQLITE_TRANSIENT = unsafeBitCast(-1, to: sqlite3_destructor_type.self)

public struct DatabaseError: Error, CustomStringConvertible {
    public let message: String
    public var description: String { "sqlite: \(message)" }
}

public enum SQLValue: Sendable {
    case null
    case int(Int64)
    case text(String)
    case double(Double)
}

/// A minimal wrapper over the system SQLite. Deliberately thin: the store owns
/// the schema and the queries, this owns statement lifetime and binding.
public final class Database {
    private var handle: OpaquePointer?

    public init(path: String) throws {
        var db: OpaquePointer?
        let flags = SQLITE_OPEN_READWRITE | SQLITE_OPEN_CREATE | SQLITE_OPEN_FULLMUTEX
        guard sqlite3_open_v2(path, &db, flags, nil) == SQLITE_OK, let db else {
            let message = db.map { String(cString: sqlite3_errmsg($0)) } ?? "could not open \(path)"
            sqlite3_close_v2(db)
            throw DatabaseError(message: message)
        }
        handle = db
        sqlite3_busy_timeout(db, 5_000)
    }

    deinit {
        sqlite3_close_v2(handle)
    }

    public func execute(_ sql: String) throws {
        var errorPointer: UnsafeMutablePointer<CChar>?
        guard sqlite3_exec(handle, sql, nil, nil, &errorPointer) == SQLITE_OK else {
            let message = errorPointer.map { String(cString: $0) } ?? "exec failed"
            sqlite3_free(errorPointer)
            throw DatabaseError(message: message)
        }
    }

    @discardableResult
    public func run(_ sql: String, _ params: [SQLValue] = []) throws -> Int {
        let statement = try prepare(sql, params)
        defer { sqlite3_finalize(statement) }
        let code = sqlite3_step(statement)
        guard code == SQLITE_DONE || code == SQLITE_ROW else { throw lastError() }
        return Int(sqlite3_changes(handle))
    }

    public func query(_ sql: String, _ params: [SQLValue] = []) throws -> [Row] {
        let statement = try prepare(sql, params)
        defer { sqlite3_finalize(statement) }

        var columns: [String] = []
        for index in 0..<sqlite3_column_count(statement) {
            columns.append(String(cString: sqlite3_column_name(statement, index)))
        }

        var rows: [Row] = []
        while true {
            let code = sqlite3_step(statement)
            if code == SQLITE_DONE { break }
            guard code == SQLITE_ROW else { throw lastError() }

            var values: [String: SQLValue] = [:]
            for (index, name) in columns.enumerated() {
                let i = Int32(index)
                switch sqlite3_column_type(statement, i) {
                case SQLITE_INTEGER: values[name] = .int(sqlite3_column_int64(statement, i))
                case SQLITE_FLOAT: values[name] = .double(sqlite3_column_double(statement, i))
                case SQLITE_TEXT: values[name] = .text(String(cString: sqlite3_column_text(statement, i)))
                default: values[name] = .null
                }
            }
            rows.append(Row(values: values))
        }
        return rows
    }

    /// Runs `body` inside a transaction, rolling back if it throws.
    public func transaction<T>(_ body: () throws -> T) throws -> T {
        try execute("BEGIN IMMEDIATE")
        do {
            let result = try body()
            try execute("COMMIT")
            return result
        } catch {
            try? execute("ROLLBACK")
            throw error
        }
    }

    private func prepare(_ sql: String, _ params: [SQLValue]) throws -> OpaquePointer? {
        var statement: OpaquePointer?
        guard sqlite3_prepare_v2(handle, sql, -1, &statement, nil) == SQLITE_OK else {
            throw lastError()
        }
        for (index, param) in params.enumerated() {
            let position = Int32(index + 1)
            switch param {
            case .null: sqlite3_bind_null(statement, position)
            case .int(let value): sqlite3_bind_int64(statement, position, value)
            case .double(let value): sqlite3_bind_double(statement, position, value)
            case .text(let value): sqlite3_bind_text(statement, position, value, -1, SQLITE_TRANSIENT)
            }
        }
        return statement
    }

    private func lastError() -> DatabaseError {
        DatabaseError(message: String(cString: sqlite3_errmsg(handle)))
    }
}

public struct Row: Sendable {
    let values: [String: SQLValue]

    public func string(_ column: String) -> String {
        if case .text(let value) = values[column] ?? .null { return value }
        return ""
    }

    public func optionalString(_ column: String) -> String? {
        if case .text(let value) = values[column] ?? .null { return value }
        return nil
    }

    public func int(_ column: String) -> Int {
        switch values[column] ?? .null {
        case .int(let value): return Int(value)
        case .double(let value): return Int(exactly: value.rounded(.towardZero)) ?? 0
        case .text(let value): return Int(value) ?? 0
        case .null: return 0
        }
    }

    public func bool(_ column: String) -> Bool { int(column) != 0 }

    /// Timestamps are stored as milliseconds since the epoch — the one format
    /// both IMAP dates and Matrix `origin_server_ts` map onto without loss.
    public func date(_ column: String) -> Date {
        Date(timeIntervalSince1970: Double(int(column)) / 1000)
    }
}

extension Date {
    var millis: Int64 { Int64(exactly: (timeIntervalSince1970 * 1000).rounded()) ?? 0 }
    init(millis: Int) { self = Date(timeIntervalSince1970: Double(millis) / 1000) }
}
