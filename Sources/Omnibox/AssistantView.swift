import SwiftUI
import OmniboxKit

struct AssistantView: View {
    @Bindable var model: AppModel
    @Bindable var assistant: AssistantModel
    @State private var draft = ""
    @FocusState private var focused: Bool

    private let suggestions = [
        "What's unread that actually needs a reply?",
        "Summarize my mail from today",
        "Catch me up on iMessage",
        "Anything important on Instagram or Discord?",
    ]

    private var pending: [OutboxItem] { model.outboxItems.filter { $0.status == .pending } }

    var body: some View {
        VStack(spacing: 0) {
            ScrollViewReader { proxy in
                ScrollView {
                    VStack(alignment: .leading, spacing: 22) {
                        if assistant.turns.isEmpty { welcome }
                        ForEach(assistant.turns) { turn in
                            TurnView(turn: turn, running: assistant.isRunning && turn.id == assistant.turns.last?.id)
                                .id(turn.id)
                        }
                        if !pending.isEmpty {
                            VStack(alignment: .leading, spacing: 8) {
                                Text("Waiting for your approval")
                                    .font(.system(size: 12, weight: .medium))
                                    .foregroundStyle(Theme.textSecondary)
                                ForEach(pending) { DraftCard(item: $0, model: model) }
                            }
                            .id("pending")
                        }
                    }
                    .frame(maxWidth: 680, alignment: .leading)
                    .padding(.horizontal, 24)
                    .padding(.top, 28)
                    .padding(.bottom, 24)
                    .frame(maxWidth: .infinity)
                }
                .scrollContentBackground(.hidden)
                .onChange(of: assistant.turns.last?.text) { _, _ in
                    withAnimation(.easeOut(duration: 0.15)) { proxy.scrollTo(assistant.turns.last?.id, anchor: .bottom) }
                }
                .onChange(of: pending.count) { _, n in
                    if n > 0 { withAnimation { proxy.scrollTo("pending", anchor: .bottom) } }
                }
            }
            composer
        }
        .background(Theme.page)
        .navigationTitle("Assistant")
        .toolbar {
            ToolbarItem(placement: .navigation) {
                HStack(spacing: 7) {
                    Image(systemName: "sparkles")
                        .font(.system(size: 11, weight: .semibold))
                        .foregroundStyle(Theme.accent)
                    Text("Assistant")
                        .font(.system(size: 13, weight: .medium))
                        .foregroundStyle(Theme.textPrimary)
                }
                .padding(.leading, 4)
            }
            ToolbarItem(placement: .primaryAction) {
                Button { assistant.reset() } label: { Label("New chat", systemImage: "square.and.pencil") }
                    .help("New chat")
                    .disabled(assistant.isRunning || assistant.turns.isEmpty)
            }
        }
        .onAppear {
            focused = true
            assistant.onTurnFinished = { [weak model] in model?.loadOutbox() }
            model.loadOutbox()
        }
    }

    private var welcome: some View {
        VStack(alignment: .leading, spacing: 16) {
            VStack(alignment: .leading, spacing: 6) {
                Text("What do you need?")
                    .font(.system(size: 20, weight: .semibold))
                    .foregroundStyle(Theme.textPrimary)
                Text("Ask about iMessage, Beeper chats and mail, or have a reply drafted. Nothing sends until you approve it.")
                    .font(.system(size: 13))
                    .foregroundStyle(Theme.textSecondary)
                    .fixedSize(horizontal: false, vertical: true)
            }
            LazyVGrid(columns: [GridItem(.flexible(), spacing: 8), GridItem(.flexible(), spacing: 8)], spacing: 8) {
                ForEach(suggestions, id: \.self) { s in
                    SuggestionButton(text: s) { assistant.send(s) }
                }
            }
        }
        .padding(.top, 60)
    }

