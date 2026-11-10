import Foundation
import Observation
import SwiftUI
import UserNotifications
import OmniboxKit

/// The view model for the whole window: owns the engine, re-queries the store
/// whenever anything changes, and holds the current selection.
@MainActor
@Observable
final class AppModel {
    private(set) var engine: SyncEngine?
    private var dataDirectory: URL?
    var sidebarVisibility: NavigationSplitViewVisibility = .all
    var sidebarHidden: Bool { sidebarVisibility == .detailOnly }

    func toggleSidebar() {
        sidebarVisibility = sidebarHidden ? .all : .detailOnly
    }
    private(set) var startupError: String?
    private(set) var configuration = Configuration(accounts: [])
    var showingAccounts = false

    enum Mode { case assistant, inbox, calendar }
    var mode: Mode = .assistant
    let assistant = AssistantModel()

    let calendarReader = CalendarReader()
    var weekStart: Date = Calendar.current.dateInterval(of: .weekOfYear, for: Date())?.start ?? Date()
    private(set) var events: [CalendarEvent] = []
    private(set) var calendarAccess: CalendarAccess = CalendarReader.access

    let calendarLinks = CalendarLinks(directory: FileManager.default
        .urls(for: .applicationSupportDirectory, in: .userDomainMask)[0].appendingPathComponent("Omnibox"))
    private(set) var linkedCalendars: [CalendarLink] = []
    private(set) var calendarErrors: [String] = []
    private(set) var linkingCalendar = false
    private var calendarLoad: Task<Void, Never>?

    var hasAnyCalendar: Bool { calendarAccess == .granted || !linkedCalendars.isEmpty }

    func loadCalendar() {
        let start = weekStart
        let end = Calendar.current.date(byAdding: .day, value: 7, to: start) ?? start
        if ProcessInfo.processInfo.environment["OMNIBOX_SNAPSHOT_DIR"] != nil {
            calendarAccess = .granted
            events = Self.sampleEvents(weekStart: weekStart)
            return
        }
        calendarAccess = CalendarReader.access
        let local = calendarReader.events(from: start, to: end)
        events = local
        calendarLoad?.cancel()
        calendarLoad = Task {
            linkedCalendars = await calendarLinks.all()
            guard !linkedCalendars.isEmpty else { calendarErrors = []; return }
            let (remote, errors) = await calendarLinks.events(from: start, to: end)
            guard !Task.isCancelled, start == weekStart else { return }
            var seen = Set(local.map { "\($0.title.lowercased())|\(Int($0.start.timeIntervalSince1970 / 60))" })
            let fresh = remote.filter { seen.insert("\($0.title.lowercased())|\(Int($0.start.timeIntervalSince1970 / 60))").inserted }
            events = (local + fresh).sorted { $0.start < $1.start }
            calendarErrors = errors
        }
    }

    var googleMailAccounts: [AccountConfig] {
        configuration.accounts.filter { $0.kind == .imap && ($0.oauthProvider == nil || $0.oauthProvider == "google") && $0.authMethod == .oauth }
    }

    var microsoftMailAccounts: [AccountConfig] {
        configuration.accounts.filter { $0.oauthProvider?.lowercased() == "microsoft" }
    }

    func linkCalendar(_ provider: CalendarLink.Provider, hint: AccountConfig?) {
        guard !linkingCalendar else { return }
        let clientID: String?
        let secret: String?
        switch provider {
        case .google:
            clientID = GoogleAppCredentials.clientID ?? hint?.oauthClientID ?? googleMailAccounts.first?.oauthClientID
            secret = GoogleAppCredentials.clientSecret
                ?? (hint ?? googleMailAccounts.first).flatMap { Keychain.get(Keychain.key(accountID: $0.id, purpose: .oauthClientSecret)) }
        case .microsoft:
            clientID = hint?.oauthClientID ?? CalendarLinks.microsoftPublicClient
            secret = nil
        }
        guard let clientID else {
            errorMessage = "Set up Google sign-in in Accounts first, then link Google Calendar."
            return
        }
        linkingCalendar = true
        Task {
            do {
                _ = try await calendarLinks.link(provider, clientID: clientID, clientSecret: secret, loginHint: hint?.address)
                loadCalendar()
            } catch {
                errorMessage = "Could not link the calendar: \(error.localizedDescription)"
            }
            linkingCalendar = false
        }
    }

