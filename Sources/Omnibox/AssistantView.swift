import SwiftUI
import OmniboxKit

struct AssistantView: View {
    @Bindable var model: AppModel
    @Bindable var assistant: AssistantModel
    @State private var draft = ""
    @FocusState private var focused: Bool

    private let suggestions: [(icon: String, text: String)] = [
        ("clock", "Who is waiting on me?"),
        ("message", "Catch me up on iMessage"),
        ("envelope", "Summarize mail from today"),
        ("paperclip", "Find a file someone sent"),
        ("calendar", "What's on my calendar this week?"),
    ]

    private var pending: [OutboxItem] { model.outboxItems.filter { $0.status == .pending } }

    var body: some View {
        Group {
            if assistant.turns.isEmpty {
                home
            } else {
                conversation
            }
        }
        .frame(maxWidth: .infinity, maxHeight: .infinity)
        .background(Theme.page)
        .onAppear {
            focused = true
            assistant.onTurnFinished = { [weak model] in model?.loadOutbox(); model?.applyReadRequests() }
            assistant.onToolResult = { [weak model] in model?.applyReadRequests() }
            model.loadOutbox()
        }
    }

    // MARK: - Home

    private var home: some View {
        let z = Zoom.shared.factor
        return VStack(spacing: 0) {
            Spacer(minLength: 0)
            VStack(spacing: 8 * z) {
                QuillMark(size: 26 * z)
                    .foregroundStyle(Theme.textPrimary)
                    .padding(.bottom, 6 * z)
                Text(greeting)
                    .font(.ui(size: 30, weight: .semibold))
                    .tracking(-1)
                    .foregroundStyle(Theme.textPrimary)
                Text(homeSubtitle)
                    .font(.ui(size: 13.5))
                    .monospacedDigit()
                    .foregroundStyle(Theme.textSecondary.opacity(0.85))
            }
            .padding(.bottom, 24 * z)
            HomeAskBox(text: $draft, focused: $focused, running: assistant.isRunning, scopes: $assistant.scopes,
                       onSubmit: submit, onStop: assistant.stop)
                .frame(maxWidth: 720)
            WrapLayout(spacing: 8) {
                ForEach(suggestions, id: \.text) { s in
                    HomeChip(icon: s.icon, text: s.text) { assistant.send(s.text) }
                }
            }
            .frame(maxWidth: 720)
            .padding(.top, 16 * z)
            Spacer(minLength: 0)
            Spacer(minLength: 0)
        }
        .padding(.horizontal, 48)
        .frame(maxWidth: .infinity, maxHeight: .infinity)
        .background(MoonriseBackground(energy: assistant.isRunning ? 1 : (focused && !draft.isEmpty ? 0.5 : 0)))
    }

    private var greeting: String {
        let hour = Calendar.current.component(.hour, from: Date())
        let part = hour < 12 ? "morning" : (hour < 18 ? "afternoon" : "evening")
        let name = model.configuration.accounts.compactMap(\.displayName).first?
            .split(separator: " ").last.map(String.init) ?? ""
        return name.isEmpty ? "Good \(part)" : "Good \(part), \(name)"
    }

    private var homeSubtitle: String {
        var parts: [String] = []
        if !pending.isEmpty { parts.append("\(pending.count) \(pending.count == 1 ? "draft" : "drafts") waiting") }
        let unread = model.items.filter { $0.conversation.unreadCount > 0 }
        if unread.isEmpty {
            parts.append("All caught up")
        } else {
            let apps = Set(unread.map { SourceInfo.network(of: $0) }).count
            parts.append("\(model.counts.unread) unread across \(apps) \(apps == 1 ? "app" : "apps")")
        }
        return parts.joined(separator: " · ")
    }

    // MARK: - Conversation

