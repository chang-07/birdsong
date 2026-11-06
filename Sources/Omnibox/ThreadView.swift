import SwiftUI
import OmniboxKit

struct ThreadView: View {
    @Bindable var model: AppModel
    @State private var emojiIndex = 0
    @State private var dismissedToken: String?

    private var draft: String {
        get { model.selectedConversationID.flatMap { model.composerDrafts[$0] } ?? "" }
        nonmutating set {
            guard let id = model.selectedConversationID else { return }
            model.composerDrafts[id] = newValue.isEmpty ? nil : newValue
        }
    }

    private var draftBinding: Binding<String> {
        Binding(get: { draft }, set: { draft = $0 })
    }

    private var emojiToken: String? {
        guard let t = EmojiSearch.activeToken(in: draft), t != dismissedToken else { return nil }
        return t
    }

    private var emojiMatches: [EmojiMatch] {
        emojiToken.map { EmojiSearch.matches($0, limit: 6) } ?? []
    }

    private func insertEmoji(_ match: EmojiMatch) {
        draft = EmojiSearch.replacingToken(in: draft, with: match.emoji)
        emojiIndex = 0
    }
    @FocusState private var composerFocused: Bool

    var body: some View {
        Group {
            if let conversation = model.selectedConversation {
                VStack(spacing: 0) {
                    header(conversation)
                    summaryCard(conversation)
                    transcript(conversation)
                    composer
                }
            } else {
                emptyState
            }
        }
        .background(Theme.page)
        .onChange(of: model.focusComposerToken) { _, _ in composerFocused = true }
        .overlay {
            if let item = ImageInspector.shared.item {
                ImageViewerOverlay(item: item) { ImageInspector.shared.dismiss() }
                    .transition(.opacity)
            }
        }
    }

    private var emptyState: some View {
        VStack(spacing: 6) {
            Image(systemName: "tray.2")
                .font(.ui(size: 30, weight: .light))
                .foregroundStyle(Theme.textTertiary)
                .padding(.bottom, 4)
            Text("Every inbox, one timeline")
                .font(.omniHeading)
                .foregroundStyle(Theme.textSecondary)
            Text("Select a conversation to read it.")
                .font(.omniMeta)
                .foregroundStyle(Theme.textTertiary)
        }
        .frame(maxWidth: .infinity, maxHeight: .infinity)
    }

    // MARK: - Header

    private func source(_ conversation: Conversation) -> SourceInfo {
        let account = model.statuses.first { $0.account.id == conversation.accountID }?.account
        return SourceInfo.of(title: conversation.title, kind: conversation.kind,
                             accountLabel: account?.label ?? "", accountColor: account?.colorHex ?? "#2383E2")
    }

    private func header(_ conversation: Conversation) -> some View {
        let info = source(conversation)
        return HStack(spacing: 10) {
            SourceAvatar(name: info.title, handle: conversation.externalID, info: info, size: 28)
            VStack(alignment: .leading, spacing: 1) {
                Text(info.title)
                    .font(.ui(size: 13.5, weight: .semibold))
                    .foregroundStyle(Theme.textPrimary)
                    .lineLimit(1)
                Text([info.name, subtitle(for: conversation)].filter { !$0.isEmpty }.joined(separator: " · "))
                    .font(.ui(size: 11.5))
                    .foregroundStyle(Theme.textTertiary)
                    .lineLimit(1)
            }
            .layoutPriority(1)
            Spacer(minLength: 12)
        HStack(spacing: 2) {
            UnfoldAction(title: "Summarize", icon: "text.alignleft", hint: KeyBindings.shared.hint(.summarize), ai: true,
                         pressed: model.inlineSummaries[conversation.id] != nil) {
                withAnimation(.spring(response: 0.4, dampingFraction: 0.85)) {
                    if model.inlineSummaries[conversation.id] == nil { model.summarizeInline(conversation) }
                    else { model.inlineSummaries[conversation.id] = nil }
                }
            }
            .shortcut(.summarize)
            if conversation.kind != .email {
                UnfoldAction(title: "Suggest reply", icon: "sparkles", hint: KeyBindings.shared.hint(.suggestReply), ai: true,
                             pressed: model.suggestingFor == conversation.id && model.assistant.isRunning) {
                    model.suggestReply(for: conversation)
                }
                .shortcut(.suggestReply)
                .disabled(model.assistant.isRunning)
            }
            Rectangle().fill(Theme.inputBorder).frame(width: 1, height: 16).padding(.horizontal, 6)
            UnfoldAction(title: conversation.unreadCount > 0 ? "Mark read" : "Mark unread",
                         icon: conversation.unreadCount > 0 ? "checkmark" : "envelope.badge", hint: KeyBindings.shared.hint(.toggleRead)) {
                model.toggleRead()
            }
            UnfoldAction(title: conversation.archived ? "Move to Inbox" : "Archive",
                         icon: conversation.archived ? "tray.and.arrow.up" : "archivebox", hint: KeyBindings.shared.hint(.archive)) {
                model.toggleArchived()
            }
            UnfoldAction(title: conversation.muted ? "Unmute" : "Mute",
                         icon: conversation.muted ? "bell.slash" : "bell", hint: KeyBindings.shared.hint(.mute)) {
                model.toggleMuted()
            }
        }
        }
        .padding(.leading, 18)
        .padding(.trailing, 12)
        .frame(height: 52 * Zoom.shared.factor)
        .background(WindowDragArea())
        .background(Theme.page)
        .overlay(alignment: .bottom) { Rectangle().fill(Theme.divider).frame(height: 1) }
    }

