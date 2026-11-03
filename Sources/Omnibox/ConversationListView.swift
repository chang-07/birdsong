import SwiftUI
import OmniboxKit

/// The unified list: every conversation from every account, newest first.
struct ConversationListView: View {
    @Bindable var model: AppModel
    @FocusState private var searchFocused: Bool

    var body: some View {
        VStack(spacing: 0) {
            searchField
            Divider().overlay(Theme.divider)

            if model.isSearching {
                searchResults
            } else {
                conversations
            }
        }
        .background(Theme.list)
    }

    private var searchField: some View {
        HStack(spacing: 6) {
            Image(systemName: "magnifyingglass")
                .font(.system(size: 11.5))
                .foregroundStyle(Theme.textTertiary)

            TextField("Search all conversations", text: $model.searchText)
                .textFieldStyle(.plain)
                .font(.omniBody)
                .foregroundStyle(Theme.textPrimary)
                .focused($searchFocused)

            if !model.searchText.isEmpty {
                Button {
                    model.searchText = ""
                } label: {
                    Image(systemName: "xmark.circle.fill")
                        .font(.system(size: 11))
                        .foregroundStyle(Theme.textTertiary)
                }
                .buttonStyle(.plain)
            }
        }
        .padding(.horizontal, 8)
        .padding(.vertical, 5)
        .background(
            RoundedRectangle(cornerRadius: Theme.radius, style: .continuous)
                .fill(Theme.hover)
        )
        .padding(.horizontal, 10)
        .padding(.vertical, 8)
    }

    @ViewBuilder
    private var conversations: some View {
        if model.items.isEmpty {
            emptyState(
                title: model.filter == .archived ? "Nothing archived" : "Inbox zero",
                subtitle: "New messages from every account land here."
            )
        } else {
            ScrollView {
                LazyVStack(spacing: 1) {
                    ForEach(model.items) { item in
                        NotionRow(
                            selected: item.id == model.selectedConversationID,
                            padding: EdgeInsets(top: 8, leading: 9, bottom: 8, trailing: 9)
                        ) {
                            model.select(item.id)
                        } content: {
                            ConversationRow(item: item)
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
                .padding(.horizontal, 6)
                .padding(.vertical, 4)
            }
            .scrollContentBackground(.hidden)
        }
    }

    @ViewBuilder
    private var searchResults: some View {
        if model.searchHits.isEmpty {
            emptyState(title: "No matches", subtitle: "Nothing found for “\(model.searchText)”.")
        } else {
            ScrollView {
                LazyVStack(spacing: 1) {
                    ForEach(model.searchHits) { hit in
                        NotionRow(
                            selected: hit.message.conversationID == model.selectedConversationID,
                            padding: EdgeInsets(top: 8, leading: 9, bottom: 8, trailing: 9)
                        ) {
                            model.select(hit.message.conversationID)
                        } content: {
                            SearchRow(hit: hit)
                        }
                    }
                }
                .padding(.horizontal, 6)
                .padding(.vertical, 4)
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

    private var unread: Bool { item.conversation.unreadCount > 0 }

    var body: some View {
        let info = SourceInfo.of(item)
        HStack(alignment: .top, spacing: 10) {
            SourceAvatar(name: info.title, handle: item.conversation.externalID, info: info, size: 36)
                .padding(.top, 1)

            VStack(alignment: .leading, spacing: 3) {
                HStack(alignment: .firstTextBaseline, spacing: 6) {
                    Text(info.title)
                        .font(unread ? .omniTitle : .omniBody)
                        .foregroundStyle(Theme.textPrimary)
                        .lineLimit(1)
                    Spacer(minLength: 4)
                    Text(item.conversation.lastActivity.inboxLabel)
                        .font(.omniMeta)
                        .monospacedDigit()
                        .foregroundStyle(unread ? Theme.accent : Theme.textTertiary)
                }

                HStack(alignment: .top, spacing: 6) {
                    Text(preview)
                        .font(.omniMeta)
                        .foregroundStyle(unread ? Theme.textPrimary.opacity(0.8) : Theme.textSecondary)
                        .lineLimit(2)
                        .fixedSize(horizontal: false, vertical: true)
                    Spacer(minLength: 0)
                    if unread {
                        Text(item.conversation.unreadCount > 99 ? "99+" : "\(item.conversation.unreadCount)")
                            .font(.system(size: 10, weight: .semibold))
                            .monospacedDigit()
                            .foregroundStyle(.white)
                            .padding(.horizontal, 5.5)
                            .padding(.vertical, 1)
                            .background(Capsule().fill(Theme.accent))
                    }
                }

                HStack(spacing: 5) {
                    SourceTag(info: info)
                    if item.conversation.kind != .email, info.name != item.accountLabel, item.accountLabel != "Beeper", item.accountLabel != "iMessage" {
                        Text(item.accountLabel)
                            .font(.system(size: 10.5))
                            .foregroundStyle(Theme.textTertiary)
                    }
                    if item.conversation.muted {
                        Image(systemName: "bell.slash")
                            .font(.system(size: 9.5))
                            .foregroundStyle(Theme.textTertiary)
                    }
                }
                .padding(.top, 1)
            }
        }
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
                    .font(.system(size: 10.5))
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