    func unlinkCalendar(_ link: CalendarLink) {
        Task {
            try? await calendarLinks.unlink(link.id)
            loadCalendar()
        }
    }

    var suggestingFor: String?
    var composerDrafts: [String: String] = [:]
    private(set) var configLoaded = false
    var onboardingFinished = UserDefaults.standard.bool(forKey: "birdsong.onboarded") {
        didSet { UserDefaults.standard.set(onboardingFinished, forKey: "birdsong.onboarded") }
    }
    var showingOnboarding = false
    var needsOnboarding: Bool {
        showingOnboarding || (configLoaded && configuration.accounts.isEmpty && !onboardingFinished
            && ProcessInfo.processInfo.environment["OMNIBOX_SNAPSHOT_DIR"] == nil)
    }
    var showingPalette = false
    var showingShortcuts = false
    var focusSearchToken = 0
    var focusComposerToken = 0
    private(set) var allItems: [FeedItem] = []

    func selectAdjacent(_ offset: Int) {
        guard !items.isEmpty else { return }
        let current = items.firstIndex { $0.id == selectedConversationID } ?? (offset > 0 ? -1 : items.count)
        let next = min(max(current + offset, 0), items.count - 1)
        select(items[next].id)
    }

    func cycleSection(_ offset: Int) {
        let keys = ["new", "inbox", "drafts", "calendar"] + assistant.history.prefix(30).map { "h-\($0.id)" }
        let current: String
        if showingOutbox {
            current = "drafts"
        } else {
            switch mode {
            case .assistant: current = assistant.turns.isEmpty ? "new" : "h-\(assistant.currentID)"
            case .inbox: current = "inbox"
            case .calendar: current = "calendar"
            }
        }
        let index = keys.firstIndex(of: current) ?? 0
        let next = keys[min(max(index + offset, 0), keys.count - 1)]
        guard next != current else { return }
        if next != "drafts" { showingOutbox = false }
        switch next {
        case "new": assistant.reset(); mode = .assistant
        case "inbox": mode = .inbox
        case "drafts": loadOutbox(); showingOutbox = true
        case "calendar": mode = .calendar; loadCalendar()
        default:
            if let session = assistant.history.first(where: { "h-\($0.id)" == next }) {
                assistant.open(session)
                mode = .assistant
            }
        }
    }

    func goTo(_ tab: Tab) {
        accountFilter = nil
        filter = .all
        self.tab = tab
    }

    enum InlineSummary: Equatable {
        case loading
        case done(String)
        case failed(String)
    }
    var inlineSummaries: [String: InlineSummary] = [:]

    func summarizeInline(_ conversation: Conversation) {
        if case .loading = inlineSummaries[conversation.id] { return }
        inlineSummaries[conversation.id] = .loading
        let kind = conversation.kind == .email ? "email thread" : "chat"
        let prompt = "Summarize my \(kind) \"\(conversation.title)\" (id \(conversation.externalID)) in two or three plain sentences: what is going on, and whether anything is waiting on me. No lists, no headings, no drafts."
        let id = conversation.id
        Task {
            let result = await AssistantModel.oneShot(prompt)
            switch result {
            case .success(let text): inlineSummaries[id] = .done(text)
            case .failure(let error): inlineSummaries[id] = .failed(error.localizedDescription)
            }
        }
    }

    func ask(_ prompt: String) {
        mode = .assistant
        assistant.reset()
        assistant.send(prompt)
    }

    func suggestReply(for conversation: Conversation) {
        guard !assistant.isRunning else { return }
        suggestingFor = conversation.id
        assistant.reset()
        assistant.send("Read the chat with id \(conversation.externalID) (\(conversation.title)) and draft one short reply in my voice with draft_message. Don't explain, just queue the draft.")
    }

    func requestCalendarAccess() {
        Task {
            _ = await calendarReader.requestAccess()
            loadCalendar()
        }
    }

    func shiftWeek(_ by: Int) {
        if by == 0 {
            weekStart = Calendar.current.dateInterval(of: .weekOfYear, for: Date())?.start ?? Date()
        } else {
            weekStart = Calendar.current.date(byAdding: .day, value: 7 * by, to: weekStart) ?? weekStart
        }
        loadCalendar()
    }

