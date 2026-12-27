import SwiftUI

struct ThreadView: View {
    @State private var vm: ThreadViewModel
    @State private var didScrollToEnd = false

    init(service: any BirdsongService, conversationID: String) {
        _vm = State(initialValue: ThreadViewModel(service: service, conversationID: conversationID))
    }

    var body: some View {
        ScrollViewReader { proxy in
            ScrollView {
                LazyVStack(spacing: vm.isEmail ? 12 : 4) {
                    if vm.canLoadOlder {
                        Button {
                            Task { await vm.loadOlder() }
                        } label: {
                            if vm.isLoadingOlder { ProgressView() } else { Text("Show earlier messages") }
                        }
                        .font(.footnote)
                        .padding(.vertical, 8)
                    }
                    ForEach(vm.days(), id: \.day) { group in
                        DayHeader(date: group.day)
                        ForEach(Array(group.messages.enumerated()), id: \.element.id) { index, message in
                            if vm.isEmail {
                                EmailCard(message: message)
                            } else {
                                let prev = index > 0 ? group.messages[index - 1] : nil
                                ChatBubble(message: message,
                                           showSender: (vm.conversation?.isGroup ?? false) && !message.isFromMe
                                               && prev?.sender != message.sender)
                            }
                        }
                    }
                    Color.clear.frame(height: 1).id("end")
                }
                .padding(.horizontal, 12)
                .padding(.vertical, 8)
            }
            .defaultScrollAnchor(.bottom)
            .scrollDismissesKeyboard(.interactively)
            .background(Palette.page)
            .onChange(of: vm.messages.last?.id) { _, _ in
                withAnimation { proxy.scrollTo("end", anchor: .bottom) }
            }
        }
        .safeAreaInset(edge: .bottom) {
            VStack(spacing: 0) {
                if let error = vm.errorMessage {
                    ErrorBanner(message: error) { vm.errorMessage = nil }.padding(.horizontal, 12)
                }
                Composer(vm: vm)
            }
        }
        .navigationTitle(vm.conversation?.title ?? "")
        .navigationBarTitleDisplayMode(.inline)
        .toolbar {
            if let c = vm.conversation {
                ToolbarItem(placement: .principal) {
                    VStack(spacing: 1) {
                        Text(c.title).font(.headline).lineLimit(1)
                        HStack(spacing: 4) {
                            SourceBadge(source: c.source)
                            Text(c.accountLabel).font(.caption2).foregroundStyle(Palette.text3)
                        }
                    }
                    .accessibilityElement(children: .combine)
                }
            }
        }
        .overlay { if vm.isLoading && vm.messages.isEmpty { ProgressView() } }
        .task { if vm.conversation == nil { await vm.load() } }
        .task { await vm.observe() }
    }
}

private struct DayHeader: View {
    let date: Date

    var body: some View {
        Text(Formatting.dayHeader(date, now: .now))
            .font(.caption.weight(.medium))
            .foregroundStyle(Palette.text4)
            .padding(.vertical, 10)
            .accessibilityAddTraits(.isHeader)
    }
}

/// A chat bubble as on the Mac: 18 pt corners, your own on the right in the soft accent fill.
struct ChatBubble: View {
    let message: Message
    var showSender = false
    @Environment(\.accent) private var accent
    @Environment(\.colorScheme) private var scheme

    var body: some View {
        HStack {
            if message.isFromMe { Spacer(minLength: 48) }
            VStack(alignment: message.isFromMe ? .trailing : .leading, spacing: 2) {
                if showSender {
                    Text(message.sender.name)
                        .font(.caption.weight(.semibold))
                        .foregroundStyle(SenderTint.text(message.sender.handle, dark: scheme == .dark))
                        .padding(.horizontal, 12)
                }
                Text(message.body)
                    .font(.body)
                    .foregroundStyle(Palette.text)
                    .textSelection(.enabled)
                    .padding(.horizontal, 12)
                    .padding(.vertical, 8)
                    .background(message.isFromMe ? accent.bubbleOut : Palette.bubbleIn,
                                in: RoundedRectangle(cornerRadius: 18, style: .continuous))
                HStack(spacing: 4) {
                    Text(message.sentAt.formatted(date: .omitted, time: .shortened))
                    if message.delivery == .pending { Image(systemName: "clock") }
                    if message.delivery == .failed { Image(systemName: "exclamationmark.circle").foregroundStyle(Palette.destructive) }
                }
                .font(.caption2)
                .foregroundStyle(Palette.text4)
                .padding(.horizontal, 6)
                if message.delivery == .failed, let note = message.deliveryNote {
                    Text(note)
                        .font(.caption2)
                        .foregroundStyle(Palette.destructive)
                        .multilineTextAlignment(message.isFromMe ? .trailing : .leading)
                        .padding(.horizontal, 6)
                }
            }
            if !message.isFromMe { Spacer(minLength: 48) }
        }
        .accessibilityElement(children: .ignore)
        .accessibilityLabel(accessibilityText)
    }

