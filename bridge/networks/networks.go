// Package networks lists the bridgev2 connectors in this build and how Birdsong
// configures them.
package networks

import (
	"context"

	bluesky "go.mau.fi/mautrix-bluesky/pkg/connector"
	discord "go.mau.fi/mautrix-discord/pkg/connector"
	gmessages "go.mau.fi/mautrix-gmessages/pkg/connector"
	gvoice "go.mau.fi/mautrix-gvoice/pkg/connector"
	linkedin "go.mau.fi/mautrix-linkedin/pkg/connector"
	messenger "go.mau.fi/mautrix-meta/pkg/connector"
	instagram "go.mau.fi/mautrix-meta/pkg/igconnector"
	slack "go.mau.fi/mautrix-slack/pkg/connector"
	twitter "go.mau.fi/mautrix-twitter/pkg/connector"
	whatsapp "go.mau.fi/mautrix-whatsapp/pkg/connector"

	"go.mau.fi/util/l10n"
	"go.mau.fi/whatsmeow/types"
	"maunium.net/go/mautrix/bridgev2"
	"maunium.net/go/mautrix/bridgev2/database"

	"github.com/chang-07/birdsong/bridge/internal/helper"
)

var everything = helper.Capabilities{Replies: true, Reactions: true, Files: true, ReadReceipts: true}

// All returns every network in the order the app shows them, the unavailable ones too.
func All() []*helper.Network {
	return []*helper.Network{
		{
			ID: "whatsapp", Name: "WhatsApp", Capabilities: everything, GroupKind: whatsappKind,
			New: func() bridgev2.NetworkConnector { return &whatsapp.WhatsAppConnector{} },
			Config: `
os_name: Birdsong
displayname_template: '{{or .BusinessName .PushName .Phone .RedactedPhone "Unknown user"}}'
enable_status_broadcast: false
archive_tag: m.lowpriority
lazy_avatars: true
history_sync: {max_initial_conversations: 50, media_requests: {auto_request_media: false}}
`,
		},
		{
			ID: "instagram", Name: "Instagram", Capabilities: everything,
			New:    func() bridgev2.NetworkConnector { return &instagram.IGConnector{} },
			Config: "thread_backfill: {batch_count: 2, batch_delay: 2s}",
		},
		{
			ID: "messenger", Name: "Messenger", Capabilities: everything,
			New:    func() bridgev2.NetworkConnector { return &messenger.MetaConnector{} },
			Config: "thread_backfill: {batch_count: 2, batch_delay: 2s}",
		},
		signal(),
		{
			ID: "discord", Name: "Discord", Capabilities: everything, GroupKind: serverKind,
			New:    func() bridgev2.NetworkConnector { return &discord.DiscordConnector{} },
			Config: "custom_emoji_reactions: false",
			Hidden: []string{"DEBUG_USERINPUT_token"},
		},
		telegramNetwork(),
		{
			ID: "slack", Name: "Slack", Capabilities: everything, GroupKind: serverKind,
			New:    func() bridgev2.NetworkConnector { return &slack.SlackConnector{} },
			Hidden: []string{"app"}, // signs in a bot
			Config: `
custom_emoji_reactions: false
participant_sync_count: 20
backfill: {conversation_count: 50}
`,
		},
		{
			ID: "linkedin", Name: "LinkedIn", Capabilities: everything,
			New: func() bridgev2.NetworkConnector { return &linkedin.LinkedInConnector{} },
			Config: `
displayname_template: "{{ with .Organization }}{{ . }}{{ else }}{{ .FirstName }} {{ .LastName }}{{ end }}"
archive_tag: m.lowpriority
sync: {update_limit: 50, create_limit: 50}
`,
		},
		{
			ID: "twitter", Name: "X", Capabilities: everything,
			New: func() bridgev2.NetworkConnector { return &twitter.TwitterConnector{} },
			Config: `
displayname_template: "{{ .DisplayName }}"
conversation_sync_limit: 50
archive_tag: m.lowpriority
`,
		},
		{
			ID: "gmessages", Name: "Google Messages", Capabilities: everything,
			New:    func() bridgev2.NetworkConnector { return &gmessages.GMConnector{} },
			Config: "device_meta: {os: Birdsong}\ninitial_chat_sync_count: 50",
			Flows: []bridgev2.LoginFlow{{
				ID: gmessages.LoginFlowIDQR, Name: l10n.Unlocalized("QR code"),
				Description: l10n.Unlocalized("Scan a code with the Messages app on your phone"),
			}},
		},
		{
			ID: "gvoice", Name: "Google Voice", Capabilities: helper.Capabilities{Files: true, ReadReceipts: true},
			New:    func() bridgev2.NetworkConnector { return &gvoice.GVConnector{} },
			Config: "initial_thread_sync_count: 40",
		},
		{
			ID: "bluesky", Name: "Bluesky", Capabilities: helper.Capabilities{ReadReceipts: true},
			New:    func() bridgev2.NetworkConnector { return &bluesky.BlueskyConnector{} },
			Config: `displayname_template: "{{or .DisplayName .Handle}}"`,
		},
	}
}

// serverKind is for networks where a chat that is no direct message is a room of a server.
func serverKind(_ context.Context, portal *bridgev2.Portal) string {
	if portal.RoomType == database.RoomTypeGroupDM {
		return "group"
	}
	return "channel"
}

func whatsappKind(_ context.Context, portal *bridgev2.Portal) string {
	if jid, err := types.ParseJID(string(portal.ID)); err == nil && (jid.Server == types.NewsletterServer || jid.Server == types.BroadcastServer) {
		return "channel"
	}
	return "group"
}
