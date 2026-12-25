package helper

import (
	"context"
	"errors"
	"fmt"
	"sync"
	"time"

	"go.mau.fi/util/configupgrade"
	"go.mau.fi/util/l10n"

	"maunium.net/go/mautrix/bridgev2"
	"maunium.net/go/mautrix/bridgev2/database"
	"maunium.net/go/mautrix/bridgev2/networkid"
	"maunium.net/go/mautrix/bridgev2/simplevent"
	"maunium.net/go/mautrix/bridgev2/status"
	"maunium.net/go/mautrix/event"
	"maunium.net/go/mautrix/mediaproxy"
)

// fakeNet is a chat network in memory.
type fakeNet struct {
	lock    sync.Mutex
	br      *bridgev2.Bridge
	config  struct{ Greeting, Color string }
	client  *fakeClient
	onLine  chan struct{}
	history map[networkid.PortalID][]*bridgev2.BackfillMessage

	sends        []string
	replies      []networkid.MessageID
	files        [][]byte
	reactions    []string
	reads        []networkid.MessageID
	sendErr      error
	hang         chan struct{}
	downloads    int
	cancelled    int
	loggedOut    bool
	maxReactions int
	nextID       int
}

func newFakeNet() *fakeNet {
	return &fakeNet{
		onLine:  make(chan struct{}, 10),
		history: make(map[networkid.PortalID][]*bridgev2.BackfillMessage),
	}
}

func (n *fakeNet) Init(br *bridgev2.Bridge)         { n.br = br }
func (n *fakeNet) Start(context.Context) error      { fmt.Println("noise on stdout"); return nil }
func (n *fakeNet) SetUseDirectMedia()               {}
func (n *fakeNet) GetBridgeInfoVersion() (int, int) { return 1, 1 }
func (n *fakeNet) GetName() bridgev2.BridgeName {
	return bridgev2.BridgeName{DisplayName: "Fake", NetworkID: "fake", BeeperBridgeType: "fake"}
}
func (n *fakeNet) GetDBMetaTypes() database.MetaTypes { return database.MetaTypes{} }
func (n *fakeNet) GetCapabilities() *bridgev2.NetworkGeneralCapabilities {
	return &bridgev2.NetworkGeneralCapabilities{}
}
func (n *fakeNet) GetConfig() (string, any, configupgrade.Upgrader) {
	return "greeting: hi\ncolor: red\n", &n.config, nil
}
func (n *fakeNet) LoadUserLogin(_ context.Context, login *bridgev2.UserLogin) error {
	n.client = &fakeClient{net: n, login: login}
	login.Client = n.client
	return nil
}
func (n *fakeNet) GetLoginFlows() []bridgev2.LoginFlow {
	flow := func(id string, caps ...bridgev2.ClientCapability) bridgev2.LoginFlow {
		return bridgev2.LoginFlow{
			ID: id, Name: l10n.Unlocalized("Use " + id), Description: l10n.Unlocalized("How " + id), RequiredClientCapabilities: caps,
		}
	}
	return []bridgev2.LoginFlow{flow("qr"), flow("password"), flow("web"), flow("passkey"), flow("hidden", bridgev2.ClientCapabilityWebAuthn)}
}
func (n *fakeNet) CreateLogin(_ context.Context, user *bridgev2.User, flow string) (bridgev2.LoginProcess, error) {
	return &fakeLogin{net: n, user: user, flow: flow, scans: make(chan string)}, nil
}

func (n *fakeNet) Download(_ context.Context, mediaID networkid.MediaID, _ map[string]string) (mediaproxy.GetMediaResponse, error) {
	n.lock.Lock()
	defer n.lock.Unlock()
	n.downloads++
	if string(mediaID) == "gone" {
		return nil, errMediaNotFound
	}
	return mediaproxy.GetMediaResponseRawData([]byte("content of " + string(mediaID))), nil
}

type fakeLogin struct {
	net   *fakeNet
	user  *bridgev2.User
	flow  string
	scans chan string
	step  int
}

func (l *fakeLogin) Cancel() {
	l.net.lock.Lock()
	defer l.net.lock.Unlock()
	l.net.cancelled++
}

