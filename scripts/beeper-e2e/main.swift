import Foundation

// Compiled together with the crypto-free OmniboxKit sources on one swiftc line,
// so everything is one module and no import is needed.

@main
struct E2E {
    static func fail(_ m: String) -> Never { print("❌ \(m)"); exit(1) }
    static func ok(_ m: String) { print("✅ \(m)") }

    static func main() async {
        let selfChatID = "!AkBEZjNZHuZLJjbZDL:beeper.com"   // "Note to self" (Beeper/Matrix)
        setbuf(stdout, nil)   // stream output even when piped to a file
        let marker = "Omnibox e2e \(UUID().uuidString.prefix(8))"

        // Prefer an injected token to avoid the keychain GUI-access prompt that
        // hangs a headless binary; fall back to the keychain for normal use.
        let token = ProcessInfo.processInfo.environment["BEEPER_TOKEN"] ?? BeeperClient.keychainToken() ?? ""
        guard !token.isEmpty else { fail("no Beeper token (set BEEPER_TOKEN or keychain)") }
        let client = BeeperClient(config: .init(token: token))
        ok("built client")

        // 1. Accounts reachable
        do {
            let accts = try await client.accounts()
            ok("accounts: \(accts.map { $0.network ?? "?" }.joined(separator: ", "))")
        } catch { fail("accounts: \(error)") }

        // 2. Store + gate
        let store: MessageStore
        do { store = try MessageStore.inMemory() } catch { fail("store: \(error)") }

        let svc = OutboxService(store: store) { item in
            _ = try await client.send(chatID: item.conversationExternalID, text: item.body)
        }

        // 3. Discord must be refused even when approved
        do {
            let d = try await svc.draft(accountID: "beeper", conversationID: "cD",
                conversationExternalID: "dm", conversationTitle: "Discord DM",
                network: "Discord", body: "should never send")
            do { _ = try await svc.approve(id: d.id); fail("Discord send was NOT blocked") }
            catch { ok("Discord blocked by policy: \(error.localizedDescription)") }
            if try store.outboxItem(id: d.id)?.status != .failed { fail("blocked item not marked failed") }
        } catch { fail("discord draft: \(error)") }

        // 4. Draft to the self-chat stays pending until approved
        let item: OutboxItem
        do {
            item = try await svc.draft(accountID: "beeper", conversationID: "cSelf",
                conversationExternalID: selfChatID, conversationTitle: "Note to self",
                network: "Beeper (Matrix)", body: marker)
            if item.status != .pending { fail("draft not pending") }
            if !(try await svc.pending().contains { $0.id == item.id }) { fail("draft not in pending list") }
            ok("draft pending (not sent): \(marker)")
        } catch { fail("self draft: \(error)") }

        // 5. Approve -> real send
        do {
            let sent = try await svc.approve(id: item.id)
            if sent.status != .sent { fail("approved item status = \(sent.status)") }
            ok("approved + dispatched to Note-to-self")
        } catch { fail("approve/send: \(error)") }

        // 6. Read back and confirm the message actually landed
        do {
            try await Task.sleep(for: .seconds(3))
            let page = try await client.messages(chatID: selfChatID)
            if page.items.contains(where: { ($0.text ?? "").contains(marker) }) {
                ok("round-trip confirmed: message is in the chat")
            } else {
                fail("sent message not found on read-back (marker \(marker))")
            }
        } catch { fail("readback: \(error)") }

        // 7. Audit + outbox final state
        let all = (try? await svc.all()) ?? []
        print("outbox final: " + all.map { "\($0.network ?? "?")=\($0.status.rawValue)" }.joined(separator: ", "))
        ok("E2E PASSED")
    }
}
