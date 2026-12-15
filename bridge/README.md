# birdsong-bridge

A helper program that connects Birdsong to one chat network. It runs the network connectors
of the [mautrix bridges](https://github.com/mautrix) without a Matrix server and speaks the
line protocol in [PROTOCOL.md](PROTOCOL.md) on stdin and stdout.

This folder is a separate program under the GNU Affero General Public License, version 3 or
later ([LICENSE](LICENSE)). The app starts it as its own process and shares no code with it.

## Build

    bridge/build.sh <out-file>

The result is one program for Apple silicon, macOS 14 or later. The same source gives the
same file. You need Go and the Xcode command line tools.

- **Signal** needs `git`, `rustup`, `cmake` and `protoc` for the first build. The script
  builds libsignal from a pinned commit and keeps it in `~/Library/Caches/birdsong-bridge`.
  `BRIDGE_SKIP_SIGNAL=1` leaves Signal out. `LIBSIGNAL_DIR` points to another
  `libsignal_ffi.a`.
- **Telegram** needs Birdsong's own API key from <https://my.telegram.org>. Set
  `BIRDSONG_TELEGRAM_API_ID` and `BIRDSONG_TELEGRAM_API_HASH` for the build, or for the
  program when it runs. Without a key, `networks` does not list Telegram.

`ffmpeg` is optional. With it on the `PATH`, some connectors convert voice messages and videos.

## Layout

- `main.go`: the commands.
- `networks/`: the connectors and their settings.
- `internal/helper/`: the protocol, the outbox, the media store, and the parts that bridgev2
  expects from a Matrix server.

## Test

    go test -tags goolm ./...

The tests run against a chat network in memory. `BIRDSONG_BRIDGE_DEBUG=1` adds more lines to
the log on stderr. The log never has message text, names, numbers or keys.

## Update a connector

Change its version in `go.mod`, then copy new `replace` lines from its own `go.mod`. If
mautrix-signal changes its libsignal version, change `LIBSIGNAL_COMMIT` in `build.sh` too.
