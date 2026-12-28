package main

import (
	"bytes"
	"context"
	"encoding/hex"
	"encoding/json"
	"errors"
	"flag"
	"fmt"
	"io"
	"net/http"
	"strings"
	"time"
	"unicode"

	"github.com/horus14-wq/microagentIRC/internal/config"
	"github.com/horus14-wq/microagentIRC/internal/core"
)

const noticeUsage = "usage: mairc notify --status STATE --update ID SUMMARY | mairc notify --check | mairc inbox [--cursor N | --hook | --ack ID | --revoke JOB] (credential on stdin)"

type noticeFailure int

func (f noticeFailure) Error() string {
	if f == 0 {
		return "notice connection failed or response incomplete"
	}
	return fmt.Sprintf("notice request refused (%d)", f)
}

func (f noticeFailure) exitCode() int {
	switch {
	case f == http.StatusNotFound:
		return 3
	case f == http.StatusConflict:
		return 4
	case f == http.StatusTooManyRequests:
		return 5
	case f == 0 || f == http.StatusRequestTimeout || f >= 500:
		return 75
	case f >= 400:
		return 6
	default:
		return 1
	}
}

func noticeArgs(args []string) (map[string]any, bool) {
	fs := flag.NewFlagSet(args[0], flag.ContinueOnError)
	fs.SetOutput(io.Discard)
	if args[0] == "notify" {
		state := fs.String("status", "", "")
		id := fs.String("update", "", "")
		check := fs.Bool("check", false, "")
		if fs.Parse(args[1:]) != nil {
			return nil, false
		}
		if *check {
			return map[string]any{"action": "status"}, fs.NArg() == 0 && fs.NFlag() == 1
		}
		return map[string]any{"action": "report", "state": *state, "update": *id, "summary": fs.Arg(0)}, fs.NArg() == 1 && *state != "" && *id != ""
	}
	cursor := fs.Int64("cursor", 0, "")
	ack := fs.Int64("ack", 0, "")
	hook := fs.Bool("hook", false, "")
	revoke := fs.String("revoke", "", "")
	if fs.Parse(args[1:]) != nil || fs.NArg() != 0 || fs.NFlag() > 1 || *cursor < 0 {
		return nil, false
	}
	var option string
	fs.Visit(func(f *flag.Flag) { option = f.Name })
	switch option {
	case "hook":
		return map[string]any{"action": "hook"}, *hook
	case "ack":
		return map[string]any{"action": "ack", "cursor": *ack}, *ack > 0
	case "revoke":
		return map[string]any{"action": "revoke", "job": *revoke}, *revoke != ""
	default:
		return map[string]any{"action": "poll", "cursor": *cursor}, true
	}
}

// Credentials arrive via a pipe. Producers never open the chat token file.
func runNotice(args []string, getenv func(string) string, stdin io.Reader, stdout, stderr io.Writer) int {
	input, ok := noticeArgs(args)
	if !ok {
		_, _ = fmt.Fprintln(stderr, noticeUsage)
		return 2
	}
	secret, err := io.ReadAll(io.LimitReader(stdin, 67))
	key := strings.TrimSpace(string(secret))
	_, decodeErr := hex.DecodeString(key)
	if err != nil || decodeErr != nil || len(key) != 64 || len(secret) > 66 {
		_, _ = fmt.Fprintln(stderr, "expected a private notice credential on stdin")
		return 2
	}
	ctx, cancel := context.WithTimeout(context.Background(), 5*time.Second)
	defer cancel()
	page, err := requestNotice(ctx, getenv, key, args[0] == "notify", input)
	if err != nil {
		_, _ = fmt.Fprintln(stderr, err)
		if failure, ok := errors.AsType[noticeFailure](err); ok {
			return failure.exitCode()
		}
		return 1
	}
	if input["action"] == "hook" {
		for _, item := range page.Items {
			// An automatic hook must not inject free text or a producer-chosen
			// update label into the recipient's context.
			switch item.State {
			case "progress", "completed", "failed", "cancelled":
			default:
				continue
			}
			line := fmt.Sprintf("irc: notice (untrusted) job=%s state=%s id=%d", item.Job, item.State, item.ID)
			_, _ = fmt.Fprintln(stdout, strings.Map(func(r rune) rune {
				if !unicode.IsPrint(r) {
					return ' '
				}
				return r
			}, line))
		}
		return 0
	}
	if json.NewEncoder(stdout).Encode(page) != nil {
		return 1
	}
	return 0
}

func checkNotices(getenv func(string) string, stdout, stderr io.Writer) int {
	ctx, cancel := context.WithTimeout(context.Background(), 5*time.Second)
	defer cancel()
	p, err := requestNotice(ctx, getenv, "", false, map[string]any{"action": "check"})
	if errors.Is(err, noticeFailure(http.StatusForbidden)) {
		_, _ = fmt.Fprintln(stderr, "private notices disabled for this token")
		return 1
	}
	if err != nil || p.Version != 1 {
		_, _ = fmt.Fprintln(stderr, "private notices unavailable")
		return 1
	}
	_, _ = fmt.Fprintln(stdout, "private notices v1 available (dry run)")
	return 0
}

func requestNotice(ctx context.Context, getenv func(string) string, key string, producer bool, input map[string]any) (core.NoticePage, error) {
	var result core.NoticePage
	paths, err := config.ResolvePaths(getenv)
	if err != nil {
		return result, err
	}
	settings, err := config.Load(paths.Config)
	if err != nil {
		return result, err
	}
	body, err := json.Marshal(input)
	if err != nil {
		return result, err
	}
	req, err := http.NewRequestWithContext(ctx, http.MethodPost, config.BaseURL(settings)+"/v1/notices", bytes.NewReader(body))
	if err != nil {
		return result, err
	}
	req.Header.Set("Content-Type", "application/json")
	if producer {
		req.Header.Set("Authorization", "Notice "+key)
	} else {
		token, readErr := config.ReadToken(paths.Token)
		if readErr != nil {
			return result, readErr
		}
		req.Header.Set("Authorization", "Bearer "+token)
		if key != "" {
			req.Header.Set("X-Mairc-Inbox", key)
		}
	}
	client := http.Client{Transport: &http.Transport{Proxy: nil, DisableKeepAlives: true}, CheckRedirect: func(*http.Request, []*http.Request) error { return http.ErrUseLastResponse }}
	resp, err := client.Do(req) // #nosec G704 -- validated local config, fixed path, no redirects or proxies
	if err != nil {
		return result, noticeFailure(0)
	}
	defer func() { _ = resp.Body.Close() }()
	if resp.StatusCode != http.StatusOK {
		return result, noticeFailure(resp.StatusCode)
	}
	err = json.NewDecoder(io.LimitReader(resp.Body, 64<<10)).Decode(&result)
	if err != nil || result.Items == nil {
		return result, noticeFailure(0)
	}
	return result, nil
}
