import SwiftUI
import OmniboxKit

struct SetupPrimaryButton: View {
    let title: String
    var busy = false
    var disabled = false
    let action: () -> Void

    var body: some View {
        Button(action: action) {
            HStack(spacing: 7) {
                if busy { ProgressView().controlSize(.small) }
                Text(title).font(.ui(size: 13.5, weight: .semibold))
            }
            .frame(maxWidth: .infinity)
            .frame(height: 34 * Zoom.shared.factor)
            .foregroundStyle(Theme.primaryForeground)
            .background(RoundedRectangle(cornerRadius: 8, style: .continuous).fill(Theme.primary.opacity(disabled ? 0.35 : 1)))
        }
        .buttonStyle(.plain)
        .disabled(disabled || busy)
    }
}

struct SetupStep: View {
    let number: Int
    let text: String

    var body: some View {
        HStack(alignment: .firstTextBaseline, spacing: 10) {
            Text("\(number)")
                .font(.ui(size: 11, weight: .semibold))
                .monospacedDigit()
                .frame(width: 18, height: 18)
                .background(Circle().fill(Theme.selected))
                .foregroundStyle(Theme.textSecondary)
            Text(.init(text))
                .font(.ui(size: 13))
                .foregroundStyle(Theme.textSecondary)
                .fixedSize(horizontal: false, vertical: true)
        }
    }
}

struct SetupResult: View {
    let text: String
    let ok: Bool

    var body: some View {
        HStack(alignment: .top, spacing: 8) {
            Image(systemName: ok ? "checkmark.circle.fill" : "exclamationmark.triangle.fill")
                .foregroundStyle(ok ? Theme.live : Theme.destructive)
            Text(text).font(.ui(size: 12.5)).foregroundStyle(Theme.textSecondary).fixedSize(horizontal: false, vertical: true)
        }
        .padding(10)
        .frame(maxWidth: .infinity, alignment: .leading)
        .background(RoundedRectangle(cornerRadius: 8).fill((ok ? Theme.live : Theme.destructive).opacity(0.08)))
    }
}

struct BeeperConnectForm: View {
    @Bindable var model: AppModel
    let onDone: () -> Void
    @State private var token = ""
    @State private var busy = false
    @State private var result: (String, Bool)?

    var body: some View {
        VStack(alignment: .leading, spacing: 14) {
            Text("Beeper Desktop bridges WhatsApp, Instagram, Messenger, Discord, LinkedIn, Signal, Telegram and more. Birdsong talks to it on this Mac, so your chats never pass through another server.")
                .font(.ui(size: 13)).foregroundStyle(Theme.textSecondary).fixedSize(horizontal: false, vertical: true)
            VStack(alignment: .leading, spacing: 8) {
                SetupStep(number: 1, text: "Install [Beeper Desktop](https://www.beeper.com/download) and sign in to the networks you use.")
                SetupStep(number: 2, text: "In Beeper, open **Settings → Developers** and turn on the **Desktop API**.")
                SetupStep(number: 3, text: "Create an access token there and paste it below.")
            }
            SecureField("Beeper access token", text: $token)
                .textFieldStyle(.roundedBorder)
            SetupPrimaryButton(title: busy ? "Checking…" : "Connect Beeper", busy: busy, disabled: token.trimmingCharacters(in: .whitespaces).isEmpty) {
                Task { await connect() }
            }
            if let result { SetupResult(text: result.0, ok: result.1) }
        }
        .padding(18)
    }

    private func connect() async {
        busy = true
        defer { busy = false }
        let t = token.trimmingCharacters(in: .whitespacesAndNewlines)
        do {
            let networks = try await BeeperClient.probe(token: t)
            try BeeperClient.saveToken(t)
            model.addAccount(AccountConfig(id: "beeper", kind: .beeper, label: "Beeper", address: "beeper"))
            let list = Array(Set(networks)).sorted().joined(separator: ", ")
            result = ("Connected. Syncing \(list.isEmpty ? "your chats" : list).", true)
            try? await Task.sleep(for: .milliseconds(1100))
            onDone()
        } catch {
            result = ("Couldn't reach Beeper Desktop: \(error.localizedDescription). Make sure Beeper is open and the Desktop API is on.", false)
        }
    }
}

struct IMessageConnectForm: View {
    @Bindable var model: AppModel
    let onDone: () -> Void
    @State private var access = IMessageReader.hasAccess
    @State private var result: (String, Bool)?

    var body: some View {
        VStack(alignment: .leading, spacing: 14) {
            Text("Birdsong reads Messages on this Mac directly. Sending goes through the Messages app, and only after you approve each message.")
                .font(.ui(size: 13)).foregroundStyle(Theme.textSecondary).fixedSize(horizontal: false, vertical: true)
            VStack(alignment: .leading, spacing: 8) {
                SetupStep(number: 1, text: "Sign in to Messages with your Apple ID on this Mac.")
                SetupStep(number: 2, text: "Give Birdsong **Full Disk Access** so it can read the Messages database.")
                SetupStep(number: 3, text: "Come back here and press Check again.")
            }
            HStack(spacing: 8) {
                Image(systemName: access ? "checkmark.circle.fill" : "lock.fill")
                    .foregroundStyle(access ? Theme.live : Theme.textTertiary)
                Text(access ? "Birdsong can read Messages" : "Full Disk Access is off")
                    .font(.ui(size: 13, weight: .medium))
                Spacer()
                if !access {
                    Button("Open Settings") {
                        if let url = URL(string: "x-apple.systempreferences:com.apple.preference.security?Privacy_AllFiles") {
                            NSWorkspace.shared.open(url)
                        }
                    }
                    .buttonStyle(GhostButtonStyle())
                    Button("Check again") { access = IMessageReader.hasAccess }
                        .buttonStyle(GhostButtonStyle())
                }
            }
            .padding(10)
            .background(RoundedRectangle(cornerRadius: 8).fill(Theme.field))
            SetupPrimaryButton(title: "Connect iMessage", disabled: !access) {
                model.addAccount(AccountConfig(id: "imessage", kind: .imessage, label: "iMessage", address: "me"))
                result = ("Connected. Your recent conversations are loading.", true)
                Task { try? await Task.sleep(for: .milliseconds(1000)); onDone() }
            }
            if let result { SetupResult(text: result.0, ok: result.1) }
        }
        .padding(18)
        .onReceive(NotificationCenter.default.publisher(for: NSApplication.didBecomeActiveNotification)) { _ in
            access = IMessageReader.hasAccess
        }
    }
}

