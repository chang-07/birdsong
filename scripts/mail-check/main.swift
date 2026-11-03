import Foundation

@main struct ResolverProbe {
    static func main() async {
        setbuf(stdout, nil)
        let url = FileManager.default.urls(for: .applicationSupportDirectory, in: .userDomainMask).first!
            .appendingPathComponent("Omnibox/config.json")
        guard let cfg = try? Configuration.load(from: url) else { print("❌ load config"); exit(1) }
        var failures = 0
        for acct in cfg.accounts where acct.kind == .imap {
            do {
                let auth = try await CredentialResolver(config: acct).imapAuth()
                if case .accessToken(let t) = auth.secret {
                    print("✅ \(acct.address): resolver refreshed an access token (\(t.count) chars)")
                } else { print("❌ \(acct.address): expected an access token"); failures += 1 }
            } catch { print("❌ \(acct.address): \(error)"); failures += 1 }
        }
        print(failures == 0 ? "✅ RESOLVER PROBE PASSED" : "❌ \(failures) failed")
        exit(failures == 0 ? 0 : 1)
    }
}
