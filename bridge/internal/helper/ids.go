package helper

import (
	"crypto/rand"
	"crypto/sha256"
	"encoding/base64"
	"encoding/hex"
	"net/url"
	"strings"

	"maunium.net/go/mautrix/bridgev2/networkid"
	"maunium.net/go/mautrix/id"
)

// bridgev2 addresses everything with Matrix ids. These never leave the helper except as
// opaque chat, message and media ids.
const (
	serverName = "birdsong"
	myUserID   = id.UserID("@me:" + serverName)
	botUserID  = id.UserID("@bot:" + serverName)

	ghostPrefix = "@g."
	mxcPrefix   = "mxc://" + serverName + "/"

	// localMedia is already on disk; networkMedia is downloaded when asked for.
	localMedia   = "local-"
	networkMedia = "net-"
)

func ghostUserID(userID networkid.UserID) id.UserID {
	return id.UserID(ghostPrefix + base64.RawURLEncoding.EncodeToString([]byte(userID)) + ":" + serverName)
}

func parseGhostUserID(userID id.UserID) (networkid.UserID, bool) {
	s, ok := strings.CutPrefix(string(userID), ghostPrefix)
	if !ok {
		return "", false
	}
	s, ok = strings.CutSuffix(s, ":"+serverName)
	if !ok {
		return "", false
	}
	raw, err := base64.RawURLEncoding.DecodeString(s)
	if err != nil {
		return "", false
	}
	return networkid.UserID(raw), true
}

// hashID makes a stable id from parts. Each part is closed with a byte that can't be in it.
func hashID(prefix string, parts ...string) string {
	h := sha256.New()
	for _, part := range parts {
		h.Write([]byte(part))
		h.Write([]byte{0xff})
	}
	return prefix + base64.RawURLEncoding.EncodeToString(h.Sum(nil)[:24])
}

func randomEventID(kind string) id.EventID {
	var b [18]byte
	_, _ = rand.Read(b[:])
	return id.EventID("$" + kind + "-" + base64.RawURLEncoding.EncodeToString(b[:]))
}

func networkMediaID(mediaID networkid.MediaID) string {
	return networkMedia + base64.RawURLEncoding.EncodeToString(mediaID)
}

func parseNetworkMediaID(s string) (networkid.MediaID, bool) {
	s, ok := strings.CutPrefix(s, networkMedia)
	if !ok {
		return nil, false
	}
	raw, err := base64.RawURLEncoding.DecodeString(s)
	return raw, err == nil
}

func localMediaID(sum []byte) string { return localMedia + hex.EncodeToString(sum) }

// mediaID turns a content URI into a protocol media id. Other URIs have none.
func mediaID(uri id.ContentURIString) string {
	s, ok := strings.CutPrefix(string(uri), mxcPrefix)
	if !ok {
		return ""
	}
	return s
}

func optionalMedia(uri string) *string {
	if m := mediaID(id.ContentURIString(uri)); m != "" {
		return &m
	}
	return nil
}

type dbURI struct{ path string }

func (u *dbURI) String() string {
	return "file:" + (&url.URL{Path: u.path}).EscapedPath() + "?_txlock=immediate"
}
