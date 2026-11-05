import SwiftUI
import OmniboxKit

struct CalendarView: View {
    @Bindable var model: AppModel

    private var z: CGFloat { Zoom.shared.factor }
    private var hourHeight: CGFloat { 52 * z }
    private let cal = Calendar.current

    private var days: [Date] {
        (0..<7).compactMap { cal.date(byAdding: .day, value: $0, to: model.weekStart) }
    }

    var body: some View {
        Group {
            if model.hasAnyCalendar { content } else { connect }
        }
        .frame(maxWidth: .infinity, maxHeight: .infinity)
        .background(Theme.page)
        .onAppear { model.loadCalendar() }
    }

    // MARK: - Access

    private var connect: some View {
        VStack(spacing: 16) {
            Image(systemName: "calendar").font(.ui(size: 30, weight: .light)).foregroundStyle(Theme.textTertiary)
            Text("Link a calendar")
                .font(.ui(size: 22, weight: .medium)).foregroundStyle(Theme.textPrimary)
            Text("See your week next to your messages, and let the assistant check when you are free. Read-only: Birdsong never changes events.")
                .font(.ui(size: 14)).foregroundStyle(Theme.textSecondary)
                .multilineTextAlignment(.center).frame(maxWidth: 440)
            VStack(spacing: 8) {
                linkButtons
            }
            .frame(maxWidth: 320)
            if model.linkingCalendar {
                HStack(spacing: 8) {
                    ProgressView().controlSize(.small)
                    Text("Finish signing in in your browser…").font(.ui(size: 13)).foregroundStyle(Theme.textTertiary)
                }
            }
        }
    }

    @ViewBuilder
    private var linkButtons: some View {
        ForEach(model.googleMailAccounts, id: \.id) { acct in
            ConnectRow(title: "Google Calendar", detail: acct.address, symbol: "g.circle") {
                model.linkCalendar(.google, hint: acct)
            }
        }
        if model.googleMailAccounts.isEmpty {
            ConnectRow(title: "Google Calendar", detail: "Sign in with Google", symbol: "g.circle") {
                model.linkCalendar(.google, hint: nil)
            }
        }
        ForEach(model.microsoftMailAccounts, id: \.id) { acct in
            ConnectRow(title: "Outlook", detail: acct.address, symbol: "envelope.circle") {
                model.linkCalendar(.microsoft, hint: acct)
            }
        }
        ConnectRow(title: "Outlook", detail: model.microsoftMailAccounts.isEmpty ? "Sign in with Microsoft" : "Another Microsoft account",
                   symbol: "envelope.circle") {
            model.linkCalendar(.microsoft, hint: nil)
        }
        if model.calendarAccess != .granted {
            ConnectRow(title: "Calendar app", detail: model.calendarAccess == .denied ? "Turn on in System Settings" : "iCloud and anything already in Calendar",
                       symbol: "calendar.circle") {
                if model.calendarAccess == .denied,
                   let url = URL(string: "x-apple.systempreferences:com.apple.preference.security?Privacy_Calendars") {
                    NSWorkspace.shared.open(url)
                } else {
                    model.requestCalendarAccess()
                }
            }
        }
    }

    // MARK: - Week

    private var content: some View {
        HStack(spacing: 0) {
            VStack(spacing: 0) {
                header
                dayHeaders
                allDayRow
                Rectangle().fill(Theme.divider).frame(height: 1)
                ScrollViewReader { proxy in
                    OmniScroll {
                        grid.id("grid")
                    }
                    .defaultScrollAnchor(.init(x: 0, y: 8.0 / 24.0))
                    .scrollContentBackground(.hidden)
                    .onAppear {
                        Task { @MainActor in
                            try? await Task.sleep(for: .milliseconds(50))
                            proxy.scrollTo("hour-8", anchor: .top)
                        }
                    }
                }
            }
            Rectangle().fill(Theme.divider).frame(width: 1)
            agenda.frame(width: 300 * z)
        }
    }

