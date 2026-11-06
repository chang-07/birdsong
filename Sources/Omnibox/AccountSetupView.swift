import SwiftUI
import AppKit
import OmniboxKit

/// Add-account flow, in two steps: pick a service, then type two fields.
///
/// Server discovery happens inside Connect rather than behind a button — the
/// user should never have to ask the app to look something up. Server fields
/// stay hidden unless a connection actually fails.
struct AccountSetupView: View {
    @Bindable var model: AppModel
    @Environment(\.dismiss) private var dismiss

    enum Choice: String, CaseIterable, Identifiable {
        case gmail, outlook, icloud, fastmail, otherEmail, beeper, imessage, matrix
        var id: String { rawValue }

        var title: String {
            switch self {
            case .gmail: return "Gmail"
            case .icloud: return "iCloud Mail"
            case .fastmail: return "Fastmail"
            case .outlook: return "Outlook"
            case .otherEmail: return "Other email"
            case .matrix: return "Matrix"
            case .beeper: return "Beeper"
            case .imessage: return "iMessage"
            }
        }

        var subtitle: String {
            switch self {
            case .gmail: return "Google Workspace or personal"
            case .icloud: return "Receive only — Apple blocks third-party sending"
            case .fastmail: return "Send and receive"
            case .outlook: return "Outlook.com, Hotmail, Microsoft 365"
            case .otherEmail: return "Any IMAP provider, found automatically"
            case .matrix: return "matrix.org or your own homeserver"
            case .beeper: return "WhatsApp, Instagram, Messenger, Discord, LinkedIn, Signal…"
            case .imessage: return "Messages on this Mac"
            }
        }

        var symbol: String {
            switch self {
            case .gmail, .otherEmail, .fastmail: return "envelope.fill"
            case .icloud: return "cloud.fill"
            case .outlook: return "envelope.badge.fill"
            case .matrix: return "bubble.left.and.bubble.right.fill"
            case .beeper: return "bubble.left.and.text.bubble.right.fill"
            case .imessage: return "message.fill"
            }
        }

        var colorHex: String {
            switch self {
            case .gmail: return "#E16259"
            case .icloud: return "#529CCA"
            case .fastmail: return "#2383E2"
            case .outlook: return "#9A6DD7"
            case .otherEmail: return "#787774"
            case .matrix: return "#4DAB6D"
            case .beeper: return "#7B61FF"
            case .imessage: return "#34C759"
            }
        }

        var isMatrix: Bool { self == .matrix }

        /// Sample address, used as the field placeholder.
        var placeholder: String {
            switch self {
            case .gmail: return "you@gmail.com"
            case .icloud: return "you@icloud.com"
            case .fastmail: return "you@fastmail.com"
            case .outlook: return "you@outlook.com"
            case .otherEmail: return "you@example.com"
            case .matrix: return "@you:matrix.org"
            case .beeper, .imessage: return ""
            }
        }

        /// Where to create an app password, when the provider demands one.
        var appPasswordURL: URL? {
            switch self {
            case .gmail: return URL(string: "https://myaccount.google.com/apppasswords")
            case .icloud: return URL(string: "https://account.apple.com")
            case .fastmail: return URL(string: "https://app.fastmail.com/settings/security/apppasswords")
            case .outlook: return URL(string: "https://account.microsoft.com/security")
            case .otherEmail, .matrix, .beeper, .imessage: return nil
            }
        }

        var passwordLabel: String {
            appPasswordURL == nil ? "Password" : "App password"
        }
    }

    var initialChoice: Choice? = nil
    @State private var choice: Choice?
    @State private var address = ""
    @State private var password = ""
    @State private var homeserver = "https://matrix.org"
    @State private var homeserverEdited = false
    @State private var connecting = false
    @State private var status: Status?

    // Google sign-in
    @State private var useAppPassword = false
    @State private var showingClientSetup = false
    @State private var clientID = GoogleAppCredentials.clientID ?? ""
    @State private var clientSecret = GoogleAppCredentials.clientSecret ?? ""

    // Only surfaced when a connection has actually failed.
    @State private var showServerFields = false
    @State private var imapHost = ""
    @State private var imapPort = "993"
    @State private var smtpHost = ""
    @State private var smtpPort = "465"
    @State private var username = ""

