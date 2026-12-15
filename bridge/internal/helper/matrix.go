package helper

import (
	"context"
	"encoding/json"
	"fmt"
	"slices"
	"time"

	"maunium.net/go/mautrix"
	"maunium.net/go/mautrix/bridgev2"
	"maunium.net/go/mautrix/bridgev2/database"
	"maunium.net/go/mautrix/bridgev2/networkid"
	"maunium.net/go/mautrix/bridgev2/status"
	"maunium.net/go/mautrix/event"
	"maunium.net/go/mautrix/id"
)

// connector stands where a Matrix homeserver would be. bridgev2 "sends" to it, and it
// turns what it gets into protocol events.
type connector struct{ h *Helper }

// intent acts as one person: me, a ghost (anyone else), or the bridge bot.
type intent struct {
	h    *Helper
	user id.UserID
}

var (
	_ bridgev2.MatrixConnector = (*connector)(nil)
	_ bridgev2.MatrixAPI       = (*intent)(nil)
)

func (c *connector) Init(*bridgev2.Bridge) {}

func (c *connector) Start(context.Context) error {
	if net, ok := c.h.bridge.Network.(bridgev2.DirectMediableNetwork); ok {
		net.SetUseDirectMedia()
	}
	if net, ok := c.h.bridge.Network.(bridgev2.MaxFileSizeingNetwork); ok {
		net.SetMaxFileSize(maxFileSize)
	}
	return nil
}

func (c *connector) PreStop() {}

// Stop runs just before bridgev2 closes the database.
func (c *connector) Stop() {
	done := make(chan struct{})
	go func() {
		c.h.background.Wait()
		close(done)
	}()
	select {
	case <-done:
	case <-time.After(2 * time.Second):
	}
}

func (c *connector) GetCapabilities() *bridgev2.MatrixCapabilities {
	return &bridgev2.MatrixCapabilities{AutoJoinInvites: true, BatchSending: true}
}

func (c *connector) ParseGhostMXID(userID id.UserID) (networkid.UserID, bool) {
	return parseGhostUserID(userID)
}
func (c *connector) FormatGhostMXID(userID networkid.UserID) id.UserID { return ghostUserID(userID) }
func (c *connector) GhostIntent(userID networkid.UserID) bridgev2.MatrixAPI {
	return &intent{h: c.h, user: ghostUserID(userID)}
}
func (c *connector) BotIntent() bridgev2.MatrixAPI { return &intent{h: c.h, user: botUserID} }
func (c *connector) ServerName() string            { return serverName }

func (c *connector) NewUserIntent(_ context.Context, userID id.UserID, token string) (bridgev2.MatrixAPI, string, error) {
	return &intent{h: c.h, user: userID}, token, nil
}

func (c *connector) SendBridgeStatus(_ context.Context, state *status.BridgeState) error {
	c.h.networkState(state)
	return nil
}

func (c *connector) SendMessageStatus(ctx context.Context, ms *bridgev2.MessageStatus, evt *bridgev2.MessageStatusEventInfo) {
	var err error
	if len(ms.DeliveredTo) > 0 {
		err = c.h.delivered(ctx, evt.SourceEventID)
	} else {
		err = c.h.sendStatus(ctx, ms, evt.SourceEventID)
	}
	if err != nil {
		c.h.log.Err(err).Msg("Failed to handle message status")
	}
}

func (c *connector) GenerateContentURI(_ context.Context, mediaID networkid.MediaID) (id.ContentURIString, error) {
	return id.ContentURIString(mxcPrefix + networkMediaID(mediaID)), nil
}

func (c *connector) ParseContentURI(_ context.Context, uri id.ContentURIString) (networkid.MediaID, error) {
	networkID, ok := parseNetworkMediaID(mediaID(uri))
	if !ok {
		return nil, fmt.Errorf("not a network media URI")
	}
	return networkID, nil
}