    private var conversation: some View {
        VStack(spacing: 0) {
            ScrollViewReader { proxy in
                OmniScroll {
                    VStack(alignment: .leading, spacing: 18 * Zoom.shared.factor) {
                        ForEach(assistant.turns) { turn in
                            TurnView(turn: turn,
                                     running: assistant.isRunning && turn.id == assistant.turns.last?.id,
                                     onRetry: retry)
                                .id(turn.id)
                        }
                        if !pending.isEmpty {
                            VStack(spacing: 10) {
                                ForEach(pending) { DraftCard(item: $0, model: model) }
                            }
                            .id("pending")
                        }
                    }
                    .frame(maxWidth: 780, alignment: .leading)
                    .padding(.horizontal, 24)
                    .padding(.top, 30)
                    .padding(.bottom, 20)
                    .frame(maxWidth: .infinity)
                }
                .scrollContentBackground(.hidden)
                .defaultScrollAnchor(.bottom)
                .onChange(of: assistant.turns.last?.text) { _, _ in
                    guard let id = assistant.turns.last?.id else { return }
                    Task { @MainActor in proxy.scrollTo(id, anchor: .bottom) }
                }
                .onChange(of: pending.count) { _, n in
                    guard n > 0 else { return }
                    Task { @MainActor in withAnimation { proxy.scrollTo("pending", anchor: .bottom) } }
                }
            }
            BotComposer(text: $draft, focused: $focused, placeholder: "Ask a follow-up",
                        large: false, running: assistant.isRunning, scopes: $assistant.scopes,
                        extra: pending.count > 1 ? ("Send all \(pending.count)", { pending.forEach { model.approveOutbox($0.id) } }) : nil,
                        onSubmit: submit, onStop: assistant.stop)
                .frame(maxWidth: 780)
                .padding(.horizontal, 24)
                .padding(.bottom, 22)
                .padding(.top, 8)
                .frame(maxWidth: .infinity)
        }
    }

    private func submit() {
        let text = draft
        guard !text.trimmingCharacters(in: .whitespacesAndNewlines).isEmpty, !assistant.isRunning else { return }
        draft = ""
        assistant.send(text)
    }

    private func retry() {
        guard !assistant.isRunning, let last = assistant.turns.last(where: { $0.role == .user }) else { return }
        assistant.send(last.text)
    }
}

// MARK: - Composer

struct BotComposer: View {
    @Binding var text: String
    var focused: FocusState<Bool>.Binding
    let placeholder: String
    let large: Bool
    let running: Bool
    @Binding var scopes: Set<AssistantScope>
    let extra: (String, () -> Void)?
    let onSubmit: () -> Void
    let onStop: () -> Void

    private var z: CGFloat { Zoom.shared.factor }
    private var canSend: Bool { !text.trimmingCharacters(in: .whitespacesAndNewlines).isEmpty }

    var body: some View {
        VStack(alignment: .leading, spacing: 14 * z) {
            if large { field }
            HStack(spacing: 8) {
                if !large { field }
                if large {
                    ForEach(AssistantScope.allCases, id: \.self) { scope in
                        let on = scopes.contains(scope)
                        Button(scope.rawValue) {
                            if on { scopes.remove(scope) } else { scopes.insert(scope) }
                        }
                        .buttonStyle(PillStyle(filled: on))
                    }
                    Spacer()
                }
                if let extra {
                    Button(extra.0, action: extra.1).buttonStyle(PillStyle(filled: true))
                }
                if running {
                    Button(action: onStop) {
                        Image(systemName: "stop.fill").font(.ui(size: 12))
                            .frame(width: 38 * z, height: 38 * z)
                            .foregroundStyle(Theme.textPrimary)
                            .background(Circle().fill(Theme.selected))
                    }
                    .buttonStyle(.plain)
                    .help("Stop")
                } else {
                    Button(action: onSubmit) {
                        Image(systemName: "arrow.up").font(.ui(size: 15, weight: .bold))
                            .frame(width: 38 * z, height: 38 * z)
                            .foregroundStyle(Theme.primaryForeground)
                            .background(Circle().fill(Theme.primary.opacity(canSend ? 1 : 0.35)))
                    }
                    .buttonStyle(.plain)
                    .disabled(!canSend)
                    .help("Send")
                }
            }
        }
        .padding(.leading, (large ? 22 : 20) * z)
        .padding(.trailing, (large ? 14 : 8) * z)
        .padding(.vertical, (large ? 14 : 8) * z)
        .background(RoundedRectangle(cornerRadius: 28 * z, style: .continuous).fill(Theme.field))
        .overlay(RoundedRectangle(cornerRadius: 28 * z, style: .continuous).strokeBorder(Theme.inputBorder))
    }

    private var field: some View {
        TextField(placeholder, text: $text, axis: .vertical)
            .textFieldStyle(.plain)
            .font(.ui(size: large ? 17 : 15))
            .foregroundStyle(Theme.textPrimary)
            .lineLimit(1...8)
            .focused(focused)
            .onSubmit(onSubmit)
            .padding(.top, large ? 4 : 0)
    }
}

