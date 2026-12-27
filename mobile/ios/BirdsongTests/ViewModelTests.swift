import XCTest
@testable import Birdsong

@MainActor
final class InboxViewModelTests: XCTestCase {
    func testFirstPageThenMore() async {
        let vm = InboxViewModel(service: makeService(), pageSize: 10)
        await vm.reload()
        XCTAssertEqual(vm.conversations.count, 10)
        XCTAssertTrue(vm.canLoadMore)
        XCTAssertEqual(vm.conversations.first?.id, "c-maya", "the newest conversation comes first")
        await vm.loadMore()
        XCTAssertEqual(vm.conversations.count, 20)
        XCTAssertEqual(Set(vm.conversations.map(\.id)).count, 20)
    }

    func testFilters() async {
        let vm = InboxViewModel(service: makeService(), pageSize: 50)
        await vm.reload()
        await vm.setFilter(.unread)
        XCTAssertFalse(vm.conversations.isEmpty)
        XCTAssertTrue(vm.conversations.allSatisfy(\.isUnread))
        await vm.setFilter(.archived)
        XCTAssertEqual(Set(vm.conversations.map(\.id)), ["c-news", "c-school"])
    }

    func testArchiveRemovesFromInbox() async throws {
        let vm = InboxViewModel(service: makeService(), pageSize: 50)
        await vm.reload()
        let maya = try XCTUnwrap(vm.conversations.first { $0.id == "c-maya" })
        await vm.toggleArchived(maya)
        XCTAssertFalse(vm.conversations.contains { $0.id == "c-maya" })
        await vm.setFilter(.archived)
        XCTAssertTrue(vm.conversations.contains { $0.id == "c-maya" })
    }

    func testMarkReadAndMute() async throws {
        let vm = InboxViewModel(service: makeService(), pageSize: 50)
        await vm.reload()
        let lisbon = try XCTUnwrap(vm.conversations.first { $0.id == "c-lisbon" })
        XCTAssertTrue(lisbon.isUnread)
        await vm.markRead(lisbon)
        await vm.toggleMuted(lisbon)
        let updated = try XCTUnwrap(vm.conversations.first { $0.id == "c-lisbon" })
        XCTAssertFalse(updated.isUnread)
        XCTAssertTrue(updated.isMuted)
    }

    func testIncomingMessageMovesConversationToTop() async throws {
        let service = makeService()
        let vm = InboxViewModel(service: service, pageSize: 50)
        await vm.reload()
        try await service.simulateIncoming(in: "c-priya", body: "Lunch tomorrow?")
        vm.apply(.conversationUpdated(try await service.conversation(id: "c-priya")))
        XCTAssertEqual(vm.conversations.first?.id, "c-priya")
        XCTAssertEqual(vm.conversations.first?.snippet, "Lunch tomorrow?")
        XCTAssertEqual(vm.conversations.filter { $0.id == "c-priya" }.count, 1)
    }

    func testObserveAppliesStreamChanges() async throws {
        let service = makeService()
        let vm = InboxViewModel(service: service, pageSize: 50)
        await vm.reload()
        let task = Task { await vm.observe() }
        defer { task.cancel() }
        try await waitUntil { await service.subscriberCount == 1 }
        try await service.simulateIncoming(in: "c-dmitri", body: "Done with the chapter?")
        try await waitUntil { vm.conversations.first?.id == "c-dmitri" }
    }
}

@MainActor
final class ThreadViewModelTests: XCTestCase {
    func testLoadMarksRead() async throws {
        let service = makeService()
        let vm = ThreadViewModel(service: service, conversationID: "c-maya")
        await vm.load()
        XCTAssertEqual(vm.messages.count, 6)
        XCTAssertEqual(vm.conversation?.unreadCount, 0)
        let stored = try await service.conversation(id: "c-maya")
        XCTAssertEqual(stored.unreadCount, 0)
        let performed = await service.performed
        XCTAssertEqual(performed, [.markRead(conversationID: "c-maya")])
    }

