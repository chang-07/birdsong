package helper

import (
	"context"
	"encoding/base64"
	"errors"
	"fmt"
	"runtime/debug"
	"slices"
	"strings"
	"sync"
	"time"

	"maunium.net/go/mautrix/bridgev2"
	"maunium.net/go/mautrix/bridgev2/networkid"
	"maunium.net/go/mautrix/bridgev2/status"
)

const signInTimeout = 30 * time.Minute

// supportedLogin lists what the app can do for a login besides the basic steps.
// WKWebView blocks third-party cookies, passkeys need the site's own entitlement.
var supportedLogin = bridgev2.ClientCapabilities{}

type signIn struct {
	process  bridgev2.LoginProcess
	override *bridgev2.UserLogin
	ctx      context.Context
	cancel   context.CancelFunc
	// turn lets one step run at a time.
	turn chan struct{}

	lock    sync.Mutex
	step    *bridgev2.LoginStep
	result  any
	waiting *stepRun
}

// stepRun is a wait that several requests can share.
type stepRun struct {
	done   chan struct{}
	result any
	err    error
}

type loginFlow struct {
	ID          string `json:"id"`
	Name        string `json:"name"`
	Description string `json:"description"`
}

func (h *Helper) loginFlows() []loginFlow {
	flows := []loginFlow{}
	for _, flow := range slices.Concat(h.bridge.Network.GetLoginFlows(), h.network.Flows) {
		if supportedLogin.HasAll(flow.RequiredClientCapabilities...) && !slices.Contains(h.network.Hidden, flow.ID) {
			flows = append(flows, loginFlow{ID: flow.ID, Name: flow.Name.Text, Description: flow.Description.Text})
		}
	}
	return flows
}

func (h *Helper) startSignIn(ctx context.Context, flow string) (any, error) {
	if !slices.ContainsFunc(h.loginFlows(), func(f loginFlow) bool { return f.ID == flow }) {
		return nil, fault(codeBadRequest, "That way to sign in does not exist.")
	}
	h.cancelSignIn()
	user, err := h.bridge.GetUserByMXID(ctx, myUserID)
	if err != nil {
		return nil, err
	}
	loginCtx, cancel := context.WithTimeout(user.Log.WithContext(h.bridge.BackgroundCtx), signInTimeout)
	process, err := h.bridge.Network.CreateLogin(loginCtx, user, flow)
	if err != nil {
		cancel()
		return nil, err
	}
	s := &signIn{process: process, override: h.login(), ctx: loginCtx, cancel: cancel, turn: make(chan struct{}, 1)}
	h.signInLock.Lock()
	h.signIn = s
	h.signInLock.Unlock()
	context.AfterFunc(loginCtx, func() {
		if errors.Is(loginCtx.Err(), context.DeadlineExceeded) {
			h.endSignIn(s)
		}
	})
	return h.runStep(s, func(ctx context.Context) (*bridgev2.LoginStep, error) {
		switch process := s.process.(type) {
		case bridgev2.LoginProcessWithParams:
			return process.StartWithParams(ctx, bridgev2.LoginStartParams{Override: s.override, ClientCapabilities: supportedLogin})
		case bridgev2.LoginProcessWithOverride:
			if s.override != nil {
				return process.StartWithOverride(ctx, s.override)
			}
		}
		return s.process.Start(ctx)
	})
}

// endSignIn stops a login. It does nothing if another one already replaced it.
func (h *Helper) endSignIn(s *signIn) {
	h.signInLock.Lock()
	active := h.signIn == s
	if active {
		h.signIn = nil
	}
	h.signInLock.Unlock()
	if active {
		s.cancel()
		s.process.Cancel()
	}
}

func (h *Helper) cancelSignIn() {
	h.signInLock.Lock()
	s := h.signIn
	h.signInLock.Unlock()
	if s != nil {
		h.endSignIn(s)
	}
}

func (h *Helper) activeSignIn(want bridgev2.LoginStepType) (*signIn, *bridgev2.LoginStep, error) {
	h.signInLock.Lock()
	s := h.signIn
	h.signInLock.Unlock()
	if s == nil {
		return nil, nil, errNoSignIn
	}
	s.lock.Lock()
	defer s.lock.Unlock()
	if s.step == nil || s.step.Type != want {
		return nil, nil, fault(codeBadRequest, "The sign-in is at another step.")
	}
	return s, s.step, nil
}

