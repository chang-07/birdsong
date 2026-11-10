import SwiftUI
import OmniboxKit

struct PaletteEntry: Identifiable {
    let id: String
    let title: String
    var subtitle: String?
    let icon: String
    var shortcut: String?
    var section: String
    let run: () -> Void
}

struct CommandPalette: View {
    @Bindable var model: AppModel
    var initialQuery = ""
    @State private var query = ""
    @State private var index = 0
    @State private var keyboardMove = false
    @FocusState private var focused: Bool

    private var z: CGFloat { Zoom.shared.factor }

    private var actions: [PaletteEntry] {
        var out: [PaletteEntry] = [
            PaletteEntry(id: "new", title: "New ask", icon: "square.and.pencil", shortcut: KeyBindings.shared.hint(.newAsk), section: "Actions") {
                model.assistant.reset(); model.mode = .assistant
            },
            PaletteEntry(id: "inbox", title: "Go to Inbox", icon: "tray", shortcut: KeyBindings.shared.hint(.inbox), section: "Actions") { model.goTo(.inbox) },
            PaletteEntry(id: "chats", title: "Go to Chats", icon: "bubble.left.and.bubble.right", section: "Actions") { model.goTo(.chats) },
            PaletteEntry(id: "mail", title: "Go to Mail", icon: "envelope", section: "Actions") { model.goTo(.mail) },
            PaletteEntry(id: "cal", title: "Go to Calendar", icon: "calendar", shortcut: KeyBindings.shared.hint(.calendar), section: "Actions") {
                model.mode = .calendar; model.loadCalendar()
            },
            PaletteEntry(id: "drafts", title: "Drafts to approve", subtitle: model.pendingOutboxCount > 0 ? "\(model.pendingOutboxCount) waiting" : nil,
                         icon: "doc.badge.ellipsis", shortcut: KeyBindings.shared.hint(.approvals), section: "Actions") {
                model.loadOutbox(); model.showingOutbox = true
            },
            PaletteEntry(id: "search", title: "Search messages", icon: "magnifyingglass", shortcut: KeyBindings.shared.hint(.search), section: "Actions") {
                model.mode = .inbox; model.focusSearchToken += 1
            },
            PaletteEntry(id: "accounts", title: "Accounts", icon: "person.crop.circle", shortcut: KeyBindings.shared.hint(.accounts), section: "Actions") { model.showingAccounts = true },
            PaletteEntry(id: "connect", title: "Connect an account", subtitle: "Email, Beeper, iMessage", icon: "link", section: "Actions") {
                model.showingOnboarding = true
            },
            PaletteEntry(id: "zin", title: "Zoom in", icon: "plus.magnifyingglass", shortcut: KeyBindings.shared.hint(.zoomIn), section: "Actions") { Zoom.shared.zoomIn() },
            PaletteEntry(id: "zout", title: "Zoom out", icon: "minus.magnifyingglass", shortcut: KeyBindings.shared.hint(.zoomOut), section: "Actions") { Zoom.shared.zoomOut() },
            PaletteEntry(id: "keys", title: "Keyboard shortcuts", icon: "keyboard", shortcut: KeyBindings.shared.hint(.shortcuts), section: "Actions") { model.showingShortcuts = true },
        ]
        if model.mode == .inbox, let c = model.selectedConversation {
            let name = SourceInfo.of(title: c.title, kind: c.kind, accountLabel: "", accountColor: "#999").title
            out.insert(contentsOf: [
                PaletteEntry(id: "sum", title: "Summarize \(name)", icon: "text.alignleft", shortcut: KeyBindings.shared.hint(.summarize), section: "This conversation") {
                    model.summarizeInline(c)
                },
                PaletteEntry(id: "read", title: c.unreadCount > 0 ? "Mark as read" : "Mark as unread", icon: "checkmark", shortcut: KeyBindings.shared.hint(.toggleRead),
                             section: "This conversation") { model.toggleRead() },
                PaletteEntry(id: "arch", title: c.archived ? "Move to Inbox" : "Archive", icon: "archivebox", shortcut: KeyBindings.shared.hint(.archive),
                             section: "This conversation") { model.toggleArchived() },
                PaletteEntry(id: "mute", title: c.muted ? "Unmute" : "Mute", icon: "bell.slash", shortcut: KeyBindings.shared.hint(.mute),
                             section: "This conversation") { model.toggleMuted() },
            ], at: 0)
            if c.kind != .email {
                out.insert(PaletteEntry(id: "suggest", title: "Suggest a reply", subtitle: "Drafts only, you approve before anything sends",
                                        icon: "sparkles", shortcut: KeyBindings.shared.hint(.suggestReply), section: "This conversation") {
                    model.suggestReply(for: c)
                }, at: 1)
            }
        }
        return out
    }