func display(kind bridgev2.LoginDisplayType, data string) *bridgev2.LoginStep {
	return &bridgev2.LoginStep{
		Type: bridgev2.LoginStepTypeDisplayAndWait, StepID: "show", Instructions: l10n.Unlocalized("Scan this"),
		DisplayAndWaitParams: &bridgev2.LoginDisplayAndWaitParams{Type: kind, Data: data},
	}
}

func (l *fakeLogin) Start(context.Context) (*bridgev2.LoginStep, error) {
	switch l.flow {
	case "qr":
		return display(bridgev2.LoginDisplayTypeQR, "code-1"), nil
	case "web":
		return &bridgev2.LoginStep{
			Type: bridgev2.LoginStepTypeCookies, Instructions: l10n.Unlocalized("Sign in"),
			CookiesParams: &bridgev2.LoginCookiesParams{
				URL: "https://example.com", UserAgent: "ua", WaitForURLPattern: "^https://example.com/home",
				Fields: []bridgev2.LoginCookieField{{
					ID: "session", Required: true,
					Sources: []bridgev2.LoginCookieFieldSource{{Type: bridgev2.LoginCookieTypeCookie, Name: "sid", CookieDomain: "example.com"}},
				}},
			},
		}, nil
	case "passkey":
		return &bridgev2.LoginStep{Type: bridgev2.LoginStepTypeWebAuthn, WebAuthnParams: &bridgev2.LoginWebAuthnParams{}}, nil
	}
	return &bridgev2.LoginStep{
		Type: bridgev2.LoginStepTypeUserInput, Instructions: l10n.Unlocalized("Who are you?"),
		UserInputParams: &bridgev2.LoginUserInputParams{Fields: []bridgev2.LoginInputDataField{
			{Type: bridgev2.LoginInputFieldTypePhoneNumber, ID: "phone", Name: l10n.Unlocalized("Phone")},
			{Type: bridgev2.LoginInputFieldTypeSelect, ID: "kind", Name: l10n.Unlocalized("Kind"), Optional: true, Options: bridgev2.UnlocalizedOptions("a", "b")},
		}},
	}, nil
}

func (l *fakeLogin) Wait(ctx context.Context) (*bridgev2.LoginStep, error) {
	l.step++
	switch l.step {
	case 1:
		return display(bridgev2.LoginDisplayTypeQR, "code-2"), nil
	case 2:
		return display(bridgev2.LoginDisplayTypeEmoji, "🐦"), nil
	case 3:
		return display(bridgev2.LoginDisplayTypeNothing, ""), nil
	case 4:
		return l.finish(ctx, "alice")
	}
	<-ctx.Done()
	return nil, ctx.Err()
}

func (l *fakeLogin) SubmitUserInput(ctx context.Context, input map[string]string) (*bridgev2.LoginStep, error) {
	switch input["phone"] {
	case "+15550000":
		return nil, bridgev2.RespError{ErrCode: "X", Err: "wrong number"}
	case "+15550001":
		// Hangs until the login is cancelled.
		<-ctx.Done()
		return nil, ctx.Err()
	}
	return l.finish(ctx, "alice")
}

func (l *fakeLogin) SubmitCookies(ctx context.Context, cookies map[string]string) (*bridgev2.LoginStep, error) {
	if cookies["session"] != "good" {
		return nil, bridgev2.ErrLoginTimedOut
	}
	return l.finish(ctx, "bob")
}

func (l *fakeLogin) finish(ctx context.Context, name string) (*bridgev2.LoginStep, error) {
	login, err := l.user.NewLogin(ctx, &database.UserLogin{
		ID: networkid.UserLoginID(name), RemoteName: "+1 555 " + name, RemoteProfile: status.RemoteProfile{Name: "Me " + name},
	}, nil)
	if err != nil {
		return nil, err
	}
	go login.Client.Connect(context.Background())
	return &bridgev2.LoginStep{
		Type: bridgev2.LoginStepTypeComplete, CompleteParams: &bridgev2.LoginCompleteParams{UserLoginID: login.ID, UserLogin: login},
	}, nil
}

type fakeClient struct {
	net    *fakeNet
	login  *bridgev2.UserLogin
	online bool
}