func (c *connector) GetPowerLevels(ctx context.Context, roomID id.RoomID) (*event.PowerLevelsEventContent, error) {
	levels := &event.PowerLevelsEventContent{}
	room, err := c.h.store.room(ctx, roomID)
	if err != nil || room == nil || room.PowerLevels == "" {
		return levels, err
	}
	return levels, json.Unmarshal([]byte(room.PowerLevels), levels)
}

func memberContent(p profile) *event.MemberEventContent {
	return &event.MemberEventContent{
		Membership: event.MembershipJoin, Displayname: p.Name, AvatarURL: id.ContentURIString(p.Avatar),
	}
}

func (c *connector) GetMembers(ctx context.Context, roomID id.RoomID) (map[id.UserID]*event.MemberEventContent, error) {
	members, err := c.h.store.members(ctx, roomID, 1<<30)
	if err != nil {
		return nil, err
	}
	out := make(map[id.UserID]*event.MemberEventContent, len(members))
	for _, p := range members {
		out[p.User] = memberContent(p)
	}
	return out, nil
}

func (c *connector) GetMemberInfo(ctx context.Context, roomID id.RoomID, userID id.UserID) (*event.MemberEventContent, error) {
	ok, err := c.h.store.isMember(ctx, roomID, userID)
	if err != nil || !ok {
		return nil, err
	}
	p, err := c.h.store.profile(ctx, userID)
	if err != nil {
		return nil, err
	}
	return memberContent(p), nil
}

func (c *connector) GenerateDeterministicRoomID(key networkid.PortalKey) id.RoomID {
	return id.RoomID(hashID("!", string(key.ID), string(key.Receiver)))
}

func (c *connector) GenerateDeterministicEventID(
	roomID id.RoomID, _ networkid.PortalKey, messageID networkid.MessageID, partID networkid.PartID,
) id.EventID {
	return id.EventID(hashID("$", string(roomID), string(messageID), string(partID)))
}

func (c *connector) GenerateReactionEventID(
	roomID id.RoomID, target *database.Message, sender networkid.UserID, emojiID networkid.EmojiID,
) id.EventID {
	return id.EventID(hashID("$", "reaction", string(roomID), string(target.ID), string(target.PartID), string(sender), string(emojiID)))
}

func (c *connector) BatchSend(
	ctx context.Context, roomID id.RoomID, req *mautrix.ReqBeeperBatchSend, extras []*bridgev2.MatrixSendExtra,
) (*mautrix.RespBeeperBatchSend, error) {
	return c.h.batch(ctx, roomID, req, extras)
}

func (a *intent) GetMXID() id.UserID   { return a.user }
func (a *intent) IsDoublePuppet() bool { return a.user == myUserID }

func (a *intent) SendMessage(
	ctx context.Context, roomID id.RoomID, evtType event.Type, content *event.Content, extra *bridgev2.MatrixSendExtra,
) (*mautrix.RespSendEvent, error) {
	eventID, err := a.h.live(ctx, roomID, a.user, evtType, content, extra)
	if err != nil {
		return nil, err
	}
	return &mautrix.RespSendEvent{EventID: eventID}, nil
}

func (a *intent) SendState(
	ctx context.Context, roomID id.RoomID, evtType event.Type, stateKey string, content *event.Content, _ time.Time,
) (*mautrix.RespSendEvent, error) {
	err := a.h.store.txn(ctx, func(ctx context.Context) error {
		return a.h.setState(ctx, roomID, evtType, stateKey, content)
	})
	if err != nil {
		return nil, err
	}
	return &mautrix.RespSendEvent{EventID: randomEventID("state")}, nil
}

func (a *intent) MarkRead(ctx context.Context, roomID id.RoomID, eventID id.EventID, ts time.Time) error {
	if ts.IsZero() {
		ts = time.Now()
	}
	if a.user == myUserID || a.h.isMe(ctx, a.user) {
		return a.h.readByMe(ctx, roomID, eventID)
	}
	return a.h.readByOther(ctx, roomID, eventID, ts.UnixMilli())
}