    @ViewBuilder
    private func summaryCard(_ conversation: Conversation) -> some View {
        if let state = model.inlineSummaries[conversation.id] {
            InlineSummaryCard(state: state, messageCount: model.selectedMessages.count) {
                withAnimation(.spring(response: 0.35, dampingFraction: 0.9)) { model.inlineSummaries[conversation.id] = nil }
            } onRetry: {
                model.inlineSummaries[conversation.id] = nil
                model.summarizeInline(conversation)
            }
            .padding(.horizontal, 18)
            .padding(.top, 10)
            .transition(.move(edge: .top).combined(with: .opacity))
        }
    }

    /// Chat rooms summarise as a head-count; mail shows who is on the thread.
    /// Raw protocol ids are never worth a header line.
    private func subtitle(for conversation: Conversation) -> String {
        let me = model.statuses.first { $0.account.id == conversation.accountID }?.account.selfHandle
        let others = conversation.participants.filter { $0 != me }

        if conversation.kind == .matrix {
            let count = max(others.count, 1)
            return count == 1 ? "Direct message" : "\(count) participants"
        }
        let shown = others.prefix(3).joined(separator: ", ")
        return others.count > 3 ? "\(shown) +\(others.count - 3) more" : shown
    }

    // MARK: - Transcript

    private func transcript(_ conversation: Conversation) -> some View {
        ScrollViewReader { proxy in
            OmniScroll {
                LazyVStack(alignment: .leading, spacing: 0) {
                    if conversation.kind == .email {
                        Text(source(conversation).title)
                            .font(.ui(size: 27.5, weight: .bold))
                            .foregroundStyle(Theme.textPrimary)
                            .textSelection(.enabled)
                            .padding(.top, 18)
                            .padding(.bottom, 6)
                    }
                    ForEach(model.selectedDays) { day in
                        DayDivider(date: day.date)
                        ForEach(day.groups) { group in
                            if conversation.kind == .email {
                                EmailGroup(group: group, threadTitle: conversation.title)
                            } else {
                                ChatGroup(group: group, showNames: conversation.participants.count > 2)
                            }
                        }
                    }
                }
                .padding(.horizontal, conversation.kind == .email ? 28 : 24)
                .padding(.vertical, 8)
                .frame(maxWidth: conversation.kind == .email ? 960 : .infinity, alignment: .leading)
                .frame(maxWidth: .infinity, alignment: .center)
            }
            .id(conversation.id)
            .scrollContentBackground(.hidden)
            .defaultScrollAnchor(.bottom)
            .onAppear { settle(proxy) }
            // scrollTo must never run inside the update transaction that
            // changed the content — AppKit treats it as layout recursion and
            // traps. Everything defers to after the pass completes.
            .onChange(of: model.selectedMessages.count) { _, _ in
                Task { @MainActor in scrollToEnd(proxy, animated: true) }
            }
            .onChange(of: conversation.id) { _, _ in settle(proxy) }
        }
    }

    private func settle(_ proxy: ScrollViewProxy) {
        Task { @MainActor in
            for delay in [30, 120, 300] {
                try? await Task.sleep(for: .milliseconds(delay))
                scrollToEnd(proxy, animated: false)
            }
        }
    }

    private func scrollToEnd(_ proxy: ScrollViewProxy, animated: Bool) {
        guard let last = model.selectedMessages.last else { return }
        if animated {
            withAnimation(.easeOut(duration: 0.18)) { proxy.scrollTo(last.id, anchor: .bottom) }
        } else {
            proxy.scrollTo(last.id, anchor: .bottom)
        }
    }

    // MARK: - Grouping

    struct MessageGroup: Identifiable {
        let id: String
        let senderName: String
        let senderHandle: String
        let outbound: Bool
        let startedAt: Date
        var messages: [Message]
    }

    struct DaySection: Identifiable {
        let id: String
        let date: Date
        var groups: [MessageGroup]
    }

