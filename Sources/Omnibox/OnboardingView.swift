import SwiftUI
import OmniboxKit

struct OnboardingView: View {
    @Bindable var model: AppModel
    @State private var step = 0
    @State private var setup: AccountSetupView.Choice?
    @State private var claudeReady = AssistantModel.claudePath != nil

    private var z: CGFloat { Zoom.shared.factor }

    init(model: AppModel, initialStep: Int = 0) {
        self.model = model
        _step = State(initialValue: initialStep)
    }

    private let email: [AccountSetupView.Choice] = [.gmail, .outlook, .icloud, .fastmail, .otherEmail]
    private let chats: [AccountSetupView.Choice] = [.beeper, .imessage]

    var body: some View {
        ZStack {
            MoonriseBackground(energy: 0).opacity(step == 0 ? 1 : 0.35)
            VStack(spacing: 0) {
                Color.clear.frame(height: 28).background(WindowDragArea())
                Spacer(minLength: 0)
                Group {
                    switch step {
                    case 0: welcome
                    case 1: connect
                    default: finish
                    }
                }
                .transition(.asymmetric(insertion: .move(edge: .trailing).combined(with: .opacity),
                                        removal: .move(edge: .leading).combined(with: .opacity)))
                Spacer(minLength: 0)
                dots.padding(.bottom, 24)
            }
        }
        .frame(maxWidth: .infinity, maxHeight: .infinity)
        .background(Theme.page)
        .animation(.spring(response: 0.45, dampingFraction: 0.86), value: step)
        .sheet(item: $setup) { choice in
            AccountSetupView(model: model, initialChoice: choice)
        }
        .onReceive(NotificationCenter.default.publisher(for: NSApplication.didBecomeActiveNotification)) { _ in
            claudeReady = AssistantModel.claudePath != nil
        }
    }

    private var welcome: some View {
        VStack(spacing: 14 * z) {
            QuillMark(size: 44 * z).foregroundStyle(Theme.textPrimary)
            Text("Welcome to Birdsong")
                .font(.ui(size: 34, weight: .semibold))
                .tracking(-1)
            Text("Your chats and mail in one calm inbox, with an assistant that drafts replies.\nNothing ever sends until you approve it.")
                .font(.ui(size: 15))
                .multilineTextAlignment(.center)
                .foregroundStyle(Theme.textSecondary)
            SetupPrimaryButton(title: "Get started") { step = 1 }
                .frame(width: 220 * z)
                .padding(.top, 10)
        }
        .padding(40)
    }

    private var connect: some View {
        VStack(alignment: .leading, spacing: 18 * z) {
            VStack(alignment: .leading, spacing: 6) {
                Text("Connect your inboxes").font(.ui(size: 24, weight: .semibold)).tracking(-0.5)
                Text("Add as many as you like now, or more later from Accounts (⌘,). Passwords and tokens stay in your Mac's keychain.")
                    .font(.ui(size: 13.5)).foregroundStyle(Theme.textSecondary)
            }
            section("Email", email)
            section("Chats", chats)
            if !model.configuredAccounts.isEmpty {
                VStack(alignment: .leading, spacing: 6) {
                    Text("Connected").font(.ui(size: 11, weight: .medium)).foregroundStyle(Theme.textQuaternary)
                    ForEach(model.configuredAccounts, id: \.id) { account in
                        HStack(spacing: 8) {
                            Image(systemName: "checkmark.circle.fill").foregroundStyle(Theme.live)
                            Text(account.label).font(.ui(size: 13, weight: .medium))
                            Text(account.kind == .imap ? account.address : "").font(.ui(size: 12.5)).foregroundStyle(Theme.textTertiary)
                        }
                        .transition(.move(edge: .top).combined(with: .opacity))
                    }
                }
            }
            HStack {
                Button("Skip for now") { step = 2 }
                    .buttonStyle(GhostButtonStyle())
                Spacer()
                SetupPrimaryButton(title: "Continue", disabled: model.configuredAccounts.isEmpty) { step = 2 }
                    .frame(width: 160 * z)
            }
        }
        .frame(width: 620 * z)
        .padding(28)
        .background(RoundedRectangle(cornerRadius: 18, style: .continuous).fill(.regularMaterial))
        .background(RoundedRectangle(cornerRadius: 18, style: .continuous).fill(Theme.page.opacity(0.5)))
        .overlay(RoundedRectangle(cornerRadius: 18, style: .continuous).strokeBorder(Theme.inputBorder))
        .animation(.spring(response: 0.4, dampingFraction: 0.85), value: model.configuredAccounts.count)
    }

    private func section(_ title: String, _ choices: [AccountSetupView.Choice]) -> some View {
        VStack(alignment: .leading, spacing: 8) {
            Text(title).font(.ui(size: 11, weight: .medium)).foregroundStyle(Theme.textQuaternary)
            LazyVGrid(columns: [GridItem(.flexible(), spacing: 8), GridItem(.flexible(), spacing: 8)], spacing: 8) {
                ForEach(choices) { choice in
                    ProviderTile(choice: choice, connected: isConnected(choice)) { setup = choice }
                }
            }
        }
    }

