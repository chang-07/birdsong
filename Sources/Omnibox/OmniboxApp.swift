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
            BirdsongCommands(model: model)
        }
    }
}

struct BirdsongCommands: Commands {
    let model: AppModel
    private var keys: KeyBindings { KeyBindings.shared }

    private func item(_ title: String, _ action: ShortcutAction, _ run: @escaping () -> Void) -> some View {
        Button(title, action: run).keyboardShortcut(keys.shortcut(action))
    }

    var body: some Commands {
        CommandGroup(replacing: .newItem) {
            item("New Ask", .newAsk) { model.assistant.reset(); model.mode = .assistant }
        }

        CommandMenu("Go") {
            item("Command Palette…", .palette) { model.showingPalette.toggle() }
            item("Search", .search) { model.mode = .inbox; model.focusSearchToken += 1 }
            Divider()
            item("Next Chat", .nextChat) { model.selectAdjacent(1) }
            item("Previous Chat", .previousChat) { model.selectAdjacent(-1) }
            item("Next Sidebar Item", .nextSection) { model.cycleSection(1) }
            item("Previous Sidebar Item", .previousSection) { model.cycleSection(-1) }
            item("Reply", .reply) { model.focusComposerToken += 1 }
            Divider()
            Button("Inbox") { model.goTo(.inbox) }
            Button("Chats") { model.goTo(.chats) }
            Button("Mail") { model.goTo(.mail) }
            Divider()
            item("Keyboard Shortcuts…", .shortcuts) { model.showingShortcuts = true }
        }

        CommandGroup(replacing: .appSettings) {
            item("Accounts…", .accounts) { model.showingAccounts = true }
            item(model.pendingOutboxCount > 0 ? "Approvals (\(model.pendingOutboxCount))…" : "Approvals…", .approvals) {
                model.loadOutbox(); model.showingOutbox = true
            }
        }

        CommandMenu("Message") {
            item("Mark as Read / Unread", .toggleRead) { model.toggleRead() }
            item("Archive", .archive) { model.toggleArchived() }
            item("Mute", .mute) { model.toggleMuted() }
        }

        CommandGroup(after: .sidebar) {
            item(model.sidebarHidden ? "Show Sidebar" : "Hide Sidebar", .toggleSidebar) {
                withAnimation(.spring(response: 0.32, dampingFraction: 0.9)) { model.toggleSidebar() }
            }
            Divider()
            item("Assistant", .assistant) { model.mode = .assistant }
            item("Inbox", .inbox) { model.mode = .inbox; model.filter = .all }
            item("Unread", .unread) { model.mode = .inbox; model.filter = .unread }
            item("Archived", .archived) { model.mode = .inbox; model.filter = .archived }
            item("Calendar", .calendar) { model.mode = .calendar; model.loadCalendar() }
            Divider()
            item("Zoom In", .zoomIn) { Zoom.shared.zoomIn() }
            if keys.binding(.zoomIn) == ShortcutAction.zoomIn.defaultBinding {
                Button("Zoom In") { Zoom.shared.zoomIn() }.keyboardShortcut("+", modifiers: .command)
            }
            item("Zoom Out", .zoomOut) { Zoom.shared.zoomOut() }
            item("Actual Size", .actualSize) { Zoom.shared.reset() }
        }
    }
}

struct RootView: View {
    @Bindable var model: AppModel

    var body: some View {
        Group {
        if model.needsOnboarding {
            OnboardingView(model: model)
                .transition(.opacity)
        } else {
        NavigationSplitView(columnVisibility: $model.sidebarVisibility) {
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
                InboxSplit(model: model)
            }
        }
        .toolbar(.hidden, for: .windowToolbar)
        .overlay(alignment: .topLeading) {
            if model.sidebarHidden {
                SidebarRevealButton { withAnimation(.spring(response: 0.32, dampingFraction: 0.9)) { model.toggleSidebar() } }
                    .padding(.leading, 78)
                    .padding(.top, 9)
                    .transition(.opacity)
            }
        }
        }
        }
        .animation(.easeInOut(duration: 0.35), value: model.needsOnboarding)
        .background(Theme.page)
        .onChange(of: model.engine?.revision ?? 0) { _, _ in
            model.syncIfNeeded()
            model.updateBadge()
            model.loadOutbox()
        }
        .onReceive(NotificationCenter.default.publisher(for: NSApplication.didBecomeActiveNotification)) { _ in
            model.applyReadRequests()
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
        .alert("Something went wrong",
               isPresented: Binding(get: { model.errorMessage != nil },
                                    set: { if !$0 { model.errorMessage = nil } })) {
            Button("OK", role: .cancel) { model.errorMessage = nil }
        } message: {
            Text(model.errorMessage ?? "")
        }
    }
}

struct InboxSplit: View {
    @Bindable var model: AppModel
    @AppStorage("birdsong.listWidth") private var storedWidth: Double = 380
    @State private var dragStart: Double?
    @State private var hoveringHandle = false

    private static let threadMin: CGFloat = 420

    var body: some View {
        GeometryReader { geo in
            let z = Zoom.shared.factor
            let lower = 280 * z
            let upper = max(lower, min(560 * z, geo.size.width - Self.threadMin))
            let width = min(max(CGFloat(storedWidth), lower), upper)
            VStack(spacing: 0) {
                InboxToolbar(model: model, listWidth: width, threadWidth: geo.size.width - width - 1)
                HStack(spacing: 0) {
                    ConversationListView(model: model)
                        .frame(width: width)
                    handle(width: width, lower: lower, upper: upper)
                    ThreadView(model: model)
                        .frame(maxWidth: .infinity)
                }
            }
        }
    }

    private func handle(width: CGFloat, lower: CGFloat, upper: CGFloat) -> some View {
        Rectangle()
            .fill(hoveringHandle || dragStart != nil ? Theme.textQuaternary : Theme.divider)
            .frame(width: 1)
            .overlay {
                Color.clear
                    .frame(width: 9)
                    .contentShape(Rectangle())
                    .onHover { inside in
                        hoveringHandle = inside
                        if inside { NSCursor.resizeLeftRight.push() } else { NSCursor.pop() }
                    }
                    .gesture(
                        DragGesture(minimumDistance: 1, coordinateSpace: .global)
                            .onChanged { value in
                                let start = dragStart ?? Double(width)
                                dragStart = start
                                storedWidth = Double(min(max(CGFloat(start) + value.translation.width, lower), upper))
                            }
                            .onEnded { _ in dragStart = nil }
                    )
            }
            .zIndex(1)
    }
}

private struct SidebarRevealButton: View {
    let action: () -> Void
    @State private var hovered = false

    var body: some View {
        Button(action: action) {
            Image(systemName: "sidebar.left")
                .font(.ui(size: 13))
                .foregroundStyle(hovered ? Theme.textPrimary : Theme.textTertiary)
                .frame(width: 28, height: 24)
                .background(RoundedRectangle(cornerRadius: 6, style: .continuous).fill(hovered ? Theme.hover : .clear))
        }
        .buttonStyle(.plain)
        .onHover { hovered = $0 }
        .help(KeyBindings.shared.hint(.toggleSidebar).map { "Show Sidebar (\($0))" } ?? "Show Sidebar")
    }
}
