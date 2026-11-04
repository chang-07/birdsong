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
                OmniScroll {
                    VStack(alignment: .leading, spacing: 22) {
                        if assistant.turns.isEmpty { welcome }
                        ForEach(assistant.turns) { turn in
                            TurnView(turn: turn, running: assistant.isRunning && turn.id == assistant.turns.last?.id)
                                .id(turn.id)
                        }
                        if !pending.isEmpty {
                            VStack(alignment: .leading, spacing: 8) {
                                Text("Waiting for your approval")
                                    .font(.system(size: 14, weight: .medium))
                                    .foregroundStyle(Theme.textSecondary)
                                ForEach(pending) { DraftCard(item: $0, model: model) }
                            }
                            .id("pending")
                        }
                    }
                    .frame(maxWidth: 780, alignment: .leading)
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
                        .font(.system(size: 12.5, weight: .semibold))
                        .foregroundStyle(Theme.accent)
                    Text("Assistant")
                        .font(.system(size: 15, weight: .medium))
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
                    .font(.system(size: 23, weight: .semibold))
                    .foregroundStyle(Theme.textPrimary)
                Text("Ask about iMessage, Beeper chats and mail, or have a reply drafted. Nothing sends until you approve it.")
                    .font(.system(size: 15))
                    .foregroundStyle(Theme.textSecondary)
                    .fixedSize(horizontal: false, vertical: true)
            }
            LazyVGrid(columns: [GridItem(.flexible(), spacing: Space.sm), GridItem(.flexible(), spacing: Space.sm)], spacing: Space.sm) {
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
                .font(.system(size: 15.5))
                .foregroundStyle(Theme.textPrimary)
                .lineLimit(1...8)
                .focused($focused)
                .onSubmit(submit)
            HStack(spacing: 8) {
                Text(assistant.isRunning ? "Working…" : "Return to send")
                    .font(.system(size: 13))
                    .foregroundStyle(Theme.textTertiary)
                Spacer()
                if assistant.isRunning {
                    Button { assistant.stop() } label: { Image(systemName: "stop.fill").font(.system(size: 11.5)) }
                        .buttonStyle(.shad(.secondary, size: .iconSm))
                        .help("Stop")
                } else {
                    Button(action: submit) { Image(systemName: "arrow.up").font(.system(size: 14, weight: .semibold)) }
                        .buttonStyle(.shad(.primary, size: .iconSm))
                        .disabled(!canSubmit)
                        .help("Send")
                }
            }
        }
        .padding(.horizontal, Space.md)
        .padding(.top, Space.md)
        .padding(.bottom, 10)
        .background(RoundedRectangle(cornerRadius: 8, style: .continuous).fill(Theme.field))
        .overlay(RoundedRectangle(cornerRadius: 8, style: .continuous)
            .strokeBorder(focused ? Theme.textTertiary : Theme.inputBorder))
        .shadow(color: .black.opacity(0.04), radius: 1, y: 1)
        .frame(maxWidth: 780)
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

    var body: some View {
        Button(action: action) {
            Text(text).frame(maxWidth: .infinity, alignment: .leading)
        }
        .buttonStyle(.shad(.outline, size: .md))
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
                    .font(.system(size: 15.5))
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
                        .font(.system(size: 15.5))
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
                            Image(systemName: "checkmark").font(.system(size: 10.5, weight: .bold))
                                .foregroundStyle(Theme.textTertiary)
                        }
                    }
                    .frame(width: 12, height: 12)
                    Text(label(t))
                        .font(.system(size: 14))
                        .foregroundStyle(active ? Theme.textSecondary : Theme.textTertiary)
                }
            }
            if running && tools.isEmpty {
                HStack(spacing: 7) {
                    ProgressView().controlSize(.mini).frame(width: 12, height: 12)
                    Text("Thinking").font(.system(size: 14)).foregroundStyle(Theme.textSecondary)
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
                                 accountColor: "#A3A3A3")
        ShadCard(padding: 0) {
            VStack(alignment: .leading, spacing: 0) {
                VStack(alignment: .leading, spacing: Space.xs) {
                    HStack(spacing: Space.sm) {
                        Text(info.title.isEmpty ? item.conversationTitle : info.title)
                            .font(.system(size: 16, weight: .semibold))
                            .foregroundStyle(Theme.textPrimary)
                            .lineLimit(1)
                        Spacer()
                        ShadBadge(text: info.name, variant: .secondary, dot: Color(hexString: info.colorHex))
                    }
                    if let env = item.envelope {
                        Text(env.cc.isEmpty ? env.subject : "\(env.subject) · cc \(env.cc.joined(separator: ", "))")
                            .font(.system(size: 14.5))
                            .foregroundStyle(Theme.textSecondary)
                            .lineLimit(1)
                    }
                }
                .padding(Space.lg)
                ShadSeparator()
                Text(item.body)
                    .font(.system(size: 15))
                    .lineSpacing(3)
                    .foregroundStyle(Theme.textPrimary)
                    .textSelection(.enabled)
                    .fixedSize(horizontal: false, vertical: true)
                    .padding(Space.lg)
                ShadSeparator()
                HStack(spacing: Space.sm) {
                    Text("Nothing sends until you approve")
                        .font(.system(size: 14))
                        .foregroundStyle(Theme.textSecondary)
                    Spacer()
                    Button("Reject") { model.rejectOutbox(item.id) }
                        .buttonStyle(.shad(.outline, size: .sm))
                    Button("Approve & send") { model.approveOutbox(item.id) }
                        .buttonStyle(.shad(.primary, size: .sm))
                }
                .padding(.horizontal, Space.lg)
                .padding(.vertical, Space.md)
            }
        }
    }
}