// runStep moves a login on. Any error ends it, because connectors can't continue then.
func (h *Helper) runStep(s *signIn, fn func(ctx context.Context) (*bridgev2.LoginStep, error)) (result any, err error) {
	select {
	case s.turn <- struct{}{}:
		defer func() { <-s.turn }()
	case <-s.ctx.Done():
		return nil, errSignInEnded
	}
	if s.ctx.Err() != nil {
		return nil, errSignInEnded
	}
	var step *bridgev2.LoginStep
	func() {
		defer func() {
			if p := recover(); p != nil {
				h.log.Error().Any("panic", p).Bytes("stack", debug.Stack()).Msg("Panic in login step")
				err = fault(codeInternal, errInternalText)
			}
		}()
		step, err = fn(s.ctx)
	}()
	if err == nil && step == nil {
		err = fault(codeInternal, errInternalText)
	}
	if err == nil {
		result, err = h.protocolStep(s, step)
	}
	if err != nil {
		if errors.Is(s.ctx.Err(), context.DeadlineExceeded) {
			err = fault(codeLoginExpired, "The sign-in took too long. Start again.")
		} else if s.ctx.Err() != nil {
			err = errSignInEnded
		}
		h.endSignIn(s)
		return nil, err
	}
	s.lock.Lock()
	s.step, s.result = step, result
	s.lock.Unlock()
	return result, nil
}

type loginField struct {
	ID           string        `json:"id"`
	Name         string        `json:"name"`
	Description  string        `json:"description"`
	Kind         string        `json:"kind"`
	Pattern      string        `json:"pattern,omitempty"`
	Options      []loginOption `json:"options,omitempty"`
	Optional     bool          `json:"optional,omitempty"`
	DefaultValue string        `json:"default_value,omitempty"`
	Placeholder  string        `json:"placeholder,omitempty"`
}

type loginOption struct {
	Value string `json:"value"`
	Label string `json:"label"`
}

type loginStep struct {
	Step         string                       `json:"step"`
	Instructions string                       `json:"instructions,omitempty"`
	Data         string                       `json:"data,omitempty"`
	ImageURL     *string                      `json:"image_url,omitempty"`
	Fields       []loginField                 `json:"fields,omitempty"`
	Cookies      *bridgev2.LoginCookiesParams `json:"cookies,omitempty"`
	Login        *account                     `json:"login,omitempty"`
}

type account struct {
	ID   string `json:"id"`
	Name string `json:"name"`
}

func (h *Helper) protocolStep(s *signIn, step *bridgev2.LoginStep) (*loginStep, error) {
	out := &loginStep{Instructions: step.Instructions.Text}
	switch {
	case step.Type == bridgev2.LoginStepTypeDisplayAndWait && step.DisplayAndWaitParams != nil:
		params := step.DisplayAndWaitParams
		out.Data = params.Data
		if params.ImageURL != "" {
			out.ImageURL = &params.ImageURL
		}
		switch params.Type {
		case bridgev2.LoginDisplayTypeQR:
			out.Step = "qr"
		case bridgev2.LoginDisplayTypeCode, bridgev2.LoginDisplayTypeEmoji:
			out.Step = "code"
		default:
			out.Step = "pending"
		}
	case step.Type == bridgev2.LoginStepTypeUserInput && step.UserInputParams != nil:
		out.Step = "input"
		out.Fields = []loginField{}
		for i := range step.UserInputParams.Fields {
			field := &step.UserInputParams.Fields[i]
			kind := string(field.Type)
			if kind == "" {
				kind = "text"
			}
			f := loginField{
				ID: field.ID, Name: field.Name.Text, Description: field.Description.Text, Kind: kind, Pattern: field.Pattern,
				Optional: field.Optional, DefaultValue: field.DefaultValue, Placeholder: field.Placeholder.Text,
			}
			for _, opt := range field.Options {
				label := opt.Label.Text
				if label == "" {
					label = opt.Value
				}
				f.Options = append(f.Options, loginOption{Value: opt.Value, Label: label})
			}
			out.Fields = append(out.Fields, f)
			field.FillDefaultValidate()
		}
		for _, attachment := range step.UserInputParams.Attachments {
			// A captcha picture. The protocol has no place for it, so it travels like a QR image.
			if attachment != nil && strings.HasPrefix(attachment.Info.MimeType, "image/") {
				uri := "data:" + attachment.Info.MimeType + ";base64," + base64.StdEncoding.EncodeToString(attachment.Content)
				out.ImageURL = &uri
				break
			}
		}
	case step.Type == bridgev2.LoginStepTypeCookies && step.CookiesParams != nil:
		out.Step = "browser"
		if strings.Contains(out.Instructions, "JSON object") {
			// Written for people who copy cookies by hand. The app has a browser window.
			out.Instructions = "Sign in to " + h.network.Name + "."
		}
		out.Cookies = step.CookiesParams
	case step.Type == bridgev2.LoginStepTypeComplete && step.CompleteParams != nil:
		login, err := h.finishSignIn(s, step.CompleteParams)
		if err != nil {
			return nil, err
		}
		out.Step, out.Login = "done", &account{ID: string(login.ID), Name: loginName(login)}
	case step.Type == bridgev2.LoginStepTypeWebAuthn:
		return nil, fault(codeUnsupported, "This account needs a passkey, which Birdsong can't use here. Try another way to sign in.")
	default:
		return nil, fault(codeUnsupported, "The network asked for a step that Birdsong can't do.")
	}
	return out, nil
}

