//go:build signal

package networks

import (
	"go.mau.fi/mautrix-signal/pkg/connector"
	"go.mau.fi/mautrix-signal/pkg/signalmeow/web"
	"maunium.net/go/mautrix/bridgev2"

	"github.com/chang-07/birdsong/bridge/internal/helper"
)

// signal needs libsignal_ffi, a Rust library. build.sh builds it.
func signal() *helper.Network {
	return &helper.Network{
		ID: "signal", Name: "Signal", Capabilities: everything,
		New: func() bridgev2.NetworkConnector { return &connector.SignalConnector{} },
		Config: `
device_name: Birdsong
note_to_self_avatar: ""
number_in_topic: false
location_format: 'https://maps.apple.com/?ll=%[1]s,%[2]s'
`,
		Setup: func(bridgev2.NetworkConnector) error {
			web.UserAgent = "birdsong-bridge " + web.BaseUserAgent
			return nil
		},
	}
}
