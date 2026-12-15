package helper

import (
	"bufio"
	"bytes"
	"context"
	"encoding/json"
	"fmt"
	"io"
	"os"
	"path/filepath"
	"slices"
	"strings"
	"sync"
	"testing"
	"time"

	"github.com/rs/zerolog"

	"maunium.net/go/mautrix/bridgev2"
	"maunium.net/go/mautrix/bridgev2/database"
	"maunium.net/go/mautrix/bridgev2/networkid"
	"maunium.net/go/mautrix/bridgev2/simplevent"
	"maunium.net/go/mautrix/bridgev2/status"
	"maunium.net/go/mautrix/event"
)

type object = map[string]any

// app plays the part of Birdsong at the other end of the pipes.
type app struct {
	t      *testing.T
	net    *fakeNet
	helper *Helper
	stdin  io.WriteCloser
	done   chan struct{}

	lock    sync.Mutex
	changed *sync.Cond
	lines   []object
	read    int
	nextID  int
	logs    *safeBuffer
}

type safeBuffer struct {
	lock sync.Mutex
	buf  bytes.Buffer
}

func (b *safeBuffer) Write(p []byte) (int, error) {
	b.lock.Lock()
	defer b.lock.Unlock()
	return b.buf.Write(p)
}
func (b *safeBuffer) String() string {
	b.lock.Lock()
	defer b.lock.Unlock()
	return b.buf.String()
}

func run(t *testing.T, dir string, net *fakeNet) *app {
	t.Helper()
	a := &app{t: t, net: net, done: make(chan struct{}), logs: &safeBuffer{}}
	a.changed = sync.NewCond(&a.lock)
	in, stdin := io.Pipe()
	stdout, out := io.Pipe()
	a.stdin = stdin
	network := &Network{
		ID: "fake", Name: "Fake", New: func() bridgev2.NetworkConnector { return net }, Config: "color: blue",
		Capabilities: Capabilities{Replies: true, Reactions: true, Files: true, ReadReceipts: true},
		GroupKind: func(_ context.Context, portal *bridgev2.Portal) string {
			if portal.ID == "news" {
				return "channel"
			}
			return "group"
		},
	}
	h, err := New(network, dir, out, NewLog(a.logs, zerolog.DebugLevel))
	if err != nil {
		t.Fatal(err)
	}
	a.helper = h
	go func() {
		scanner := bufio.NewScanner(stdout)
		scanner.Buffer(nil, maxLine)
		for scanner.Scan() {
			var line object
			if err := json.Unmarshal(scanner.Bytes(), &line); err != nil {
				t.Errorf("stdout has a line that is not JSON: %q", scanner.Text())
				continue
			}
			a.lock.Lock()
			a.lines = append(a.lines, line)
			a.changed.Broadcast()
			a.lock.Unlock()
		}
	}()
	go func() {
		h.Serve(in)
		h.Stop()
		_ = out.Close()
		close(a.done)
	}()
	t.Cleanup(a.close)
	return a
}

// close ends the helper the way the app does: it closes stdin.
func (a *app) close() {
	_ = a.stdin.Close()
	select {
	case <-a.done:
	case <-time.After(10 * time.Second):
		a.t.Error("the helper did not stop after stdin closed")
	}
}

func (a *app) post(method string, params object) int {
	a.t.Helper()
	a.lock.Lock()
	a.nextID++
	id := a.nextID
	a.lock.Unlock()
	raw, _ := json.Marshal(object{"id": id, "method": method, "params": params})
	if _, err := a.stdin.Write(append(raw, '\n')); err != nil {
		a.t.Fatal(err)
	}
	return id
}

func (a *app) find(what string, match func(object) bool) object {
	a.t.Helper()
	timeout := time.AfterFunc(8*time.Second, func() { a.changed.Broadcast() })
	defer timeout.Stop()
	deadline := time.Now().Add(8 * time.Second)
	a.lock.Lock()
	defer a.lock.Unlock()
	for {
		for _, line := range a.lines {
			if match(line) {
				return line
			}
		}
		if time.Now().After(deadline) {
			raw, _ := json.MarshalIndent(a.lines, "", " ")
			a.t.Fatalf("no %s in %s\nlogs: %s", what, raw, a.logs.String())
		}
		a.changed.Wait()
	}
}

func (a *app) answer(id int) (object, object) {
	a.t.Helper()
	line := a.find(fmt.Sprintf("answer %d", id), func(line object) bool { return line["id"] == float64(id) })
	result, _ := line["result"].(object)
	fault, _ := line["error"].(object)
	return result, fault
}

