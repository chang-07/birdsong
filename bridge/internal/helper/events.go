package helper

import (
	"context"
	"crypto/sha256"
	"encoding/hex"
	"encoding/json"
	"fmt"
	"regexp"
	"slices"
	"strings"
	"time"

	"go.mau.fi/util/variationselector"

	"maunium.net/go/mautrix"
	"maunium.net/go/mautrix/bridgev2"
	"maunium.net/go/mautrix/bridgev2/database"
	"maunium.net/go/mautrix/event"
	"maunium.net/go/mautrix/id"
)

// incoming is one event from bridgev2 on its way to the app.
type incoming struct {
	id      id.EventID
	sender  id.UserID
	evtType event.Type
	content *event.Content
	ts      int64
	meta    *database.Message
	// history marks messages that were already there when the chat or the helper started.
	history bool
	read    bool
}

// live handles an event outside a history batch and returns its id.
func (h *Helper) live(
	ctx context.Context, roomID id.RoomID, sender id.UserID, evtType event.Type, content *event.Content, extra *bridgev2.MatrixSendExtra,
) (id.EventID, error) {
	evt := &incoming{sender: sender, evtType: evtType, content: content, ts: time.Now().UnixMilli()}
	if extra != nil {
		evt.meta = extra.MessageMeta
		if !extra.Timestamp.IsZero() {
			evt.ts = extra.Timestamp.UnixMilli()
		}
	}
	if evt.meta != nil && evtType != event.EventRedaction {
		evt.id = h.matrix.GenerateDeterministicEventID(roomID, evt.meta.Room, evt.meta.ID, evt.meta.PartID)
	} else {
		evt.id = randomEventID("event")
	}
	if msg, ok := content.Parsed.(*event.MessageEventContent); ok && msg.RelatesTo.GetReplaceID() != "" {
		evt.id = randomEventID("edit")
	}
	err := h.store.txn(ctx, func(ctx context.Context) error {
		room, err := h.store.room(ctx, roomID)
		if err != nil || room == nil || room.Hidden {
			return err
		}
		return h.apply(ctx, room, evt)
	})
	return evt.id, err
}

// recentEnough separates a message that just started a chat from that chat's history:
// bridgev2 delivers both in one batch.
const recentEnough = 2 * time.Minute

func (h *Helper) batch(
	ctx context.Context, roomID id.RoomID, req *mautrix.ReqBeeperBatchSend, extras []*bridgev2.MatrixSendExtra,
) (*mautrix.RespBeeperBatchSend, error) {
	resp := &mautrix.RespBeeperBatchSend{}
	for _, evt := range req.Events {
		resp.EventIDs = append(resp.EventIDs, evt.ID)
	}
	count := 0
	err := h.store.txn(ctx, func(ctx context.Context) error {
		count = 0
		room, err := h.store.room(ctx, roomID)
		if err != nil || room == nil || room.Hidden {
			return err
		}
		known, err := h.store.hasMessages(ctx, roomID)
		if err != nil {
			return err
		}
		catchUp := req.Forward && known
		older := !req.Forward && known
		// What I answered, I read.
		readUpTo := int64(0)
		for _, evt := range req.Events {
			if evt.Type != event.EventReaction && (req.MarkReadBy != "" || evt.Sender == myUserID) {
				readUpTo = max(readUpTo, evt.Timestamp)
			}
		}
		if err = h.advanceRead(ctx, room, readUpTo); err != nil {
			return err
		}
		for i, evt := range req.Events {
			in := &incoming{
				id: evt.ID, sender: evt.Sender, evtType: evt.Type, content: &evt.Content, ts: evt.Timestamp,
				history: !catchUp, read: older,
			}
			if i < len(extras) && extras[i] != nil {
				in.meta = extras[i].MessageMeta
			}
			if in.history && !older && time.Since(time.UnixMilli(evt.Timestamp)) < recentEnough {
				in.history = false
			}
			if err = h.apply(ctx, room, in); err != nil {
				return err
			}
			if in.meta != nil {
				count++
			}
		}
		return nil
	})
	if err != nil {
		return nil, err
	}
	h.countBackfill(roomID, count)
	return resp, nil
}

