import AppKit
import SwiftUI
import OmniboxKit

@MainActor
enum Snapshotter {
    enum Screen { case assistantEmpty, assistant, chat, mail, calendar, emoji, palette, drafts, shortcuts, welcome, connect, finish }

    static func run(model: AppModel, directory: URL) async {
        try? FileManager.default.createDirectory(at: directory, withIntermediateDirectories: true)
        for _ in 0..<40 where model.items.count < 3 {
            try? await Task.sleep(for: .milliseconds(250))
        }
        if let engine = model.engine, let chat = model.items.first(where: { $0.conversation.kind != .email }),
           (try? await engine.outbox.all())?.isEmpty ?? true {
            _ = try? await engine.outbox.draft(
                accountID: chat.conversation.accountID, conversationID: chat.id,
                conversationExternalID: chat.conversation.externalID,
                conversationTitle: chat.conversation.title, network: "iMessage",
                body: "Thursday works. 3pm at the usual place?")
        }
        model.loadOutbox()
        try? await Task.sleep(for: .milliseconds(500))
        await E2E.run(model: model, report: directory.appendingPathComponent("e2e.txt"))
        for dark in [true, false] {
            let suffix = dark ? "dark" : "light"
            NSApp.appearance = NSAppearance(named: dark ? .darkAqua : .aqua)
            model.mode = .assistant
            model.assistant.reset()
            render(model, .assistantEmpty, dark, directory.appendingPathComponent("1-assistant-empty-\(suffix).png"))
            model.assistant.seedPreview()
            render(model, .assistant, dark, directory.appendingPathComponent("2-assistant-\(suffix).png"))
            model.mode = .calendar
            model.loadCalendar()
            render(model, .calendar, dark, directory.appendingPathComponent("5-calendar-\(suffix).png"))
            if let chat = model.items.first(where: { $0.conversation.kind != .email }) {
                model.select(chat.id)
                render(model, .chat, dark, directory.appendingPathComponent("3-chat-\(suffix).png"))
            }
            if let mail = model.items.first(where: { $0.conversation.kind == .email }) {
                model.select(mail.id)
                render(model, .mail, dark, directory.appendingPathComponent("4-mail-\(suffix).png"))
            }
            if let chat = model.items.first(where: { $0.conversation.kind != .email }) {
                model.select(chat.id)
                model.composerDrafts[chat.id] = "that was so sad :sob"
                render(model, .emoji, dark, directory.appendingPathComponent("6-emoji-\(suffix).png"))
                model.composerDrafts[chat.id] = nil
            }
            render(model, .palette, dark, directory.appendingPathComponent("7-palette-\(suffix).png"))
            render(model, .drafts, dark, directory.appendingPathComponent("8-drafts-\(suffix).png"))
            render(model, .welcome, dark, directory.appendingPathComponent("a-welcome-\(suffix).png"))
            render(model, .connect, dark, directory.appendingPathComponent("b-connect-\(suffix).png"))
            render(model, .finish, dark, directory.appendingPathComponent("c-finish-\(suffix).png"))
            render(model, .shortcuts, dark, directory.appendingPathComponent("9-shortcuts-\(suffix).png"))
        }
        NSApp.terminate(nil)
    }

    static func render(_ model: AppModel, _ screen: Screen, _ dark: Bool, _ url: URL) {
        let root = SnapshotRoot(model: model, screen: screen)
            .frame(width: 1440, height: 900)
            .environment(\.staticScroll, true)
            .environment(\.colorScheme, dark ? .dark : .light)
        let renderer = ImageRenderer(content: root)
        renderer.scale = 2
        guard let image = renderer.cgImage else { return }
        try? NSBitmapImageRep(cgImage: image).representation(using: .png, properties: [:])?.write(to: url)
    }
}

private struct SnapshotRoot: View {
    let model: AppModel
    let screen: Snapshotter.Screen

    var body: some View {
        switch screen {
        case .welcome: OnboardingView(model: model, initialStep: 0)
        case .connect: OnboardingView(model: model, initialStep: 1)
        case .finish: OnboardingView(model: model, initialStep: 2)
        default: main
        }
    }

    private var main: some View {
        HStack(spacing: 0) {
            SidebarView(model: model).frame(width: 250)
            Rectangle().fill(Theme.divider).frame(width: 1)
            switch screen {
            case .assistantEmpty, .assistant:
                AssistantView(model: model, assistant: model.assistant)
            case .calendar:
                CalendarView(model: model)
            case .chat, .mail, .emoji:
                ConversationListView(model: model).frame(width: 400)
                Rectangle().fill(Theme.divider).frame(width: 1)
                ThreadView(model: model)
            case .palette:
                ConversationListView(model: model).frame(width: 400)
                Rectangle().fill(Theme.divider).frame(width: 1)
                ThreadView(model: model)
                    .overlay(alignment: .top) {
                        CommandPalette(model: model, initialQuery: "").padding(.top, 90).offset(x: -200)
                    }
            case .drafts:
                OutboxView(model: model).frame(width: 560, height: 560).frame(maxWidth: .infinity, maxHeight: .infinity)
            case .shortcuts:
                ShortcutsView(scrolls: false).frame(maxWidth: .infinity, maxHeight: .infinity)
            default:
                EmptyView()
            }
        }
        .background(Theme.page)
    }
}

