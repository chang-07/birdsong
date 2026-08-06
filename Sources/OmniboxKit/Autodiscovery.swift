import Foundation

/// What an account needs to connect, worked out from an email address alone.
public struct MailServerSettings: Sendable, Equatable {
    public var imapHost: String
    public var imapPort: Int
    public var smtpHost: String?
    public var smtpPort: Int?
    public var username: String
    public var displayName: String
    /// True when the provider refuses ordinary passwords from mail clients.
    public var requiresAppPassword: Bool
    public var supportsOAuth: Bool
    /// Set when sending cannot work with what this build supports.
    public var sendingUnavailableReason: String?

    public init(
        imapHost: String, imapPort: Int = 993, smtpHost: String? = nil, smtpPort: Int? = nil,
        username: String, displayName: String, requiresAppPassword: Bool = false,
        supportsOAuth: Bool = false, sendingUnavailableReason: String? = nil
    ) {
        self.imapHost = imapHost
        self.imapPort = imapPort
        self.smtpHost = smtpHost
        self.smtpPort = smtpPort
        self.username = username
        self.displayName = displayName
        self.requiresAppPassword = requiresAppPassword
        self.supportsOAuth = supportsOAuth
        self.sendingUnavailableReason = sendingUnavailableReason
    }
}

/// Finds server settings for an address the way Thunderbird does: a built-in
/// table for the providers people actually use, then Mozilla's ISPDB, then a
/// conventional guess.
public enum Autodiscovery {

    public static func domain(of address: String) -> String {
        String(address.split(separator: "@").last ?? "").lowercased()
    }

    /// Providers worth hard-coding, either because they are common or because
    /// they have a quirk that autoconfig will not tell you about.
    public static func builtIn(for address: String) -> MailServerSettings? {
        let domain = domain(of: address)
        let display = String(address.split(separator: "@").first ?? "")

        switch domain {
        case "gmail.com", "googlemail.com":
            return MailServerSettings(
                imapHost: "imap.gmail.com", smtpHost: "smtp.gmail.com", smtpPort: 465,
                username: address, displayName: display,
                requiresAppPassword: true, supportsOAuth: true
            )
        case "icloud.com", "me.com", "mac.com":
            return MailServerSettings(
                imapHost: "imap.mail.me.com", smtpHost: "smtp.mail.me.com", smtpPort: 587,
                username: address, displayName: display,
                requiresAppPassword: true, supportsOAuth: false,
                // iCloud offers STARTTLS on 587 only, which this build cannot do.
                sendingUnavailableReason:
                    "iCloud only offers SMTP over STARTTLS on port 587, which Omnibox does not support yet. "
                    + "This account will be read-only."
            )
        case "fastmail.com", "fastmail.fm":
            return MailServerSettings(
                imapHost: "imap.fastmail.com", smtpHost: "smtp.fastmail.com", smtpPort: 465,
                username: address, displayName: display, requiresAppPassword: true
            )
        case "outlook.com", "hotmail.com", "live.com":
            return MailServerSettings(
                imapHost: "outlook.office365.com", smtpHost: "smtp-mail.outlook.com", smtpPort: 587,
                username: address, displayName: display, requiresAppPassword: true,
                sendingUnavailableReason:
                    "Outlook offers SMTP over STARTTLS on port 587, which Omnibox does not support yet. "
                    + "This account will be read-only."
            )
        case "yahoo.com":
            return MailServerSettings(
                imapHost: "imap.mail.yahoo.com", smtpHost: "smtp.mail.yahoo.com", smtpPort: 465,
                username: address, displayName: display, requiresAppPassword: true
            )
        case "proton.me", "protonmail.com":
            return MailServerSettings(
                imapHost: "127.0.0.1", imapPort: 1143, smtpHost: "127.0.0.1", smtpPort: 1025,
                username: address, displayName: display,
                sendingUnavailableReason:
                    "Proton Mail only speaks IMAP through its local Bridge application, "
                    + "which must be installed and running."
            )
        default:
            return nil
        }
    }

