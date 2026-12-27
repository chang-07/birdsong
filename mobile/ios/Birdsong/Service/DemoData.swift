import Foundation

/// Made-up conversations for the demo service, previews and tests.
/// Every person, company and address here is invented. Phone numbers use the 555-01xx range.
enum DemoData {
    static let me = Person(name: "You", handle: "me")

    struct Snapshot: Sendable {
        var conversations: [Conversation]
        var messages: [String: [Message]]
        var drafts: [Draft]
    }

    static func make(now: Date) -> Snapshot {
        var b = Builder(now: now)

        // 1. iMessage, one to one.
        let maya = Person(name: "Maya Okafor", handle: "+1 555 0142")
        b.chat("c-maya", .iMessage, "Maya Okafor", account: "iMessage", people: [maya], unread: 2, [
            (maya, 190, "Are we still on for Thursday?"),
            (me, 185, "Yes! 7:30 still works for me"),
            (maya, 182, "Perfect. I booked the place on Alder Street"),
            (me, 180, "The one with the dumplings?"),
            (maya, 12, "That one 🥟 They only had a table at 7:45, hope that's ok"),
            (maya, 11, "Also, can you bring the book you mentioned?"),
        ])

        // 2. WhatsApp group.
        let tomas = Person(name: "Tomás Ferreira", handle: "+351 555 0117")
        let ines = Person(name: "Inês Duarte", handle: "+351 555 0129")
        let jonah = Person(name: "Jonah Reyes", handle: "+1 555 0188")
        b.chat("c-lisbon", .whatsApp, "Lisbon trip 🌊", account: "WhatsApp", people: [tomas, ines, jonah], unread: 4, [
            (tomas, 600, "Flights are booked for the 14th"),
            (me, 590, "Nice, I land at 10:20"),
            (ines, 75, "I found an apartment near Príncipe Real, sending the link tonight"),
            (jonah, 40, "Does it have a balcony? Asking for a friend (me)"),
            (ines, 38, "It has TWO balconies"),
            (tomas, 31, "Sold. Let's book before the price changes"),
        ])

        // 3. Mail thread with three messages.
        let juniper = Person(name: "Juniper Hale", handle: "juniper@ashgroveproperties.example")
        b.mail("c-lease", "Lease renewal for unit 4B", account: "Personal mail", from: juniper, unread: 1, [
            (juniper, 4320, "Hi,\n\nYour lease for unit 4B ends on June 30. We would like to offer a 12-month renewal at the current rate, with the parking spot included.\n\nPlease let me know by May 15 if you want to renew.\n\nBest,\nJuniper Hale\nAshgrove Properties"),
            (me, 2900, "Hi Juniper,\n\nThanks for the offer. Could you tell me if the window repair in the bedroom is planned before the new term starts?\n\nThanks!"),
            (juniper, 95, "Hi,\n\nYes, the repair is booked for May 3, between 9 and 12. I will send a reminder the day before.\n\nCan you confirm the renewal so I can prepare the papers?\n\nBest,\nJuniper"),
        ])

        // 4. Slack channel.
        let ren = Person(name: "Ren Takahashi", handle: "@ren")
        let ola = Person(name: "Ola Nwosu", handle: "@ola")
        b.chat("c-crit", .slack, "#design-crit", account: "Northwind Studio", people: [ren, ola], unread: 3, [
            (ren, 300, "Posted the new onboarding flow in the Figma file, page 3"),
            (ola, 140, "The pairing step reads much clearer now"),
            (ren, 55, "Can someone check the empty state in dark mode? I think the contrast is too low"),
            (ola, 50, "Looks fine on my screen, but I'm on max brightness"),
            (ren, 22, "@you could you take a look before standup?"),
        ])

        // 5. Mail from a bank (made up).
        let harbor = Person(name: "Harbor Credit Union", handle: "statements@harborcu.example")
        b.mail("c-bank", "Your April statement is ready", account: "Personal mail", from: harbor, unread: 1, [
            (harbor, 260, "Your April statement for the account ending in 0042 is ready to view in online banking.\n\nThis is an automated message. Please do not reply."),
        ])

        // 6. Teams group chat.
        let amara = Person(name: "Amara Lindqvist", handle: "amara@northwind.example")
        let felix = Person(name: "Felix Brandt", handle: "felix@northwind.example")
        b.chat("c-q2", .teams, "Q2 planning sync", account: "Northwind (Teams)", people: [amara, felix], unread: 1, [
            (amara, 1500, "Agenda for tomorrow is in the meeting notes"),
            (felix, 1440, "I added the hiring update as item 4"),
            (amara, 70, "Moving the sync to 10:30, the room was double booked"),
        ])

        // 7. Telegram, read.
        let dmitri = Person(name: "Dmitri Volkov", handle: "@dvolkov")
        b.chat("c-dmitri", .telegram, "Dmitri Volkov", account: "Telegram", people: [dmitri], unread: 0, [
            (dmitri, 2000, "Did you finish the chapter on async streams?"),
            (me, 1990, "Halfway. The part about cancellation is dense"),
            (dmitri, 1985, "Read it twice, it gets better the second time 😄"),
        ])

        // 8. Google Chat.
        let priya = Person(name: "Priya Raman", handle: "priya@lumenworks.example")
        b.chat("c-priya", .googleChat, "Priya Raman", account: "Lumen Works", people: [priya], unread: 0, [
            (priya, 800, "Thanks for the review notes!"),
            (me, 795, "Anytime. The retry logic looks solid now"),
        ])

        // 9. Matrix room.
        let kai = Person(name: "Kai Moreno", handle: "@kai:garden.example")
        let bea = Person(name: "Bea Lund", handle: "@bea:garden.example")
        b.chat("c-garden", .matrix, "#community-garden", account: "Matrix", people: [kai, bea], unread: 0, [
            (kai, 3000, "Watering schedule for May is pinned"),
            (bea, 2950, "I can take the Tuesday slot"),
        ])

        // 10. Instagram through Beeper.
        let leo = Person(name: "Leo Marchetti", handle: "@leo.marchetti")
        b.chat("c-leo", .instagram, "Leo Marchetti", account: "Beeper", people: [leo], unread: 1, [
            (leo, 420, "That photo from the hike is great, can you send the full size?"),
        ])

        // 11. SMS code.
        let halcyon = Person(name: "+1 555 0163", handle: "+1 555 0163")
        b.chat("c-sms", .sms, "+1 555 0163", account: "SMS", people: [halcyon], unread: 0, [
            (halcyon, 900, "Your Halcyon sign-in code is 418207. It expires in 10 minutes."),
        ])

        // 12. Long iMessage group, for paging.
        let rosa = Person(name: "Rosa Kim", handle: "+1 555 0151")
        let ben = Person(name: "Ben Adler", handle: "+1 555 0176")
        let lines = [
            (rosa, "Gym at 6?"), (ben, "I'm in"), (me, "Same"), (rosa, "Bring chalk, I'm out"),
            (ben, "The new blue route is brutal"), (me, "The start or the top?"), (ben, "The top. No feet"),
            (rosa, "We can try it together"), (me, "Deal"), (ben, "Who's driving?"),
        ]
        var climb: [(Person, Int, String)] = []
        for i in 0..<90 {
            let line = lines[i % lines.count]
            climb.append((line.0, 9000 - i * 95, line.1))
        }
        b.chat("c-climb", .iMessage, "Climbing crew", account: "iMessage", people: [rosa, ben], unread: 0, climb)

        // 13. Order confirmation.
        let orbit = Person(name: "Orbit Air", handle: "trips@orbitair.example")
        b.mail("c-flight", "Your trip to Lisbon: booking OR7Q2K", account: "Personal mail", from: orbit, unread: 0, [
            (orbit, 7000, "Thanks for booking with Orbit Air.\n\nBooking code: OR7Q2K\nDeparture: May 14, 07:05\nArrival: May 14, 10:20\n\nOnline check-in opens 24 hours before departure."),
        ])

        // 14. Work mail.
        let nadia = Person(name: "Nadia Haddad", handle: "nadia@northwind.example")
        b.mail("c-review", "Notes from the design review", account: "Work mail", from: nadia, unread: 0, [
            (nadia, 1700, "Hi all,\n\nNotes from today's review:\n\n1. Keep the composer at the bottom on every screen.\n2. Drafts need the origin visible without opening them.\n3. Dark mode contrast pass before the beta.\n\nNadia"),
        ])

        // Filler chats so the inbox needs more than one page.
        let filler: [(String, Source, String, String, Int)] = [
            ("Theo Park", .signal, "Beeper", "See you at the market", 9500),
            ("Book club", .whatsApp, "WhatsApp", "Next pick: something short please", 10_200),
            ("Grandpa Joe", .iMessage, "iMessage", "Call me when you land", 11_000),
            ("#releases", .slack, "Northwind Studio", "v2.3 is tagged", 12_500),
            ("Wren Castillo", .telegram, "Telegram", "Sent you the recipe", 13_100),
            ("Hiking group", .googleChat, "Lumen Works", "Trail is closed this weekend", 14_400),
            ("Iris Novak", .teams, "Northwind (Teams)", "Thanks, approved", 15_000),
            ("Dev Patel", .iMessage, "iMessage", "Ha, true", 16_800),
        ]
        for (i, f) in filler.enumerated() {
            let p = Person(name: f.0, handle: "demo-\(i)")
            b.chat("c-f\(i)", f.1, f.0, account: f.2, people: [p], unread: 0, [(p, f.4, f.3)])
        }

        // Archived and muted.
        let quill = Person(name: "Quill & Ink Newsletter", handle: "hello@quillink.example")
        b.mail("c-news", "This week: ten notebooks we love", account: "Personal mail", from: quill, unread: 0, [
            (quill, 20_000, "Ten notebooks our readers love, and one we don't."),
        ], archived: true)
        let parents = Person(name: "School parents", handle: "group-school")
        b.chat("c-school", .whatsApp, "School parents", account: "WhatsApp", people: [parents, maya], unread: 0, [
            (parents, 21_000, "Reminder: field trip forms due Friday"),
        ], archived: true)
        b.setMuted("c-f3")

        // Drafts waiting for approval.
        b.drafts = [
            Draft(id: "d-maya", conversationID: "c-maya", conversationTitle: "Maya Okafor", source: .iMessage, kind: .chat,
                  accountLabel: "iMessage", origin: .assistant, createdAt: now.addingTimeInterval(-6 * 60),
                  body: "7:45 is fine! I'll bring the book 📚"),
            Draft(id: "d-lease", conversationID: "c-lease", conversationTitle: "Lease renewal for unit 4B", source: .mail, kind: .email,
                  accountLabel: "Personal mail", origin: .claudeCode, createdAt: now.addingTimeInterval(-50 * 60),
                  body: "Hi Juniper,\n\nThanks for confirming the repair date. I'd like to renew for 12 months at the current rate. Please send the papers when they are ready.\n\nBest regards",
                  subject: "Re: Lease renewal for unit 4B", to: ["juniper@ashgroveproperties.example"]),
            Draft(id: "d-crit", conversationID: "c-crit", conversationTitle: "#design-crit", source: .slack, kind: .chat,
                  accountLabel: "Northwind Studio", origin: .autoDraft, createdAt: now.addingTimeInterval(-3 * 3600),
                  body: "Checked the empty state in dark mode: the secondary text is too light. I'll suggest a darker gray in the file."),
        ]

        return Snapshot(conversations: b.conversations, messages: b.messages, drafts: b.drafts)
    }