    private var header: some View {
        HStack(spacing: 10) {
            Text(monthTitle).font(.ui(size: 20, weight: .semibold)).foregroundStyle(Theme.textPrimary)
            Text(rangeTitle).font(.ui(size: 14)).foregroundStyle(Theme.textTertiary)
            Spacer()
            if model.linkingCalendar { ProgressView().controlSize(.small) }
            if !model.calendarErrors.isEmpty {
                Image(systemName: "exclamationmark.triangle")
                    .font(.ui(size: 13))
                    .foregroundStyle(Theme.destructive)
                    .help(model.calendarErrors.joined(separator: "\n"))
            }
            Menu {
                ForEach(model.linkedCalendars) { link in
                    Menu(link.label) {
                        Button("Unlink", role: .destructive) { model.unlinkCalendar(link) }
                    }
                }
                if model.calendarAccess == .granted { Text("Calendar app: on") }
                Divider()
                ForEach(model.googleMailAccounts, id: \.id) { acct in
                    Button("Link Google Calendar · \(acct.address)") { model.linkCalendar(.google, hint: acct) }
                }
                ForEach(model.microsoftMailAccounts, id: \.id) { acct in
                    Button("Link Outlook · \(acct.address)") { model.linkCalendar(.microsoft, hint: acct) }
                }
                Button("Link another Outlook account") { model.linkCalendar(.microsoft, hint: nil) }
                if model.calendarAccess != .granted {
                    Button("Use Calendar app calendars") { model.requestCalendarAccess() }
                }
            } label: {
                Text("Calendars").font(.ui(size: 13.5))
            }
            .menuStyle(.borderlessButton)
            .fixedSize()
            Button("Ask about my week") {
                model.ask("Look at my calendar this week and my messages. Anything I should prepare for or reply to before these events?")
            }
            .buttonStyle(PillStyle())
            HStack(spacing: 4) {
                IconButton(symbol: "chevron.left", help: "Previous week") { model.shiftWeek(-1) }
                Button("Today") { model.shiftWeek(0) }.buttonStyle(PillStyle(filled: true))
                IconButton(symbol: "chevron.right", help: "Next week") { model.shiftWeek(1) }
            }
        }
        .padding(.horizontal, 20)
        .padding(.vertical, 14)
    }

    private var monthTitle: String {
        let f = DateFormatter(); f.dateFormat = "LLLL yyyy"
        return f.string(from: model.weekStart)
    }

    private var rangeTitle: String {
        let f = DateFormatter(); f.dateFormat = "MMM d"
        let end = cal.date(byAdding: .day, value: 6, to: model.weekStart) ?? model.weekStart
        return "\(f.string(from: model.weekStart)) – \(f.string(from: end))"
    }

    private var gutter: CGFloat { 56 * z }

    private var dayHeaders: some View {
        HStack(spacing: 0) {
            Color.clear.frame(width: gutter, height: 1)
            ForEach(days, id: \.self) { day in
                let today = cal.isDateInToday(day)
                VStack(spacing: 4) {
                    Text(Self.weekday.string(from: day).uppercased())
                        .font(.ui(size: 11, weight: .medium)).tracking(0.6)
                        .foregroundStyle(Theme.textTertiary)
                    Text("\(cal.component(.day, from: day))")
                        .font(.ui(size: 17, weight: today ? .bold : .regular))
                        .foregroundStyle(today ? Theme.primaryForeground : Theme.textPrimary)
                        .frame(width: 32 * z, height: 32 * z)
                        .background(Circle().fill(today ? Theme.primary : Color.clear))
                }
                .frame(maxWidth: .infinity)
            }
        }
        .padding(.bottom, 8)
    }

    private var allDayRow: some View {
        let allDay = model.events.filter(\.allDay)
        return Group {
            if !allDay.isEmpty {
                HStack(alignment: .top, spacing: 0) {
                    Text("all-day").font(.ui(size: 11)).foregroundStyle(Theme.textTertiary)
                        .frame(width: gutter, alignment: .trailing).padding(.trailing, 8)
                    ForEach(days, id: \.self) { day in
                        VStack(spacing: 3) {
                            ForEach(allDay.filter { cal.isDate($0.start, inSameDayAs: day) || ($0.start < day && $0.end > day) }) { e in
                                EventChip(event: e, compact: true)
                            }
                        }
                        .frame(maxWidth: .infinity)
                        .padding(.horizontal, 2)
                    }
                }
                .padding(.vertical, 6)
            }
        }
    }

