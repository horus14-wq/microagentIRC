package main

import (
	"errors"
	"fmt"
	"io"
	"os"
	"sort"
	"strings"
	"time"

	"github.com/horus14-wq/microagentIRC/internal/config"
	"github.com/horus14-wq/microagentIRC/internal/identity"
)

// subcommandUsage is the usage line of `mairc token`.
const subcommandUsage = "usage: mairc token rotate [--now] | add <machine> [--read-only | --send-to <names>] | " +
	"mode <machine> full|read|send-to <names> | list | revoke <machine>"

// previousTokenGrace is how long a rotated hub token keeps working for the hub's own agents.
const previousTokenGrace = 24 * time.Hour

// runToken implements `mairc token`: the hub's own token and the tokens of the other machines that join it.
//
//	rotate            replace the hub token; the running daemon and the agents on this machine pick it up at once
//	add <machine>     make a token for one other machine and print it once (the hub keeps only its hash);
//	                  --read-only: its agents may not send; --send-to a,b: only private messages to a and b
//	mode <machine>    change what that machine's agents may send: full, read or send-to <names>
//	list              the machines that have a token, since when, their mode and when it was last used
//	revoke <machine>  that machine's token stops working at once
//
// Every change is put in force by asking the running daemon to reload; with no daemon running it takes effect when
// one starts.
func runToken(args []string, getenv func(string) string, stdout, stderr io.Writer) int {
	p, err := config.ResolvePaths(getenv)
	if err != nil {
		_, _ = fmt.Fprintln(stderr, err)
		return 1
	}
	machines := config.MachinesPath(p.Token)
	fail := func(err error) int {
		_, _ = fmt.Fprintln(stderr, "mairc token:", err)
		return 1
	}
	switch {
	case (len(args) == 1 || len(args) == 2 && args[1] == "--now") && args[0] == "rotate":
		atOnce := len(args) == 2
		old, _ := config.ReadToken(p.Token) // "" when there was none yet
		if err := config.EnsureHome(p); err != nil {
			return fail(err)
		}
		fresh, err := config.NewToken()
		if err != nil {
			return fail(err)
		}
		// Agents already running on this machine hold the old token in memory, and a shim started by an older
		// mairc cannot read the new one: unless told to cut it off now, the old token keeps working for this
		// machine's own agents (and for nothing else) for a day, so that nobody is locked out mid-task.
		here := identity.HostName(os.Hostname)
		now := time.Now()
		switch {
		case atOnce:
			if _, err := config.RevokeMachine(machines, here); err != nil {
				return fail(err)
			}
		case old != "":
			if err := config.KeepPrevious(machines, here, old, now, now.Add(previousTokenGrace)); err != nil {
				return fail(err)
			}
		}
		if err := config.WriteToken(p.Token, fresh); err != nil {
			return fail(err)
		}
		_, _ = fmt.Fprintln(stdout, "new hub token written to", p.Token)
		if atOnce {
			_, _ = fmt.Fprintln(stdout, "the old token is refused from now on: agents on this machine that were started by an older mairc cannot send until their CLI is restarted")
		} else if old != "" {
			_, _ = fmt.Fprintf(stdout, "the old token keeps working until %s, for agents on this machine only (%s); `mairc token rotate --now` cuts it off at once\n",
				now.Add(previousTokenGrace).UTC().Format(time.RFC3339), here)
		}
		_, _ = fmt.Fprintln(stdout, "other machines that hold a copy of the old hub token must be given their own: mairc token add <machine>")
		return applied(p, old, stdout, stderr)
	case len(args) >= 2 && len(args) <= 4 && args[0] == "add":
		mode, known := addMode(args[2:])
		if !known {
			break
		}
		if err := config.EnsureHome(p); err != nil {
			return fail(err)
		}
		token, err := config.AddMachine(machines, args[1], mode, time.Now())
		if err != nil {
			return fail(err)
		}
		_, _ = fmt.Fprintf(stdout, "token for machine %s (shown once; the hub keeps only its hash):\n%s\n", args[1], token)
		_, _ = fmt.Fprintf(stdout, "put it in the file `token` in mairc's data directory on %s; it works only for agents on that machine\n", args[1])
		if mode != "" {
			_, _ = fmt.Fprintf(stdout, "mode: %s\n", modeText(mode))
		}
		return applied(p, "", stdout, stderr)
	case (len(args) == 3 || len(args) == 4 && args[2] == "send-to") && args[0] == "mode":
		mode := args[2]
		if len(args) == 4 {
			mode = config.ModePM + args[3]
		} else if mode == "send-to" {
			break
		}
		had, err := config.SetMode(machines, args[1], mode)
		if err != nil {
			return fail(err)
		}
		if !had {
			return fail(errors.New("no token for machine " + args[1]))
		}
		stored, _, _ := config.ParseMode(mode) // SetMode has parsed it
		_, _ = fmt.Fprintf(stdout, "machine %s, mode: %s\n", args[1], modeText(stored))
		return applied(p, "", stdout, stderr)
	case len(args) == 1 && args[0] == "list":
		listed, err := config.LoadMachines(machines)
		if err != nil {
			return fail(err)
		}
		if len(listed) == 0 {
			_, _ = fmt.Fprintln(stdout, "no machine tokens")
			return 0
		}
		names := make([]string, 0, len(listed))
		for name := range listed {
			names = append(names, name)
		}
		sort.Strings(names)
		// Last use is the daemon's record; one it cannot read is shown as never rather than failing the list.
		used, _ := config.LoadUsed(config.UsedPath(p.Token))
		now := time.Now()
		for _, name := range names {
			m := listed[name]
			last := lastUsed(used[name], m.SHA256, now)
			if m.Until != "" {
				_, _ = fmt.Fprintf(stdout, "%s  since %s  (the previous hub token, until %s)  %s\n", name, m.Created, m.Until, last)
				continue
			}
			_, _ = fmt.Fprintf(stdout, "%s  since %s  mode: %s  %s\n", name, m.Created, modeText(m.Mode), last)
		}
		return 0
	case len(args) == 2 && args[0] == "revoke":
		had, err := config.RevokeMachine(machines, args[1])
		if err != nil {
			return fail(err)
		}
		if !had {
			return fail(errors.New("no token for machine " + args[1]))
		}
		_, _ = fmt.Fprintln(stdout, "revoked the token of machine", args[1])
		return applied(p, "", stdout, stderr)
	}
	_, _ = fmt.Fprintln(stderr, subcommandUsage)
	return 2
}

