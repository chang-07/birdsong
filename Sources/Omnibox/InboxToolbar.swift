import SwiftUI
import OmniboxKit

extension AppModel {
    func sourceInfo(for conversation: Conversation) -> SourceInfo {
        let account = statuses.first { $0.account.id == conversation.accountID }?.account
        return SourceInfo.of(title: conversation.title, kind: conversation.kind,
                             accountLabel: account?.label ?? "", accountColor: account?.colorHex ?? "#2383E2")
    }

    func participantsLine(for conversation: Conversation) -> String {
        let me = statuses.first { $0.account.id == conversation.accountID }?.account.selfHandle
        let others = conversation.participants.filter { $0 != me }
        if conversation.kind == .matrix {
            let count = max(others.count, 1)
            return count == 1 ? "Direct message" : "\(count) participants"
        }
        let shown = others.prefix(3).joined(separator: ", ")
        return others.count > 3 ? "\(shown) +\(others.count - 3) more" : shown
    }

    var listHeading: String {
        if let id = accountFilter, let account = statuses.first(where: { $0.account.id == id })?.account {
            return account.label
        }
        switch filter {
        case .archived: return "Archive"
        case .unread: return "Unread"
        case .all: break
        }
        switch tab {
        case .inbox: return "Inbox"
        case .chats: return "Chats"
        case .mail: return "Mail"
        }
    }
}

struct InboxToolbar: View {
    @Bindable var model: AppModel
    let listWidth: CGFloat
    let threadWidth: CGFloat

    var body: some View {
        let z = Zoom.shared.factor
        HStack(spacing: 0) {
            ListHeading(model: model)
                .padding(.leading, model.sidebarHidden ? 96 : 0)
                .frame(width: listWidth, alignment: .leading)
            HStack(spacing: 10) {
                if let conversation = model.selectedConversation {
                    ThreadHeader(model: model, conversation: conversation)
                } else {
                    Spacer(minLength: 0)
                }
                ToolbarSearchField(model: model)
                    .frame(width: (threadWidth >= 720 ? 220 : 150) * z)
            }
            .padding(.leading, 18)
            .padding(.trailing, 12)
            .frame(maxWidth: .infinity)
        }
        .frame(height: 52 * z)
        .background(WindowDragArea())
        .background(Theme.page)
        .animation(.spring(response: 0.32, dampingFraction: 0.9), value: model.sidebarHidden)
    }
}

private struct ListHeading: View {
    @Bindable var model: AppModel

    var body: some View {
        HStack(alignment: .center, spacing: 7) {
            Text(model.listHeading)
                .font(.ui(size: 15, weight: .semibold))
                .tracking(-0.2)
                .foregroundStyle(Theme.textPrimary)
                .lineLimit(1)
            if model.tab == .inbox, model.filter == .all, model.inboxCount > 0 {
                Text("\(model.inboxCount) waiting")
                    .font(.ui(size: 12))
                    .monospacedDigit()
                    .foregroundStyle(Theme.textQuaternary)
                    .lineLimit(1)
            }
            Spacer(minLength: 4)
            FilterMenu(model: model)
        }
        .padding(.leading, 18)
        .padding(.trailing, 10)
    }
}

private struct FilterMenu: View {
    @Bindable var model: AppModel
    @State private var hovering = false
    @State private var open = false

    private static let options: [(FeedFilter, String)] = [(.all, "Everything"), (.unread, "Unread only"), (.archived, "Archived")]

    var body: some View {
        let active = model.filter != .all
        Button { open.toggle() } label: {
            Image(systemName: active ? "line.3.horizontal.decrease.circle.fill" : "line.3.horizontal.decrease")
                .font(.ui(size: 13, weight: .medium))
                .foregroundStyle(active || hovering || open ? Theme.textPrimary : Theme.textTertiary)
                .frame(width: 28, height: 26)
                .background(RoundedRectangle(cornerRadius: 7, style: .continuous).fill(hovering || open ? Theme.hover : .clear))
                .contentShape(Rectangle())
        }
        .buttonStyle(.plain)
        .onHover { hovering = $0 }
        .help("Filter")
        .popover(isPresented: $open, arrowEdge: .bottom) {
            VStack(alignment: .leading, spacing: 1) {
                ForEach(Self.options, id: \.0) { option in
                    FilterOption(title: option.1, on: model.filter == option.0) {
                        model.filter = option.0
                        open = false
                    }
                }
            }
            .padding(6)
            .frame(width: 180)
        }
    }
}

private struct FilterOption: View {
    let title: String
    let on: Bool
    let action: () -> Void
    @State private var hovering = false

    var body: some View {
        Button(action: action) {
            HStack(spacing: 8) {
                Image(systemName: "checkmark")
                    .font(.ui(size: 11, weight: .semibold))
                    .opacity(on ? 1 : 0)
                Text(title).font(.ui(size: 13))
                Spacer(minLength: 0)
            }
            .foregroundStyle(Theme.textPrimary)
            .padding(.horizontal, 8)
            .frame(height: 26)
            .background(RoundedRectangle(cornerRadius: 6, style: .continuous).fill(hovering ? Theme.hover : .clear))
            .contentShape(Rectangle())
        }
        .buttonStyle(.plain)
        .onHover { hovering = $0 }
    }
}

