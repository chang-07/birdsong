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
                Button(model.sidebarHidden ? "Show Sidebar" : "Hide Sidebar") {
                    withAnimation(.spring(response: 0.32, dampingFraction: 0.9)) { model.toggleSidebar() }
                }
                .keyboardShortcut("s", modifiers: [.command, .control])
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
            HStack(spacing: 0) {
                ConversationListView(model: model)
                    .frame(width: width)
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
                ThreadView(model: model)
                    .frame(maxWidth: .infinity)
            }
        }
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
        .help("Show Sidebar (⌃⌘S)")
    }
}
