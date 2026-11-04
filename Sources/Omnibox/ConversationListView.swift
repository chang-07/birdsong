import SwiftUI
import OmniboxKit

/// The unified list: every conversation from every account, newest first.
struct ConversationListView: View {
    @Bindable var model: AppModel
    @FocusState private var searchFocused: Bool

    var body: some View {
        VStack(alignment: .leading, spacing: 0) {
            HStack(alignment: .firstTextBaseline) {
                Text(heading)
                    .font(.ui(size: 17, weight: .semibold))
                    .foregroundStyle(Theme.textPrimary)
                    .lineLimit(1)
                Spacer()
                if model.tab == .inbox, model.inboxCount > 0 {
                    Text("\(model.inboxCount) waiting on you")
                        .font(.ui(size: 12.5))
                        .foregroundStyle(Theme.textTertiary)
                }
            }
            .padding(.horizontal, 16)
            .padding(.top, 16)
            searchField
            filterPills
            if model.isSearching {
                searchResults
            } else {
                conversations
            }
        }
        .background(Theme.list)
    }

    private var filterPills: some View {
        HStack(spacing: 6) {
            pill("Inbox", on: model.filter == .all && model.tab == .inbox && model.accountFilter == nil) {
                model.accountFilter = nil; model.filter = .all; model.tab = .inbox
            }
            pill("Chats", on: model.filter == .all && model.tab == .chats) {
                model.accountFilter = nil; model.filter = .all; model.tab = .chats
            }
            pill("Mail", on: model.filter == .all && model.tab == .mail) {
                model.accountFilter = nil; model.filter = .all; model.tab = .mail
            }
            Spacer(minLength: 0)
        }
        .padding(.horizontal, 16)
        .padding(.bottom, 10)
    }

    private func pill(_ title: String, on: Bool, action: @escaping () -> Void) -> some View {
        Button(action: action) {
            Text(title)
                .font(.ui(size: 13, weight: on ? .semibold : .regular))
                .foregroundStyle(on ? Theme.primaryForeground : Theme.textSecondary)
                .padding(.horizontal, 12 * Zoom.shared.factor)
                .padding(.vertical, 5 * Zoom.shared.factor)
                .background(Capsule().fill(on ? Theme.primary : Color.clear))
                .overlay(Capsule().strokeBorder(on ? Color.clear : Theme.inputBorder))
                .contentShape(Capsule())
        }
        .buttonStyle(.plain)
    }

    private var heading: String {
        if let id = model.accountFilter, let account = model.statuses.first(where: { $0.account.id == id })?.account {
            return account.label
        }
        if model.filter == .archived { return "Archive" }
        switch model.tab {
        case .inbox: return "Inbox"
        case .chats: return "Chats"
        case .mail: return "Mail"
        }
    }

    private var searchField: some View {
        HStack(spacing: 8) {
            Image(systemName: "magnifyingglass")
                .font(.ui(size: 13))
                .foregroundStyle(Theme.textTertiary)
            TextField("Search or ask", text: $model.searchText)
                .textFieldStyle(.plain)
                .font(.ui(size: 14))
                .foregroundStyle(Theme.textPrimary)
                .focused($searchFocused)
                .onSubmit {
                    let q = model.searchText.trimmingCharacters(in: .whitespaces)
                    if q.hasSuffix("?") || q.split(separator: " ").count > 4 {
                        model.searchText = ""
                        model.mode = .assistant
                        model.assistant.reset()
                        model.assistant.send(q)
                    }
                }
            if !model.searchText.isEmpty {
                Button {
                    model.searchText = ""
                } label: {
                    Image(systemName: "xmark.circle.fill")
                        .font(.ui(size: 12))
                        .foregroundStyle(Theme.textTertiary)
                }
                .buttonStyle(.plain)
            }
        }
        .padding(.horizontal, 14)
        .frame(height: 36 * Zoom.shared.factor)
        .background(Capsule().fill(Theme.field))
        .overlay(Capsule().strokeBorder(searchFocused ? Theme.textTertiary : Theme.inputBorder))
        .padding(.horizontal, 16)
        .padding(.top, 12)
        .padding(.bottom, 10)
    }

    @ViewBuilder
    private var conversations: some View {
        if model.items.isEmpty {
            emptyState(
                title: model.filter == .archived ? "Nothing archived" : (model.tab == .inbox ? "Nobody is waiting on you" : "Nothing here yet"),
                subtitle: model.tab == .inbox ? "Conversations leave the inbox once you reply. Chats and Mail keep everything." : "New messages from every account land here."
            )
        } else {
            OmniScroll {
                LazyVStack(spacing: 0) {
                    ForEach(model.items) { item in
                        ConversationRow(item: item, selected: item.id == model.selectedConversationID) {
                            model.select(item.id)
                        }
                        .contextMenu {
                            Button(item.conversation.unreadCount > 0 ? "Mark as Read" : "Mark as Unread") {
                                model.select(item.id)
                                model.toggleRead()
                            }
                            Button(item.conversation.archived ? "Move to Inbox" : "Archive") {
                                model.select(item.id)
                                model.toggleArchived()
                            }
                            Button(item.conversation.muted ? "Unmute" : "Mute") {
                                model.select(item.id)
                                model.toggleMuted()
                            }
                        }
                    }
                }
                .padding(.bottom, Space.lg)
            }
            .scrollContentBackground(.hidden)
        }
    }

