import Foundation
import EventKit

public struct CalendarEvent: Identifiable, Hashable, Sendable {
    public let id: String
    public let title: String
    public let start: Date
    public let end: Date
    public let allDay: Bool
    public let calendar: String
    public let colorHex: String
    public let location: String?
    public let notes: String?

    public init(id: String, title: String, start: Date, end: Date, allDay: Bool, calendar: String,
                colorHex: String, location: String? = nil, notes: String? = nil) {
        self.id = id; self.title = title; self.start = start; self.end = end; self.allDay = allDay
        self.calendar = calendar; self.colorHex = colorHex; self.location = location; self.notes = notes
    }
}

public enum CalendarAccess: Sendable { case granted, denied, notDetermined }

public final class CalendarReader: @unchecked Sendable {
    private let store = EKEventStore()

    public init() {}

    public static var access: CalendarAccess {
        switch EKEventStore.authorizationStatus(for: .event) {
        case .fullAccess, .authorized: return .granted
        case .notDetermined: return .notDetermined
        default: return .denied
        }
    }

    public func requestAccess() async -> Bool {
        (try? await store.requestFullAccessToEvents()) ?? false
    }

    public func events(from start: Date, to end: Date) -> [CalendarEvent] {
        guard Self.access == .granted else { return [] }
        let predicate = store.predicateForEvents(withStart: start, end: end, calendars: nil)
        return store.events(matching: predicate).map { e in
            CalendarEvent(
                id: "\(e.eventIdentifier ?? UUID().uuidString)@\(e.startDate.map { Int64($0.timeIntervalSince1970) } ?? 0)",
                title: e.title ?? "(untitled)",
                start: e.startDate, end: e.endDate, allDay: e.isAllDay,
                calendar: e.calendar?.title ?? "",
                colorHex: Self.hex(e.calendar?.cgColor),
                location: e.location, notes: e.notes
            )
        }
        .sorted { $0.start < $1.start }
    }

    private static func hex(_ color: CGColor?) -> String {
        guard let c = color?.converted(to: CGColorSpace(name: CGColorSpace.sRGB)!, intent: .defaultIntent, options: nil),
              let comps = c.components, comps.count >= 3 else { return "#8A8A8A" }
        return String(format: "#%02X%02X%02X", Int(comps[0] * 255), Int(comps[1] * 255), Int(comps[2] * 255))
    }
}
