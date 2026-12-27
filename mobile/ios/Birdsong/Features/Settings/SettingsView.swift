import SwiftUI

struct SettingsView: View {
    let model: AppModel
    @State private var vm: SettingsViewModel
    @State private var confirmUnpair = false
    @State private var showModeSheet = false
    @AppStorage(StorageKey.appearance) private var appearance: AppearanceChoice = .system
    @AppStorage(StorageKey.accent) private var accent: AccentChoice = .sky

    init(model: AppModel) {
        self.model = model
        _vm = State(initialValue: SettingsViewModel(service: model.service))
    }

    var body: some View {
        NavigationStack {
            Form {
                if let error = vm.errorMessage {
                    ErrorBanner(message: error) { vm.errorMessage = nil }
                }
                macSection
                syncSection
                appearanceSection
                aboutSection
                Section {
                    Button("Unpair This iPhone", role: .destructive) { confirmUnpair = true }
                        .disabled(vm.isUnpairing)
                } footer: {
                    Text("Unpairing deletes the synced messages from this iPhone. Nothing changes on your Mac.")
                }
            }
            .navigationTitle("Settings")
            .task { await vm.load() }
            .task { await vm.observe() }
            .sheet(isPresented: $showModeSheet) {
                SyncModeSheet(current: vm.status.mode ?? .onServer) { mode in
                    Task { await vm.setMode(mode) }
                }
            }
            .confirmationDialog("Unpair this iPhone?", isPresented: $confirmUnpair, titleVisibility: .visible) {
                Button("Unpair", role: .destructive) {
                    Task { if await vm.unpair() { await model.refreshStatus() } }
                }
            } message: {
                Text("To use Birdsong here again, scan the code on your Mac.")
            }
        }
    }

    private var macSection: some View {
        Section("Paired Mac") {
            LabeledContent("Mac", value: vm.status.mac?.name ?? "None")
            LabeledContent("Status") { ConnectionLabel(status: vm.status) }
            if let last = vm.status.lastSync {
                LabeledContent("Last sync", value: last.formatted(.relative(presentation: .named)))
            }
            if let paired = vm.status.mac?.pairedAt {
                LabeledContent("Paired", value: paired.formatted(date: .abbreviated, time: .omitted))
            }
        }
    }

    private var syncSection: some View {
        Section {
            Button {
                showModeSheet = true
            } label: {
                LabeledContent("Sync mode") {
                    HStack {
                        if vm.isChangingMode { ProgressView() }
                        Text(vm.status.mode?.title ?? "None")
                        Image(systemName: "chevron.right").font(.caption).foregroundStyle(Palette.text4)
                    }
                }
            }
            .foregroundStyle(Palette.text)
            .accessibilityHint("Choose on-server sync or peer-to-peer.")
        } header: {
            Text("Sync")
        } footer: {
            Text(vm.status.mode?.summary ?? "")
        }
    }

    private var appearanceSection: some View {
        Section("Appearance") {
            Picker("Theme", selection: $appearance) {
                ForEach(AppearanceChoice.allCases) { Text($0.label).tag($0) }
            }
            Picker("Accent", selection: $accent) {
                ForEach(AccentChoice.allCases) { choice in
                    Label {
                        Text(choice.label)
                    } icon: {
                        Image(systemName: "circle.fill").foregroundStyle(choice.color)
                    }
                    .tag(choice)
                }
            }
            .pickerStyle(.navigationLink)
        }
    }

    private var aboutSection: some View {
        Section("About") {
            LabeledContent("Version", value: SettingsViewModel.appVersion)
            NavigationLink("Licenses") { LicensesView() }
            Link("Birdsong on GitHub", destination: URL(string: "https://github.com/chang-07/birdsong")!)
        }
    }
}

private struct SyncModeSheet: View {
    @State var current: SyncMode
    let onDone: (SyncMode) -> Void
    @Environment(\.dismiss) private var dismiss

    init(current: SyncMode, onDone: @escaping (SyncMode) -> Void) {
        _current = State(initialValue: current)
        self.onDone = onDone
    }

    var body: some View {
        NavigationStack {
            ScrollView {
                VStack(alignment: .leading, spacing: 16) {
                    Text("Your pairing stays when you change this. The iPhone reconnects to your Mac the new way.")
                        .foregroundStyle(Palette.text2)
                    SyncModePicker(selection: $current)
                }
                .padding(20)
            }
            .navigationTitle("Sync mode")
            .navigationBarTitleDisplayMode(.inline)
            .toolbar {
                ToolbarItem(placement: .cancellationAction) { Button("Cancel") { dismiss() } }
                ToolbarItem(placement: .confirmationAction) {
                    Button("Done") {
                        onDone(current)
                        dismiss()
                    }
                }
            }
        }
        .presentationDetents([.medium, .large])
    }
}

struct LicensesView: View {
    private var licenseText: String {
        guard let url = Bundle.main.url(forResource: "LICENSE", withExtension: nil),
              let text = try? String(contentsOf: url, encoding: .utf8)
        else { return "MIT License" }
        return text
    }

    var body: some View {
        ScrollView {
            VStack(alignment: .leading, spacing: 16) {
                Text("Birdsong").font(.headline)
                Text(licenseText).font(.footnote.monospaced()).textSelection(.enabled)
                Text("Third-party code").font(.headline)
                Text("Birdsong for iPhone uses only Apple frameworks today. The notices for the Rust core will be listed here when it is added.")
                    .font(.footnote)
                    .foregroundStyle(Palette.text2)
            }
            .padding(20)
            .frame(maxWidth: .infinity, alignment: .leading)
        }
        .navigationTitle("Licenses")
        .navigationBarTitleDisplayMode(.inline)
    }
}