func (h *Helper) apply(ctx context.Context, room *roomRow, evt *incoming) error {
	switch content := evt.content.Parsed.(type) {
	case *event.MessageEventContent:
		if evt.meta == nil || evt.evtType == event.EventUnstablePollResponse || evt.sender == botUserID && content.MsgType == event.MsgNotice {
			// Notices that bridgev2 writes itself have no network message behind them.
			return nil
		}
		if target := content.RelatesTo.GetReplaceID(); target != "" {
			return h.applyEdit(ctx, room, target, content, evt)
		}
		return h.applyMessage(ctx, room, content, evt)
	case *event.ReactionEventContent:
		return h.applyReaction(ctx, room, evt.id, evt.sender, content.RelatesTo.EventID, reactionText(content, evt.content.Raw))
	case *event.RedactionEventContent:
		return h.applyRedaction(ctx, room, content.Redacts)
	}
	return nil
}

func (h *Helper) applyMessage(ctx context.Context, room *roomRow, content *event.MessageEventContent, evt *incoming) error {
	msg := &message{
		ID: string(evt.id), SentAt: evt.ts, Outbound: evt.sender == myUserID || h.isMe(ctx, evt.sender), Backfill: evt.history,
	}
	msg.Text, msg.Files = convertContent(content, evt.evtType == event.EventSticker)
	if msg.Text == "" && len(msg.Files) == 0 {
		return nil
	}
	// bridgev2 stores a message after this function did. If the helper stops in between, the
	// network delivers it again, but the app already has it or will get it from the outbox.
	if known, err := h.store.message(ctx, evt.id); err != nil || known != nil {
		return err
	}
	var err error
	if msg.Sender, err = h.person(ctx, evt.sender); err != nil {
		return err
	}
	if as := content.BeeperPerMessageProfile; as != nil && as.Displayname != "" && !msg.Sender.Me {
		msg.Sender.Name = as.Displayname
		if as.AvatarURL != nil {
			if avatar := optionalMedia(string(*as.AvatarURL)); avatar != nil {
				msg.Sender.Avatar = avatar
			}
		}
	}
	if msg.ReplyTo, err = h.quote(ctx, replyTarget(content.RelatesTo)); err != nil {
		return err
	}
	if msg.Outbound {
		if err = h.advanceRead(ctx, room, evt.ts); err != nil {
			return err
		}
	} else if added, err := h.store.addMember(ctx, room.ID, evt.sender); err != nil {
		return err
	} else if added {
		h.chatChanged(room.ID)
	}
	msg.Read = msg.Outbound || evt.read || evt.ts <= room.ReadTS
	return h.deliver(ctx, room.ID, evt.sender, msg)
}

// deliver records a message and sends it to the app.
func (h *Helper) deliver(ctx context.Context, roomID id.RoomID, sender id.UserID, msg *message) error {
	if msg.Files == nil {
		msg.Files = []file{}
	}
	err := h.store.putMessage(ctx, &messageRow{
		ID: id.EventID(msg.ID), Room: roomID, Sender: sender, SenderName: msg.Sender.Name, TS: msg.SentAt,
		Outbound: msg.Outbound, Preview: preview(msg.Text, msg.Files), Files: len(msg.Files),
	})
	if err != nil {
		return err
	}
	return h.store.emit(ctx, "message", roomID, messageEvent{Message: msg})
}

func (h *Helper) quote(ctx context.Context, target id.EventID) (*quote, error) {
	if target == "" {
		return nil, nil
	}
	row, err := h.store.message(ctx, target)
	if err != nil {
		return nil, err
	} else if row == nil {
		return &quote{Message: string(target)}, nil
	}
	return &quote{Message: string(target), SenderName: row.SenderName, Text: row.Preview}, nil
}

func (h *Helper) advanceRead(ctx context.Context, room *roomRow, ts int64) error {
	if ts <= room.ReadTS {
		return nil
	}
	room.ReadTS = ts
	_, err := h.store.setRoom(ctx, room.ID, "read_ts", ts)
	return err
}

