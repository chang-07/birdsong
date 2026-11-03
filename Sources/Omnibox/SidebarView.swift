import SwiftUI
import OmniboxKit

struct SidebarView: View {
    @Bindable var model: AppModel

    var body: some View {
        ScrollView {
            VStack(alignment: .leading, spacing: 1) {
                assistantRow
                    .padding(.top, 6)
                SectionLabel("Inbox")
                filterRow(.all, title: "All", icon: "tray", badge: model.counts.total)
                filterRow(.unread, title: "Unread", icon: "circle.righthalf.filled", badge: model.counts.unread)
                filterRow(.archived, title: "Archived", icon: "archivebox", badge: 0)

                SectionLabel("Accounts")
                accountRow(id: nil, label: "All accounts", colorHex: nil, state: nil)
                ForEach(model.statuses) { status in
                    accountRow(
                        id: status.account.id,
                        label: status.account.label,
                        colorHex: status.account.colorHex,
                        state: status.state,
                        detail: status.detail
                    )
                }
            }
            .padding(.horizontal, 8)
            .padding(.bottom, 12)
        }
        .scrollContentBackground(.hidden)
        .background {
            VisualEffectBackground(material: .sidebar)
                .overlay(Theme.sidebar.opacity(0.55))
                .ignoresSafeArea()
        }
        .safeAreaInset(edge: .bottom, spacing: 0) {
            ConnectionSummary(statuses: model.statuses)
        }
    }

    private var assistantRow: some View {
        let selected = model.mode == .assistant
        return NotionRow(selected: selected) {
            model.mode = .assistant
        } content: {
            HStack(spacing: 8) {
                Image(systemName: "sparkles")
                    .font(.system(size: 12, weight: .semibold))
                    .foregroundStyle(selected ? Theme.accent : Theme.textTertiary)
                    .frame(width: 15)
                Text("Assistant")
                    .font(.omniSidebar)
                    .foregroundStyle(selected ? Theme.textPrimary : Theme.textSecondary)
                Spacer(minLength: 4)
                if model.pendingOutboxCount > 0 {
                    Text("\(model.pendingOutboxCount)")
                        .font(.system(size: 10.5, weight: .semibold))
                        .monospacedDigit()
                        .foregroundStyle(.white)
                        .padding(.horizontal, 6)
                        .padding(.vertical, 1.5)
                        .background(Capsule().fill(Color(hexString: "#E16259")))
                        .help("Drafts waiting for approval")
                }
            }
        }
    }

    private func filterRow(_ filter: FeedFilter, title: String, icon: String, badge: Int) -> some View {
        let selected = model.mode == .inbox && model.filter == filter
        return NotionRow(selected: selected) {
            model.filter = filter
            model.mode = .inbox
        } content: {
            HStack(spacing: 8) {
                Image(systemName: icon)
                    .font(.system(size: 12))
                    .foregroundStyle(selected ? Theme.accent : Theme.textTertiary)
                    .frame(width: 15)
                Text(title)
                    .font(.omniSidebar)
                    .foregroundStyle(selected ? Theme.textPrimary : Theme.textSecondary)
                Spacer(minLength: 4)
                if badge > 0 {
                    Text("\(badge)")
                        .font(.system(size: 10.5, weight: .semibold))
                        .monospacedDigit()
                        .foregroundStyle(selected ? Color.white : Theme.textSecondary)
                        .padding(.horizontal, 6)
                        .padding(.vertical, 1.5)
                        .background(Capsule().fill(selected ? Theme.accent : Theme.hover))
                }
            }
        }
    }

    private func accountRow(
        id: String?, label: String, colorHex: String?, state: ConnectorState?, detail: String? = nil
    ) -> some View {
        let selected = model.mode == .inbox && model.accountFilter == id
        return NotionRow(selected: selected) {
            // Clicking the active account clears the filter, so the row doubles
            // as its own off switch.
            model.accountFilter = (model.accountFilter == id && id != nil) ? nil : id
        } content: {
            HStack(spacing: 8) {
                Group {
                    if let colorHex {
                        RoundedRectangle(cornerRadius: 3, style: .continuous)
                            .fill(Color(hexString: colorHex))
                            .frame(width: 9, height: 9)
                    } else {
                        Image(systemName: "square.grid.2x2")
                            .font(.system(size: 11))
                            .foregroundStyle(Theme.textTertiary)
                    }
                }
                .frame(width: 15)

                Text(label)
                    .font(.omniSidebar)
                    .foregroundStyle(selected ? Theme.textPrimary : Theme.textSecondary)
                    .lineLimit(1)

                Spacer(minLength: 4)

                if let state {
                    StateDot(state: state)
                        .help(detail ?? state.rawValue)
                }
            }
        }
    }
}

struct StateDot: View {
    let state: ConnectorState

    var body: some View {
        Circle()
            .fill(color)
            .frame(width: 6, height: 6)
    }

    private var color: Color {
        switch state {
        case .live: return Color(hexString: "#4DAB6D")
        case .connecting: return Color(hexString: "#D9A33D")
        case .error: return Color(hexString: "#E16259")
        case .idle: return Theme.textTertiary
        }
    }
}

private struct ConnectionSummary: View {
    let statuses: [AccountStatus]

    var body: some View {
        let live = statuses.filter { $0.state == .live }.count
        let failing = statuses.filter { $0.state == .error }

        VStack(alignment: .leading, spacing: 3) {
            Divider().overlay(Theme.divider)

            HStack(spacing: 6) {
                StateDot(state: failing.isEmpty ? (live == statuses.count ? .live : .connecting) : .error)
                Text("\(live) of \(statuses.count) connected")
                    .font(.omniMeta)
                    .foregroundStyle(Theme.textTertiary)
            }
            .padding(.top, 7)

            if let first = failing.first, let detail = first.detail {
                Text("\(first.account.label): \(detail)")
                    .font(.system(size: 10.5))
                    .foregroundStyle(Color(hexString: "#E16259"))
                    .lineLimit(2)
            }
        }
        .padding(.horizontal, 12)
        .padding(.bottom, 9)
        .frame(maxWidth: .infinity, alignment: .leading)
    }
}
