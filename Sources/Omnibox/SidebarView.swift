import SwiftUI
import OmniboxKit

struct SidebarView: View {
    @Bindable var model: AppModel

    var body: some View {
        ScrollView {
            VStack(alignment: .leading, spacing: 1) {
                brand
                assistantRow
                navRow(title: "Inbox", icon: "tray", badge: model.counts.unread,
                       selected: model.mode == .inbox && model.filter == .all && model.sourceFilter == nil && model.accountFilter == nil) {
                    show(.all)
                }
                navRow(title: "Unread", icon: "circle.inset.filled", badge: 0,
                       selected: model.mode == .inbox && model.filter == .unread && model.sourceFilter == nil && model.accountFilter == nil) {
                    show(.unread)
                }
                navRow(title: "Waiting for approval", icon: "checkmark.seal", badge: model.pendingOutboxCount,
                       badgeColor: Color(hexString: "#C4554D"), selected: false) {
                    model.loadOutbox(); model.showingOutbox = true
                }
                navRow(title: "Archive", icon: "archivebox", badge: 0,
                       selected: model.mode == .inbox && model.filter == .archived) {
                    show(.archived)
                }

                SectionLabel("Sources")
                ForEach(model.sources) { source in
                    sourceRow(source)
                    if source.name == "Mail" {
                        ForEach(model.statuses.filter { $0.account.kind == .email }) { status in
                            mailAccountRow(status)
                        }
                    }
                }
            }
            .padding(.horizontal, 8)
            .padding(.bottom, 12)
        }
        .scrollContentBackground(.hidden)
        .background {
            VisualEffectBackground(material: .sidebar)
                .overlay(Theme.sidebar.opacity(0.85))
                .ignoresSafeArea()
        }
        .safeAreaInset(edge: .bottom, spacing: 0) {
            ConnectionSummary(statuses: model.statuses)
        }
    }

    private func show(_ filter: FeedFilter) {
        model.sourceFilter = nil
        model.accountFilter = nil
        model.filter = filter
    }

    private var brand: some View {
        HStack(spacing: 8) {
            Text("O")
                .font(.system(size: 11, weight: .bold))
                .foregroundStyle(Theme.page)
                .frame(width: 20, height: 20)
                .background(RoundedRectangle(cornerRadius: 4, style: .continuous).fill(Theme.textPrimary))
            Text("Omnibox")
                .font(.system(size: 13.5, weight: .semibold))
                .foregroundStyle(Theme.textPrimary)
        }
        .padding(.horizontal, 8)
        .padding(.top, 4)
        .padding(.bottom, 10)
    }

    private var assistantRow: some View {
        navRow(title: "Assistant", icon: "sparkles", badge: 0, selected: model.mode == .assistant) {
            model.mode = .assistant
        }
    }

    private func navRow(title: String, icon: String, badge: Int, badgeColor: Color? = nil,
                        selected: Bool, action: @escaping () -> Void) -> some View {
        NotionRow(selected: selected, action: action) {
            HStack(spacing: 8) {
                Image(systemName: icon)
                    .font(.system(size: 12))
                    .foregroundStyle(selected ? Theme.textPrimary : Theme.textSecondary)
                    .frame(width: 16)
                Text(title)
                    .font(.omniSidebar)
                    .foregroundStyle(Theme.textPrimary)
                    .lineLimit(1)
                Spacer(minLength: 4)
                if badge > 0 {
                    Text("\(badge)")
                        .font(.system(size: 12))
                        .monospacedDigit()
                        .foregroundStyle(badgeColor ?? Theme.textSecondary)
                }
            }
        }
    }

    private func sourceRow(_ source: SourceSummary) -> some View {
        let selected = model.mode == .inbox && model.sourceFilter == source.name && model.accountFilter == nil
        return NotionRow(selected: selected) {
            model.accountFilter = nil
            model.sourceFilter = selected ? nil : source.name
        } content: {
            HStack(spacing: 8) {
                RoundedRectangle(cornerRadius: 2, style: .continuous)
                    .fill(Color(hexString: source.colorHex))
                    .frame(width: 8, height: 8)
                    .frame(width: 16)
                Text(source.detail.map { "\(source.name) · \($0)" } ?? source.name)
                    .font(.omniSidebar)
                    .foregroundStyle(Theme.textPrimary)
                    .lineLimit(1)
                Spacer(minLength: 4)
                if source.unread > 0 {
                    Text("\(source.unread)")
                        .font(.system(size: 12))
                        .monospacedDigit()
                        .foregroundStyle(Theme.textSecondary)
                }
            }
        }
    }

    private func mailAccountRow(_ status: AccountStatus) -> some View {
        let selected = model.mode == .inbox && model.accountFilter == status.account.id
        return NotionRow(selected: selected) {
            model.sourceFilter = nil
            model.accountFilter = selected ? nil : status.account.id
        } content: {
            HStack(spacing: 8) {
                Spacer().frame(width: 16)
                Text(status.account.label)
                    .font(.system(size: 12.5))
                    .foregroundStyle(Theme.textSecondary)
                    .lineLimit(1)
                Spacer(minLength: 4)
                StateDot(state: status.state)
                    .help(status.detail ?? status.state.rawValue)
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
