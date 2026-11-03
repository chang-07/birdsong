import Foundation
import OmniboxKit

// omnibox — headless read/approval interface over Beeper, sharing the app's
// store so drafts queued here appear in the app's Approvals view and vice
// versa. Sends go through the same gate: Discord is blocked, and a draft only
// leaves on `approve`.
//
//   omnibox accounts
//   omnibox chats [--limit N]
//   omnibox read <chatID> [--limit N]
//   omnibox draft <chatID> <body...> [--network NET] [--title TITLE]
//   omnibox outbox [--pending]
//   omnibox approve <id>
//   omnibox reject <id>
//
// Token: $BEEPER_TOKEN, else the login keychain (service beeper-desktop-api).

setbuf(stdout, nil)

func die(_ m: String) -> Never { FileHandle.standardError.write(Data(("error: " + m + "\n").utf8)); exit(1) }

func storePath() -> String {
    let base = FileManager.default.urls(for: .applicationSupportDirectory, in: .userDomainMask).first
        ?? URL(fileURLWithPath: NSHomeDirectory())
    let dir = base.appendingPathComponent("Omnibox")
    try? FileManager.default.createDirectory(at: dir, withIntermediateDirectories: true)
    return dir.appendingPathComponent("omnibox.sqlite").path
}

func makeClient() -> BeeperClient {
    let token = ProcessInfo.processInfo.environment["BEEPER_TOKEN"] ?? BeeperClient.keychainToken() ?? ""
    guard !token.isEmpty else { die("no Beeper token (set BEEPER_TOKEN or add it to the keychain)") }
    return BeeperClient(config: .init(token: token))
}

/// Flag parsing: pulls `--name value` pairs out, returns the rest positionally.
func parse(_ args: [String]) -> (pos: [String], flags: [String: String]) {
    var pos: [String] = []; var flags: [String: String] = [:]; var i = 0
    while i < args.count {
        if args[i].hasPrefix("--"), i + 1 < args.count {
            flags[String(args[i].dropFirst(2))] = args[i + 1]; i += 2
        } else { pos.append(args[i]); i += 1 }
    }
    return (pos, flags)
}

let argv = Array(CommandLine.arguments.dropFirst())
guard let cmd = argv.first else {
    print("usage: omnibox <accounts|chats|read|draft|outbox|approve|reject> …"); exit(0)
}
let rest = Array(argv.dropFirst())
let (pos, flags) = parse(rest)

func store() -> MessageStore {
    do { return try MessageStore(path: storePath()) } catch { die("store: \(error)") }
}

func outboxService(_ store: MessageStore, client: BeeperClient) -> OutboxService {
    OutboxService(store: store) { item in
        _ = try await client.send(chatID: item.conversationExternalID, text: item.body)
    }
}

switch cmd {
case "accounts":
    let accts = try await makeClient().accounts()
    for a in accts { print("\(a.network ?? "?")\t\(a.user?.fullName ?? a.user?.username ?? "")\t[\(a.status ?? "")]") }

case "chats":
    let limit = Int(flags["limit"] ?? "40") ?? 40
    let page = try await makeClient().chats(limit: limit)
    for c in page.items {
        let unread = (c.unreadCount ?? 0) > 0 ? "● " : "  "
        print("\(unread)[\(c.network ?? "?")] \(c.title ?? "(untitled)")\t\(c.id)")
    }

case "read":
    guard let chatID = pos.first else { die("read needs a <chatID>") }
    let limit = Int(flags["limit"] ?? "20") ?? 20
    let page = try await makeClient().messages(chatID: chatID)
    // Beeper may return either order; sort by timestamp and show the newest N.
    let sorted = page.items.sorted { ($0.timestamp ?? "") < ($1.timestamp ?? "") }
    for m in sorted.suffix(limit) {
        let who = (m.isSender ?? false) ? "me" : (m.senderName ?? "?")
        print("\(m.timestamp ?? "")  \(who): \(m.text ?? "")")
    }

case "draft":
    guard pos.count >= 2 else { die("draft needs <chatID> <body>") }
    let chatID = pos[0]
    let body = pos.dropFirst().joined(separator: " ")
    let s = store()
    let item = try s.enqueueDraft(
        accountID: "beeper", conversationID: chatID, conversationExternalID: chatID,
        conversationTitle: flags["title"] ?? chatID, network: flags["network"], body: body)
    print("queued \(item.id) [pending] — approve with: omnibox approve \(item.id)")

case "outbox":
    let s = store()
    let items = flags["pending"] != nil || rest.contains("--pending")
        ? try s.outbox(status: .pending) : try s.outbox()
    if items.isEmpty { print("(empty)") }
    for i in items {
        print("\(i.id)  [\(i.status.rawValue)]  \(i.network ?? "?") · \(i.conversationTitle)\n    \(i.body)")
        if let e = i.error { print("    error: \(e)") }
    }

case "approve":
    guard let id = pos.first else { die("approve needs an <id>") }
    let s = store()
    let svc = outboxService(s, client: makeClient())
    do { let done = try await svc.approve(id: id); print("sent \(done.id) → \(done.network ?? "?")") }
    catch { die("\(error.localizedDescription)") }

case "reject":
    guard let id = pos.first else { die("reject needs an <id>") }
    let s = store()
    let svc = outboxService(s, client: makeClient())
    try await svc.reject(id: id); print("rejected \(id)")

default:
    die("unknown command \(cmd)")
}
