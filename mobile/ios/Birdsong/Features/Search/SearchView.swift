import SwiftUI

struct SearchView: View {
    @State private var vm: SearchViewModel

    init(service: any BirdsongService) {
        _vm = State(initialValue: SearchViewModel(service: service))
    }

    var body: some View {
        NavigationStack {
            List {
                if let error = vm.errorMessage {
                    ErrorBanner(message: error) { vm.errorMessage = nil }
                }
                if !vm.conversationHits.isEmpty {
                    Section("Conversations") {
                        ForEach(vm.conversationHits) { hit in
                            NavigationLink(value: hit.conversation.id) {
                                ConversationRow(conversation: hit.conversation)
                            }
                        }
                    }
                }
                if !vm.messageHits.isEmpty {
                    Section("Messages") {
                        ForEach(vm.messageHits) { hit in
                            NavigationLink(value: hit.conversation.id) {
                                MessageHitRow(hit: hit, query: vm.searchedQuery)
                            }
                        }
                    }
                }
            }
            .listStyle(.insetGrouped)
            .overlay { emptyState }
            .navigationTitle("Search")
            .searchable(text: $vm.query, placement: .navigationBarDrawer(displayMode: .always),
                        prompt: "People, chats and mail")
            .task(id: vm.query) { await vm.search() }
            .navigationDestination(for: String.self) { id in
                ThreadView(service: vm.service, conversationID: id)
            }
        }
    }

    @ViewBuilder private var emptyState: some View {
        if vm.query.trimmingCharacters(in: .whitespaces).isEmpty {
            ContentUnavailableView("Search everything", systemImage: "magnifyingglass",
                                   description: Text("Find people, chats and mail from every source on your Mac."))
        } else if vm.hits.isEmpty && !vm.isSearching && !vm.searchedQuery.isEmpty {
            ContentUnavailableView.search(text: vm.searchedQuery)
        }
    }
}

private struct MessageHitRow: View {
    let hit: SearchHit
    let query: String
    @Environment(\.accent) private var accent

    var body: some View {
        if let m = hit.message {
            VStack(alignment: .leading, spacing: 4) {
                HStack(spacing: 6) {
                    SourceBadge(source: hit.conversation.source)
                    Text(hit.conversation.title).font(.subheadline.weight(.semibold)).lineLimit(1)
                    Spacer()
                    Text(Formatting.listTimestamp(m.sentAt, now: .now)).font(.caption).foregroundStyle(Palette.text4)
                }
                Text(m.isFromMe ? "You" : m.sender.name).font(.caption).foregroundStyle(Palette.text3)
                Text(highlighted(m.body)).font(.subheadline).lineLimit(3)
            }
            .accessibilityElement(children: .combine)
        }
    }

    /// The message with the matched words in the accent color.
    private func highlighted(_ body: String) -> AttributedString {
        var text = AttributedString(body)
        guard !query.isEmpty else { return text }
        var searchRange = text.startIndex..<text.endIndex
        while let r = text[searchRange].range(of: query, options: [.caseInsensitive, .diacriticInsensitive]) {
            text[r].foregroundColor = accent.color
            text[r].inlinePresentationIntent = .stronglyEmphasized
            searchRange = r.upperBound..<text.endIndex
        }
        return text
    }
}