    enum Status {
        case working(String)
        case success(String)
        case failure(String)
    }

    var body: some View {
        VStack(alignment: .leading, spacing: 0) {
            header
            Divider().overlay(Theme.divider)

            ScrollView {
                if choice == nil { providerList } else { credentialsForm }
            }

            if choice != nil {
                Divider().overlay(Theme.divider)
                footer
            }
        }
        .frame(width: 480, height: choice == nil ? 560 : 520)
        .background(Theme.page)
        .onAppear { if let initialChoice, choice == nil { select(initialChoice) } }
    }

    // MARK: - Header

    private var header: some View {
        HStack(spacing: 10) {
            if choice != nil {
                Button {
                    choice = nil
                    status = nil
                    showServerFields = false
                } label: {
                    Image(systemName: "chevron.left")
                        .font(.ui(size: 14, weight: .medium))
                        .foregroundStyle(Theme.textSecondary)
                }
                .buttonStyle(.plain)
            }

            VStack(alignment: .leading, spacing: 2) {
                Text(choice.map { "Connect \($0.title)" } ?? "Add an account")
                    .font(.ui(size: 17, weight: .semibold))
                    .foregroundStyle(Theme.textPrimary)
                Text("Stored in your login keychain, never in a file.")
                    .font(.omniMeta)
                    .foregroundStyle(Theme.textTertiary)
            }
            Spacer()
        }
        .padding(.horizontal, 18)
        .padding(.vertical, 13)
    }

    // MARK: - Step one

    private var providerList: some View {
        VStack(alignment: .leading, spacing: 3) {
            ForEach(Choice.allCases) { option in
                if option == .gmail || option == .beeper {
                    Text(option == .gmail ? "Email" : "Chats")
                        .font(.ui(size: 11, weight: .medium))
                        .foregroundStyle(Theme.textQuaternary)
                        .padding(.horizontal, 10)
                        .padding(.top, option == .gmail ? 2 : 12)
                        .padding(.bottom, 2)
                }
                NotionRow(padding: EdgeInsets(top: 9, leading: 10, bottom: 9, trailing: 10)) {
                    select(option)
                } content: {
                    HStack(spacing: 11) {
                        Image(systemName: option.symbol)
                            .font(.ui(size: 15))
                            .foregroundStyle(Color(hexString: option.colorHex))
                            .frame(width: 20)

                        VStack(alignment: .leading, spacing: 1) {
                            Text(option.title)
                                .font(.omniTitle)
                                .foregroundStyle(Theme.textPrimary)
                            Text(option.subtitle)
                                .font(.ui(size: 12.5))
                                .foregroundStyle(Theme.textTertiary)
                        }

                        Spacer()
                        Image(systemName: "chevron.right")
                            .font(.ui(size: 11.5))
                            .foregroundStyle(Theme.textTertiary)
                    }
                }
            }
        }
        .padding(.horizontal, 12)
        .padding(.vertical, 10)
    }

    private func select(_ option: Choice) {
        choice = option
        status = nil
        address = ""
        password = ""
        showServerFields = false

        // Prefill what we already know so the fields stay empty of busywork.
        if let known = Autodiscovery.builtIn(for: "x@\(defaultDomain(for: option))") {
            imapHost = known.imapHost
            imapPort = String(known.imapPort)
            smtpHost = known.smtpHost ?? ""
            smtpPort = known.smtpPort.map(String.init) ?? "465"
        }
    }

    private func defaultDomain(for option: Choice) -> String {
        switch option {
        case .gmail: return "gmail.com"
        case .icloud: return "icloud.com"
        case .fastmail: return "fastmail.com"
        case .outlook: return "outlook.com"
        case .otherEmail, .matrix, .beeper, .imessage: return "example.com"
        }
    }

    // MARK: - Step two

    @ViewBuilder
    private var credentialsForm: some View {
        let option = choice ?? .otherEmail

        if option == .gmail && !useAppPassword {
            googleSignIn
        } else if option == .beeper {
            BeeperConnectForm(model: model) { dismiss() }
        } else if option == .imessage {
            IMessageConnectForm(model: model) { dismiss() }
        } else if option == .outlook && !useAppPassword {
            MicrosoftConnectForm(model: model) { dismiss() }
        } else {
            passwordForm(option)
        }
    }