func (h *Helper) applyEdit(ctx context.Context, room *roomRow, target id.EventID, content *event.MessageEventContent, evt *incoming) error {
	old, err := h.store.message(ctx, target)
	if err != nil || old == nil {
		return err
	}
	if content.NewContent != nil {
		content = content.NewContent
	}
	text, files := convertContent(content, false)
	if len(files) > old.Files {
		// The protocol's edit has no files, so the message goes out again with its id.
		msg := &message{
			ID: string(target), SentAt: old.TS, Text: text, Files: files, Outbound: old.Outbound, Read: true, Backfill: true,
		}
		if msg.Sender, err = h.person(ctx, old.Sender); err != nil {
			return err
		}
		return h.deliver(ctx, room.ID, old.Sender, msg)
	}
	old.Preview = preview(text, files)
	if err = h.store.putMessage(ctx, old); err != nil {
		return err
	}
	return h.store.emit(ctx, "edit", room.ID, editEvent{Chat: string(room.ID), Message: string(target), Text: text})
}

func (h *Helper) applyRedaction(ctx context.Context, room *roomRow, target id.EventID) error {
	if reaction, err := h.store.reaction(ctx, target); err != nil {
		return err
	} else if reaction != nil {
		if err = h.store.deleteReaction(ctx, reaction); err != nil {
			return err
		}
		return h.emitReactions(ctx, room.ID, reaction.Message)
	}
	msg, err := h.store.message(ctx, target)
	if err != nil || msg == nil {
		return err
	}
	if err = h.store.deleteMessage(ctx, target); err != nil {
		return err
	}
	return h.store.emit(ctx, "delete", room.ID, targetEvent{Chat: string(room.ID), Message: string(target)})
}

// reactionText is the emoji, or the name of a custom one.
func reactionText(content *event.ReactionEventContent, raw map[string]any) string {
	key := content.RelatesTo.Key
	if strings.HasPrefix(key, "mxc://") {
		name, _ := raw["com.beeper.reaction.shortcode"].(string)
		if name = strings.Trim(name, ":"); name == "" {
			name = "emoji"
		}
		return ":" + name + ":"
	}
	return variationselector.FullyQualify(key)
}

func (h *Helper) applyReaction(ctx context.Context, room *roomRow, eventID id.EventID, sender id.UserID, target id.EventID, emoji string) error {
	if h.isMe(ctx, sender) {
		sender = myUserID
	}
	if msg, err := h.store.message(ctx, target); err != nil || msg == nil {
		return err
	}
	before, err := h.store.reactions(ctx, target)
	if err != nil {
		return err
	}
	if err = h.store.putReaction(ctx, &reactionRow{ID: eventID, Message: target, Sender: sender, Emoji: emoji}); err != nil {
		return err
	}
	if slices.ContainsFunc(before, func(r reactionRow) bool { return r.Sender == sender && r.Emoji == emoji }) {
		return nil
	}
	return h.emitReactions(ctx, room.ID, target)
}

func (h *Helper) emitReactions(ctx context.Context, roomID id.RoomID, target id.EventID) error {
	rows, err := h.store.reactions(ctx, target)
	if err != nil {
		return err
	}
	list := make([]string, len(rows))
	for i, r := range rows {
		list[i] = r.Emoji
	}
	return h.store.emit(ctx, "reactions", roomID, reactionsEvent{Chat: string(roomID), Message: string(target), Emoji: list})
}

func (h *Helper) readByMe(ctx context.Context, roomID id.RoomID, eventID id.EventID) error {
	return h.store.txn(ctx, func(ctx context.Context) error {
		room, err := h.store.room(ctx, roomID)
		if err != nil || room == nil || room.Hidden {
			return err
		}
		msg, err := h.store.message(ctx, eventID)
		if err != nil || msg == nil || msg.TS <= room.ReadTS {
			return err
		}
		if err = h.advanceRead(ctx, room, msg.TS); err != nil {
			return err
		}
		return h.store.emit(ctx, "read", roomID, targetEvent{Chat: string(roomID), Message: string(eventID)})
	})
}

// receiptLimit caps how many messages one receipt updates in the app. Older ones were
// read before this helper knew of them.
const receiptLimit = 20