    var results: [PaletteEntry] { results(for: query) }

    func results(for query: String) -> [PaletteEntry] {
        let q = query.trimmingCharacters(in: .whitespaces)
        guard !q.isEmpty else { return Array(actions.prefix(12)) }
        var scored: [(Int, PaletteEntry)] = actions.compactMap { a in FuzzyMatch.score(q, a.title).map { ($0 + 5, a) } }
        for item in model.allItems {
            let info = SourceInfo.of(item)
            guard let score = FuzzyMatch.score(q, info.title) else { continue }
            scored.append((score, PaletteEntry(id: "c-\(item.id)", title: info.title,
                                               subtitle: item.conversation.kind == .email ? item.accountLabel : info.name,
                                               icon: item.conversation.kind == .email ? "envelope" : "bubble.left",
                                               section: "Conversations") { model.select(item.id) }))
        }
        var out = scored.sorted { $0.0 > $1.0 }.prefix(12).map(\.1)
        out.append(PaletteEntry(id: "ask", title: "Ask Birdsong: \(q)", icon: "sparkle", shortcut: "↵", section: "Assistant") {
            model.ask(q)
        })
        return out
    }

    var body: some View {
        let list = results
        VStack(spacing: 0) {
            HStack(spacing: 10) {
                Image(systemName: "sparkle.magnifyingglass").font(.ui(size: 15)).foregroundStyle(Theme.ai)
                TextField("Type a command, a person, or a question…", text: $query)
                    .textFieldStyle(.plain)
                    .font(.ui(size: 16))
                    .focused($focused)
                    .onSubmit { run(list) }
                    .onKeyPress(.downArrow) { keyboardMove = true; index = min(index + 1, list.count - 1); return .handled }
                    .onKeyPress(.upArrow) { keyboardMove = true; index = max(index - 1, 0); return .handled }
                    .onKeyPress(.escape) { model.showingPalette = false; return .handled }
                KeyHint(text: "esc")
            }
            .padding(.horizontal, 16)
            .frame(height: 54 * z)
            Rectangle().fill(Theme.divider).frame(height: 1)
            ScrollViewReader { proxy in
                ScrollView {
                    VStack(alignment: .leading, spacing: 1) {
                        ForEach(Array(list.enumerated()), id: \.element.id) { i, entry in
                            if i == 0 || list[i - 1].section != entry.section {
                                Text(entry.section)
                                    .font(.ui(size: 11, weight: .medium))
                                    .foregroundStyle(Theme.textQuaternary)
                                    .padding(.horizontal, 12)
                                    .padding(.top, i == 0 ? 8 : 14)
                                    .padding(.bottom, 4)
                            }
                            row(entry, selected: i == min(index, list.count - 1))
                                .id(entry.id)
                                .onHover { if $0, index != i { keyboardMove = false; index = i } }
                                .onTapGesture { run(list, at: i) }
                        }
                    }
                    .padding(6)
                }
                .frame(maxHeight: 380 * z)
                .onChange(of: index) { _, i in
                    guard keyboardMove, list.indices.contains(i) else { return }
                    keyboardMove = false
                    let id = list[i].id
                    Task { @MainActor in proxy.scrollTo(id) }
                }
            }
            Rectangle().fill(Theme.divider).frame(height: 1)
            HStack(spacing: 14) {
                QuillMark(size: 13 * z).foregroundStyle(Theme.textTertiary)
                Text("Birdsong").font(.ui(size: 11.5)).foregroundStyle(Theme.textTertiary)
                Spacer()
                hint("↑↓", "move")
                hint("↵", "open")
                hint("esc", "close")
            }
            .padding(.horizontal, 14)
            .frame(height: 36 * z)
        }
        .frame(width: 600 * z)
        .background(RoundedRectangle(cornerRadius: 14, style: .continuous).fill(.regularMaterial))
        .background(RoundedRectangle(cornerRadius: 14, style: .continuous).fill(Theme.raised.opacity(0.85)))
        .overlay(RoundedRectangle(cornerRadius: 14, style: .continuous).strokeBorder(Theme.inputBorder))
        .shadow(color: .black.opacity(0.5), radius: 40, y: 24)
        .onAppear { focused = true; index = 0; if query.isEmpty { query = initialQuery } }
        .onChange(of: query) { _, _ in index = 0 }
    }

