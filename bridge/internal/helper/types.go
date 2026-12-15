// Package helper runs one bridgev2 network connector without a Matrix server and
// speaks the line protocol in PROTOCOL.md instead.
package helper

import (
	"context"

	"maunium.net/go/mautrix/bridgev2"
)

// ProtocolVersion is the version in the hello exchange.
const ProtocolVersion = 1

// Capabilities tells the app which actions make sense on a network.
type Capabilities struct {
	Replies      bool `json:"replies"`
	Reactions    bool `json:"reactions"`
	Files        bool `json:"files"`
	ReadReceipts bool `json:"read_receipts"`
}

// Network describes one compiled-in chat network.
type Network struct {
	ID   string
	Name string
	// New makes a fresh connector.
	New func() bridgev2.NetworkConnector
	// Config is YAML that overrides parts of the connector's example config.
	Config string
	// Flows are ways to sign in that the connector can do but does not list.
	Flows []bridgev2.LoginFlow
	// Hidden are ids of ways to sign in that make no sense for a person.
	Hidden []string
	// Setup runs after the config was loaded and before it is checked.
	Setup func(bridgev2.NetworkConnector) error
	// GroupKind tells a group ("group") from a broadcast or public room ("channel").
	// Nil means every chat with more than two people is a group.
	GroupKind func(ctx context.Context, portal *bridgev2.Portal) string

	Capabilities Capabilities
	// Unavailable says why this build can't use the network. Empty means it can.
	Unavailable string
}

// The payloads of PROTOCOL.md.

type person struct {
	ID     string  `json:"id"`
	Name   string  `json:"name"`
	Me     bool    `json:"me"`
	Avatar *string `json:"avatar,omitempty"`
}

type chat struct {
	ID       string   `json:"id"`
	Title    string   `json:"title"`
	Kind     string   `json:"kind"`
	People   []person `json:"people"`
	Avatar   *string  `json:"avatar,omitempty"`
	Muted    bool     `json:"muted"`
	Archived bool     `json:"archived"`
}

type quote struct {
	Message    string `json:"message"`
	SenderName string `json:"sender_name"`
	Text       string `json:"text"`
}

type file struct {
	Media string `json:"media"`
	Name  string `json:"name"`
	Mime  string `json:"mime"`
	Size  int64  `json:"size"`
}

type message struct {
	ID       string `json:"id"`
	Sender   person `json:"sender"`
	SentAt   int64  `json:"sent_at"`
	Text     string `json:"text"`
	Outbound bool   `json:"outbound"`
	Read     bool   `json:"read"`
	ReplyTo  *quote `json:"reply_to,omitempty"`
	Files    []file `json:"files"`
	Backfill bool   `json:"backfill"`
}

type messageEvent struct {
	Message *message `json:"message"`
}

type editEvent struct {
	Chat    string `json:"chat"`
	Message string `json:"message"`
	Text    string `json:"text"`
}

type targetEvent struct {
	Chat    string `json:"chat"`
	Message string `json:"message"`
}

type reactionsEvent struct {
	Chat    string   `json:"chat"`
	Message string   `json:"message"`
	Emoji   []string `json:"emoji"`
}

type receiptEvent struct {
	Chat        string `json:"chat"`
	Message     string `json:"message"`
	DeliveredAt int64  `json:"delivered_at"`
	ReadAt      int64  `json:"read_at"`
}

type stateEvent struct {
	Event  string `json:"event"`
	State  string `json:"state"`
	Detail string `json:"detail,omitempty"`
}

const (
	kindDM      = "dm"
	kindGroup   = "group"
	kindChannel = "channel"

	maxPeople = 50
)
