import Foundation
import Observation

struct AssistantTurn: Identifiable, Hashable {
    enum Role { case user, assistant }
    let id = UUID()
    let role: Role
    var text: String
    var tools: [String] = []
    var failed = false
}

@MainActor
@Observable
final class AssistantModel {
    private(set) var turns: [AssistantTurn] = []
    private(set) var isRunning = false
    private var sessionID: String?
    private var process: Process?
    var onTurnFinished: (() -> Void)?

    static let systemPrompt = """
    You are the assistant inside Omnibox, Chang's unified inbox (iMessage/SMS, Discord, Instagram, WhatsApp, \
    Messenger, LinkedIn via Beeper, and four mail accounts). Use the omnibox tools to read chats and mail. \
    You cannot send anything directly: to send, call draft_message, draft_email or draft_email_reply. \
    Drafts appear in the app with Approve and Reject buttons, and Chang approves every send. \
    Discord sends are always refused. Be brief. When you draft, say in one line what you queued and to whom. \
    Write drafts in Chang's casual voice unless told otherwise.
    """

    static var claudePath: String? {
        let home = NSHomeDirectory()
        return ["\(home)/.local/bin/claude", "/opt/homebrew/bin/claude", "/usr/local/bin/claude", "\(home)/.claude/local/claude"]
            .first { FileManager.default.isExecutableFile(atPath: $0) }
    }

    static var omniboxPath: String? {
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
        var args = ["-p", text, "--output-format", "stream-json", "--verbose",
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
        p.terminationHandler = { [weak self] proc in
            let errText = String(decoding: err.fileHandleForReading.readDataToEndOfFile(), as: UTF8.self)
            let status = proc.terminationStatus
            Task { @MainActor in
                guard let self else { return }
                self.isRunning = false
                self.process = nil
                if let last = self.turns.indices.last, self.turns[last].role == .assistant, self.turns[last].text.isEmpty {
                    let msg = errText.trimmingCharacters(in: .whitespacesAndNewlines)
                    self.turns[last].text = status == 0 ? "(no reply)" : (msg.isEmpty ? "Claude stopped (exit \(status))." : msg)
                    self.turns[last].failed = status != 0
                }
                self.onTurnFinished?()
            }
        }

        do { try p.run() } catch {
            isRunning = false
            process = nil
            fail("Couldn't start Claude: \(error.localizedDescription)")
        }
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