    /// Consecutive messages from one sender within a few minutes collapse into
    /// a group with a single header — the layout every modern chat app uses.
    nonisolated static func days(from messages: [Message]) -> [DaySection] {
        let calendar = Calendar.current
        var sections: [DaySection] = []
        var currentDay: Date?
        for message in messages {
            let day = calendar.startOfDay(for: message.sentAt)
            if day == currentDay, let si = sections.indices.last {
                if let gi = sections[si].groups.indices.last,
                   sections[si].groups[gi].senderHandle == message.senderHandle,
                   sections[si].groups[gi].outbound == message.outbound,
                   message.sentAt.timeIntervalSince(sections[si].groups[gi].messages.last?.sentAt ?? .distantPast) < 420 {
                    sections[si].groups[gi].messages.append(message)
                } else {
                    sections[si].groups.append(MessageGroup(
                        id: message.id, senderName: message.senderName, senderHandle: message.senderHandle,
                        outbound: message.outbound, startedAt: message.sentAt, messages: [message]))
                }
            } else {
                currentDay = day
                sections.append(DaySection(
                    id: day.description, date: day,
                    groups: [MessageGroup(
                        id: message.id, senderName: message.senderName, senderHandle: message.senderHandle,
                        outbound: message.outbound, startedAt: message.sentAt, messages: [message])]))
            }
        }
        return sections
    }

    // MARK: - Composer

    private var suggestion: OutboxItem? {
        guard let c = model.selectedConversation else { return nil }
        return model.outboxItems.last { $0.status == .pending && $0.conversationExternalID == c.externalID }
    }

    private var drafting: Bool {
        model.suggestingFor == model.selectedConversation?.id && model.assistant.isRunning
    }

    private var composer: some View {
        let z = Zoom.shared.factor
        let info = model.selectedConversation.map(source)
        let ghost = draft.isEmpty ? suggestion : nil
        return VStack(alignment: .leading, spacing: 8 * z) {
            HStack(spacing: 8 * z) {
                if let info {
                    SourceDot(info: info, size: 30 * z)
                        .help("Sending via \(info.name)")
                }
                ZStack(alignment: .leading) {
                    if let ghost {
                        HStack(spacing: 7) {
                            Text(ghost.body)
                                .lineLimit(1)
                                .foregroundStyle(LinearGradient(colors: [Theme.textTertiary, Theme.ai.opacity(0.85)],
                                                                startPoint: .leading, endPoint: .trailing))
                            KeyHint(text: "⇥")
                        }
                        .font(.ui(size: 14.5))
                        .allowsHitTesting(false)
                        .transition(.opacity)
                    } else if draft.isEmpty && drafting {
                        ShimmerText(text: "Drafting a reply…", active: true)
                            .allowsHitTesting(false)
                    }
                    TextField(ghost == nil && !drafting ? replyPrompt : "", text: draftBinding, axis: .vertical)
                        .textFieldStyle(.plain)
                        .font(.ui(size: 14.5))
                        .foregroundStyle(Theme.textPrimary)
                        .lineLimit(1...8)
                        .focused($composerFocused)
                        .onSubmit(sendDraft)
                        .onKeyPress(.upArrow) {
                            guard !emojiMatches.isEmpty else { return .ignored }
                            emojiIndex = (emojiIndex - 1 + emojiMatches.count) % emojiMatches.count
                            return .handled
                        }
                        .onKeyPress(.downArrow) {
                            guard !emojiMatches.isEmpty else { return .ignored }
                            emojiIndex = (emojiIndex + 1) % emojiMatches.count
                            return .handled
                        }
                        .onKeyPress(.return) {
                            let m = emojiMatches
                            guard !m.isEmpty else { return .ignored }
                            insertEmoji(m[min(emojiIndex, m.count - 1)])
                            return .handled
                        }
                        .onKeyPress(.tab) {
                            let m = emojiMatches
                            if !m.isEmpty { insertEmoji(m[min(emojiIndex, m.count - 1)]); return .handled }
                            guard draft.isEmpty, let item = suggestion else { return .ignored }
                            acceptSuggestion(item)
                            return .handled
                        }
                        .onKeyPress(.escape) {
                            if let t = emojiToken { dismissedToken = t; return .handled }
                            guard draft.isEmpty, let item = suggestion else { return .ignored }
                            model.rejectOutbox(item.id)
                            return .handled
                        }
                        .onChange(of: draft) { _, new in
                            if let expanded = EmojiSearch.expandClosedShortcode(new) { draft = expanded }
                            emojiIndex = 0
                            if EmojiSearch.activeToken(in: new) == nil { dismissedToken = nil }
                        }
                }
                .frame(minHeight: 30 * z)
                if let ghost {
                    HStack(spacing: 4) {
                        Button("Edit") { acceptSuggestion(ghost) }
                        Button("Discard") { model.rejectOutbox(ghost.id) }
                    }
                    .buttonStyle(GhostButtonStyle())
                    .transition(.opacity.combined(with: .move(edge: .trailing)))
                }
                sendButton(info: info, ghost: ghost)
            }
            .padding(.horizontal, 9 * z)
            .padding(.vertical, 9 * z)
            .background(RoundedRectangle(cornerRadius: 15 * z, style: .continuous)
                .fill(composerFocused ? Theme.raised : Theme.field))
            .overlay(RoundedRectangle(cornerRadius: 15 * z, style: .continuous).strokeBorder(Theme.inputBorder))
            .glowRing(cornerRadius: 15 * z, active: !draft.isEmpty, aurora: true, visible: composerFocused)
            .overlay(alignment: .top) {
                Color.clear
                    .frame(maxWidth: .infinity)
                    .frame(height: 0)
                    .overlay(alignment: .bottomLeading) {
                        let m = emojiMatches
                        if !m.isEmpty {
                            EmojiPopover(matches: m, query: emojiToken ?? "", selected: min(emojiIndex, m.count - 1),
                                         onHover: { emojiIndex = $0 }, onPick: insertEmoji)
                                .fixedSize(horizontal: false, vertical: true)
                                .padding(.bottom, 8)
                                .padding(.leading, 40 * z)
                                .transition(.scale(scale: 0.96, anchor: .bottomLeading).combined(with: .opacity))
                        }
                    }
            }
            .zIndex(2)
            .animation(.spring(response: 0.28, dampingFraction: 0.85), value: emojiMatches.isEmpty)
            HStack(spacing: 14) {
                if ghost != nil {
                    keyLabel("⇥", "accept")
                    keyLabel("esc", "discard")
                }
                keyLabel("/", "ask Birdsong")
                keyLabel("↵", "send")
                keyLabel("⌥↵", "new line")
            }
            .foregroundStyle(composerFocused ? Theme.textTertiary : Theme.textQuaternary)
            .padding(.horizontal, 6)
        }
        .padding(.horizontal, 24)
        .padding(.top, 6)
        .padding(.bottom, 16)
        .animation(.spring(response: 0.4, dampingFraction: 0.82), value: draft.isEmpty)
        .animation(.easeOut(duration: 0.2), value: ghost?.id)
        .animation(.easeOut(duration: 0.2), value: composerFocused)
    }

