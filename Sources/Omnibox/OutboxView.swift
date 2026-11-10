import SwiftUI
import OmniboxKit

struct OutboxView: View {
    @Bindable var model: AppModel
    @Environment(\.dismiss) private var dismiss
    @State private var order: [String] = []
    @State private var gone: Set<String> = []
    @State private var editing: String?
    @State private var editText = ""
    @State private var exit: Edge = .trailing
    @State private var fanned = false
    @State private var showHistory = false
    @FocusState private var editorFocused: Bool

    private var pending: [OutboxItem] { model.outboxItems.filter { $0.status == .pending } }
    private var history: [OutboxItem] { Array(model.outboxItems.filter { $0.status != .pending }.prefix(6)) }
    private var z: CGFloat { Zoom.shared.factor }

    private var deck: [OutboxItem] {
        let live = pending.filter { !gone.contains($0.id) }
        let byID = Dictionary(uniqueKeysWithValues: live.map { ($0.id, $0) })
        let known = order.compactMap { byID[$0] }
        return known + live.filter { !order.contains($0.id) }
    }

    var body: some View {
        VStack(spacing: 0) {
            header
            if deck.isEmpty {
                empty
            } else {
                stack
                    .padding(.top, 24)
                keys.padding(.top, 22)
            }
            if !history.isEmpty { recent }
            Spacer(minLength: 0)
        }
        .frame(minWidth: 520, idealWidth: 560, minHeight: 440)
        .background(
            RadialGradient(colors: [Theme.ai.opacity(0.10), .clear], center: .bottom, startRadius: 0, endRadius: 420)
                .background(Theme.page)
        )
        .onAppear { model.loadOutbox() }
        .onChange(of: pending.map(\.id)) { _, ids in
            order = order.filter(ids.contains) + ids.filter { !order.contains($0) }
        }
        .onKeyPress(.leftArrow) { guard editing == nil, let top = deck.first else { return .ignored }; discard(top); return .handled }
        .onKeyPress(.rightArrow) { guard editing == nil, let top = deck.first else { return .ignored }; send(top); return .handled }
        .onKeyPress(.downArrow) { guard editing == nil, deck.count > 1 else { return .ignored }; skip(); return .handled }
        .onKeyPress("e") { guard editing == nil, let top = deck.first else { return .ignored }; beginEdit(top); return .handled }
        .focusable()
        .focusEffectDisabled()
    }

    private var header: some View {
        HStack(spacing: 10) {
            Image(systemName: "sparkles").font(.ui(size: 13, weight: .medium)).foregroundStyle(Theme.ai)
            Text(deck.isEmpty ? "No drafts waiting" : "\(deck.count) \(deck.count == 1 ? "draft" : "drafts") waiting")
                .font(.ui(size: 14, weight: .semibold))
                .foregroundStyle(Theme.textPrimary)
            Spacer()
            if deck.count > 1 {
                Text("1 of \(deck.count)").font(.ui(size: 12)).monospacedDigit().foregroundStyle(Theme.textTertiary)
            }
            Button("Done") { dismiss() }
                .buttonStyle(GhostButtonStyle())
                .keyboardShortcut(.cancelAction)
        }
        .padding(.horizontal, 22)
        .padding(.top, 18)
    }

    private var stack: some View {
        let visible = Array(deck.prefix(3))
        return ZStack(alignment: .top) {
            ForEach(Array(visible.enumerated().reversed()), id: \.element.id) { index, item in
                card(item, depth: index)
                    .scaleEffect(1 - CGFloat(index) * 0.05, anchor: .bottom)
                    .offset(y: CGFloat(index) * (fanned ? 30 : 11))
                    .opacity(index == 0 ? 1 : (index == 1 ? 0.75 : 0.45))
                    .zIndex(Double(10 - index))
                    .allowsHitTesting(index == 0)
                    .transition(.asymmetric(
                        insertion: .opacity.combined(with: .scale(scale: 0.92, anchor: .bottom)),
                        removal: .move(edge: exit).combined(with: .opacity)))
            }
        }
        .frame(width: 440 * z)
        .padding(.bottom, fanned ? 60 : 24)
        .contentShape(Rectangle())
        .onHover { h in withAnimation(.spring(response: 0.45, dampingFraction: 0.8)) { fanned = h } }
        .animation(.spring(response: 0.45, dampingFraction: 0.82), value: deck.map(\.id))
    }

