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
            header
            Divider().overlay(Theme.divider)
            ScrollViewReader { proxy in
                ScrollView {
                    VStack(alignment: .leading, spacing: 16) {
                        if assistant.turns.isEmpty { welcome }
                        ForEach(assistant.turns) { turn in
                            TurnView(turn: turn, running: assistant.isRunning && turn.id == assistant.turns.last?.id)
                                .id(turn.id)
                        }
                        if !pending.isEmpty {
                            VStack(alignment: .leading, spacing: 8) {
                                Text("WAITING FOR YOUR OK")
                                    .font(.system(size: 10.5, weight: .semibold)).tracking(0.6)
                                    .foregroundStyle(Theme.textTertiary)
                                ForEach(pending) { DraftCard(item: $0, model: model) }
                            }
                            .id("pending")
                        }
                    }
                    .frame(maxWidth: 720, alignment: .leading)
                    .padding(.horizontal, 24)
                    .padding(.vertical, 20)
                    .frame(maxWidth: .infinity)
                }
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
        .onAppear {
            focused = true
            assistant.onTurnFinished = { [weak model] in model?.loadOutbox() }
            model.loadOutbox()
        }
    }

    private var header: some View {
        HStack(spacing: 10) {
            Image(systemName: "sparkles")
                .font(.system(size: 14, weight: .semibold))
                .foregroundStyle(.white)
                .frame(width: 28, height: 28)
                .background(Circle().fill(Theme.accentGradient))
            VStack(alignment: .leading, spacing: 1) {
                Text("Assistant").font(.omniHeading).foregroundStyle(Theme.textPrimary)
                Text("Reads everything. Drafts wait for your approval.")
                    .font(.omniMeta).foregroundStyle(Theme.textTertiary)
            }
            Spacer()
            if !assistant.turns.isEmpty {
                Button { assistant.reset() } label: { Label("New chat", systemImage: "square.and.pencil") }
                    .buttonStyle(.borderless)
                    .disabled(assistant.isRunning)
            }
        }
        .padding(.horizontal, 20)
        .padding(.vertical, 10)
    }

    private var welcome: some View {
        VStack(alignment: .leading, spacing: 14) {
            Text("What do you need?")
                .font(.system(size: 22, weight: .semibold))
                .foregroundStyle(Theme.textPrimary)
                .padding(.top, 40)
            Text("Ask about anything across iMessage, Beeper and mail, or ask for a reply to be drafted.")
                .font(.omniBody).foregroundStyle(Theme.textSecondary)
            VStack(alignment: .leading, spacing: 6) {
                ForEach(suggestions, id: \.self) { s in
                    Button { assistant.send(s) } label: {
                        HStack {
                            Text(s).font(.omniBody).foregroundStyle(Theme.textPrimary)
                            Spacer()
                            Image(systemName: "arrow.up.right").font(.system(size: 10)).foregroundStyle(Theme.textTertiary)
                        }
                        .padding(.horizontal, 12).padding(.vertical, 9)
                        .background(Theme.hover, in: RoundedRectangle(cornerRadius: 7, style: .continuous))
                    }
                    .buttonStyle(.plain)
                }
            }
            .frame(maxWidth: 460)
        }
    }

    private var composer: some View {
        HStack(alignment: .bottom, spacing: 8) {
            TextField("Ask Claude…", text: $draft, axis: .vertical)
                .textFieldStyle(.plain)
                .font(.system(size: 14))
                .lineLimit(1...6)
                .focused($focused)
                .onSubmit(submit)
                .padding(.horizontal, 12)
                .padding(.vertical, 9)
                .background(Theme.field, in: RoundedRectangle(cornerRadius: 10, style: .continuous))
                .overlay(RoundedRectangle(cornerRadius: 10, style: .continuous).strokeBorder(Theme.divider))
            if assistant.isRunning {
                Button { assistant.stop() } label: {
                    Image(systemName: "stop.fill").font(.system(size: 12)).frame(width: 32, height: 32)
                        .background(Circle().fill(Theme.hover))
                }
                .buttonStyle(.plain)
            } else {
                Button(action: submit) {
                    Image(systemName: "arrow.up").font(.system(size: 13, weight: .bold)).foregroundStyle(.white)
                        .frame(width: 32, height: 32)
                        .background(Circle().fill(draft.trimmingCharacters(in: .whitespaces).isEmpty ? AnyShapeStyle(Theme.textTertiary) : AnyShapeStyle(Theme.accentGradient)))
                }
                .buttonStyle(.plain)
                .keyboardShortcut(.return, modifiers: .command)
            }
        }
        .frame(maxWidth: 720)
        .padding(.horizontal, 24)
        .padding(.vertical, 12)
        .frame(maxWidth: .infinity)
        .background(Theme.page)
        .overlay(alignment: .top) { Divider().overlay(Theme.divider) }
    }

    private func submit() {
        let text = draft
        guard !text.trimmingCharacters(in: .whitespaces).isEmpty, !assistant.isRunning else { return }
        draft = ""
        assistant.send(text)
    }
}

