import SwiftUI
import UniformTypeIdentifiers
import OmniboxKit

/// Imports a room-key export from another Matrix client.
///
/// A newly added device is never given historical room keys — no client hands
/// them out retroactively — so without this every existing conversation stays
/// locked no matter how long it syncs.
struct KeyImportView: View {
    let account: AccountConfig
    @Bindable var model: AppModel
    @Environment(\.dismiss) private var dismiss

    enum Mode: String, CaseIterable {
        case recovery = "Recovery code"
        case file = "Key file"
    }

    @State private var mode: Mode = .recovery
    @State private var recoveryCode = ""
    @State private var fileURL: URL?
    @State private var passphrase = ""
    @State private var importing = false
    @State private var status: Status?

    enum Status {
        case success(String)
        case failure(String)
    }

    var body: some View {
        VStack(alignment: .leading, spacing: 0) {
            VStack(alignment: .leading, spacing: 3) {
                Text("Unlock earlier messages")
                    .font(.system(size: 17, weight: .semibold))
                    .foregroundStyle(Theme.textPrimary)
                Text("Omnibox is a new device on \(account.address), so it has none of your "
                     + "existing room keys.")
                    .font(.omniMeta)
                    .foregroundStyle(Theme.textTertiary)
                    .fixedSize(horizontal: false, vertical: true)
            }
            .padding(.horizontal, 18)
            .padding(.vertical, 14)

            Divider().overlay(Theme.divider)

            VStack(alignment: .leading, spacing: 14) {
                Picker("", selection: $mode) {
                    ForEach(Mode.allCases, id: \.self) { Text($0.rawValue).tag($0) }
                }
                .pickerStyle(.segmented)
                .labelsHidden()

                if mode == .recovery {
                    recoveryForm
                } else {
                    fileForm
                }

                if let status { statusView(status) }
                Spacer(minLength: 0)
            }
            .padding(18)

            Divider().overlay(Theme.divider)

            HStack {
                Button("Cancel") { dismiss() }
                    .keyboardShortcut(.cancelAction)
                Spacer()
                Button {
                    Task { mode == .recovery ? await runRecovery() : await runImport() }
                } label: {
                    HStack(spacing: 6) {
                        if importing { ProgressView().controlSize(.small) }
                        Text(mode == .recovery ? "Restore" : "Import Keys")
                    }
                }
                .buttonStyle(.borderedProminent)
                .disabled(!canRun || importing)
                .keyboardShortcut(.defaultAction)
            }
            .padding(.horizontal, 18)
            .padding(.vertical, 12)
        }
        .frame(width: 460, height: 440)
        .background(Theme.page)
    }

    private var canRun: Bool {
        switch mode {
        case .recovery: return !recoveryCode.trimmingCharacters(in: .whitespaces).isEmpty
        case .file: return fileURL != nil && !passphrase.isEmpty
        }
    }

    /// The primary path: the account's recovery code unlocks server-side key
    /// backup — every room key, one paste, no export file.
    @ViewBuilder
    private var recoveryForm: some View {
        VStack(alignment: .leading, spacing: 4) {
            Text("This is the recovery code the service gave you when you signed up "
                 + "(Beeper calls it a recovery code; Element a Security Key). "
                 + "It unlocks the key backup your other devices keep on the server.")
                .font(.system(size: 12.5))
                .foregroundStyle(Theme.textTertiary)
                .fixedSize(horizontal: false, vertical: true)
        }
        .padding(10)
        .frame(maxWidth: .infinity, alignment: .leading)
        .background(
            RoundedRectangle(cornerRadius: Theme.radius, style: .continuous).fill(Theme.hover)
        )

        VStack(alignment: .leading, spacing: 4) {
            Text("Recovery code")
                .font(.omniLabel)
                .foregroundStyle(Theme.textSecondary)
            TextField("EsTc 9QNu …", text: $recoveryCode)
                .textFieldStyle(.plain)
                .font(.system(size: 15, design: .monospaced))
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
                .onSubmit { Task { await runRecovery() } }
        }
    }

