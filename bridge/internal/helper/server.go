package helper

import (
	"bufio"
	"bytes"
	"context"
	"encoding/json"
	"errors"
	"io"
	"runtime/debug"
	"sync"
)

// maxLine is the longest line in either direction.
const maxLine = 16 << 20

var errTooLong = errors.New("line is too long")

// output writes whole lines, one at a time.
type output struct {
	lock sync.Mutex
	w    io.Writer
}

func (o *output) write(line []byte) error {
	if len(line) >= maxLine {
		return errTooLong
	}
	o.lock.Lock()
	defer o.lock.Unlock()
	_, err := o.w.Write(append(line, '\n'))
	return err
}

type request struct {
	ID     json.RawMessage `json:"id"`
	Method string          `json:"method"`
	Params json.RawMessage `json:"params"`
}

type response struct {
	ID     json.RawMessage `json:"id"`
	Result any             `json:"result,omitempty"`
	Error  *protoError     `json:"error,omitempty"`
}

type nothing struct{}

// readLine returns one line without its end. Long lines are skipped whole.
func readLine(r *bufio.Reader) ([]byte, error) {
	var line []byte
	tooLong := false
	for {
		part, err := r.ReadSlice('\n')
		if !tooLong {
			line = append(line, part...)
			tooLong = len(line) > maxLine
		}
		if errors.Is(err, bufio.ErrBufferFull) {
			continue
		} else if err != nil {
			if err == io.EOF && len(line) > 0 && !tooLong {
				return bytes.TrimSpace(line), nil
			}
			return nil, err
		} else if tooLong {
			return nil, errTooLong
		}
		return bytes.TrimSpace(line), nil
	}
}

// Serve answers requests until in ends.
func (h *Helper) Serve(in io.Reader) {
	r := bufio.NewReaderSize(in, 64<<10)
	for {
		line, err := readLine(r)
		if errors.Is(err, errTooLong) {
			h.reply(nil, nil, fault(codeBadRequest, "The request is too long."))
			continue
		} else if err != nil {
			return
		} else if len(line) == 0 {
			continue
		}
		var req request
		if err = json.Unmarshal(line, &req); err != nil || len(req.ID) == 0 {
			h.reply(req.ID, nil, fault(codeBadRequest, "The request is not valid."))
			continue
		}
		// Places in a chat's queue are taken here, where the order is still known.
		var place *turn
		switch req.Method {
		case "send", "send_file", "react", "mark_read":
			var p struct {
				Chat string `json:"chat"`
			}
			_ = json.Unmarshal(req.Params, &p)
			place = h.order.take(p.Chat)
		}
		go h.answer(&req, place)
	}
}

func (h *Helper) answer(req *request, place *turn) {
	if place != nil {
		defer place.done()
	}
	result, err := h.safely(req, place)
	if err == nil {
		h.reply(req.ID, result, nil)
		return
	}
	var proto *protoError
	if !errors.As(err, &proto) {
		switch req.Method {
		case "login_flows", "login_start", "login_input", "login_cookies", "login_wait", "login_cancel":
			proto = loginError(err)
		case "fetch_media":
			proto = mediaError(err)
		case "send", "send_file", "react", "mark_read", "backfill":
			proto = h.actionError(err)
		default:
			proto = fault(codeInternal, errInternalText)
		}
	}
	h.log.Debug().Str("action", req.Method).Str("code", proto.Code).Msg("Request failed")
	h.reply(req.ID, nil, proto)
}

func mediaError(err error) *protoError {
	if errors.Is(err, errMediaNotFound) {
		return fault(codeNotFound, "The file is not available any more.")
	} else if isNetworkError(err) {
		return fault(codeNetwork, "Couldn't download the file.")
	}
	return fault(codeRejected, "Couldn't download the file. "+sentence(err.Error()))
}

func (h *Helper) reply(id json.RawMessage, result any, proto *protoError) {
	if len(id) == 0 {
		id = json.RawMessage("null")
	}
	raw, err := json.Marshal(response{ID: id, Result: result, Error: proto})
	if err != nil || len(raw) >= maxLine {
		raw, _ = json.Marshal(response{ID: id, Error: fault(codeInternal, errInternalText)})
	}
	if err = h.out.write(raw); err != nil {
		h.fail(err)
	}
}