private struct TurnView: View {
    let turn: AssistantTurn
    let running: Bool

    var body: some View {
        if turn.role == .user {
            HStack {
                Spacer(minLength: 80)
                Text(turn.text)
                    .font(.system(size: 14))
                    .foregroundStyle(.white)
                    .textSelection(.enabled)
                    .padding(.horizontal, 12).padding(.vertical, 8)
                    .background(RoundedRectangle(cornerRadius: 14, style: .continuous).fill(Theme.accentGradient))
            }
        } else {
            VStack(alignment: .leading, spacing: 8) {
                if !turn.tools.isEmpty {
                    FlowTools(tools: turn.tools)
                }
                if turn.text.isEmpty && running {
                    HStack(spacing: 6) {
                        ProgressView().controlSize(.small)
                        Text(turn.tools.isEmpty ? "Thinking…" : "Working…").font(.omniMeta).foregroundStyle(Theme.textTertiary)
                    }
                } else if !turn.text.isEmpty {
                    Text(markdown(turn.text))
                        .font(.system(size: 14))
                        .lineSpacing(3)
                        .foregroundStyle(turn.failed ? Color(hexString: "#E16259") : Theme.textPrimary)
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

private struct FlowTools: View {
    let tools: [String]

    var body: some View {
        HStack(spacing: 5) {
            ForEach(Array(tools.enumerated()), id: \.offset) { _, t in
                HStack(spacing: 3) {
                    Image(systemName: icon(t)).font(.system(size: 9))
                    Text(t.replacingOccurrences(of: "_", with: " ")).font(.system(size: 10.5, weight: .medium))
                }
                .foregroundStyle(Theme.textSecondary)
                .padding(.horizontal, 6).padding(.vertical, 2.5)
                .background(Theme.hover, in: Capsule())
            }
        }
    }

    private func icon(_ t: String) -> String {
        if t.contains("draft") { return "square.and.pencil" }
        if t.contains("mail") { return "envelope" }
        if t.contains("chat") { return "bubble.left" }
        return "magnifyingglass"
    }
}

private struct DraftCard: View {
    let item: OutboxItem
    @Bindable var model: AppModel

    var body: some View {
        VStack(alignment: .leading, spacing: 8) {
            HStack(spacing: 6) {
                let info = SourceInfo.of(title: "\(item.network ?? "") · \(item.conversationTitle)",
                                         kind: item.envelope != nil ? .email : .matrix,
                                         accountLabel: item.envelope != nil ? item.accountID : (item.network ?? ""),
                                         accountColor: "#2383E2")
                SourceTag(info: info)
                Text(item.conversationTitle).font(.omniMeta.weight(.medium)).foregroundStyle(Theme.textSecondary).lineLimit(1)
                Spacer()
            }
            if let env = item.envelope, !env.cc.isEmpty {
                Text("cc \(env.cc.joined(separator: ", "))").font(.omniMeta).foregroundStyle(Theme.textTertiary)
            }
            Text(item.body)
                .font(.system(size: 13.5))
                .foregroundStyle(Theme.textPrimary)
                .textSelection(.enabled)
                .fixedSize(horizontal: false, vertical: true)
            HStack(spacing: 8) {
                Spacer()
                Button("Reject") { model.rejectOutbox(item.id) }
                    .buttonStyle(.bordered)
                Button("Approve & Send") { model.approveOutbox(item.id) }
                    .buttonStyle(.borderedProminent)
            }
        }
        .padding(12)
        .background(Theme.list, in: RoundedRectangle(cornerRadius: 9, style: .continuous))
        .overlay(RoundedRectangle(cornerRadius: 9, style: .continuous).strokeBorder(Theme.divider))
    }
}
