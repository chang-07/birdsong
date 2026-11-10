import Foundation
import Observation

struct AssistantTurn: Identifiable, Hashable, Codable {
    enum Role: String, Codable { case user, assistant }
    var id = UUID()
    let role: Role
    var text: String
    var tools: [String] = []
    var failed = false
    var startedAt = Date()
    var finishedAt: Date?
}

struct AssistantSession: Identifiable, Codable, Hashable {
    var id = UUID()
    var title: String
    var updatedAt: Date
    var sessionID: String?
    var turns: [AssistantTurn]
}

enum AssistantScope: String, CaseIterable, Hashable {
    case chats = "Chats", mail = "Mail", drafts = "Draft replies"
}

@MainActor
@Observable
final class AssistantModel {
    private(set) var turns: [AssistantTurn] = []
    private(set) var isRunning = false
    private(set) var history: [AssistantSession] = []
    private(set) var currentID = UUID()
    var scopes: Set<AssistantScope> = [.chats, .mail]
    private var sessionID: String?

    private static var historyURL: URL? {
        guard ProcessInfo.processInfo.environment["OMNIBOX_SNAPSHOT_DIR"] == nil else { return nil }
        return FileManager.default.urls(for: .applicationSupportDirectory, in: .userDomainMask)[0]
            .appendingPathComponent("Omnibox/assistant/history.json")
    }

    init() {
        if let url = Self.historyURL, let data = try? Data(contentsOf: url) {
            let decoder = JSONDecoder()
            decoder.dateDecodingStrategy = .iso8601
            history = (try? decoder.decode([AssistantSession].self, from: data)) ?? []
        }
    }

    private func saveCurrent() {
        guard let first = turns.first(where: { $0.role == .user }) else { return }
        let session = AssistantSession(id: currentID, title: String(first.text.prefix(80)), updatedAt: Date(),
                                       sessionID: sessionID, turns: turns)
        history.removeAll { $0.id == currentID }
        history.insert(session, at: 0)
        history = Array(history.prefix(100))
        guard let url = Self.historyURL else { return }
        let encoder = JSONEncoder()
        encoder.dateEncodingStrategy = .iso8601
        try? FileManager.default.createDirectory(at: url.deletingLastPathComponent(), withIntermediateDirectories: true)
        try? encoder.encode(history).write(to: url, options: .atomic)
    }

    func open(_ session: AssistantSession) {
        guard !isRunning else { return }
        turns = session.turns
        sessionID = session.sessionID
        currentID = session.id
    }

    func delete(_ session: AssistantSession) {
        history.removeAll { $0.id == session.id }
        if session.id == currentID { reset() }
        if let url = Self.historyURL, let data = try? { let e = JSONEncoder(); e.dateEncodingStrategy = .iso8601; return try e.encode(history) }() {
            try? data.write(to: url, options: .atomic)
        }
    }
    private var process: Process?
    var onTurnFinished: (() -> Void)?
    var onToolResult: (() -> Void)?

    nonisolated static let systemPrompt = """
    You are the assistant inside Birdsong, Chang's unified inbox: iMessage/SMS, WhatsApp, Instagram, Messenger, \
    Discord, LinkedIn and more via Beeper, plus mail and calendar. The app is Birdsong; never call it Omnibox.
    Find things with search (words, a person, an address) or list_chats / list_mail (unread_only, query, account). \
    Their output carries the ids the next call needs; copy them exactly. Read with read_chat (id or name), \
    read_mail (account + uid, or message_id) and list_events. Read a thread before you summarize or answer it.
    You cannot send anything. draft_message, draft_email and draft_email_reply only queue a draft in Birdsong's \
    Drafts window, and Chang approves every send; list_outbox shows the queue. Discord sends are always refused. \
    mark_read marks conversations read and never sends.
    If a tool reports no match or several, use the ids or closest matches it lists before asking Chang.
    Be brief. After drafting, say in one line what you queued and to whom. \
    Write drafts in Chang's casual voice unless told otherwise.
    """

    nonisolated static var claudePath: String? {
        let home = NSHomeDirectory()
        return ["\(home)/.local/bin/claude", "/opt/homebrew/bin/claude", "/usr/local/bin/claude", "\(home)/.claude/local/claude"]
            .first { FileManager.default.isExecutableFile(atPath: $0) }
    }

    nonisolated static var omniboxPath: String? {
        let home = NSHomeDirectory()
        let bundled = Bundle.main.bundleURL.appendingPathComponent("Contents/MacOS/OmniboxCLI").path
        return [bundled, "\(home)/.local/bin/omnibox"].first { FileManager.default.isExecutableFile(atPath: $0) }
    }

