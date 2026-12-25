#!/bin/bash
# Regenerates THIRD_PARTY_NOTICES at the repo root: every crate Birdsong links, with
# the full text of its license. Run it after changing dependencies.
#
#   scripts/third-party-notices.sh
#
# Needs cargo-about:  cargo install cargo-about --locked --features cli
# For crates with a choice of licenses, cargo-about picks the first one in `accepted`
# below that the crate offers, so permissive licenses are listed first.
set -euo pipefail

ROOT="$(cd "$(dirname "$0")/.." && pwd)"
if ! command -v cargo-about >/dev/null 2>&1; then
    echo "error: cargo-about is not installed (cargo install cargo-about --locked --features cli)" >&2
    exit 1
fi
WORK="$(mktemp -d)"
trap 'rm -rf "$WORK"' EXIT

cat > "$WORK/about.toml" <<'TOML'
accepted = [
    "MIT",
    "MIT-0",
    "Apache-2.0",
    "Apache-2.0 WITH LLVM-exception",
    "BSD-2-Clause",
    "BSD-3-Clause",
    "ISC",
    "Zlib",
    "0BSD",
    "BSL-1.0",
    "Unicode-3.0",
    "Unicode-DFS-2016",
    "CC0-1.0",
    "Unlicense",
    "CDLA-Permissive-2.0",
    "OpenSSL",
    "MPL-2.0",
    "LGPL-2.1",
    "LGPL-3.0",
]
targets = ["aarch64-apple-darwin", "x86_64-apple-darwin"]
ignore-build-dependencies = true
ignore-dev-dependencies = true
TOML

cat > "$WORK/about.hbs" <<'HBS'
THIRD-PARTY SOFTWARE NOTICES

Birdsong is distributed under the MIT License (see LICENSE). It includes the
open-source Rust crates listed below. Each license is followed by the crates
that use it and the full license text.

{{#each overview}}
- {{{name}}} ({{count}})
{{/each}}

{{#each licenses}}
================================================================================
{{{name}}} ({{{id}}})

Used by:
{{#each used_by}}
  - {{{crate.name}}} {{{crate.version}}}{{#if crate.repository}} <{{{crate.repository}}}>{{/if}}
{{/each}}

{{{text}}}

{{/each}}
HBS

cd "$ROOT"
cargo about generate --workspace --locked --fail -c "$WORK/about.toml" "$WORK/about.hbs" -o "$ROOT/THIRD_PARTY_NOTICES"
echo "Wrote $ROOT/THIRD_PARTY_NOTICES"
