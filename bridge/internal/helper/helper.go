package helper

import (
	"context"
	"encoding/json"
	"errors"
	"fmt"
	"io"
	"os"
	"path/filepath"
	"slices"
	"strings"
	"sync"
	"syscall"
	"time"

	"github.com/rs/zerolog"
	"go.mau.fi/util/dbutil"
	"golang.org/x/time/rate"
	"gopkg.in/yaml.v3"

	"maunium.net/go/mautrix/bridgev2"
	"maunium.net/go/mautrix/bridgev2/bridgeconfig"
	"maunium.net/go/mautrix/bridgev2/commands"
	"maunium.net/go/mautrix/bridgev2/networkid"
	"maunium.net/go/mautrix/bridgev2/status"
	"maunium.net/go/mautrix/event"
	"maunium.net/go/mautrix/id"
)

const (
	initialMessages = 50
	catchUpMessages = 200
)

// Helper runs one network for one account.
type Helper struct {
	network *Network
	dir     string
	log     zerolog.Logger
	out     *output

	ctx    context.Context
	cancel context.CancelCauseFunc

	lock    *os.File
	store   *store
	media   *mediaStore
	bridge  *bridgev2.Bridge
	matrix  *connector
	pace    *pacer
	order   *queues
	ready   chan struct{}
	bootErr error

	// The logins that were stored before this run. bridgev2 connects new ones itself.
	stored []*bridgev2.UserLogin

	startOnce  sync.Once
	background sync.WaitGroup
	stopOnce   sync.Once

	outboxWake chan struct{}
	chatLock   sync.Mutex
	chatCache  map[id.RoomID]json.RawMessage
	chatTimers map[id.RoomID]bool

	stateLock sync.Mutex
	started   bool
	state     stateEvent
	current   networkid.UserLoginID

	sendLock sync.Mutex
	pending  map[id.EventID]chan error

	backfillLock  sync.Mutex
	backfillCount map[id.RoomID]int
	countLock     sync.Mutex

	signInLock sync.Mutex
	signIn     *signIn
}

// pacer spreads the first sync out, so that the network sees no burst of requests.
type pacer struct{ limit *rate.Limiter }

func (p *pacer) wait(ctx context.Context) error { return p.limit.Wait(ctx) }

func privateDir(path string) error {
	if err := os.MkdirAll(path, 0o700); err != nil {
		return err
	}
	return os.Chmod(path, 0o700)
}

// New opens the data directory. The network starts in the background; requests wait for it.
func New(network *Network, dir string, out io.Writer, log zerolog.Logger) (*Helper, error) {
	dir, err := filepath.Abs(dir)
	if err != nil {
		return nil, err
	}
	if err = privateDir(dir); err != nil {
		return nil, fmt.Errorf("can't use the data directory: %w", err)
	}
	lock, err := lockDir(dir, 10*time.Second)
	if err != nil {
		return nil, err
	}
	h := &Helper{
		network: network, dir: dir, log: log, lock: lock, out: &output{w: out},
		pace:          &pacer{limit: rate.NewLimiter(4, 5)},
		order:         &queues{tails: make(map[string]chan struct{})},
		ready:         make(chan struct{}),
		outboxWake:    make(chan struct{}, 1),
		chatCache:     make(map[id.RoomID]json.RawMessage),
		chatTimers:    make(map[id.RoomID]bool),
		pending:       make(map[id.EventID]chan error),
		backfillCount: make(map[id.RoomID]int),
		state:         stateEvent{Event: "state", State: "connecting"},
	}
	h.ctx, h.cancel = context.WithCancelCause(log.WithContext(context.Background()))
	h.matrix = &connector{h: h}
	go func() {
		defer close(h.ready)
		defer func() {
			if p := recover(); p != nil {
				h.bootErr = errors.New("the network connector crashed while it started")
				h.log.Error().Any("panic", p).Msg("Panic while starting")
			}
		}()
		h.bootErr = h.boot()
		if h.bootErr != nil {
			h.log.Err(h.bootErr).Msg("Failed to start")
		}
	}()
	return h, nil
}