    private func keyLabel(_ key: String, _ label: String) -> some View {
        HStack(spacing: 5) {
            KeyHint(text: key)
            Text(label).font(.ui(size: 11))
        }
    }

    private func sendButton(info: SourceInfo?, ghost: OutboxItem?) -> some View {
        let z = Zoom.shared.factor
        let wide = canSend
        return Button {
            if draft.isEmpty, let ghost { model.approveOutbox(ghost.id) } else { sendDraft() }
        } label: {
            HStack(spacing: 6) {
                if model.isSending {
                    ProgressView().controlSize(.small)
                } else {
                    Image(systemName: "arrow.right").font(.ui(size: 13, weight: .semibold))
                }
                if wide {
                    Text(info.map { $0.name.count < 14 ? "Send via \($0.name)" : "Send" } ?? "Send")
                        .font(.ui(size: 12.5, weight: .medium))
                        .fixedSize()
                        .transition(.opacity.combined(with: .scale(scale: 0.8, anchor: .leading)))
                }
            }
            .padding(.horizontal, wide ? 12 * z : 0)
            .frame(minWidth: 32 * z, minHeight: 32 * z)
            .foregroundStyle(wide || ghost != nil ? Theme.primaryForeground : Theme.textTertiary)
            .background(RoundedRectangle(cornerRadius: 10 * z, style: .continuous)
                .fill(wide || ghost != nil ? Theme.primary : Theme.muted))
            .shadow(color: wide ? Theme.primary.opacity(0.15) : .clear, radius: 8, y: 2)
        }
        .buttonStyle(.plain)
        .keyboardShortcut(.return, modifiers: .command)
        .disabled(!canSend && ghost == nil)
        .help(ghost != nil && draft.isEmpty ? "Send the suggested reply" : "Send")
        .animation(.spring(response: 0.45, dampingFraction: 0.72), value: wide)
    }

    private func acceptSuggestion(_ item: OutboxItem) {
        draft = item.body
        model.rejectOutbox(item.id)
        composerFocused = true
    }

    private var replyPrompt: String {
        guard let conversation = model.selectedConversation else { return "Reply…" }
        let title = source(conversation).title
        let first = title.split(separator: " ").first.map(String.init) ?? title
        return conversation.kind == .email || title.count > 24 ? "Reply, or start with / to ask" : "Message \(first), or start with / to ask"
    }

    private var canSend: Bool {
        !draft.trimmingCharacters(in: .whitespacesAndNewlines).isEmpty && !model.isSending
    }

    private func sendDraft() {
        guard canSend else { return }
        let body = draft
        draft = ""
        if body.hasPrefix("/"), let c = model.selectedConversation {
            let question = body.dropFirst().trimmingCharacters(in: .whitespaces)
            model.ask("About my conversation \(source(c).title) (chat id \(c.externalID)): \(question)")
            return
        }
        model.send(body)
    }
}

// MARK: - Day divider

private struct DayDivider: View {
    let date: Date

    var body: some View {
        Text(label)
            .font(.ui(size: 12))
            .foregroundStyle(Theme.textTertiary)
            .frame(maxWidth: .infinity)
            .padding(.top, 16)
            .padding(.bottom, 6)
    }

    private var label: String {
        let calendar = Calendar.current
        if calendar.isDateInToday(date) { return "Today" }
        if calendar.isDateInYesterday(date) { return "Yesterday" }
        return (calendar.isDate(date, equalTo: Date(), toGranularity: .year) ? Formatters.longDay : Formatters.longDayYear)
            .string(from: date)
    }
}

