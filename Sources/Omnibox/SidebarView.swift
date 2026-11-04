import SwiftUI
import OmniboxKit

struct SidebarView: View {
    @Bindable var model: AppModel

    private var assistant: AssistantModel { model.assistant }

    var body: some View {
        VStack(alignment: .leading, spacing: 2) {
            brand
            item("New ask", icon: "plus", selected: model.mode == .assistant && assistant.turns.isEmpty) {
                assistant.reset()
                model.mode = .assistant
            }
            item("Inbox", icon: "line.3.horizontal", trailing: model.counts.unread > 0 ? "\(model.counts.unread)" : nil,
                 selected: model.mode == .inbox) {
                model.sourceFilter = nil
                model.accountFilter = nil
                model.filter = .all
            }
            item("Drafts to approve", icon: "checkmark", pill: model.pendingOutboxCount, selected: false) {
                model.loadOutbox(); model.showingOutbox = true
            }
            item("Calendar", icon: "calendar", selected: model.mode == .calendar) {
                model.mode = .calendar
                model.loadCalendar()
            }
            OmniScroll {
                VStack(alignment: .leading, spacing: 1) {
                    ForEach(groupedHistory, id: \.label) { group in
                        Text(group.label)
                            .font(.ui(size: 12))
                            .foregroundStyle(Theme.textTertiary)
                            .padding(.horizontal, 10)
                            .padding(.top, 16)
                            .padding(.bottom, 4)
                        ForEach(group.sessions) { session in
                            HistoryRow(session: session,
                                       selected: model.mode == .assistant && assistant.currentID == session.id) {
                                assistant.open(session)
                                model.mode = .assistant
                            } onDelete: {
                                assistant.delete(session)
                            }
                        }
                    }
                }
            }
            .scrollContentBackground(.hidden)
            footer
        }
        .padding(.horizontal, 10)
        .padding(.top, 8)
        .padding(.bottom, 10)
        .frame(maxHeight: .infinity, alignment: .top)
        .background(Theme.sidebar.ignoresSafeArea())
    }

    private var groupedHistory: [(label: String, sessions: [AssistantSession])] {
        let cal = Calendar.current
        var today: [AssistantSession] = [], yesterday: [AssistantSession] = [], earlier: [AssistantSession] = []
        for s in assistant.history.prefix(30) {
            if cal.isDateInToday(s.updatedAt) { today.append(s) }
            else if cal.isDateInYesterday(s.updatedAt) { yesterday.append(s) }
            else { earlier.append(s) }
        }
        return [("Today", today), ("Yesterday", yesterday), ("Earlier", earlier)].filter { !$0.1.isEmpty }
    }

    private var brand: some View {
        HStack(spacing: 10) {
            Text("O")
                .font(.ui(size: 13, weight: .bold))
                .foregroundStyle(Theme.textPrimary)
                .frame(width: 26 * Zoom.shared.factor, height: 26 * Zoom.shared.factor)
                .overlay(RoundedRectangle(cornerRadius: 7, style: .continuous).strokeBorder(Theme.textPrimary, lineWidth: 1.5))
            Text("Omnibox")
                .font(.ui(size: 15, weight: .semibold))
                .foregroundStyle(Theme.textPrimary)
        }
        .padding(.horizontal, 10)
        .padding(.top, 6)
        .padding(.bottom, 14)
    }

    private func item(_ title: String, icon: String, trailing: String? = nil, pill: Int = 0,
                      selected: Bool, action: @escaping () -> Void) -> some View {
        SidebarItem(title: title, icon: icon, trailing: trailing, pill: pill, selected: selected, action: action)
    }

    private var footer: some View {
        let live = model.statuses.filter { $0.state == .live }.count
        let failing = model.statuses.filter { $0.state == .error }
        let name = model.configuration.accounts.compactMap(\.displayName).first ?? NSFullUserName()
        return HStack(spacing: 10) {
            AvatarView(name: name, handle: "me", size: 28)
            VStack(alignment: .leading, spacing: 1) {
                Text(name)
                    .font(.ui(size: 14))
                    .foregroundStyle(Theme.textPrimary)
                    .lineLimit(1)
                Text(failing.isEmpty ? "\(live) sources connected" : "\(failing.count) need attention")
                    .font(.ui(size: 12))
                    .foregroundStyle(failing.isEmpty ? Theme.textTertiary : Theme.destructive)
                    .lineLimit(1)
            }
            Spacer(minLength: 0)
        }
        .help(failing.compactMap { s in s.detail.map { "\(s.account.label): \($0)" } }.joined(separator: "\n"))
        .padding(10)
        .overlay(alignment: .top) { Rectangle().fill(Theme.divider).frame(height: 1) }
        .contentShape(Rectangle())
        .onTapGesture { model.showingAccounts = true }
    }
}

private struct SidebarItem: View {
    let title: String
    let icon: String
    let trailing: String?
    let pill: Int
    let selected: Bool
    let action: () -> Void
    @State private var hovering = false

    var body: some View {
        Button(action: action) {
            HStack(spacing: 10) {
                Image(systemName: icon)
                    .font(.ui(size: 13, weight: .medium))
                    .frame(width: 18)
                Text(title).font(.ui(size: 14.5))
                Spacer(minLength: 4)
                if let trailing {
                    Text(trailing).font(.ui(size: 13)).monospacedDigit().foregroundStyle(Theme.textTertiary)
                }
                if pill > 0 {
                    Text("\(pill)")
                        .font(.ui(size: 12, weight: .medium))
                        .monospacedDigit()
                        .foregroundStyle(Theme.textPrimary)
                        .padding(.horizontal, 8)
                        .padding(.vertical, 1)
                        .background(Capsule().fill(Theme.selected))
                }
            }
            .foregroundStyle(selected ? Theme.textPrimary : Theme.textSecondary)
            .padding(.horizontal, 10)
            .padding(.vertical, 8 * Zoom.shared.factor)
            .background(RoundedRectangle(cornerRadius: 10, style: .continuous)
                .fill(selected ? Theme.selected : (hovering ? Theme.hover : .clear)))
            .contentShape(Rectangle())
        }
        .buttonStyle(.plain)
        .onHover { hovering = $0 }
    }
}

private struct HistoryRow: View {
    let session: AssistantSession
    let selected: Bool
    let action: () -> Void
    let onDelete: () -> Void
    @State private var hovering = false

    var body: some View {
        HStack(spacing: 4) {
            Text(session.title)
                .font(.ui(size: 14))
                .foregroundStyle(selected ? Theme.textPrimary : Theme.textSecondary)
                .lineLimit(1)
            Spacer(minLength: 0)
            if hovering {
                Button(action: onDelete) {
                    Image(systemName: "xmark").font(.ui(size: 10, weight: .semibold)).foregroundStyle(Theme.textTertiary)
                }
                .buttonStyle(.plain)
                .help("Delete")
            }
        }
        .padding(.horizontal, 10)
        .padding(.vertical, 7 * Zoom.shared.factor)
        .background(RoundedRectangle(cornerRadius: 10, style: .continuous)
            .fill(selected ? Theme.selected : (hovering ? Theme.hover : .clear)))
        .contentShape(Rectangle())
        .onHover { hovering = $0 }
        .onTapGesture(perform: action)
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

