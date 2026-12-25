package helper

import (
	"context"
	"errors"
	"image"
	_ "image/gif"
	_ "image/jpeg"
	_ "image/png"
	"mime"
	"os"
	"path/filepath"
	"strings"
	"sync"
	"time"

	"maunium.net/go/mautrix/bridgev2"
	"maunium.net/go/mautrix/event"
	"maunium.net/go/mautrix/id"
)

// queues keeps the actions in one chat in the order in which the app asked for them.
type queues struct {
	lock  sync.Mutex
	tails map[string]chan struct{}
}

type turn struct {
	before chan struct{}
	done   func()
}

// take reserves the next place in a chat's queue.
func (q *queues) take(chatID string) *turn {
	q.lock.Lock()
	defer q.lock.Unlock()
	mine := make(chan struct{})
	t := &turn{before: q.tails[chatID]}
	q.tails[chatID] = mine
	t.done = sync.OnceFunc(func() {
		q.lock.Lock()
		defer q.lock.Unlock()
		if q.tails[chatID] == mine {
			delete(q.tails, chatID)
		}
		close(mine)
	})
	return t
}

func (t *turn) wait(ctx context.Context) error {
	if t.before == nil {
		return nil
	}
	select {
	case <-t.before:
		return nil
	case <-ctx.Done():
		return errStopping
	}
}

const (
	textTimeout = 90 * time.Second
	fileTimeout = 10 * time.Minute
)

type sent struct {
	Message string `json:"message"`
	SentAt  int64  `json:"sent_at"`
}

// target checks that an action has a login and a chat.
func (h *Helper) target(ctx context.Context, chatID string) (*roomRow, *bridgev2.UserLogin, *bridgev2.Portal, error) {
	login := h.login()
	if login == nil {
		return nil, nil, nil, errNoLogin
	} else if h.signedOut() {
		return nil, nil, nil, errExpired
	}
	room, err := h.store.room(ctx, id.RoomID(chatID))
	if err != nil {
		return nil, nil, nil, err
	} else if room == nil || room.Hidden || room.Deleted {
		return nil, nil, nil, errNoChat
	}
	portal, err := h.bridge.GetPortalByMXID(ctx, room.ID)
	if err != nil {
		return nil, nil, nil, err
	} else if portal == nil {
		return nil, nil, nil, errNoChat
	}
	return room, login, portal, nil
}

// act hands an event to bridgev2 as if a Matrix client had sent it, and waits until the
// network took it.
func (h *Helper) act(ctx context.Context, evt *event.Event, timeout time.Duration) error {
	result := make(chan error, 1)
	h.sendLock.Lock()
	h.pending[evt.ID] = result
	h.sendLock.Unlock()
	defer func() {
		h.sendLock.Lock()
		delete(h.pending, evt.ID)
		h.sendLock.Unlock()
	}()
	h.bridge.QueueMatrixEvent(h.bridge.Log.WithContext(h.bridge.BackgroundCtx), evt)
	timer := time.NewTimer(timeout)
	defer timer.Stop()
	select {
	case err := <-result:
		return err
	case <-timer.C:
		return errSlow
	case <-ctx.Done():
		return errStopping
	}
}

func (h *Helper) newEvent(roomID id.RoomID, eventID id.EventID, evtType event.Type, parsed any) (*event.Event, error) {
	content, err := clientContent(evtType, parsed)
	if err != nil {
		return nil, err
	}
	return &event.Event{
		ID: eventID, RoomID: roomID, Sender: myUserID, Type: evtType, Timestamp: time.Now().UnixMilli(), Content: content,
	}, nil
}

// sendStatus hears how bridgev2 got on with one of our events.
func (h *Helper) sendStatus(ctx context.Context, ms *bridgev2.MessageStatus, eventID id.EventID) error {
	var result, err error
	switch ms.Status {
	case event.MessageStatusSuccess:
		err = h.sendDone(ctx, eventID)
	case event.MessageStatusRetriable, event.MessageStatusFail:
		result = *ms
		if ms.InternalError == nil {
			result = errors.New(ms.Message)
		}
		if ms.IsCertain {
			err = h.store.deleteOutgoing(ctx, eventID)
		}
	default:
		return nil
	}
	h.sendLock.Lock()
	waiting := h.pending[eventID]
	delete(h.pending, eventID)
	h.sendLock.Unlock()
	if waiting != nil {
		waiting <- result
	}
	return err
}

