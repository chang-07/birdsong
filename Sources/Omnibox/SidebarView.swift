import SwiftUI
import OmniboxKit

struct SidebarView: View {
    @Bindable var model: AppModel
    @Namespace private var slide
    @State private var hovered: String?

    private var assistant: AssistantModel { model.assistant }
    private var z: CGFloat { Zoom.shared.factor }

    private var selectedKey: String? {
        switch model.mode {
        case .assistant: return assistant.turns.isEmpty ? "new" : "h-\(assistant.currentID)"
        case .inbox: return "inbox"
        case .calendar: return "calendar"
        }
    }

    var body: some View {
        VStack(alignment: .leading, spacing: 0) {
            brand
            VStack(spacing: 1) {
                row("new", "New ask", icon: "square.and.pencil", hint: KeyBindings.shared.hint(.assistant)) {
                    assistant.reset(); model.mode = .assistant
                } trailing: { EmptyView() }
                row("inbox", "Inbox", icon: "tray", hint: KeyBindings.shared.hint(.inbox)) {
                    model.accountFilter = nil; model.filter = .all; model.tab = .inbox
                } trailing: {
                    if model.inboxCount > 0 { Count(text: "\(model.inboxCount)") }
                }
                row("drafts", "Drafts to approve", icon: "doc.badge.ellipsis", hint: KeyBindings.shared.hint(.approvals)) {
                    model.loadOutbox(); model.showingOutbox = true
                } trailing: {
                    if model.pendingOutboxCount > 0 { AmberPill(count: model.pendingOutboxCount) }
                }
                row("calendar", "Calendar", icon: "calendar", hint: KeyBindings.shared.hint(.calendar)) {
                    model.mode = .calendar; model.loadCalendar()
                } trailing: {
                    if let next = nextEvent { Count(text: next) }
                }
            }
            OmniScroll {
                VStack(alignment: .leading, spacing: 1) {
                    ForEach(groupedHistory, id: \.label) { group in
                        GroupHeader(label: group.label)
                        ForEach(group.sessions) { session in
                            historyRow(session)
                        }
                    }
                }
                .padding(.bottom, 8)
            }
            .scrollContentBackground(.hidden)
            footer
        }
        .padding(.horizontal, 8)
        .padding(.bottom, 8)
        .frame(maxHeight: .infinity, alignment: .top)
        .background(Theme.sidebar.ignoresSafeArea())
        .animation(.spring(response: 0.32, dampingFraction: 0.86), value: selectedKey)
        .animation(.easeOut(duration: 0.16), value: hovered)
    }

    private var nextEvent: String? {
        let now = Date()
        guard let e = model.events.first(where: { !$0.allDay && $0.end > now && Calendar.current.isDateInToday($0.start) })
        else { return nil }
        return e.start <= now ? "Now" : e.start.formatted(date: .omitted, time: .shortened)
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
        HStack(spacing: 8) {
            QuillMark(size: 17 * z)
            Text("Birdsong").font(.ui(size: 13.5, weight: .semibold)).tracking(-0.1)
            Spacer(minLength: 0)
        }
        .foregroundStyle(Theme.textPrimary)
        .padding(.horizontal, 8)
        .padding(.top, 40)
        .padding(.bottom, 12)
        .background(WindowDragArea())
    }

    @ViewBuilder
    private func indicator(_ key: String) -> some View {
        if selectedKey == key {
            RoundedRectangle(cornerRadius: 6, style: .continuous)
                .fill(Theme.selected)
                .overlay(RoundedRectangle(cornerRadius: 6, style: .continuous).strokeBorder(Theme.hairlineHighlight, lineWidth: 1))
                .matchedGeometryEffect(id: "active", in: slide)
        } else if hovered == key {
            RoundedRectangle(cornerRadius: 6, style: .continuous)
                .fill(Theme.hover)
                .matchedGeometryEffect(id: "hover", in: slide)
        }
    }

    private func row<T: View>(_ key: String, _ title: String, icon: String, hint: String?,
                              action: @escaping () -> Void, @ViewBuilder trailing: () -> T) -> some View {
        let on = selectedKey == key || hovered == key
        return Button(action: action) {
            HStack(spacing: 9) {
                Image(systemName: icon)
                    .font(.ui(size: 12.5, weight: .regular))
                    .frame(width: 17 * z)
                    .foregroundStyle(on ? Theme.textPrimary : Theme.textTertiary)
                Text(title).font(.ui(size: 13.5))
                Spacer(minLength: 4)
                if hovered == key, let hint {
                    KeyHint(text: hint).transition(.opacity)
                } else {
                    trailing()
                }
            }
            .foregroundStyle(on ? Theme.textPrimary : Theme.textSecondary)
            .padding(.horizontal, 8)
            .frame(height: 30 * z)
            .background { indicator(key) }
            .contentShape(Rectangle())
        }
        .buttonStyle(.plain)
        .onHover { hovered = $0 ? key : (hovered == key ? nil : hovered) }
    }