    private var grid: some View {
        HStack(alignment: .top, spacing: 0) {
            VStack(spacing: 0) {
                ForEach(0..<24, id: \.self) { h in
                    Text(h == 0 ? "" : Self.hourLabel(h))
                        .font(.ui(size: 11)).foregroundStyle(Theme.textTertiary)
                        .frame(width: gutter - 8, height: hourHeight, alignment: .topTrailing)
                        .offset(y: -7)
                        .id("hour-\(h)")
                }
            }
            .frame(width: gutter, alignment: .leading)
            ForEach(days, id: \.self) { day in
                ZStack(alignment: .topLeading) {
                    VStack(spacing: 0) {
                        ForEach(0..<24, id: \.self) { _ in
                            Rectangle().fill(Color.clear).frame(height: hourHeight)
                                .overlay(alignment: .top) { Rectangle().fill(Theme.divider).frame(height: 1) }
                        }
                    }
                    GeometryReader { geo in
                        let laid = layout(for: day)
                        ForEach(laid, id: \.event.id) { item in
                            let w = geo.size.width / CGFloat(item.lanes)
                            EventChip(event: item.event, compact: item.height < 40 * z)
                                .frame(width: max(w - 4, 10), height: max(item.height - 2, 18 * z))
                                .offset(x: w * CGFloat(item.lane) + 2, y: item.top + 1)
                        }
                        if cal.isDateInToday(day) {
                            let now = Date()
                            let y = CGFloat(now.timeIntervalSince(cal.startOfDay(for: now)) / 3600) * hourHeight
                            HStack(spacing: 0) {
                                Circle().fill(Theme.destructive).frame(width: 8, height: 8)
                                Rectangle().fill(Theme.destructive).frame(height: 1.5)
                            }
                            .offset(x: -4, y: y - 4)
                        }
                    }
                }
                .frame(maxWidth: .infinity)
                .background(cal.isDateInWeekend(day) ? Theme.hover.opacity(0.6) : Color.clear)
                .overlay(alignment: .leading) { Rectangle().fill(Theme.divider).frame(width: 1) }
            }
        }
        .frame(height: hourHeight * 24)
    }

    private struct Placed { let event: CalendarEvent; let top: CGFloat; let height: CGFloat; let lane: Int; let lanes: Int }

    private func layout(for day: Date) -> [Placed] {
        let start = cal.startOfDay(for: day)
        let end = cal.date(byAdding: .day, value: 1, to: start) ?? start
        let events = model.events.filter { !$0.allDay && $0.start < end && $0.end > start }.sorted { $0.start < $1.start }
        var lanesEnd: [Date] = []
        var assigned: [(CalendarEvent, Int)] = []
        for e in events {
            if let free = lanesEnd.firstIndex(where: { $0 <= e.start }) {
                lanesEnd[free] = e.end; assigned.append((e, free))
            } else {
                lanesEnd.append(e.end); assigned.append((e, lanesEnd.count - 1))
            }
        }
        let lanes = max(lanesEnd.count, 1)
        return assigned.map { e, lane in
            let s = max(e.start, start), f = min(e.end, end)
            let top = CGFloat(s.timeIntervalSince(start) / 3600) * hourHeight
            let height = CGFloat(f.timeIntervalSince(s) / 3600) * hourHeight
            return Placed(event: e, top: top, height: height, lane: lane, lanes: lanes)
        }
    }

    // MARK: - Agenda

    private var agenda: some View {
        let upcoming = model.events.filter { $0.end >= Date() }.prefix(12)
        return VStack(alignment: .leading, spacing: 0) {
            Text("Coming up").font(.ui(size: 15, weight: .semibold)).foregroundStyle(Theme.textPrimary)
                .padding(.horizontal, 18).padding(.top, 18).padding(.bottom, 10)
            if upcoming.isEmpty {
                Text("Nothing else this week.").font(.ui(size: 13.5)).foregroundStyle(Theme.textTertiary)
                    .padding(.horizontal, 18)
            }
            OmniScroll {
                VStack(alignment: .leading, spacing: 2) {
                    ForEach(Array(upcoming)) { e in
                        AgendaRow(event: e) {
                            model.ask("I have \(e.title) on \(Self.agendaDay.string(from: e.start)) at \(e.start.clockLabel). Is there anything in my messages or mail about it?")
                        }
                    }
                }
                .padding(.horizontal, 8)
            }
            .scrollContentBackground(.hidden)
        }
        .background(Theme.list)
    }