    private var accessibilityText: String {
        let who = message.isFromMe ? "You" : message.sender.name
        var text = "\(who), \(message.body), \(message.sentAt.formatted(date: .omitted, time: .shortened))"
        if message.delivery == .pending { text += ", sending" }
        if message.delivery == .failed { text += ", " + (message.deliveryNote ?? "not sent") }
        return text
    }
}

/// An email as a card, as the Mac shows mail threads: sender, recipients, subject, body.
struct EmailCard: View {
    let message: Message

    var body: some View {
        VStack(alignment: .leading, spacing: 10) {
            HStack(alignment: .top, spacing: 10) {
                AvatarView(name: message.sender.name, handle: message.sender.handle)
                    .scaleEffect(0.8)
                    .frame(width: 36, height: 36)
                VStack(alignment: .leading, spacing: 2) {
                    HStack(alignment: .firstTextBaseline) {
                        Text(message.isFromMe ? "You" : message.sender.name).font(.subheadline.weight(.semibold))
                        Spacer()
                        Text(message.sentAt.formatted(date: .abbreviated, time: .shortened))
                            .font(.caption).foregroundStyle(Palette.text4)
                    }
                    if !message.to.isEmpty {
                        Text("To: \(message.to.joined(separator: ", "))")
                            .font(.caption).foregroundStyle(Palette.text3).lineLimit(1)
                    }
                    if !message.cc.isEmpty {
                        Text("Cc: \(message.cc.joined(separator: ", "))")
                            .font(.caption).foregroundStyle(Palette.text3).lineLimit(1)
                    }
                }
            }
            if let subject = message.subject {
                Text(subject).font(.headline).foregroundStyle(Palette.text)
            }
            Text(message.body)
                .font(.body)
                .foregroundStyle(Palette.text)
                .textSelection(.enabled)
        }
        .padding(14)
        .frame(maxWidth: .infinity, alignment: .leading)
        .background(Palette.raised, in: RoundedRectangle(cornerRadius: 14, style: .continuous))
        .overlay(RoundedRectangle(cornerRadius: 14, style: .continuous).strokeBorder(Palette.border))
        .accessibilityElement(children: .combine)
    }
}

/// The text field and send button under a thread.
struct Composer: View {
    @Bindable var vm: ThreadViewModel
    @Environment(\.accent) private var accent
    @FocusState private var focused: Bool

    var body: some View {
        VStack(alignment: .leading, spacing: 6) {
            if vm.isEmail {
                Text(vm.replySubject).font(.caption).foregroundStyle(Palette.text3).lineLimit(1)
                    .accessibilityLabel("Subject: \(vm.replySubject)")
            }
            HStack(alignment: .bottom, spacing: 8) {
                TextField(vm.isEmail ? "Reply" : "Message", text: $vm.composerText, axis: .vertical)
                    .lineLimit(1...6)
                    .focused($focused)
                    .padding(.horizontal, 14)
                    .padding(.vertical, 9)
                    .background(Palette.field, in: RoundedRectangle(cornerRadius: 20, style: .continuous))
                    .overlay(RoundedRectangle(cornerRadius: 20, style: .continuous).strokeBorder(Palette.border))
                Button {
                    Task { await vm.send() }
                } label: {
                    Group {
                        if vm.isSending { ProgressView().tint(Palette.page) } else { Image(systemName: "arrow.up") }
                    }
                    .font(.body.weight(.bold))
                    .foregroundStyle(Palette.page)
                    .frame(width: 36, height: 36)
                    .background(vm.canSend || vm.isSending ? accent.color : Palette.text4, in: Circle())
                }
                .disabled(!vm.canSend)
                .accessibilityLabel(vm.isEmail ? "Send reply" : "Send")
            }
            Text("Sent from your Mac")
                .font(.caption2).foregroundStyle(Palette.text4)
                .frame(maxWidth: .infinity, alignment: .center)
                .accessibilityHidden(true)
        }
        .padding(.horizontal, 12)
        .padding(.top, 8)
        .padding(.bottom, 6)
        .background(.bar)
    }
}