    /// The Gmail path: one button, no fields. The address comes back with the
    /// token, so there is nothing to type at all.
    @ViewBuilder
    private var googleSignIn: some View {
        VStack(alignment: .leading, spacing: 14) {
            if showingClientSetup || !GoogleAppCredentials.isConfigured {
                clientSetup
            } else {
                VStack(alignment: .leading, spacing: 10) {
                    Text("Sign in through Google in your browser. Birdsong never sees your password, "
                         + "and there is no app password to create.")
                        .font(.omniBody)
                        .foregroundStyle(Theme.textSecondary)
                        .fixedSize(horizontal: false, vertical: true)

                    Button {
                        Task { await connectGoogle() }
                    } label: {
                        HStack(spacing: 7) {
                            if connecting {
                                ProgressView().controlSize(.small)
                            } else {
                                Image(systemName: "arrow.up.forward.square")
                            }
                            Text(connecting ? "Waiting for Google…" : "Sign in with Google")
                                .font(.omniTitle)
                        }
                        .frame(maxWidth: .infinity)
                        .padding(.vertical, 9)
                        .background(
                            RoundedRectangle(cornerRadius: Theme.radius, style: .continuous)
                                .fill(Theme.accent)
                        )
                        .foregroundStyle(.white)
                    }
                    .buttonStyle(.plain)
                    .disabled(connecting)

                    HStack(spacing: 12) {
                        Button("Use an app password instead") { useAppPassword = true }
                            .buttonStyle(.plain)
                            .font(.ui(size: 12.5))
                            .foregroundStyle(Theme.accent)
                        Button("Change Google client") { showingClientSetup = true }
                            .buttonStyle(.plain)
                            .font(.ui(size: 12.5))
                            .foregroundStyle(Theme.textTertiary)
                    }
                }
            }

            if let status { statusView(status) }
            Spacer(minLength: 0)
        }
        .padding(18)
    }

    /// One-time setup. Google will not issue tokens to an unregistered client,
    /// and shipping a secret inside an open source app would not be a secret,
    /// so this is asked once and reused by every account afterwards.
    @ViewBuilder
    private var clientSetup: some View {
        VStack(alignment: .leading, spacing: 12) {
            VStack(alignment: .leading, spacing: 5) {
                Text("One-time setup")
                    .font(.omniTitle)
                    .foregroundStyle(Theme.textPrimary)
                Text("Google only issues tokens to a registered app. Create a free Desktop client "
                     + "once and every Google account you add afterwards is a single click.")
                    .font(.ui(size: 12.5))
                    .foregroundStyle(Theme.textSecondary)
                    .fixedSize(horizontal: false, vertical: true)
            }

            VStack(alignment: .leading, spacing: 3) {
                ForEach(Array(clientSetupSteps.enumerated()), id: \.offset) { index, step in
                    HStack(alignment: .top, spacing: 7) {
                        Text("\(index + 1).")
                            .font(.ui(size: 12.5, weight: .medium))
                            .foregroundStyle(Theme.textTertiary)
                            .frame(width: 14, alignment: .trailing)
                        Text(step)
                            .font(.ui(size: 12.5))
                            .foregroundStyle(Theme.textSecondary)
                            .fixedSize(horizontal: false, vertical: true)
                    }
                }
            }
            .padding(10)
            .background(
                RoundedRectangle(cornerRadius: Theme.radius, style: .continuous).fill(Theme.hover)
            )

            Button {
                NSWorkspace.shared.open(URL(string: "https://console.cloud.google.com/apis/credentials")!)
            } label: {
                HStack(spacing: 4) {
                    Text("Open Google Cloud Console")
                    Image(systemName: "arrow.up.forward.square")
                }
                .font(.ui(size: 12.5))
                .foregroundStyle(Theme.accent)
            }
            .buttonStyle(.plain)

            field("Client ID") { TextField("…apps.googleusercontent.com", text: $clientID) }
            field("Client secret") { SecureField("", text: $clientSecret) }

            HStack(spacing: 12) {
                Button("Save and continue") { saveClient() }
                .buttonStyle(.borderedProminent)
                .disabled(
                    clientID.trimmingCharacters(in: .whitespaces).isEmpty
                    || clientSecret.trimmingCharacters(in: .whitespaces).isEmpty
                )

                Button("Use an app password instead") { useAppPassword = true }
                    .buttonStyle(.plain)
                    .font(.ui(size: 12.5))
                    .foregroundStyle(Theme.accent)
            }
        }
    }

