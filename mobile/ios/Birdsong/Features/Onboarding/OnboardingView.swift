import SwiftUI

struct OnboardingView: View {
    let model: AppModel
    /// Switches the app to the demo service. `nil` hides the button.
    let onTryDemo: (() -> Void)?
    @State private var vm: OnboardingViewModel

    init(model: AppModel, onTryDemo: (() -> Void)? = nil) {
        self.model = model
        self.onTryDemo = onTryDemo
        _vm = State(initialValue: OnboardingViewModel(service: model.service))
    }

    var body: some View {
        NavigationStack {
            Group {
                switch vm.step {
                case .welcome: WelcomeStep(onContinue: vm.next, onTryDemo: onTryDemo)
                case .syncMode: SyncModeStep(vm: vm)
                case .pair: PairStep(vm: vm, onPaired: { Task { await model.refreshStatus() } })
                }
            }
            .animation(.default, value: vm.step)
            .toolbar {
                if vm.step != .welcome {
                    ToolbarItem(placement: .topBarLeading) {
                        Button("Back", systemImage: "chevron.backward", action: vm.back)
                    }
                }
            }
            .background(Palette.page)
        }
    }
}

private struct WelcomeStep: View {
    let onContinue: () -> Void
    let onTryDemo: (() -> Void)?
    @Environment(\.accent) private var accent

    var body: some View {
        VStack(spacing: 24) {
            Spacer()
            Image(systemName: "bird.fill")
                .font(.system(size: 64))
                .foregroundStyle(accent.color)
                .accessibilityHidden(true)
            VStack(spacing: 12) {
                Text("Birdsong on your iPhone")
                    .font(.largeTitle.bold())
                    .multilineTextAlignment(.center)
                Text("Your Mac reads your chats and mail. Your iPhone shows the same inbox and sends your replies through the Mac.")
                    .font(.body)
                    .foregroundStyle(Palette.text2)
                    .multilineTextAlignment(.center)
            }
            Label("Open Birdsong on your Mac and choose Settings › iPhone to show the pairing code.", systemImage: "laptopcomputer.and.iphone")
                .font(.callout)
                .foregroundStyle(Palette.text3)
                .padding()
                .background(Palette.field, in: RoundedRectangle(cornerRadius: 14, style: .continuous))
            Spacer()
            Button(action: onContinue) {
                Text("Continue").frame(maxWidth: .infinity)
            }
            .buttonStyle(.borderedProminent)
            .controlSize(.large)
            if let onTryDemo {
                Button("Try the demo", action: onTryDemo)
                    .accessibilityHint("Shows Birdsong with made-up messages, without a Mac.")
            }
        }
        .padding(24)
    }
}

/// The two sync modes as selectable cards. Used in onboarding and in Settings.
struct SyncModePicker: View {
    @Binding var selection: SyncMode
    @Environment(\.accent) private var accent

    var body: some View {
        VStack(spacing: 12) {
            ForEach(SyncMode.allCases) { mode in
                Button {
                    selection = mode
                } label: {
                    HStack(alignment: .top, spacing: 14) {
                        Image(systemName: mode.systemImage)
                            .font(.title2)
                            .foregroundStyle(accent.color)
                            .frame(width: 32)
                        VStack(alignment: .leading, spacing: 4) {
                            Text(mode.title).font(.headline).foregroundStyle(Palette.text)
                            Text(mode.summary).font(.subheadline).foregroundStyle(Palette.text2)
                                .fixedSize(horizontal: false, vertical: true)
                        }
                        Spacer(minLength: 0)
                        Image(systemName: selection == mode ? "checkmark.circle.fill" : "circle")
                            .font(.title3)
                            .foregroundStyle(selection == mode ? accent.color : Palette.text4)
                    }
                    .multilineTextAlignment(.leading)
                    .padding(16)
                    .background(Palette.field, in: RoundedRectangle(cornerRadius: 16, style: .continuous))
                    .overlay {
                        RoundedRectangle(cornerRadius: 16, style: .continuous)
                            .strokeBorder(selection == mode ? accent.color : Palette.border, lineWidth: selection == mode ? 2 : 1)
                    }
                }
                .buttonStyle(.plain)
                .accessibilityElement(children: .ignore)
                .accessibilityLabel(mode.title)
                .accessibilityHint(mode.summary)
                .accessibilityAddTraits(selection == mode ? [.isButton, .isSelected] : .isButton)
            }
        }
    }
}

private struct SyncModeStep: View {
    @Bindable var vm: OnboardingViewModel

    var body: some View {
        ScrollView {
            VStack(alignment: .leading, spacing: 20) {
                Text("How should your iPhone sync?")
                    .font(.title.bold())
                Text("Both ways work over the internet and keep your messages encrypted. You can change this later in Settings.")
                    .foregroundStyle(Palette.text2)
                SyncModePicker(selection: $vm.syncMode)
            }
            .padding(24)
        }
        .safeAreaInset(edge: .bottom) {
            Button(action: vm.next) {
                Text("Continue").frame(maxWidth: .infinity)
            }
            .buttonStyle(.borderedProminent)
            .controlSize(.large)
            .padding(24)
            .background(Palette.page)
        }
    }
}

private struct PairStep: View {
    @Bindable var vm: OnboardingViewModel
    let onPaired: () -> Void
    @State private var camera: CameraAccess = .unsupported
    @State private var showManual = false
    @FocusState private var codeFocused: Bool

