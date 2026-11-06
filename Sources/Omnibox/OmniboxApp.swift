import SwiftUI
import OmniboxKit

@main
struct OmniboxApp: App {
    @State private var model = AppModel()

    init() {
        // Two instances share one sync cursor and steal to-device events from
        // each other — keys vanish into whichever stale copy polls first.
        let mine = ProcessInfo.processInfo.processIdentifier
        let others = NSRunningApplication.runningApplications(
            withBundleIdentifier: Bundle.main.bundleIdentifier ?? "com.omnibox.app"
        ).filter { $0.processIdentifier != mine }
        if !others.isEmpty {
            others.first?.activate()
            exit(0)
        }
    }

    var body: some Scene {
        Window("Birdsong", id: "main") {
            RootView(model: model)
                .frame(minWidth: 860, minHeight: 520)
                .task {
                    model.bootstrap()
                    if let dir = ProcessInfo.processInfo.environment["OMNIBOX_SNAPSHOT_DIR"] {
                        await Snapshotter.run(model: model, directory: URL(fileURLWithPath: dir))
                    }
                }
        }
        .windowStyle(.hiddenTitleBar)
        .commands {
            CommandGroup(replacing: .newItem) {
                Button("New Ask") { model.assistant.reset(); model.mode = .assistant }
                    .keyboardShortcut("n", modifiers: .command)
            }

            CommandMenu("Go") {
                Button("Command Palette…") { model.showingPalette.toggle() }
                    .keyboardShortcut("k", modifiers: .command)
                Button("Search") { model.mode = .inbox; model.focusSearchToken += 1 }
                    .keyboardShortcut("f", modifiers: .command)
                Divider()
                Button("Next Conversation") { model.selectAdjacent(1) }
                    .keyboardShortcut(.downArrow, modifiers: .option)
                Button("Previous Conversation") { model.selectAdjacent(-1) }
                    .keyboardShortcut(.upArrow, modifiers: .option)
                Button("Reply") { model.focusComposerToken += 1 }
                    .keyboardShortcut("l", modifiers: .command)
                Divider()
                Button("Inbox") { model.goTo(.inbox) }
                Button("Chats") { model.goTo(.chats) }
                Button("Mail") { model.goTo(.mail) }
                Divider()
                Button("Keyboard Shortcuts") { model.showingShortcuts = true }
                    .keyboardShortcut("/", modifiers: .command)
            }

            CommandGroup(replacing: .appSettings) {
                Button("Accounts…") { model.showingAccounts = true }
                    .keyboardShortcut(",", modifiers: .command)
                Button(model.pendingOutboxCount > 0 ? "Approvals (\(model.pendingOutboxCount))…" : "Approvals…") {
                    model.loadOutbox(); model.showingOutbox = true
                }
                .keyboardShortcut("e", modifiers: [.command, .shift])
            }

            CommandMenu("Message") {
                Button("Mark as Read / Unread") { model.toggleRead() }
                    .keyboardShortcut("u", modifiers: [.command, .shift])
                Button("Archive") { model.toggleArchived() }
                    .keyboardShortcut("e", modifiers: .command)
                Button("Mute") { model.toggleMuted() }
                    .keyboardShortcut("m", modifiers: [.command, .shift])
            }

            CommandGroup(after: .sidebar) {
                Divider()
                Button("Assistant") { model.mode = .assistant }
                    .keyboardShortcut("1", modifiers: .command)
                Button("Inbox") { model.filter = .all }
                    .keyboardShortcut("2", modifiers: .command)
                Button("Unread") { model.filter = .unread }
                    .keyboardShortcut("3", modifiers: .command)
                Button("Archived") { model.filter = .archived }
                    .keyboardShortcut("4", modifiers: .command)
                Button("Calendar") { model.mode = .calendar; model.loadCalendar() }
                    .keyboardShortcut("5", modifiers: .command)
                Divider()
                Button("Zoom In") { Zoom.shared.zoomIn() }
                    .keyboardShortcut("=", modifiers: .command)
                Button("Zoom In") { Zoom.shared.zoomIn() }
                    .keyboardShortcut("+", modifiers: .command)
                Button("Zoom Out") { Zoom.shared.zoomOut() }
                    .keyboardShortcut("-", modifiers: .command)
                Button("Actual Size") { Zoom.shared.reset() }
                    .keyboardShortcut("0", modifiers: .command)
            }
        }
    }
}

struct RootView: View {
    @Bindable var model: AppModel
    @State private var ticker = Date()

    var body: some View {
        Group {
        if model.needsOnboarding {
            OnboardingView(model: model)
                .transition(.opacity)
        } else {
        NavigationSplitView {
            SidebarView(model: model)
                .navigationSplitViewColumnWidth(min: 220 * Zoom.shared.factor, ideal: 250 * Zoom.shared.factor, max: 320 * Zoom.shared.factor)
                .toolbar(removing: .sidebarToggle)
        } detail: {
            switch model.mode {
            case .calendar:
                CalendarView(model: model)
            case .assistant:
                AssistantView(model: model, assistant: model.assistant)
            case .inbox:
                HSplitView {
                    ConversationListView(model: model)
                        .frame(minWidth: 320 * Zoom.shared.factor, idealWidth: 380 * Zoom.shared.factor, maxWidth: 540 * Zoom.shared.factor)
                    ThreadView(model: model)
                        .frame(minWidth: 420)
                }
            }
        }
        .toolbar(.hidden, for: .windowToolbar)
        }
        }
        .animation(.easeInOut(duration: 0.35), value: model.needsOnboarding)
        .background(Theme.page)
        .onChange(of: model.engine?.revision ?? 0) { _, _ in
            model.syncIfNeeded()
            model.updateBadge()
            model.loadOutbox()
        }
        .sheet(isPresented: $model.showingAccounts) {
            AccountsView(model: model)
        }
        .sheet(isPresented: $model.showingOutbox) {
            OutboxView(model: model)
        }
        .sheet(isPresented: $model.showingShortcuts) {
            ShortcutsView()
        }
        .overlay {
            if model.showingPalette {
                ZStack(alignment: .top) {
                    Color.black.opacity(0.35).ignoresSafeArea()
                        .onTapGesture { model.showingPalette = false }
                        .transition(.opacity)
                    CommandPalette(model: model)
                        .padding(.top, 90)
                        .transition(.scale(scale: 0.97, anchor: .top).combined(with: .opacity))
                }
            }
        }
        .animation(.spring(response: 0.3, dampingFraction: 0.86), value: model.showingPalette)
        // Relative timestamps ("12m ago") need a nudge to stay honest.
        .onReceive(Timer.publish(every: 60, on: .main, in: .common).autoconnect()) { now in
            ticker = now
        }
        .alert("Something went wrong",
               isPresented: Binding(get: { model.errorMessage != nil },
                                    set: { if !$0 { model.errorMessage = nil } })) {
            Button("OK", role: .cancel) { model.errorMessage = nil }
        } message: {
            Text(model.errorMessage ?? "")
        }
    }
}