// finishSignIn makes the new login the only one.
func (h *Helper) finishSignIn(s *signIn, params *bridgev2.LoginCompleteParams) (*bridgev2.UserLogin, error) {
	login := params.UserLogin
	if login == nil {
		login = h.bridge.GetCachedUserLoginByID(params.UserLoginID)
	}
	if login == nil {
		return nil, fmt.Errorf("the new login is missing")
	}
	h.stateLock.Lock()
	h.current = networkid.UserLoginID(login.ID)
	h.stateLock.Unlock()
	for _, old := range h.bridge.GetAllCachedUserLogins() {
		if old.ID != login.ID {
			go old.Delete(old.Log.WithContext(h.bridge.BackgroundCtx), status.BridgeState{StateEvent: status.StateLoggedOut},
				bridgev2.DeleteOpts{LogoutRemote: true, DontCleanupRooms: true})
		}
	}
	return login, nil
}

func (h *Helper) submitInput(fields map[string]string) (any, error) {
	s, step, err := h.activeSignIn(bridgev2.LoginStepTypeUserInput)
	if err != nil {
		return nil, err
	}
	process, ok := s.process.(bridgev2.LoginProcessUserInput)
	if !ok {
		return nil, fault(codeInternal, errInternalText)
	}
	clean := make(map[string]string, len(fields))
	for _, field := range step.UserInputParams.Fields {
		value, given := fields[field.ID]
		if !given && field.Optional {
			continue
		}
		// A wrong value is no reason to start over, so the login stays at this step.
		if value, err = field.Validate(value); err != nil {
			return nil, fault(codeBadRequest, sentence(field.Name.Text+": "+err.Error()))
		}
		clean[field.ID] = value
	}
	return h.runStep(s, func(ctx context.Context) (*bridgev2.LoginStep, error) { return process.SubmitUserInput(ctx, clean) })
}

func (h *Helper) submitCookies(fields map[string]string) (any, error) {
	s, step, err := h.activeSignIn(bridgev2.LoginStepTypeCookies)
	if err != nil {
		return nil, err
	}
	process, ok := s.process.(bridgev2.LoginProcessCookies)
	if !ok {
		return nil, fault(codeInternal, errInternalText)
	}
	for _, field := range step.CookiesParams.Fields {
		if field.Required && fields[field.ID] == "" {
			return nil, fault(codeBadRequest, "The sign-in page did not give everything that is needed.")
		}
	}
	return h.runStep(s, func(ctx context.Context) (*bridgev2.LoginStep, error) { return process.SubmitCookies(ctx, fields) })
}

// waitSignIn returns the next step. Asking twice waits once.
func (h *Helper) waitSignIn(ctx context.Context) (any, error) {
	h.signInLock.Lock()
	s := h.signIn
	h.signInLock.Unlock()
	if s == nil {
		return nil, errNoSignIn
	}
	s.lock.Lock()
	if s.step != nil && s.step.Type != bridgev2.LoginStepTypeDisplayAndWait {
		defer s.lock.Unlock()
		return s.result, nil
	}
	run := s.waiting
	if run == nil {
		process, ok := s.process.(bridgev2.LoginProcessDisplayAndWait)
		if !ok {
			s.lock.Unlock()
			return nil, fault(codeBadRequest, "The sign-in is at another step.")
		}
		run = &stepRun{done: make(chan struct{})}
		s.waiting = run
		go func() {
			run.result, run.err = h.runStep(s, process.Wait)
			s.lock.Lock()
			s.waiting = nil
			s.lock.Unlock()
			close(run.done)
		}()
	}
	s.lock.Unlock()
	select {
	case <-run.done:
		return run.result, run.err
	case <-s.ctx.Done():
		// Some connectors don't notice a cancel at once.
		select {
		case <-run.done:
			return run.result, run.err
		case <-time.After(time.Second):
			return nil, errSignInEnded
		}
	case <-ctx.Done():
		return nil, errStopping
	}
}

// logout signs out on the network. A helper that has not started connects first, because
// most networks want to hear it from a live session.
func (h *Helper) logout(ctx context.Context) error {
	h.cancelSignIn()
	login := h.login()
	if login == nil {
		return errNoLogin
	}
	ctx, cancel := context.WithTimeout(login.Log.WithContext(ctx), 40*time.Second)
	defer cancel()
	h.stateLock.Lock()
	started := h.started
	h.stateLock.Unlock()
	if !started && slices.Contains(h.stored, login) {
		go login.Client.Connect(login.Log.WithContext(h.bridge.BackgroundCtx))
		for deadline := time.Now().Add(15 * time.Second); time.Now().Before(deadline); time.Sleep(100 * time.Millisecond) {
			h.stateLock.Lock()
			state := h.state.State
			h.stateLock.Unlock()
			if state == "live" || state == "logged_out" || ctx.Err() != nil {
				break
			}
		}
	}
	login.Delete(ctx, status.BridgeState{StateEvent: status.StateLoggedOut},
		bridgev2.DeleteOpts{LogoutRemote: true, BlockingCleanup: true, DontCleanupRooms: true})
	h.stateLock.Lock()
	h.current = ""
	h.stateLock.Unlock()
	return nil
}