struct MicrosoftConnectForm: View {
    @Bindable var model: AppModel
    let onDone: () -> Void
    @State private var clientID = MicrosoftAppCredentials.clientID ?? ""
    @State private var editingClient = MicrosoftAppCredentials.clientID == nil
    @State private var address = ""
    @State private var busy = false
    @State private var result: (String, Bool)?

    var body: some View {
        VStack(alignment: .leading, spacing: 14) {
            if editingClient {
                Text("One-time setup")
                    .font(.ui(size: 13.5, weight: .semibold))
                Text("Microsoft only signs in registered apps. Register a free one for yourself (about two minutes), then every Outlook account you add reuses it.")
                    .font(.ui(size: 13)).foregroundStyle(Theme.textSecondary).fixedSize(horizontal: false, vertical: true)
                VStack(alignment: .leading, spacing: 8) {
                    SetupStep(number: 1, text: "Open [App registrations](https://entra.microsoft.com/#view/Microsoft_AAD_RegisteredApps/ApplicationsListBlade) and choose **New registration**.")
                    SetupStep(number: 2, text: "Name it Birdsong and pick **Accounts in any organizational directory and personal Microsoft accounts**.")
                    SetupStep(number: 3, text: "Under Redirect URI choose **Public client/native** and enter `http://localhost`.")
                    SetupStep(number: 4, text: "In **API permissions**, add Microsoft Graph delegated **IMAP.AccessAsUser.All**, **SMTP.Send** and **offline_access**.")
                    SetupStep(number: 5, text: "Copy the **Application (client) ID** from the overview page.")
                }
                TextField("Application (client) ID", text: $clientID)
                    .textFieldStyle(.roundedBorder)
                SetupPrimaryButton(title: "Save", disabled: clientID.trimmingCharacters(in: .whitespaces).isEmpty) {
                    MicrosoftAppCredentials.clientID = clientID.trimmingCharacters(in: .whitespacesAndNewlines)
                    editingClient = false
                }
            } else {
                Text("Sign in through Microsoft in your browser. Works with Outlook.com, Hotmail and Microsoft 365 work or school accounts. Birdsong never sees your password.")
                    .font(.ui(size: 13)).foregroundStyle(Theme.textSecondary).fixedSize(horizontal: false, vertical: true)
                TextField("you@outlook.com", text: $address)
                    .textFieldStyle(.roundedBorder)
                SetupPrimaryButton(title: busy ? "Waiting for Microsoft…" : "Sign in with Microsoft", busy: busy,
                                   disabled: !address.contains("@")) {
                    Task { await connect() }
                }
                Button("Change app registration") { editingClient = true }
                    .buttonStyle(.plain)
                    .font(.ui(size: 12))
                    .foregroundStyle(Theme.textTertiary)
            }
            if let result { SetupResult(text: result.0, ok: result.1) }
        }
        .padding(18)
    }

    private func connect() async {
        guard let id = MicrosoftAppCredentials.clientID else { editingClient = true; return }
        busy = true
        defer { busy = false }
        let email = address.trimmingCharacters(in: .whitespaces).lowercased()
        let client = OAuthClient(provider: .microsoft, clientID: id, clientSecret: nil)
        let tokens: OAuthTokens
        do {
            tokens = try await client.authorize(loginHint: email)
        } catch {
            result = ((error as? LocalizedError)?.errorDescription ?? "\(error)", false)
            return
        }
        guard let refresh = tokens.refreshToken else {
            result = ("Microsoft returned no refresh token. Check that offline_access is in the app's API permissions.", false)
            return
        }
        let imap = AccountConfig.ServerConfig(host: "outlook.office365.com", port: 993, user: email)
        let smtp = AccountConfig.ServerConfig(host: "smtp.office365.com", port: 587, user: email)
        let test = await AccountSetup.testMail(imap: imap, smtp: smtp, mailbox: "INBOX", secret: .accessToken(tokens.accessToken))
        guard test.succeeded else {
            result = ((test.receiveError ?? "Could not open the mailbox.")
                      + " Work and school accounts sometimes need an admin to allow IMAP.", false)
            return
        }
        let accountID = AccountConfig.makeID(label: "outlook", address: email)
        try? Keychain.set(refresh, for: Keychain.key(accountID: accountID, purpose: .oauthRefresh))
        var config = AccountConfig(id: accountID, kind: .imap, label: "Outlook", address: email)
        config.displayName = String(email.split(separator: "@").first ?? "")
        config.auth = .oauth
        config.oauthProvider = "microsoft"
        config.oauthClientID = id
        config.imap = imap
        config.smtp = test.canSend ? smtp : nil
        config.mailbox = "INBOX"
        config.backfill = 80
        config.color = "#0F6CBD"
        model.addAccount(config)
        result = ("Connected \(email).\(test.messageCount.map { " Syncing \($0) messages." } ?? "")", true)
        try? await Task.sleep(for: .milliseconds(1100))
        onDone()
    }
}