// MARK: - Chat rendering

private struct ChatGroup: View {
    let group: ThreadView.MessageGroup
    let showNames: Bool

    var body: some View {
        VStack(alignment: group.outbound ? .trailing : .leading, spacing: 5) {
            if showNames && !group.outbound {
                Text(group.senderName)
                    .font(.ui(size: 12.5, weight: .medium))
                    .foregroundStyle(Theme.textTertiary)
                    .padding(.leading, 14)
            }
            ForEach(Array(group.messages.enumerated()), id: \.element.id) { index, message in
                Bubble(message: message, outbound: group.outbound,
                       first: index == 0, last: index == group.messages.count - 1)
                    .id(message.id)
            }
            Text(group.messages.last?.sentAt.clockLabel ?? "")
                .font(.ui(size: 11))
                .foregroundStyle(Theme.textTertiary)
                .padding(.horizontal, 14)
        }
        .frame(maxWidth: .infinity, alignment: group.outbound ? .trailing : .leading)
        .padding(.vertical, 6)
    }
}

private struct Bubble: View {
    let message: Message
    let outbound: Bool
    let first: Bool
    let last: Bool

    private var parts: (quote: String?, text: String) {
        MessageText.splitReply(MessageText.plain(message.body))
    }

    private var showsBody: Bool {
        !parts.text.isEmpty && !message.attachments.contains { $0.filename == parts.text }
    }

    private var emojiOnly: Bool { parts.text.isEmojiOnly && parts.quote == nil }

    private var shape: UnevenRoundedRectangle {
        let big: CGFloat = 20, small: CGFloat = 6
        return outbound
            ? UnevenRoundedRectangle(topLeadingRadius: big, bottomLeadingRadius: big,
                                     bottomTrailingRadius: last ? small : big, topTrailingRadius: first ? big : small,
                                     style: .continuous)
            : UnevenRoundedRectangle(topLeadingRadius: first ? big : small, bottomLeadingRadius: last ? small : big,
                                     bottomTrailingRadius: big, topTrailingRadius: big, style: .continuous)
    }

    var body: some View {
        VStack(alignment: outbound ? .trailing : .leading, spacing: 4) {
            if let quote = parts.quote {
                Text("↪ " + quote)
                    .font(.ui(size: 12.5))
                    .foregroundStyle(Theme.textTertiary)
                    .lineLimit(1)
                    .padding(.horizontal, 14)
            }
            if !message.attachments.isEmpty {
                AttachmentChips(attachments: message.attachments, tinted: false)
            }
            if showsBody {
                if emojiOnly {
                    Text(parts.text).font(.ui(size: 40))
                } else {
                    Text(MentionText.attributed(parts.text))
                        .font(.ui(size: 15))
                        .lineSpacing(2.5)
                        .foregroundStyle(outbound ? Theme.bubbleOutgoingText : Theme.textPrimary)
                        .textSelection(.enabled)
                        .fixedSize(horizontal: false, vertical: true)
                        .padding(.horizontal, 15 * Zoom.shared.factor)
                        .padding(.vertical, 10 * Zoom.shared.factor)
                        .background(shape.fill(outbound ? Theme.bubbleOutgoing : Theme.bubbleIncoming))
                }
            }
            if !message.reactions.isEmpty {
                ReactionRow(reactions: message.reactions)
                    .padding(.horizontal, 10)
                    .padding(.top, -10)
            }
        }
        .frame(maxWidth: 560 * Zoom.shared.factor, alignment: outbound ? .trailing : .leading)
    }
}

private struct ReactionRow: View {
    let reactions: [String]

    private var groups: [(emoji: String, count: Int)] {
        var order: [String] = []
        var counts: [String: Int] = [:]
        for r in reactions {
            let e = MessageText.emojify(r)
            if counts[e] == nil { order.append(e) }
            counts[e, default: 0] += 1
        }
        return order.map { ($0, counts[$0] ?? 0) }
    }

    var body: some View {
        HStack(spacing: 5) {
            ForEach(groups, id: \.emoji) { g in
                HStack(spacing: 4) {
                    Text(g.emoji).font(.ui(size: 14))
                    if g.count > 1 {
                        Text("\(g.count)")
                            .font(.ui(size: 12, weight: .medium))
                            .monospacedDigit()
                            .foregroundStyle(Theme.textSecondary)
                    }
                }
                .padding(.horizontal, 8)
                .padding(.vertical, 3)
                .background(Capsule().fill(Theme.bubbleIncoming))
                .overlay(Capsule().strokeBorder(Theme.page, lineWidth: 2))
            }
        }
    }
}

// MARK: - Email rendering

private struct EmailGroup: View {
    let group: ThreadView.MessageGroup
    let threadTitle: String

    var body: some View {
        ForEach(group.messages) { message in
            EmailMessage(message: message, threadTitle: threadTitle)
                .id(message.id)
        }
    }
}

private struct EmailMessage: View {
    let message: Message
    let threadTitle: String
    @State private var height: CGFloat = 120

