#!/bin/sh
# Make the data folder writable for the relay user, then run the relay as that user.
set -eu
data="$(dirname "${BIRDSONG_RELAY_DB:-/data/relay.sqlite}")"
if [ "$(id -u)" = "0" ]; then
  mkdir -p "$data"
  if [ "$(stat -c %u "$data")" != "10001" ]; then
    chown -R 10001:10001 "$data"
  fi
  exec setpriv --reuid=10001 --regid=10001 --clear-groups --inh-caps=-all /usr/local/bin/birdsong-relay "$@"
fi
exec /usr/local/bin/birdsong-relay "$@"