func (a *app) call(method string, params object) object {
	a.t.Helper()
	result, fault := a.answer(a.post(method, params))
	if fault != nil {
		a.t.Fatalf("%s failed: %v\nlogs: %s", method, fault, a.logs.String())
	}
	return result
}

func (a *app) fails(method string, params object, code string) {
	a.t.Helper()
	_, fault := a.answer(a.post(method, params))
	if fault == nil || fault["code"] != code || fault["message"] == "" {
		a.t.Fatalf("%s: want error %s, got %v", method, code, fault)
	}
}

func (a *app) event(kind string, match func(object) bool) object {
	a.t.Helper()
	return a.find(kind+" event", func(line object) bool { return line["event"] == kind && (match == nil || match(line)) })
}

func (a *app) events(kind string) (out []object) {
	a.lock.Lock()
	defer a.lock.Unlock()
	for _, line := range a.lines {
		if line["event"] == kind {
			out = append(out, line)
		}
	}
	return out
}

func inner(line object, name string) object { v, _ := line[name].(object); return v }

func (a *app) message(text string) object {
	a.t.Helper()
	return a.event("message", func(line object) bool { return inner(line, "message")["text"] == text })
}

func (a *app) signIn() {
	a.t.Helper()
	a.call("login_start", object{"flow": "password"})
	step := a.call("login_input", object{"fields": object{"phone": "+1 555-1234"}})
	if step["step"] != "done" {
		a.t.Fatalf("not signed in: %v", step)
	}
	<-a.net.onLine
}

func signedIn(t *testing.T) *app {
	t.Helper()
	a := run(t, t.TempDir(), newFakeNet())
	a.signIn()
	a.call("start", nil)
	a.event("state", func(line object) bool { return line["state"] == "live" })
	return a
}

var longAgo = time.Now().Add(-48 * time.Hour).Truncate(time.Millisecond)

func TestHello(t *testing.T) {
	a := run(t, t.TempDir(), newFakeNet())
	hello := a.call("hello", object{"version": 1})
	if hello["version"] != 1.0 || hello["network"] != "fake" || len(hello["logins"].([]any)) != 0 || inner(hello, "capabilities")["replies"] != true {
		t.Fatalf("hello: %v", hello)
	}
	if a.net.config.Color != "blue" || a.net.config.Greeting != "hi" {
		t.Fatalf("config: %+v", a.net.config)
	}
	a.fails("hello", object{"version": 2}, "bad_request")
	a.fails("nonsense", nil, "unsupported")
	a.fails("send", object{"chat": "x", "text": "hi"}, "not_logged_in")
	a.fails("logout", nil, "not_logged_in")
	if _, err := a.stdin.Write([]byte("not json\n")); err != nil {
		t.Fatal(err)
	}
	a.find("error without id", func(line object) bool { return line["id"] == nil && inner(line, "error")["code"] == "bad_request" })
	a.call("start", nil)
	a.event("state", func(line object) bool { return line["state"] == "logged_out" })
}

func TestLoginQR(t *testing.T) {
	a := run(t, t.TempDir(), newFakeNet())
	flows := a.call("login_flows", nil)["flows"].([]any)
	if len(flows) != 4 || flows[0].(object)["id"] != "qr" || flows[0].(object)["name"] != "Use qr" {
		t.Fatalf("flows: %v", flows)
	}
	a.fails("login_wait", nil, "bad_request")
	a.fails("login_start", object{"flow": "hidden"}, "bad_request")
	step := a.call("login_start", object{"flow": "qr"})
	if step["step"] != "qr" || step["data"] != "code-1" || step["instructions"] != "Scan this" {
		t.Fatalf("first step: %v", step)
	}
	a.fails("login_input", object{"fields": object{}}, "bad_request")
	for i, want := range []object{{"step": "qr", "data": "code-2"}, {"step": "code", "data": "🐦"}, {"step": "pending", "data": nil}} {
		step = a.call("login_wait", nil)
		if step["step"] != want["step"] || step["data"] != want["data"] {
			t.Fatalf("step %d: %v", i, step)
		}
	}
	step = a.call("login_wait", nil)
	if step["step"] != "done" || inner(step, "login")["id"] != "alice" || inner(step, "login")["name"] != "+1 555 alice" {
		t.Fatalf("last step: %v", step)
	}
	if step = a.call("login_wait", nil); step["step"] != "done" {
		t.Fatalf("asking again: %v", step)
	}
	logins := a.call("hello", object{"version": 1})["logins"].([]any)
	if len(logins) != 1 || logins[0].(object)["id"] != "alice" {
		t.Fatalf("logins: %v", logins)
	}
}