    func testLoadOlderPrependsInOrder() async {
        let vm = ThreadViewModel(service: makeService(), conversationID: "c-climb", pageSize: 30)
        await vm.load()
        XCTAssertEqual(vm.messages.count, 30)
        XCTAssertTrue(vm.canLoadOlder)
        await vm.loadOlder()
        await vm.loadOlder()
        XCTAssertEqual(vm.messages.count, 90)
        XCTAssertFalse(vm.canLoadOlder)
        XCTAssertEqual(vm.messages.map(\.sentAt), vm.messages.map(\.sentAt).sorted())
    }

    func testSendAppendsAndClearsComposer() async {
        let vm = ThreadViewModel(service: makeService(), conversationID: "c-maya")
        await vm.load()
        vm.composerText = "  See you there  "
        XCTAssertTrue(vm.canSend)
        await vm.send()
        XCTAssertEqual(vm.composerText, "")
        XCTAssertEqual(vm.messages.last?.body, "See you there")
        XCTAssertEqual(vm.messages.last?.isFromMe, true)
        XCTAssertEqual(vm.messages.count, 7)
    }

    func testBlankComposerDoesNotSend() async {
        let service = makeService()
        let vm = ThreadViewModel(service: service, conversationID: "c-dmitri")
        await vm.load()
        vm.composerText = "   \n "
        XCTAssertFalse(vm.canSend)
        await vm.send()
        let performed = await service.performed
        XCTAssertTrue(performed.isEmpty)
    }

    func testEmailReplyKeepsOneRe() async {
        let service = makeService()
        let vm = ThreadViewModel(service: service, conversationID: "c-lease")
        await vm.load()
        XCTAssertTrue(vm.isEmail)
        XCTAssertEqual(vm.replySubject, "Re: Lease renewal for unit 4B")
        vm.composerText = "Confirmed, thank you."
        await vm.send()
        XCTAssertEqual(vm.messages.last?.subject, "Re: Lease renewal for unit 4B")
        XCTAssertEqual(vm.messages.last?.to, ["juniper@ashgroveproperties.example"])
    }

    func testDaysGroupMessages() async {
        let vm = ThreadViewModel(service: makeService(), conversationID: "c-climb", pageSize: 90)
        await vm.load()
        let days = vm.days()
        XCTAssertEqual(days.flatMap(\.messages).count, 90)
        XCTAssertEqual(days.map(\.day), days.map(\.day).sorted())
    }
}

@MainActor
final class DraftsViewModelTests: XCTestCase {
    func testLoadNewestFirst() async {
        let vm = DraftsViewModel(service: makeService())
        await vm.load()
        XCTAssertEqual(vm.drafts.map(\.id), ["d-maya", "d-lease", "d-crit"])
        XCTAssertEqual(vm.drafts.map(\.origin.label), ["Assistant", "Claude Code", "Auto-draft"])
    }

    func testApproveSendsAndRemoves() async throws {
        let service = makeService()
        let vm = DraftsViewModel(service: service)
        await vm.load()
        await vm.approve(vm.drafts[0])
        XCTAssertEqual(vm.drafts.count, 2)
        let page = try await service.messages(in: "c-maya", limit: 1)
        XCTAssertEqual(page.items.last?.body, "7:45 is fine! I'll bring the book 📚")
        let performed = await service.performed
        XCTAssertEqual(performed, [.approveDraft(id: "d-maya", editedBody: nil)])
    }

    func testApproveWithEditSendsTheEdit() async throws {
        let service = makeService()
        let vm = DraftsViewModel(service: service)
        await vm.load()
        let lease = try XCTUnwrap(vm.drafts.first { $0.id == "d-lease" })
        await vm.approve(lease, editedBody: "Hi Juniper, yes, I'll renew. Thanks!")
        let page = try await service.messages(in: "c-lease", limit: 1)
        XCTAssertEqual(page.items.last?.body, "Hi Juniper, yes, I'll renew. Thanks!")
        XCTAssertEqual(page.items.last?.subject, "Re: Lease renewal for unit 4B")
    }

    func testUnchangedEditCountsAsNoEdit() async throws {
        let service = makeService()
        let vm = DraftsViewModel(service: service)
        await vm.load()
        let crit = try XCTUnwrap(vm.drafts.first { $0.id == "d-crit" })
        await vm.approve(crit, editedBody: crit.body)
        let performed = await service.performed
        XCTAssertEqual(performed, [.approveDraft(id: "d-crit", editedBody: nil)])
    }

