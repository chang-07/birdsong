package helper

import (
	"context"
	"errors"
	"io"
	"net"
	"strings"
	"syscall"

	"maunium.net/go/mautrix"
	"maunium.net/go/mautrix/bridgev2"
	"maunium.net/go/mautrix/event"
)

// The error codes of PROTOCOL.md.
const (
	codeBadRequest   = "bad_request"
	codeNotLoggedIn  = "not_logged_in"
	codeNotFound     = "not_found"
	codeUnsupported  = "unsupported"
	codeNetwork      = "network"
	codeRejected     = "rejected"
	codeInternal     = "internal"
	codeLoginExpired = "login_expired"
)

type protoError struct {
	Code    string `json:"code"`
	Message string `json:"message"`
}

func (e *protoError) Error() string { return e.Message }

func fault(code, message string) *protoError { return &protoError{Code: code, Message: message} }

var (
	errNoChat       = fault(codeNotFound, "That chat is not here any more.")
	errNoMessage    = fault(codeNotFound, "That message is not here any more.")
	errNoLogin      = fault(codeNotLoggedIn, "You're not signed in.")
	errExpired      = fault(codeLoginExpired, "You're signed out. Sign in again.")
	errOffline      = fault(codeNetwork, "The chat network is not connected.")
	errSlow         = fault(codeNetwork, "The chat network did not answer in time.")
	errStopping     = fault(codeInternal, "The helper is stopping.")
	errNoSignIn     = fault(codeBadRequest, "No sign-in is in progress.")
	errSignInEnded  = fault(codeLoginExpired, "The sign-in ended. Start again.")
	errInternalText = "Something went wrong in the chat network helper."
)

func isNetworkError(err error) bool {
	var netErr net.Error
	var dnsErr *net.DNSError
	return errors.Is(err, context.DeadlineExceeded) || errors.As(err, &netErr) || errors.As(err, &dnsErr) ||
		errors.Is(err, io.EOF) || errors.Is(err, io.ErrUnexpectedEOF) || errors.Is(err, net.ErrClosed) ||
		errors.Is(err, syscall.ECONNREFUSED) || errors.Is(err, syscall.ECONNRESET)
}

func sentence(s string) string {
	s = strings.TrimSpace(s)
	if s == "" {
		return errInternalText
	}
	s = strings.ToUpper(s[:1]) + s[1:]
	if !strings.ContainsAny(s[len(s)-1:], ".!?…") {
		s += "."
	}
	return s
}

// actionError explains why bridgev2 could not do what the app asked.
func (h *Helper) actionError(err error) *protoError {
	var proto *protoError
	if errors.As(err, &proto) {
		return proto
	}
	text := err.Error()
	var ms bridgev2.MessageStatus
	if errors.As(err, &ms) {
		if ms.Message != "" {
			text = ms.Message
		} else if ms.InternalError != nil {
			text = ms.InternalError.Error()
		}
	}
	switch {
	case errors.Is(err, bridgev2.ErrNotLoggedIn):
		if h.login() == nil {
			return errNoLogin
		} else if h.signedOut() {
			return errExpired
		}
		return errOffline
	case errors.Is(err, bridgev2.ErrTargetMessageNotFound):
		return errNoMessage
	case errors.Is(err, bridgev2.ErrNoPortal), errors.Is(err, bridgev2.ErrPortalIsDeleted):
		return errNoChat
	case ms.ErrorReason == event.MessageStatusUnsupported:
		return fault(codeUnsupported, sentence(text))
	case errors.Is(err, bridgev2.ErrRemoteEchoTimeout), errors.Is(err, bridgev2.ErrRemoteAckTimeout), isNetworkError(err):
		if ms.Message != "" {
			return fault(codeNetwork, sentence(ms.Message))
		}
		return errSlow
	case errors.Is(err, bridgev2.ErrDatabaseError), errors.Is(err, bridgev2.ErrPanicInEventHandler):
		return fault(codeInternal, errInternalText)
	}
	return fault(codeRejected, sentence(text))
}

func loginError(err error) *protoError {
	var proto *protoError
	if errors.As(err, &proto) {
		return proto
	}
	var resp bridgev2.RespError
	var plain mautrix.RespError
	if !errors.As(err, &resp) && errors.As(err, &plain) {
		resp = bridgev2.RespError(plain)
	}
	switch {
	case errors.Is(err, context.Canceled),
		resp.LoginErrorKind == mautrix.LoginErrorKindAbandoned, resp.ErrCode == bridgev2.ErrLoginDisconnected.ErrCode:
		if resp.Err != "" {
			return fault(codeLoginExpired, sentence(resp.Err))
		}
		return errSignInEnded
	case resp.ErrCode == bridgev2.ErrMissingClientCapability.ErrCode, resp.LoginErrorKind == mautrix.LoginErrorKindUnsupported:
		return fault(codeUnsupported, sentence(resp.Err))
	case resp.Err != "":
		if resp.LoginErrorKind == mautrix.LoginErrorKindInternal {
			return fault(codeInternal, sentence(resp.Err))
		}
		return fault(codeRejected, sentence(resp.Err))
	case isNetworkError(err):
		return fault(codeNetwork, "Couldn't reach the chat network.")
	}
	return fault(codeRejected, sentence(err.Error()))
}