    static func sampleEvents(weekStart: Date) -> [CalendarEvent] {
        let cal = Calendar.current
        func at(_ day: Int, _ hour: Double, _ len: Double, _ title: String, _ calName: String, _ color: String, _ place: String? = nil) -> CalendarEvent {
            let d = cal.date(byAdding: .day, value: day, to: weekStart)!
            let s = d.addingTimeInterval(hour * 3600)
            return CalendarEvent(id: "\(day)-\(hour)", title: title, start: s, end: s.addingTimeInterval(len * 3600),
                                 allDay: false, calendar: calName, colorHex: color, location: place)
        }
        return [
            at(1, 9.5, 1, "Standup", "Work", "#3B82F6"), at(1, 13, 1.5, "CS 3307 lecture", "School", "#8B5CF6", "MC 110"),
            at(2, 9.5, 1, "Standup", "Work", "#3B82F6"), at(2, 15, 1, "Pitch rehearsal", "Work", "#3B82F6"),
            at(3, 9.5, 1, "Standup", "Work", "#3B82F6"), at(3, 16, 0.5, "Call with Jordan", "Personal", "#10B981"),
            at(4, 15, 1, "Investor pitch", "Work", "#3B82F6", "Zoom"), at(4, 19, 2, "Dinner with Maya", "Personal", "#10B981"),
            at(5, 10, 3, "CS 3307 midterm", "School", "#8B5CF6", "MC 110"), at(6, 11, 2, "Brunch", "Personal", "#10B981")
        ]
    }

    var filter: FeedFilter = .all {
        didSet { if mode != .inbox { mode = .inbox }; if filter != oldValue { scheduleReload() } }
    }
    var accountFilter: String? {
        didSet { if mode != .inbox { mode = .inbox }; if accountFilter != oldValue { scheduleReload() } }
    }
    enum Tab { case inbox, chats, mail }
    var tab: Tab = .inbox {
        didSet {
            if mode != .inbox { mode = .inbox }
            guard tab != oldValue else { return }
            switch tab {
            case .inbox: sourceFilter = nil
            case .chats: sourceFilter = "Chats"
            case .mail: sourceFilter = "Mail"
            }
        }
    }
    private(set) var inboxCount = 0
    private(set) var chatsUnread = 0
    private(set) var mailUnread = 0

    nonisolated static func needsYou(_ item: FeedItem) -> Bool {
        guard !item.lastOutbound, !item.conversation.archived, !item.conversation.muted else { return false }
        if item.conversation.kind == .email { return item.conversation.unreadCount > 0 }
        return item.conversation.lastActivity > Date().addingTimeInterval(-14 * 86400)
    }

    var sourceFilter: String? {
        didSet { if mode != .inbox { mode = .inbox }; if sourceFilter != oldValue { scheduleReload() } }
    }
    private(set) var sources: [SourceSummary] = []
    var searchText: String = "" {
        didSet { reloadSearchSoon() }
    }

    private(set) var items: [FeedItem] = []
    private(set) var searchHits: [SearchHit] = []
    private(set) var counts = InboxCounts()

    var selectedConversationID: String? {
        didSet { loadSelection() }
    }
    private(set) var selectedConversation: Conversation?
    private(set) var selectedMessages: [Message] = [] {
        didSet { if selectedMessages.isEmpty { selectedDays = [] } }
    }
    private(set) var selectedDays: [ThreadView.DaySection] = []

    var errorMessage: String?
    var isSending = false

    private var searchTask: Task<Void, Never>?
    private var lastRevision = -1
    private var notifiedConversations = Set<String>()

    var isSearching: Bool { !searchText.trimmingCharacters(in: .whitespaces).isEmpty }
    var statuses: [AccountStatus] { engine?.statuses ?? [] }

    var configURL: URL {
        let base = FileManager.default
            .urls(for: .applicationSupportDirectory, in: .userDomainMask).first
            ?? URL(fileURLWithPath: NSHomeDirectory())
        return base.appendingPathComponent("Omnibox/config.json")
    }