// lockDir makes sure that one helper at a time uses a directory. A helper that is just
// stopping gets a moment to finish.
func lockDir(dir string, wait time.Duration) (*os.File, error) {
	f, err := os.OpenFile(filepath.Join(dir, "lock"), os.O_RDWR|os.O_CREATE, 0o600)
	if err != nil {
		return nil, err
	}
	for deadline := time.Now().Add(wait); ; time.Sleep(100 * time.Millisecond) {
		if err = syscall.Flock(int(f.Fd()), syscall.LOCK_EX|syscall.LOCK_NB); err == nil {
			return f, nil
		} else if time.Now().After(deadline) {
			_ = f.Close()
			return nil, errors.New("another helper uses this data directory")
		}
	}
}

func (h *Helper) bridgeConfig() *bridgeconfig.BridgeConfig {
	everything := bridgeconfig.PermissionLevelAdmin
	return &bridgeconfig.BridgeConfig{
		// Nobody can type this, so no message is ever taken for a command.
		CommandPrefix:                 "\x00!",
		PrivateChatPortalMeta:         true,
		PortalEventBuffer:             64,
		BridgeStatusNotices:           "none",
		SendReconnectWait:             20 * time.Second,
		UnknownErrorAutoReconnect:     2 * time.Minute,
		UnknownErrorMaxAutoReconnects: 10,
		BridgeMute:                    true,
		OnlyBridgeTags:                []event.RoomTag{event.RoomTagFavourite, event.RoomTagLowPriority},
		Permissions:                   bridgeconfig.PermissionConfig{"*": &everything},
		Backfill: bridgeconfig.BackfillConfig{
			Enabled:              true,
			MaxInitialMessages:   initialMessages,
			MaxCatchupMessages:   catchUpMessages,
			UnreadHoursThreshold: 720,
			Queue:                bridgeconfig.BackfillQueueConfig{Manual: true, BatchSize: initialMessages, MaxBatches: -1},
		},
	}
}

func (h *Helper) boot() error {
	if h.network.Unavailable != "" {
		return fault(codeUnsupported, h.network.Unavailable)
	}
	// SQLite gives its side files the mode of the database, so the file has to exist first.
	path := filepath.Join(h.dir, "bridge.db")
	f, err := os.OpenFile(path, os.O_RDWR|os.O_CREATE, 0o600)
	if err != nil {
		return err
	}
	_ = f.Chmod(0o600)
	_ = f.Close()
	db, err := openDatabase(path, dbutil.NoopLogger)
	if err != nil {
		return fmt.Errorf("failed to open database: %w", err)
	}
	if _, err = db.Exec(h.ctx, schema); err != nil {
		_ = db.Close()
		return fmt.Errorf("failed to prepare database: %w", err)
	}
	h.store = &store{db: db, wake: h.wakeOutbox}
	if h.media, err = newMediaStore(h.dir, h.store); err != nil {
		return err
	}
	net := h.network.New()
	if err = loadConfig(net, h.network); err != nil {
		return err
	}
	h.bridge = bridgev2.NewBridge("", db, h.log, h.bridgeConfig(), h.matrix, net, commands.NewProcessor)
	if err = h.bridge.StartConnectors(h.ctx); err != nil {
		return err
	}
	me, err := h.bridge.GetUserByMXID(h.ctx, myUserID)
	if err != nil {
		return fmt.Errorf("failed to load stored logins: %w", err)
	}
	h.stored = me.GetUserLogins()
	return nil
}

// loadConfig gives the connector its example config with this helper's changes.
func loadConfig(net bridgev2.NetworkConnector, network *Network) error {
	example, data, _ := net.GetConfig()
	if data != nil {
		var base, extra map[string]any
		if err := yaml.Unmarshal([]byte(example), &base); err != nil {
			return fmt.Errorf("failed to parse example config: %w", err)
		} else if err = yaml.Unmarshal([]byte(network.Config), &extra); err != nil {
			return fmt.Errorf("failed to parse config overrides: %w", err)
		}
		merged, err := yaml.Marshal(merge(base, extra))
		if err != nil {
			return err
		} else if err = yaml.Unmarshal(merged, data); err != nil {
			return fmt.Errorf("failed to apply config: %w", err)
		}
	}
	if network.Setup != nil {
		if err := network.Setup(net); err != nil {
			return err
		}
	}
	if v, ok := net.(bridgev2.ConfigValidatingNetwork); ok {
		return v.ValidateConfig()
	}
	return nil
}

func merge(base, extra map[string]any) map[string]any {
	if base == nil {
		base = make(map[string]any)
	}
	for key, value := range extra {
		if inner, ok := value.(map[string]any); ok {
			old, _ := base[key].(map[string]any)
			value = merge(old, inner)
		}
		base[key] = value
	}
	return base
}

