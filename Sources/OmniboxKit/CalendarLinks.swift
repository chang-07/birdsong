import Foundation

public struct CalendarLink: Codable, Identifiable, Hashable, Sendable {
    public enum Provider: String, Codable, Sendable { case google, microsoft }

    public var id: String
    public var provider: Provider
    public var email: String
    public var clientID: String

    public var label: String { provider == .google ? "Google · \(email)" : "Outlook · \(email)" }
}

extension OAuthProvider {
    public static let googleCalendar = OAuthProvider(
        authorizationEndpoint: OAuthProvider.google.authorizationEndpoint,
        tokenEndpoint: OAuthProvider.google.tokenEndpoint,
        scope: "https://www.googleapis.com/auth/calendar.readonly openid email"
    )

    public static let microsoftCalendar = OAuthProvider(
        authorizationEndpoint: OAuthProvider.microsoft.authorizationEndpoint,
        tokenEndpoint: OAuthProvider.microsoft.tokenEndpoint,
        scope: "https://graph.microsoft.com/Calendars.Read https://graph.microsoft.com/User.Read offline_access openid email",
        sendsScopeOnRefresh: true
    )
}

public actor CalendarLinks {
    public static let microsoftPublicClient = "9e5f94bc-e8a4-4e73-b8be-63364c29d753"

    private let fileURL: URL
    private var tokens: [String: OAuthTokens] = [:]

    public init(directory: URL) {
        fileURL = directory.appendingPathComponent("calendars.json")
    }

    public func all() -> [CalendarLink] {
        guard let data = try? Data(contentsOf: fileURL) else { return [] }
        return (try? JSONDecoder().decode([CalendarLink].self, from: data)) ?? []
    }

    private func save(_ links: [CalendarLink]) throws {
        let encoder = JSONEncoder()
        encoder.outputFormatting = [.prettyPrinted, .sortedKeys]
        try FileManager.default.createDirectory(at: fileURL.deletingLastPathComponent(), withIntermediateDirectories: true)
        try encoder.encode(links).write(to: fileURL, options: .atomic)
    }

    private static func secretKey(_ id: String, _ purpose: Keychain.Purpose) -> String {
        Keychain.key(accountID: "calendar-\(id)", purpose: purpose)
    }

    private static func client(for provider: CalendarLink.Provider, clientID: String, secret: String?) -> OAuthClient {
        OAuthClient(provider: provider == .google ? .googleCalendar : .microsoftCalendar,
                    clientID: clientID, clientSecret: secret)
    }

    public func link(_ provider: CalendarLink.Provider, clientID: String, clientSecret: String?,
                     loginHint: String?) async throws -> CalendarLink {
        let client = Self.client(for: provider, clientID: clientID, secret: clientSecret)
        let issued = try await client.authorize(loginHint: loginHint)
        guard let refresh = issued.refreshToken else {
            throw OAuthError("the sign-in did not return a refresh token, so the calendar could not stay linked")
        }
        var email = issued.email ?? loginHint ?? ""
        if email.isEmpty, provider == .microsoft { email = (try? await Self.graphEmail(issued.accessToken)) ?? "Outlook" }
        let id = "\(provider.rawValue)-\(email.lowercased().filter { $0.isLetter || $0.isNumber })"
        try Keychain.set(refresh, for: Self.secretKey(id, .oauthRefresh))
        if let clientSecret { try Keychain.set(clientSecret, for: Self.secretKey(id, .oauthClientSecret)) }
        let link = CalendarLink(id: id, provider: provider, email: email, clientID: clientID)
        var links = all().filter { $0.id != id }
        links.append(link)
        try save(links)
        tokens[id] = issued
        return link
    }

    public func unlink(_ id: String) throws {
        try save(all().filter { $0.id != id })
        _ = Keychain.delete(Self.secretKey(id, .oauthRefresh))
        _ = Keychain.delete(Self.secretKey(id, .oauthClientSecret))
        tokens[id] = nil
    }

    private func accessToken(_ link: CalendarLink) async throws -> String {
        if let cached = tokens[link.id], !cached.isExpired { return cached.accessToken }
        guard let refresh = Keychain.get(Self.secretKey(link.id, .oauthRefresh)) else {
            throw OAuthError("\(link.label) is no longer signed in; link it again")
        }
        let secret = Keychain.get(Self.secretKey(link.id, .oauthClientSecret))
        let fresh = try await Self.client(for: link.provider, clientID: link.clientID, secret: secret)
            .refresh(refreshToken: refresh)
        if let rotated = fresh.refreshToken, rotated != refresh {
            try? Keychain.set(rotated, for: Self.secretKey(link.id, .oauthRefresh))
        }
        tokens[link.id] = fresh
        return fresh.accessToken
    }

    public func events(from start: Date, to end: Date) async -> (events: [CalendarEvent], errors: [String]) {
        var events: [CalendarEvent] = []
        var errors: [String] = []
        for link in all() {
            do {
                let token = try await accessToken(link)
                switch link.provider {
                case .google: events += try await Self.google(token: token, from: start, to: end)
                case .microsoft: events += try await Self.outlook(token: token, from: start, to: end, label: link.label)
                }
            } catch {
                errors.append("\(link.label): \(error.localizedDescription)")
            }
        }
        return (events.sorted { $0.start < $1.start }, errors)
    }

    // MARK: - Google Calendar API

    private static var iso: ISO8601DateFormatter {
        let f = ISO8601DateFormatter(); f.formatOptions = [.withInternetDateTime]; return f
    }

    private static func getJSON(_ url: URL, token: String, headers: [String: String] = [:]) async throws -> [String: Any] {
        var request = URLRequest(url: url)
        request.setValue("Bearer \(token)", forHTTPHeaderField: "Authorization")
        for (k, v) in headers { request.setValue(v, forHTTPHeaderField: k) }
        let (data, response) = try await URLSession.shared.data(for: request)
        let json = (try? JSONSerialization.jsonObject(with: data)) as? [String: Any] ?? [:]
        guard let http = response as? HTTPURLResponse, http.statusCode == 200 else {
            let message = ((json["error"] as? [String: Any])?["message"] as? String) ?? "HTTP \((response as? HTTPURLResponse)?.statusCode ?? 0)"
            throw OAuthError(message)
        }
        return json
    }

    static func google(token: String, from start: Date, to end: Date) async throws -> [CalendarEvent] {
        let list = try await getJSON(URL(string: "https://www.googleapis.com/calendar/v3/users/me/calendarList?minAccessRole=reader")!, token: token)
        var out: [CalendarEvent] = []
        for cal in (list["items"] as? [[String: Any]]) ?? [] {
            guard (cal["selected"] as? Bool) ?? true, let calID = cal["id"] as? String else { continue }
            let name = (cal["summaryOverride"] as? String) ?? (cal["summary"] as? String) ?? "Google"
            let color = (cal["backgroundColor"] as? String) ?? "#4285F4"
            var comps = URLComponents(string: "https://www.googleapis.com/calendar/v3/calendars/\(calID.addingPercentEncoding(withAllowedCharacters: .urlPathAllowed.subtracting(CharacterSet(charactersIn: "@#/"))) ?? calID)/events")!
            comps.queryItems = [
                URLQueryItem(name: "timeMin", value: iso.string(from: start)),
                URLQueryItem(name: "timeMax", value: iso.string(from: end)),
                URLQueryItem(name: "singleEvents", value: "true"),
                URLQueryItem(name: "orderBy", value: "startTime"),
                URLQueryItem(name: "maxResults", value: "250"),
            ]
            guard let url = comps.url, let page = try? await getJSON(url, token: token) else { continue }
            for e in (page["items"] as? [[String: Any]]) ?? [] {
                if (e["status"] as? String) == "cancelled" { continue }
                guard let s = e["start"] as? [String: Any], let f = e["end"] as? [String: Any],
                      let (startDate, allDay) = parseGoogle(s), let (endDate, _) = parseGoogle(f) else { continue }
                out.append(CalendarEvent(id: "g-\(e["id"] as? String ?? UUID().uuidString)",
                                         title: (e["summary"] as? String) ?? "(untitled)",
                                         start: startDate, end: endDate, allDay: allDay, calendar: name,
                                         colorHex: color, location: e["location"] as? String,
                                         notes: e["description"] as? String))
            }
        }
        return out
    }

    static func parseGoogle(_ field: [String: Any]) -> (Date, Bool)? {
        if let dt = field["dateTime"] as? String, let d = ISO8601DateFormatter().date(from: dt) { return (d, false) }
        if let day = field["date"] as? String {
            let f = DateFormatter(); f.dateFormat = "yyyy-MM-dd"; f.timeZone = .current
            if let d = f.date(from: day) { return (d, true) }
        }
        return nil
    }

    // MARK: - Microsoft Graph

    static func graphEmail(_ token: String) async throws -> String? {
        let me = try await getJSON(URL(string: "https://graph.microsoft.com/v1.0/me?$select=mail,userPrincipalName")!, token: token)
        return (me["mail"] as? String) ?? (me["userPrincipalName"] as? String)
    }

    static func outlook(token: String, from start: Date, to end: Date, label: String) async throws -> [CalendarEvent] {
        var comps = URLComponents(string: "https://graph.microsoft.com/v1.0/me/calendarView")!
        comps.queryItems = [
            URLQueryItem(name: "startDateTime", value: iso.string(from: start)),
            URLQueryItem(name: "endDateTime", value: iso.string(from: end)),
            URLQueryItem(name: "$top", value: "250"),
            URLQueryItem(name: "$select", value: "id,subject,start,end,isAllDay,location,isCancelled"),
            URLQueryItem(name: "$orderby", value: "start/dateTime"),
        ]
        let page = try await getJSON(comps.url!, token: token, headers: ["Prefer": "outlook.timezone=\"UTC\""])
        let f = DateFormatter()
        f.locale = Locale(identifier: "en_US_POSIX")
        f.timeZone = TimeZone(identifier: "UTC")
        f.dateFormat = "yyyy-MM-dd'T'HH:mm:ss"
        func date(_ v: Any?) -> Date? {
            guard let s = (v as? [String: Any])?["dateTime"] as? String else { return nil }
            return f.date(from: String(s.prefix(19)))
        }
        return ((page["value"] as? [[String: Any]]) ?? []).compactMap { e in
            if (e["isCancelled"] as? Bool) == true { return nil }
            guard let s = date(e["start"]), let t = date(e["end"]) else { return nil }
            let place = (e["location"] as? [String: Any])?["displayName"] as? String
            return CalendarEvent(id: "o-\(e["id"] as? String ?? UUID().uuidString)",
                                 title: (e["subject"] as? String) ?? "(untitled)",
                                 start: s, end: t, allDay: (e["isAllDay"] as? Bool) ?? false,
                                 calendar: label, colorHex: "#0F6CBD",
                                 location: (place?.isEmpty ?? true) ? nil : place)
        }
    }
}
