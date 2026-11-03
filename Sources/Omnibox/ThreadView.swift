import SwiftUI
import OmniboxKit

struct ThreadView: View {
    @Bindable var model: AppModel
    @State private var draft = ""
    @FocusState private var composerFocused: Bool

    var body: some View {
        Group {
            if let conversation = model.selectedConversation {
                VStack(spacing: 0) {
                    header(conversation)
                    Divider().overlay(Theme.divider)
                    transcript(conversation)
                    composer
                }
                .navigationTitle(source(conversation).title)
                .onChange(of: conversation.id) { _, _ in draft = "" }
            } else {
                emptyState
            }
        }
        .background(Theme.page)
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
                .font(.system(size: 26, weight: .light))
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
            SourceAvatar(name: info.title, handle: conversation.externalID, info: info, size: 34)

            VStack(alignment: .leading, spacing: 1) {
                Text(info.title)
                    .font(.system(size: 15, weight: .semibold))
                    .foregroundStyle(Theme.textPrimary)
                    .lineLimit(1)

                HStack(spacing: 6) {
                    SourceTag(info: info)
                    Text(subtitle(for: conversation))
                        .font(.omniMeta)
                        .foregroundStyle(Theme.textTertiary)
                        .lineLimit(1)
                }
            }
            Spacer()
        }
        .padding(.horizontal, 20)
        .padding(.vertical, 10)
        .toolbar {
            ToolbarItemGroup {
                Button {
                    model.toggleRead()
                } label: {
                    Label(conversation.unreadCount > 0 ? "Mark as Read" : "Mark as Unread",
                          systemImage: conversation.unreadCount > 0 ? "envelope.open" : "envelope.badge")
                }
                Button {
                    model.toggleArchived()
                } label: {
                    Label(conversation.archived ? "Move to Inbox" : "Archive",
                          systemImage: conversation.archived ? "tray.and.arrow.up" : "archivebox")
                }
                Button {
                    model.toggleMuted()
                } label: {
                    Label(conversation.muted ? "Unmute" : "Mute",
                          systemImage: conversation.muted ? "bell.slash" : "bell")
                }
            }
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
            ScrollView {
                LazyVStack(alignment: .leading, spacing: 0) {
                    ForEach(days(from: model.selectedMessages)) { day in
                        DayDivider(date: day.date)
                        ForEach(day.groups) { group in
                            if conversation.kind == .email {
                                EmailGroup(group: group, threadTitle: conversation.title)
                            } else {
                                ChatGroup(group: group)
                            }
                        }
                    }
                }
                .padding(.horizontal, 22)
                .padding(.vertical, 12)
                .frame(maxWidth: .infinity, alignment: .leading)
            }
            .scrollContentBackground(.hidden)
            .defaultScrollAnchor(.bottom)
            // scrollTo must never run inside the update transaction that
            // changed the content — AppKit treats it as layout recursion and
            // traps. Everything defers to after the pass completes.
            .onChange(of: model.selectedMessages.count) { _, _ in
                Task { @MainActor in scrollToEnd(proxy, animated: true) }
            }
            .onChange(of: conversation.id) { _, _ in
                Task { @MainActor in
                    try? await Task.sleep(for: .milliseconds(80))
                    scrollToEnd(proxy, animated: false)
                }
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
    private func days(from messages: [Message]) -> [DaySection] {
        let calendar = Calendar.current
        var sections: [DaySection] = []

        for message in messages {
            let day = calendar.startOfDay(for: message.sentAt)

            if var section = sections.last, calendar.isDate(section.date, inSameDayAs: day) {
                if var group = section.groups.last,
                   group.senderHandle == message.senderHandle,
                   group.outbound == message.outbound,
                   message.sentAt.timeIntervalSince(group.messages.last?.sentAt ?? .distantPast) < 420 {
                    group.messages.append(message)
                    section.groups[section.groups.count - 1] = group
                } else {
                    section.groups.append(MessageGroup(
                        id: message.id, senderName: message.senderName,
                        senderHandle: message.senderHandle, outbound: message.outbound,
                        startedAt: message.sentAt, messages: [message]
                    ))
                }
                sections[sections.count - 1] = section
            } else {
                sections.append(DaySection(
                    id: day.description, date: day,
                    groups: [MessageGroup(
                        id: message.id, senderName: message.senderName,
                        senderHandle: message.senderHandle, outbound: message.outbound,
                        startedAt: message.sentAt, messages: [message]
                    )]
                ))
            }
        }
        return sections
    }

    // MARK: - Composer

    private var composer: some View {
        VStack(spacing: 0) {
            Divider().overlay(Theme.divider)

            HStack(alignment: .bottom, spacing: 9) {
                TextField("Message…", text: $draft, axis: .vertical)
                    .textFieldStyle(.plain)
                    .font(.system(size: 14))
                    .foregroundStyle(Theme.textPrimary)
                    .lineLimit(1...8)
                    .padding(.horizontal, 13)
                    .padding(.vertical, 8)
                    .background(
                        RoundedRectangle(cornerRadius: 18, style: .continuous).fill(Theme.field)
                    )
                    .overlay(
                        RoundedRectangle(cornerRadius: 18, style: .continuous)
                            .stroke(Theme.divider, lineWidth: 1)
                    )
                    .focused($composerFocused)
                    .onSubmit(sendDraft)

                Button(action: sendDraft) {
                    if model.isSending {
                        ProgressView().controlSize(.small)
                            .frame(width: 30, height: 30)
                    } else {
                        Image(systemName: "arrow.up")
                            .font(.system(size: 13, weight: .semibold))
                            .foregroundStyle(.white)
                            .frame(width: 30, height: 30)
                            .background(
                                Circle()
                                    .fill(Theme.accentGradient)
                                    .opacity(canSend ? 1 : 0.35)
                            )
                    }
                }
                .buttonStyle(.plain)
                .keyboardShortcut(.return, modifiers: .command)
                .disabled(!canSend)
            }
            .padding(.horizontal, 22)
            .padding(.vertical, 10)
        }
    }

    private var canSend: Bool {
        !draft.trimmingCharacters(in: .whitespacesAndNewlines).isEmpty && !model.isSending
    }

    private func sendDraft() {
        guard canSend else { return }
        let body = draft
        draft = ""
        model.send(body)
    }
}

// MARK: - Day divider

private struct DayDivider: View {
    let date: Date

    var body: some View {
        HStack(spacing: 10) {
            Rectangle().fill(Theme.divider).frame(height: 1)
            Text(label)
                .font(.system(size: 11, weight: .medium))
                .foregroundStyle(Theme.textSecondary)
                .fixedSize()
                .padding(.horizontal, 9)
                .padding(.vertical, 3)
                .background(Capsule().fill(Theme.hover))
            Rectangle().fill(Theme.divider).frame(height: 1)
        }
        .padding(.vertical, 12)
    }

    private var label: String {
        let calendar = Calendar.current
        if calendar.isDateInToday(date) { return "Today" }
        if calendar.isDateInYesterday(date) { return "Yesterday" }
        let formatter = DateFormatter()
        formatter.dateFormat = calendar.isDate(date, equalTo: Date(), toGranularity: .year)
            ? "EEEE, MMM d" : "MMM d, yyyy"
        return formatter.string(from: date)
    }
}

// MARK: - Chat rendering

private struct ChatGroup: View {
    let group: ThreadView.MessageGroup

    var body: some View {
        HStack(alignment: .top, spacing: 9) {
            if group.outbound {
                Spacer(minLength: 60)
                VStack(alignment: .trailing, spacing: 2.5) {
                    ForEach(group.messages) { message in
                        ChatBubble(message: message, outbound: true)
                            .id(message.id)
                    }
                    Text(group.messages.last?.sentAt.clockLabel ?? "")
                        .font(.system(size: 10))
                        .foregroundStyle(Theme.textTertiary)
                        .padding(.trailing, 3)
                }
            } else {
                AvatarView(name: group.senderName, handle: group.senderHandle, size: 32)
                VStack(alignment: .leading, spacing: 2.5) {
                    HStack(spacing: 6) {
                        Text(group.senderName)
                            .font(.system(size: 13, weight: .semibold))
                            .foregroundStyle(Theme.senderColor(for: group.senderHandle))
                        Text(group.startedAt.clockLabel)
                            .font(.system(size: 10.5))
                            .foregroundStyle(Theme.textTertiary)
                    }
                    ForEach(group.messages) { message in
                        ChatBubble(message: message, outbound: false)
                            .id(message.id)
                    }
                }
                Spacer(minLength: 60)
            }
        }
        .padding(.vertical, 4)
    }
}

private struct ChatBubble: View {
    let message: Message
    let outbound: Bool

    /// Media messages carry the filename as their body; showing it above the
    /// image is just noise.
    private var parts: (quote: String?, text: String) {
        MessageText.splitReply(MessageText.plain(message.body))
    }

    private var text: String { parts.text }

    private var showsBody: Bool {
        !text.isEmpty
            && !message.attachments.contains { $0.filename == text }
    }

    var body: some View {
        VStack(alignment: .leading, spacing: 5) {
            if let quote = parts.quote {
                ReplyQuote(text: quote, outbound: outbound)
            }
            if showsBody {
                if text.isEmojiOnly && parts.quote == nil {
                    Text(text)
                        .font(.system(size: 36))
                } else {
                    Text(text)
                        .font(.system(size: 14.5))
                        .lineSpacing(3)
                        .foregroundStyle(outbound ? .white : Theme.textPrimary)
                        .textSelection(.enabled)
                        .fixedSize(horizontal: false, vertical: true)
                }
            }

            if !message.attachments.isEmpty {
                AttachmentChips(attachments: message.attachments, tinted: outbound)
            }
        }
        .padding(.horizontal, bare ? 2 : 11)
        .padding(.vertical, bare ? 0 : 7)
        .background {
            if !bare {
                if outbound {
                    RoundedRectangle(cornerRadius: 15, style: .continuous)
                        .fill(Theme.accentGradient)
                } else {
                    RoundedRectangle(cornerRadius: 15, style: .continuous)
                        .fill(Theme.bubbleIncoming)
                        .overlay(
                            RoundedRectangle(cornerRadius: 15, style: .continuous)
                                .stroke(Theme.divider, lineWidth: 0.5)
                        )
                }
            }
        }
        .frame(maxWidth: 640, alignment: outbound ? .trailing : .leading)
    }

    private var bare: Bool { text.isEmojiOnly && parts.quote == nil }
}

// MARK: - Email rendering

/// Mail keeps a document register: a full header per message, the body on an
/// open card, subjects surfaced when they differ from the thread's.
private struct EmailGroup: View {
    let group: ThreadView.MessageGroup
    let threadTitle: String

    var body: some View {
        ForEach(group.messages) { message in
            HStack(alignment: .top, spacing: 10) {
                AvatarView(name: message.senderName, handle: message.senderHandle, size: 30)

                VStack(alignment: .leading, spacing: 4) {
                    HStack(spacing: 7) {
                        Text(message.senderName)
                            .font(.system(size: 13, weight: .semibold))
                            .foregroundStyle(Theme.textPrimary)
                        if message.outbound {
                            Text("You")
                                .font(.system(size: 9.5, weight: .medium))
                                .foregroundStyle(Theme.accent)
                                .padding(.horizontal, 5)
                                .padding(.vertical, 1.5)
                                .background(
                                    RoundedRectangle(cornerRadius: 3, style: .continuous)
                                        .fill(Theme.accent.opacity(0.13))
                                )
                        }
                        Spacer()
                        Text(message.sentAt.clockLabel)
                            .font(.system(size: 10.5))
                            .foregroundStyle(Theme.textTertiary)
                    }

                    if let subject = message.subject,
                       MIMEParser.normalizeSubject(subject) != threadTitle {
                        Text(subject)
                            .font(.omniTitle)
                            .foregroundStyle(Theme.textPrimary)
                    }

                    Text(message.body)
                        .font(.system(size: 14))
                        .lineSpacing(3.5)
                        .foregroundStyle(Theme.textPrimary)
                        .textSelection(.enabled)
                        .fixedSize(horizontal: false, vertical: true)

                    if !message.attachments.isEmpty {
                        AttachmentChips(attachments: message.attachments, tinted: false)
                            .padding(.top, 2)
                    }
                }
            }
            .padding(12)
            .background(
                RoundedRectangle(cornerRadius: 8, style: .continuous)
                    .fill(message.outbound ? Theme.accent.opacity(0.06) : Theme.hover.opacity(0.6))
            )
            .padding(.vertical, 4)
            .id(message.id)
        }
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
                        .font(.system(size: 10.5))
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
                            .font(.system(size: 22))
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

    private var directory: AvatarDirectory { .shared }

    var body: some View {
        Group {
            if let image = directory.image(for: handle) {
                Image(nsImage: image)
                    .resizable()
                    .aspectRatio(contentMode: .fill)
                    .frame(width: size, height: size)
                    .clipShape(Circle())
            } else {
                let hue = Theme.senderHue(for: handle)
                Circle()
                    .fill(Color(hue: hue, saturation: 0.42, brightness: 0.72))
                    .frame(width: size, height: size)
                    .overlay(
                        Text(initial)
                            .font(.system(size: size * 0.44, weight: .semibold))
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
    var clockLabel: String {
        let formatter = DateFormatter()
        formatter.dateFormat = "h:mm a"
        return formatter.string(from: self)
    }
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