// login is the account of this helper, or nil.
func (h *Helper) login() *bridgev2.UserLogin {
	if h.bridge == nil {
		return nil
	}
	h.stateLock.Lock()
	current := h.current
	h.stateLock.Unlock()
	if current != "" {
		if login := h.bridge.GetCachedUserLoginByID(current); login != nil {
			return login
		}
	}
	logins := h.bridge.GetAllCachedUserLogins()
	if len(logins) == 0 {
		return nil
	}
	return slices.MinFunc(logins, func(a, b *bridgev2.UserLogin) int { return strings.Compare(string(a.ID), string(b.ID)) })
}

func loginName(login *bridgev2.UserLogin) string {
	for _, name := range []string{
		login.RemoteName, login.RemoteProfile.Name, login.RemoteProfile.Username, login.RemoteProfile.Phone, login.RemoteProfile.Email,
	} {
		if name != "" {
			return name
		}
	}
	return string(login.ID)
}

// start connects the stored login and begins to send events.
func (h *Helper) start() error {
	var err error
	h.startOnce.Do(func() {
		if err = h.recoverOutgoing(h.ctx); err != nil {
			return
		} else if err = h.announceChats(h.ctx); err != nil {
			return
		}
		signedIn := h.login() != nil
		h.stateLock.Lock()
		h.started = true
		if !signedIn {
			h.state = stateEvent{Event: "state", State: "logged_out"}
		}
		h.writeState()
		h.stateLock.Unlock()
		h.background.Go(h.writeEvents)
		h.background.Go(h.bridge.RunBackfillQueue)
		h.background.Go(func() { h.bridge.PostStart(h.bridge.Log.WithContext(h.bridge.BackgroundCtx)) })
		for _, login := range h.stored {
			if h.bridge.GetCachedUserLoginByID(login.ID) == login {
				go login.Client.Connect(login.Log.WithContext(h.bridge.BackgroundCtx))
			}
		}
	})
	return err
}

// networkState translates what bridgev2 says about the connection.
func (h *Helper) networkState(state *status.BridgeState) {
	next := stateEvent{Event: "state", Detail: state.Message}
	switch state.StateEvent {
	case status.StateConnecting, status.StateStarting:
		next.State = "connecting"
	case status.StateConnected, status.StateBackfilling, status.StateRunning:
		next.State, next.Detail = "live", ""
	case status.StateTransientDisconnect, status.StateUnknownError, status.StateBridgeUnreachable:
		next.State = "offline"
	case status.StateBadCredentials, status.StateLoggedOut, status.StateUnconfigured:
		next.State = "logged_out"
	default:
		return
	}
	if next.State == "logged_out" && state.RemoteID != "" {
		if login := h.login(); login != nil && login.ID != state.RemoteID {
			// An older login that a new one replaced.
			return
		}
	}
	h.stateLock.Lock()
	defer h.stateLock.Unlock()
	if h.state == next {
		return
	}
	h.state = next
	if h.started {
		h.writeState()
	}
}

func (h *Helper) writeState() {
	if raw, err := json.Marshal(h.state); err == nil {
		if err = h.out.write(raw); err != nil {
			h.fail(err)
		}
	}
}

func (h *Helper) signedOut() bool {
	h.stateLock.Lock()
	defer h.stateLock.Unlock()
	return h.state.State == "logged_out"
}

// fail ends the helper, because the app can't hear it any more.
func (h *Helper) fail(err error) { h.cancel(err) }

// Done closes when the helper can't go on.
func (h *Helper) Done() <-chan struct{} { return h.ctx.Done() }

// Stop disconnects and closes the database.
func (h *Helper) Stop() {
	h.stopOnce.Do(func() {
		h.cancelSignIn()
		h.cancel(errStopping)
		<-h.ready
		if h.bridge != nil && h.bridge.BackgroundCtx != nil {
			h.bridge.StopWithTimeout(5 * time.Second)
		} else if h.store != nil {
			_ = h.store.db.Close()
		}
		// Connectors leave queries running. Their connections close a moment later.
		for range 100 {
			if h.store == nil || h.store.db.RawDB.Stats().OpenConnections == 0 {
				break
			}
			time.Sleep(10 * time.Millisecond)
		}
		_ = h.lock.Close()
	})
}