    private var composer: some View {
        VStack(alignment: .leading, spacing: 8) {
            TextField("Ask anything…", text: $draft, axis: .vertical)
                .textFieldStyle(.plain)
                .font(.system(size: 13.5))
                .foregroundStyle(Theme.textPrimary)
                .lineLimit(1...8)
                .focused($focused)
                .onSubmit(submit)
            HStack(spacing: 8) {
                Text(assistant.isRunning ? "Working…" : "Return to send")
                    .font(.system(size: 11.5))
                    .foregroundStyle(Theme.textTertiary)
                Spacer()
                if assistant.isRunning {
                    Button { assistant.stop() } label: {
                        Image(systemName: "stop.fill").font(.system(size: 10))
                            .foregroundStyle(Theme.textPrimary)
                            .frame(width: 26, height: 26)
                            .background(RoundedRectangle(cornerRadius: 6, style: .continuous).fill(Theme.selected))
                    }
                    .buttonStyle(.plain)
                    .help("Stop")
                } else {
                    Button(action: submit) {
                        Image(systemName: "arrow.up").font(.system(size: 11, weight: .bold))
                            .foregroundStyle(.white)
                            .frame(width: 26, height: 26)
                            .background(RoundedRectangle(cornerRadius: 6, style: .continuous)
                                .fill(canSubmit ? Theme.accent : Theme.textTertiary.opacity(0.5)))
                    }
                    .buttonStyle(.plain)
                    .disabled(!canSubmit)
                    .help("Send")
                }
            }
        }
        .padding(.horizontal, 14)
        .padding(.top, 12)
        .padding(.bottom, 10)
        .background(Theme.raised, in: RoundedRectangle(cornerRadius: 10, style: .continuous))
        .overlay(RoundedRectangle(cornerRadius: 10, style: .continuous).strokeBorder(Theme.divider))
        .shadow(color: .black.opacity(0.12), radius: 12, y: 4)
        .frame(maxWidth: 680)
        .padding(.horizontal, 24)
        .padding(.bottom, 18)
        .frame(maxWidth: .infinity)
    }

    private var canSubmit: Bool { !draft.trimmingCharacters(in: .whitespacesAndNewlines).isEmpty }

    private func submit() {
        let text = draft
        guard !text.trimmingCharacters(in: .whitespaces).isEmpty, !assistant.isRunning else { return }
        draft = ""
        assistant.send(text)
    }
}

private struct SuggestionButton: View {
    let text: String
    let action: () -> Void
    @State private var hovering = false

    var body: some View {
        Button(action: action) {
            Text(text)
                .font(.system(size: 13))
                .foregroundStyle(Theme.textPrimary)
                .multilineTextAlignment(.leading)
                .frame(maxWidth: .infinity, minHeight: 34, alignment: .leading)
                .padding(.horizontal, 12)
                .padding(.vertical, 8)
                .background(RoundedRectangle(cornerRadius: 8, style: .continuous).fill(hovering ? Theme.hover : Theme.raised))
                .overlay(RoundedRectangle(cornerRadius: 8, style: .continuous).strokeBorder(Theme.divider))
        }
        .buttonStyle(.plain)
        .onHover { hovering = $0 }
    }
}

private struct TurnView: View {
    let turn: AssistantTurn
    let running: Bool

    var body: some View {
        if turn.role == .user {
            HStack {
                Spacer(minLength: 100)
                Text(turn.text)
                    .font(.system(size: 13.5))
                    .foregroundStyle(Theme.textPrimary)
                    .textSelection(.enabled)
                    .padding(.horizontal, 12).padding(.vertical, 8)
                    .background(RoundedRectangle(cornerRadius: 10, style: .continuous).fill(Theme.bubbleIncoming))
                    .overlay(RoundedRectangle(cornerRadius: 10, style: .continuous).strokeBorder(Theme.divider))
            }
        } else {
            VStack(alignment: .leading, spacing: 10) {
                if !turn.tools.isEmpty || (running && turn.text.isEmpty) {
                    ToolSteps(tools: turn.tools, running: running && turn.text.isEmpty)
                }
                if !turn.text.isEmpty {
                    Text(markdown(turn.text))
                        .font(.system(size: 13.5))
                        .lineSpacing(4)
                        .foregroundStyle(turn.failed ? Color(hexString: "#E5484D") : Theme.textPrimary)
                        .textSelection(.enabled)
                        .fixedSize(horizontal: false, vertical: true)
                }
            }
            .frame(maxWidth: .infinity, alignment: .leading)
        }
    }

