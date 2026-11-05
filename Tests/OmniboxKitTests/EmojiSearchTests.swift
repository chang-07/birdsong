import Testing
@testable import OmniboxKit

@Suite("Emoji search")
struct EmojiSearchTests {
    @Test func sobFindsLoudlyCrying() {
        #expect(EmojiSearch.matches("sob").first?.emoji == "😭")
    }

    @Test func wordPrefixesMatchUnicodeNames() {
        let found = EmojiSearch.matches("crying").map(\.emoji)
        #expect(found.contains("😭"))
        #expect(found.contains("😢"))
    }

    @Test func multiWordQuery() {
        #expect(EmojiSearch.matches("thumbs_up").map(\.emoji).contains("👍"))
    }

    @Test func tooShortQueryIsEmpty() {
        #expect(EmojiSearch.matches("s").isEmpty)
    }

    @Test func activeTokenNeedsLeadingSpaceOrStart() {
        #expect(EmojiSearch.activeToken(in: "lol :sob") == "sob")
        #expect(EmojiSearch.activeToken(in: ":sob") == "sob")
        #expect(EmojiSearch.activeToken(in: "at 10:30") == nil)
        #expect(EmojiSearch.activeToken(in: "http://x") == nil)
        #expect(EmojiSearch.activeToken(in: "ok :s") == nil)
    }

    @Test func replacingTokenInsertsEmoji() {
        #expect(EmojiSearch.replacingToken(in: "lol :so", with: "😭") == "lol 😭 ")
    }

    @Test func closedShortcodeExpands() {
        #expect(EmojiSearch.expandClosedShortcode("this is :fire:") == "this is 🔥")
        #expect(EmojiSearch.expandClosedShortcode("time 10:30:") == nil)
        #expect(EmojiSearch.expandClosedShortcode("no :notarealemoji:") == nil)
    }

    @Test func fuzzyPrefersPrefixAndBoundaries() {
        let inbox = FuzzyMatch.score("inb", "Inbox")!
        let mid = FuzzyMatch.score("inb", "Go to Rainbow")
        #expect(mid == nil || inbox > mid!)
        #expect(FuzzyMatch.score("nask", "New ask") != nil)
        #expect(FuzzyMatch.score("xyz", "Inbox") == nil)
    }
}