    private func row(_ entry: PaletteEntry, selected: Bool) -> some View {
        HStack(spacing: 11) {
            Image(systemName: entry.icon)
                .font(.ui(size: 12.5))
                .frame(width: 24 * z, height: 24 * z)
                .foregroundStyle(entry.section == "Assistant" ? Theme.ai : Theme.textSecondary)
                .background(RoundedRectangle(cornerRadius: 6, style: .continuous).fill(Theme.field))
                .overlay(RoundedRectangle(cornerRadius: 6, style: .continuous).strokeBorder(Theme.divider))
            Text(entry.title).font(.ui(size: 13.5)).foregroundStyle(selected ? Theme.textPrimary : Theme.textSecondary).lineLimit(1)
            if let sub = entry.subtitle {
                Text(sub).font(.ui(size: 12)).foregroundStyle(Theme.textQuaternary).lineLimit(1)
            }
            Spacer(minLength: 8)
            if let s = entry.shortcut { KeyHint(text: s).opacity(selected ? 1 : 0.6) }
        }
        .padding(.horizontal, 10)
        .frame(height: 38 * z)
        .background(RoundedRectangle(cornerRadius: 8, style: .continuous).fill(selected ? Theme.selected : .clear))
        .contentShape(Rectangle())
        .animation(.easeOut(duration: 0.1), value: selected)
    }

    private func hint(_ key: String, _ label: String) -> some View {
        HStack(spacing: 5) {
            KeyHint(text: key)
            Text(label).font(.ui(size: 11)).foregroundStyle(Theme.textQuaternary)
        }
    }

    private func run(_ list: [PaletteEntry], at i: Int? = nil) {
        let i = i ?? index
        guard list.indices.contains(i) else { return }
        model.showingPalette = false
        list[i].run()
    }
}

struct ShortcutsView: View {
    @Environment(\.dismiss) private var dismiss
    var scrolls = true
    @State private var recording: ShortcutAction?
    @State private var monitor: Any?
    private var keys: KeyBindings { KeyBindings.shared }

    private let fixed: [(String, [(String, String)])] = [
        ("Message box", [("↵", "Send"), ("⌥↵", "New line"), (":name", "Emoji, ↑↓ then ⇥ or ↵"), ("⇥", "Accept suggested reply"),
                         ("esc", "Dismiss suggestion"), ("/", "Ask Birdsong about this chat")]),
        ("Drafts", [("→", "Send the top draft"), ("←", "Discard"), ("E", "Edit"), ("↓", "Skip")]),
    ]

    private var groups: [(String, [ShortcutAction])] {
        ["General", "Navigate", "Conversation", "View"].map { g in (g, ShortcutAction.allCases.filter { $0.group == g }) }
    }