func (h *Helper) readByOther(ctx context.Context, roomID id.RoomID, eventID id.EventID, readAt int64) error {
	return h.store.txn(ctx, func(ctx context.Context) error {
		target, err := h.store.message(ctx, eventID)
		if err != nil || target == nil {
			return err
		}
		rows, err := h.store.unreadByOthers(ctx, roomID, target.TS, receiptLimit)
		if err != nil || len(rows) == 0 {
			return err
		}
		for _, row := range rows {
			if row.DeliveredAt == 0 {
				row.DeliveredAt = readAt
			}
			if err = h.store.setReceipt(ctx, row.ID, row.DeliveredAt, readAt); err != nil {
				return err
			}
			err = h.store.emit(ctx, "receipt", roomID, receiptEvent{
				Chat: string(roomID), Message: string(row.ID), DeliveredAt: row.DeliveredAt, ReadAt: readAt,
			})
			if err != nil {
				return err
			}
		}
		return h.store.markAllRead(ctx, roomID, target.TS, readAt)
	})
}

func (h *Helper) delivered(ctx context.Context, eventID id.EventID) error {
	return h.store.txn(ctx, func(ctx context.Context) error {
		msg, err := h.store.message(ctx, eventID)
		if err != nil || msg == nil || msg.DeliveredAt != 0 {
			return err
		}
		now := time.Now().UnixMilli()
		if err = h.store.setReceipt(ctx, eventID, now, msg.ReadAt); err != nil {
			return err
		}
		return h.store.emit(ctx, "receipt", msg.Room, receiptEvent{
			Chat: string(msg.Room), Message: string(eventID), DeliveredAt: now, ReadAt: msg.ReadAt,
		})
	})
}

var phoneLike = regexp.MustCompile(`^\+?[0-9]{7,15}(@s\.whatsapp\.net)?$`)

func nameOf(p profile) string {
	if p.Name != "" {
		return p.Name
	}
	networkID, _ := parseGhostUserID(p.User)
	if s := string(networkID); phoneLike.MatchString(s) {
		number, _, _ := strings.Cut(strings.TrimPrefix(s, "+"), "@")
		return "+" + number
	}
	return "Unknown"
}

func (h *Helper) toPerson(ctx context.Context, p profile) person {
	if p.User == myUserID || h.isMe(ctx, p.User) {
		return person{ID: "me", Name: h.myName(), Me: true}
	}
	networkID, _ := parseGhostUserID(p.User)
	return person{ID: string(networkID), Name: nameOf(p), Avatar: optionalMedia(p.Avatar)}
}

func (h *Helper) person(ctx context.Context, user id.UserID) (person, error) {
	p, err := h.store.profile(ctx, user)
	return h.toPerson(ctx, p), err
}

func (h *Helper) myName() string {
	login := h.login()
	if login == nil {
		return "Me"
	}
	if login.RemoteProfile.Name != "" {
		return login.RemoteProfile.Name
	} else if login.RemoteName != "" {
		return login.RemoteName
	}
	return "Me"
}

// chat builds the protocol's view of a room.
func (h *Helper) chat(ctx context.Context, roomID id.RoomID) (*chat, *roomRow, error) {
	room, err := h.store.room(ctx, roomID)
	if err != nil {
		return nil, nil, err
	} else if room == nil {
		return nil, nil, fmt.Errorf("unknown chat")
	}
	members, err := h.store.members(ctx, roomID, maxPeople)
	if err != nil {
		return nil, nil, err
	}
	c := &chat{
		ID: string(roomID), Title: room.Name, Kind: room.Kind, People: make([]person, 0, len(members)),
		Avatar:   optionalMedia(room.Avatar),
		Muted:    room.MutedUntil > time.Now().UnixMilli(),
		Archived: room.Archived || room.Deleted,
	}
	var others []string
	for _, member := range members {
		p := h.toPerson(ctx, member)
		c.People = append(c.People, p)
		if !p.Me {
			others = append(others, p.Name)
			if room.Kind == kindDM && c.Avatar == nil {
				c.Avatar = p.Avatar
			}
		}
	}
	if c.Title == "" {
		if room.Kind == kindDM && len(others) > 1 {
			others = others[:1]
		} else if len(others) > 4 {
			others = append(others[:4:4], "…")
		}
		c.Title = strings.Join(others, ", ")
	}
	if c.Title == "" {
		c.Title = h.network.Name
	}
	return c, room, nil
}

// chatDelay joins the many small changes of a chat sync into one event.
const chatDelay = 400 * time.Millisecond

