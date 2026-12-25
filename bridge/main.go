// Command birdsong-bridge connects Birdsong to one chat network. PROTOCOL.md describes
// how the two talk.
//
// It is free software under the GNU Affero General Public License, version 3 or later.
package main

import (
	"encoding/json"
	"errors"
	"flag"
	"fmt"
	"os"
	"os/signal"
	"syscall"
	"time"

	"github.com/rs/zerolog"

	"github.com/chang-07/birdsong/bridge/internal/helper"
	"github.com/chang-07/birdsong/bridge/networks"
)

const usage = `Usage:
  birdsong-bridge run --network <id> --data <dir>
  birdsong-bridge networks
`

// Stopping takes a few seconds at most. After this the process ends in any case, so that
// it never outlives the app.
const stopLimit = 8 * time.Second

func main() {
	var err error
	switch {
	case len(os.Args) == 2 && os.Args[1] == "networks":
		err = list()
	case len(os.Args) > 2 && os.Args[1] == "run":
		err = run(os.Args[2:])
	default:
		fmt.Fprint(os.Stderr, usage)
		os.Exit(2)
	}
	if err != nil {
		fmt.Fprintln(os.Stderr, "birdsong-bridge:", err)
		os.Exit(1)
	}
}

func list() error {
	ids := []string{}
	for _, network := range networks.All() {
		if network.Unavailable == "" {
			ids = append(ids, network.ID)
		} else {
			fmt.Fprintf(os.Stderr, "%s: %s\n", network.ID, network.Unavailable)
		}
	}
	return json.NewEncoder(os.Stdout).Encode(ids)
}

func run(args []string) error {
	flags := flag.NewFlagSet("run", flag.ExitOnError)
	id := flags.String("network", "", "the chat network")
	dir := flags.String("data", "", "the directory of this account")
	_ = flags.Parse(args)
	var network *helper.Network
	for _, candidate := range networks.All() {
		if candidate.ID == *id {
			network = candidate
		}
	}
	if network == nil {
		return fmt.Errorf("unknown network %q", *id)
	} else if *dir == "" {
		return errors.New("--data is missing")
	}

	syscall.Umask(0o077)
	out, err := takeStdout()
	if err != nil {
		return err
	}
	level := zerolog.InfoLevel
	if os.Getenv("BIRDSONG_BRIDGE_DEBUG") == "1" {
		level = zerolog.DebugLevel
	}
	log := helper.NewLog(os.Stderr, level)
	helper.SetDefaultLog(log)
	h, err := helper.New(network, *dir, out, log)
	if err != nil {
		return err
	}

	ended := make(chan struct{})
	go func() {
		defer close(ended)
		h.Serve(os.Stdin)
	}()
	signals := make(chan os.Signal, 1)
	signal.Notify(signals, syscall.SIGTERM, syscall.SIGINT, syscall.SIGHUP)
	signal.Ignore(syscall.SIGPIPE)
	select {
	case <-ended:
	case <-signals:
	case <-h.Done(): // Nobody reads stdout any more.
	}
	time.AfterFunc(stopLimit, func() { os.Exit(0) })
	h.Stop()
	return nil
}

// takeStdout keeps the real stdout for protocol lines and points file descriptor 1 at
// /dev/null, so that nothing a library prints can get between them.
func takeStdout() (*os.File, error) {
	fd, err := syscall.Dup(1)
	if err != nil {
		return nil, err
	}
	syscall.CloseOnExec(fd)
	null, err := os.OpenFile(os.DevNull, os.O_WRONLY, 0)
	if err != nil {
		return nil, err
	}
	if err = syscall.Dup2(int(null.Fd()), 1); err != nil {
		return nil, err
	}
	return os.NewFile(uintptr(fd), "protocol"), nil
}