    private var clientSetupSteps: [String] {
        [
            "Create or pick any project.",
            "APIs & Services → Library → enable the Gmail API.",
            "OAuth consent screen → External → add yourself as a test user.",
            "Credentials → Create credentials → OAuth client ID → Desktop app.",
            "Copy the client ID and secret below.",
        ]
    }

    @ViewBuilder
    private func passwordForm(_ option: Choice) -> some View {
        VStack(alignment: .leading, spacing: 14) {
            field(option.isMatrix ? "User ID" : "Email address") {
                TextField(option.placeholder, text: $address)
                    .onSubmit { Task { await connect() } }
            }

            VStack(alignment: .leading, spacing: 6) {
                field(option.passwordLabel) {
                    SecureField("", text: $password)
                        .onSubmit { Task { await connect() } }
                }

                if let url = option.appPasswordURL {
                    Button {
                        NSWorkspace.shared.open(url)
                    } label: {
                        HStack(spacing: 4) {
                            Text("Create an app password")
                            Image(systemName: "arrow.up.forward.square")
                        }
                        .font(.ui(size: 12.5))
                        .foregroundStyle(Theme.accent)
                    }
                    .buttonStyle(.plain)
                }
            }

            if option.isMatrix {
                DisclosureGroup("Homeserver", isExpanded: $showServerFields) {
                    VStack(alignment: .leading, spacing: 5) {
                        field("") {
                            TextField("found automatically", text: $homeserver)
                                .onChange(of: homeserver) { _, _ in homeserverEdited = true }
                        }
                        Text("Left alone, this is discovered from your user ID.")
                            .font(.ui(size: 12))
                            .foregroundStyle(Theme.textTertiary)
                    }
                    .padding(.top, 8)
                }
                .font(.omniMeta)
                .foregroundStyle(Theme.textSecondary)
            } else if showServerFields {
                serverFields
            }

            if option == .gmail {
                Button("Sign in with Google instead") { useAppPassword = false }
                    .buttonStyle(.plain)
                    .font(.ui(size: 12.5))
                    .foregroundStyle(Theme.accent)
            }

            if let status { statusView(status) }

            Spacer(minLength: 0)
        }
        .padding(18)
    }

    private var serverFields: some View {
        VStack(alignment: .leading, spacing: 9) {
            Text("Server settings")
                .font(.omniLabel)
                .foregroundStyle(Theme.textSecondary)
            field("Username") { TextField("", text: $username) }
            HStack(spacing: 9) {
                field("IMAP") { TextField("", text: $imapHost) }
                field("Port") { TextField("", text: $imapPort) }.frame(width: 74)
            }
            HStack(spacing: 9) {
                field("SMTP") { TextField("", text: $smtpHost) }
                field("Port") { TextField("", text: $smtpPort) }.frame(width: 74)
            }
        }
        .padding(11)
        .background(
            RoundedRectangle(cornerRadius: Theme.radius, style: .continuous).fill(Theme.hover)
        )
    }

    private func field<Content: View>(
        _ label: String, @ViewBuilder content: () -> Content
    ) -> some View {
        VStack(alignment: .leading, spacing: 4) {
            if !label.isEmpty {
                Text(label)
                    .font(.omniLabel)
                    .foregroundStyle(Theme.textSecondary)
            }
            content()
                .textFieldStyle(.plain)
                .font(.omniBody)
                .foregroundStyle(Theme.textPrimary)
                .padding(.horizontal, 9)
                .padding(.vertical, 7)
                .background(
                    RoundedRectangle(cornerRadius: Theme.radius, style: .continuous).fill(Theme.field)
                )
                .overlay(
                    RoundedRectangle(cornerRadius: Theme.radius, style: .continuous)
                        .stroke(Theme.divider, lineWidth: 1)
                )
        }
    }

