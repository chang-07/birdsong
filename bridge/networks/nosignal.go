//go:build !signal

package networks

import "github.com/chang-07/birdsong/bridge/internal/helper"

func signal() *helper.Network {
	return &helper.Network{ID: "signal", Name: "Signal", Unavailable: "This build has no Signal support."}
}