    /// Mozilla's ISPDB — the same database Thunderbird queries.
    public static func lookupISPDB(
        for address: String, session: URLSession = .shared
    ) async -> MailServerSettings? {
        let domain = domain(of: address)
        guard !domain.isEmpty,
              let url = URL(string: "https://autoconfig.thunderbird.net/v1.1/\(domain)") else { return nil }

        var request = URLRequest(url: url)
        request.timeoutInterval = 8
        guard let (data, response) = try? await session.data(for: request),
              let status = (response as? HTTPURLResponse)?.statusCode,
              (200..<300).contains(status) else { return nil }

        return parseAutoconfig(data, address: address)
    }

    /// Extracts the first usable IMAP and SMTP server from an autoconfig
    /// document. A small hand-rolled scan is enough — the schema is shallow and
    /// this avoids pulling in an XML parser delegate for six fields.
    static func parseAutoconfig(_ data: Data, address: String) -> MailServerSettings? {
        let xml = String(decoding: data, as: UTF8.self)
        let display = String(address.split(separator: "@").first ?? "")

        guard let imap = server(in: xml, type: "imap") else { return nil }
        let smtp = server(in: xml, type: "smtp")

        // Only implicit TLS is usable for sending in this build.
        var reason: String?
        if let smtp, smtp.socketType.lowercased() != "ssl" {
            reason = "This provider offers SMTP over STARTTLS on port \(smtp.port), "
                + "which Omnibox does not support yet. The account will be read-only."
        }

        return MailServerSettings(
            imapHost: imap.host,
            imapPort: imap.port,
            smtpHost: smtp?.socketType.lowercased() == "ssl" ? smtp?.host : nil,
            smtpPort: smtp?.socketType.lowercased() == "ssl" ? smtp?.port : nil,
            username: resolveUsername(imap.username, address: address),
            displayName: display,
            sendingUnavailableReason: reason
        )
    }

    struct DiscoveredServer {
        let host: String
        let port: Int
        let socketType: String
        let username: String?
    }

    static func server(in xml: String, type: String) -> DiscoveredServer? {
        // <incomingServer type="imap"> … </incomingServer>
        let tag = type == "imap" ? "incomingServer" : "outgoingServer"
        guard let range = xml.range(of: "<\(tag)[^>]*type=\"\(type)\"[^>]*>", options: .regularExpression),
              let end = xml.range(of: "</\(tag)>", range: range.upperBound..<xml.endIndex) else { return nil }

        let block = String(xml[range.upperBound..<end.lowerBound])
        guard let host = element("hostname", in: block),
              let portText = element("port", in: block), let port = Int(portText) else { return nil }

        return DiscoveredServer(
            host: host,
            port: port,
            socketType: element("socketType", in: block) ?? "SSL",
            username: element("username", in: block)
        )
    }

    static func element(_ name: String, in xml: String) -> String? {
        guard let open = xml.range(of: "<\(name)>"),
              let close = xml.range(of: "</\(name)>", range: open.upperBound..<xml.endIndex) else { return nil }
        return String(xml[open.upperBound..<close.lowerBound]).trimmingCharacters(in: .whitespacesAndNewlines)
    }

    /// Autoconfig writes usernames as %EMAILADDRESS% or %EMAILLOCALPART%.
    static func resolveUsername(_ template: String?, address: String) -> String {
        guard let template else { return address }
        let localPart = String(address.split(separator: "@").first ?? "")
        return template
            .replacingOccurrences(of: "%EMAILADDRESS%", with: address)
            .replacingOccurrences(of: "%EMAILLOCALPART%", with: localPart)
    }

    /// The full resolution order.
    public static func settings(for address: String, session: URLSession = .shared) async -> MailServerSettings {
        if let known = builtIn(for: address) { return known }
        if let discovered = await lookupISPDB(for: address, session: session) { return discovered }

        // Last resort: the convention most hosts follow.
        let domain = domain(of: address)
        return MailServerSettings(
            imapHost: "imap.\(domain)", smtpHost: "smtp.\(domain)", smtpPort: 465,
            username: address, displayName: String(address.split(separator: "@").first ?? "")
        )
    }
}
