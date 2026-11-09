import Foundation
import OmniboxKit

struct MCPServer {
    let cmd = Commands()

    struct Tool {
        let name: String
        let description: String
        let properties: [String: [String: Any]]
        let required: [String]
    }

    static func prop(_ type: String, _ description: String, _ extra: [String: Any] = [:]) -> [String: Any] {
        ["type": type, "description": description].merging(extra) { _, new in new }
    }

    static func limit(_ d: Int, max m: Int) -> [String: Any] {
        prop("integer", "Max results (default \(d), max \(m)).", ["default": d, "minimum": 1, "maximum": m])
    }

    static var chatRef: [String: Any] { prop("string", "Chat id from list_chats/search (iMessage ids look like iMessage;-;+15550100, Beeper ids like !abc:beeper.com), or a chat/person name.") }
    static var accountRef: [String: Any] { prop("string", "Mail account: the account=… value from list_mail/list_accounts (an address or label substring also works).") }
    static var emails: [String: Any] { prop("array", "Email addresses.", ["items": ["type": "string"]]) }

    let tools: [Tool] = [
        Tool(name: "search",
             description: "Find messages by words, a sender name or an email address across mail and chats Birdsong has synced plus iMessage. Use it first when Chang mentions a person or topic. Newest first; each hit ends with the exact read_chat/read_mail call that opens it.",
             properties: ["query": prop("string", "Words to find (all must match), a sender name, or an address."),
                          "source": prop("string", "Limit to chats or mail.", ["enum": ["all", "chats", "mail"], "default": "all"]),
                          "limit": limit(20, max: 50)],
             required: ["query"]),
        Tool(name: "list_chats",
             description: "Recent chats, newest first: iMessage/SMS plus WhatsApp, Instagram, Messenger, Discord, LinkedIn, Signal… via Beeper. Each row: unread count, network, title, last activity, id, and the last message. Use query to find a chat by name.",
             properties: ["query": prop("string", "Chat or person name, fuzzy and case-insensitive."),
                          "unread_only": prop("boolean", "Only chats with unread messages.", ["default": false]),
                          "network": prop("string", "Only this network, e.g. whatsapp, instagram, imessage, sms, discord, linkedin."),
                          "source": prop("string", "Only Beeper-bridged chats or only the Messages app.", ["enum": ["all", "beeper", "imessage"], "default": "all"]),
                          "limit": limit(25, max: 100)],
             required: []),
        Tool(name: "read_chat",
             description: "Read a chat's latest messages, oldest first, with a header giving its title, network and id. A name picks the best match and lists other matches.",
             properties: ["chat": chatRef, "limit": limit(30, max: 200)],
             required: ["chat"]),
        Tool(name: "list_mail",
             description: "Newest inbox mail per account. Each account starts with an account=… line; each message shows ● if unread, uid, date, sender, subject and a preview. Pass account + uid to read_mail or draft_email_reply.",
             properties: ["account": prop("string", "Only this account (account=… value, address or label substring). Omit for all."),
                          "unread_only": prop("boolean", "Only unread messages.", ["default": false]),
                          "limit": limit(15, max: 50)],
             required: []),
        Tool(name: "read_mail",
             description: "Read one email: headers, attachments and plain text. Pass account + uid from list_mail, or message_id from search (account optional then).",
             properties: ["account": accountRef, "uid": prop("integer", "uid from list_mail."),
                          "message_id": prop("string", "message_id from a search hit.")],
             required: []),
        Tool(name: "draft_message",
             description: "Queue a chat reply for Chang's approval. It is never sent until Chang approves it in Birdsong. chat must match exactly one chat (id, or a name that matches only one); otherwise you get the candidates to pick from. Discord sends are always refused.",
             properties: ["chat": chatRef, "body": prop("string", "Message text, in Chang's voice.")],
             required: ["chat", "body"]),
        Tool(name: "draft_email",
             description: "Queue a new email for Chang's approval; nothing is sent until he approves it in Birdsong. To answer an existing email use draft_email_reply instead so it threads.",
             properties: ["account": prop("string", "Account to send from (account=… value from list_accounts). Required if more than one account can send."),
                          "to": emails, "cc": emails, "subject": prop("string", "Subject line."), "body": prop("string", "Plain-text body.")],
             required: ["to", "subject", "body"]),
        Tool(name: "draft_email_reply",
             description: "Queue a threaded reply to an email for Chang's approval; nothing is sent until he approves. Recipients and Re: subject are filled in from the original.",
             properties: ["account": accountRef, "uid": prop("integer", "uid from list_mail."),
                          "message_id": prop("string", "message_id from a search hit, instead of account + uid."),
                          "body": prop("string", "Plain-text reply body, without the quoted original."),
                          "reply_all": prop("boolean", "Also cc everyone else on the original.", ["default": false])],
             required: ["body"]),
        Tool(name: "mark_read",
             description: "Mark conversations read in Birdsong (and send read receipts where the network supports it). Never sends a message. Pass chats (ids or exact names), or all: true.",
             properties: ["chats": prop("array", "Chat ids or names from list_chats.", ["items": ["type": "string"]]),
                          "all": prop("boolean", "Mark every unread conversation.", ["default": false]),
                          "source": prop("string", "With all, limit to chats or mail.", ["enum": ["all", "chats", "mail"], "default": "all"])],
             required: []),
        Tool(name: "list_events",
             description: "Calendar events from today through the next N days, from every connected calendar. Read-only.",
             properties: ["days": prop("integer", "Days ahead (default 7, max 60).", ["default": 7, "minimum": 1, "maximum": 60])],
             required: []),
        Tool(name: "list_outbox",
             description: "Drafts you or Chang queued, newest first, with status (pending/sent/rejected/failed) and body.",
             properties: ["pending_only": prop("boolean", "Only drafts still waiting for approval.", ["default": false]),
                          "limit": limit(20, max: 100)],
             required: []),
        Tool(name: "list_accounts",
             description: "Connected chat networks and mail accounts (with the account=… ids other tools take).",
             properties: [:], required: []),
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
                    "instructions": "Birdsong: read Chang's chats, mail and calendar. Start with search or list_chats/list_mail; their output carries the ids the next call needs. draft_message, draft_email and draft_email_reply only queue drafts; Chang approves every send.",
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

    func call(_ name: String, _ raw: [String: Any]) async throws -> String {
        let a = ToolArgs(raw)
        func need(_ keys: String..., hint: String) throws -> String {
            for k in keys { if let v = a.string(k) { return v } }
            throw CLIError("missing \(keys[0]): \(hint)")
        }
        switch name {
        case "list_accounts": return try await cmd.accounts()
        case "search":
            return try await cmd.search(query: try need("query", "q", "text", hint: "words, a sender name or an address"),
                                        source: a.string("source"), limit: a.int("limit", default: 20, range: 1...50))
        case "list_chats":
            return try await cmd.chats(limit: a.int("limit", default: 25, range: 1...100), unreadOnly: a.bool("unread_only", "unread"),
                                       source: a.string("source"), network: a.string("network"), query: a.string("query", "name"))
        case "read_chat":
            return try await cmd.read(chat: try need("chat", "chat_id", "id", "name", hint: "a chat id from list_chats/search, or a chat name"),
                                      limit: a.int("limit", default: 30, range: 1...200))
        case "list_mail":
            return try await cmd.mail(account: a.string("account"), limit: a.int("limit", default: 15, range: 1...50),
                                      unreadOnly: a.bool("unread_only", "unread"))
        case "read_mail":
            return try await cmd.readMail(account: a.string("account"), uid: a.int("uid"), messageID: a.string("message_id", "messageID"))
        case "draft_message":
            return try await cmd.draft(chat: try need("chat", "chat_id", "id", hint: "a chat id from list_chats/search, or an exact chat name"),
                                       body: try need("body", "text", "message", hint: "the message text"), createdBy: "agent-mcp")
        case "draft_email":
            return try await cmd.draftEmail(account: a.string("account", "from"), to: a.list("to"), cc: a.list("cc"),
                                            subject: try need("subject", hint: "a subject line"),
                                            body: try need("body", "text", hint: "the email text"), createdBy: "agent-mcp")
        case "draft_email_reply":
            return try await cmd.draftReply(account: a.string("account"), uid: a.int("uid"), messageID: a.string("message_id", "messageID"),
                                            body: try need("body", "text", hint: "the reply text"),
                                            replyAll: a.bool("reply_all", "all"), createdBy: "agent-mcp")
        case "mark_read":
            return try cmd.markRead(targets: a.list("chats", "chat_ids", "chat", "chat_id", split: false), all: a.bool("all"), source: a.string("source"))
        case "list_events": return try await cmd.events(days: a.int("days", default: 7, range: 1...60))
        case "list_outbox": return try cmd.outbox(pendingOnly: a.bool("pending_only", "pending"), limit: a.int("limit", default: 20, range: 1...100))
        default: throw CLIError("unknown tool \(name); available: " + tools.map(\.name).joined(separator: ", "))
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