private struct ThreadHeader: View {
    @Bindable var model: AppModel
    let conversation: Conversation

    var body: some View {
        let info = model.sourceInfo(for: conversation)
        let keys = KeyBindings.shared
        HStack(spacing: 10) {
            SourceAvatar(name: info.title, handle: conversation.externalID, info: info, size: 26)
            VStack(alignment: .leading, spacing: 1) {
                Text(title(info))
                    .font(.ui(size: 13.5, weight: .semibold))
                    .foregroundStyle(Theme.textPrimary)
                    .lineLimit(1)
                Text(subtitle(info))
                    .font(.ui(size: 11.5))
                    .foregroundStyle(Theme.textTertiary)
                    .lineLimit(1)
            }
            Spacer(minLength: 8)
            HStack(spacing: 2) {
                UnfoldAction(title: "Summarize", icon: "text.alignleft", hint: keys.hint(.summarize), ai: true,
                             pressed: model.inlineSummaries[conversation.id] != nil) {
                    withAnimation(.spring(response: 0.4, dampingFraction: 0.85)) {
                        if model.inlineSummaries[conversation.id] == nil { model.summarizeInline(conversation) }
                        else { model.inlineSummaries[conversation.id] = nil }
                    }
                }
                .shortcut(.summarize)
                if conversation.kind != .email {
                    UnfoldAction(title: "Suggest reply", icon: "sparkles", hint: keys.hint(.suggestReply), ai: true,
                                 pressed: model.suggestingFor == conversation.id && model.assistant.isRunning) {
                        model.suggestReply(for: conversation)
                    }
                    .shortcut(.suggestReply)
                    .disabled(model.assistant.isRunning)
                }
                Rectangle().fill(Theme.inputBorder).frame(width: 1, height: 16).padding(.horizontal, 5)
                UnfoldAction(title: conversation.unreadCount > 0 ? "Mark read" : "Mark unread",
                             icon: conversation.unreadCount > 0 ? "checkmark" : "envelope.badge", hint: keys.hint(.toggleRead)) {
                    model.toggleRead()
                }
                UnfoldAction(title: conversation.archived ? "Move to Inbox" : "Archive",
                             icon: conversation.archived ? "tray.and.arrow.up" : "archivebox", hint: keys.hint(.archive)) {
                    model.toggleArchived()
                }
                UnfoldAction(title: conversation.muted ? "Unmute" : "Mute",
                             icon: conversation.muted ? "bell.slash" : "bell", hint: keys.hint(.mute)) {
                    model.toggleMuted()
                }
            }
            .layoutPriority(1)
        }
    }
}

private extension ThreadHeader {
    var email: Bool { conversation.kind == .email }

    func title(_ info: SourceInfo) -> String {
        guard email else { return info.title }
        let people = model.participantsLine(for: conversation)
        return people.isEmpty ? info.name : people
    }

    func subtitle(_ info: SourceInfo) -> String {
        if email { return info.name }
        return [info.name, model.participantsLine(for: conversation)].filter { !$0.isEmpty }.joined(separator: " · ")
    }
}

struct ToolbarSearchField: View {
    @Bindable var model: AppModel
    @FocusState private var focused: Bool

    var body: some View {
        HStack(spacing: 7) {
            Image(systemName: "magnifyingglass")
                .font(.ui(size: 12))
                .foregroundStyle(Theme.textTertiary)
            TextField("Search or ask", text: $model.searchText)
                .textFieldStyle(.plain)
                .font(.ui(size: 13))
                .foregroundStyle(Theme.textPrimary)
                .focused($focused)
                .onSubmit(submit)
                .onExitCommand { model.searchText = ""; focused = false }
            if !model.searchText.isEmpty {
                Button { model.searchText = "" } label: {
                    Image(systemName: "xmark.circle.fill")
                        .font(.ui(size: 11.5))
                        .foregroundStyle(Theme.textTertiary)
                }
                .buttonStyle(.plain)
            } else if !focused, let hint = KeyBindings.shared.hint(.search) {
                KeyHint(text: hint)
            }
        }
        .padding(.horizontal, 9)
        .frame(height: 28 * Zoom.shared.factor)
        .background(RoundedRectangle(cornerRadius: 8, style: .continuous).fill(Theme.field))
        .overlay(RoundedRectangle(cornerRadius: 8, style: .continuous)
            .strokeBorder(focused ? Theme.textQuaternary : Theme.inputBorder))
        .contentShape(Rectangle())
        .onTapGesture { focused = true }
        .onChange(of: model.focusSearchToken) { _, _ in focused = true }
    }

    private func submit() {
        let q = model.searchText.trimmingCharacters(in: .whitespaces)
        guard q.hasSuffix("?") || q.split(separator: " ").count > 4 else { return }
        model.searchText = ""
        model.mode = .assistant
        model.assistant.reset()
        model.assistant.send(q)
    }
}