    @ViewBuilder
    private func statusView(_ status: Status) -> some View {
        switch status {
        case .working(let text):
            HStack(spacing: 7) {
                ProgressView().controlSize(.small)
                Text(text).font(.omniMeta).foregroundStyle(Theme.textSecondary)
            }
        case .success(let text):
            banner(text, symbol: "checkmark.circle.fill", color: "#4DAB6D")
        case .failure(let text):
            banner(text, symbol: "exclamationmark.circle.fill", color: "#E16259")
        }
    }

    private func banner(_ text: String, symbol: String, color: String) -> some View {
        HStack(alignment: .top, spacing: 7) {
            Image(systemName: symbol)
                .font(.ui(size: 12.5))
                .foregroundStyle(Color(hexString: color))
            Text(text)
                .font(.ui(size: 12.5))
                .foregroundStyle(Theme.textSecondary)
                .textSelection(.enabled)
                .fixedSize(horizontal: false, vertical: true)
        }
        .padding(10)
        .frame(maxWidth: .infinity, alignment: .leading)
        .background(
            RoundedRectangle(cornerRadius: Theme.radius, style: .continuous)
                .fill(Color(hexString: color).opacity(0.10))
        )
    }

    private var footer: some View {
        HStack {
            Button("Cancel") { dismiss() }
                .keyboardShortcut(.cancelAction)
            Spacer()
            Button {
                Task { await connect() }
            } label: {
                HStack(spacing: 6) {
                    if connecting { ProgressView().controlSize(.small) }
                    Text("Connect")
                }
            }
            .buttonStyle(.borderedProminent)
            .disabled(address.isEmpty || password.isEmpty || connecting)
            .keyboardShortcut(.defaultAction)
            .opacity(showsConnectButton ? 1 : 0)
            .disabled(!showsConnectButton)
        }
        .padding(.horizontal, 18)
        .padding(.vertical, 12)
    }

    // MARK: - Connecting

    private func connect() async {
        guard !address.isEmpty, !password.isEmpty, !connecting else { return }
        connecting = true
        defer { connecting = false }

        // Providers display app passwords in groups ("abcd efgh ijkl mnop"),
        // and pasting one verbatim would fail for a reason nobody could guess.
        password = password.filter { !$0.isWhitespace }
        address = address.trimmingCharacters(in: .whitespaces)

        if choice?.isMatrix == true {
            await connectMatrix()
        } else {
            await connectMail()
        }
    }

    private var showsConnectButton: Bool {
        switch choice {
        case .gmail, .outlook: return useAppPassword
        case .beeper, .imessage: return false
        default: return true
        }
    }

    /// Saves the one-time client credentials, reporting anything that goes
    /// wrong rather than leaving the button looking inert.
    private func saveClient() {
        let id = clientID.trimmingCharacters(in: .whitespacesAndNewlines)
        let secret = clientSecret.trimmingCharacters(in: .whitespacesAndNewlines)

        guard !id.isEmpty, !secret.isEmpty else {
            status = .failure("Both the client ID and the client secret are needed.")
            return
        }
        guard id.hasSuffix(".apps.googleusercontent.com") else {
            status = .failure(
                "That does not look like a Google client ID — it should end in "
                + ".apps.googleusercontent.com"
            )
            return
        }

        do {
            try GoogleAppCredentials.store(clientID: id, clientSecret: secret)
        } catch {
            status = .failure(
                "Could not save the client credentials: "
                + ((error as? LocalizedError)?.errorDescription ?? "\(error)")
            )
            return
        }

        guard GoogleAppCredentials.isConfigured else {
            status = .failure("The credentials did not save.")
            return
        }

        showingClientSetup = false
        status = .success("Google client saved. Sign in below.")
    }