    func seedPreview() {
        var reply = AssistantTurn(role: .assistant, text: "Three things want a reply, the rest can wait.\n\n1. **Dana Whitfield** asked for the Monday sync notes.\n2. **Omar** wants to know if Thursday still works.\n3. The design review thread has an open question for you.\n\nI drafted a reply to Omar.")
        reply.tools = ["list_chats", "list_mail", "read_chat", "draft_message"]
        turns = [AssistantTurn(role: .user, text: "What's unread that actually needs a reply?"), reply]
    }

    func reset() {
        process?.terminate()
        turns = []
        sessionID = nil
        currentID = UUID()
        isRunning = false
    }

    func stop() {
        process?.terminate()
    }

    func send(_ prompt: String) {
        let text = prompt.trimmingCharacters(in: .whitespacesAndNewlines)
        guard !text.isEmpty, !isRunning else { return }
        turns.append(AssistantTurn(role: .user, text: text))
        turns.append(AssistantTurn(role: .assistant, text: ""))
        let scoped = scopeNote + text

        guard let claude = Self.claudePath else {
            fail("Claude Code isn't installed. Install it, sign in with `claude`, then try again.")
            return
        }
        guard let omnibox = Self.omniboxPath else {
            fail("The omnibox CLI isn't installed at ~/.local/bin/omnibox.")
            return
        }

        let workdir = FileManager.default.urls(for: .applicationSupportDirectory, in: .userDomainMask)[0]
            .appendingPathComponent("Omnibox/assistant")
        try? FileManager.default.createDirectory(at: workdir, withIntermediateDirectories: true)

        let mcp = #"{"mcpServers":{"omnibox":{"command":"\#(omnibox)","args":["mcp"]}}}"#
        var args = ["-p", scoped, "--output-format", "stream-json", "--verbose",
                    "--setting-sources", "project", "--strict-mcp-config", "--mcp-config", mcp,
                    "--tools", "", "--allowedTools", "mcp__omnibox",
                    "--append-system-prompt", Self.systemPrompt]
        if let sessionID { args += ["--resume", sessionID] }

        let p = Process()
        p.executableURL = URL(fileURLWithPath: claude)
        p.arguments = args
        p.currentDirectoryURL = workdir
        var env = ProcessInfo.processInfo.environment
        env.removeValue(forKey: "ANTHROPIC_API_KEY")
        let home = NSHomeDirectory()
        env["PATH"] = "\(home)/.local/bin:/opt/homebrew/bin:/usr/local/bin:/usr/bin:/bin:" + (env["PATH"] ?? "")
        p.environment = env
        p.standardInput = FileHandle.nullDevice
        let out = Pipe(), err = Pipe()
        p.standardOutput = out
        p.standardError = err

        isRunning = true
        process = p

        let reader = LineReader { [weak self] line in
            Task { @MainActor in self?.handle(line) }
        }
        out.fileHandleForReading.readabilityHandler = { h in
            let data = h.availableData
            if data.isEmpty { h.readabilityHandler = nil } else { reader.feed(data) }
        }
        let errSink = DataSink()
        err.fileHandleForReading.readabilityHandler = { h in
            let data = h.availableData
            if data.isEmpty { h.readabilityHandler = nil } else { errSink.append(data) }
        }
        p.terminationHandler = { [weak self] proc in
            err.fileHandleForReading.readabilityHandler = nil
            errSink.append(err.fileHandleForReading.readDataToEndOfFile())
            let errText = String(decoding: errSink.data, as: UTF8.self)
            let status = proc.terminationStatus
            Task { @MainActor in
                guard let self else { return }
                self.isRunning = false
                self.process = nil
                if let last = self.turns.indices.last { self.turns[last].finishedAt = Date() }
                if let last = self.turns.indices.last, self.turns[last].role == .assistant, self.turns[last].text.isEmpty {
                    let msg = errText.trimmingCharacters(in: .whitespacesAndNewlines)
                    self.turns[last].text = status == 0 ? "(no reply)" : (msg.isEmpty ? "Claude stopped (exit \(status))." : msg)
                    self.turns[last].failed = status != 0
                }
                self.saveCurrent()
                self.onTurnFinished?()
            }
        }

        do { try p.run() } catch {
            isRunning = false
            process = nil
            fail("Couldn't start Claude: \(error.localizedDescription)")
        }
    }

    private var scopeNote: String {
        var parts: [String] = []
        if scopes.contains(.chats) && !scopes.contains(.mail) { parts.append("Only look at chats, not mail.") }
        if scopes.contains(.mail) && !scopes.contains(.chats) { parts.append("Only look at mail, not chats.") }
        if scopes.contains(.drafts) { parts.append("Draft a reply for each thing that needs one.") }
        return parts.isEmpty ? "" : "(" + parts.joined(separator: " ") + ")\n"
    }

    private func fail(_ message: String) {
        guard let last = turns.indices.last else { return }
        turns[last].text = message
        turns[last].failed = true
    }