func (a *intent) SetDisplayName(ctx context.Context, name string) error {
	return a.h.setProfile(ctx, a.user, "name", name)
}

func (a *intent) SetAvatarURL(ctx context.Context, uri id.ContentURIString) error {
	return a.h.setProfile(ctx, a.user, "avatar", string(uri))
}

func (a *intent) CreateRoom(ctx context.Context, req *mautrix.ReqCreateRoom) (id.RoomID, error) {
	return a.h.createRoom(ctx, req)
}

func (a *intent) DeleteRoom(ctx context.Context, roomID id.RoomID, puppetsOnly bool) error {
	return a.h.deleteRoom(ctx, roomID)
}

func (a *intent) EnsureJoined(ctx context.Context, roomID id.RoomID, _ ...bridgev2.EnsureJoinedParams) error {
	return a.h.join(ctx, roomID, a.user)
}

func (a *intent) EnsureInvited(ctx context.Context, roomID id.RoomID, userID id.UserID) error {
	return a.h.join(ctx, roomID, userID)
}

func (a *intent) TagRoom(ctx context.Context, roomID id.RoomID, tag event.RoomTag, isTagged bool) error {
	return a.h.setRoom(ctx, roomID, "archived", tag == event.RoomTagLowPriority && isTagged)
}

func (a *intent) MuteRoom(ctx context.Context, roomID id.RoomID, until time.Time) error {
	ms := int64(0)
	if until.After(time.Now()) {
		ms = until.UnixMilli()
	}
	return a.h.setRoom(ctx, roomID, "muted_until", ms)
}

// The protocol has no typing notices, unread marks or extra profile fields.

func (a *intent) MarkUnread(context.Context, id.RoomID, bool) error { return nil }
func (a *intent) MarkTyping(context.Context, id.RoomID, bridgev2.TypingType, time.Duration) error {
	return nil
}
func (a *intent) SetExtraProfileMeta(context.Context, any) error { return nil }
func (a *intent) SetProfile(context.Context, any) error          { return nil }

// GetEvent can't return old content, because the helper doesn't keep it.
func (a *intent) GetEvent(context.Context, id.RoomID, id.EventID) (*event.Event, error) {
	return nil, mautrix.MNotFound
}

// createRoom records a chat. Rooms that aren't chats (spaces, notices) stay hidden.
func (h *Helper) createRoom(ctx context.Context, req *mautrix.ReqCreateRoom) (id.RoomID, error) {
	room := &roomRow{ID: req.BeeperLocalRoomID, Kind: kindGroup, Hidden: true, Name: req.Name}
	if room.ID == "" {
		room.ID = id.RoomID(randomEventID("room"))
	}
	var functional []id.UserID
	var key networkid.PortalKey
	for _, evt := range req.InitialState {
		switch content := evt.Content.Parsed.(type) {
		case *event.BridgeEventContent:
			if content.Channel.ID != "" {
				room.Hidden = false
				key = networkid.PortalKey{
					ID: networkid.PortalID(content.Channel.ID), Receiver: networkid.UserLoginID(content.Channel.Receiver),
				}
				if content.BeeperRoomTypeV2 == "dm" {
					room.Kind = kindDM
				}
			}
		case *event.RoomNameEventContent:
			room.Name = content.Name
		case *event.RoomAvatarEventContent:
			room.Avatar = string(content.URL)
		case *event.ElementFunctionalMembersContent:
			functional = content.ServiceMembers
		}
	}
	if req.CreationContent["type"] != nil {
		room.Hidden = true
	}
	if req.IsDirect {
		room.Kind = kindDM
	}
	if !room.Hidden {
		// A first sync can find many chats at once. Each gets a history request next.
		if err := h.pace.wait(ctx); err != nil {
			return "", err
		}
		if room.Kind != kindDM && h.network.GroupKind != nil {
			portal, err := h.bridge.GetExistingPortalByKey(ctx, key)
			if err != nil {
				return "", err
			} else if portal != nil {
				room.Kind = h.network.GroupKind(ctx, portal)
			}
		}
	}
	if req.PowerLevelOverride != nil {
		raw, err := json.Marshal(req.PowerLevelOverride)
		if err != nil {
			return "", err
		}
		room.PowerLevels = string(raw)
	}
	err := h.store.txn(ctx, func(ctx context.Context) error {
		if _, err := h.store.db.Exec(ctx, `DELETE FROM bs_member WHERE room=$1`, room.ID); err != nil {
			return err
		}
		if err := h.store.putRoom(ctx, room); err != nil {
			return err
		}
		for _, user := range slices.Concat([]id.UserID{myUserID}, req.Invite, req.BeeperInitialMembers) {
			if slices.Contains(functional, user) || h.isArtifact(ctx, user) {
				continue
			}
			if _, err := h.store.addMember(ctx, room.ID, user); err != nil {
				return err
			}
		}
		return nil
	})
	if err != nil {
		return "", err
	}
	h.chatChanged(room.ID)
	return room.ID, nil
}