func (h *Helper) safely(req *request, place *turn) (result any, err error) {
	defer func() {
		if p := recover(); p != nil {
			h.log.Error().Any("panic", p).Bytes("stack", debug.Stack()).Str("action", req.Method).Msg("Panic in request")
			result, err = nil, fault(codeInternal, errInternalText)
		}
	}()
	select {
	case <-h.ready:
	case <-h.ctx.Done():
		return nil, errStopping
	}
	if h.bootErr != nil {
		var proto *protoError
		if errors.As(h.bootErr, &proto) {
			return nil, proto
		}
		return nil, fault(codeInternal, "The chat network helper could not start. "+sentence(h.bootErr.Error()))
	}
	if place != nil {
		if err = place.wait(h.ctx); err != nil {
			return nil, err
		}
	}
	return h.handle(h.ctx, req)
}

func (h *Helper) handle(ctx context.Context, req *request) (any, error) {
	var p struct {
		Version int               `json:"version"`
		Seq     int64             `json:"seq"`
		Flow    string            `json:"flow"`
		Fields  map[string]string `json:"fields"`
		Chat    string            `json:"chat"`
		Text    string            `json:"text"`
		ReplyTo string            `json:"reply_to"`
		Path    string            `json:"path"`
		Caption string            `json:"caption"`
		Message string            `json:"message"`
		Emoji   string            `json:"emoji"`
		Media   string            `json:"media"`
		Limit   int               `json:"limit"`
	}
	if len(req.Params) > 0 {
		if err := json.Unmarshal(req.Params, &p); err != nil {
			return nil, fault(codeBadRequest, "The parameters are not valid.")
		}
	}
	switch req.Method {
	case "hello":
		if p.Version != ProtocolVersion {
			return nil, fault(codeBadRequest, "This helper speaks another protocol version.")
		}
		logins := []account{}
		if login := h.login(); login != nil {
			logins = append(logins, account{ID: string(login.ID), Name: loginName(login)})
		}
		return struct {
			Version      int          `json:"version"`
			Network      string       `json:"network"`
			Logins       []account    `json:"logins"`
			Capabilities Capabilities `json:"capabilities"`
		}{ProtocolVersion, h.network.ID, logins, h.network.Capabilities}, nil
	case "start":
		return nothing{}, h.start()
	case "ack":
		return nothing{}, h.store.ack(ctx, p.Seq)
	case "login_flows":
		return map[string]any{"flows": h.loginFlows()}, nil
	case "login_start":
		return h.startSignIn(ctx, p.Flow)
	case "login_input":
		return h.submitInput(p.Fields)
	case "login_cookies":
		return h.submitCookies(p.Fields)
	case "login_wait":
		return h.waitSignIn(ctx)
	case "login_cancel":
		h.cancelSignIn()
		return nothing{}, nil
	case "logout":
		return nothing{}, h.logout(ctx)
	case "send":
		return orNil(h.sendText(ctx, p.Chat, p.Text, p.ReplyTo))
	case "send_file":
		return orNil(h.sendFile(ctx, p.Chat, p.Path, p.Caption))
	case "react":
		return nothing{}, h.react(ctx, p.Chat, p.Message, p.Emoji)
	case "mark_read":
		return nothing{}, h.markRead(ctx, p.Chat, p.Message)
	case "fetch_media":
		row, err := h.media.fetch(ctx, h.bridge.Network, p.Media)
		if err != nil {
			return nil, err
		}
		return map[string]string{"path": h.media.path(row)}, nil
	case "backfill":
		count, err := h.backfill(ctx, p.Chat, p.Limit)
		return map[string]int{"count": count}, err
	}
	return nil, fault(codeUnsupported, "This helper does not know that request.")
}

func orNil(s *sent, err error) (any, error) {
	if err != nil {
		return nil, err
	}
	return s, nil
}
