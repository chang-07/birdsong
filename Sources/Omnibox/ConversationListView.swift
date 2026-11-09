import SwiftUI
import OmniboxKit

/// The unified list: every conversation from every account, newest first.
struct ConversationListView: View {
    @Bindable var model: AppModel
    @Namespace private var tabSlide

    var body: some View {
        VStack(alignment: .leading, spacing: 0) {
            tabs
            if model.isSearching {
                searchResults
            } else {
                conversations
            }
        }
        .background(Theme.page)
    }

    private var tabs: some View {
        HStack(spacing: 18) {
            tab("Inbox", count: model.inboxCount, on: model.tab == .inbox && model.accountFilter == nil) {
                model.accountFilter = nil; model.tab = .inbox
            }
            tab("Chats", count: model.chatsUnread, on: model.tab == .chats && model.accountFilter == nil) {
                model.accountFilter = nil; model.tab = .chats
            }
            tab("Mail", count: model.mailUnread, on: model.tab == .mail && model.accountFilter == nil) {
                model.accountFilter = nil; model.tab = .mail
            }
            Spacer(minLength: 0)
        }
        .padding(.horizontal, 16)
        .overlay(alignment: .bottom) { Rectangle().fill(Theme.divider).frame(height: 1) }
        .animation(.spring(response: 0.32, dampingFraction: 0.85), value: model.tab)
    }

    private func tab(_ title: String, count: Int, on: Bool, action: @escaping () -> Void) -> some View {
        Button(action: action) {
            HStack(spacing: 6) {
                Text(title).font(.ui(size: 12.5, weight: .medium))
                if count > 0 {
                    Text("\(count)").font(.ui(size: 11)).monospacedDigit().foregroundStyle(Theme.textQuaternary)
                }
            }
            .foregroundStyle(on ? Theme.textPrimary : Theme.textTertiary)
            .frame(height: 34 * Zoom.shared.factor)
            .overlay(alignment: .bottom) {
                if on {
                    Capsule()
                        .fill(Theme.textPrimary)
                        .frame(height: 1.5)
                        .shadow(color: Theme.textPrimary.opacity(0.4), radius: 4)
                        .matchedGeometryEffect(id: "tab", in: tabSlide)
                }
            }
            .contentShape(Rectangle())
        }
        .buttonStyle(.plain)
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
                        .equatable()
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

private struct ConversationRow: View, Equatable {
    let item: FeedItem
    let selected: Bool
    let action: () -> Void
    @State private var hovering = false

    nonisolated static func == (a: Self, b: Self) -> Bool { a.item == b.item && a.selected == b.selected }

    private var unread: Bool { item.conversation.unreadCount > 0 }

    var body: some View {
        let info = SourceInfo.of(item)
        let z = Zoom.shared.factor
        HStack(alignment: .top, spacing: 11) {
            AvatarView(name: info.title, handle: item.conversation.externalID, size: 30)
                .padding(.top, 1)
            VStack(alignment: .leading, spacing: 2) {
                HStack(alignment: .center, spacing: 6) {
                    Text(info.title)
                        .font(.ui(size: 13, weight: unread ? .semibold : .medium))
                        .foregroundStyle(unread ? Theme.textPrimary : Theme.textSecondary)
                        .lineLimit(1)
                    SourceGlyph(info: info, email: item.conversation.kind == .email)
                    Spacer(minLength: 4)
                    Text(item.conversation.lastActivity.inboxLabel)
                        .font(.ui(size: 11.5))
                        .monospacedDigit()
                        .foregroundStyle(unread ? Theme.textSecondary : Theme.textQuaternary)
                }
                Text(preview)
                    .font(.ui(size: 12.5))
                    .foregroundStyle(unread ? Theme.textSecondary : Theme.textTertiary)
                    .lineLimit(1)
            }
        }
        .padding(.leading, 18)
        .padding(.trailing, 14)
        .padding(.vertical, 10 * z)
        .frame(maxWidth: .infinity, alignment: .leading)
        .background(selected ? Theme.selected : (hovering ? Theme.hover : Color.clear))
        .overlay(alignment: .topLeading) {
            if unread && !selected {
                Circle().fill(Theme.textPrimary).frame(width: 5, height: 5).padding(.leading, 7).padding(.top, 19 * z)
            }
        }
        .overlay(alignment: .leading) {
            if selected {
                UnevenRoundedRectangle(cornerRadii: .init(bottomTrailing: 2, topTrailing: 2))
                    .fill(Theme.textPrimary)
                    .frame(width: 2)
                    .padding(.vertical, 9)
                    .transition(.scale(scale: 0, anchor: .center).combined(with: .opacity))
            }
        }
        .overlay(alignment: .bottom) { Rectangle().fill(Theme.divider.opacity(0.6)).frame(height: 1) }
        .contentShape(Rectangle())
        .onHover { hovering = $0 }
        .onTapGesture(perform: action)
        .animation(.easeOut(duration: 0.12), value: hovering)
        .animation(.spring(response: 0.3, dampingFraction: 0.8), value: selected)
    }

    private var preview: String {
        let text = MessageText.splitReply(MessageText.plain(item.preview)).text
        return item.previewSender.isEmpty ? text : "\(item.previewSender): \(text)"
    }
}

struct SourceGlyph: View {
    let info: SourceInfo
    var email = false

    var body: some View {
        let s = 12 * Zoom.shared.factor
        RoundedRectangle(cornerRadius: 3.5, style: .continuous)
            .fill(email ? Theme.textQuaternary : Color(hexString: info.colorHex))
            .frame(width: s, height: s)
            .overlay(Image(systemName: info.symbol).font(.system(size: s * 0.55, weight: .bold)).foregroundStyle(.white))
            .opacity(0.85)
            .help(info.name)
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

enum Formatters {
    static func make(_ format: String) -> DateFormatter {
        let f = DateFormatter(); f.locale = .current; f.setLocalizedDateFormatFromTemplate(format); return f
    }
    static let time = make("hmma")
    static let weekday = make("EEE")
    static let monthDay = make("MMMd")
    static let longDay = make("EEEEMMMd")
    static let longDayYear = make("MMMdyyyy")
    static let full: DateFormatter = { let f = DateFormatter(); f.dateStyle = .medium; f.timeStyle = .short; return f }()
}

extension Date {
    var inboxLabel: String {
        let calendar = Calendar.current
        if calendar.isDateInToday(self) { return Formatters.time.string(from: self) }
        if let days = calendar.dateComponents([.day], from: self, to: Date()).day, days < 7 {
            return Formatters.weekday.string(from: self)
        }
        return Formatters.monthDay.string(from: self)
    }

    var fullLabel: String { Formatters.full.string(from: self) }
}
