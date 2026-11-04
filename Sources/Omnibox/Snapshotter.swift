import AppKit
import SwiftUI
import OmniboxKit

@MainActor
enum Snapshotter {
    enum Screen { case assistantEmpty, assistant, chat, mail, calendar }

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
        HStack(spacing: 0) {
            SidebarView(model: model).frame(width: 250)
            Rectangle().fill(Theme.divider).frame(width: 1)
            switch screen {
            case .assistantEmpty, .assistant:
                AssistantView(model: model, assistant: model.assistant)
            case .calendar:
                CalendarView(model: model)
            case .chat, .mail:
                ConversationListView(model: model).frame(width: 400)
                Rectangle().fill(Theme.divider).frame(width: 1)
                ThreadView(model: model)
            }
        }
        .background(Theme.page)
    }
}