    /// The whole Gmail path: browser consent, then the address and the mailbox
    /// are both discovered rather than typed.
    private func connectGoogle() async {
        guard let clientID = GoogleAppCredentials.clientID else {
            showingClientSetup = true
            return
        }
        connecting = true
        defer { connecting = false }

        status = .working("Waiting for Google in your browser…")
        let client = OAuthClient(clientID: clientID, clientSecret: GoogleAppCredentials.clientSecret)

        let tokens: OAuthTokens
        do {
            tokens = try await client.authorize(loginHint: nil)
        } catch {
            status = .failure((error as? LocalizedError)?.errorDescription ?? "\(error)")
            return
        }

        guard let refresh = tokens.refreshToken else {
            status = .failure(
                "Google returned no refresh token, so the sign-in would not survive a restart. "
                + "Remove Birdsong (or your app's name) at myaccount.google.com/permissions and try again."
            )
            return
        }
        guard let signedInAddress = tokens.email else {
            status = .failure(
                "Google did not say which account signed in. Make sure the OAuth consent screen "
                + "includes the email scope."
            )
            return
        }

        let id = AccountConfig.makeID(label: "gmail", address: signedInAddress)
        let imapConfig = AccountConfig.ServerConfig(
            host: "imap.gmail.com", port: 993, user: signedInAddress
        )
        let smtpConfig = AccountConfig.ServerConfig(
            host: "smtp.gmail.com", port: 465, user: signedInAddress
        )

        status = .working("Signing in to \(signedInAddress)…")
        let result = await AccountSetup.testMail(
            imap: imapConfig, smtp: smtpConfig, mailbox: "INBOX",
            secret: .accessToken(tokens.accessToken)
        )

        guard result.succeeded else {
            status = .failure(
                (result.receiveError ?? "Could not open the mailbox.")
                + "  If this mentions IMAP being disabled, enable it in Gmail settings."
            )
            return
        }

        try? Keychain.set(refresh, for: Keychain.key(accountID: id, purpose: .oauthRefresh))
        if let secret = GoogleAppCredentials.clientSecret {
            try? Keychain.set(secret, for: Keychain.key(accountID: id, purpose: .oauthClientSecret))
        }

        var config = AccountConfig(id: id, kind: .imap, label: "Gmail", address: signedInAddress)
        config.displayName = String(signedInAddress.split(separator: "@").first ?? "")
        config.auth = .oauth
        config.imap = imapConfig
        config.smtp = result.canSend ? smtpConfig : nil
        config.mailbox = "INBOX"
        config.backfill = 80
        config.oauthClientID = clientID
        config.color = Choice.gmail.colorHex

        model.addAccount(config)

        let count = result.messageCount.map { " Syncing \($0) messages." } ?? ""
        status = .success("Connected \(signedInAddress).\(count)")

        try? await Task.sleep(for: .milliseconds(1100))
        dismiss()
    }

    private func connectMail() async {
        guard address.contains("@") else {
            status = .failure("That does not look like an email address.")
            return
        }

        // Discovery is part of connecting, not a separate thing to ask for.
        status = .working("Looking up \(Autodiscovery.domain(of: address))…")
        let discovered = await Autodiscovery.settings(for: address)

        // Hand-entered server fields win once they are on screen.
        let host = showServerFields && !imapHost.isEmpty ? imapHost : discovered.imapHost
        let port = showServerFields ? (Int(imapPort) ?? 993) : discovered.imapPort
        let user = showServerFields && !username.isEmpty ? username : discovered.username
        let outHost = showServerFields ? smtpHost : (discovered.smtpHost ?? "")
        let outPort = showServerFields ? (Int(smtpPort) ?? 465) : (discovered.smtpPort ?? 465)

        let imapConfig = AccountConfig.ServerConfig(host: host, port: port, user: user)
        let smtpUsable = !outHost.isEmpty && discovered.sendingUnavailableReason == nil
        let smtpConfig = smtpUsable
            ? AccountConfig.ServerConfig(host: outHost, port: outPort, user: user)
            : nil

        status = .working("Signing in to \(host)…")
        let result = await AccountSetup.testMail(
            imap: imapConfig, smtp: smtpConfig, mailbox: "INBOX", secret: .password(password)
        )

        guard result.succeeded else {
            // Only now are server fields worth showing, prefilled with the guess.
            if !showServerFields {
                imapHost = host
                imapPort = String(port)
                smtpHost = outHost
                smtpPort = String(outPort)
                username = user
                withAnimation { showServerFields = true }
            }
            status = .failure(explain(result.receiveError ?? "Could not sign in."))
            return
        }

        let id = AccountConfig.makeID(label: Autodiscovery.domain(of: address), address: address)
        try? Keychain.set(password, for: Keychain.key(accountID: id, purpose: .imap))
        if smtpConfig != nil {
            try? Keychain.set(password, for: Keychain.key(accountID: id, purpose: .smtp))
        }

        var config = AccountConfig(
            id: id,
            kind: .imap,
            label: choice?.title ?? Autodiscovery.domain(of: address),
            address: address.lowercased()
        )
        config.displayName = discovered.displayName
        config.auth = .password
        config.imap = imapConfig
        config.smtp = result.canSend ? smtpConfig : nil
        config.mailbox = "INBOX"
        config.backfill = 80
        config.color = choice.map(\.colorHex) ?? Theme.suggestedColor(for: model.accountCount)

        model.addAccount(config)

        let count = result.messageCount.map { " Syncing \($0) messages." } ?? ""
        status = .success(
            config.smtp == nil
                ? "Connected.\(count) This account is receive-only."
                : "Connected.\(count)"
        )

        try? await Task.sleep(for: .milliseconds(1100))
        dismiss()
    }