struct PillStyle: ButtonStyle {
    var filled = false

    func makeBody(configuration: ButtonStyleConfiguration) -> some View {
        configuration.label
            .font(.ui(size: 13.5))
            .foregroundStyle(filled ? Theme.textPrimary : Theme.textSecondary)
            .padding(.horizontal, 14 * Zoom.shared.factor)
            .padding(.vertical, 7 * Zoom.shared.factor)
            .background(Capsule().fill(filled ? Theme.selected : Color.clear))
            .overlay(Capsule().strokeBorder(Theme.inputBorder))
            .opacity(configuration.isPressed ? 0.8 : 1)
            .contentShape(Capsule())
    }
}

struct WrapLayout: Layout {
    var spacing: CGFloat = 8

    func sizeThatFits(proposal: ProposedViewSize, subviews: Subviews, cache: inout ()) -> CGSize {
        let rows = arrange(width: proposal.width ?? .infinity, subviews: subviews)
        let height = rows.reduce(0) { $0 + $1.height } + spacing * CGFloat(max(rows.count - 1, 0))
        return CGSize(width: proposal.width ?? rows.map(\.width).max() ?? 0, height: height)
    }

    func placeSubviews(in bounds: CGRect, proposal: ProposedViewSize, subviews: Subviews, cache: inout ()) {
        var y = bounds.minY
        for row in arrange(width: bounds.width, subviews: subviews) {
            var x = bounds.minX + (bounds.width - row.width) / 2
            for index in row.items {
                let size = subviews[index].sizeThatFits(.unspecified)
                subviews[index].place(at: CGPoint(x: x, y: y), proposal: .unspecified)
                x += size.width + spacing
            }
            y += row.height + spacing
        }
    }

    private func arrange(width: CGFloat, subviews: Subviews) -> [(items: [Int], width: CGFloat, height: CGFloat)] {
        var rows: [(items: [Int], width: CGFloat, height: CGFloat)] = []
        var current: (items: [Int], width: CGFloat, height: CGFloat) = ([], 0, 0)
        for index in subviews.indices {
            let size = subviews[index].sizeThatFits(.unspecified)
            let needed = current.items.isEmpty ? size.width : current.width + spacing + size.width
            if needed > width, !current.items.isEmpty {
                rows.append(current)
                current = ([index], size.width, size.height)
            } else {
                current = (current.items + [index], needed, max(current.height, size.height))
            }
        }
        if !current.items.isEmpty { rows.append(current) }
        return rows
    }
}

// MARK: - Turns

private struct TurnView: View {
    let turn: AssistantTurn
    let running: Bool
    let onRetry: () -> Void
    @State private var showSteps = false
    @State private var copied = false

    var body: some View {
        if turn.role == .user {
            HStack {
                Spacer(minLength: 120)
                Text(turn.text)
                    .font(.ui(size: 15))
                    .foregroundStyle(Theme.textPrimary)
                    .textSelection(.enabled)
                    .padding(.horizontal, 18 * Zoom.shared.factor)
                    .padding(.vertical, 11 * Zoom.shared.factor)
                    .background(RoundedRectangle(cornerRadius: 22, style: .continuous).fill(Theme.muted))
            }
        } else {
            VStack(alignment: .leading, spacing: 12) {
                if !turn.tools.isEmpty || running {
                    Button { showSteps.toggle() } label: {
                        HStack(spacing: 7) {
                            if running && turn.text.isEmpty {
                                ProgressView().controlSize(.mini)
                            } else {
                                Image(systemName: "magnifyingglass").font(.ui(size: 12))
                            }
                            Text(stepSummary).font(.ui(size: 13.5))
                            if !turn.tools.isEmpty {
                                Image(systemName: showSteps ? "chevron.up" : "chevron.down").font(.ui(size: 10, weight: .semibold))
                            }
                        }
                        .foregroundStyle(Theme.textTertiary)
                    }
                    .buttonStyle(.plain)
                    if showSteps {
                        VStack(alignment: .leading, spacing: 4) {
                            ForEach(Array(turn.tools.enumerated()), id: \.offset) { _, t in
                                Text("· " + Self.label(t)).font(.ui(size: 13)).foregroundStyle(Theme.textTertiary)
                            }
                        }
                        .padding(.leading, 20)
                    }
                }
                if !turn.text.isEmpty {
                    Text(markdown(turn.text))
                        .font(.ui(size: 15))
                        .lineSpacing(5)
                        .foregroundStyle(turn.failed ? Theme.destructive : (running ? Theme.textTertiary : Theme.textPrimary))
                        .animation(.easeOut(duration: 0.4), value: running)
                        .textSelection(.enabled)
                        .fixedSize(horizontal: false, vertical: true)
                }
                if !running && !turn.text.isEmpty {
                    HStack(spacing: 4) {
                        IconButton(symbol: copied ? "checkmark" : "doc.on.doc", help: "Copy") {
                            NSPasteboard.general.clearContents()
                            NSPasteboard.general.setString(turn.text, forType: .string)
                            copied = true
                        }
                        IconButton(symbol: "arrow.clockwise", help: "Try again", action: onRetry)
                    }
                }
            }
            .frame(maxWidth: .infinity, alignment: .leading)
        }
    }