    @ViewBuilder
    private var searchResults: some View {
        if model.searchHits.isEmpty {
            emptyState(title: "No matches", subtitle: "Nothing found for “\(model.searchText)”.")
        } else {
            OmniScroll {
                LazyVStack(spacing: 1) {
                    ForEach(model.searchHits) { hit in
                        NotionRow(
                            selected: hit.message.conversationID == model.selectedConversationID,
                            padding: EdgeInsets(top: 9, leading: 8, bottom: 9, trailing: 8)
                        ) {
                            model.select(hit.message.conversationID)
                        } content: {
                            SearchRow(hit: hit)
                        }
                    }
                }
                .padding(.horizontal, 8)
                .padding(.vertical, 2)
            }
            .scrollContentBackground(.hidden)
        }
    }

    private func emptyState(title: String, subtitle: String) -> some View {
        VStack(spacing: 5) {
            Spacer()
            Text(title)
                .font(.omniTitle)
                .foregroundStyle(Theme.textSecondary)
            Text(subtitle)
                .font(.omniMeta)
                .foregroundStyle(Theme.textTertiary)
                .multilineTextAlignment(.center)
            Spacer()
        }
        .padding(.horizontal, 24)
        .frame(maxWidth: .infinity, maxHeight: .infinity)
    }
}

private struct ConversationRow: View {
    let item: FeedItem
    let selected: Bool
    let action: () -> Void
    @State private var hovering = false

    private var unread: Bool { item.conversation.unreadCount > 0 }

    var body: some View {
        let info = SourceInfo.of(item)
        HStack(alignment: .center, spacing: 12) {
            AvatarView(name: info.title, handle: item.conversation.externalID, size: 40)
            VStack(alignment: .leading, spacing: 3) {
                HStack(alignment: .firstTextBaseline, spacing: 8) {
                    Text(info.title)
                        .font(.ui(size: 14.5, weight: unread ? .bold : .medium))
                        .foregroundStyle(Theme.textPrimary)
                        .lineLimit(1)
                    Spacer(minLength: 4)
                    Text(item.conversation.lastActivity.inboxLabel)
                        .font(.ui(size: 12))
                        .monospacedDigit()
                        .foregroundStyle(Theme.textTertiary)
                }
                HStack(spacing: 6) {
                    Text(item.conversation.kind == .email ? item.accountLabel : info.name)
                        .font(.ui(size: 11.5))
                        .foregroundStyle(Theme.textTertiary)
                        .lineLimit(1)
                        .padding(.horizontal, 7)
                        .padding(.vertical, 1)
                        .overlay(Capsule().strokeBorder(Theme.inputBorder))
                    Text(preview)
                        .font(.ui(size: 13.5))
                        .foregroundStyle(unread ? Theme.textPrimary.opacity(0.85) : Theme.textTertiary)
                        .lineLimit(1)
                    Spacer(minLength: 0)
                    if unread {
                        Circle().fill(Theme.textPrimary).frame(width: 7, height: 7)
                    }
                }
            }
        }
        .padding(.horizontal, 16)
        .padding(.vertical, 10 * Zoom.shared.factor)
        .frame(maxWidth: .infinity, alignment: .leading)
        .background(selected ? Theme.selected : (hovering ? Theme.hover : Color.clear))
        .contentShape(Rectangle())
        .onHover { hovering = $0 }
        .onTapGesture(perform: action)
    }

    private var preview: String {
        let text = MessageText.splitReply(MessageText.plain(item.preview)).text
        return item.previewSender.isEmpty ? text : "\(item.previewSender): \(text)"
    }
}

private struct SearchRow: View {
    let hit: SearchHit

    var body: some View {
        VStack(alignment: .leading, spacing: 3) {
            HStack(alignment: .firstTextBaseline, spacing: 6) {
                Text(hit.conversationTitle.components(separatedBy: " · ").last ?? hit.conversationTitle)
                    .font(.omniTitle)
                    .foregroundStyle(Theme.textPrimary)
                    .lineLimit(1)
                Spacer(minLength: 4)
                Text(hit.message.sentAt.inboxLabel)
                    .font(.omniMeta)
                    .monospacedDigit()
                    .foregroundStyle(Theme.textTertiary)
            }

            Text(MessageText.plain(hit.message.body))
                .font(.omniMeta)
                .foregroundStyle(Theme.textSecondary)
                .lineLimit(2)
                .fixedSize(horizontal: false, vertical: true)

            HStack(spacing: 5) {
                AccountTag(label: hit.accountLabel, colorHex: hit.accountColorHex)
                Text(hit.message.senderName)
                    .font(.ui(size: 12))
                    .foregroundStyle(Theme.textTertiary)
            }
            .padding(.top, 1)
        }
    }
}

extension Date {
    /// Time for today, weekday for this week, date beyond that — the
    /// convention every mail client on this platform follows.
    var inboxLabel: String {
        let calendar = Calendar.current
        let formatter = DateFormatter()
        formatter.locale = .current

        if calendar.isDateInToday(self) {
            formatter.dateFormat = "h:mm a"
        } else if let days = calendar.dateComponents([.day], from: self, to: Date()).day, days < 7 {
            formatter.dateFormat = "EEE"
        } else {
            formatter.dateFormat = "MMM d"
        }
        return formatter.string(from: self)
    }

    var fullLabel: String {
        let formatter = DateFormatter()
        formatter.dateStyle = .medium
        formatter.timeStyle = .short
        return formatter.string(from: self)
    }
}