    private struct Builder {
        let now: Date
        var conversations: [Conversation] = []
        var messages: [String: [Message]] = [:]
        var drafts: [Draft] = []

        init(now: Date) { self.now = now }

        private func date(_ minutesAgo: Int) -> Date { now.addingTimeInterval(-Double(minutesAgo) * 60) }

        mutating func chat(_ id: String, _ source: Source, _ title: String, account: String, people: [Person], unread: Int,
                           _ lines: [(Person, Int, String)], archived: Bool = false) {
            let msgs = lines.enumerated().map { i, l in
                Message(id: "\(id)-m\(i)", conversationID: id, sender: l.0, isFromMe: l.0 == DemoData.me,
                        sentAt: date(l.1), body: l.2)
            }
            add(id, source, .chat, title, account, people, unread, msgs, archived)
        }

        mutating func mail(_ id: String, _ subject: String, account: String, from: Person, unread: Int,
                           _ lines: [(Person, Int, String)], archived: Bool = false) {
            let msgs = lines.enumerated().map { i, l in
                let mine = l.0 == DemoData.me
                return Message(id: "\(id)-m\(i)", conversationID: id, sender: mine ? Person(name: "You", handle: "you@example.com") : l.0,
                               isFromMe: mine, sentAt: date(l.1), body: l.2,
                               subject: i == 0 ? subject : "Re: \(subject)",
                               to: [mine ? from.handle : "you@example.com"])
            }
            add(id, .mail, .email, subject, account, [from], unread, msgs, archived)
        }

