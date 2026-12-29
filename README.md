# Birdsong

Birdsong is a macOS app that puts mail, iMessage, Beeper chats, Matrix rooms and your calendar in one inbox. You read, search and reply in one window. An assistant built on Claude Code can read the same data and queue draft replies, but nothing is sent until you approve it in the app.

**Requirements:** macOS 14 (Sonoma) or later, on Apple silicon or Intel. The built-in assistant needs [Claude Code](https://claude.com/claude-code) installed (the `claude` command); the rest of the app works without it.

It is a Rust workspace with a GPUI front end. It began as a Swift app called Omnibox; if you ran that build, read [Upgrading from the Omnibox build](#upgrading-from-the-omnibox-build). [docs/STATUS.md](docs/STATUS.md) has the current state.

## Sources

| Source | How it connects |
| --- | --- |
| Mail (IMAP and SMTP) | Password, or OAuth sign-in for Google, Microsoft 365 and Fastmail. |
| Apple Mail | Reads the mail Mail.app already has in `~/Library/Mail`. Needs Full Disk Access. |
| iMessage and SMS | Reads `~/Library/Messages/chat.db` (Full Disk Access). Sends by asking Messages to send (Automation). |
| WhatsApp | Reads the chats WhatsApp for Mac keeps in its group container (`ChatStorage.sqlite`, plain SQLite). Needs Full Disk Access. Birdsong never connects to WhatsApp's servers. To send, it opens the chat in WhatsApp with the text typed in (when WhatsApp knows the contact's phone number) or puts the text on the clipboard, and you press Send in WhatsApp. Shows what WhatsApp for Mac has synced from the phone. |
| Beeper | Talks to Beeper Desktop's local API (`localhost:23373`) with an access token you create in Beeper's developer settings. Reaches WhatsApp, Instagram, Messenger, LinkedIn, Signal and the other networks Beeper bridges. |
| Matrix | Any homeserver, with end-to-end encryption. |
| Telegram (Beta: tested with sample data only) | Telegram's own client API (MTProto, through the pure-Rust `grammers` crates). Register a free app at [my.telegram.org](https://my.telegram.org/apps) once and paste its api_id and api_hash, then sign in with your phone number, the login code and your two-step password if you have one. Syncs private chats, groups and channels: the last 30 days (up to 50 messages a chat) first, then live. The session is kept in the secrets folder, never in config.json. |
| Slack (Beta: tested with sample data only) | The Slack Web API with a user token. Create a small internal Slack app from the manifest the setup panel copies, install it, and paste its User OAuth Token (`xoxp-`). An optional app-level token (`xapp-`) turns on live updates through Socket Mode; without it Birdsong polls. One workspace is one account. See `crates/chats/src/slack/README.md`. |
| Microsoft Teams (Beta: tested with sample data only) | Microsoft Graph, with the same app registration as Outlook mail plus the Graph permissions Chat.ReadWrite and User.Read. Work or school accounts only; Microsoft does not offer Teams chats of personal accounts to apps. Covers 1:1, group and meeting chats, not channels. |
| Google Chat (Beta: tested with sample data only) | The Google Chat API, with the same Google client as Gmail. Google Workspace accounts only. The Cloud project needs the Google Chat API turned on and a Chat app configured; the setup panel lists the steps. |
| Calendar | The Calendar app, Google Calendar, or Outlook. Read-only. |
| Demo | Two accounts with scripted messages, for trying the app without credentials. |

Add accounts from **Birdsong › Accounts…** inside the app. All other preferences are in **Birdsong › Settings…** (⌘,): open at login, text size, appearance (System, Light or Dark; five dark themes, three light themes and an accent color), the assistant, link previews and Full Disk Access. **Settings › About** shows the version and has Check for Updates, Reveal Logs and Licenses.

## Install

1. Download `Birdsong-X.Y.Z.dmg` from the release page. To check the download, compare `shasum -a 256 Birdsong-X.Y.Z.dmg` with the `.sha256` file of the release.
2. Open the DMG.
3. Drag **Birdsong** onto the **Applications** folder in the DMG window. Then eject the DMG.
4. Open Birdsong from Applications. The app is not notarized by Apple yet, so macOS blocks it the first time:
   1. Double-click Birdsong. macOS says it "cannot verify" the app. Click **Done**.
   2. Open System Settings › Privacy & Security. Scroll down to the Security section.
   3. Click **Open Anyway** next to the Birdsong message, then enter your password.
   4. Click **Open Anyway** again in the next dialog. You do this only once.
5. Give Birdsong **Full Disk Access**, so it can read iMessage, WhatsApp and Apple Mail data. Onboarding shows this step and checks it for you. To do it by hand: open System Settings › Privacy & Security › Full Disk Access, click **+**, select Birdsong in Applications, and turn it on. macOS does not show a prompt for this permission.
6. Add your accounts in **Birdsong › Accounts…**.
7. Approve your first reply. macOS then asks if Birdsong can control **Messages** (for iMessage and SMS) or **Mail** (for Apple Mail). Click **OK**. If you click **Don't Allow**, turn it on later in System Settings › Privacy & Security › Automation › Birdsong.

macOS asks for Calendars and Notifications when Birdsong first needs them. [Permissions](#permissions) lists all of them.

## Uninstall

1. Quit Birdsong (⌘Q). If you use the MCP server, run `claude mcp remove birdsong -s user`.
2. Move `/Applications/Birdsong.app` to the Trash.
3. Delete the data folder `~/Library/Application Support/Birdsong`. It holds the message store, the account list and the `secrets/` folder with your passwords and tokens. If you used the Omnibox build, also delete the `~/Library/Application Support/Omnibox` link.
4. Delete the logs folder `~/Library/Logs/Birdsong`.
5. Open Keychain Access and delete these items, if they exist:
   - **Birdsong crypto store**: one item for each Matrix or Beeper account (the passphrase of the encrypted Matrix store).
   - **beeper-desktop-api**: the Beeper Desktop token. Keep it if another tool uses it.
   - **work.chang.birdsong** and **com.omnibox.app**: sign-ins that older builds kept in the Keychain.
6. Delete the saved settings: `defaults delete work.chang.birdsong`.
7. If you installed the command-line tool, delete `~/.local/bin/birdsong` and `~/.local/bin/omnibox`.
8. Optional: remove Birdsong from the privacy lists with `tccutil reset All work.chang.birdsong`.

## Report a bug

1. Choose **Help › Reveal Logs in Finder** (or **Settings › About › Reveal Logs**).
2. Attach `birdsong.log` (and `birdsong.1.log`, if it exists) to a new issue on GitHub.
3. Write what you did, what you expected and what happened. Add the version from **Settings › About**.

The code does not write message text, passwords or tokens to the log. A log line can contain account names, email addresses, chat IDs, file names, folder paths and error text from servers. Read the file before you attach it, and remove what you do not want to share.

## Build and run

You need a recent stable Rust toolchain (edition 2024) and the Xcode command line tools.

```bash
scripts/bundle-rs.sh out                       # universal (arm64 + x86_64) out/Birdsong.app
BIRDSONG_ARCH=native scripts/bundle-rs.sh out  # this Mac's arch only; faster
open out/Birdsong.app
```

By default the script builds for both `aarch64-apple-darwin` and `x86_64-apple-darwin` (it installs the missing Rust target with `rustup`) and joins each binary with `lipo`. It sets `MACOSX_DEPLOYMENT_TARGET=14.0`, takes the bundle version from `Cargo.toml` and computes the build number as MAJOR×10000 + MINOR×100 + PATCH of that version (`BIRDSONG_BUILD` overrides it). It removes local paths from the binaries and keeps the debug symbols as `.dSYM` bundles in `<output-dir>/dSYMs`. It also copies `LICENSE` and `THIRD_PARTY_NOTICES` into `Contents/Resources`.

The script builds `crates/app` as the bundle executable (`Contents/MacOS/Birdsong`) and puts the command-line tool next to it as `Contents/MacOS/birdsong-cli`. The old names `OmniboxCLI` and `omnibox` are kept there as symlinks. It signs with the first valid Apple Development identity it finds, or with `BIRDSONG_SIGN_IDENTITY` if set. With an ad-hoc signature, macOS forgets the permissions below on every rebuild.

The script installs nothing outside the output folder. To also install the command-line tool as `~/.local/bin/birdsong` (with `~/.local/bin/omnibox` as a link to it), run it with `BIRDSONG_INSTALL=1`.

`BIRDSONG_NOTARIZE=0 scripts/release.sh X.Y.Z` makes the same release without notarization. `scripts/notarize.sh out/Birdsong.app` signs a built app with a Developer ID certificate, has Apple notarize it and wraps it in a DMG. `scripts/release.sh X.Y.Z` does a full release build: universal app, notarized DMG, checksum, debug symbols, release notes from [CHANGELOG.md](CHANGELOG.md) and a local tag. It pushes and publishes nothing; it prints the `gh release create --draft` command to run.

The update check reads the GitHub releases API by default. To use a JSON file on your own server instead, build with `BIRDSONG_UPDATE_URL=https://…/latest.json`. The file has the form `{ "version": "0.1.1", "url": "https://…/Birdsong-0.1.1.dmg", "notes": "…" }`; the download URL must be https. `scripts/release.sh` writes `dist/latest.json` when `BIRDSONG_DOWNLOAD_BASE` is set. `scripts/third-party-notices.sh` regenerates `THIRD_PARTY_NOTICES` with `cargo about` after a dependency change.

## Tests

```bash
cargo test --workspace
cargo clippy --workspace --all-targets
```

The snapshot scenes (`--features snapshot`, `BIRDSONG_SNAPSHOT_DIR`) render the app's screens to PNG files. They open a window, so run them on a Mac where that is fine.

## Where things live

Everything is under `~/Library/Application Support/Birdsong/`:

- `config.json`: the account list (no secrets).
- `birdsong.sqlite`: the message store and the outbox.
- `secrets/`: passwords, OAuth refresh tokens and Matrix tokens, one file each, mode 0600.
- `media/`, `avatars/`, `link-previews/`, `crypto/`: caches and Matrix key state. The passphrase of each encrypted Matrix store is in the Keychain (item **Birdsong crypto store**), not in this folder.

Set `BIRDSONG_HOME` to use a different folder. The tests and the snapshot script do this so they never touch your real data.

Logs are in `~/Library/Logs/Birdsong/birdsong.log` (about 5 MB, with one older file kept as `birdsong.1.log`). They hold warnings, errors and crash reports. The code does not log message text or tokens, but a line can contain account names, addresses, chat IDs and file paths. **Help › Reveal Logs in Finder** and **Settings › About › Reveal Logs** show the folder. `RUST_LOG` changes the level, for example `RUST_LOG=birdsong=debug`.

## Drafts, approval and the MCP server

Anything the assistant writes goes into an outbox as a pending draft. Open **Drafts to approve** (⌘5) to read, edit, approve or reject each one. Approval is enforced in code: the draft tools only queue, and the MCP server has no approve tool. The CLI cannot approve either: `birdsong approve` refuses, and only the app sends. `birdsong reject <id>` works.

`birdsong mcp` is a stdio MCP server for Claude Code or any other MCP client. Its tools:

- Read: `search`, `list_accounts`, `list_chats`, `read_chat`, `list_mail`, `read_mail`, `list_events`, `list_outbox`
- Queue drafts: `draft_message`, `draft_email`, `draft_email_reply`
- `mark_read`, which sends read receipts to other people. It is only offered when the server is started with `birdsong mcp --allow-mark-read`. The app's own assistant never gets it.

The app that starts the MCP server (Terminal, Claude, or another MCP host) needs **Full Disk Access** of its own for the iMessage, WhatsApp and Apple Mail tools, because macOS checks the host app, not Birdsong. Add it in System Settings › Privacy & Security › Full Disk Access.

Register it with Claude Code. Point at the copy inside the app. If you built from source, move `Birdsong.app` to `/Applications` first, so the path below stays valid:

```bash
claude mcp add birdsong -s user -- /Applications/Birdsong.app/Contents/MacOS/birdsong-cli mcp
```

or, if you built with `BIRDSONG_INSTALL=1`, at the installed one:

```bash
claude mcp add birdsong -s user -- ~/.local/bin/birdsong mcp
```

## Permissions

macOS asks for most of these when the app first needs them:

- **Full Disk Access** (System Settings › Privacy & Security): to read iMessage, WhatsApp and Apple Mail data. Add the app by hand; macOS does not prompt for this one.
- **Contacts**: names and photos for the people in your messages, read from the Contacts database on your Mac. Birdsong never changes contacts.
- **Automation** (Messages and Mail): to send the replies you approve and to mark Mail messages read.
- **Calendars**: to show events. Birdsong never changes events.
- **Notifications**: to tell you about new messages and drafts. Turn them off in System Settings › Notifications › Birdsong.

## Privacy

Birdsong has no server of its own and no telemetry. It does not collect analytics or crash reports and sends nothing to its authors.

**iPhone sync.** iPhone sync is **off by default**. Turn it on in Settings › iPhone. Your iPhone then gets a copy of your recent chats, mail and drafts from this Mac, and it sends your actions (send, approve, mark read, archive, mute) back to this Mac. Birdsong still has no server for your accounts: only this Mac talks to your mail and chat services. All data between this Mac and your iPhone is end-to-end encrypted with keys that never leave the two devices. You choose how the devices connect:

- **On-server sync**: the Birdsong relay (`wss://relay.trybirdsong.org`, or your own relay in `config.json` under `sync.relayUrl`) forwards the encrypted data and keeps it for a device that is offline. The relay cannot read it. It can see device IDs, data sizes and times, and the IP addresses that connect. [docs/relay.md](docs/relay.md) gives the full list.
- **Peer-to-peer**: the devices connect directly (iroh over QUIC), on the same network or over the internet. No Birdsong server is used, but by default two services of **n0** (number 0, the company that makes iroh) help the devices find each other: n0's **public relays** (`*.relay.n0.iroh.link`) set up the connection through routers, and carry it when no direct path works; n0's **DNS discovery** (`dns.iroh.link`) stores this Mac's device key, home relay and IP addresses so your iPhone can find it after they change. They see device keys, IP addresses, data sizes and times, never the content. On the local network, this Mac also announces itself over mDNS. Turn on **Use only direct connections** (Settings › iPhone on the Mac, and Settings on the iPhone) to use neither service; the iPhone then reaches this Mac only on the same network or at a direct address.

The Mac listens in the mode you choose and in the mode of each paired phone, so a phone paired in the other mode keeps working. Unpairing on the iPhone also removes it from the Mac when the Mac can be reached.

The sync keys and the list of paired phones are in `secrets/sync-hub.json` (mode 0600). Settings › iPhone › Remove cuts a phone off at once.

**What stays on your Mac.** All of your data: the message store, the outbox, the account list, caches and logs are in `~/Library/Application Support/Birdsong/` and `~/Library/Logs/Birdsong/`. Passwords, OAuth refresh tokens and session keys are files in `secrets/` with mode 0600, readable only by your user. The passphrase of the encrypted Matrix store and the Beeper Desktop token are in your login Keychain.

**What Birdsong connects to.** Only the services you add, directly from your Mac:

- your mail servers (IMAP and SMTP), and the OAuth sign-in pages of Google, Microsoft and Fastmail;
- Mozilla's mail settings database (`autoconfig.thunderbird.net`), when you add a mail account whose provider Birdsong does not know. The request carries only the domain of the address (for example `example.com`), not the full address or a password;
- Matrix homeservers, and Beeper Desktop's local API on `localhost`;
- Telegram, Slack, Microsoft Graph (Outlook, Teams, Outlook calendar) and Google APIs (Gmail, Google Chat, Google Calendar), when you add those accounts;
- the sites of links you receive, for link previews. For x.com and twitter.com posts the preview comes from `api.fxtwitter.com` instead, which receives the post's URL. Link previews are off by default; turn them on or off in Settings › Privacy;
- with iPhone sync in Peer-to-peer mode: n0's public iroh relays and DNS discovery service (see **iPhone sync** above), unless you turn on **Use only direct connections**; with On-server sync: the Birdsong relay;
- GitHub (`api.github.com`), once a day and when you choose **Check for Updates…**, to see if a newer release exists. A build made with `BIRDSONG_UPDATE_URL` asks that address instead. The request carries no account or message data. Birdsong never downloads or installs updates by itself.

iMessage, WhatsApp and Apple Mail are read from the files those apps keep on your Mac; Birdsong does not contact their servers.

**The assistant and AI features.** The assistant, auto-drafted replies and Birdsong check-ins run the AI tool you set up. Today the built-in assistant runs the `claude` command (Claude Code) on your Mac, so it needs Claude Code installed and signed in. Any other agent can use Birdsong through its MCP server instead. When these features run, the message text they read is sent to that tool's provider (Anthropic for Claude Code) under your own account and that provider's terms.

- **Auto-draft replies** run in the background, so they are **off by default**. Turn them on in Settings › Assistant.
- **Birdsong check-ins** (a daily brief and nudges in the Birdsong chat, between 8:00 and 23:00) are **on by default**. Turn them off in Settings › Assistant if you do not want that.
- Nothing is sent to anyone until you approve it in **Drafts to approve**.

## Layout

| Crate | What it holds |
| --- | --- |
| `crates/core` | Store, outbox, config, secrets, the sync engine. |
| `crates/mail` | IMAP, SMTP, MIME, OAuth, Apple Mail. |
| `crates/matrix` | Matrix client, end-to-end encryption, Beeper. |
| `crates/local` | iMessage, WhatsApp (local), contacts, calendar, demo accounts. |
| `crates/chats` | Telegram, Slack, Microsoft Teams and Google Chat connectors (Beta). |
| `crates/cli` | The `birdsong` command and MCP server. |
| `crates/sync` | End-to-end encrypted sync with paired phones: pairing, protocol, transports ([docs/sync-protocol.md](docs/sync-protocol.md)). The app runs it from Settings › iPhone (`crates/app/src/iphone.rs`). |
| `crates/relay` | The store-and-forward relay server for on-server sync ([docs/relay.md](docs/relay.md)). |
| `crates/app` | The GPUI app. |

## Upgrading from the Omnibox build

The first launch of this version renames things on disk. Nothing is deleted.

- **Data folder.** `~/Library/Application Support/Omnibox` is moved to `.../Birdsong`, and a symlink is left at the old path, so an older `omnibox` binary still finds its data.
- **Database.** `omnibox.sqlite` becomes `birdsong.sqlite`, but only when Birdsong is the one process using it. If an `omnibox mcp` that Claude Code started still has it open, the rename waits for a later launch. A symlink `omnibox.sqlite` is left behind.
- **Bundle id.** `com.omnibox.app` is now `work.chang.birdsong`. macOS treats this as a different app, so it asks again for Full Disk Access, Contacts, Automation, Calendars and notifications, and Open at Login has to be turned on again. Add the new app under Full Disk Access by hand. The Keychain may ask once to let the new app read the Matrix key passphrase; choose Always Allow.
- **Saved settings.** Shortcuts, zoom, link previews and auto-draft are copied from the old bundle id.
- **Claude Code.** Re-register the MCP server with the `claude mcp add birdsong` command above (and `claude mcp remove omnibox -s user` for the old entry). The tools are now named `mcp__birdsong__*`. Saved assistant conversations are kept: their history folder under `~/.claude/projects` is renamed with the data folder.

## License and trademarks

Birdsong is released under the [MIT License](LICENSE). The licenses of the crates it is built on are in [THIRD_PARTY_NOTICES](THIRD_PARTY_NOTICES) and in **Settings › About › Licenses**.

Birdsong is an independent project. It is not affiliated with, endorsed by or sponsored by Apple, Meta, Slack, Microsoft, Google, Telegram or Beeper. Their product names are trademarks of their owners and are used here only to say which services Birdsong works with.
