# Birdsong for iPhone

A SwiftUI app that shows the inbox of Birdsong on your Mac. The Mac reads every source
(iMessage, WhatsApp, Mail, Slack, Telegram, Teams, Google Chat, Matrix and Beeper) and
keeps the store. The iPhone shows a synced replica and sends commands back to the Mac.

Status: live. The app runs on `FfiBirdsongService`, which wraps the Rust core
(`crates/mobile`, through UniFFI) and the sync layer (`crates/sync`). It pairs with the
Mac by QR code or the long code, shows a 6-digit code to compare with the Mac's, and
syncs end-to-end encrypted, through the Birdsong relay (On-server sync) or straight to
the Mac over iroh (Peer-to-peer, with an optional "Use only direct connections"
switch). Unpair tells the Mac when it can reach it. `DemoBirdsongService` stays
for previews, tests and the "Try the demo" button in onboarding.

## Build

```bash
scripts/build-ios-ffi.sh   # in the repository root: BirdsongCore.xcframework (git-ignored)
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

The simulator slice is arm64 only, so the project excludes x86_64 for the simulator.
On an Intel Mac, run the FFI script with `BIRDSONG_IOS_SIM_X86=1` and remove the
`EXCLUDED_ARCHS` line in `project.yml`.

Launch arguments for the demo: `-demo` starts the demo, `-demo-unpaired` starts the
demo at onboarding, and `-demo-latency` adds 600 ms to every call to show the loading
states. The demo refuses expired pairing codes, to show the error path. "Unpair" in the
demo goes back to the live app.

## Layout

| Folder | Contents |
| --- | --- |
| `Birdsong/Service` | `BirdsongService` (the protocol), the models, `PairingCode`, the demo service and its data. |
| `Birdsong/Live` | `FfiBirdsongService` (the protocol on the Rust core), `KeychainKeyStore`, background refresh and push registration. Not in the host logic tests (they need the xcframework). |
| `Sources/BirdsongCore` | The generated UniFFI bindings, built as the `BirdsongCore` static framework target. |
| `Birdsong/Design` | Colors from the Mac's themes, accents, source badges, avatars, formatting. |
| `Birdsong/Features` | One folder per screen: a view model (`@Observable`, `@MainActor`) and its views. |
| `BirdsongTests` | XCTest for the view models, the demo service, pairing codes and formatting. |
| `Frameworks` | `BirdsongCore.xcframework` from `scripts/build-ios-ffi.sh` (git-ignored). |

## The service protocol

`BirdsongService` is the only way the screens reach data. A later implementation wraps
`BirdsongCore` and the sync layer. It has:

- `conversations(_:after:limit:)` for Inbox, Unread and Archived, newest first, paged with an opaque `PageCursor`.
- `conversation(id:)`, and `messages(in:before:limit:)`, which pages backwards and returns each page oldest first.
- `search(_:limit:)` over titles, people and message text.
- `pendingDrafts()`: the drafts waiting for approval, with their origin (Assistant, Claude Code, Auto-draft).
- `perform(_:)` with a `Command`: send, approve draft (with an optional edit), discard draft, mark read, archive, mute.
- `changes()`: an `AsyncStream<Change>` that ends when the caller's task is cancelled.
- `syncStatus()`, `pair(code:mode:)` (returns the confirmation code), `confirmPairing(_:)`,
  `setSyncMode(_:)`, `setRelayURL(_:)`, `unpair()`.
- `registerPushToken(_:)`, `refreshInBackground()`, `setActive(_:)`.

`PairingCode` reads the sync layer's payload, `BIRDSONG1:` + base32 (see
docs/sync-protocol.md), to check it and show the Mac's name. The Rust core decodes it
again and pairs.

## Background sync and push

- `BGAppRefreshTask` `work.chang.birdsong.ios.refresh` is registered at launch and
  scheduled when the app goes to the background. It syncs for up to 25 seconds.
- After pairing, the app asks for notification permission and registers for remote
  notifications. The APNs token goes to the Rust core, which gives it to the relay. A
  silent push runs the same short sync. Sending pushes is the relay's job.
- The app has the `aps-environment` entitlement (development). Real pushes need a
  signed build with a team.
