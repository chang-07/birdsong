import SwiftUI
import OmniboxKit

/// The Accounts window: what is connected, what is failing, and the way in to
/// adding or removing one.
struct AccountsView: View {
    @Bindable var model: AppModel
    @State private var showingSetup = false
    @State private var pendingRemoval: AccountConfig?
    @State private var importingKeysFor: AccountConfig?

    var body: some View {
        VStack(alignment: .leading, spacing: 0) {
            HStack {
                VStack(alignment: .leading, spacing: 2) {
                    Text("Accounts")
                        .font(.system(size: 16, weight: .semibold))
                        .foregroundStyle(Theme.textPrimary)
                    Text("Passwords and tokens are kept in your login keychain.")
                        .font(.omniMeta)
                        .foregroundStyle(Theme.textTertiary)
                }
                Spacer()
                Button {
                    showingSetup = true
                } label: {
                    Label("Add Account", systemImage: "plus")
                }
                .buttonStyle(.borderedProminent)
            }
            .padding(20)

            Divider().overlay(Theme.divider)

            if model.configuredAccounts.isEmpty {
                VStack(spacing: 6) {
                    Spacer()
                    Text("No accounts yet")
                        .font(.omniTitle)
                        .foregroundStyle(Theme.textSecondary)
                    Text("Add an email or Matrix account to start filling the inbox.")
                        .font(.omniMeta)
                        .foregroundStyle(Theme.textTertiary)
                    Spacer()
                }
                .frame(maxWidth: .infinity)
            } else {
                ScrollView {
                    VStack(spacing: 6) {
                        ForEach(model.configuredAccounts) { config in
                            row(for: config)
                        }
                    }
                    .padding(16)
                }
            }
        }
        .frame(width: 560, height: 460)
        .background(Theme.page)
        .sheet(isPresented: $showingSetup) {
            AccountSetupView(model: model)
        }
        .sheet(item: $importingKeysFor) { account in
            KeyImportView(account: account, model: model)
        }
        .alert(
            "Remove this account?",
            isPresented: Binding(
                get: { pendingRemoval != nil },
                set: { if !$0 { pendingRemoval = nil } }
            )
        ) {
            Button("Cancel", role: .cancel) { pendingRemoval = nil }
            Button("Remove", role: .destructive) {
                if let account = pendingRemoval { model.removeAccount(account) }
                pendingRemoval = nil
            }
        } message: {
            Text(
                "\(pendingRemoval?.label ?? "This account") will be signed out, its saved password "
                + "deleted from the keychain, and its messages removed from Omnibox. "
                + "Nothing on the server is touched."
            )
        }
    }

    private func row(for config: AccountConfig) -> some View {
        let status = model.statuses.first { $0.account.id == config.id }

        return HStack(spacing: 11) {
            RoundedRectangle(cornerRadius: 4, style: .continuous)
                .fill(Color(hexString: config.defaultColor))
                .frame(width: 11, height: 11)

            VStack(alignment: .leading, spacing: 2) {
                HStack(spacing: 6) {
                    Text(config.label)
                        .font(.omniTitle)
                        .foregroundStyle(Theme.textPrimary)
                    if config.kind == .demo {
                        Text("demo")
                            .font(.system(size: 9.5, weight: .medium))
                            .foregroundStyle(Theme.textTertiary)
                            .padding(.horizontal, 5)
                            .padding(.vertical, 1.5)
                            .background(
                                RoundedRectangle(cornerRadius: 3, style: .continuous).fill(Theme.hover)
                            )
                    }
                    if config.authMethod == .oauth {
                        Text("OAuth")
                            .font(.system(size: 9.5, weight: .medium))
                            .foregroundStyle(Theme.accent)
                            .padding(.horizontal, 5)
                            .padding(.vertical, 1.5)
                            .background(
                                RoundedRectangle(cornerRadius: 3, style: .continuous)
                                    .fill(Theme.accent.opacity(0.13))
                            )
                    }
                }

                Text(config.address)
                    .font(.omniMeta)
                    .foregroundStyle(Theme.textSecondary)

                HStack(spacing: 5) {
                    if let status {
                        StateDot(state: status.state)
                        Text(statusText(status))
                            .font(.system(size: 10.5))
                            .foregroundStyle(
                                status.state == .error ? Color(hexString: "#E16259") : Theme.textTertiary
                            )
                            .lineLimit(2)
                    }
                    if !config.canSend && config.kind == .imap {
                        Text("· receive only")
                            .font(.system(size: 10.5))
                            .foregroundStyle(Theme.textTertiary)
                    }
                }
            }

            Spacer()

            // A Matrix device with no room keys cannot read anything, and the
            // only cure is importing them from a client that has them.
            if config.kind == .matrix {
                Button {
                    importingKeysFor = config
                } label: {
                    Image(systemName: "key")
                        .font(.system(size: 11))
                        .foregroundStyle(Theme.textTertiary)
                }
                .buttonStyle(.plain)
                .help("Import room keys to unlock earlier messages")
            }

            Button {
                pendingRemoval = config
            } label: {
                Image(systemName: "trash")
                    .font(.system(size: 11))
                    .foregroundStyle(Theme.textTertiary)
            }
            .buttonStyle(.plain)
            .help("Remove account")
        }
        .padding(12)
        .background(
            RoundedRectangle(cornerRadius: Theme.radius, style: .continuous).fill(Theme.hover)
        )
    }

    private func statusText(_ status: AccountStatus) -> String {
        if let detail = status.detail, status.state == .error { return detail }
        switch status.state {
        case .live: return "Connected"
        case .connecting: return "Connecting…"
        case .error: return "Disconnected"
        case .idle: return "Idle"
        }
    }
}