    private func historyRow(_ session: AssistantSession) -> some View {
        let key = "h-\(session.id)"
        let on = selectedKey == key || hovered == key
        return HStack(spacing: 6) {
            Text(session.title)
                .font(.ui(size: 13))
                .foregroundStyle(on ? Theme.textPrimary : Theme.textTertiary)
                .lineLimit(1)
            Spacer(minLength: 4)
            if hovered == key {
                Button { assistant.delete(session) } label: {
                    Image(systemName: "xmark").font(.ui(size: 10, weight: .semibold)).foregroundStyle(Theme.textSecondary)
                }
                .buttonStyle(.plain)
                .help("Delete")
            } else {
                Text(shortTime(session.updatedAt))
                    .font(.ui(size: 11))
                    .monospacedDigit()
                    .foregroundStyle(Theme.textQuaternary)
            }
        }
        .padding(.horizontal, 8)
        .frame(height: 29 * z)
        .background { indicator(key) }
        .contentShape(Rectangle())
        .onHover { hovered = $0 ? key : (hovered == key ? nil : hovered) }
        .onTapGesture { assistant.open(session); model.mode = .assistant }
    }

    private func shortTime(_ date: Date) -> String {
        let cal = Calendar.current
        if cal.isDateInToday(date) { return date.formatted(date: .omitted, time: .shortened) }
        if let days = cal.dateComponents([.day], from: date, to: Date()).day, days < 7 {
            return date.formatted(.dateTime.weekday(.abbreviated))
        }
        return date.formatted(.dateTime.month(.abbreviated).day())
    }

    private var footer: some View {
        let live = model.statuses.filter { $0.state == .live }.count
        let failing = model.statuses.filter { $0.state == .error }
        let name = model.configuration.accounts.compactMap(\.displayName).first ?? NSFullUserName()
        return HStack(spacing: 10) {
            AvatarView(name: name, handle: "me", size: 26)
            VStack(alignment: .leading, spacing: 2) {
                Text(name).font(.ui(size: 13, weight: .semibold)).foregroundStyle(Theme.textPrimary).lineLimit(1)
                HStack(spacing: 6) {
                    LiveDot(ok: failing.isEmpty)
                    Text(failing.isEmpty ? "\(live) sources · live" : "\(failing.count) need attention")
                        .font(.ui(size: 11.5))
                        .foregroundStyle(failing.isEmpty ? Theme.textTertiary : Theme.destructive)
                        .lineLimit(1)
                }
            }
            Spacer(minLength: 0)
            Image(systemName: "chevron.up.chevron.down")
                .font(.ui(size: 10, weight: .semibold))
                .foregroundStyle(Theme.textTertiary)
        }
        .help(failing.compactMap { s in s.detail.map { "\(s.account.label): \($0)" } }.joined(separator: "\n"))
        .padding(.horizontal, 6)
        .padding(.top, 10)
        .padding(.bottom, 2)
        .overlay(alignment: .top) { Rectangle().fill(Theme.divider).frame(height: 1) }
        .contentShape(Rectangle())
        .onTapGesture { model.showingAccounts = true }
    }
}

private struct GroupHeader: View {
    let label: String

    var body: some View {
        HStack(spacing: 8) {
            Text(label).font(.ui(size: 11, weight: .medium)).foregroundStyle(Theme.textQuaternary)
            LinearGradient(colors: [Theme.divider, .clear], startPoint: .leading, endPoint: .trailing)
                .frame(height: 1)
        }
        .padding(.horizontal, 8)
        .padding(.top, 20)
        .padding(.bottom, 6)
    }
}

struct KeyHint: View {
    let text: String

    var body: some View {
        Text(text)
            .font(.system(size: 10 * Zoom.shared.factor, weight: .medium, design: .monospaced))
            .foregroundStyle(Theme.textTertiary)
            .padding(.horizontal, 4)
            .frame(minWidth: 17 * Zoom.shared.factor, minHeight: 17 * Zoom.shared.factor)
            .background(RoundedRectangle(cornerRadius: 4, style: .continuous).fill(Theme.sidebar))
            .overlay(RoundedRectangle(cornerRadius: 4, style: .continuous).strokeBorder(Theme.inputBorder))
    }
}

private struct Count: View {
    let text: String

    var body: some View {
        Text(text).font(.ui(size: 11.5, weight: .medium)).monospacedDigit().foregroundStyle(Theme.textTertiary)
    }
}

struct AmberPill: View {
    let count: Int

    var body: some View {
        Text("\(count)")
            .font(.ui(size: 10.5, weight: .semibold))
            .monospacedDigit()
            .foregroundStyle(Theme.amber)
            .padding(.horizontal, 6)
            .frame(minHeight: 16 * Zoom.shared.factor)
            .background(RoundedRectangle(cornerRadius: 5, style: .continuous).fill(Theme.amber.opacity(0.10)))
            .overlay(RoundedRectangle(cornerRadius: 5, style: .continuous).strokeBorder(Theme.amber.opacity(0.24)))
    }
}

private struct LiveDot: View {
    let ok: Bool
    @State private var pulse = false

    var body: some View {
        Circle()
            .fill(ok ? Theme.live : Theme.destructive)
            .frame(width: 6, height: 6)
            .background(
                Circle().stroke(ok ? Theme.live : Theme.destructive, lineWidth: 1)
                    .scaleEffect(pulse ? 2.4 : 1)
                    .opacity(ok ? 0 : (pulse ? 0 : 0.6))
            )
            .onAppear { animate(!ok) }
            .onChange(of: ok) { _, ok in animate(!ok) }
    }

    private func animate(_ on: Bool) {
        if on {
            withAnimation(.easeOut(duration: 2.4).repeatForever(autoreverses: false)) { pulse = true }
        } else {
            withAnimation(.linear(duration: 0)) { pulse = false }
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