    var body: some View {
        VStack(alignment: .leading, spacing: 12) {
            HStack(spacing: 10) {
                AvatarView(name: message.senderName, handle: message.senderHandle, size: 34.5)
                VStack(alignment: .leading, spacing: 1) {
                    HStack(spacing: 6) {
                        Text(message.outbound ? "You" : message.senderName)
                            .font(.ui(size: 15.5, weight: .semibold))
                            .foregroundStyle(Theme.textPrimary)
                        Text(message.senderHandle)
                            .font(.omniMeta)
                            .foregroundStyle(Theme.textTertiary)
                            .lineLimit(1)
                    }
                    if let subject = message.subject,
                       MIMEParser.normalizeSubject(subject) != threadTitle {
                        Text(subject).font(.omniMeta).foregroundStyle(Theme.textSecondary).lineLimit(1)
                    }
                }
                Spacer()
                Text(message.sentAt.clockLabel)
                    .font(.ui(size: 12.5))
                    .foregroundStyle(Theme.textTertiary)
            }

            if let html = message.html {
                HTMLEmailView(html: html, height: $height)
                    .frame(height: height)
                    .frame(maxWidth: .infinity)
                    .padding(14)
                    .background(Color.white, in: RoundedRectangle(cornerRadius: 8, style: .continuous))
                    .overlay(RoundedRectangle(cornerRadius: 8, style: .continuous).strokeBorder(Theme.divider))
            } else {
                Text(MIMEParser.cleanPlain(message.body))
                    .font(.ui(size: 16))
                    .lineSpacing(3.5)
                    .foregroundStyle(Theme.textPrimary)
                    .textSelection(.enabled)
                    .fixedSize(horizontal: false, vertical: true)
                    .frame(maxWidth: 820, alignment: .leading)
            }

            if !message.attachments.isEmpty {
                AttachmentChips(attachments: message.attachments, tinted: false)
            }
        }
        .padding(.vertical, 14)
        .overlay(alignment: .bottom) { Rectangle().fill(Theme.divider).frame(height: 1) }
    }
}

// MARK: - Shared pieces

private struct AttachmentChips: View {
    let attachments: [Attachment]
    let tinted: Bool

    var body: some View {
        VStack(alignment: .leading, spacing: 6) {
            ForEach(attachments, id: \.filename) { attachment in
                if attachment.isImage {
                    InlineImage(attachment: attachment)
                } else {
                    Label(attachment.filename, systemImage: "paperclip")
                        .font(.ui(size: 12))
                        .lineLimit(1)
                        .foregroundStyle(tinted ? Color.white.opacity(0.9) : Theme.textSecondary)
                        .padding(.horizontal, 7)
                        .padding(.vertical, 3)
                        .background(
                            RoundedRectangle(cornerRadius: 4, style: .continuous)
                                .fill(tinted ? Color.white.opacity(0.18) : Theme.hover)
                        )
                }
            }
        }
    }
}

/// An image attachment rendered inline. Fetches and, for encrypted rooms,
/// decrypts through MediaDirectory, showing a placeholder until it lands.
private struct InlineImage: View {
    let attachment: Attachment
    private var directory: MediaDirectory { .shared }
    @State private var hovering = false

    var body: some View {
        Group {
            if let image = directory.image(for: attachment) {
                Image(nsImage: image)
                    .resizable()
                    .interpolation(.high)
                    .aspectRatio(contentMode: .fit)
                    .frame(maxWidth: 460, maxHeight: 380, alignment: .leading)
                    .clipShape(RoundedRectangle(cornerRadius: 10, style: .continuous))
                    .overlay(
                        RoundedRectangle(cornerRadius: 10, style: .continuous)
                            .strokeBorder(Theme.divider.opacity(hovering ? 0.9 : 0.35), lineWidth: 0.5)
                    )
                    .contentShape(RoundedRectangle(cornerRadius: 10, style: .continuous))
                    .onTapGesture { ImageInspector.shared.present(image, attachment: attachment) }
                    .onHover { inside in
                        hovering = inside
                        if inside { NSCursor.pointingHand.push() } else { NSCursor.pop() }
                    }
                    .contextMenu {
                        Button("Copy Image") { copyImage(image) }
                        Button("Open in Preview") { openInPreview(attachment) }
                        Divider()
                        Button("Save to Downloads…") { saveImage(attachment) }
                        Button("Reveal in Finder") { revealInFinder(attachment) }
                    }
                    .help("Click to view full size")
            } else {
                RoundedRectangle(cornerRadius: 10, style: .continuous)
                    .fill(Theme.hover)
                    .frame(width: 220, height: 150)
                    .overlay(
                        Image(systemName: "photo")
                            .font(.ui(size: 25.5))
                            .foregroundStyle(Theme.textTertiary)
                    )
            }
        }
        .task(id: attachment.url) { directory.ensureLoaded(attachment) }
    }
}