    private func markdown(_ s: String) -> AttributedString {
        (try? AttributedString(markdown: s, options: .init(interpretedSyntax: .inlineOnlyPreservingWhitespace))) ?? AttributedString(s)
    }
}

private struct ToolSteps: View {
    let tools: [String]
    let running: Bool

    var body: some View {
        VStack(alignment: .leading, spacing: 5) {
            ForEach(Array(tools.enumerated()), id: \.offset) { index, t in
                let active = running && index == tools.count - 1
                HStack(spacing: 7) {
                    Group {
                        if active {
                            ProgressView().controlSize(.mini)
                        } else {
                            Image(systemName: "checkmark").font(.system(size: 9, weight: .bold))
                                .foregroundStyle(Theme.textTertiary)
                        }
                    }
                    .frame(width: 12, height: 12)
                    Text(label(t))
                        .font(.system(size: 12))
                        .foregroundStyle(active ? Theme.textSecondary : Theme.textTertiary)
                }
            }
            if running && tools.isEmpty {
                HStack(spacing: 7) {
                    ProgressView().controlSize(.mini).frame(width: 12, height: 12)
                    Text("Thinking").font(.system(size: 12)).foregroundStyle(Theme.textSecondary)
                }
            }
        }
    }

    private func label(_ t: String) -> String {
        switch t {
        case "list_chats": return "Looked through chats"
        case "read_chat": return "Read a chat"
        case "list_mail": return "Looked through mail"
        case "read_mail": return "Read an email"
        case "list_accounts": return "Checked accounts"
        case "list_outbox": return "Checked drafts"
        case "draft_message", "draft_email", "draft_email_reply": return "Drafted a reply"
        default: return t.replacingOccurrences(of: "_", with: " ")
        }
    }
}

private struct DraftCard: View {
    let item: OutboxItem
    @Bindable var model: AppModel

    var body: some View {
        let info = SourceInfo.of(title: "\(item.network ?? "") · \(item.conversationTitle)",
                                 kind: item.envelope != nil ? .email : .matrix,
                                 accountLabel: item.envelope != nil ? item.accountID : (item.network ?? ""),
                                 accountColor: "#8A8E96")
        VStack(alignment: .leading, spacing: 0) {
            HStack(spacing: 8) {
                RoundedRectangle(cornerRadius: 2, style: .continuous)
                    .fill(Color(hexString: info.colorHex))
                    .frame(width: 8, height: 8)
                Text(info.title.isEmpty ? item.conversationTitle : info.title)
                    .font(.system(size: 12.5, weight: .medium))
                    .foregroundStyle(Theme.textPrimary)
                    .lineLimit(1)
                Text(info.name)
                    .font(.system(size: 12))
                    .foregroundStyle(Theme.textTertiary)
                    .lineLimit(1)
                Spacer()
            }
            .padding(.horizontal, 12)
            .padding(.vertical, 9)
            Divider().overlay(Theme.divider)
            VStack(alignment: .leading, spacing: 6) {
                if let env = item.envelope {
                    Text(env.subject).font(.system(size: 12.5, weight: .medium)).foregroundStyle(Theme.textPrimary)
                    if !env.cc.isEmpty {
                        Text("cc \(env.cc.joined(separator: ", "))").font(.system(size: 12)).foregroundStyle(Theme.textTertiary)
                    }
                }
                Text(item.body)
                    .font(.system(size: 13.5))
                    .foregroundStyle(Theme.textPrimary)
                    .textSelection(.enabled)
                    .fixedSize(horizontal: false, vertical: true)
            }
            .padding(12)
            HStack(spacing: 8) {
                Spacer()
                Button("Reject") { model.rejectOutbox(item.id) }
                    .controlSize(.small)
                Button("Approve & Send") { model.approveOutbox(item.id) }
                    .controlSize(.small)
                    .buttonStyle(.borderedProminent)
                    .tint(Theme.accent)
            }
            .padding(.horizontal, 12)
            .padding(.bottom, 10)
        }
        .background(Theme.raised, in: RoundedRectangle(cornerRadius: 8, style: .continuous))
        .overlay(RoundedRectangle(cornerRadius: 8, style: .continuous).strokeBorder(Theme.divider))
    }
}