    func bootstrap() {
        guard engine == nil else { return }
        do {
            let snapshotDir = ProcessInfo.processInfo.environment["OMNIBOX_SNAPSHOT_DIR"]
            let directory = snapshotDir.map { URL(fileURLWithPath: $0).appendingPathComponent("data") }
                ?? configURL.deletingLastPathComponent()
            try FileManager.default.createDirectory(at: directory, withIntermediateDirectories: true)
            let store = try MessageStore(path: directory.appendingPathComponent("omnibox.sqlite").path)
            let engine = SyncEngine(store: store)

            var configuration = snapshotDir == nil ? try Configuration.load(from: configURL) : .demo
            // Move any hand-written passwords out of the file and into the keychain.
            if snapshotDir == nil, configuration.migrateSecretsToKeychain() {
                try? configuration.write(to: configURL)
            }
            self.configuration = configuration
            configLoaded = true

            var problems: [String] = []
            for account in configuration.accounts {
                do { try engine.register(account) } catch { problems.append("\(error)") }
            }
            if !problems.isEmpty { startupError = problems.joined(separator: "\n") }

            self.engine = engine
            dataDirectory = directory
            reload()
            Task { await engine.startAll() }
            applyReadRequests()
            requestNotificationPermission()
        } catch {
            startupError = "Could not open the message store: \(error)"
        }
    }

    /// Called from the view whenever the engine's revision changes.
    func syncIfNeeded() {
        guard let engine, engine.revision != lastRevision else { return }
        lastRevision = engine.revision
        reload()
        if let id = selectedConversationID, engine.changedConversations.map({ $0.contains(id) }) ?? true {
            loadSelection()
        }
        notifyIfNeeded()
    }

    private var reloadQueued = false

    func scheduleReload() {
        guard !reloadQueued else { return }
        reloadQueued = true
        Task { @MainActor in
            reloadQueued = false
            reload()
        }
    }

    struct FeedSnapshot: Sendable {
        var items: [FeedItem]
        var allItems: [FeedItem]
        var inboxCount: Int
        var sources: [SourceSummary]
        var chatsUnread: Int
        var mailUnread: Int
        var counts: InboxCounts
        var searchHits: [SearchHit]
    }

    nonisolated static func computeFeed(store: MessageStore, filter: FeedFilter, accountFilter: String?, sourceFilter: String?,
                                        tab: Tab, selected: String?, search: String?) throws -> FeedSnapshot {
        let everything = try store.feed(FeedQuery(filter: .all, accountID: nil, limit: 400))
        let feed = filter == .all && accountFilter == nil
            ? Array(everything.prefix(300))
            : try store.feed(FeedQuery(filter: filter, accountID: accountFilter, limit: 300))
        var shown = sourceFilter.map { name in
            feed.filter { name == "Chats" ? $0.conversation.kind != .email : SourceInfo.network(of: $0) == name }
        } ?? feed
        if tab == .inbox && filter == .all && sourceFilter == nil && accountFilter == nil {
            shown = feed.filter(needsYou)
            if let sel = selected, !shown.contains(where: { $0.id == sel }), let kept = feed.first(where: { $0.id == sel }) {
                shown.append(kept)
                shown.sort { $0.conversation.lastActivity > $1.conversation.lastActivity }
            }
        }
        return FeedSnapshot(
            items: shown,
            allItems: everything,
            inboxCount: everything.filter(needsYou).count,
            sources: SourceSummary.build(from: everything),
            chatsUnread: everything.filter { $0.conversation.kind != .email && $0.conversation.unreadCount > 0 }.count,
            mailUnread: everything.filter { $0.conversation.kind == .email && $0.conversation.unreadCount > 0 }.count,
            counts: try store.counts(),
            searchHits: try search.map { try store.search($0) } ?? [])
    }

    private var reloadGeneration = 0

    func reload() {
        guard let engine else { return }
        let store = engine.store
        let filter = filter, accountFilter = accountFilter, sourceFilter = sourceFilter, tab = tab
        let selected = selectedConversationID, search = isSearching ? searchText : nil
        reloadGeneration &+= 1
        let generation = reloadGeneration
        Task {
            let result = await Task.detached(priority: .userInitiated) {
                Result { try Self.computeFeed(store: store, filter: filter, accountFilter: accountFilter, sourceFilter: sourceFilter,
                                              tab: tab, selected: selected, search: search) }
            }.value
            guard generation == reloadGeneration else { return }
            switch result {
            case .success(let snap): apply(snap)
            case .failure(let error): errorMessage = "Could not read the inbox: \(error)"
            }
        }
    }