func TestLoginInput(t *testing.T) {
	a := run(t, t.TempDir(), newFakeNet())
	step := a.call("login_start", object{"flow": "password"})
	fields := step["fields"].([]any)
	phone, kind := fields[0].(object), fields[1].(object)
	if step["step"] != "input" || phone["kind"] != "phone_number" || phone["name"] != "Phone" || kind["kind"] != "select" || kind["optional"] != true ||
		kind["options"].([]any)[1].(object)["value"] != "b" {
		t.Fatalf("step: %v", step)
	}
	a.fails("login_input", object{"fields": object{"phone": "five"}}, "bad_request")
	// The same login goes on after a typing mistake, but not after the network says no.
	a.fails("login_input", object{"fields": object{"phone": "+15550000"}}, "rejected")
	a.fails("login_input", object{"fields": object{"phone": "+15551234"}}, "bad_request")
	a.signIn()
}

func TestLoginCookies(t *testing.T) {
	a := run(t, t.TempDir(), newFakeNet())
	step := a.call("login_start", object{"flow": "web"})
	cookies := inner(step, "cookies")
	field := cookies["fields"].([]any)[0].(object)
	if step["step"] != "browser" || cookies["url"] != "https://example.com" || cookies["user_agent"] != "ua" ||
		cookies["wait_for_url_pattern"] == nil || field["required"] != true || field["sources"].([]any)[0].(object)["cookie_domain"] != "example.com" {
		t.Fatalf("step: %v", step)
	}
	a.fails("login_cookies", object{"fields": object{}}, "bad_request")
	a.fails("login_cookies", object{"fields": object{"session": "bad"}}, "login_expired")
	a.call("login_start", object{"flow": "web"})
	if step = a.call("login_cookies", object{"fields": object{"session": "good"}}); inner(step, "login")["id"] != "bob" {
		t.Fatalf("step: %v", step)
	}
	if strings.Contains(a.logs.String(), "good") {
		t.Fatal("a cookie is in the log")
	}
}

func TestLoginCancel(t *testing.T) {
	a := run(t, t.TempDir(), newFakeNet())
	a.fails("login_start", object{"flow": "passkey"}, "unsupported")
	a.call("login_start", object{"flow": "password"})
	id := a.post("login_input", object{"fields": object{"phone": "+15550001"}})
	time.Sleep(50 * time.Millisecond)
	a.call("login_cancel", nil)
	if _, fault := a.answer(id); fault["code"] != "login_expired" {
		t.Fatalf("cancelled step: %v", fault)
	}
	a.net.lock.Lock()
	defer a.net.lock.Unlock()
	if a.net.cancelled != 2 {
		t.Fatalf("cancelled %d processes", a.net.cancelled)
	}
}

func TestReplacedLogin(t *testing.T) {
	a := signedIn(t)
	a.call("login_start", object{"flow": "web"})
	a.call("login_cookies", object{"fields": object{"session": "good"}})
	logins := a.call("hello", object{"version": 1})["logins"].([]any)
	if len(logins) != 1 || logins[0].(object)["id"] != "bob" {
		t.Fatalf("logins: %v", logins)
	}
	time.Sleep(100 * time.Millisecond)
	for _, state := range a.events("state") {
		if state["state"] == "logged_out" {
			t.Fatal("the old login's end looks like a sign-out")
		}
	}
}

