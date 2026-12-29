import SwiftUI

@main
struct BirdsongApp: App {
    @UIApplicationDelegateAdaptor(AppDelegate.self) private var appDelegate
    @State private var model: AppModel
    @Environment(\.scenePhase) private var scenePhase

    init() {
        let model = AppModel(service: ServiceFactory.initial())
        _model = State(initialValue: model)
        AppServices.shared.service = model.service
        BackgroundSync.register()
    }

    var body: some Scene {
        WindowGroup {
            RootView(model: model, onTryDemo: { switchTo(demo: true) })
                .onChange(of: model.isPaired) { _, paired in
                    if paired, !ServiceFactory.isDemo(model.service) {
                        PushRegistration.request()
                    } else if !paired, model.isLoaded, ServiceFactory.isDemo(model.service), !ServiceFactory.demoForced {
                        // Leaving the demo (Unpair in Settings) goes back to the real app.
                        switchTo(demo: false)
                    }
                }
        }
        .onChange(of: scenePhase) { _, phase in
            switch phase {
            case .active: Task { await model.service.setActive(true) }
            case .background:
                BackgroundSync.schedule()
                Task { await model.service.setActive(false) }
            default: break
            }
        }
    }

    private func switchTo(demo: Bool) {
        ServiceFactory.demoChosen = demo
        let next = AppModel(service: demo ? DemoBirdsongService(paired: true) : ServiceFactory.live())
        AppServices.shared.service = next.service
        model = next
    }
}

/// Picks the service: the Rust core, or the demo.
@MainActor
enum ServiceFactory {
    private static let demoKey = "demo.enabled"
    private static let args = ProcessInfo.processInfo.arguments

    /// `-demo`, `-demo-unpaired` or `-demo-latency` start the demo whatever was chosen.
    static var demoForced: Bool { args.contains("-demo") || args.contains("-demo-unpaired") || args.contains("-demo-latency") }

    /// The person tapped "Try the demo" and has not left it.
    static var demoChosen: Bool {
        get { UserDefaults.standard.bool(forKey: demoKey) }
        set { UserDefaults.standard.set(newValue, forKey: demoKey) }
    }

    static func initial() -> any BirdsongService {
        if demoForced {
            return DemoBirdsongService(paired: !args.contains("-demo-unpaired"),
                                       latency: args.contains("-demo-latency") ? .milliseconds(600) : .zero)
        }
        return demoChosen ? DemoBirdsongService(paired: true) : live()
    }

    static func live() -> any BirdsongService {
        do {
            return try FfiBirdsongService.open()
        } catch {
            // The replica could not open (a full disk, a damaged file). Show the app
            // unpaired on the demo service rather than crash; pairing reports the error.
            print("Birdsong: could not open the replica: \(error)")
            return DemoBirdsongService(paired: false)
        }
    }

    static func isDemo(_ service: any BirdsongService) -> Bool { service is DemoBirdsongService }
}

struct RootView: View {
    let model: AppModel
    var onTryDemo: (() -> Void)? = nil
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
                OnboardingView(model: model, onTryDemo: onTryDemo)
                    .transition(.opacity)
            }
        }
        .animation(.default, value: model.isPaired)
        .environment(\.accent, accent)
        .tint(accent.color)
        .preferredColorScheme(appearance.colorScheme)
        // Keyed on the model, so a switch between the demo and the live service loads again.
        .task(id: ObjectIdentifier(model)) { await model.load() }
        .task(id: ObjectIdentifier(model)) { await model.observe() }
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
        .id(ObjectIdentifier(model))
    }
}