    private func apply(_ snap: FeedSnapshot) {
        if items != snap.items { items = snap.items }
        if allItems != snap.allItems { allItems = snap.allItems }
        if inboxCount != snap.inboxCount { inboxCount = snap.inboxCount }
        if sources != snap.sources { sources = snap.sources }
        if chatsUnread != snap.chatsUnread { chatsUnread = snap.chatsUnread }
        if mailUnread != snap.mailUnread { mailUnread = snap.mailUnread }
        if counts != snap.counts { counts = snap.counts }
        if searchHits != snap.searchHits { searchHits = snap.searchHits }
    }

    private func reloadSearchSoon() {
        searchTask?.cancel()
        guard let engine else { return }
        let store = engine.store
        let query = isSearching ? searchText : nil
        searchTask = Task { [weak self] in
            try? await Task.sleep(for: .milliseconds(120))
            guard !Task.isCancelled else { return }
            let hits = await Task.detached(priority: .userInitiated) {
                (try? query.map { try store.search($0) }) ?? []
            }.value
            guard !Task.isCancelled, let self, (self.isSearching ? self.searchText : nil) == query else { return }
            if self.searchHits != hits { self.searchHits = hits }
        }
    }

    private var selectionGeneration = 0

    private func loadSelection() {
        selectionGeneration &+= 1
        guard let engine, let id = selectedConversationID else {
            selectedConversation = nil
            selectedMessages = []
            return
        }
        let generation = selectionGeneration
        let store = engine.store
        Task {
            let loaded = await Task.detached(priority: .userInitiated) { () -> (Conversation, [Message], [ThreadView.DaySection])? in
                guard let found = try? store.conversation(id: id) else { return nil }
                return (found.conversation, found.messages, ThreadView.days(from: found.messages))
            }.value
            guard generation == selectionGeneration else { return }
            guard let (conversation, messages, days) = loaded else {
                selectedConversation = nil
                selectedMessages = []
                return
            }
            if selectedConversation != conversation { selectedConversation = conversation }
            if selectedMessages != messages { selectedMessages = messages; selectedDays = days }
        }
    }

    // MARK: - Accounts

    var configuredAccounts: [AccountConfig] { configuration.accounts }
    var accountCount: Int { configuration.accounts.count }

    /// Adds a verified account: persist it, then bring it up without a relaunch.
    func addAccount(_ config: AccountConfig) {
        configuration.accounts.removeAll { $0.id == config.id }
        configuration.accounts.append(config)
        try? configuration.write(to: configURL)

        guard let engine else { return }
        Task {
            do {
                try await engine.addAndStart(config)
                reload()
            } catch {
                errorMessage = (error as? LocalizedError)?.errorDescription ?? "\(error)"
            }
        }
    }

    /// Import Matrix room keys, so history already encrypted becomes readable.
    func importRoomKeys(
        accountID: String, fileContents: String, passphrase: String
    ) async throws -> (Int, Int) {
        guard let engine else { throw ConnectorError("the sync engine is not running") }
        return try await engine.importRoomKeys(
            accountID: accountID, fileContents: fileContents, passphrase: passphrase
        )
    }

    /// Restore Matrix keys from the account's recovery code.
    func restoreFromRecovery(accountID: String, recoveryInput: String) async throws -> (Int, Int) {
        guard let engine else { throw ConnectorError("the sync engine is not running") }
        return try await engine.restoreFromRecovery(accountID: accountID, recoveryInput: recoveryInput)
    }

    func removeAccount(_ config: AccountConfig) {
        configuration.accounts.removeAll { $0.id == config.id }
        try? configuration.write(to: configURL)

        if accountFilter == config.id { accountFilter = nil }
        guard let engine else { return }
        Task {
            await engine.removeAccount(id: config.id)
            if let selected = selectedConversation, selected.accountID == config.id {
                selectedConversationID = nil
            }
            reload()
        }
    }

    // MARK: - Actions