func TestIncoming(t *testing.T) {
	a := signedIn(t)
	a.net.history["carol"] = []*bridgev2.BackfillMessage{
		oldMessage("h1", "carol", "first", longAgo),
		oldMessage("h2", "alice", "second", longAgo.Add(time.Second)),
		oldMessage("h3", "carol", "third", longAgo.Add(2*time.Second)),
	}
	now := time.Now()
	a.net.text("carol", "carol", "m1", "hello", now)

	first := a.message("first")
	msg := inner(first, "message")
	if msg["backfill"] != true || msg["read"] != true || msg["outbound"] != false || msg["sent_at"] != float64(longAgo.UnixMilli()) {
		t.Fatalf("history: %v", msg)
	}
	if mine := inner(a.message("second"), "message"); mine["outbound"] != true || inner(mine, "sender")["me"] != true || inner(mine, "sender")["id"] != "me" {
		t.Fatalf("my old message: %v", mine)
	}
	if third := inner(a.message("third"), "message"); third["read"] != false {
		t.Fatalf("unread history: %v", third)
	}
	hello := a.message("hello")
	msg, c := inner(hello, "message"), inner(hello, "chat")
	if msg["backfill"] != false || msg["read"] != false || inner(msg, "sender")["id"] != "carol" || inner(msg, "sender")["name"] != "Ms carol" {
		t.Fatalf("message: %v", msg)
	}
	if c["kind"] != "dm" || c["title"] != "Ms carol" || len(c["people"].([]any)) != 2 || c["muted"] != false || c["archived"] != false {
		t.Fatalf("chat: %v", c)
	}
	avatar, _ := c["avatar"].(string)
	path := a.call("fetch_media", object{"media": avatar})["path"].(string)
	if raw, err := os.ReadFile(path); err != nil || string(raw) != "picture of Ms carol" {
		t.Fatalf("avatar: %q %v", raw, err)
	}

	// An edit, a reply, formatting and a deletion.
	target := msg["id"]
	a.net.queue(&simplevent.Message[string]{
		EventMeta: meta(bridgev2.RemoteEventEdit, "carol", "carol", now.Add(time.Second)), ID: "e1", TargetMessage: "m1", Data: "hello there",
		ConvertEditFunc: func(_ context.Context, _ *bridgev2.Portal, _ bridgev2.MatrixAPI, existing []*database.Message, text string) (*bridgev2.ConvertedEdit, error) {
			return &bridgev2.ConvertedEdit{ModifiedParts: []*bridgev2.ConvertedEditPart{textPart(text).ToEditPart(existing[0])}}, nil
		},
	})
	if edit := a.event("edit", nil); edit["message"] != target || edit["text"] != "hello there" || edit["chat"] != c["id"] {
		t.Fatalf("edit: %v", edit)
	}
	a.net.receive("carol", "carol", "m2", now.Add(2*time.Second), &bridgev2.ConvertedMessage{
		ReplyTo: &networkid.MessageOptionalPartID{MessageID: "m1"},
		Parts: []*bridgev2.ConvertedMessagePart{{Type: event.EventMessage, Content: &event.MessageEventContent{
			MsgType: event.MsgText, Body: "x", Format: event.FormatHTML,
			FormattedBody: `<p><b>Hi</b> <a href="https://matrix.to/#/` + string(ghostUserID("carol")) + `">Carol</a>, see <a href="https://example.com/a">this</a></p>`,
		}}},
	})
	reply := inner(a.message("Hi @Carol, see this (https://example.com/a)"), "message")
	if q := inner(reply, "reply_to"); q["message"] != target || q["text"] != "hello there" || q["sender_name"] != "Ms carol" {
		t.Fatalf("reply: %v", reply)
	}
	a.net.queue(&simplevent.MessageRemove{EventMeta: meta(bridgev2.RemoteEventMessageRemove, "carol", "carol", now), TargetMessage: "m1"})
	if gone := a.event("delete", nil); gone["message"] != target {
		t.Fatalf("delete: %v", gone)
	}
}

func TestIncomingReactionsAndReads(t *testing.T) {
	a := signedIn(t)
	now := time.Now()
	a.net.text("carol", "carol", "m1", "hello", now)
	msg := inner(a.message("hello"), "message")
	react := func(kind bridgev2.RemoteEventType, from, emoji string) {
		a.net.queue(&simplevent.Reaction{EventMeta: meta(kind, "carol", from, now), TargetMessage: "m1", Emoji: emoji})
	}
	emoji := func(want ...any) {
		t.Helper()
		a.event("reactions", func(line object) bool {
			return line["message"] == msg["id"] && slices.Equal(line["emoji"].([]any), want)
		})
	}
	react(bridgev2.RemoteEventReaction, "carol", "👍")
	emoji("👍")
	react(bridgev2.RemoteEventReaction, "alice", "👍")
	emoji("👍", "👍")
	react(bridgev2.RemoteEventReactionRemove, "carol", "👍")
	react(bridgev2.RemoteEventReactionRemove, "alice", "👍")
	emoji()

	a.net.queue(&simplevent.Receipt{EventMeta: meta(bridgev2.RemoteEventReadReceipt, "carol", "alice", now), LastTarget: "m1"})
	if read := a.event("read", nil); read["message"] != msg["id"] {
		t.Fatalf("read: %v", read)
	}
}

