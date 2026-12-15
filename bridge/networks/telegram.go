package networks

import (
	"context"
	"os"
	"strconv"
	"strings"

	"go.mau.fi/mautrix-telegram/pkg/connector"
	"maunium.net/go/mautrix/bridgev2"

	"github.com/chang-07/birdsong/bridge/internal/helper"
)

// Telegram wants every app to have its own key, from https://my.telegram.org. build.sh
// sets these; the environment can replace them.
var telegramID, telegramHash string

const telegramConfig = `
device_info: {device_model: Birdsong, app_version: "1.0"}
sync: {create_limit: 50, login_sync_limit: 50}
saved_message_avatar: ""
`

func telegramNetwork() *helper.Network {
	network := &helper.Network{
		ID: "telegram", Name: "Telegram", Capabilities: everything, GroupKind: telegramKind, Config: telegramConfig,
		New:    func() bridgev2.NetworkConnector { return &connector.TelegramConnector{} },
		Hidden: []string{"bot", "manual"},
	}
	appID, hash := telegramID, telegramHash
	if fromEnv := os.Getenv("BIRDSONG_TELEGRAM_API_ID"); fromEnv != "" {
		appID, hash = fromEnv, os.Getenv("BIRDSONG_TELEGRAM_API_HASH")
	}
	number, err := strconv.Atoi(appID)
	if err != nil || number <= 0 || hash == "" {
		network.Unavailable = "This build has no Telegram API key."
		return network
	}
	network.Setup = func(net bridgev2.NetworkConnector) error {
		config := &net.(*connector.TelegramConnector).Config
		config.APIID, config.APIHash = number, hash
		return nil
	}
	return network
}

func telegramKind(_ context.Context, portal *bridgev2.Portal) string {
	meta, _ := portal.Metadata.(*connector.PortalMetadata)
	if strings.HasPrefix(string(portal.ID), "channel:") && (meta == nil || !meta.IsSuperGroup) {
		return "channel"
	}
	return "group"
}