    private var stepSummary: String {
        if running && turn.tools.isEmpty { return "Thinking" }
        let chats = turn.tools.filter { $0 == "read_chat" }.count
        let mails = turn.tools.filter { $0 == "read_mail" }.count
        var parts: [String] = []
        if turn.tools.contains("list_chats") || chats > 0 { parts.append(chats > 0 ? "read \(chats) \(chats == 1 ? "chat" : "chats")" : "checked chats") }
        if turn.tools.contains("list_mail") || mails > 0 { parts.append(mails > 0 ? "read \(mails) \(mails == 1 ? "email" : "emails")" : "checked mail") }
        if turn.tools.contains("list_events") { parts.append("checked your calendar") }
        let drafts = turn.tools.filter { $0.hasPrefix("draft") }.count
        if drafts > 0 { parts.append("drafted \(drafts) \(drafts == 1 ? "reply" : "replies")") }
        if turn.tools.contains("mark_read") { parts.append("marked as read") }
        var summary = parts.isEmpty ? "Looked around" : parts.joined(separator: ", ")
        summary = summary.prefix(1).uppercased() + summary.dropFirst()
        if let end = turn.finishedAt {
            summary += String(format: " · %.1fs", end.timeIntervalSince(turn.startedAt))
        } else if running {
            summary += "…"
        }
        return summary
    }

    static func label(_ t: String) -> String {
        switch t {
        case "list_chats": return "Looked through chats"
        case "read_chat": return "Read a chat"
        case "list_mail": return "Looked through mail"
        case "read_mail": return "Read an email"
        case "list_accounts": return "Checked accounts"
        case "list_outbox": return "Checked drafts"
        case "list_events": return "Checked calendar"
        case "draft_message", "draft_email", "draft_email_reply": return "Drafted a reply"
        case "mark_read": return "Marked as read"
        default: return t.replacingOccurrences(of: "_", with: " ")
        }
    }

    private func markdown(_ s: String) -> AttributedString {
        (try? AttributedString(markdown: s, options: .init(interpretedSyntax: .inlineOnlyPreservingWhitespace))) ?? AttributedString(s)
    }
}

struct IconButton: View {
    let symbol: String
    let help: String
    let action: () -> Void
    @State private var hovering = false

    var body: some View {
        Button(action: action) {
            Image(systemName: symbol)
                .font(.ui(size: 13))
                .foregroundStyle(Theme.textTertiary)
                .frame(width: 30 * Zoom.shared.factor, height: 30 * Zoom.shared.factor)
                .background(RoundedRectangle(cornerRadius: 8, style: .continuous).fill(hovering ? Theme.hover : .clear))
        }
        .buttonStyle(.plain)
        .help(help)
        .onHover { hovering = $0 }
    }
}

// MARK: - Draft card

private struct DraftCard: View {
    let item: OutboxItem
    @Bindable var model: AppModel