/// A profile picture when one is known, else a coloured initial whose hue is
/// derived stably from the handle.
struct AvatarView: View {
    let name: String
    let handle: String
    var size: CGFloat = 28
    private var z: CGFloat { size * Zoom.shared.factor }

    private var directory: AvatarDirectory { .shared }

    var body: some View {
        Group {
            if let image = directory.image(for: handle) {
                Image(nsImage: image)
                    .resizable()
                    .aspectRatio(contentMode: .fill)
                    .frame(width: z, height: z)
                    .clipShape(Circle())
            } else {
                let hue = Theme.senderHue(for: handle)
                Circle()
                    .fill(Color(hue: hue, saturation: 0.42, brightness: 0.72))
                    .frame(width: z, height: z)
                    .overlay(
                        Text(initial)
                            .font(.ui(size: z * 0.44 / Zoom.shared.factor, weight: .semibold))
                            .foregroundStyle(.white)
                    )
            }
        }
        .task(id: handle) { directory.ensureLoaded(handle) }
    }

    private var initial: String {
        let cleaned = name.trimmingCharacters(in: .whitespaces)
        guard let first = cleaned.first(where: { $0.isLetter || $0.isNumber }) else { return "#" }
        return String(first).uppercased()
    }

}

extension Date {
    var clockLabel: String { Formatters.time.string(from: self) }
}

extension String {
    /// A short all-emoji body renders large and bubble-less, the way every
    /// modern chat client treats a lone 😭.
    var isEmojiOnly: Bool {
        guard !isEmpty, count <= 5 else { return false }
        return unicodeScalars.allSatisfy { scalar in
            scalar.properties.isEmojiPresentation
                || scalar.properties.isJoinControl
                || scalar.value == 0xFE0F
                || (scalar.properties.isEmoji && scalar.value > 0x2100)
        }
    }
}

struct UnfoldAction: View {
    let title: String
    let icon: String
    var hint: String?
    var ai = false
    var pressed = false
    let action: () -> Void
    @State private var hovering = false
    @Environment(\.isEnabled) private var enabled

    var body: some View {
        let open = hovering || pressed
        Button(action: action) {
            HStack(spacing: 6) {
                Image(systemName: icon)
                    .font(.ui(size: 13, weight: .medium))
                    .foregroundStyle(ai ? Theme.ai : (open ? Theme.textPrimary : Theme.textTertiary))
                if open {
                    Text(title)
                        .font(.ui(size: 12.5, weight: .medium))
                        .foregroundStyle(Theme.textPrimary)
                        .fixedSize()
                        .transition(.opacity.combined(with: .move(edge: .leading)))
                    if let hint, hovering {
                        KeyHint(text: hint).transition(.opacity)
                    }
                }
            }
            .padding(.horizontal, 7)
            .frame(height: 28 * Zoom.shared.factor)
            .background(RoundedRectangle(cornerRadius: 7, style: .continuous)
                .fill(pressed ? Theme.selected : (hovering ? Theme.hover : .clear)))
            .overlay(RoundedRectangle(cornerRadius: 7, style: .continuous)
                .strokeBorder(pressed ? Theme.inputBorder : .clear))
            .contentShape(Rectangle())
            .opacity(enabled ? 1 : 0.45)
        }
        .buttonStyle(.plain)
        .help(title)
        .onHover { hovering = $0 }
        .animation(.spring(response: 0.35, dampingFraction: 0.85), value: open)
        .animation(.easeOut(duration: 0.15), value: hovering)
    }
}

struct InlineSummaryCard: View {
    let state: AppModel.InlineSummary
    let messageCount: Int
    let onClose: () -> Void
    let onRetry: () -> Void

    var body: some View {
        VStack(alignment: .leading, spacing: 6) {
            HStack(spacing: 7) {
                Image(systemName: "sparkles").font(.ui(size: 12, weight: .medium)).foregroundStyle(Theme.ai)
                ShimmerText(text: "Summary", active: state == .loading)
                Text("· \(messageCount) messages")
                    .font(.ui(size: 11.5)).monospacedDigit().foregroundStyle(Theme.textQuaternary)
                Spacer(minLength: 0)
                if case .done(let text) = state {
                    IconButton(symbol: "doc.on.doc", help: "Copy") {
                        NSPasteboard.general.clearContents()
                        NSPasteboard.general.setString(text, forType: .string)
                    }
                }
                IconButton(symbol: "xmark", help: "Close", action: onClose)
            }
            switch state {
            case .loading:
                Text("Reading the conversation…")
                    .font(.ui(size: 13)).foregroundStyle(Theme.textTertiary)
            case .done(let text):
                Text((try? AttributedString(markdown: text, options: .init(interpretedSyntax: .inlineOnlyPreservingWhitespace))) ?? AttributedString(text))
                    .font(.ui(size: 13))
                    .lineSpacing(3)
                    .foregroundStyle(Theme.textSecondary)
                    .textSelection(.enabled)
                    .fixedSize(horizontal: false, vertical: true)
            case .failed(let message):
                HStack(spacing: 8) {
                    Text(message).font(.ui(size: 12.5)).foregroundStyle(Theme.destructive).lineLimit(2)
                    Button("Try again", action: onRetry).buttonStyle(.plain)
                        .font(.ui(size: 12.5, weight: .medium)).foregroundStyle(Theme.textPrimary)
                }
            }
        }
        .padding(.horizontal, 12)
        .padding(.vertical, 10)
        .background(RoundedRectangle(cornerRadius: 10, style: .continuous)
            .fill(LinearGradient(colors: [Theme.ai.opacity(0.09), Theme.ai.opacity(0.015)], startPoint: .top, endPoint: .bottom)))
        .overlay(RoundedRectangle(cornerRadius: 10, style: .continuous).strokeBorder(Theme.ai.opacity(0.22)))
    }
}

