import SwiftUI

@main
struct BirdsongApp: App {
    @State private var model: AppModel

    init() {
        // The demo service runs until the FFI-backed service exists.
        // `-demo-unpaired` starts at onboarding; `-demo-latency` slows every call to show loading states.
        let args = ProcessInfo.processInfo.arguments
        let service = DemoBirdsongService(
            paired: !args.contains("-demo-unpaired"),
            latency: args.contains("-demo-latency") ? .milliseconds(600) : .zero)
        _model = State(initialValue: AppModel(service: service))
    }

    var body: some Scene {
        WindowGroup {
            RootView(model: model)
        }
    }
}

struct RootView: View {
    let model: AppModel
    @AppStorage(StorageKey.appearance) private var appearance: AppearanceChoice = .system
    @AppStorage(StorageKey.accent) private var accent: AccentChoice = .sky

    var body: some View {
        Group {
            if !model.isLoaded {
                ProgressView().accessibilityLabel("Loading")
            } else if model.isPaired {
                MainTabView(model: model)
                    .transition(.opacity)
            } else {
                OnboardingView(model: model)
                    .transition(.opacity)
            }
        }
        .animation(.default, value: model.isPaired)
        .environment(\.accent, accent)
        .tint(accent.color)
        .preferredColorScheme(appearance.colorScheme)
        .task { await model.load() }
        .task { await model.observe() }
    }
}

enum StorageKey {
    static let appearance = "appearance.mode"
    static let accent = "appearance.accent"
}

struct MainTabView: View {
    let model: AppModel

    var body: some View {
        // `Tab` needs iOS 18; `tabItem` keeps iOS 17.
        TabView {
            InboxView(service: model.service)
                .tabItem { Label("Inbox", systemImage: "tray") }
            DraftsView(service: model.service)
                .tabItem { Label("Drafts", systemImage: "checkmark.bubble") }
                .badge(model.draftCount)
            SearchView(service: model.service)
                .tabItem { Label("Search", systemImage: "magnifyingglass") }
            SettingsView(model: model)
                .tabItem { Label("Settings", systemImage: "gear") }
        }
    }
}
