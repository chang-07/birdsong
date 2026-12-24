# Slack connector

Birdsong talks to the official Slack Web API with a **user token** (`xoxp-…`).
Each Slack workspace is one Birdsong account, labelled with the workspace name.

## Why each user makes their own app

Slack cut `conversations.history` and `conversations.replies` to 1 call a
minute (15 messages a call) for apps that are distributed to other
workspaces but are not in the Slack Marketplace. Internal apps, used only in
the workspace that created them, keep the normal Tier 3 limits (50+ calls a
minute). So the setup panel asks the user to create a small app in their own
workspace from the manifest below. A shared "Birdsong" OAuth app would need
Marketplace approval first.

(Slack does allow `http://localhost` redirects for PKCE apps, so a loopback
OAuth flow is possible later. Such an app is a public, distributed app, so it
gets the low limits until it is in the Marketplace. PKCE user tokens also
expire every 12 hours and need refresh-token rotation.)

## User token scopes

Required:

| Scope | For |
| --- | --- |
| `channels:history`, `channels:read` | public channels the user is in |
| `groups:history`, `groups:read` | private channels the user is in |
| `im:history`, `im:read` | direct messages |
| `mpim:history`, `mpim:read` | group direct messages |
| `users:read` | names (`users.info`) |
| `chat:write` | sending as the user |

Optional: `reactions:read` (reaction events) and `reactions:write` (sending
reactions). `conversations.mark` (mark read in Slack) would need the
`*:write` scopes. The manifest does not ask for those, so marking read stays
local to Birdsong.

## Manifest

The panel's **Copy manifest** button copies `slack::MANIFEST`:

```json
{
  "display_information": { "name": "Birdsong", "description": "Read and answer your Slack messages in Birdsong." },
  "oauth_config": { "scopes": { "user": [
    "channels:history", "channels:read", "groups:history", "groups:read",
    "im:history", "im:read", "mpim:history", "mpim:read",
    "users:read", "chat:write", "reactions:read", "reactions:write"
  ] } },
  "settings": {
    "event_subscriptions": { "user_events": [
      "message.channels", "message.groups", "message.im", "message.mpim",
      "reaction_added", "reaction_removed"
    ] },
    "org_deploy_enabled": false,
    "socket_mode_enabled": true,
    "token_rotation_enabled": false
  }
}
```

## Steps for the user

1. Copy the manifest.
2. Open https://api.slack.com/apps?new_app=1. Choose **From a manifest** and pick the workspace.
3. Paste the manifest. Click **Next**, then **Create**.
4. Open **Install App** and click **Install to Workspace**.
5. Copy the **User OAuth Token** (`xoxp-…`) into Birdsong.
6. Optional: open **Basic Information → App-Level Tokens**. Generate a token
   with `connections:write` and paste it (`xapp-…`) for live updates.

Some workspaces need an admin to approve new apps.

## How sync works

- `auth.test` checks the token and its scopes (`x-oauth-scopes` header).
- `users.conversations` lists DMs, group DMs, private and public channels.
  The list is read again every 10 minutes.
- First sync: the newest 50 messages of each conversation, DMs first. Older
  messages than the user's read marker (`conversations.info.last_read`)
  arrive read. Public channels start read.
- Threads: for each parent with new replies (`latest_reply` newer than the
  saved marker), `conversations.replies` reads them. Replies show in the
  channel with a quote line naming the parent.
- Live with Socket Mode (`apps.connections.open` with the `xapp-` token):
  message, edit, delete and reaction events apply at once. After a
  reconnect, every conversation is read once. A safety pass runs every 30 min.
- Live without Socket Mode: polling `conversations.history`. A conversation
  active in the last hour is polled every 30 s (DMs every 15 s). The interval
  grows to 2 min, 10 min and 30 min for quieter ones. At most 20
  conversations are polled per tick. A gap pages back with `oldest`/`latest`.
- 429 answers wait the `Retry-After` time (max 120 s, 4 times a call).
- Names come from `users.info`, cached per run.
- Sending: `chat.postMessage` as the user. A reply to a message posts in its
  thread (`thread_ts` = the parent). Reactions: `reactions.add`.

## Tokens

Stored with `birdsong_core::secrets`: the user token under
`Purpose::ChatToken` and the app-level token under `Purpose::ChatAppToken`, so
removing the account deletes both.
