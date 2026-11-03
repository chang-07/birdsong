import Foundation
import OmniboxKit

setbuf(stdout, nil)

func parse(_ args: [String]) -> (pos: [String], flags: [String: String]) {
    var pos: [String] = []; var flags: [String: String] = [:]; var i = 0
    while i < args.count {
        if args[i].hasPrefix("--") {
            let key = String(args[i].dropFirst(2))
            if i + 1 < args.count, !args[i + 1].hasPrefix("--") { flags[key] = args[i + 1]; i += 2 }
            else { flags[key] = "true"; i += 1 }
        } else { pos.append(args[i]); i += 1 }
    }
    return (pos, flags)
}

let usage = """
usage: omnibox <command>
  accounts
  chats [--limit N] [--unread]
  read <chatID> [--limit N]
  mail [--account SUBSTR] [--limit N]
  mail-read <account> <uid>
  draft <chatID> <body...>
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
    case "chats": print(try await cmd.chats(limit: Int(flags["limit"] ?? "") ?? 40, unreadOnly: flags["unread"] != nil))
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