    var body: some View {
        let info = SourceInfo.of(title: "\(item.network ?? "") · \(item.conversationTitle)",
                                 kind: item.envelope != nil ? .email : .matrix,
                                 accountLabel: item.envelope != nil ? item.accountID : (item.network ?? ""),
                                 accountColor: "#8A8A8A")
        let title = info.title.isEmpty ? item.conversationTitle : info.title
        VStack(alignment: .leading, spacing: 0) {
            HStack(spacing: 12) {
                AvatarView(name: title, handle: item.conversationExternalID, size: 30)
                VStack(alignment: .leading, spacing: 1) {
                    Text(title).font(.ui(size: 15, weight: .semibold)).foregroundStyle(Theme.textPrimary).lineLimit(1)
                    Text(item.envelope.map { "\(info.name) · \($0.subject)" } ?? info.name)
                        .font(.ui(size: 12.5)).foregroundStyle(Theme.textTertiary).lineLimit(1)
                }
                Spacer()
                Button("Open chat") {
                    if let id = model.items.first(where: { $0.conversation.externalID == item.conversationExternalID })?.id {
                        model.select(id)
                    }
                }
                .buttonStyle(.plain)
                .font(.ui(size: 13))
                .foregroundStyle(Theme.textSecondary)
            }
            .padding(.horizontal, 16)
            .padding(.vertical, 12)
            HStack(spacing: 12) {
                VStack(alignment: .leading, spacing: 3) {
                    Text("Draft").font(.ui(size: 12)).foregroundStyle(Theme.textTertiary)
                    Text(item.body).font(.ui(size: 15)).foregroundStyle(Theme.textPrimary)
                        .textSelection(.enabled).fixedSize(horizontal: false, vertical: true)
                }
                Spacer(minLength: 8)
                Button("Discard") { model.rejectOutbox(item.id) }
                    .buttonStyle(PillStyle())
                Button { model.approveOutbox(item.id) } label: {
                    Text("Send").font(.ui(size: 13.5, weight: .semibold))
                        .foregroundStyle(Theme.primaryForeground)
                        .padding(.horizontal, 16 * Zoom.shared.factor)
                        .padding(.vertical, 7 * Zoom.shared.factor)
                        .background(Capsule().fill(Theme.primary))
                }
                .buttonStyle(.plain)
            }
            .padding(.leading, 58 * Zoom.shared.factor)
            .padding(.trailing, 16)
            .padding(.vertical, 12)
            .background(Theme.hover)
            .overlay(alignment: .top) { Rectangle().fill(Theme.divider).frame(height: 1) }
        }
        .background(RoundedRectangle(cornerRadius: 18, style: .continuous).fill(Theme.raised))
        .clipShape(RoundedRectangle(cornerRadius: 18, style: .continuous))
        .overlay(RoundedRectangle(cornerRadius: 18, style: .continuous).strokeBorder(Theme.inputBorder))
    }
}

struct HomeAskBox: View {
    @Binding var text: String
    var focused: FocusState<Bool>.Binding
    let running: Bool
    @Binding var scopes: Set<AssistantScope>
    let onSubmit: () -> Void
    let onStop: () -> Void
    @Environment(\.colorScheme) private var scheme

    private var z: CGFloat { Zoom.shared.factor }
    private var hasText: Bool { !text.trimmingCharacters(in: .whitespacesAndNewlines).isEmpty }

    var body: some View {
        let shape = RoundedRectangle(cornerRadius: 18 * z, style: .continuous)
        VStack(alignment: .leading, spacing: 0) {
            TextField("Ask anything about your chats, mail or calendar…", text: $text, axis: .vertical)
                .textFieldStyle(.plain)
                .font(.ui(size: 16))
                .foregroundStyle(Theme.textPrimary)
                .lineLimit(2...8)
                .focused(focused)
                .onSubmit(onSubmit)
                .padding(.horizontal, 18 * z)
                .padding(.top, 16 * z)
                .padding(.bottom, 6 * z)
            HStack(spacing: 6) {
                ForEach(AssistantScope.allCases, id: \.self) { scope in
                    ScopeToggle(title: scope.rawValue, on: scopes.contains(scope)) {
                        if scopes.contains(scope) { scopes.remove(scope) } else { scopes.insert(scope) }
                    }
                }
                Spacer(minLength: 0)
                sendButton
            }
            .padding(.leading, 12 * z)
            .padding(.trailing, 10 * z)
            .padding(.bottom, 10 * z)
        }
        .background(shape.fill(.ultraThinMaterial))
        .background(shape.fill(Theme.page.opacity(scheme == .dark ? 0.55 : 0.35)))
        .overlay(shape.strokeBorder(Color.white.opacity(scheme == .dark ? 0.10 : 0.5)))
        .overlay(alignment: .top) {
            shape.stroke(LinearGradient(colors: [.white.opacity(0.08), .clear], startPoint: .top, endPoint: .center), lineWidth: 1)
        }
        .glowRing(cornerRadius: 18 * z, active: focused.wrappedValue || running, aurora: true)
        .shadow(color: .black.opacity(scheme == .dark ? 0.55 : 0.12), radius: 30, y: 18)
    }