    private func card(_ item: OutboxItem, depth: Int) -> some View {
        let info = SourceInfo.of(title: item.conversationTitle, kind: item.envelope == nil ? .matrix : .email,
                                 accountLabel: item.network ?? "Mail", accountColor: "#9B9A97")
        let shape = RoundedRectangle(cornerRadius: 12, style: .continuous)
        return VStack(alignment: .leading, spacing: 0) {
            HStack(spacing: 10) {
                SourceAvatar(name: info.title, handle: item.conversationExternalID, info: info, size: 28)
                VStack(alignment: .leading, spacing: 1) {
                    Text(info.title).font(.ui(size: 13.5, weight: .semibold)).foregroundStyle(Theme.textPrimary).lineLimit(1)
                    Text(item.network ?? info.name).font(.ui(size: 11.5)).foregroundStyle(Theme.textTertiary)
                }
                Spacer()
                Text(item.createdAt.inboxLabel).font(.ui(size: 11.5)).monospacedDigit().foregroundStyle(Theme.textQuaternary)
            }
            .padding(.horizontal, 14)
            .padding(.top, 13)
            if depth == 0, editing == item.id {
                TextEditor(text: $editText)
                    .font(.ui(size: 14.5))
                    .scrollContentBackground(.hidden)
                    .focused($editorFocused)
                    .frame(minHeight: 70 * z, maxHeight: 180 * z)
                    .padding(.horizontal, 11)
                    .padding(.vertical, 8)
                    .background(RoundedRectangle(cornerRadius: 9).fill(Theme.field))
                    .padding(.horizontal, 10)
                    .padding(.top, 10)
            } else {
                Text(item.body)
                    .font(.ui(size: 13.5))
                    .lineSpacing(2.5)
                    .foregroundStyle(depth == 0 ? Theme.textPrimary : Theme.textTertiary)
                    .lineLimit(depth == 0 ? 8 : 1)
                    .textSelection(.enabled)
                    .fixedSize(horizontal: false, vertical: depth == 0)
                    .padding(.horizontal, 16)
                    .padding(.top, 12)
                    .padding(.bottom, 14)
            }
            if depth == 0 { actions(item) }
        }
        .background(shape.fill(Theme.raised))
        .overlay(shape.strokeBorder(Theme.inputBorder))
        .overlay(alignment: .top) {
            shape.stroke(LinearGradient(colors: [.white.opacity(0.06), .clear], startPoint: .top, endPoint: .center), lineWidth: 1)
        }
        .shadow(color: .black.opacity(depth == 0 ? 0.5 : 0.3), radius: depth == 0 ? 24 : 12, y: depth == 0 ? 18 : 8)
        .offset(y: depth == 0 && fanned ? -4 : 0)
    }

    @ViewBuilder
    private func actions(_ item: OutboxItem) -> some View {
        HStack(spacing: 6) {
            if editing == item.id {
                Spacer()
                DeckButton(title: "Cancel") { editing = nil }
                DeckButton(title: "Save") {
                    let body = editText.trimmingCharacters(in: .whitespacesAndNewlines)
                    if !body.isEmpty, body != item.body { model.editOutbox(item.id, body: body) }
                    editing = nil
                }
                .keyboardShortcut("s", modifiers: .command)
            } else {
                DeckButton(title: "Discard", icon: "xmark", destructive: true) { discard(item) }
                DeckButton(title: "Edit", icon: "pencil") { beginEdit(item) }
                Spacer()
                DeckButton(title: "Send", icon: "arrow.up", primary: true) { send(item) }
            }
        }
        .padding(.horizontal, 12)
        .padding(.vertical, 10)
        .overlay(alignment: .top) { Rectangle().fill(Theme.divider).frame(height: 1) }
    }

    private var keys: some View {
        HStack(spacing: 16) {
            keyLabel("←", "discard")
            keyLabel("E", "edit")
            keyLabel("→", "send")
            if deck.count > 1 { keyLabel("↓", "skip") }
        }
    }

    private func keyLabel(_ key: String, _ label: String) -> some View {
        HStack(spacing: 6) {
            KeyHint(text: key)
            Text(label).font(.ui(size: 11)).foregroundStyle(Theme.textQuaternary)
        }
    }