// sendDone turns a message of ours that the network took into an event for the app.
func (h *Helper) sendDone(ctx context.Context, eventID id.EventID) error {
	return h.store.txn(ctx, func(ctx context.Context) error {
		out, err := h.store.outgoing(ctx, eventID)
		if err != nil || out == nil {
			return err
		}
		if saved, err := h.bridge.DB.Message.GetPartByMXID(ctx, eventID); err != nil {
			return err
		} else if saved != nil && saved.Timestamp.Unix() > 0 {
			out.Message.SentAt = saved.Timestamp.UnixMilli()
		}
		room, err := h.store.room(ctx, out.Room)
		if err != nil {
			return err
		} else if room != nil {
			if err = h.advanceRead(ctx, room, out.Message.SentAt); err != nil {
				return err
			}
		}
		if err = h.deliver(ctx, out.Room, myUserID, out.Message); err != nil {
			return err
		}
		return h.store.deleteOutgoing(ctx, eventID)
	})
}

// recoverOutgoing finishes sends that a stopped helper left open: the network took them,
// but the app never heard.
func (h *Helper) recoverOutgoing(ctx context.Context) error {
	rows, err := h.store.allOutgoing(ctx)
	if err != nil {
		return err
	}
	for _, row := range rows {
		saved, err := h.bridge.DB.Message.GetPartByMXID(ctx, row.ID)
		if err != nil {
			return err
		} else if saved != nil {
			err = h.sendDone(ctx, row.ID)
		} else if time.Since(time.UnixMilli(row.TS)) > 24*time.Hour {
			err = h.store.deleteOutgoing(ctx, row.ID)
		}
		if err != nil {
			return err
		}
	}
	return nil
}

// sendContent sends one message and returns the id and time the app will see again in
// the message event.
func (h *Helper) sendContent(
	ctx context.Context, room *roomRow, content *event.MessageEventContent, replyTo string, timeout time.Duration,
) (*sent, error) {
	var quoted *quote
	if replyTo != "" {
		target, err := h.store.message(ctx, id.EventID(replyTo))
		if err != nil {
			return nil, err
		} else if target == nil || target.Room != room.ID {
			return nil, errNoMessage
		}
		if h.network.Capabilities.Replies {
			if quoted, err = h.quote(ctx, target.ID); err != nil {
				return nil, err
			}
			content.GetRelatesTo().SetReplyTo(target.ID)
			content.Mentions = &event.Mentions{}
		}
	}
	eventID := randomEventID("out")
	evt, err := h.newEvent(room.ID, eventID, event.EventMessage, content)
	if err != nil {
		return nil, err
	}
	sender, err := h.person(ctx, myUserID)
	if err != nil {
		return nil, err
	}
	msg := &message{ID: string(eventID), Sender: sender, SentAt: evt.Timestamp, Outbound: true, Read: true, ReplyTo: quoted}
	msg.Text, msg.Files = convertContent(content, false)
	if err = h.store.putOutgoing(ctx, eventID, room.ID, msg); err != nil {
		return nil, err
	}
	if err = h.act(ctx, evt, timeout); err != nil {
		return nil, err
	}
	result := &sent{Message: string(eventID), SentAt: evt.Timestamp}
	if row, err := h.store.message(ctx, eventID); err == nil && row != nil {
		result.SentAt = row.TS
	}
	return result, nil
}

func (h *Helper) sendText(ctx context.Context, chatID, text, replyTo string) (*sent, error) {
	if strings.TrimSpace(text) == "" {
		return nil, fault(codeBadRequest, "The message has no text.")
	}
	room, _, _, err := h.target(ctx, chatID)
	if err != nil {
		return nil, err
	}
	return h.sendContent(ctx, room, &event.MessageEventContent{MsgType: event.MsgText, Body: text}, replyTo, textTimeout)
}

func messageType(mimeType string) event.MessageType {
	switch kind, _, _ := strings.Cut(mimeType, "/"); kind {
	case "image":
		return event.MsgImage
	case "video":
		return event.MsgVideo
	case "audio":
		return event.MsgAudio
	}
	return event.MsgFile
}

