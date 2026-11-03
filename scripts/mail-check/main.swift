import Foundation

@main struct MailCheck {
    static func main() async {
        setbuf(stdout, nil)
        let url = FileManager.default.urls(for: .applicationSupportDirectory, in: .userDomainMask).first!
            .appendingPathComponent("Omnibox/config.json")
        guard let cfg = try? Configuration.load(from: url) else { print("❌ load config"); exit(1) }
        var failures = 0
        for acct in cfg.accounts where acct.kind == .imap {
            do {
                let auth = try await CredentialResolver(config: acct).imapAuth()
                guard case .accessToken(let token) = auth.secret, let imap = acct.imap else {
                    print("❌ \(acct.address): no access token"); failures += 1; continue
                }
                let c = IMAPClient(host: imap.host, port: UInt16(imap.port ?? 993))
                try await c.connect()
                try await c.authenticateOAuth(user: auth.username, accessToken: token)
                let r = try await c.select(mailbox: acct.mailbox ?? "INBOX")
                await c.logout()
                print("✅ \(acct.address): refresh → XOAUTH2 → SELECT ok (\(r.text.prefix(40)))")
                if let smtp = acct.smtp {
                    let s = SMTPClient(host: smtp.host, port: UInt16(smtp.port ?? 465))
                    let sa = try await CredentialResolver(config: acct).smtpAuth()
                    guard case .accessToken(let st) = sa.secret else { continue }
                    try await s.open(user: sa.username, accessToken: st)
                    await s.quit()
                    print("✅ \(acct.address): SMTP \(smtp.host):\(smtp.port ?? 465) XOAUTH2 ok (nothing sent)")
                }
            } catch { print("❌ \(acct.address): \(error)"); failures += 1 }
        }
        print(failures == 0 ? "✅ MAIL CHECK PASSED" : "❌ \(failures) failed")
        exit(failures == 0 ? 0 : 1)
    }
}