var _ bridgev2.DirectMediableNetwork = (*fakeNet)(nil)
var _ interface {
	bridgev2.ReactionHandlingNetworkAPI
	bridgev2.ReadReceiptHandlingNetworkAPI
	bridgev2.BackfillingNetworkAPI
} = (*fakeClient)(nil)

func (c *fakeClient) Connect(context.Context) {
	c.net.lock.Lock()
	c.online = true
	c.net.lock.Unlock()
	c.login.BridgeState.Send(status.BridgeState{StateEvent: status.StateConnected})
	c.net.onLine <- struct{}{}
}
func (c *fakeClient) Disconnect() {
	c.net.lock.Lock()
	defer c.net.lock.Unlock()
	c.online = false
}
func (c *fakeClient) IsLoggedIn() bool {
	c.net.lock.Lock()
	defer c.net.lock.Unlock()
	return c.online
}
func (c *fakeClient) LogoutRemote(context.Context) {
	c.net.lock.Lock()
	defer c.net.lock.Unlock()
	c.net.loggedOut = true
}
func (c *fakeClient) IsThisUser(_ context.Context, userID networkid.UserID) bool {
	return string(userID) == string(c.login.ID)
}

func sender(name string) bridgev2.EventSender {
	return bridgev2.EventSender{Sender: networkid.UserID(name), IsFromMe: name == "alice"}
}

func members(names ...string) *bridgev2.ChatMemberList {
	list := &bridgev2.ChatMemberList{IsFull: true, TotalMemberCount: len(names), MemberMap: make(bridgev2.ChatMemberMap)}
	for _, name := range names {
		list.MemberMap.Set(bridgev2.ChatMember{EventSender: sender(name), Membership: event.MembershipJoin})
	}
	return list
}

func (c *fakeClient) GetChatInfo(_ context.Context, portal *bridgev2.Portal) (*bridgev2.ChatInfo, error) {
	info := &bridgev2.ChatInfo{CanBackfill: true}
	roomType := database.RoomTypeDM
	if portal.ID == "group" || portal.ID == "news" {
		roomType = database.RoomTypeDefault
		name := "The " + string(portal.ID)
		info.Name = &name
		info.Members = members("alice", "carol", "dave")
	} else {
		info.Members = members("alice", string(portal.ID))
	}
	info.Type = &roomType
	return info, nil
}
func (c *fakeClient) GetUserInfo(_ context.Context, ghost *bridgev2.Ghost) (*bridgev2.UserInfo, error) {
	name := "Ms " + string(ghost.ID)
	return &bridgev2.UserInfo{Name: &name, Avatar: &bridgev2.Avatar{
		ID: "avatar", Get: func(context.Context) ([]byte, error) { return []byte("picture of " + name), nil },
	}}, nil
}
func (c *fakeClient) GetCapabilities(context.Context, *bridgev2.Portal) *event.RoomFeatures {
	return &event.RoomFeatures{
		ID: "fake", Reply: event.CapLevelFullySupported, Reaction: event.CapLevelFullySupported,
		File: event.FileFeatureMap{event.MsgFile: {
			MimeTypes: map[string]event.CapabilitySupportLevel{"*/*": event.CapLevelFullySupported}, Caption: event.CapLevelFullySupported,
		}},
	}
}

func (c *fakeClient) HandleMatrixMessage(ctx context.Context, msg *bridgev2.MatrixMessage) (*bridgev2.MatrixMessageResponse, error) {
	n := c.net
	var data []byte
	if msg.Content.URL != "" {
		var err error
		if data, err = n.br.Bot.DownloadMedia(ctx, msg.Content.URL, nil); err != nil {
			return nil, err
		}
	}
	n.lock.Lock()
	defer n.lock.Unlock()
	if n.sendErr != nil {
		return nil, n.sendErr
	}
	n.sends = append(n.sends, msg.Content.Body)
	if msg.ReplyTo != nil {
		n.replies = append(n.replies, msg.ReplyTo.ID)
	}
	if data != nil {
		n.files = append(n.files, data)
	}
	n.nextID++
	return &bridgev2.MatrixMessageResponse{DB: &database.Message{
		ID: networkid.MessageID(fmt.Sprintf("sent-%d", n.nextID)), SenderID: "alice", Timestamp: time.UnixMilli(1_700_000_000_000 + int64(n.nextID)),
	}}, nil
}