    private func handle(_ line: String) {
        guard let data = line.data(using: .utf8),
              let event = (try? JSONSerialization.jsonObject(with: data)) as? [String: Any],
              let last = turns.indices.last else { return }
        switch event["type"] as? String {
        case "assistant":
            let content = ((event["message"] as? [String: Any])?["content"] as? [[String: Any]]) ?? []
            for block in content {
                if block["type"] as? String == "text", let t = block["text"] as? String {
                    turns[last].text += (turns[last].text.isEmpty ? "" : "\n\n") + t
                } else if block["type"] as? String == "tool_use", let name = block["name"] as? String {
                    turns[last].tools.append(name.replacingOccurrences(of: "mcp__omnibox__", with: ""))
                    if name.contains("draft") { onTurnFinished?() }
                }
            }
        case "user":
            onToolResult?()
        case "result":
            if let sid = event["session_id"] as? String { sessionID = sid }
            if event["is_error"] as? Bool == true, let r = event["result"] as? String, turns[last].text.isEmpty {
                turns[last].text = r
                turns[last].failed = true
            }
        default:
            break
        }
    }
}

extension AssistantModel {
    nonisolated static func oneShot(_ prompt: String) async -> Result<String, Error> {
        guard let claude = claudePath, let omnibox = omniboxPath else {
            return .failure(OneShotError(message: "Claude Code or the omnibox CLI isn't installed."))
        }
        return await Task.detached {
            let workdir = FileManager.default.urls(for: .applicationSupportDirectory, in: .userDomainMask)[0]
                .appendingPathComponent("Omnibox/assistant")
            try? FileManager.default.createDirectory(at: workdir, withIntermediateDirectories: true)
            let mcp = #"{"mcpServers":{"omnibox":{"command":"\#(omnibox)","args":["mcp"]}}}"#
            let p = Process()
            p.executableURL = URL(fileURLWithPath: claude)
            p.arguments = ["-p", prompt, "--output-format", "text",
                           "--setting-sources", "project", "--strict-mcp-config", "--mcp-config", mcp,
                           "--tools", "", "--allowedTools", "mcp__omnibox",
                           "--append-system-prompt", systemPrompt]
            p.currentDirectoryURL = workdir
            var env = ProcessInfo.processInfo.environment
            env.removeValue(forKey: "ANTHROPIC_API_KEY")
            let home = NSHomeDirectory()
            env["PATH"] = "\(home)/.local/bin:/opt/homebrew/bin:/usr/local/bin:/usr/bin:/bin:" + (env["PATH"] ?? "")
            p.environment = env
            p.standardInput = FileHandle.nullDevice
            let out = Pipe(), err = Pipe()
            p.standardOutput = out
            p.standardError = err
            let errSink = DataSink()
            err.fileHandleForReading.readabilityHandler = { h in
                let data = h.availableData
                if data.isEmpty { h.readabilityHandler = nil } else { errSink.append(data) }
            }
            do { try p.run() } catch { return .failure(error) }
            let data = out.fileHandleForReading.readDataToEndOfFile()
            p.waitUntilExit()
            err.fileHandleForReading.readabilityHandler = nil
            errSink.append(err.fileHandleForReading.readDataToEndOfFile())
            let errData = errSink.data
            let text = String(decoding: data, as: UTF8.self).trimmingCharacters(in: .whitespacesAndNewlines)
            if p.terminationStatus != 0 || text.isEmpty {
                let msg = String(decoding: errData, as: UTF8.self).trimmingCharacters(in: .whitespacesAndNewlines)
                return .failure(OneShotError(message: msg.isEmpty ? "Claude stopped (exit \(p.terminationStatus))." : msg))
            }
            return .success(text)
        }.value
    }
}

struct OneShotError: LocalizedError {
    let message: String
    var errorDescription: String? { message }
}

final class DataSink: @unchecked Sendable {
    private var buffer = Data()
    private let lock = NSLock()

    func append(_ data: Data) {
        lock.lock(); defer { lock.unlock() }
        if buffer.count < 1 << 20 { buffer.append(data) }
    }

    var data: Data {
        lock.lock(); defer { lock.unlock() }
        return buffer
    }
}

final class LineReader: @unchecked Sendable {
    private var buffer = Data()
    private let lock = NSLock()
    private let onLine: (String) -> Void

    init(onLine: @escaping (String) -> Void) { self.onLine = onLine }

    func feed(_ data: Data) {
        lock.lock()
        buffer.append(data)
        var lines: [String] = []
        while let nl = buffer.firstIndex(of: 0x0A) {
            lines.append(String(decoding: buffer[buffer.startIndex..<nl], as: UTF8.self))
            buffer = Data(buffer[buffer.index(after: nl)...])
        }
        lock.unlock()
        lines.forEach(onLine)
    }
}