func (h *Helper) sendFile(ctx context.Context, chatID, path, caption string) (*sent, error) {
	room, login, portal, err := h.target(ctx, chatID)
	if err != nil {
		return nil, err
	}
	info, err := os.Stat(path)
	if err != nil || !info.Mode().IsRegular() {
		return nil, fault(codeBadRequest, "The file can't be read.")
	}
	f, err := os.Open(path)
	if err != nil {
		return nil, fault(codeBadRequest, "The file can't be read.")
	}
	defer f.Close()
	name := filepath.Base(path)
	mimeType, _, _ := strings.Cut(mime.TypeByExtension(strings.ToLower(filepath.Ext(name))), ";")
	row, err := h.media.add(ctx, f, name, mimeType)
	if err != nil {
		return nil, err
	}
	if mimeType == "" {
		mimeType, _, _ = strings.Cut(row.Mime, ";")
	}
	content := &event.MessageEventContent{
		MsgType: messageType(mimeType), Body: name, FileName: name,
		URL:  id.ContentURIString(mxcPrefix + row.ID),
		Info: &event.FileInfo{MimeType: mimeType, Size: int(row.Size)},
	}
	if content.MsgType == event.MsgImage {
		if _, err = f.Seek(0, 0); err == nil {
			if cfg, _, err := image.DecodeConfig(f); err == nil {
				content.Info.Width, content.Info.Height = cfg.Width, cfg.Height
			}
		}
	}
	caps := login.Client.GetCapabilities(ctx, portal)
	if feat, ok := caps.File[content.MsgType]; !ok || feat.GetMimeSupport(mimeType).Reject() {
		// Networks that can't show a picture or a video often take it as a plain file.
		if feat, ok = caps.File[event.MsgFile]; ok && !feat.GetMimeSupport(mimeType).Reject() {
			content.MsgType = event.MsgFile
		}
	}
	separate := ""
	if caption = strings.TrimSpace(caption); caption != "" {
		if feat, ok := caps.File[content.MsgType]; ok && feat.Caption.Reject() {
			separate = caption
		} else {
			content.Body = caption
		}
	}
	result, err := h.sendContent(ctx, room, content, "", fileTimeout)
	if err != nil || separate == "" {
		return result, err
	}
	if _, err = h.sendContent(ctx, room, &event.MessageEventContent{MsgType: event.MsgText, Body: separate}, "", textTimeout); err != nil {
		return nil, err
	}
	return result, nil
}

func (h *Helper) react(ctx context.Context, chatID, messageID, emoji string) error {
	room, _, _, err := h.target(ctx, chatID)
	if err != nil {
		return err
	}
	target, err := h.store.message(ctx, id.EventID(messageID))
	if err != nil {
		return err
	} else if target == nil || target.Room != room.ID {
		return errNoMessage
	}
	if !h.network.Capabilities.Reactions {
		return fault(codeUnsupported, "This chat network has no reactions.")
	}
	if emoji != "" {
		content := &event.ReactionEventContent{RelatesTo: *(&event.RelatesTo{}).SetAnnotation(target.ID, emoji)}
		evt, err := h.newEvent(room.ID, randomEventID("react"), event.EventReaction, content)
		if err != nil {
			return err
		}
		if err = h.act(ctx, evt, textTimeout); err != nil {
			return err
		}
		return h.store.txn(ctx, func(ctx context.Context) error {
			return h.applyReaction(ctx, room, evt.ID, myUserID, target.ID, reactionText(content, nil))
		})
	}
	rows, err := h.store.reactions(ctx, target.ID)
	if err != nil {
		return err
	}
	for _, row := range rows {
		if row.Sender != myUserID {
			continue
		}
		evt, err := h.newEvent(room.ID, randomEventID("unreact"), event.EventRedaction, &event.RedactionEventContent{Redacts: row.ID})
		if err != nil {
			return err
		}
		evt.Redacts = row.ID
		if err = h.act(ctx, evt, textTimeout); err != nil && !errors.Is(err, bridgev2.ErrTargetMessageNotFound) {
			return err
		}
		err = h.store.txn(ctx, func(ctx context.Context) error { return h.applyRedaction(ctx, room, row.ID) })
		if err != nil {
			return err
		}
	}
	return nil
}

