import SwiftUI
import OmniboxKit

/// The unified list: every conversation from every account, newest first.
struct ConversationListView: View {
    @Bindable var model: AppModel
    @FocusState private var searchFocused: Bool

    var body: some View {
        VStack(alignment: .leading, spacing: 0) {
            Text(heading)
                .font(.system(size: 20.5, weight: .semibold))
                .foregroundStyle(Theme.textPrimary)
                .lineLimit(1)
                .padding(.horizontal, Space.lg)
                .padding(.top, Space.lg)
            searchField

            if model.isSearching {
                searchResults
            } else {
                conversations
            }
        }
        .background(Theme.list)
    }

    private var heading: String {
        if let source = model.sourceFilter { return source }
        if let id = model.accountFilter, let account = model.statuses.first(where: { $0.account.id == id })?.account {
            return account.label
        }
        switch model.filter {
        case .unread: return "Unread"
        case .archived: return "Archive"
        default: return "Inbox"
        }
    }

    private var searchField: some View {
        HStack(spacing: Space.sm) {
            Image(systemName: "magnifyingglass")
                .font(.system(size: 14))
                .foregroundStyle(Theme.textSecondary)
            TextField("Search", text: $model.searchText)
                .textFieldStyle(.plain)
                .font(.system(size: 15))
                .foregroundStyle(Theme.textPrimary)
                .focused($searchFocused)
            if !model.searchText.isEmpty {
                Button {
                    model.searchText = ""
                } label: {
                    Image(systemName: "xmark.circle.fill")
                        .font(.system(size: 12.5))
                        .foregroundStyle(Theme.textTertiary)
                }
                .buttonStyle(.plain)
            }
        }
        .padding(.horizontal, Space.md)
        .frame(height: 36)
        .background(RoundedRectangle(cornerRadius: 6, style: .continuous).fill(Theme.field))
        .overlay(RoundedRectangle(cornerRadius: 6, style: .continuous)
            .strokeBorder(searchFocused ? Theme.textTertiary : Theme.inputBorder))
        .padding(.horizontal, Space.lg)
        .padding(.top, Space.md)
        .padding(.bottom, Space.lg)
    }

    @ViewBuilder
    private var conversations: some View {
        if model.items.isEmpty {
            emptyState(
                title: model.filter == .archived ? "Nothing archived" : "Inbox zero",
                subtitle: "New messages from every account land here."
            )
        } else {
            OmniScroll {
                LazyVStack(spacing: Space.sm) {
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
                .padding(.horizontal, Space.lg)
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
        VStack(alignment: .leading, spacing: Space.sm) {
            HStack(alignment: .center, spacing: Space.sm) {
                AvatarView(name: info.title, handle: item.conversation.externalID, size: 23)
                Text(info.title)
                    .font(.system(size: 15, weight: .semibold))
                    .foregroundStyle(Theme.textPrimary)
                    .lineLimit(1)
                if unread {
                    Circle().fill(Theme.accent).frame(width: 7, height: 7)
                }
                Spacer(minLength: Space.xs)
                Text(item.conversation.lastActivity.inboxLabel)
                    .font(.system(size: 13))
                    .monospacedDigit()
                    .foregroundStyle(selected ? Theme.textPrimary : Theme.textSecondary)
            }

            Text(preview)
                .font(.system(size: 14.5))
                .foregroundStyle(Theme.textSecondary)
                .lineLimit(2)
                .lineSpacing(1.5)
                .fixedSize(horizontal: false, vertical: true)

            HStack(spacing: Space.xs) {
                ShadBadge(text: item.conversation.kind == .email ? item.accountLabel : info.name,
                          variant: .secondary,
                          dot: Color(hexString: item.conversation.kind == .email ? "#A3A3A3" : info.colorHex))
                if item.conversation.unreadCount > 1 {
                    ShadBadge(text: "\(item.conversation.unreadCount) new", variant: .outline)
                }
                if item.conversation.muted {
                    ShadBadge(text: "Muted", variant: .outline)
                }
            }
        }
        .padding(Space.md)
        .frame(maxWidth: .infinity, alignment: .leading)
        .background(RoundedRectangle(cornerRadius: 8, style: .continuous)
            .fill(selected ? Theme.muted : (hovering ? Theme.hover : Theme.page)))
        .overlay(RoundedRectangle(cornerRadius: 8, style: .continuous).strokeBorder(Theme.divider))
        .contentShape(RoundedRectangle(cornerRadius: 8, style: .continuous))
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
                    .font(.system(size: 12))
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