    func testDiscardDoesNotSend() async throws {
        let service = makeService()
        let vm = DraftsViewModel(service: service)
        await vm.load()
        let before = try await service.messages(in: "c-crit", limit: 50).items.count
        await vm.discard(vm.drafts[2])
        XCTAssertEqual(vm.drafts.map(\.id), ["d-maya", "d-lease"])
        let after = try await service.messages(in: "c-crit", limit: 50).items.count
        XCTAssertEqual(before, after)
    }

    func testDiscardOfMissingDraftShowsError() async {
        let service = makeService()
        let vm = DraftsViewModel(service: service)
        await vm.load()
        let draft = vm.drafts[0]
        try? await service.perform(.discardDraft(id: draft.id))
        await vm.discard(draft)
        XCTAssertNotNil(vm.errorMessage)
    }
}

@MainActor
final class SearchViewModelTests: XCTestCase {
    func testFindsConversationsAndMessages() async {
        let vm = SearchViewModel(service: makeService())
        vm.query = "lisbon"
        await vm.search(debounce: .zero)
        XCTAssertEqual(vm.searchedQuery, "lisbon")
        XCTAssertTrue(vm.conversationHits.contains { $0.conversation.id == "c-lisbon" })
        XCTAssertTrue(vm.messageHits.contains { $0.conversation.id == "c-flight" })
    }

    func testFindsPeopleByName() async {
        let vm = SearchViewModel(service: makeService())
        vm.query = "Rosa"
        await vm.search(debounce: .zero)
        XCTAssertTrue(vm.conversationHits.contains { $0.conversation.id == "c-climb" })
    }

    func testBlankQueryClears() async {
        let vm = SearchViewModel(service: makeService())
        vm.query = "dumplings"
        await vm.search(debounce: .zero)
        XCTAssertFalse(vm.hits.isEmpty)
        vm.query = "  "
        await vm.search(debounce: .zero)
        XCTAssertTrue(vm.hits.isEmpty)
        XCTAssertEqual(vm.searchedQuery, "")
    }
}

@MainActor
final class SettingsViewModelTests: XCTestCase {
    func testChangeSyncModeKeepsPairing() async {
        let vm = SettingsViewModel(service: makeService())
        await vm.load()
        XCTAssertEqual(vm.status.mode, .onServer)
        let mac = vm.status.mac
        await vm.setMode(.peerToPeer)
        XCTAssertEqual(vm.status.mode, .peerToPeer)
        XCTAssertEqual(vm.status.mac, mac)
        XCTAssertEqual(vm.status.connection, .connected)
    }

    func testDirectOnlyIsOffByDefaultAndCanBeTurnedOn() async {
        let vm = SettingsViewModel(service: makeService())
        await vm.load()
        await vm.setMode(.peerToPeer)
        XCTAssertFalse(vm.status.directOnly)
        await vm.setDirectOnly(true)
        XCTAssertTrue(vm.status.directOnly)
        XCTAssertEqual(vm.status.mode, .peerToPeer)
        await vm.setDirectOnly(false)
        XCTAssertFalse(vm.status.directOnly)
    }

    func testUnpair() async {
        let vm = SettingsViewModel(service: makeService())
        await vm.load()
        let ok = await vm.unpair()
        XCTAssertTrue(ok)
        XCTAssertNil(vm.status.mac)
        XCTAssertEqual(vm.status.connection, .notPaired)
    }
}

@MainActor
final class OnboardingViewModelTests: XCTestCase {
    func testStepsMoveForwardAndBack() {
        let vm = OnboardingViewModel(service: makeService(paired: false))
        XCTAssertEqual(vm.step, .welcome)
        vm.back()
        XCTAssertEqual(vm.step, .welcome)
        vm.next(); vm.next(); vm.next()
        XCTAssertEqual(vm.step, .pair)
        vm.back()
        XCTAssertEqual(vm.step, .syncMode)
    }

