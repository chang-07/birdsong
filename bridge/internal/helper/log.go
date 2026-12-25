package helper

import (
	"encoding/json"
	"io"
	stdlog "log"
	"regexp"
	"strings"

	"github.com/rs/zerolog"
	"go.mau.fi/util/exzerolog"
)

// Connectors log freely: message ids, names, addresses, sometimes whole requests. Only
// these fields pass, and their values are cleaned.
var loggedFields = []string{"level", "time", "component", "action", "subaction", "event_type", "code", "message", "error", "stack", "panic"}

var private = []*regexp.Regexp{
	regexp.MustCompile(`(?:"(?:[^"\\]|\\.)*"|'[^']*'|` + "`[^`]*`" + `)`), // quoted text
	regexp.MustCompile(`[a-zA-Z][a-zA-Z0-9+.-]*://\S+`),                   // addresses
	regexp.MustCompile(`\S+@\S+`),                                         // people
	regexp.MustCompile(`\+?\d[\d ()-]{4,}\d`),                             // phone numbers and codes
	regexp.MustCompile(`[A-Za-z0-9_\-+/=%.:]{24,}`),                       // tokens and keys
}

var longDigits = regexp.MustCompile(`\d{4,}`)

func clean(s string) string {
	for _, re := range private {
		s = re.ReplaceAllString(s, "<private>")
	}
	s = longDigits.ReplaceAllString(s, "<private>")
	if len(s) > 2000 {
		s = s[:2000] + "…"
	}
	return s
}

// goFrame keeps the function and file lines of a stack trace, without arguments.
var goFrame = regexp.MustCompile(`^(\S+)\(.*\)$|^\s*(\S*/)?([^/\s]+\.go:\d+)`)

func cleanStack(s string) string {
	var out []string
	for line := range strings.SplitSeq(s, "\n") {
		if m := goFrame.FindStringSubmatch(line); m != nil {
			out = append(out, m[1]+m[3])
		}
		if len(out) == 40 {
			break
		}
	}
	return strings.Join(out, " ")
}

// redactor passes on only what can't identify a person or a message.
type redactor struct{ w io.Writer }

func (r *redactor) Write(p []byte) (int, error) {
	var fields map[string]any
	if json.Unmarshal(p, &fields) != nil {
		return len(p), nil
	}
	kept := make(map[string]any, len(loggedFields))
	for _, name := range loggedFields {
		value, ok := fields[name]
		if !ok {
			continue
		}
		s, isString := value.(string)
		switch {
		case !isString:
			if name == "panic" {
				kept[name] = "<private>"
			}
		case name == "time" || name == "level":
			kept[name] = s
		case name == "stack":
			kept[name] = cleanStack(s)
		default:
			kept[name] = clean(s)
		}
	}
	line, err := json.Marshal(kept)
	if err != nil {
		return len(p), nil
	}
	_, _ = r.w.Write(append(line, '\n'))
	return len(p), nil
}

// NewLog makes a logger that writes cleaned lines.
func NewLog(w io.Writer, level zerolog.Level) zerolog.Logger {
	// Trace logs hold whole network messages.
	return zerolog.New(&redactor{w}).Level(max(level, zerolog.DebugLevel)).With().Timestamp().Logger()
}

// SetDefaultLog sends what libraries log on their own to the same place. Call it once,
// before anything else runs.
func SetDefaultLog(log zerolog.Logger) {
	exzerolog.SetupDefaults(&log)
	stdlog.SetFlags(0)
	stdlog.SetOutput(stdWriter{log.With().Str("component", "std").Logger()})
}

type stdWriter struct{ log zerolog.Logger }

func (s stdWriter) Write(p []byte) (int, error) {
	s.log.Info().Msg(strings.TrimSpace(string(p)))
	return len(p), nil
}