    var body: some View {
        if let confirmation = vm.confirmation {
            ConfirmCodeView(confirmation: confirmation, isBusy: vm.isPairing) { matches in
                Task { if await vm.confirm(matches) { onPaired() } }
            }
        } else {
            pairing
        }
    }

    private var pairing: some View {
        ScrollView {
            VStack(alignment: .leading, spacing: 20) {
                Text("Pair with your Mac")
                    .font(.title.bold())
                Text("Scan the QR code that Birdsong shows on your Mac, or type the code under it.")
                    .foregroundStyle(Palette.text2)

                scanner

                if showManual || camera != .available {
                    manualEntry
                } else {
                    Button("Type the code instead") { showManual = true; codeFocused = true }
                }

                if let error = vm.errorMessage {
                    ErrorBanner(message: error) { vm.errorMessage = nil }
                }
                Label("Sync mode: \(vm.syncMode.title)", systemImage: vm.syncMode.systemImage)
                    .font(.footnote)
                    .foregroundStyle(Palette.text3)
            }
            .padding(24)
        }
        .overlay {
            if vm.isPairing {
                ProgressView("Pairing…")
                    .padding(24)
                    .background(.regularMaterial, in: RoundedRectangle(cornerRadius: 16))
            }
        }
        .onAppear { camera = CameraAccess.current }
    }

    @ViewBuilder private var scanner: some View {
        switch camera {
        case .available:
            QRScannerView { payload in
                Task { _ = await vm.scanned(payload) }
            }
            .aspectRatio(1, contentMode: .fit)
            .clipShape(RoundedRectangle(cornerRadius: 20, style: .continuous))
            .accessibilityLabel("Camera view. Point it at the QR code on your Mac.")
        case .needsPermission:
            cameraNote("Birdsong needs the camera to scan the code.", button: "Allow Camera") {
                Task {
                    _ = await CameraAccess.request()
                    camera = CameraAccess.current
                }
            }
        case .denied:
            cameraNote("Camera access is off. Turn it on in Settings, or type the code below.", button: "Open Settings") {
                if let url = URL(string: UIApplication.openSettingsURLString) { UIApplication.shared.open(url) }
            }
        case .unsupported:
            cameraNote("This device cannot scan codes. Type the code below.", button: nil, action: {})
        }
    }

    private func cameraNote(_ text: String, button: String?, action: @escaping () -> Void) -> some View {
        VStack(spacing: 12) {
            Image(systemName: "qrcode.viewfinder").font(.system(size: 44)).foregroundStyle(Palette.text3)
                .accessibilityHidden(true)
            Text(text).multilineTextAlignment(.center).foregroundStyle(Palette.text2)
            if let button { Button(button, action: action).buttonStyle(.bordered) }
        }
        .frame(maxWidth: .infinity)
        .padding(24)
        .background(Palette.field, in: RoundedRectangle(cornerRadius: 20, style: .continuous))
    }

    private var manualEntry: some View {
        VStack(alignment: .leading, spacing: 10) {
            Text("Pairing code").font(.headline)
            TextField("BIRDSONG1:…", text: $vm.manualCode, axis: .vertical)
                .font(.body.monospaced())
                .lineLimit(3...8)
                .textInputAutocapitalization(.characters)
                .autocorrectionDisabled()
                .focused($codeFocused)
                .padding(12)
                .background(Palette.field, in: RoundedRectangle(cornerRadius: 12, style: .continuous))
                .accessibilityLabel("Pairing code")
                .accessibilityHint("The long code under the QR code on your Mac. It starts with BIRDSONG1.")
            Button(action: submit) {
                Text("Pair").frame(maxWidth: .infinity)
            }
            .buttonStyle(.borderedProminent)
            .controlSize(.large)
            .disabled(!vm.manualCodeIsComplete || vm.isPairing)
        }
    }

    private func submit() {
        // On success the view shows the confirmation code; `onPaired` runs after it.
        Task { _ = await vm.submitManualCode() }
    }
}

/// Shows the 6-digit code after the Mac answered. The same code shows on the Mac.
/// If they differ, someone else may have used the QR code.
private struct ConfirmCodeView: View {
    let confirmation: PairingConfirmation
    let isBusy: Bool
    let onAnswer: (Bool) -> Void
    @Environment(\.accent) private var accent

    var body: some View {
        VStack(spacing: 24) {
            Spacer()
            Image(systemName: "checkmark.shield")
                .font(.system(size: 52))
                .foregroundStyle(accent.color)
                .accessibilityHidden(true)
            Text("Check the code")
                .font(.title.bold())
            Text("\(confirmation.macName) shows a code now. It must be the same as this one.")
                .multilineTextAlignment(.center)
                .foregroundStyle(Palette.text2)
            Text(confirmation.formattedCode)
                .font(.system(size: 44, weight: .semibold, design: .monospaced))
                .padding(.vertical, 12)
                .padding(.horizontal, 24)
                .background(Palette.field, in: RoundedRectangle(cornerRadius: 16, style: .continuous))
                .accessibilityLabel("Code \(confirmation.code.map(String.init).joined(separator: " "))")
            Spacer()
            Button {
                onAnswer(true)
            } label: {
                Text("The Codes Match").frame(maxWidth: .infinity)
            }
            .buttonStyle(.borderedProminent)
            .controlSize(.large)
            .disabled(isBusy)
            Button("The Codes Are Different", role: .destructive) { onAnswer(false) }
                .disabled(isBusy)
        }
        .padding(24)
    }
}
