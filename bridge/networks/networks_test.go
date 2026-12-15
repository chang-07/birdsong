package networks

import (
	"bufio"
	"encoding/json"
	"io"
	"testing"
	"time"

	"github.com/rs/zerolog"

	"github.com/chang-07/birdsong/bridge/internal/helper"
)

// TestSignInList starts every connector with its configuration, without a login and
// without a connection, and asks how to sign in.
func TestSignInList(t *testing.T) {
	// Any number passes here, because nothing connects to Telegram.
	t.Setenv("BIRDSONG_TELEGRAM_API_ID", "1")
	t.Setenv("BIRDSONG_TELEGRAM_API_HASH", "none")
	for _, network := range All() {
		t.Run(network.ID, func(t *testing.T) {
			if network.Unavailable != "" {
				t.Skip(network.Unavailable)
			}
			in, stdin := io.Pipe()
			stdout, out := io.Pipe()
			h, err := helper.New(network, t.TempDir(), out, zerolog.Nop())
			if err != nil {
				t.Fatal(err)
			}
			defer h.Stop()
			go h.Serve(in)
			go func() { _, _ = io.WriteString(stdin, `{"id":1,"method":"login_flows","params":{}}`+"\n") }()
			time.AfterFunc(30*time.Second, func() { _ = out.Close() })
			line, _ := bufio.NewReader(stdout).ReadBytes('\n')
			var answer struct {
				Result struct {
					Flows []struct{ ID, Name string }
				}
			}
			if err = json.Unmarshal(line, &answer); err != nil || len(answer.Result.Flows) == 0 {
				t.Fatalf("answer: %s", line)
			}
			for _, flow := range answer.Result.Flows {
				if flow.ID == "" || flow.Name == "" {
					t.Errorf("flow without a name: %s", line)
				}
			}
		})
	}
}

func TestTelegramNeedsAKey(t *testing.T) {
	t.Setenv("BIRDSONG_TELEGRAM_API_ID", "")
	if telegramID == "" && telegramNetwork().Unavailable == "" {
		t.Error("Telegram without a key")
	}
}