func TestGroup(t *testing.T) {
	a := signedIn(t)
	a.net.text("group", "carol", "g1", "one", time.Now())
	c := inner(a.message("one"), "chat")
	if c["kind"] != "group" || c["title"] != "The group" || len(c["people"].([]any)) != 3 {
		t.Fatalf("group: %v", c)
	}
	a.net.text("news", "carol", "n1", "two", time.Now())
	if c = inner(a.message("two"), "chat"); c["kind"] != "channel" {
		t.Fatalf("channel: %v", c)
	}
	name, muted := "Better name", event.MutedForever
	tag := event.RoomTagLowPriority
	a.net.queue(&simplevent.ChatInfoChange{
		EventMeta: meta(bridgev2.RemoteEventChatInfoChange, "group", "carol", time.Now()),
		ChatInfoChange: &bridgev2.ChatInfoChange{
			ChatInfo: &bridgev2.ChatInfo{Name: &name},
			MemberChanges: &bridgev2.ChatMemberList{MemberMap: bridgev2.ChatMemberMap{
				"dave": {EventSender: sender("dave"), Membership: event.MembershipLeave},
			}},
		},
	})
	a.event("chat", func(line object) bool {
		c := inner(line, "chat")
		return c["title"] == name && len(c["people"].([]any)) == 2
	})
	unmuted, none := bridgev2.Unmuted, event.RoomTag("")
	for _, local := range []*bridgev2.UserLocalPortalInfo{{MutedUntil: &unmuted, Tag: &none}, {MutedUntil: &muted, Tag: &tag}} {
		a.net.queue(&simplevent.ChatInfoChange{
			EventMeta:      meta(bridgev2.RemoteEventChatInfoChange, "group", "alice", time.Now()),
			ChatInfoChange: &bridgev2.ChatInfoChange{ChatInfo: &bridgev2.ChatInfo{UserLocal: local}},
		})
	}
	a.event("chat", func(line object) bool {
		c := inner(line, "chat")
		return c["title"] == name && c["muted"] == true && c["archived"] == true
	})
}

func TestSend(t *testing.T) {
	a := signedIn(t)
	now := time.Now()
	a.net.text("carol", "carol", "m1", "hello", now)
	in := a.message("hello")
	chatID, target := inner(in, "chat")["id"], inner(in, "message")["id"]

	sent := a.call("send", object{"chat": chatID, "text": "hi back", "reply_to": target})
	out := inner(a.message("hi back"), "message")
	if out["id"] != sent["message"] || out["sent_at"] != sent["sent_at"] || out["outbound"] != true || inner(out, "reply_to")["message"] != target {
		t.Fatalf("sent %v, event %v", sent, out)
	}
	if !slices.Equal(a.net.replies, []networkid.MessageID{"m1"}) {
		t.Fatalf("replies: %v", a.net.replies)
	}
	// Their receipts for it.
	dm := meta(bridgev2.RemoteEventDeliveryReceipt, "carol", "carol", now)
	a.net.queue(&simplevent.Receipt{EventMeta: dm, Targets: []networkid.MessageID{"sent-1"}})
	a.event("receipt", func(line object) bool {
		return line["message"] == sent["message"] && line["delivered_at"] != 0.0 && line["read_at"] == 0.0
	})
	a.net.queue(&simplevent.Receipt{EventMeta: meta(bridgev2.RemoteEventReadReceipt, "carol", "carol", now), LastTarget: "sent-1"})
	a.event("receipt", func(line object) bool {
		return line["message"] == sent["message"] && line["read_at"] == float64(now.UnixMilli())
	})

	// Order within a chat.
	ids := make([]int, 20)
	for i := range ids {
		ids[i] = a.post("send", object{"chat": chatID, "text": fmt.Sprintf("n%d", i)})
	}
	for _, id := range ids {
		if _, fault := a.answer(id); fault != nil {
			t.Fatal(fault)
		}
	}
	a.net.lock.Lock()
	for i, text := range a.net.sends[1:] {
		if text != fmt.Sprintf("n%d", i) {
			t.Fatalf("out of order: %v", a.net.sends)
		}
	}
	a.net.sendErr = bridgev2.WrapErrorInStatus(fmt.Errorf("you are blocked")).WithErrorAsMessage().WithIsCertain(true)
	a.net.lock.Unlock()
	a.fails("send", object{"chat": chatID, "text": "nope"}, "rejected")
	a.fails("send", object{"chat": "!other", "text": "nope"}, "not_found")
	a.fails("send", object{"chat": chatID, "text": " "}, "bad_request")
	a.fails("send", object{"chat": chatID, "text": "x", "reply_to": "$no"}, "not_found")
}

func TestSendFile(t *testing.T) {
	a := signedIn(t)
	a.net.text("carol", "carol", "m1", "hello", time.Now())
	chatID := inner(a.message("hello"), "chat")["id"]
	path := filepath.Join(t.TempDir(), "note.png")
	if err := os.WriteFile(path, []byte("not really a picture"), 0o644); err != nil {
		t.Fatal(err)
	}
	sent := a.call("send_file", object{"chat": chatID, "path": path, "caption": "look"})
	msg := inner(a.message("look"), "message")
	f := msg["files"].([]any)[0].(object)
	if msg["id"] != sent["message"] || f["name"] != "note.png" || f["mime"] != "image/png" || f["size"] != 20.0 {
		t.Fatalf("file message: %v", msg)
	}
	if len(a.net.files) != 1 || string(a.net.files[0]) != "not really a picture" {
		t.Fatalf("the network got %q", a.net.files)
	}
	stored := a.call("fetch_media", object{"media": f["media"]})["path"].(string)
	if raw, err := os.ReadFile(stored); err != nil || string(raw) != "not really a picture" {
		t.Fatalf("stored file: %q %v", raw, err)
	}
	a.fails("send_file", object{"chat": chatID, "path": "/nowhere"}, "bad_request")
}