// markRead asks the connector directly, because bridgev2 hides errors of receipts.
func (h *Helper) markRead(ctx context.Context, chatID, messageID string) error {
	room, login, portal, err := h.target(ctx, chatID)
	if err != nil {
		return err
	}
	msg, err := h.store.message(ctx, id.EventID(messageID))
	if err != nil {
		return err
	} else if msg == nil || msg.Room != room.ID {
		return errNoMessage
	}
	client, ok := login.Client.(bridgev2.ReadReceiptHandlingNetworkAPI)
	if !ok {
		return fault(codeUnsupported, "This chat network has no read receipts.")
	} else if !login.Client.IsLoggedIn() {
		return errOffline
	}
	receipt := &bridgev2.MatrixReadReceipt{
		Portal: portal, EventID: msg.ID, ReadUpTo: time.UnixMilli(msg.TS), Receipt: event.ReadReceipt{Timestamp: time.Now()},
	}
	if receipt.ExactMessage, err = h.bridge.DB.Message.GetPartByMXID(ctx, msg.ID); err != nil {
		return err
	} else if receipt.ExactMessage != nil {
		receipt.ReadUpTo = receipt.ExactMessage.Timestamp
	}
	if up, err := h.bridge.DB.UserPortal.Get(ctx, login.UserLogin, portal.PortalKey); err != nil {
		return err
	} else if up != nil {
		receipt.LastRead = up.LastRead
	}
	ctx, cancel := context.WithTimeout(login.Log.WithContext(ctx), 30*time.Second)
	defer cancel()
	if err = client.HandleMatrixReadReceipt(ctx, receipt); err != nil {
		return err
	}
	if err = h.bridge.DB.UserPortal.UpdateLastRead(ctx, login.UserLogin, portal.PortalKey, receipt.ReadUpTo); err != nil {
		return err
	}
	portal.Internal().StartDisappearingAfterRead(ctx, login, receipt.ReadUpTo, receipt.Receipt.Timestamp, true)
	return h.store.txn(ctx, func(ctx context.Context) error { return h.advanceRead(ctx, room, msg.TS) })
}

// maxBackfill is the largest page of older messages.
const maxBackfill = 200

func (h *Helper) backfill(ctx context.Context, chatID string, limit int) (int, error) {
	room, login, portal, err := h.target(ctx, chatID)
	if err != nil {
		return 0, err
	}
	if _, ok := login.Client.(bridgev2.BackfillingNetworkAPI); !ok {
		return 0, nil
	} else if !login.Client.IsLoggedIn() {
		return 0, errOffline
	}
	if limit <= 0 {
		limit = initialMessages
	}
	h.backfillLock.Lock()
	defer h.backfillLock.Unlock()
	task, err := h.bridge.DB.BackfillTask.GetNextForPortal(ctx, portal.PortalKey, false)
	if err != nil || task == nil {
		// No task means that the start of the chat is here already.
		return 0, err
	}
	h.bridge.Config.Backfill.Queue.BatchSize = min(limit, maxBackfill)
	h.countLock.Lock()
	h.backfillCount[room.ID] = 0
	h.countLock.Unlock()
	takeCount := func() int {
		h.countLock.Lock()
		defer h.countLock.Unlock()
		count := h.backfillCount[room.ID]
		delete(h.backfillCount, room.ID)
		return count
	}
	ctx, cancel := context.WithTimeout(ctx, 45*time.Second)
	defer cancel()
	done := make(chan error, 1)
	h.bridge.WakeupBackfillQueue(&bridgev2.ManualBackfill{
		Source: login, Portal: portal, RequestCtx: ctx,
		DoneCallback: func(err error) {
			select {
			case done <- err:
			default:
			}
		},
	})
	select {
	case err = <-done:
		if count := takeCount(); count > 0 || err == nil {
			return count, nil
		}
		return 0, err
	case <-ctx.Done():
		// The network asked somebody else, for example my phone. What comes later still
		// arrives as events.
		return takeCount(), nil
	}
}

func (h *Helper) countBackfill(roomID id.RoomID, count int) {
	h.countLock.Lock()
	defer h.countLock.Unlock()
	if _, ok := h.backfillCount[roomID]; ok {
		h.backfillCount[roomID] += count
	}
}
