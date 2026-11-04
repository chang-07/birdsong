import Foundation
import OmniboxKit

setbuf(stdout, nil)

let booleanFlags: Set<String> = ["all", "unread", "pending"]

func parse(_ args: [String]) -> (pos: [String], flags: [String: String]) {
    var pos: [String] = []; var flags: [String: String] = [:]; var i = 0
    while i < args.count {
        if args[i].hasPrefix("--") {
            let key = String(args[i].dropFirst(2))
            if !booleanFlags.contains(key), i + 1 < args.count, !args[i + 1].hasPrefix("--") { flags[key] = args[i + 1]; i += 2 }
            else { flags[key] = "true"; i += 1 }
        } else { pos.append(args[i]); i += 1 }
    }
    return (pos, flags)
}

let usage = """
usage: omnibox <command>
  accounts
  chats [--limit N] [--unread] [--source beeper|imessage]
  read <chatID> [--limit N]
  mail [--account SUBSTR] [--limit N]
  mail-read <account> <uid>
  draft <chatID> <body...>
  mail-draft <account> --to a@x,b@y [--cc c@z] --subject S <body...>
  mail-reply <account> <uid> [--all] <body...>
  calendar [--days N]
  outbox [--pending]
  approve <id>
  reject <id>
  mcp                      stdio MCP server (read + draft only; no approve)
"""

let argv = Array(CommandLine.arguments.dropFirst())
guard let command = argv.first else { print(usage); exit(0) }
let (pos, flags) = parse(Array(argv.dropFirst()))
let cmd = Commands()

do {
    switch command {
    case "mcp": await MCPServer().run()
    case "accounts": print(try await cmd.accounts())
    case "calendar": print(try await cmd.events(days: Int(flags["days"] ?? "") ?? 7))
    case "chats": print(try await cmd.chats(limit: Int(flags["limit"] ?? "") ?? 40, unreadOnly: flags["unread"] != nil, source: flags["source"]))
    case "read":
        guard let id = pos.first else { throw CLIError("read needs a <chatID>") }
        print(try await cmd.read(chatID: id, limit: Int(flags["limit"] ?? "") ?? 20))
    case "mail": print(try await cmd.mail(account: flags["account"], limit: Int(flags["limit"] ?? "") ?? 15))
    case "mail-read":
        guard pos.count == 2, let uid = Int(pos[1]) else { throw CLIError("mail-read needs <account> <uid>") }
        print(try await cmd.readMail(account: pos[0], uid: uid))
    case "draft":
        guard pos.count >= 2 else { throw CLIError("draft needs <chatID> <body>") }
        print(try await cmd.draft(chatID: pos[0], body: pos.dropFirst().joined(separator: " "), createdBy: "cli"))
    case "mail-draft":
        guard pos.count >= 2, let to = flags["to"], let subject = flags["subject"] else {
            throw CLIError("mail-draft needs <account> --to … --subject … <body>")
        }
        let list = { (s: String?) in (s ?? "").split(separator: ",").map { $0.trimmingCharacters(in: .whitespaces) }.filter { !$0.isEmpty } }
        print(try await cmd.draftEmail(account: pos[0], to: list(to), cc: list(flags["cc"]), subject: subject,
                                       body: pos.dropFirst().joined(separator: " "), createdBy: "cli"))
    case "mail-reply":
        guard pos.count >= 3, let uid = Int(pos[1]) else { throw CLIError("mail-reply needs <account> <uid> <body>") }
        print(try await cmd.draftReply(account: pos[0], uid: uid, body: pos.dropFirst(2).joined(separator: " "),
                                       replyAll: flags["all"] != nil, createdBy: "cli"))
    case "outbox": print(try cmd.outbox(pendingOnly: flags["pending"] != nil))
    case "approve":
        guard let id = pos.first else { throw CLIError("approve needs an <id>") }
        print(try await cmd.approve(id: id))
    case "reject":
        guard let id = pos.first else { throw CLIError("reject needs an <id>") }
        print(try await cmd.reject(id: id))
    default: print(usage); exit(1)
    }
} catch {
    FileHandle.standardError.write(Data("error: \(error.localizedDescription)\n".utf8))
    exit(1)
}