func TestReactAndMarkRead(t *testing.T) {
	a := signedIn(t)
	a.net.text("carol", "carol", "m1", "hello", time.Now())
	in := a.message("hello")
	params := func(emoji string) object {
		return object{"chat": inner(in, "chat")["id"], "message": inner(in, "message")["id"], "emoji": emoji}
	}
	a.net.maxReactions = 1
	a.call("react", params("👍"))
	a.event("reactions", func(line object) bool { return slices.Equal(line["emoji"].([]any), []any{"👍"}) })
	a.call("react", params("❤️"))
	a.event("reactions", func(line object) bool { return slices.Equal(line["emoji"].([]any), []any{"❤️"}) })
	a.call("react", params(""))
	a.event("reactions", func(line object) bool { return line["seq"].(float64) > 3 && len(line["emoji"].([]any)) == 0 })
	a.net.lock.Lock()
	got := strings.Join(a.net.reactions, " ")
	a.net.lock.Unlock()
	if !strings.HasPrefix(got, "+👍") || strings.Count(got, "+") != 2 || strings.Count(got, "-") != 1 {
		t.Fatalf("the network got %q", got)
	}
	a.fails("react", object{"chat": inner(in, "chat")["id"], "message": "$no", "emoji": "👍"}, "not_found")

	a.call("mark_read", params(""))
	if !slices.Equal(a.net.reads, []networkid.MessageID{"m1"}) {
		t.Fatalf("reads: %v", a.net.reads)
	}
	if len(a.events("read")) != 0 {
		t.Fatal("my own mark_read came back as an event")
	}
}

func TestMedia(t *testing.T) {
	a := signedIn(t)
	uri, err := a.helper.matrix.GenerateContentURI(context.Background(), networkid.MediaID("photo"))
	if err != nil {
		t.Fatal(err)
	}
	gone, _ := a.helper.matrix.GenerateContentURI(context.Background(), networkid.MediaID("gone"))
	part := func(id string, content *event.MessageEventContent) *bridgev2.ConvertedMessagePart {
		return &bridgev2.ConvertedMessagePart{ID: networkid.PartID(id), Type: event.EventMessage, Content: content}
	}
	a.net.receive("carol", "carol", "m1", time.Now(), &bridgev2.ConvertedMessage{Parts: []*bridgev2.ConvertedMessagePart{
		part("", &event.MessageEventContent{
			MsgType: event.MsgImage, Body: "caption", FileName: "cat.jpg", URL: uri, Info: &event.FileInfo{MimeType: "image/jpeg", Size: 10},
		}),
		part("2", &event.MessageEventContent{MsgType: event.MsgFile, Body: "x.pdf", URL: gone}),
	}})
	msg := inner(a.message("caption"), "message")
	f := msg["files"].([]any)[0].(object)
	if f["name"] != "cat.jpg" || f["mime"] != "image/jpeg" || f["size"] != 10.0 {
		t.Fatalf("file: %v", f)
	}
	if a.net.downloads != 0 {
		t.Fatal("the file was downloaded before anybody asked")
	}
	ids := []int{a.post("fetch_media", object{"media": f["media"]}), a.post("fetch_media", object{"media": f["media"]})}
	for _, id := range ids {
		result, fault := a.answer(id)
		if fault != nil {
			t.Fatal(fault)
		}
		path := result["path"].(string)
		info, err := os.Stat(path)
		if err != nil || info.Mode().Perm() != 0o600 || filepath.Dir(path) != filepath.Join(a.helper.dir, "media") {
			t.Fatalf("%s: %v %v", path, info, err)
		}
		if raw, _ := os.ReadFile(path); string(raw) != "content of photo" {
			t.Fatalf("content: %q", raw)
		}
	}
	a.call("fetch_media", object{"media": f["media"]})
	a.net.lock.Lock()
	downloads := a.net.downloads
	a.net.lock.Unlock()
	if downloads != 1 {
		t.Fatalf("%d downloads", downloads)
	}
	second := a.event("message", func(line object) bool {
		files := inner(line, "message")["files"].([]any)
		return len(files) == 1 && files[0].(object)["name"] == "x.pdf"
	})
	a.fails("fetch_media", object{"media": inner(second, "message")["files"].([]any)[0].(object)["media"]}, "not_found")
	a.fails("fetch_media", object{"media": "../../etc/passwd"}, "not_found")
}