    private var sendButton: some View {
        Button(action: running ? onStop : onSubmit) {
            ZStack {
                Image(systemName: "waveform").opacity(!running && !hasText ? 1 : 0)
                    .scaleEffect(!running && !hasText ? 1 : 0.4)
                    .rotationEffect(.degrees(!running && !hasText ? 0 : -30))
                Image(systemName: "arrow.up").opacity(!running && hasText ? 1 : 0)
                    .offset(y: !running && hasText ? 0 : 8)
                    .scaleEffect(!running && hasText ? 1 : 0.6)
                Image(systemName: "stop.fill").opacity(running ? 1 : 0)
            }
            .font(.ui(size: 14, weight: .semibold))
            .frame(width: 34 * z, height: 34 * z)
            .foregroundStyle(hasText && !running ? Theme.primaryForeground : Theme.textSecondary)
            .background(Circle().fill(hasText && !running ? Theme.primary : Theme.textPrimary.opacity(0.08)))
            .scaleEffect(hasText && !running ? 1.0 : 0.96)
        }
        .buttonStyle(.plain)
        .disabled(!running && !hasText)
        .help(running ? "Stop" : "Ask")
        .animation(.spring(response: 0.4, dampingFraction: 0.6), value: hasText)
        .animation(.spring(response: 0.4, dampingFraction: 0.7), value: running)
    }
}

private struct ScopeToggle: View {
    let title: String
    let on: Bool
    let action: () -> Void
    @State private var hovering = false

    var body: some View {
        let z = Zoom.shared.factor
        Button(action: action) {
            HStack(spacing: 6) {
                ZStack {
                    Circle().strokeBorder(Theme.textPrimary.opacity(on ? 0 : 0.28), lineWidth: 1)
                    Circle().fill(Theme.primary).scaleEffect(on ? 1 : 0.2).opacity(on ? 1 : 0)
                    Image(systemName: "checkmark")
                        .font(.system(size: 7.5 * z, weight: .heavy))
                        .foregroundStyle(Theme.primaryForeground)
                        .scaleEffect(on ? 1 : 0.01)
                }
                .frame(width: 14 * z, height: 14 * z)
                Text(title).font(.ui(size: 12.5))
            }
            .foregroundStyle(on || hovering ? Theme.textPrimary : Theme.textSecondary)
            .padding(.leading, 6 * z)
            .padding(.trailing, 10 * z)
            .frame(height: 26 * z)
            .background(Capsule().fill(Theme.textPrimary.opacity(on ? 0.08 : 0)))
            .overlay(Capsule().strokeBorder(Theme.textPrimary.opacity(on ? 0.14 : (hovering ? 0.2 : 0.1))))
            .contentShape(Capsule())
        }
        .buttonStyle(.plain)
        .onHover { hovering = $0 }
        .animation(.spring(response: 0.35, dampingFraction: 0.55), value: on)
        .animation(.easeOut(duration: 0.15), value: hovering)
    }
}

private struct HomeChip: View {
    let icon: String
    let text: String
    let action: () -> Void
    @State private var hovering = false

    var body: some View {
        let z = Zoom.shared.factor
        Button(action: action) {
            HStack(spacing: 7) {
                Image(systemName: icon).font(.ui(size: 12)).opacity(0.8)
                Text(text).font(.ui(size: 13))
            }
            .foregroundStyle(hovering ? Theme.textPrimary : Theme.textSecondary)
            .padding(.leading, 11 * z)
            .padding(.trailing, 13 * z)
            .frame(height: 30 * z)
            .background(Capsule().fill(.ultraThinMaterial))
            .background(Capsule().fill(Theme.textPrimary.opacity(hovering ? 0.08 : 0.03)))
            .overlay(Capsule().strokeBorder(Theme.textPrimary.opacity(hovering ? 0.16 : 0.09)))
            .shadow(color: .black.opacity(hovering ? 0.5 : 0), radius: 9, y: 8)
            .offset(y: hovering ? -2 : 0)
            .contentShape(Capsule())
        }
        .buttonStyle(.plain)
        .onHover { hovering = $0 }
        .animation(.spring(response: 0.3, dampingFraction: 0.6), value: hovering)
    }
}
