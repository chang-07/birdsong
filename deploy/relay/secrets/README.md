Put secret files here on the server. Nothing in this folder except this note is
committed (see `.gitignore`).

- `apns.p8` — the APNs auth key from developer.apple.com (Keys).
- `metrics_token` — a long random string for `GET /metrics` (`openssl rand -hex 32`).

The relay runs as uid 10001. Make the files readable by it:

    sudo chown 10001:10001 apns.p8 metrics_token && sudo chmod 400 apns.p8 metrics_token
