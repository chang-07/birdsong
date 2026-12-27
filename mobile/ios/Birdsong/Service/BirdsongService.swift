import Foundation

/// Everything the iPhone app needs from Birdsong.
///
/// The Mac is the hub: it reads every source and keeps the store. The phone holds a
/// synced replica and sends `Command`s back. Reads come from the replica, so they
/// work offline; commands need a route to the Mac (relay or peer-to-peer).
///
/// `FfiBirdsongService` implements it on the Rust core (the UniFFI module
/// `BirdsongCore`) and the sync layer. `DemoBirdsongService` implements it in memory
/// for previews, tests and "Try the demo".
/// Keep the shape close to those: plain values in and out, paged lists with opaque
/// cursors, one change stream.
protocol BirdsongService: AnyObject, Sendable {
    // MARK: Reading the replica

    /// Conversations for a filter, newest activity first.
    func conversations(_ filter: ConversationFilter, after cursor: PageCursor?, limit: Int) async throws -> Page<Conversation>

    func conversation(id: String) async throws -> Conversation

    /// Messages of one conversation, oldest first inside the page. The first call
    /// (no cursor) returns the newest messages; `next` points at older ones.
    func messages(in conversationID: String, before cursor: PageCursor?, limit: Int) async throws -> Page<Message>

    /// Matches on conversation titles, people and message text. Newest first.
    func search(_ query: String, limit: Int) async throws -> [SearchHit]

    /// Drafts waiting for the user's approval, newest first.
    func pendingDrafts() async throws -> [Draft]

    // MARK: Commands

    /// Asks the Mac to do something. Returns when the Mac (or, offline, the local queue) accepted it.
    func perform(_ command: Command) async throws

    // MARK: Changes

    /// A stream of changes from this moment on. It ends when the caller's task is cancelled.
    func changes() async -> AsyncStream<Change>

    // MARK: Sync and pairing

    func syncStatus() async -> SyncStatus

    /// Pairs with the Mac that shows `code`, over the chosen transport. Returns the
    /// 6-digit confirmation code. Show it and ask whether it matches the Mac's.
    func pair(code: PairingCode, mode: SyncMode) async throws -> PairingConfirmation

    /// `matches = true` keeps the pairing and starts sync. `false` drops it; the
    /// user should then remove this iPhone on the Mac. Returns the Mac when kept.
    func confirmPairing(_ matches: Bool) async throws -> PairedMac?

    /// Changes the transport. The pairing stays.
    func setSyncMode(_ mode: SyncMode) async throws

    /// Sets the relay for on-server sync. `nil` goes back to the Mac's relay.
    func setRelayURL(_ url: String?) async throws

    /// Peer-to-peer: `true` uses only direct connections (no public relay, no DNS discovery).
    func setDirectOnly(_ on: Bool) async throws

    /// Forgets the Mac and deletes the local replica. Tells the Mac first when it
    /// can reach it, so the Mac removes this iPhone too.
    func unpair() async throws

    /// Gives the APNs device token to the sync layer, so the relay can wake the app.
    func registerPushToken(_ token: Data) async

    /// For a background refresh: syncs for a short time. Returns whether the replica caught up.
    func refreshInBackground() async -> Bool

    /// The app came to the foreground (`true`) or left it. A live service reconnects at once.
    func setActive(_ active: Bool) async
}

extension BirdsongService {
    func conversations(_ filter: ConversationFilter, limit: Int = 30) async throws -> Page<Conversation> {
        try await conversations(filter, after: nil, limit: limit)
    }

    func messages(in conversationID: String, limit: Int = 40) async throws -> Page<Message> {
        try await messages(in: conversationID, before: nil, limit: limit)
    }
}