    static let weekday: DateFormatter = { let f = DateFormatter(); f.dateFormat = "EEE"; return f }()
    static let agendaDay: DateFormatter = { let f = DateFormatter(); f.dateFormat = "EEEE, MMM d"; return f }()
    static func hourLabel(_ h: Int) -> String {
        h == 12 ? "12 PM" : (h < 12 ? "\(h) AM" : "\(h - 12) PM")
    }
}

private struct EventChip: View {
    let event: CalendarEvent
    let compact: Bool

    var body: some View {
        let color = Color(hexString: event.colorHex)
        VStack(alignment: .leading, spacing: 1) {
            Text(event.title)
                .font(.ui(size: 12.5, weight: .semibold))
                .foregroundStyle(Theme.textPrimary)
                .lineLimit(compact ? 1 : 2)
            if !compact {
                Text(event.allDay ? "All day" : "\(event.start.clockLabel)\(event.location.map { " · \($0)" } ?? "")")
                    .font(.ui(size: 11.5))
                    .foregroundStyle(Theme.textSecondary)
                    .lineLimit(1)
            }
        }
        .padding(.horizontal, 7)
        .padding(.vertical, compact ? 2 : 5)
        .frame(maxWidth: .infinity, maxHeight: .infinity, alignment: .topLeading)
        .background(RoundedRectangle(cornerRadius: 7, style: .continuous).fill(color.opacity(0.22)))
        .overlay(RoundedRectangle(cornerRadius: 7, style: .continuous).strokeBorder(color.opacity(0.45)))
        .help("\(event.title)\n\(event.calendar)")
    }
}

private struct AgendaRow: View {
    let event: CalendarEvent
    let action: () -> Void
    @State private var hovering = false

    var body: some View {
        HStack(alignment: .top, spacing: 10) {
            Circle().fill(Color(hexString: event.colorHex)).frame(width: 8, height: 8).padding(.top, 6)
            VStack(alignment: .leading, spacing: 2) {
                Text(event.title).font(.ui(size: 14, weight: .medium)).foregroundStyle(Theme.textPrimary).lineLimit(2)
                Text(subtitle).font(.ui(size: 12.5)).foregroundStyle(Theme.textTertiary).lineLimit(1)
            }
            Spacer(minLength: 0)
            if hovering {
                Image(systemName: "magnifyingglass").font(.ui(size: 11)).foregroundStyle(Theme.textTertiary).padding(.top, 4)
            }
        }
        .padding(.horizontal, 10)
        .padding(.vertical, 8)
        .background(RoundedRectangle(cornerRadius: 10, style: .continuous).fill(hovering ? Theme.hover : .clear))
        .contentShape(Rectangle())
        .onHover { hovering = $0 }
        .onTapGesture(perform: action)
        .help("Ask the assistant about this event")
    }

    private var subtitle: String {
        let day = Calendar.current.isDateInToday(event.start) ? "Today"
            : (Calendar.current.isDateInTomorrow(event.start) ? "Tomorrow" : CalendarView.weekday.string(from: event.start))
        let time = event.allDay ? "all day" : event.start.clockLabel
        return [day, time, event.location].compactMap { $0 }.joined(separator: " · ")
    }
}

private struct ConnectRow: View {
    let title: String
    let detail: String
    let symbol: String
    let action: () -> Void
    @State private var hovering = false

    var body: some View {
        Button(action: action) {
            HStack(spacing: 12) {
                Image(systemName: symbol).font(.ui(size: 18)).foregroundStyle(Theme.textSecondary)
                VStack(alignment: .leading, spacing: 1) {
                    Text(title).font(.ui(size: 14.5, weight: .medium)).foregroundStyle(Theme.textPrimary)
                    Text(detail).font(.ui(size: 12.5)).foregroundStyle(Theme.textTertiary).lineLimit(1)
                }
                Spacer()
                Image(systemName: "arrow.right").font(.ui(size: 12)).foregroundStyle(Theme.textTertiary)
            }
            .padding(.horizontal, 14).padding(.vertical, 10)
            .background(RoundedRectangle(cornerRadius: 14, style: .continuous).fill(hovering ? Theme.hover : Theme.raised))
            .overlay(RoundedRectangle(cornerRadius: 14, style: .continuous).strokeBorder(Theme.inputBorder))
            .contentShape(Rectangle())
        }
        .buttonStyle(.plain)
        .onHover { hovering = $0 }
    }
}