    private var recent: some View {
        VStack(alignment: .leading, spacing: 6) {
            Button {
                withAnimation(.spring(response: 0.35, dampingFraction: 0.85)) { showHistory.toggle() }
            } label: {
                HStack(spacing: 6) {
                    Image(systemName: "chevron.right").font(.ui(size: 9, weight: .bold))
                        .rotationEffect(.degrees(showHistory ? 90 : 0))
                    Text("History").font(.ui(size: 11.5, weight: .medium))
                    Text("\(history.count)").font(.ui(size: 11.5)).monospacedDigit().foregroundStyle(Theme.textQuaternary)
                }
                .foregroundStyle(Theme.textTertiary)
                .contentShape(Rectangle())
            }
            .buttonStyle(.plain)
            if showHistory {
                ForEach(history) { item in
                    HStack(spacing: 8) {
                        Circle().fill(statusColor(item.status)).frame(width: 5, height: 5)
                        Text(SourceInfo.of(title: item.conversationTitle, kind: .matrix, accountLabel: "", accountColor: "#999").title)
                            .font(.ui(size: 12, weight: .medium)).foregroundStyle(Theme.textSecondary).lineLimit(1)
                            .frame(maxWidth: 170, alignment: .leading)
                        Text(item.body).font(.ui(size: 12)).foregroundStyle(Theme.textTertiary).lineLimit(1)
                        Spacer(minLength: 6)
                        status(item)
                    }
                    .help(item.error ?? "")
                    .transition(.opacity)
                }
            }
        }
        .padding(.horizontal, 24)
        .padding(.top, 24)
        .padding(.bottom, 16)
    }

    private func statusColor(_ s: OutboxStatus) -> Color {
        switch s {
        case .sent: Theme.live
        case .failed: Theme.destructive
        default: Theme.textQuaternary
        }
    }

    private func status(_ item: OutboxItem) -> some View {
        let (label, color): (String, Color) = switch item.status {
        case .pending: ("waiting", Theme.textTertiary)
        case .approved: ("sending", Theme.textSecondary)
        case .sent: ("sent", Theme.live)
        case .rejected: ("discarded", Theme.textQuaternary)
        case .failed: ("failed", Theme.destructive)
        }
        return Text(label).font(.ui(size: 11.5)).foregroundStyle(color)
    }

    private var empty: some View {
        VStack(spacing: 8) {
            QuillMark(size: 30 * z).foregroundStyle(Theme.textTertiary)
            Text("Nothing waiting on your OK").font(.ui(size: 14.5, weight: .medium)).foregroundStyle(Theme.textSecondary)
            Text("Drafts the assistant writes land here. Nothing sends until you approve it.")
                .font(.ui(size: 12.5)).foregroundStyle(Theme.textTertiary)
        }
        .frame(maxWidth: .infinity)
        .padding(.vertical, 60)
    }

    private func discard(_ item: OutboxItem) {
        exit = .leading
        withAnimation(.spring(response: 0.4, dampingFraction: 0.85)) { _ = gone.insert(item.id) }
        model.rejectOutbox(item.id)
    }

    private func send(_ item: OutboxItem) {
        exit = .trailing
        withAnimation(.spring(response: 0.4, dampingFraction: 0.85)) { _ = gone.insert(item.id) }
        model.approveOutbox(item.id)
    }

    private func skip() {
        guard let first = deck.first else { return }
        withAnimation(.spring(response: 0.45, dampingFraction: 0.8)) {
            order = deck.map(\.id).filter { $0 != first.id } + [first.id]
        }
    }

    private func beginEdit(_ item: OutboxItem) {
        editText = item.body
        editing = item.id
        editorFocused = true
    }
}

private struct DeckButton: View {
    let title: String
    var icon: String?
    var primary = false
    var destructive = false
    let action: () -> Void
    @State private var hovering = false

    var body: some View {
        let z = Zoom.shared.factor
        Button(action: action) {
            HStack(spacing: 5) {
                if let icon { Image(systemName: icon).font(.ui(size: 11, weight: .semibold)) }
                Text(title).font(.ui(size: 12.5, weight: .medium))
            }
            .foregroundStyle(primary ? Theme.primaryForeground : (destructive && hovering ? Theme.destructive : (hovering ? Theme.textPrimary : Theme.textSecondary)))
            .padding(.horizontal, primary ? 14 : 10)
            .frame(height: 28 * z)
            .background(RoundedRectangle(cornerRadius: 7, style: .continuous)
                .fill(primary ? Theme.primary : (hovering ? (destructive ? Theme.destructive.opacity(0.08) : Theme.selected) : .clear)))
            .scaleEffect(hovering && primary ? 1.03 : 1)
            .contentShape(Rectangle())
        }
        .buttonStyle(.plain)
        .onHover { hovering = $0 }
        .animation(.spring(response: 0.25, dampingFraction: 0.7), value: hovering)
    }
}
