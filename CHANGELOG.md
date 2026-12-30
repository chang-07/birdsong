# Changelog

All notable changes to Birdsong are listed here. Versions follow [Semantic Versioning](https://semver.org/).

## [0.1.0] - 2026-12-29

The first public release. This build is not notarized: see Install in the README for the one-time Open Anyway step.

### Sources

- Mail over IMAP and SMTP, with a password or OAuth sign-in for Google, Microsoft 365 and Fastmail. STARTTLS on port 587 works, so Microsoft 365 accounts can send as well as read. Server settings are found automatically for common providers.
- Apple Mail, read from the mail that Mail.app keeps on your Mac.
- iMessage and SMS, read from the Messages database. Replies are sent through Messages.
- WhatsApp, read from the database of WhatsApp for Mac. Birdsong never connects to WhatsApp's servers. To send, it opens the chat in WhatsApp with your text, and you press Send.
- Beeper, through Beeper Desktop's local API. This reaches WhatsApp, Instagram, Messenger, LinkedIn, Signal and the other networks Beeper bridges.
- Matrix, on any homeserver, with end-to-end encryption.
- Telegram, Slack, Microsoft Teams and Google Chat (Beta: tested with sample data only).
- Calendar: the Calendar app, Google Calendar or Outlook, read-only.
- Demo accounts, to try the app without credentials.

### App

- One inbox for mail and chats, with search and replies in one window.
- An All / Personal / Work switch in the sidebar. It limits Inbox, Chats, Mail, Archive and search to those accounts. Birdsong guesses the label of each account, and you can change it in Accounts. The switch shows when you have both kinds.
- Drafts to approve (⌘5): every draft from the assistant, the MCP server or auto-draft waits for your approval. Approval is enforced in code. Nothing is sent until you approve it.
- An assistant built on Claude Code that can ask, summarize and suggest replies. Auto-drafted replies are off by default. Birdsong check-ins (a daily brief and nudges) are on by default and can be turned off.
- Settings (⌘,): open at login, text size, appearance (System, Light or Dark; five dark themes, three light themes and seven accent colors), home and chat backgrounds, the assistant, link previews and Full Disk Access.
- A guided Full Disk Access step during onboarding. When access is on, iMessage, Apple Mail and WhatsApp connect by themselves.
- A banner when iMessage or Apple Mail cannot read their data.
- Link previews, off by default.
- An update check at launch (at most once a day) and from Check for Updates…. It only tells you about a new release; it never downloads or installs anything.
- Logs in `~/Library/Logs/Birdsong`, with crash backtraces, and Help › Reveal Logs in Finder.

### Command line and MCP

- The `birdsong` command and a stdio MCP server (`birdsong mcp`) with tools to search, read chats, mail and events, and queue drafts. The MCP server has no tool that approves or sends.

### Packaging

- A universal app (Apple silicon and Intel) for macOS 14 or later.
- MIT License. Third-party licenses are in Settings › About › Licenses.

### Upgrading from the Omnibox build

- The first launch moves the Omnibox data folder, database and settings to their Birdsong names. Nothing is deleted. The new bundle id makes macOS ask for its permissions again. See "Upgrading from the Omnibox build" in the README.
