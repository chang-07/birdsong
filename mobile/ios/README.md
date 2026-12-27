# Birdsong for iPhone

A SwiftUI app that shows the inbox of Birdsong on your Mac. The Mac reads every source
(iMessage, WhatsApp, Mail, Slack, Telegram, Teams, Google Chat, Matrix and Beeper) and
keeps the store. The iPhone shows a synced replica and sends commands back to the Mac.

Status: app shell. It runs on `DemoBirdsongService`, with made-up data. It does not
link the Rust core or the sync layer yet.

## Build

```bash
cd mobile/ios
xcodegen generate          # makes Birdsong.xcodeproj from project.yml
xcodebuild build -scheme Birdsong -destination 'generic/platform=iOS Simulator' \
  -derivedDataPath build CODE_SIGNING_ALLOWED=NO
xcodebuild build-for-testing -scheme Birdsong -destination 'generic/platform=iOS Simulator' \
  -derivedDataPath build CODE_SIGNING_ALLOWED=NO
scripts/test-logic.sh      # unit tests on the Mac itself, no simulator
```

`Birdsong.xcodeproj` is generated and not committed. `project.yml` is the source of
truth, so there are no project-file merge conflicts. Run `xcodegen generate` after you
add or remove files.

iOS 17 or later, Swift 6 language mode (strict concurrency). Bundle id
`work.chang.birdsong.ios`, under the Mac app's `work.chang.birdsong`.

Launch arguments for the demo: `-demo-unpaired` starts at onboarding, and
`-demo-latency` adds 600 ms to every call to show the loading states. The demo refuses
the pairing code `0000-0000-0000`, to show the error path.

## Layout

| Folder | Contents |
| --- | --- |
| `Birdsong/Service` | `BirdsongService` (the protocol), the models, `PairingCode`, the demo service and its data. |
| `Birdsong/Design` | Colors from the Mac's themes, accents, source badges, avatars, formatting. |
| `Birdsong/Features` | One folder per screen: a view model (`@Observable`, `@MainActor`) and its views. |
| `BirdsongTests` | XCTest for the view models, the demo service, pairing codes and formatting. |
| `Frameworks` | Place for the UniFFI module `BirdsongCore`. Empty now. |

## The service protocol

`BirdsongService` is the only way the screens reach data. A later implementation wraps
`BirdsongCore` and the sync layer. It has:

- `conversations(_:after:limit:)` for Inbox, Unread and Archived, newest first, paged with an opaque `PageCursor`.
- `conversation(id:)`, and `messages(in:before:limit:)`, which pages backwards and returns each page oldest first.
- `search(_:limit:)` over titles, people and message text.
- `pendingDrafts()`: the drafts waiting for approval, with their origin (Assistant, Claude Code, Auto-draft).
- `perform(_:)` with a `Command`: send, approve draft (with an optional edit), discard draft, mark read, archive, mute.
- `changes()`: an `AsyncStream<Change>` that ends when the caller's task is cancelled.
- `syncStatus()`, `pair(code:mode:)`, `setSyncMode(_:)`, `unpair()`.

The pairing payload (`birdsong://pair?v=1&code=…&mac=…`) is a placeholder. The sync layer
owns the real format.