    var body: some View {
        VStack(alignment: .leading, spacing: 0) {
            HStack {
                Text("Keyboard shortcuts").font(.ui(size: 15, weight: .semibold))
                Text("Click a shortcut to change it").font(.ui(size: 12)).foregroundStyle(Theme.textQuaternary)
                Spacer()
                if !keys.overrides.isEmpty {
                    Button("Reset all") { keys.resetAll() }.buttonStyle(GhostButtonStyle())
                }
                Button("Done") { stopRecording(); dismiss() }.buttonStyle(GhostButtonStyle())
            }
            .padding(.horizontal, 22)
            .padding(.top, 18)
            .padding(.bottom, 6)
            if scrolls {
                ScrollView { grid }
            } else {
                grid
                Spacer(minLength: 0)
            }
        }
        .frame(width: 680, height: 560)
        .background(Theme.page)
        .onDisappear { stopRecording() }
    }

    private var grid: some View {
        HStack(alignment: .top, spacing: 28) {
            VStack(alignment: .leading, spacing: 22) {
                ForEach(groups.prefix(2), id: \.0) { group in
                    section(group.0) { ForEach(group.1) { action in row(action) } }
                }
            }
            VStack(alignment: .leading, spacing: 22) {
                ForEach(groups.suffix(2), id: \.0) { group in
                    section(group.0) { ForEach(group.1) { action in row(action) } }
                }
                ForEach(fixed, id: \.0) { group in
                    section(group.0) {
                        ForEach(group.1, id: \.0) { key, label in
                            HStack {
                                Text(label).font(.ui(size: 13)).foregroundStyle(Theme.textSecondary)
                                Spacer(minLength: 8)
                                KeyHint(text: key)
                            }
                        }
                    }
                }
            }
        }
        .padding(22)
    }

    private func section<C: View>(_ title: String, @ViewBuilder _ content: () -> C) -> some View {
        VStack(alignment: .leading, spacing: 8) {
            Text(title).font(.ui(size: 11, weight: .medium)).foregroundStyle(Theme.textQuaternary)
            content()
        }
    }

    private func row(_ action: ShortcutAction) -> some View {
        HStack(spacing: 6) {
            Text(action.title).font(.ui(size: 13)).foregroundStyle(Theme.textSecondary).lineLimit(1)
            Spacer(minLength: 8)
            if keys.isCustom(action) && recording != action {
                Button { keys.reset(action) } label: {
                    Image(systemName: "arrow.uturn.backward").font(.ui(size: 10, weight: .semibold))
                }
                .buttonStyle(.plain)
                .foregroundStyle(Theme.textTertiary)
                .help("Reset to \(action.defaultBinding?.display ?? "none")")
            }
            Button { recording == action ? stopRecording() : startRecording(action) } label: {
                Group {
                    if recording == action {
                        Text("Type shortcut…").foregroundStyle(Theme.textPrimary)
                    } else if let hint = keys.hint(action) {
                        Text(hint).foregroundStyle(Theme.textTertiary)
                    } else {
                        Text("None").foregroundStyle(Theme.textQuaternary)
                    }
                }
                .font(.system(size: 10.5 * Zoom.shared.factor, weight: .medium, design: .monospaced))
                .padding(.horizontal, 6)
                .frame(minWidth: 44, minHeight: 19 * Zoom.shared.factor)
                .background(RoundedRectangle(cornerRadius: 4, style: .continuous).fill(recording == action ? Theme.selected : Theme.sidebar))
                .overlay(RoundedRectangle(cornerRadius: 4, style: .continuous)
                    .strokeBorder(recording == action ? Theme.textTertiary : Theme.inputBorder))
            }
            .buttonStyle(.plain)
        }
    }

    private func startRecording(_ action: ShortcutAction) {
        stopRecording()
        recording = action
        monitor = NSEvent.addLocalMonitorForEvents(matching: .keyDown) { event in
            guard let target = recording else { return event }
            if event.keyCode == 53 { stopRecording(); return nil }
            if event.keyCode == 51 && event.modifierFlags.intersection([.command, .shift, .option, .control]).isEmpty {
                keys.set(nil, for: target)
                stopRecording()
                return nil
            }
            guard let binding = KeyBinding(event: event) else { NSSound.beep(); return nil }
            keys.set(binding, for: target)
            stopRecording()
            return nil
        }
    }

    private func stopRecording() {
        if let monitor { NSEvent.removeMonitor(monitor) }
        monitor = nil
        recording = nil
    }
}