// isArtifact reports users that exist only for bridgev2: the bot, and my own ghost.
func (h *Helper) isArtifact(ctx context.Context, user id.UserID) bool {
	return user == botUserID || h.isMe(ctx, user)
}

// isMe reports whether a ghost is this account.
func (h *Helper) isMe(ctx context.Context, user id.UserID) bool {
	networkID, ok := parseGhostUserID(user)
	if !ok {
		return false
	}
	login := h.login()
	return login != nil && login.Client != nil && login.Client.IsThisUser(ctx, networkID)
}

func (h *Helper) deleteRoom(ctx context.Context, roomID id.RoomID) error {
	_, err := h.store.setRoom(ctx, roomID, "deleted", true)
	if err == nil {
		h.chatChanged(roomID)
	}
	return err
}

func (h *Helper) join(ctx context.Context, roomID id.RoomID, user id.UserID) error {
	if h.isArtifact(ctx, user) {
		return nil
	}
	added, err := h.store.addMember(ctx, roomID, user)
	if added {
		h.chatChanged(roomID)
	}
	return err
}

func (h *Helper) setRoom(ctx context.Context, roomID id.RoomID, column string, value any) error {
	changed, err := h.store.setRoom(ctx, roomID, column, value)
	if changed {
		h.chatChanged(roomID)
	}
	return err
}

func (h *Helper) setProfile(ctx context.Context, user id.UserID, column, value string) error {
	if user == botUserID {
		return nil
	}
	if err := h.store.setProfile(ctx, user, column, value); err != nil {
		return err
	}
	rooms, err := h.store.roomsOf(ctx, user)
	for _, roomID := range rooms {
		h.chatChanged(roomID)
	}
	return err
}

func (h *Helper) setState(ctx context.Context, roomID id.RoomID, evtType event.Type, stateKey string, content *event.Content) error {
	switch c := content.Parsed.(type) {
	case *event.RoomNameEventContent:
		return h.setRoom(ctx, roomID, "name", c.Name)
	case *event.RoomAvatarEventContent:
		return h.setRoom(ctx, roomID, "avatar", string(c.URL))
	case *event.PowerLevelsEventContent:
		raw, err := json.Marshal(c)
		if err != nil {
			return err
		}
		_, err = h.store.setRoom(ctx, roomID, "power_levels", string(raw))
		return err
	case *event.BridgeEventContent:
		if c.BeeperRoomTypeV2 == "dm" {
			return h.setRoom(ctx, roomID, "kind", kindDM)
		}
	case *event.MemberEventContent:
		user := id.UserID(stateKey)
		switch c.Membership {
		case event.MembershipJoin, event.MembershipInvite:
			return h.join(ctx, roomID, user)
		case event.MembershipLeave, event.MembershipBan:
			removed, err := h.store.removeMember(ctx, roomID, user)
			if removed {
				h.chatChanged(roomID)
			}
			return err
		}
	}
	return nil
}