        private mutating func add(_ id: String, _ source: Source, _ kind: ConversationKind, _ title: String, _ account: String,
                                  _ people: [Person], _ unread: Int, _ msgs: [Message], _ archived: Bool) {
            let last = msgs.last
            conversations.append(Conversation(
                id: id, source: source, kind: kind, title: title, accountLabel: account, participants: people,
                snippet: DemoData.snippet(for: last, kind: kind, isGroup: people.count > 1), lastActivity: last?.sentAt ?? now,
                unreadCount: unread, isMuted: false, isArchived: archived))
            messages[id] = msgs
        }

        mutating func setMuted(_ id: String) {
            if let i = conversations.firstIndex(where: { $0.id == id }) { conversations[i].isMuted = true }
        }
    }

    /// The one-line preview the inbox shows for a message.
    static func snippet(for message: Message?, kind: ConversationKind, isGroup: Bool = false) -> String {
        guard let m = message else { return "" }
        let flat = m.body.split(whereSeparator: \.isNewline).map { $0.trimmingCharacters(in: .whitespaces) }
            .filter { !$0.isEmpty }.joined(separator: " ")
        if m.isFromMe { return "You: \(flat)" }
        if kind == .chat, isGroup, let first = m.sender.name.split(separator: " ").first {
            return "\(first): \(flat)"
        }
        return flat
    }
}
