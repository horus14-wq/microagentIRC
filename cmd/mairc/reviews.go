package main

import (
	"bytes"
	"context"
	"encoding/json"
	"errors"
	"flag"
	"fmt"
	"io"
	"net/http"
	"strings"
	"time"
	"unicode"
	"unicode/utf8"

	"github.com/horus14-wq/microagentIRC/internal/config"
	"github.com/horus14-wq/microagentIRC/internal/core"
	"github.com/horus14-wq/microagentIRC/internal/names"
)

const reviewUsage = "usage: mairc review inbox | status --id ID | request --to NAME --op ID [--ttl SECONDS] TEXT | respond --id ID --revision N --state STATE --op ID [TEXT] | cancel --id ID --revision N --op ID (review key on stdin)"

type reviewFailure int

func (f reviewFailure) Error() string {
	if f == 0 {
		return "review connection failed or response incomplete"
	}
	return fmt.Sprintf("review request refused (%d)", f)
}

func (f reviewFailure) exitCode() int {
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

func reviewHex(s string, length int) bool {
	if len(s) != length {
		return false
	}
	for _, c := range s {
		if (c < '0' || c > '9') && (c < 'a' || c > 'f') {
			return false
		}
	}
	return true
}

func reviewOp(s string) bool {
	if len(s) < 1 || len(s) > 64 {
		return false
	}
	for _, c := range s {
		isLetter := c >= 'a' && c <= 'z' || c >= 'A' && c <= 'Z'
		isDigit := c >= '0' && c <= '9'
		if !isLetter && !isDigit && !strings.ContainsRune("-_.:", c) {
			return false
		}
	}
	return true
}

func reviewText(s string, optional bool) bool {
	if s == "" {
		return optional
	}
	if strings.TrimSpace(s) == "" || !utf8.ValidString(s) || utf8.RuneCountInString(s) > 256 {
		return false
	}
	for _, c := range s {
		if !unicode.IsPrint(c) {
			return false
		}
	}
	return true
}

func reviewArgs(args []string) (map[string]any, bool) {
	if len(args) == 0 {
		return nil, false
	}
	fs := flag.NewFlagSet("review", flag.ContinueOnError)
	fs.SetOutput(io.Discard)
	id := fs.String("id", "", "")
	to := fs.String("to", "", "")
	op := fs.String("op", "", "")
	state := fs.String("state", "", "")
	revision := fs.Int64("revision", 0, "")
	ttl := fs.Int64("ttl", 3600, "")
	if fs.Parse(args[1:]) != nil {
		return nil, false
	}
	validFlags := map[string]string{
		"inbox": "", "status": ",id,", "request": ",to,op,ttl,",
		"respond": ",id,revision,state,op,", "cancel": ",id,revision,op,",
	}
	allowed, known := validFlags[args[0]]
	if !known {
		return nil, false
	}
	valid := true
	fs.Visit(func(f *flag.Flag) {
		if !strings.Contains(allowed, ","+f.Name+",") {
			valid = false
		}
	})
	if !valid {
		return nil, false
	}
	request := map[string]any{"action": args[0]}
	switch args[0] {
	case "inbox":
		return request, fs.NArg() == 0
	case "status":
		request["id"] = *id
		return request, fs.NArg() == 0 && reviewHex(*id, 32)
	case "request":
		request["to"], request["op"], request["ttl"], request["text"] = *to, *op, *ttl, fs.Arg(0)
		return request, fs.NArg() == 1 && names.Valid(*to) && reviewOp(*op) && *ttl >= 1 && *ttl <= 86400 && reviewText(fs.Arg(0), false)
	case "respond", "cancel":
		request["id"], request["revision"], request["op"] = *id, *revision, *op
		if !reviewHex(*id, 32) || *revision < 1 || !reviewOp(*op) {
			return nil, false
		}
		if args[0] == "cancel" {
			return request, fs.NArg() == 0
		}
		request["state"] = *state
		if fs.NArg() == 1 {
			request["text"] = fs.Arg(0)
		}
		return request, fs.NArg() <= 1 && reviewText(fs.Arg(0), true) && (*state == "accepted" || *state == "declined" || *state == "progress" || *state == "completed" || *state == "failed")
	}
	return nil, false
}

func runReview(args []string, getenv func(string) string, stdin io.Reader, stdout, stderr io.Writer) int {
	input, ok := reviewArgs(args)
	if !ok {
		_, _ = fmt.Fprintln(stderr, reviewUsage)
		return 2
	}
	secret, err := io.ReadAll(io.LimitReader(stdin, 67))
	key := strings.TrimSpace(string(secret))
	if err != nil || len(secret) > 66 || !reviewHex(key, 64) {
		_, _ = fmt.Fprintln(stderr, "expected a private review key on stdin")
		return 2
	}
	ctx, cancel := context.WithTimeout(context.Background(), 5*time.Second)
	defer cancel()
	page, err := requestReview(ctx, getenv, key, input)
	if err != nil {
		_, _ = fmt.Fprintln(stderr, err)
		if failure, ok := errors.AsType[reviewFailure](err); ok {
			return failure.exitCode()
		}
		return 1
	}
	if json.NewEncoder(stdout).Encode(page) != nil {
		return 1
	}
	return 0
}

func requestReview(ctx context.Context, getenv func(string) string, key string, input map[string]any) (core.ReviewPage, error) {
	var page core.ReviewPage
	paths, err := config.ResolvePaths(getenv)
	if err != nil {
		return page, err
	}
	settings, err := config.Load(paths.Config)
	if err != nil {
		return page, err
	}
	token, err := config.ReadToken(paths.Token)
	if err != nil {
		return page, err
	}
	body, err := json.Marshal(input)
	if err != nil {
		return page, err
	}
	req, err := http.NewRequestWithContext(ctx, http.MethodPost, config.BaseURL(settings)+"/v1/reviews", bytes.NewReader(body))
	if err != nil {
		return page, err
	}
	req.Header.Set("Content-Type", "application/json")
	req.Header.Set("Authorization", "Bearer "+token)
	req.Header.Set("X-Mairc-Review", key)
	client := http.Client{Transport: &http.Transport{Proxy: nil, DisableKeepAlives: true}, CheckRedirect: func(*http.Request, []*http.Request) error { return http.ErrUseLastResponse }}
	resp, err := client.Do(req) // #nosec G704 -- configured target, fixed path, no redirects or proxies
	if err != nil {
		return page, reviewFailure(0)
	}
	defer func() { _ = resp.Body.Close() }()
	if resp.StatusCode != http.StatusOK {
		return page, reviewFailure(resp.StatusCode)
	}
	// A full inbox can contain 100 reviews with two 256-rune strings each.
	raw, err := io.ReadAll(io.LimitReader(resp.Body, 512<<10+1))
	if err != nil || len(raw) > 512<<10 || json.Unmarshal(raw, &page) != nil || page.Items == nil {
		return page, reviewFailure(0)
	}
	for _, item := range page.Items {
		if !reviewHex(item.ID, 32) || item.Revision < 1 {
			return core.ReviewPage{}, reviewFailure(0)
		}
	}
	if input["action"] != "inbox" {
		if len(page.Items) != 1 {
			return core.ReviewPage{}, reviewFailure(0)
		}
		if id, ok := input["id"].(string); ok && page.Items[0].ID != id {
			return core.ReviewPage{}, reviewFailure(0)
		}
	}
	return page, nil
}