    private func connectMatrix() async {
        let userID = address.hasPrefix("@") ? address : "@\(address)"

        // Unless the field was edited by hand, resolve the homeserver from the
        // user id — the domain in a Matrix id is not always the server.
        var url: URL?
        if homeserverEdited {
            url = URL(string: homeserver)
        } else {
            status = .working("Finding the homeserver for \(userID)…")
            url = await AccountSetup.discoverHomeserver(forUserID: userID)
            if let url { homeserver = url.absoluteString }
        }

        guard let url else {
            status = .failure("Could not work out which homeserver to use. Open Homeserver and set it.")
            withAnimation { showServerFields = true }
            return
        }
        status = .working("Signing in to \(url.host ?? homeserver)…")

        guard await AccountSetup.probeHomeserver(url) else {
            status = .failure(
                "\(url.host ?? homeserver) did not answer a Matrix API request. "
                + "Open Homeserver to set it manually."
            )
            withAnimation { showServerFields = true }
            return
        }

        let (token, error) = await AccountSetup.testMatrix(
            homeserver: url, userID: userID, password: password
        )
        guard let token else {
            status = .failure(explain(error ?? "Sign-in failed."))
            return
        }

        let id = AccountConfig.makeID(label: "matrix", address: userID)
        try? Keychain.set(token, for: Keychain.key(accountID: id, purpose: .matrixToken))
        try? Keychain.set(password, for: Keychain.key(accountID: id, purpose: .matrix))

        var config = AccountConfig(
            id: id, kind: .matrix, label: url.host ?? "Matrix", address: userID
        )
        config.homeserver = homeserver
        config.color = Choice.matrix.colorHex

        model.addAccount(config)
        status = .success("Connected to \(url.host ?? homeserver).")

        try? await Task.sleep(for: .milliseconds(1100))
        dismiss()
    }

    /// Turn a raw protocol rejection into something worth reading.
    private func explain(_ error: String) -> String {
        let lowered = error.lowercased()
        if lowered.contains("authenticationfailed") || lowered.contains("invalid credentials")
            || lowered.contains("authentication failed") || lowered.contains("forbidden") {
            switch choice {
            case .gmail:
                return "Gmail rejected that password. Ordinary account passwords do not work — "
                    + "use the 16-character app password from the link above."
            case .icloud:
                return "iCloud rejected that password. It needs an app-specific password, "
                    + "not your Apple ID password."
            case .matrix:
                return "The homeserver rejected that user ID or password."
            default:
                return "The server rejected those credentials: \(error)"
            }
        }
        if lowered.contains("timed out") || lowered.contains("not find") || lowered.contains("hostname") {
            return "Could not reach the server. Check the address, or open Server settings to correct it."
        }
        return error
    }
}

extension Theme {
    /// Cycles through a calm palette so each new account gets its own chip.
    static func suggestedColor(for index: Int) -> String {
        let palette = ["#2383E2", "#4DAB6D", "#D9A33D", "#9A6DD7", "#E16259", "#529CCA"]
        return palette[index % palette.count]
    }
}