    func testManualCodePairsAfterConfirmation() async {
        let service = makeService(paired: false)
        let vm = OnboardingViewModel(service: service)
        vm.syncMode = .peerToPeer
        // A typed code may be lower case, with spaces and line breaks.
        vm.manualCode = samplePairingPayload.lowercased().replacingOccurrences(of: "aaaa", with: "aaaa \n")
        XCTAssertTrue(vm.manualCodeIsComplete)
        let ok = await vm.submitManualCode()
        XCTAssertTrue(ok)
        XCTAssertNil(vm.errorMessage)
        XCTAssertEqual(vm.confirmation?.macName, "Studio Mac")
        XCTAssertEqual(vm.confirmation?.formattedCode, "042 917")
        // Not paired until the codes are confirmed.
        var status = await service.syncStatus()
        XCTAssertEqual(status.connection, .notPaired)

        let kept = await vm.confirm(true)
        XCTAssertTrue(kept)
        XCTAssertNil(vm.confirmation)
        XCTAssertEqual(vm.pairedMac?.name, "Studio Mac")
        status = await service.syncStatus()
        XCTAssertEqual(status.mode, .peerToPeer)
        XCTAssertEqual(status.connection, .connected)
    }

    func testCodesThatDifferCancelThePairing() async {
        let service = makeService(paired: false)
        let vm = OnboardingViewModel(service: service)
        let ok = await vm.scanned(samplePairingPayload)
        XCTAssertTrue(ok)
        let kept = await vm.confirm(false)
        XCTAssertFalse(kept)
        XCTAssertNil(vm.pairedMac)
        XCTAssertNotNil(vm.errorMessage)
        let status = await service.syncStatus()
        XCTAssertEqual(status.connection, .notPaired)
    }

    func testInvalidCodeShowsError() async {
        let vm = OnboardingViewModel(service: makeService(paired: false))
        vm.manualCode = "K7QM-2XPA-9HFD"
        XCTAssertFalse(vm.manualCodeIsComplete)
        let ok = await vm.submitManualCode()
        XCTAssertFalse(ok)
        XCTAssertEqual(vm.errorMessage, BirdsongError.invalidPairingCode.errorDescription)
    }

    func testExpiredCodeShowsError() async {
        let vm = OnboardingViewModel(service: makeService(paired: false))
        vm.manualCode = expiredPairingPayload
        let ok = await vm.submitManualCode()
        XCTAssertFalse(ok)
        XCTAssertEqual(vm.errorMessage, BirdsongError.codeExpired.errorDescription)
        XCTAssertNil(vm.pairedMac)
    }
}

@MainActor
final class AppModelTests: XCTestCase {
    func testLoadReadsStatusAndDrafts() async {
        let model = AppModel(service: makeService())
        XCTAssertFalse(model.isLoaded)
        await model.load()
        XCTAssertTrue(model.isLoaded)
        XCTAssertTrue(model.isPaired)
        XCTAssertEqual(model.draftCount, 3)
    }

    func testUnpairedStartsAtOnboardingThenPairs() async throws {
        let service = makeService(paired: false)
        let model = AppModel(service: service)
        await model.load()
        XCTAssertFalse(model.isPaired)
        _ = try await service.pair(code: XCTUnwrap(PairingCode.parse(samplePairingPayload)), mode: .onServer)
        _ = try await service.confirmPairing(true)
        await model.refreshStatus()
        XCTAssertTrue(model.isPaired)
        XCTAssertEqual(model.draftCount, 3)
    }

    func testDraftsChangeUpdatesBadge() async {
        let model = AppModel(service: makeService())
        await model.load()
        model.apply(.draftsChanged(count: 1))
        XCTAssertEqual(model.draftCount, 1)
        model.apply(.syncStatus(.unpaired))
        XCTAssertFalse(model.isPaired)
    }
}

/// Polls `condition` on the main actor for up to `timeout` seconds.
@MainActor
func waitUntil(timeout: TimeInterval = 2, _ condition: @MainActor () async -> Bool) async throws {
    let deadline = Date().addingTimeInterval(timeout)
    while Date() < deadline {
        if await condition() { return }
        try await Task.sleep(for: .milliseconds(10))
    }
    XCTFail("condition not met in \(timeout) s")
}