    private func isConnected(_ choice: AccountSetupView.Choice) -> Bool {
        let accounts = model.configuredAccounts
        switch choice {
        case .beeper: return accounts.contains { $0.kind == .beeper }
        case .imessage: return accounts.contains { $0.kind == .imessage }
        case .gmail: return accounts.contains { $0.imap?.host == "imap.gmail.com" }
        case .outlook: return accounts.contains { $0.imap?.host == "outlook.office365.com" }
        case .icloud: return accounts.contains { $0.imap?.host.contains("mail.me.com") ?? false }
        case .fastmail: return accounts.contains { $0.imap?.host == "imap.fastmail.com" }
        default: return false
        }
    }

    private var finish: some View {
        VStack(alignment: .leading, spacing: 18 * z) {
            Text("Almost there").font(.ui(size: 24, weight: .semibold)).tracking(-0.5)
            checkRow(ok: claudeReady, title: claudeReady ? "Assistant ready" : "Install Claude Code for the assistant",
                     detail: claudeReady
                        ? "Birdsong uses your Claude Code sign-in to summarize and draft replies."
                        : "Run `curl -fsSL https://claude.ai/install.sh | bash` in Terminal, then `claude` once to sign in. Everything else works without it.")
            checkRow(ok: model.calendarAccess == .granted, title: "Calendar",
                     detail: "Optional. Shows your week next to your messages, read-only.") {
                if model.calendarAccess != .granted {
                    Button("Allow") { model.requestCalendarAccess() }.buttonStyle(GhostButtonStyle())
                }
            }
            checkRow(ok: true, title: "You approve every send",
                     detail: "The assistant can only queue drafts. They wait in Drafts to approve until you send them.")
            HStack {
                Button("Back") { step = 1 }.buttonStyle(GhostButtonStyle())
                Spacer()
                SetupPrimaryButton(title: "Open Birdsong") {
                    model.onboardingFinished = true
                    model.showingOnboarding = false
                    model.mode = .inbox
                }
                .frame(width: 180 * z)
            }
        }
        .frame(width: 560 * z)
        .padding(28)
        .background(RoundedRectangle(cornerRadius: 18, style: .continuous).fill(.regularMaterial))
        .background(RoundedRectangle(cornerRadius: 18, style: .continuous).fill(Theme.page.opacity(0.5)))
        .overlay(RoundedRectangle(cornerRadius: 18, style: .continuous).strokeBorder(Theme.inputBorder))
    }

    private func checkRow<T: View>(ok: Bool, title: String, detail: String, @ViewBuilder trailing: () -> T = { EmptyView() }) -> some View {
        HStack(alignment: .top, spacing: 12) {
            Image(systemName: ok ? "checkmark.circle.fill" : "circle.dashed")
                .font(.ui(size: 16))
                .foregroundStyle(ok ? Theme.live : Theme.textTertiary)
            VStack(alignment: .leading, spacing: 3) {
                Text(title).font(.ui(size: 14, weight: .medium))
                Text(.init(detail)).font(.ui(size: 12.5)).foregroundStyle(Theme.textSecondary)
                    .textSelection(.enabled)
                    .fixedSize(horizontal: false, vertical: true)
            }
            Spacer(minLength: 8)
            trailing()
        }
    }

    private var dots: some View {
        HStack(spacing: 6) {
            ForEach(0..<3) { i in
                Capsule().fill(i == step ? Theme.textPrimary : Theme.inputBorder)
                    .frame(width: i == step ? 18 : 6, height: 6)
            }
        }
    }
}

private struct ProviderTile: View {
    let choice: AccountSetupView.Choice
    let connected: Bool
    let action: () -> Void
    @State private var hovering = false

    var body: some View {
        let z = Zoom.shared.factor
        Button(action: action) {
            HStack(spacing: 11) {
                Image(systemName: choice.symbol)
                    .font(.ui(size: 14))
                    .foregroundStyle(.white)
                    .frame(width: 30 * z, height: 30 * z)
                    .background(RoundedRectangle(cornerRadius: 8, style: .continuous).fill(Color(hexString: choice.colorHex)))
                VStack(alignment: .leading, spacing: 1) {
                    Text(choice.title).font(.ui(size: 13.5, weight: .medium)).foregroundStyle(Theme.textPrimary)
                    Text(choice.subtitle).font(.ui(size: 11.5)).foregroundStyle(Theme.textTertiary).lineLimit(1)
                }
                Spacer(minLength: 4)
                Image(systemName: connected ? "checkmark.circle.fill" : "plus")
                    .font(.ui(size: connected ? 14 : 12, weight: .semibold))
                    .foregroundStyle(connected ? Theme.live : Theme.textTertiary)
            }
            .padding(10)
            .background(RoundedRectangle(cornerRadius: 11, style: .continuous).fill(hovering ? Theme.selected : Theme.field.opacity(0.7)))
            .overlay(RoundedRectangle(cornerRadius: 11, style: .continuous).strokeBorder(hovering ? Theme.textQuaternary : Theme.inputBorder))
            .offset(y: hovering ? -1 : 0)
            .contentShape(Rectangle())
        }
        .buttonStyle(.plain)
        .onHover { hovering = $0 }
        .animation(.spring(response: 0.3, dampingFraction: 0.7), value: hovering)
    }
}