func TestBackfill(t *testing.T) {
	a := signedIn(t)
	for i := range 120 {
		a.net.history["carol"] = append(a.net.history["carol"],
			oldMessage(fmt.Sprintf("h%d", i), "carol", fmt.Sprintf("old %d", i), longAgo.Add(time.Duration(i)*time.Second)))
	}
	a.net.text("carol", "carol", "m1", "hello", time.Now())
	chatID := inner(a.message("hello"), "chat")["id"]
	a.message("old 70")
	if got := len(a.events("message")); got != initialMessages+1 {
		t.Fatalf("%d messages after the first sync", got)
	}
	if count := a.call("backfill", object{"chat": chatID, "limit": 30})["count"]; count != 30.0 {
		t.Fatalf("count: %v", count)
	}
	if old := inner(a.message("old 40"), "message"); old["backfill"] != true || old["read"] != true {
		t.Fatalf("older message: %v", old)
	}
	if count := a.call("backfill", object{"chat": chatID, "limit": 100})["count"]; count != 40.0 {
		t.Fatalf("count of the rest: %v", count)
	}
	if count := a.call("backfill", object{"chat": chatID, "limit": 100})["count"]; count != 0.0 {
		t.Fatalf("count at the end: %v", count)
	}
}

func TestResendUntilAck(t *testing.T) {
	dir := t.TempDir()
	a := run(t, dir, newFakeNet())
	a.signIn()
	a.call("start", nil)
	a.net.text("carol", "carol", "m1", "one", time.Now())
	first := a.message("one")
	a.call("ack", object{"seq": first["seq"]})
	a.net.text("carol", "carol", "m2", "two", time.Now())
	second := a.message("two")
	// What the network hands over before the app asks for events is kept as well.
	a.close()

	b := run(t, dir, newFakeNet())
	if logins := b.call("hello", object{"version": 1})["logins"].([]any); len(logins) != 1 {
		t.Fatalf("logins after a restart: %v", logins)
	}
	time.Sleep(50 * time.Millisecond)
	if len(b.events("message")) != 0 {
		t.Fatal("events before start")
	}
	b.call("start", nil)
	again := b.message("two")
	if again["seq"] != second["seq"] || inner(again, "message")["id"] != inner(second, "message")["id"] || inner(again, "chat")["id"] != inner(second, "chat")["id"] {
		t.Fatalf("first %v, then %v", second, again)
	}
	<-b.net.onLine
	// The network repeats itself after a reconnect. The app hears it once.
	b.net.text("carol", "carol", "m2", "two", time.Now())
	b.net.text("carol", "carol", "m3", "three", time.Now())
	third := b.message("three")
	if third["seq"].(float64) <= second["seq"].(float64) {
		t.Fatalf("seq went back: %v", third)
	}
	for _, line := range b.events("message") {
		if inner(line, "message")["text"] == "one" {
			t.Fatal("an acked event came again")
		}
	}
	if got := len(b.events("message")); got != 2 {
		t.Fatalf("%d messages", got)
	}
	b.call("ack", object{"seq": third["seq"]})
	b.close()

	c := run(t, dir, newFakeNet())
	c.call("start", nil)
	<-c.net.onLine
	time.Sleep(chatDelay + 200*time.Millisecond)
	if left := c.events("message"); len(left) != 0 {
		t.Fatalf("events after the last ack: %v", left)
	}
}

// TestRecoverOutgoing covers a helper that stopped between the network's yes and the event.
func TestRecoverOutgoing(t *testing.T) {
	dir := t.TempDir()
	a := run(t, dir, newFakeNet())
	a.signIn()
	a.call("start", nil)
	a.net.text("carol", "carol", "m1", "hello", time.Now())
	in := a.message("hello")
	a.call("send", object{"chat": inner(in, "chat")["id"], "text": "sent"})
	out := a.message("sent")
	a.call("ack", object{"seq": out["seq"]})
	msg := &message{ID: inner(out, "message")["id"].(string), SentAt: time.Now().UnixMilli(), Text: "sent", Outbound: true, Files: []file{}}
	row, err := a.helper.store.message(context.Background(), "")
	if row != nil || err != nil {
		t.Fatal(row, err)
	}
	if err := a.helper.store.putOutgoing(context.Background(), "x", "y", msg); err != nil {
		t.Fatal(err)
	}
	if _, err := a.helper.store.db.Exec(context.Background(), `UPDATE bs_outgoing SET id=$1, room=$2`, msg.ID, inner(in, "chat")["id"]); err != nil {
		t.Fatal(err)
	}
	a.close()
	b := run(t, dir, newFakeNet())
	b.call("start", nil)
	if again := inner(b.message("sent"), "message"); again["id"] != msg.ID || again["outbound"] != true {
		t.Fatalf("recovered: %v", again)
	}
}