// addMode turns the flags after `mairc token add <machine>` into a mode as config.ParseMode reads it. known is
// false for anything but nothing, --read-only or --send-to <names>.
func addMode(flags []string) (mode string, known bool) {
	switch {
	case len(flags) == 0:
		return "", true
	case len(flags) == 1 && flags[0] == "--read-only":
		return config.ModeRead, true
	case len(flags) == 2 && flags[0] == "--send-to":
		return config.ModePM + flags[1], true
	}
	return "", false
}

// lastUsed shows when a machine token was last used, as the daemon recorded it: "never used", or its age in
// whole minutes under an hour, whole hours under two days, else whole days. A use recorded for another token of
// the same machine (one revoked and made again) is not this token's.
func lastUsed(use config.Use, hash string, now time.Time) string {
	at, err := time.Parse(time.RFC3339, use.At)
	if use.SHA256 != hash || err != nil {
		return "never used"
	}
	age := max(now.Sub(at), 0)
	switch {
	case age < time.Hour:
		return fmt.Sprintf("last used %dm ago", int(age/time.Minute))
	case age < 48*time.Hour:
		return fmt.Sprintf("last used %dh ago", int(age/time.Hour))
	}
	return fmt.Sprintf("last used %dd ago", int(age/(24*time.Hour)))
}

// modeText shows a stored mode as `mairc token mode` takes it: full, read or send-to <names>.
func modeText(stored string) string {
	if names, found := strings.CutPrefix(stored, config.ModePM); found {
		return "send-to " + names
	}
	if stored == "" {
		return config.ModeFull
	}
	return stored
}

// applied asks the running daemon to read the tokens again and says whether the change is in force. present is the
// token to ask with: the old hub token after a rotation (the daemon does not know the new one yet), or "" for the
// current one.
func applied(p config.Paths, present string, stdout, stderr io.Writer) int {
	var err error
	if present != "" {
		err = reloadWith(p, present)
	} else {
		err = reload(p)
	}
	switch {
	case err == nil:
		_, _ = fmt.Fprintln(stdout, "in force: the running daemon has reloaded its tokens")
		return 0
	case errors.Is(err, errNotRunning):
		_, _ = fmt.Fprintln(stdout, "no daemon is running: the change takes effect when one starts")
		return 0
	}
	_, _ = fmt.Fprintln(stderr, "mairc token: written, but the daemon did not reload:", err)
	return 1
}