// chatChanged announces a chat soon, if the app would see a difference.
func (h *Helper) chatChanged(roomID id.RoomID) {
	h.chatLock.Lock()
	defer h.chatLock.Unlock()
	delete(h.chatCache, roomID)
	if h.chatTimers[roomID] || h.ctx.Err() != nil {
		return
	}
	h.chatTimers[roomID] = true
	time.AfterFunc(chatDelay, func() {
		h.chatLock.Lock()
		delete(h.chatTimers, roomID)
		delete(h.chatCache, roomID)
		h.chatLock.Unlock()
		if err := h.announceChat(h.ctx, roomID); err != nil && h.ctx.Err() == nil {
			h.log.Err(err).Msg("Failed to announce chat")
		}
	})
}

func (h *Helper) announceChat(ctx context.Context, roomID id.RoomID) error {
	return h.store.txn(ctx, func(ctx context.Context) error {
		c, room, err := h.chat(ctx, roomID)
		if err != nil || room.Hidden {
			return err
		}
		raw, err := json.Marshal(c)
		if err != nil {
			return err
		}
		sum := sha256.Sum256(raw)
		if hash := hex.EncodeToString(sum[:]); hash == room.Sent {
			return nil
		} else if _, err = h.store.setRoom(ctx, roomID, "sent", hash); err != nil {
			return err
		}
		return h.store.emit(ctx, "chat", roomID, struct{}{})
	})
}

// announceChats catches changes that a stopped helper had no time to announce.
func (h *Helper) announceChats(ctx context.Context) error {
	rooms, err := h.store.visibleRooms(ctx)
	if err != nil {
		return err
	}
	for _, roomID := range rooms {
		if err = h.announceChat(ctx, roomID); err != nil {
			return err
		}
	}
	return nil
}

func (h *Helper) chatJSON(ctx context.Context, roomID id.RoomID) (json.RawMessage, error) {
	h.chatLock.Lock()
	raw, ok := h.chatCache[roomID]
	h.chatLock.Unlock()
	if ok {
		return raw, nil
	}
	c, _, err := h.chat(ctx, roomID)
	if err != nil {
		return nil, err
	}
	if raw, err = json.Marshal(c); err != nil {
		return nil, err
	}
	h.chatLock.Lock()
	h.chatCache[roomID] = raw
	h.chatLock.Unlock()
	return raw, nil
}

// line is an outbox row as the app reads it.
func (h *Helper) line(ctx context.Context, row outboxRow) ([]byte, error) {
	fields := strings.TrimPrefix(row.payload, "{")
	if row.event == "message" || row.event == "chat" {
		c, err := h.chatJSON(ctx, row.room)
		if err != nil {
			return nil, err
		}
		prefix := `"chat":` + string(c)
		if fields != "}" {
			prefix += ","
		}
		fields = prefix + fields
	}
	return fmt.Appendf(nil, `{"event":%q,"seq":%d,%s`, row.event, row.seq, fields), nil
}

const outboxPage = 64

// writeEvents sends the outbox in order until the helper stops. Rows stay until acked.
func (h *Helper) writeEvents() {
	last := int64(0)
	timer := time.NewTimer(0)
	defer timer.Stop()
	for {
		select {
		case <-h.ctx.Done():
			return
		case <-h.outboxWake:
			// The row is visible only after its transaction ends, which may be a moment later.
			timer.Reset(300 * time.Millisecond)
		case <-timer.C:
		}
		for {
			rows, err := h.store.outboxAfter(h.ctx, last, outboxPage)
			if err != nil {
				if h.ctx.Err() == nil {
					h.log.Err(err).Msg("Failed to read outbox")
				}
				timer.Reset(5 * time.Second)
				break
			}
			for _, row := range rows {
				line, err := h.line(h.ctx, row)
				if err != nil {
					if h.ctx.Err() != nil {
						return
					}
					h.log.Err(err).Str("event_type", row.event).Msg("Dropping unreadable event")
				} else if err = h.out.write(line); err != nil {
					h.fail(err)
					return
				}
				last = row.seq
			}
			if len(rows) < outboxPage {
				break
			}
		}
	}
}

func (h *Helper) wakeOutbox() {
	select {
	case h.outboxWake <- struct{}{}:
	default:
	}
}
