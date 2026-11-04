import SwiftUI
import OmniboxKit

/// The approval queue. The agent drafts here and nothing leaves until you tap
/// Approve — the gate is enforced in the engine, this view just drives it.
struct OutboxView: View {
    @Bindable var model: AppModel

    private var pending: [OutboxItem] { model.outboxItems.filter { $0.status == .pending } }
    private var history: [OutboxItem] { model.outboxItems.filter { $0.status != .pending } }

    var body: some View {
        VStack(alignment: .leading, spacing: 0) {
            header
            Divider().overlay(Theme.divider)
            ScrollView {
                VStack(alignment: .leading, spacing: 14) {
                    if pending.isEmpty && history.isEmpty {
                        empty
                    }
                    if !pending.isEmpty {
                        section("Waiting for you")
                        ForEach(pending) { card($0, actionable: true) }
                    }
                    if !history.isEmpty {
                        section("Recent")
                        ForEach(history) { card($0, actionable: false) }
                    }
                }
                .padding(18)
            }
        }
        .frame(minWidth: 460, minHeight: 420)
        .background(Theme.page)
        .onAppear { model.loadOutbox() }
    }

    private var header: some View {
        HStack {
            VStack(alignment: .leading, spacing: 2) {
                Text("Approvals").font(.system(size: 18.5, weight: .semibold)).foregroundStyle(Theme.textPrimary)
                Text("Messages the agent wants to send. Nothing sends without your OK.")
                    .font(.omniMeta).foregroundStyle(Theme.textTertiary)
            }
            Spacer()
            if model.pendingOutboxCount > 0 {
                Text("\(model.pendingOutboxCount) pending")
                    .font(.omniMeta.weight(.semibold))
                    .padding(.horizontal, 8).padding(.vertical, 3)
                    .background(Theme.accent.opacity(0.15), in: Capsule())
                    .foregroundStyle(Theme.accent)
            }
            Button { model.loadOutbox() } label: { Image(systemName: "arrow.clockwise") }
                .buttonStyle(.borderless)
        }
        .padding(18)
    }

    private func section(_ title: String) -> some View {
        Text(title.uppercased())
            .font(.system(size: 12.5, weight: .semibold)).tracking(0.6)
            .foregroundStyle(Theme.textTertiary)
    }

    private func card(_ item: OutboxItem, actionable: Bool) -> some View {
        VStack(alignment: .leading, spacing: 8) {
            HStack(spacing: 6) {
                if let net = item.network {
                    Text(net).font(.omniMeta.weight(.medium))
                        .padding(.horizontal, 6).padding(.vertical, 2)
                        .background(Theme.hover, in: Capsule())
                        .foregroundStyle(Theme.textSecondary)
                }
                Text(item.conversationTitle).font(.omniMeta).foregroundStyle(Theme.textSecondary)
                Spacer()
                statusBadge(item.status)
            }
            Text(item.body).font(.system(size: 15)).foregroundStyle(Theme.textPrimary)
                .textSelection(.enabled).fixedSize(horizontal: false, vertical: true)
            if let err = item.error {
                Text(err).font(.omniMeta).foregroundStyle(.red)
            }
            if actionable {
                HStack(spacing: 8) {
                    Spacer()
                    Button("Reject") { model.rejectOutbox(item.id) }
                        .buttonStyle(.bordered)
                    Button("Approve & Send") { model.approveOutbox(item.id) }
                        .buttonStyle(.borderedProminent)
                }
            }
        }
        .padding(12)
        .background(Theme.list, in: RoundedRectangle(cornerRadius: 8))
        .overlay(RoundedRectangle(cornerRadius: 8).strokeBorder(Theme.divider))
    }

    private func statusBadge(_ s: OutboxStatus) -> some View {
        let (label, color): (String, Color) = switch s {
        case .pending: ("pending", Theme.textTertiary)
        case .approved: ("sending", Theme.accent)
        case .sent: ("sent", .green)
        case .rejected: ("rejected", Theme.textTertiary)
        case .failed: ("failed", .red)
        }
        return Text(label).font(.omniMeta).foregroundStyle(color)
    }

    private var empty: some View {
        VStack(spacing: 6) {
            Image(systemName: "tray").font(.system(size: 32)).foregroundStyle(Theme.textTertiary)
            Text("Nothing waiting").font(.system(size: 15)).foregroundStyle(Theme.textSecondary)
        }
        .frame(maxWidth: .infinity).padding(.vertical, 40)
    }
}