func TestArtifactsStayInside(t *testing.T) {
	a := signedIn(t)
	a.net.queue(&simplevent.Message[string]{
		EventMeta: meta(bridgev2.RemoteEventMessage, "carol", "carol", time.Now()), ID: "bad",
		ConvertMessageFunc: func(context.Context, *bridgev2.Portal, bridgev2.MatrixAPI, string) (*bridgev2.ConvertedMessage, error) {
			return nil, fmt.Errorf("can't convert")
		},
	})
	// bridgev2 reads the new chat's id without a lock if the next event comes at once.
	a.event("chat", nil)
	a.net.text("carol", "carol", "m1", "hello", time.Now())
	a.message("hello")
	if got := a.events("message"); len(got) != 1 {
		t.Fatalf("messages: %v", got)
	}
	people := inner(a.message("hello"), "chat")["people"].([]any)
	for _, p := range people {
		if id := p.(object)["id"].(string); id != "me" && id != "carol" {
			t.Fatalf("people: %v", people)
		}
	}
	if len(a.events("chat")) > 1 {
		t.Fatalf("chats: %v", a.events("chat"))
	}
}

func TestLogout(t *testing.T) {
	dir := t.TempDir()
	a := run(t, dir, newFakeNet())
	a.signIn()
	a.close()
	b := run(t, dir, newFakeNet())
	b.call("logout", nil)
	if !b.net.loggedOut {
		t.Fatal("the network was not told")
	}
	if logins := b.call("hello", object{"version": 1})["logins"].([]any); len(logins) != 0 {
		t.Fatalf("logins: %v", logins)
	}
}

func TestStates(t *testing.T) {
	a := signedIn(t)
	a.net.client.login.BridgeState.Send(status.BridgeState{StateEvent: status.StateTransientDisconnect, Message: "No route"})
	if line := a.event("state", func(line object) bool { return line["state"] == "offline" }); line["detail"] != "No route" || line["seq"] != nil {
		t.Fatalf("state: %v", line)
	}
	a.net.client.login.BridgeState.Send(status.BridgeState{StateEvent: status.StateBadCredentials})
	a.event("state", func(line object) bool { return line["state"] == "logged_out" })
	a.fails("send", object{"chat": "!x", "text": "hi"}, "login_expired")
}

func TestPrivateFilesAndLog(t *testing.T) {
	a := signedIn(t)
	a.net.text("carol", "carol", "m1", "a secret sentence", time.Now())
	a.message("a secret sentence")
	err := filepath.Walk(a.helper.dir, func(path string, info os.FileInfo, err error) error {
		if err != nil {
			return err
		}
		want := os.FileMode(0o600)
		if info.IsDir() {
			want = 0o700
		}
		if info.Mode().Perm() != want {
			t.Errorf("%s has mode %o", path, info.Mode().Perm())
		}
		return nil
	})
	if err != nil {
		t.Fatal(err)
	}
	logs := a.logs.String()
	for _, word := range []string{"secret", "carol", "5551234", "555 alice"} {
		if strings.Contains(logs, word) {
			t.Errorf("the log has %q", word)
		}
	}
	if !strings.Contains(logs, "Bridge") && !strings.Contains(logs, "bridge") {
		t.Errorf("the log is empty: %q", logs)
	}
}

func TestOneHelperPerDirectory(t *testing.T) {
	dir := t.TempDir()
	run(t, dir, newFakeNet())
	if _, err := lockDir(dir, 50*time.Millisecond); err == nil {
		t.Fatal("two helpers in one directory")
	}
}

func TestUnavailable(t *testing.T) {
	var out safeBuffer
	h, err := New(&Network{ID: "x", Unavailable: "This build has no key."}, t.TempDir(), &out, zerolog.Nop())
	if err != nil {
		t.Fatal(err)
	}
	h.Serve(strings.NewReader(`{"id":1,"method":"hello","params":{"version":1}}` + "\n"))
	for range 100 {
		if strings.Contains(out.String(), "\n") {
			break
		}
		time.Sleep(10 * time.Millisecond)
	}
	h.Stop()
	if got := out.String(); !strings.Contains(got, `"unsupported"`) || !strings.Contains(got, "no key") {
		t.Fatalf("answer: %s", got)
	}
}