    @ViewBuilder
    private var fileForm: some View {
                VStack(alignment: .leading, spacing: 4) {
                    Text("In Beeper or Element")
                        .font(.omniLabel)
                        .foregroundStyle(Theme.textSecondary)
                    Text("Settings → Encryption → Export room keys. You will be asked to set a "
                         + "passphrase; enter the same one below.")
                        .font(.system(size: 12.5))
                        .foregroundStyle(Theme.textTertiary)
                        .fixedSize(horizontal: false, vertical: true)
                }
                .padding(10)
                .frame(maxWidth: .infinity, alignment: .leading)
                .background(
                    RoundedRectangle(cornerRadius: Theme.radius, style: .continuous).fill(Theme.hover)
                )

                VStack(alignment: .leading, spacing: 4) {
                    Text("Key export file")
                        .font(.omniLabel)
                        .foregroundStyle(Theme.textSecondary)
                    HStack(spacing: 8) {
                        Text(fileURL?.lastPathComponent ?? "No file chosen")
                            .font(.omniBody)
                            .foregroundStyle(fileURL == nil ? Theme.textTertiary : Theme.textPrimary)
                            .lineLimit(1)
                        Spacer()
                        Button("Choose…") { chooseFile() }
                    }
                    .padding(.horizontal, 9)
                    .padding(.vertical, 6)
                    .background(
                        RoundedRectangle(cornerRadius: Theme.radius, style: .continuous).fill(Theme.field)
                    )
                    .overlay(
                        RoundedRectangle(cornerRadius: Theme.radius, style: .continuous)
                            .stroke(Theme.divider, lineWidth: 1)
                    )
                }

                VStack(alignment: .leading, spacing: 4) {
                    Text("Passphrase")
                        .font(.omniLabel)
                        .foregroundStyle(Theme.textSecondary)
                    SecureField("", text: $passphrase)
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
                        .onSubmit { Task { await runImport() } }
                }

    }

    @ViewBuilder
    private func statusView(_ status: Status) -> some View {
        switch status {
        case .success(let text):
            banner(text, symbol: "checkmark.circle.fill", color: "#4DAB6D")
        case .failure(let text):
            banner(text, symbol: "exclamationmark.circle.fill", color: "#E16259")
        }
    }

    private func banner(_ text: String, symbol: String, color: String) -> some View {
        HStack(alignment: .top, spacing: 7) {
            Image(systemName: symbol)
                .font(.system(size: 12.5))
                .foregroundStyle(Color(hexString: color))
            Text(text)
                .font(.system(size: 12.5))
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

    private func chooseFile() {
        let panel = NSOpenPanel()
        panel.allowsMultipleSelection = false
        panel.canChooseDirectories = false
        // Exports are plain text, but clients vary on the extension.
        panel.allowedContentTypes = [.plainText, .text, .data]
        panel.message = "Choose the room key export file"
        if panel.runModal() == .OK {
            fileURL = panel.url
            status = nil
        }
    }

    private func runRecovery() async {
        let code = recoveryCode.trimmingCharacters(in: .whitespacesAndNewlines)
        guard !code.isEmpty, !importing else { return }
        importing = true
        defer { importing = false }
        status = nil

        do {
            let (imported, total) = try await model.restoreFromRecovery(
                accountID: account.id, recoveryInput: code
            )
            guard total > 0 else {
                status = .failure("The backup was empty — this account may not have key backup enabled.")
                return
            }
            status = .success(
                imported > 0
                    ? "Restored \(imported) of \(total) room keys. Messages will decrypt as the "
                      + "next sync replays them."
                    : "All \(total) keys were already on this device. Backup uploads and the "
                      + "device signature are now active."
            )
            try? await Task.sleep(for: .seconds(2))
            dismiss()
        } catch {
            status = .failure((error as? LocalizedError)?.errorDescription ?? "\(error)")
        }
    }

    private func runImport() async {
        guard let fileURL, !passphrase.isEmpty, !importing else { return }
        importing = true
        defer { importing = false }

        guard let contents = try? String(contentsOf: fileURL, encoding: .utf8) else {
            status = .failure("Could not read that file.")
            return
        }

        do {
            let (imported, total) = try await model.importRoomKeys(
                accountID: account.id, fileContents: contents, passphrase: passphrase
            )
            guard imported > 0 else {
                status = .failure(
                    total > 0
                        ? "The file held \(total) keys but none were new — this device already had them."
                        : "No keys were found in that file. Check the passphrase matches the export."
                )
                return
            }
            status = .success(
                "Imported \(imported) of \(total) room keys. Earlier messages will decrypt as the "
                + "next sync replays them."
            )
            try? await Task.sleep(for: .seconds(2))
            dismiss()
        } catch {
            status = .failure(
                (error as? LocalizedError)?.errorDescription ?? "\(error)"
            )
        }
    }
}