struct ShimmerText: View {
    let text: String
    var active = true
    @Environment(\.accessibilityReduceMotion) private var reduceMotion

    var body: some View {
        let label = Text(text).font(.ui(size: 11.5, weight: .semibold))
        if active && !reduceMotion {
            TimelineView(.animation(minimumInterval: 1 / 30)) { tl in
                let phase = tl.date.timeIntervalSinceReferenceDate.truncatingRemainder(dividingBy: 2.4) / 2.4
                label.foregroundStyle(LinearGradient(
                    stops: [.init(color: Theme.ai, location: max(0, phase - 0.25)),
                            .init(color: Theme.textPrimary, location: phase),
                            .init(color: Theme.ai, location: min(1, phase + 0.25))],
                    startPoint: .leading, endPoint: .trailing))
            }
        } else {
            label.foregroundStyle(Theme.ai)
        }
    }
}

struct SourceDot: View {
    let info: SourceInfo
    var size: CGFloat = 30
    @State private var hovering = false

    var body: some View {
        Circle()
            .fill(Color(hexString: info.colorHex))
            .frame(width: size, height: size)
            .overlay(Image(systemName: info.symbol).font(.system(size: size * 0.42, weight: .bold)).foregroundStyle(.white))
            .overlay(Circle().strokeBorder(.white.opacity(0.15)))
            .scaleEffect(hovering ? 1.08 : 1)
            .animation(.spring(response: 0.3, dampingFraction: 0.6), value: hovering)
            .onHover { hovering = $0 }
    }
}

struct GhostButtonStyle: ButtonStyle {
    func makeBody(configuration: ButtonStyleConfiguration) -> some View {
        GhostButton(configuration: configuration)
    }

    private struct GhostButton: View {
        let configuration: ButtonStyleConfiguration
        @State private var hovering = false

        var body: some View {
            configuration.label
                .font(.ui(size: 12, weight: .medium))
                .foregroundStyle(hovering ? Theme.textPrimary : Theme.textSecondary)
                .padding(.horizontal, 8)
                .frame(height: 24 * Zoom.shared.factor)
                .background(RoundedRectangle(cornerRadius: 7, style: .continuous).fill(hovering ? Theme.selected : .clear))
                .scaleEffect(configuration.isPressed ? 0.96 : 1)
                .onHover { hovering = $0 }
        }
    }
}

struct EmojiPopover: View {
    let matches: [EmojiMatch]
    let query: String
    let selected: Int
    let onHover: (Int) -> Void
    let onPick: (EmojiMatch) -> Void

    var body: some View {
        let z = Zoom.shared.factor
        VStack(alignment: .leading, spacing: 1) {
            Text("Emoji matching :\(query)")
                .font(.ui(size: 11, weight: .medium))
                .foregroundStyle(Theme.textQuaternary)
                .padding(.horizontal, 10)
                .padding(.top, 8)
                .padding(.bottom, 4)
            ForEach(Array(matches.enumerated()), id: \.element) { i, m in
                HStack(spacing: 10) {
                    Text(m.emoji).font(.system(size: 18 * z))
                    Text(":\(m.name):")
                        .font(.ui(size: 12.5, weight: i == selected ? .medium : .regular))
                        .foregroundStyle(i == selected ? Theme.textPrimary : Theme.textSecondary)
                        .lineLimit(1)
                    Spacer(minLength: 8)
                    if i == selected { KeyHint(text: "⇥") }
                }
                .padding(.horizontal, 10)
                .frame(height: 30 * z)
                .background(RoundedRectangle(cornerRadius: 7, style: .continuous).fill(i == selected ? Theme.selected : .clear))
                .contentShape(Rectangle())
                .onHover { if $0 { onHover(i) } }
                .onTapGesture { onPick(m) }
            }
        }
        .padding(4)
        .frame(width: 280 * z, alignment: .leading)
        .background(RoundedRectangle(cornerRadius: 11, style: .continuous).fill(.regularMaterial))
        .background(RoundedRectangle(cornerRadius: 11, style: .continuous).fill(Theme.raised.opacity(0.6)))
        .overlay(RoundedRectangle(cornerRadius: 11, style: .continuous).strokeBorder(Theme.inputBorder))
        .shadow(color: .black.opacity(0.35), radius: 18, y: 10)
        .animation(.easeOut(duration: 0.12), value: selected)
    }
}