func (c *fakeClient) PreHandleMatrixReaction(_ context.Context, msg *bridgev2.MatrixReaction) (bridgev2.MatrixReactionPreResponse, error) {
	return bridgev2.MatrixReactionPreResponse{SenderID: "alice", Emoji: msg.Content.RelatesTo.Key, MaxReactions: c.net.maxReactions}, nil
}
func (c *fakeClient) HandleMatrixReaction(_ context.Context, msg *bridgev2.MatrixReaction) (*database.Reaction, error) {
	c.net.lock.Lock()
	defer c.net.lock.Unlock()
	c.net.reactions = append(c.net.reactions, "+"+msg.PreHandleResp.Emoji)
	return &database.Reaction{}, nil
}
func (c *fakeClient) HandleMatrixReactionRemove(_ context.Context, msg *bridgev2.MatrixReactionRemove) error {
	c.net.lock.Lock()
	defer c.net.lock.Unlock()
	c.net.reactions = append(c.net.reactions, "-"+msg.TargetReaction.Emoji)
	return nil
}
func (c *fakeClient) HandleMatrixReadReceipt(_ context.Context, msg *bridgev2.MatrixReadReceipt) error {
	c.net.lock.Lock()
	defer c.net.lock.Unlock()
	if msg.ExactMessage == nil {
		return errors.New("no message")
	}
	c.net.reads = append(c.net.reads, msg.ExactMessage.ID)
	return nil
}

func (c *fakeClient) FetchMessages(_ context.Context, params bridgev2.FetchMessagesParams) (*bridgev2.FetchMessagesResponse, error) {
	c.net.lock.Lock()
	defer c.net.lock.Unlock()
	all := c.net.history[params.Portal.ID]
	var pick []*bridgev2.BackfillMessage
	more := false
	for _, msg := range all {
		if params.AnchorMessage == nil ||
			params.Forward && msg.Timestamp.After(params.AnchorMessage.Timestamp) ||
			!params.Forward && msg.Timestamp.Before(params.AnchorMessage.Timestamp) {
			pick = append(pick, msg)
		}
	}
	if len(pick) > params.Count {
		more = !params.Forward || params.AnchorMessage == nil
		pick = pick[len(pick)-params.Count:]
	}
	return &bridgev2.FetchMessagesResponse{Messages: pick, HasMore: more, Forward: params.Forward}, nil
}

func textPart(text string) *bridgev2.ConvertedMessagePart {
	return &bridgev2.ConvertedMessagePart{Type: event.EventMessage, Content: &event.MessageEventContent{MsgType: event.MsgText, Body: text}}
}

func oldMessage(id, from, text string, at time.Time) *bridgev2.BackfillMessage {
	return &bridgev2.BackfillMessage{
		ID: networkid.MessageID(id), Sender: sender(from), Timestamp: at,
		ConvertedMessage: &bridgev2.ConvertedMessage{Parts: []*bridgev2.ConvertedMessagePart{textPart(text)}},
	}
}

func (n *fakeNet) queue(evt bridgev2.RemoteEvent) { n.client.login.QueueRemoteEvent(evt) }

func meta(kind bridgev2.RemoteEventType, chatID, from string, at time.Time) simplevent.EventMeta {
	return simplevent.EventMeta{
		Type: kind, PortalKey: networkid.PortalKey{ID: networkid.PortalID(chatID), Receiver: "alice"},
		Sender: sender(from), CreatePortal: kind == bridgev2.RemoteEventMessage, Timestamp: at,
	}
}

// receive delivers a message as if it came from the network.
func (n *fakeNet) receive(chatID, from, id string, at time.Time, converted *bridgev2.ConvertedMessage) {
	n.queue(&simplevent.PreConvertedMessage{
		EventMeta: meta(bridgev2.RemoteEventMessage, chatID, from, at), Data: converted, ID: networkid.MessageID(id),
	})
}

func (n *fakeNet) text(chatID, from, id, text string, at time.Time) {
	n.receive(chatID, from, id, at, &bridgev2.ConvertedMessage{Parts: []*bridgev2.ConvertedMessagePart{textPart(text)}})
}