@MainActor
enum E2E {
    static func run(model: AppModel, report: URL) async {
        var lines: [String] = []
        func check(_ name: String, _ ok: Bool, _ detail: String = "") {
            lines.append("\(ok ? "PASS" : "FAIL")  \(name)\(detail.isEmpty ? "" : "  (\(detail))")")
        }

        let sob = EmojiSearch.matches("sob").first?.emoji
        check("typing :sob suggests 😭 first", sob == "😭", sob ?? "none")
        check(":fire: expands to 🔥", EmojiSearch.expandClosedShortcode("this is :fire:") == "this is 🔥")
        check("times like 10:30 don't open the emoji popup", EmojiSearch.activeToken(in: "at 10:30") == nil)

        let chats = model.allItems.filter { $0.conversation.kind != .email }
        if chats.count >= 2 {
            let a = chats[0].id, b = chats[1].id
            model.select(a); model.composerDrafts[a] = "half-typed reply"
            model.select(b)
            model.select(a)
            check("a half-typed reply survives switching chats", model.composerDrafts[a] == "half-typed reply")
            model.composerDrafts[a] = nil
        } else {
            check("a half-typed reply survives switching chats", false, "demo has < 2 chats")
        }

        model.goTo(.inbox)
        try? await Task.sleep(for: .milliseconds(300))
        if model.items.count >= 2 {
            model.select(model.items[0].id)
            model.selectAdjacent(1)
            check("⇧⌘] moves to the next chat", model.selectedConversationID == model.items[1].id)
            model.selectAdjacent(-1)
            check("⇧⌘[ moves back", model.selectedConversationID == model.items[0].id)
        }

        model.mode = .inbox
        model.cycleSection(-1)
        check("⌥↑ from Inbox goes to New ask", model.mode == .assistant && model.assistant.turns.isEmpty)
        model.cycleSection(1)
        model.cycleSection(1)
        check("⌥↓ twice reaches Drafts to approve", model.showingOutbox)
        model.cycleSection(1)
        check("⌥↓ again closes Drafts and opens Calendar", !model.showingOutbox && model.mode == .calendar)
        model.mode = .inbox

        let next = ShortcutAction.nextChat.defaultBinding
        check("next chat defaults to ⇧⌘] and maps to ⌘}", next?.display == "⇧⌘]"
              && next?.keyboardShortcut.key == KeyEquivalent("}") && next?.keyboardShortcut.modifiers == .command)

        model.goTo(.mail)
        try? await Task.sleep(for: .milliseconds(300))
        check("Mail tab shows only mail", !model.items.isEmpty && model.items.allSatisfy { $0.conversation.kind == .email },
              "\(model.items.count) items")
        model.goTo(.chats)
        try? await Task.sleep(for: .milliseconds(300))
        check("Chats tab shows only chats", !model.items.isEmpty && model.items.allSatisfy { $0.conversation.kind != .email },
              "\(model.items.count) items")
        model.goTo(.inbox)
        try? await Task.sleep(for: .milliseconds(300))

        if let first = chats.first {
            let title = SourceInfo.of(first).title
            let query = String(title.prefix(4))
            let hits = CommandPalette(model: model).results(for: query)
            check("⌘K finds a conversation by name", hits.contains { $0.id == "c-\(first.id)" }, "query \"\(query)\"")
        }
        let inboxHit = CommandPalette(model: model).results(for: "inb").first?.id
        check("⌘K ranks Go to Inbox for \"inb\"", inboxHit == "inbox", inboxHit ?? "none")

        if let engine = model.engine, let item = (try? await engine.outbox.all())?.first(where: { $0.status == .pending }) {
            try? await engine.outbox.edit(id: item.id, body: "Edited in the e2e run")
            let after = try? await engine.outbox.all().first { $0.id == item.id }
            check("editing a draft keeps it pending and changes the text",
                  after?.status == .pending && after?.body == "Edited in the e2e run")
            try? await engine.outbox.edit(id: item.id, body: item.body)
        } else {
            check("editing a draft keeps it pending and changes the text", false, "no pending demo draft")
        }
        model.loadOutbox()
        try? await Task.sleep(for: .milliseconds(300))

        let passed = lines.filter { $0.hasPrefix("PASS") }.count
        lines.append("\n\(passed)/\(lines.count) passed")
        try? lines.joined(separator: "\n").write(to: report, atomically: true, encoding: .utf8)
    }
}
