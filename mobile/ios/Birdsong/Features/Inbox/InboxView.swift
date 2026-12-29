import SwiftUI

struct InboxView: View {
    @State private var vm: InboxViewModel

    init(service: any BirdsongService) {
        _vm = State(initialValue: InboxViewModel(service: service))
    }

    var body: some View {
        NavigationStack {
            List {
                if let error = vm.errorMessage {
                    ErrorBanner(message: error) { vm.errorMessage = nil }
                        .listRowSeparator(.hidden)
                }
                ForEach(vm.conversations) { c in
                    NavigationLink(value: c.id) {
                        ConversationRow(conversation: c)
                    }
                    .task { await vm.rowAppeared(c) }
                    .swipeActions(edge: .leading) {
                        if c.isUnread {
                            Button("Mark as Read", systemImage: "envelope.open") { Task { await vm.markRead(c) } }
                                .tint(.accentColor)
                        }
                    }
                    .swipeActions(edge: .trailing) {
                        Button(c.isArchived ? "Unarchive" : "Archive", systemImage: c.isArchived ? "tray.and.arrow.up" : "archivebox") {
                            Task { await vm.toggleArchived(c) }
                        }
                        .tint(Palette.text3)
                        Button(c.isMuted ? "Unmute" : "Mute", systemImage: c.isMuted ? "bell" : "bell.slash") {
                            Task { await vm.toggleMuted(c) }
                        }
                        .tint(Palette.amber)
                    }
                }
                if vm.isLoadingMore {
                    ProgressView().frame(maxWidth: .infinity).listRowSeparator(.hidden)
                }
            }
            .listStyle(.plain)
            .overlay { emptyState }
            .navigationTitle(vm.filter.label)
            .toolbar {
                ToolbarItem(placement: .principal) {
                    Picker("Show", selection: Binding(get: { vm.filter }, set: { f in Task { await vm.setFilter(f) } })) {
                        ForEach(ConversationFilter.allCases) { Text($0.label).tag($0) }
                    }
                    .pickerStyle(.segmented)
                    .frame(maxWidth: 280)
                }
            }
            .navigationBarTitleDisplayMode(.inline)
            .navigationDestination(for: String.self) { id in
                ThreadView(service: vm.service, conversationID: id)
            }
            .refreshable { await vm.reload() }
            .task { if !vm.hasLoaded { await vm.reload() } }
            .task { await vm.observe() }
        }
    }

    @ViewBuilder private var emptyState: some View {
        if vm.isLoading && vm.conversations.isEmpty {
            ProgressView()
        } else if vm.hasLoaded && vm.conversations.isEmpty {
            ContentUnavailableView {
                Label(emptyTitle, systemImage: vm.filter == .archived ? "archivebox" : "tray")
            } description: {
                Text(vm.filter == .unread ? "You have read everything." : "New conversations from your Mac show here.")
            }
        }
    }

    private var emptyTitle: String {
        switch vm.filter {
        case .inbox: "No conversations"
        case .unread: "No unread conversations"
        case .archived: "Nothing archived"
        }
    }
}

struct ConversationRow: View {
    let conversation: Conversation
    var now: Date = .now
    @Environment(\.accent) private var accent

    var body: some View {
        let c = conversation
        HStack(alignment: .top, spacing: 12) {
            AvatarView(name: c.title, handle: c.participants.first?.handle ?? c.id, source: c.source, isGroup: c.isGroup)
            VStack(alignment: .leading, spacing: 3) {
                HStack(alignment: .firstTextBaseline, spacing: 6) {
                    Text(c.title)
                        .font(.body.weight(c.isUnread ? .semibold : .regular))
                        .foregroundStyle(Palette.text)
                        .lineLimit(1)
                    if c.isMuted {
                        Image(systemName: "bell.slash.fill").font(.caption2).foregroundStyle(Palette.text4)
                    }
                    Spacer(minLength: 4)
                    Text(Formatting.listTimestamp(c.lastActivity, now: now))
                        .font(.caption)
                        .foregroundStyle(c.isUnread ? accent.color : Palette.text4)
                }
                HStack(alignment: .top, spacing: 6) {
                    Text(c.snippet)
                        .font(.subheadline)
                        .foregroundStyle(c.isUnread ? Palette.text2 : Palette.text3)
                        .lineLimit(2)
                    Spacer(minLength: 4)
                    if c.isUnread { UnreadBadge(count: c.unreadCount) }
                }
            }
        }
        .padding(.vertical, 4)
        .accessibilityElement(children: .ignore)
        .accessibilityLabel(accessibilityText)
    }

    private var accessibilityText: String {
        let c = conversation
        var parts = [c.title, c.source.displayName]
        if c.isUnread { parts.append("\(c.unreadCount) unread") }
        if c.isMuted { parts.append("muted") }
        parts.append(Formatting.listTimestamp(c.lastActivity, now: now))
        parts.append(c.snippet)
        return parts.joined(separator: ", ")
    }
}
