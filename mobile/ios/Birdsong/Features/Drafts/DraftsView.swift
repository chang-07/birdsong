import SwiftUI

struct DraftsView: View {
    @State private var vm: DraftsViewModel
    @State private var editing: Draft?
    @State private var confirmDiscard: Draft?

    init(service: any BirdsongService) {
        _vm = State(initialValue: DraftsViewModel(service: service))
    }

    var body: some View {
        NavigationStack {
            ScrollView {
                LazyVStack(spacing: 14) {
                    if let error = vm.errorMessage {
                        ErrorBanner(message: error) { vm.errorMessage = nil }
                    }
                    if !vm.drafts.isEmpty {
                        Text("Nothing is sent until you approve it.")
                            .font(.footnote)
                            .foregroundStyle(Palette.text3)
                            .frame(maxWidth: .infinity, alignment: .leading)
                    }
                    ForEach(vm.drafts) { draft in
                        DraftCard(draft: draft, isBusy: vm.busy.contains(draft.id),
                                  onDiscard: { confirmDiscard = draft },
                                  onEdit: { editing = draft },
                                  onApprove: { Task { await vm.approve(draft) } })
                    }
                }
                .padding(16)
            }
            .background(Palette.page)
            .overlay { emptyState }
            .navigationTitle("Drafts to approve")
            .refreshable { await vm.load() }
            .task { if !vm.hasLoaded { await vm.load() } }
            .task { await vm.observe() }
            .sheet(item: $editing) { draft in
                DraftEditor(draft: draft) { text in
                    Task { await vm.approve(draft, editedBody: text) }
                }
            }
            .confirmationDialog("Discard this draft?", isPresented: Binding(
                get: { confirmDiscard != nil }, set: { if !$0 { confirmDiscard = nil } }
            ), titleVisibility: .visible, presenting: confirmDiscard) { draft in
                Button("Discard Draft", role: .destructive) { Task { await vm.discard(draft) } }
            } message: { draft in
                Text("The reply to \(draft.recipient) is deleted and not sent.")
            }
        }
    }

    @ViewBuilder private var emptyState: some View {
        if vm.isLoading && vm.drafts.isEmpty {
            ProgressView()
        } else if vm.hasLoaded && vm.drafts.isEmpty {
            ContentUnavailableView("No drafts to approve", systemImage: "checkmark.bubble",
                                   description: Text("When the assistant writes a reply, it waits here for you."))
        }
    }
}

struct DraftCard: View {
    let draft: Draft
    var isBusy = false
    let onDiscard: () -> Void
    let onEdit: () -> Void
    let onApprove: () -> Void
    var now: Date = .now
    @Environment(\.accent) private var accent

    var body: some View {
        VStack(alignment: .leading, spacing: 12) {
            header
            if draft.kind == .email {
                emailPreview
            } else {
                HStack {
                    Spacer(minLength: 40)
                    Text(draft.body)
                        .padding(.horizontal, 12)
                        .padding(.vertical, 8)
                        .background(accent.bubbleOut, in: RoundedRectangle(cornerRadius: 18, style: .continuous))
                }
                .accessibilityElement(children: .combine)
            }
            HStack(spacing: 10) {
                Button("Discard", role: .destructive, action: onDiscard)
                    .buttonStyle(.bordered)
                Spacer()
                Button("Edit", action: onEdit).buttonStyle(.bordered)
                Button(action: onApprove) {
                    if isBusy { ProgressView() } else { Text("Approve & Send") }
                }
                .buttonStyle(.borderedProminent)
                .accessibilityHint("Sends this reply from your Mac.")
            }
            .disabled(isBusy)
            .controlSize(.regular)
        }
        .padding(14)
        .background(Palette.raised, in: RoundedRectangle(cornerRadius: 16, style: .continuous))
        .overlay {
            // Dashed accent border, like drafts on the Mac.
            RoundedRectangle(cornerRadius: 16, style: .continuous)
                .strokeBorder(accent.color.opacity(0.5), style: StrokeStyle(lineWidth: 1.5, dash: [6, 4]))
        }
    }

    private var header: some View {
        HStack(alignment: .top, spacing: 10) {
            AvatarView(name: draft.recipient, handle: draft.to.first ?? draft.conversationID, source: draft.source)
            VStack(alignment: .leading, spacing: 2) {
                Text(draft.recipient).font(.headline).lineLimit(1)
                Text("\(draft.source.displayName) · \(draft.accountLabel)")
                    .font(.caption).foregroundStyle(Palette.text3)
                Label("Written by \(draft.origin.label) · \(Formatting.age(of: draft.createdAt, now: now))",
                      systemImage: draft.origin == .autoDraft ? "wand.and.stars" : "sparkles")
                    .font(.caption).foregroundStyle(accent.color)
            }
        }
        .accessibilityElement(children: .combine)
    }

    private var emailPreview: some View {
        VStack(alignment: .leading, spacing: 4) {
            if !draft.to.isEmpty { field("To", draft.to.joined(separator: ", ")) }
            if !draft.cc.isEmpty { field("Cc", draft.cc.joined(separator: ", ")) }
            if let s = draft.subject { field("Subject", s) }
            Divider().padding(.vertical, 4)
            Text(draft.body).font(.body).foregroundStyle(Palette.text)
        }
        .accessibilityElement(children: .combine)
    }

    private func field(_ name: String, _ value: String) -> some View {
        (Text("\(name): ").foregroundStyle(Palette.text3) + Text(value).foregroundStyle(Palette.text))
            .font(.subheadline)
    }
}

/// Edit a draft's text, then approve it.
struct DraftEditor: View {
    let draft: Draft
    let onApprove: (String) -> Void
    @State private var text: String
    @Environment(\.dismiss) private var dismiss

    init(draft: Draft, onApprove: @escaping (String) -> Void) {
        self.draft = draft
        self.onApprove = onApprove
        _text = State(initialValue: draft.body)
    }

    var body: some View {
        NavigationStack {
            Form {
                Section {
                    LabeledContent("To", value: draft.recipient)
                    if let subject = draft.subject { LabeledContent("Subject", value: subject) }
                    LabeledContent("Written by", value: draft.origin.label)
                }
                Section("Reply") {
                    TextEditor(text: $text)
                        .frame(minHeight: 180)
                        .accessibilityLabel("Reply text")
                }
            }
            .navigationTitle("Edit Draft")
            .navigationBarTitleDisplayMode(.inline)
            .toolbar {
                ToolbarItem(placement: .cancellationAction) { Button("Cancel") { dismiss() } }
                ToolbarItem(placement: .confirmationAction) {
                    Button("Approve & Send") {
                        onApprove(text)
                        dismiss()
                    }
                    .disabled(text.trimmingCharacters(in: .whitespacesAndNewlines).isEmpty)
                }
            }
        }
    }
}
