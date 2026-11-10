import Foundation

public enum MailDispatch {
    public static var defaultConfigURL: URL {
        let base = FileManager.default.urls(for: .applicationSupportDirectory, in: .userDomainMask).first
            ?? URL(fileURLWithPath: NSHomeDirectory())
        return base.appendingPathComponent("Omnibox/config.json")
    }

    public static func send(_ item: OutboxItem, configURL: URL = defaultConfigURL) async throws {
        guard let env = item.envelope else { throw ConnectorError("draft \(item.id) is not an email") }
        let cfg = try Configuration.load(from: configURL)
        guard let acct = cfg.accounts.first(where: { $0.id == item.accountID }) else {
            throw ConnectorError("mail account \(item.accountID) is not configured")
        }
        guard let smtp = acct.smtp else { throw ConnectorError("\(acct.address) has no SMTP settings") }
        let recipients = env.to + env.cc
        guard !recipients.isEmpty else { throw ConnectorError("email has no recipients") }

        let message = MessageBuilder.reply(
            fromName: acct.displayName ?? acct.address, fromAddress: acct.address,
            to: env.to, cc: env.cc, subject: env.subject, body: item.body,
            inReplyTo: env.inReplyTo, references: env.references
        )
        let auth = try await CredentialResolver(config: acct).smtpAuth()
        let client = SMTPClient(host: smtp.host, port: UInt16(exactly: smtp.port ?? 465) ?? 465)
        switch auth.secret {
        case .password(let p): try await client.open(user: auth.username, password: p)
        case .accessToken(let t): try await client.open(user: auth.username, accessToken: t)
        }
        try await client.deliver(envelopeFrom: acct.address, recipients: recipients, message: message)
    }
}