    func select(_ conversationID: String) {
        mode = .inbox
        selectedConversationID = conversationID
        guard let engine, let conversation = selectedConversation, conversation.unreadCount > 0 else { return }
        Task {
            await engine.markRead(conversationID: conversationID, read: true)
        }
    }

    func applyReadRequests() {
        guard let engine, let dataDirectory else { return }
        let ids = ReadRequests.drain(in: dataDirectory)
        guard !ids.isEmpty else { return }
        Task {
            for id in ids { await engine.markRead(conversationID: id, read: true) }
        }
    }

    func toggleRead() {
        guard let engine, let conversation = selectedConversation else { return }
        let read = conversation.unreadCount > 0
        Task { await engine.markRead(conversationID: conversation.id, read: read) }
    }

    func toggleArchived() {
        guard let engine, let conversation = selectedConversation else { return }
        engine.setArchived(conversationID: conversation.id, archived: !conversation.archived)
        if !conversation.archived && filter != .archived {
            selectedConversationID = nil
        }
    }

    func toggleMuted() {
        guard let engine, let conversation = selectedConversation else { return }
        engine.setMuted(conversationID: conversation.id, muted: !conversation.muted)
    }

    func send(_ body: String) {
        let trimmed = body.trimmingCharacters(in: .whitespacesAndNewlines)
        guard let engine, let conversation = selectedConversation, !trimmed.isEmpty else { return }
        isSending = true
        Task {
            do {
                try await engine.send(conversationID: conversation.id, body: trimmed)
            } catch {
                errorMessage = (error as? LocalizedError)?.errorDescription ?? "\(error)"
            }
            isSending = false
        }
    }

    // MARK: - Agent send gate (outbox)

    private(set) var outboxItems: [OutboxItem] = []
    var showingOutbox = false
    var pendingOutboxCount: Int { outboxItems.lazy.filter { $0.status == .pending }.count }

    func loadOutbox() {
        guard let engine else { return }
        Task {
            let fresh = (try? await engine.outbox.all()) ?? []
            if fresh != outboxItems { outboxItems = fresh }
        }
    }

    func approveOutbox(_ id: String) {
        guard let engine else { return }
        Task {
            do { _ = try await engine.outbox.approve(id: id) }
            catch { errorMessage = (error as? LocalizedError)?.errorDescription ?? "\(error)" }
            loadOutbox(); reload()
        }
    }

    func editOutbox(_ id: String, body: String) {
        guard let engine else { return }
        Task {
            do { try await engine.outbox.edit(id: id, body: body) }
            catch { errorMessage = (error as? LocalizedError)?.errorDescription ?? "\(error)" }
            loadOutbox()
        }
    }

    func rejectOutbox(_ id: String) {
        guard let engine else { return }
        Task { try? await engine.outbox.reject(id: id); loadOutbox() }
    }

    // MARK: - Notifications

    private func requestNotificationPermission() {
        // Only meaningful in a signed .app bundle; harmless otherwise.
        guard Bundle.main.bundleIdentifier != nil else { return }
        UNUserNotificationCenter.current().requestAuthorization(options: [.alert, .sound]) { @Sendable _, _ in }
    }

    private func notifyIfNeeded() {
        guard let engine, let conversationID = engine.lastDeliveredConversationID,
              !notifiedConversations.contains(conversationID),
              let found = try? engine.store.conversation(id: conversationID),
              let last = found.messages.last,
              !last.outbound, !last.read, !found.conversation.muted else { return }

        // Backfilled history is not news; only recent traffic earns a banner.
        guard Date().timeIntervalSince(last.sentAt) < 300 else { return }
        guard !NSApplication.shared.isActive else { return }
        notifiedConversations.insert(conversationID)

        NSApp.dockTile.badgeLabel = counts.unread > 0 ? "\(counts.unread)" : nil

        let content = UNMutableNotificationContent()
        content.title = last.senderName
        content.subtitle = found.conversation.title
        content.body = String(last.body.prefix(180))
        let request = UNNotificationRequest(
            identifier: last.id, content: content, trigger: nil
        )
        UNUserNotificationCenter.current().add(request)
    }

    func updateBadge() {
        NSApp.dockTile.badgeLabel = counts.unread > 0 ? "\(counts.unread)" : nil
    }
}
