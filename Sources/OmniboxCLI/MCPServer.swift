import Foundation

struct MCPServer {
    let cmd = Commands()

    struct Tool {
        let name: String
        let description: String
        let properties: [String: [String: Any]]
        let required: [String]
    }

    let tools: [Tool] = [
        Tool(name: "list_accounts", description: "List connected messaging networks (via Beeper) and mail accounts.",
             properties: [:], required: []),
        Tool(name: "list_chats", description: "List recent chats across iMessage/SMS, Discord, Instagram, WhatsApp, Facebook, LinkedIn, Beeper, newest first. ● marks unread. source = beeper|imessage to filter. Returns chat ids for read_chat/draft_message.",
             properties: ["limit": ["type": "integer"], "unread_only": ["type": "boolean"], "source": ["type": "string"]], required: []),
        Tool(name: "read_chat", description: "Read the most recent messages in a chat, oldest first.",
             properties: ["chat_id": ["type": "string"], "limit": ["type": "integer"]], required: ["chat_id"]),
        Tool(name: "list_mail", description: "List the newest messages in each mail inbox (Gmail, Fastmail, UWO). Optionally filter by account id/address substring.",
             properties: ["account": ["type": "string"], "limit": ["type": "integer"]], required: []),
        Tool(name: "read_mail", description: "Read one email by account (id or address substring) and uid from list_mail.",
             properties: ["account": ["type": "string"], "uid": ["type": "integer"]], required: ["account", "uid"]),
        Tool(name: "draft_message", description: "Queue a chat message for Chang's approval. Nothing is sent until Chang approves it; you cannot approve. Discord sends are always refused.",
             properties: ["chat_id": ["type": "string"], "body": ["type": "string"]], required: ["chat_id", "body"]),
        Tool(name: "draft_email", description: "Queue a new email for Chang's approval. account = id or address substring from list_accounts (gmail, uwo, fastmail…). Nothing is sent until Chang approves.",
             properties: ["account": ["type": "string"], "to": ["type": "array", "items": ["type": "string"]],
                          "cc": ["type": "array", "items": ["type": "string"]], "subject": ["type": "string"], "body": ["type": "string"]],
             required: ["account", "to", "subject", "body"]),
        Tool(name: "draft_email_reply", description: "Queue a threaded reply to an email (account + uid from list_mail) for Chang's approval. reply_all adds the other recipients as cc.",
             properties: ["account": ["type": "string"], "uid": ["type": "integer"], "body": ["type": "string"], "reply_all": ["type": "boolean"]],
             required: ["account", "uid", "body"]),
        Tool(name: "mark_read", description: "Mark conversations as read in Birdsong (and send read receipts upstream where supported). Pass chat_ids from list_chats, or all: true for every unread conversation. source = chats|mail limits all to one kind. This never sends a message.",
             properties: ["chat_ids": ["type": "array", "items": ["type": "string"]], "all": ["type": "boolean"], "source": ["type": "string"]],
             required: []),
        Tool(name: "list_events", description: "List calendar events (all calendars in the Calendar app) from today for the next N days (default 7). Read-only.",
             properties: ["days": ["type": "integer"]], required: []),
        Tool(name: "list_outbox", description: "Show queued drafts and their status (pending/sent/rejected/failed).",
             properties: ["pending_only": ["type": "boolean"]], required: []),
    ]

    func run() async {
        while let line = readLine(strippingNewline: true) {
            guard !line.isEmpty,
                  let data = line.data(using: .utf8),
                  let msg = (try? JSONSerialization.jsonObject(with: data)) as? [String: Any] else { continue }
            let id = msg["id"]
            let method = msg["method"] as? String ?? ""
            let params = msg["params"] as? [String: Any] ?? [:]
            guard id != nil else { continue }
            switch method {
            case "initialize":
                reply(id, [
                    "protocolVersion": params["protocolVersion"] as? String ?? "2025-06-18",
                    "capabilities": ["tools": [String: Any]()],
                    "serverInfo": ["name": "omnibox", "version": "0.1"],
                    "instructions": "Read Chang's chats and mail. To send, use draft_message, draft_email or draft_email_reply: they only queue; Chang approves every send.",
                ])
            case "ping":
                reply(id, [String: Any]())
            case "tools/list":
                reply(id, ["tools": tools.map { t in
                    ["name": t.name, "description": t.description,
                     "inputSchema": ["type": "object", "properties": t.properties, "required": t.required]] as [String: Any]
                }])
            case "tools/call":
                let name = params["name"] as? String ?? ""
                let args = params["arguments"] as? [String: Any] ?? [:]
                do {
                    reply(id, ["content": [["type": "text", "text": try await call(name, args)]]])
                } catch {
                    reply(id, ["content": [["type": "text", "text": error.localizedDescription]], "isError": true])
                }
            default:
                send(["jsonrpc": "2.0", "id": id!, "error": ["code": -32601, "message": "method not found: \(method)"]])
            }
        }
    }

    func call(_ name: String, _ a: [String: Any]) async throws -> String {
        func int(_ k: String, _ d: Int) -> Int { (a[k] as? Int) ?? Int(a[k] as? String ?? "") ?? d }
        func str(_ k: String) throws -> String {
            guard let v = a[k] as? String, !v.isEmpty else { throw CLIError("missing \(k)") }
            return v
        }
        switch name {
        case "list_accounts": return try await cmd.accounts()
        case "list_chats": return try await cmd.chats(limit: int("limit", 40), unreadOnly: a["unread_only"] as? Bool ?? false, source: a["source"] as? String)
        case "read_chat": return try await cmd.read(chatID: try str("chat_id"), limit: int("limit", 30))
        case "list_mail": return try await cmd.mail(account: a["account"] as? String, limit: int("limit", 15))
        case "read_mail": return try await cmd.readMail(account: try str("account"), uid: int("uid", 0))
        case "draft_message": return try await cmd.draft(chatID: try str("chat_id"), body: try str("body"), createdBy: "agent-mcp")
        case "draft_email":
            return try await cmd.draftEmail(account: try str("account"), to: a["to"] as? [String] ?? [],
                                            cc: a["cc"] as? [String] ?? [], subject: try str("subject"),
                                            body: try str("body"), createdBy: "agent-mcp")
        case "draft_email_reply":
            return try await cmd.draftReply(account: try str("account"), uid: int("uid", 0), body: try str("body"),
                                            replyAll: a["reply_all"] as? Bool ?? false, createdBy: "agent-mcp")
        case "mark_read":
            return try cmd.markRead(chatIDs: a["chat_ids"] as? [String] ?? [], all: a["all"] as? Bool ?? false, source: a["source"] as? String)
        case "list_events": return try await cmd.events(days: int("days", 7))
        case "list_outbox": return try cmd.outbox(pendingOnly: a["pending_only"] as? Bool ?? false)
        default: throw CLIError("unknown tool \(name)")
        }
    }

    func reply(_ id: Any?, _ result: [String: Any]) {
        send(["jsonrpc": "2.0", "id": id!, "result": result])
    }

    func send(_ obj: [String: Any]) {
        guard let data = try? JSONSerialization.data(withJSONObject: obj) else { return }
        FileHandle.standardOutput.write(data)
        FileHandle.standardOutput.write(Data("\n".utf8))
    }
}
