package store

import (
	"errors"
	"fmt"
	"path/filepath"
	"testing"
	"time"

	"github.com/horus14-wq/microagentIRC/internal/core"
)

func reviewCommand(owner, action string) core.ReviewCommand {
	return core.ReviewCommand{
		Action: action, Owner: owner, Issuer: "issuer:" + owner, Now: start().UnixMilli(),
		Allow: func(string, string) bool { return true },
	}
}

func applyReview(t *testing.T, s *Store, c core.ReviewCommand) []core.Review {
	t.Helper()
	p, err := s.ApplyReview(t.Context(), c)
	must(t, err)
	switch c.Action {
	case "inbox":
		if p.Items != nil {
			return p.Items
		}
	case "bind", "bound":
		if p.Items != nil && len(p.Items) == 0 {
			return p.Items
		}
	default:
		if len(p.Items) == 1 {
			return p.Items
		}
	}
	t.Fatalf("%s: %+v", c.Action, p)
	return nil
}

func refuseReview(t *testing.T, s *Store, c core.ReviewCommand, want error) {
	t.Helper()
	p, err := s.ApplyReview(t.Context(), c)
	if !errors.Is(err, want) || len(p.Items) != 0 {
		t.Fatalf("%s: %+v %v, want %v without data", c.Action, p, err, want)
	}
}

func invite(t *testing.T, s *Store) core.ReviewCommand {
	t.Helper()
	for _, name := range []string{"fox", "owl"} {
		c := reviewCommand(name, "bind")
		c.Name, c.Seat = name, "seat-"+name
		must(t, s.UpsertAgent(t.Context(), name, c.Seat, start()))
		if len(applyReview(t, s, c)) != 0 {
			t.Fatal("bind returned work")
		}
	}
	c := reviewCommand("fox", "request")
	c.Op, c.To, c.Text, c.TTL = "invite", "OWL", "Review the patch", 60
	return c
}

func TestReviewDurableReplay(t *testing.T) {
	ctx := t.Context()
	path := filepath.Join(t.TempDir(), "reviews.db")
	s, err := Open(ctx, path)
	must(t, err)
	req := invite(t, s)
	first := applyReview(t, s, req)[0]
	if len(first.ID) != 32 || first.State != "pending" || first.Revision != 1 || first.From != "fox" || first.To != "owl" || first.DeadlineMS != req.Now+60000 {
		t.Fatalf("invitation: %+v", first)
	}
	reply := reviewCommand("owl", "respond")
	reply.ID, reply.Op, reply.Revision, reply.State = first.ID, "accept", 1, "accepted"
	accepted := applyReview(t, s, reply)[0]
	progress := reply
	progress.Op, progress.Revision, progress.State, progress.Text = "step", 2, "progress", "Checked tests"
	got := applyReview(t, s, progress)[0]
	if got.State != "accepted" || got.Revision != 3 || got.Reply != progress.Text {
		t.Fatalf("progress: %+v", got)
	}
	cancel := reviewCommand("fox", "cancel")
	cancel.Op, cancel.ID, cancel.Revision = "stop", first.ID, 2
	refuseReview(t, s, cancel, core.ErrConflict)
	cancel.Revision = 3
	stopped := applyReview(t, s, cancel)[0]
	if stopped.State != "cancelled" || stopped.Revision != 4 {
		t.Fatalf("cancel: %+v", stopped)
	}
	must(t, s.Close())
	s, err = Open(ctx, path)
	must(t, err)
	t.Cleanup(func() { _ = s.Close() })
	for _, tc := range []struct {
		c    core.ReviewCommand
		want core.Review
	}{{req, first}, {reply, accepted}, {progress, got}, {cancel, stopped}} {
		c := tc.c
		c.Now += 1000
		if replay := applyReview(t, s, c)[0]; replay != tc.want {
			t.Fatalf("%s replay: %+v want %+v", c.Action, replay, tc.want)
		}
		c.Text = "different"
		refuseReview(t, s, c, core.ErrConflict)
	}
	if items := applyReview(t, s, reviewCommand("owl", "inbox")); len(items) != 0 {
		t.Fatalf("cancelled inbox: %v", items)
	}
	status := reviewCommand("owl", "status")
	status.ID = first.ID
	if r := applyReview(t, s, status)[0]; r != stopped {
		t.Fatalf("status: %+v", r)
	}
	status.Now = stopped.UpdatedMS + core.ReviewRetentionMS
	refuseReview(t, s, status, core.ErrNoRoute)
	must(t, s.PruneCoordination(ctx, time.UnixMilli(status.Now)))
	var count int
	must(t, s.db.QueryRowContext(ctx, "SELECT count(*) FROM review_operation").Scan(&count))
	if count != 0 {
		t.Fatalf("operation rows after retention: %d", count)
	}
}

func TestReviewTransitions(t *testing.T) {
	for _, terminal := range []string{"declined", "completed", "failed", "expired"} {
		t.Run(terminal, func(t *testing.T) {
			s := memory(t.Context(), t)
			req := invite(t, s)
			first := applyReview(t, s, req)[0]
			c := reviewCommand("owl", "respond")
			c.ID, c.Op, c.Revision, c.State = first.ID, "early", 1, "completed"
			refuseReview(t, s, c, core.ErrConflict)
			c.Op, c.State = "step", "accepted"
			if terminal == "declined" {
				c.State = "declined"
			}
			result := applyReview(t, s, c)[0]
			if terminal != "declined" {
				c.Revision, c.Op, c.State = 2, "finish", terminal
				if terminal == "expired" {
					c.Now, c.State = first.DeadlineMS, "completed"
					refuseReview(t, s, c, core.ErrConflict)
					inbox := reviewCommand("owl", "inbox")
					inbox.Now = c.Now
					if len(applyReview(t, s, inbox)) != 0 {
						t.Fatal("expired item still active")
					}
					c = reviewCommand("fox", "status")
					c.ID, c.Now = first.ID, first.DeadlineMS
				}
				result = applyReview(t, s, c)[0]
			}
			if result.State != terminal || result.UpdatedMS != c.Now {
				t.Fatalf("terminal: %+v", result)
			}
			cancel := reviewCommand("fox", "cancel")
			cancel.ID, cancel.Op, cancel.Revision, cancel.Now = result.ID, "late", result.Revision, c.Now
			refuseReview(t, s, cancel, core.ErrConflict)
			for _, action := range []string{"task_status", "task_cancel"} {
				task := reviewCommand("fox", action)
				task.ID, task.Now = result.ID, c.Now+1
				if got := applyReview(t, s, task)[0]; got != result {
					t.Fatalf("%s returned %+v, want unchanged %+v", action, got, result)
				}
			}
			if terminal == "expired" {
				var state string
				must(t, s.db.QueryRowContext(t.Context(), "SELECT state FROM review_request WHERE id=?", result.ID).Scan(&state))
				if state != "accepted" {
					t.Fatalf("task action persisted projected expiry as %q", state)
				}
			}
		})
	}
}

func TestReviewAuthorization(t *testing.T) {
	s := memory(t.Context(), t)
	req := invite(t, s)
	self := req
	self.To = "fox"
	refuseReview(t, s, self, core.ErrReviewDenied)
	bad := req
	bad.Allow = func(issuer, peer string) bool { return issuer == "issuer:fox" && peer == "owl" }
	refuseReview(t, s, bad, core.ErrReviewDenied)
	r := applyReview(t, s, req)[0]
	refuseReview(t, s, bad, core.ErrReviewDenied)
	for _, owner := range []string{"fox", "owl", "cat"} {
		c := reviewCommand(owner, "status")
		c.ID = r.ID
		if owner == "cat" {
			refuseReview(t, s, c, core.ErrNoRoute)
			continue
		}
		if got := applyReview(t, s, c)[0]; got != r {
			t.Fatalf("status for %s: %v", owner, got)
		}
		c.Issuer = "replacement"
		refuseReview(t, s, c, core.ErrNoRoute)
		c.Issuer = "issuer:" + owner
		c.Allow = func(string, string) bool { return false }
		refuseReview(t, s, c, core.ErrReviewDenied)
		c = reviewCommand(owner, "cancel")
		c.ID, c.Revision, c.Op = r.ID, 1, "wrong"
		if owner == "fox" {
			c.Action, c.State = "respond", "accepted"
		}
		refuseReview(t, s, c, core.ErrReviewDenied)
	}
	inbox := reviewCommand("owl", "inbox")
	inbox.Allow = func(string, string) bool { return false }
	if len(applyReview(t, s, inbox)) != 0 {
		t.Fatal("policy hid no work")
	}
	for range 2 {
		if got := applyReview(t, s, reviewCommand("owl", "inbox")); len(got) != 1 || got[0] != r {
			t.Fatalf("inbox: %v", got)
		}
	}
}

func TestReviewRevocation(t *testing.T) {
	for _, action := range []string{"release", "forget"} {
		t.Run(action, func(t *testing.T) {
			ctx := t.Context()
			s := memory(ctx, t)
			req := invite(t, s)
			first := applyReview(t, s, req)[0]
			bind := reviewCommand("new", "bind")
			bind.Name, bind.Seat = "owl", "wrong"
			refuseReview(t, s, bind, core.ErrNoRoute)
			bind.Seat = "seat-owl"
			refuseReview(t, s, bind, core.ErrConflict)
			must(t, s.UpsertAgent(ctx, "cat", "seat-owl", start()))
			next := req
			next.Op = "next"
			refuseReview(t, s, next, core.ErrNoRoute)
			if got := applyReview(t, s, reviewCommand("owl", "inbox")); len(got) != 1 || got[0] != first {
				t.Fatalf("detached: %v", got)
			}
			if action == "release" {
				must(t, s.ReleaseName(ctx, "OWL"))
			} else {
				_, err := s.PruneAgents(ctx, start().Add(time.Second), []string{"fox", "cat"})
				must(t, err)
			}
			must(t, s.UpsertAgent(ctx, "owl", "seat-owl", start()))
			applyReview(t, s, bind)
			refuseReview(t, s, req, core.ErrNoRoute)
			status := reviewCommand("fox", "status")
			status.ID = first.ID
			refuseReview(t, s, status, core.ErrNoRoute)
			if len(applyReview(t, s, reviewCommand("new", "inbox"))) != 0 {
				t.Fatal("released work transferred")
			}
			var clean bool
			must(t, s.db.QueryRowContext(ctx, `SELECT text='' AND reply='' AND requester IS NULL AND reviewer IS NULL AND result IS NULL
 FROM review_request JOIN review_operation ON id=review_id WHERE id=?`, first.ID).Scan(&clean))
			if !clean {
				t.Fatal("revocation kept private content")
			}
			applyReview(t, s, next)
		})
	}
}

func TestReviewBudgetAndRace(t *testing.T) {
	ctx := t.Context()
	s := memory(ctx, t)
	req := invite(t, s)
	denied := core.WithSendReservation(ctx, func() (func(bool), error) { return nil, core.ErrSendBudget })
	if _, err := s.ApplyReview(denied, req); !errors.Is(err, core.ErrSendBudget) {
		t.Fatalf("budget: %v", err)
	}
	var charged []bool
	metered := core.WithSendReservation(ctx, func() (func(bool), error) {
		return func(commit bool) { charged = append(charged, commit) }, nil
	})
	_, err := s.db.ExecContext(ctx, `CREATE TRIGGER fail_journal BEFORE INSERT ON review_operation
 BEGIN SELECT RAISE(ABORT,'injected rollback'); END;`)
	must(t, err)
	if _, err = s.ApplyReview(metered, req); err == nil || len(charged) != 1 || charged[0] {
		t.Fatalf("rollback: %v %v", charged, err)
	}
	_, err = s.db.ExecContext(ctx, "DROP TRIGGER fail_journal")
	must(t, err)
	page, err := s.ApplyReview(metered, req)
	must(t, err)
	if len(charged) != 2 || !charged[1] {
		t.Fatalf("commit: %v", charged)
	}
	_, err = s.ApplyReview(denied, req)
	must(t, err)
	reply := reviewCommand("owl", "respond")
	reply.ID, reply.Revision, reply.Op, reply.State = page.Items[0].ID, 1, "claim", "accepted"
	if _, err = s.ApplyReview(denied, reply); !errors.Is(err, core.ErrSendBudget) {
		t.Fatalf("reply budget: %v", err)
	}
	cancel := reviewCommand("fox", "cancel")
	cancel.ID, cancel.Revision, cancel.Op = reply.ID, 1, "stop"
	results := make(chan error, 2)
	for _, c := range []core.ReviewCommand{reply, cancel} {
		go func() { _, err := s.ApplyReview(ctx, c); results <- err }()
	}
	a, b := <-results, <-results
	wonOnce := a == nil && errors.Is(b, core.ErrConflict) || b == nil && errors.Is(a, core.ErrConflict)
	if !wonOnce {
		t.Fatalf("race: %v %v", a, b)
	}
}

func TestReviewTaskBindingAndAuthorization(t *testing.T) {
	ctx := t.Context()
	s := memory(ctx, t)
	req := invite(t, s)
	first := applyReview(t, s, req)[0]
	bound := reviewCommand("fox", "bound")
	bound.Allow = nil
	applyReview(t, s, bound)
	wrongIssuer := bound
	wrongIssuer.Issuer = "replacement"
	refuseReview(t, s, wrongIssuer, core.ErrNoRoute)
	unknown := bound
	unknown.Owner = "unknown"
	refuseReview(t, s, unknown, core.ErrNoRoute)

	for _, action := range []string{"task_status", "task_cancel"} {
		c := reviewCommand("fox", action)
		c.ID = first.ID
		for _, owner := range []string{"owl", "cat"} {
			other := reviewCommand(owner, action)
			other.ID = first.ID
			other.Allow = nil
			refuseReview(t, s, other, core.ErrNoRoute)
		}
		c.Issuer = "replacement"
		refuseReview(t, s, c, core.ErrNoRoute)
		c.Issuer = bound.Issuer
		c.Allow = nil
		refuseReview(t, s, c, core.ErrReviewDenied)
		c.Allow = func(string, string) bool { return false }
		refuseReview(t, s, c, core.ErrReviewDenied)
		c.Allow = func(issuer, peer string) bool { return issuer == "issuer:fox" && peer == "owl" }
		if action == "task_cancel" {
			refuseReview(t, s, c, core.ErrReviewDenied)
		} else if got := applyReview(t, s, c)[0]; got != first {
			t.Fatalf("task status = %+v, want %+v", got, first)
		}
	}

	must(t, s.ReleaseName(ctx, "fox"))
	refuseReview(t, s, bound, core.ErrNoRoute)
	for _, action := range []string{"task_status", "task_cancel"} {
		c := reviewCommand("fox", action)
		c.ID = first.ID
		refuseReview(t, s, c, core.ErrNoRoute)
	}
}

func TestReviewTaskCancelIsIdempotentWithoutBudgetOrReceipt(t *testing.T) {
	for _, state := range []string{"pending", "accepted"} {
		t.Run(state, func(t *testing.T) {
			ctx := t.Context()
			s := memory(ctx, t)
			current := applyReview(t, s, invite(t, s))[0]
			wantReceipts := 1
			if state == "accepted" {
				reply := reviewCommand("owl", "respond")
				reply.ID, reply.Op, reply.State, reply.Revision, reply.Text =
					current.ID, "accept", "accepted", current.Revision, "I will review this"
				current = applyReview(t, s, reply)[0]
				wantReceipts++
			}
			var reservations int
			denied := core.WithSendReservation(ctx, func() (func(bool), error) {
				reservations++
				return nil, core.ErrSendBudget
			})
			status := reviewCommand("fox", "task_status")
			status.ID = current.ID
			page, err := s.ApplyReview(denied, status)
			must(t, err)
			if len(page.Items) != 1 || page.Items[0] != current {
				t.Fatalf("task status = %+v, want %+v", page, current)
			}
			cancel := reviewCommand("fox", "task_cancel")
			cancel.ID, cancel.Now = current.ID, current.UpdatedMS+1000
			want := current
			want.State, want.Revision, want.UpdatedMS = "cancelled", want.Revision+1, cancel.Now
			for range 2 {
				page, err = s.ApplyReview(denied, cancel)
				must(t, err)
				if len(page.Items) != 1 || page.Items[0] != want {
					t.Fatalf("task cancel = %+v, want %+v", page, want)
				}
				cancel.Now++
			}
			var receipts int
			must(t, s.db.QueryRowContext(ctx, "SELECT count(*) FROM review_operation WHERE review_id=?", current.ID).
				Scan(&receipts))
			if receipts != wantReceipts || reservations != 0 {
				t.Fatalf("receipts = %d, want %d, budget reservations = %d", receipts, wantReceipts, reservations)
			}
			status.Now = want.UpdatedMS + core.ReviewRetentionMS
			refuseReview(t, s, status, core.ErrNoRoute)
		})
	}
}

func TestReviewTaskCancelRacesWithCompletion(t *testing.T) {
	ctx := t.Context()
	s := memory(ctx, t)
	first := applyReview(t, s, invite(t, s))[0]
	reply := reviewCommand("owl", "respond")
	reply.ID, reply.Revision, reply.Op, reply.State = first.ID, 1, "accept", "accepted"
	accepted := applyReview(t, s, reply)[0]
	reply.Revision, reply.Op, reply.State = accepted.Revision, "done", "completed"
	cancel := reviewCommand("fox", "task_cancel")
	cancel.ID = first.ID

	type actionResult struct {
		page core.ReviewPage
		err  error
	}
	startRace := make(chan struct{})
	cancellations := make(chan actionResult, 2)
	completions := make(chan actionResult, 1)
	run := func(c core.ReviewCommand, results chan<- actionResult) {
		<-startRace
		page, err := s.ApplyReview(ctx, c)
		results <- actionResult{page, err}
	}
	go run(cancel, cancellations)
	go run(reply, completions)
	go run(cancel, cancellations)
	close(startRace)

	status := reviewCommand("fox", "task_status")
	status.ID = first.ID
	stopped, replay, completed := <-cancellations, <-cancellations, <-completions
	current := applyReview(t, s, status)[0]
	for _, result := range []actionResult{stopped, replay} {
		if result.err != nil || len(result.page.Items) != 1 || result.page.Items[0] != current {
			t.Fatalf("cancel = %+v, want %+v", result, current)
		}
	}
	if current.Revision != accepted.Revision+1 {
		t.Fatalf("both transitions advanced the review: %+v", current)
	}
	switch current.State {
	case "completed":
		if completed.err != nil || len(completed.page.Items) != 1 || completed.page.Items[0] != current {
			t.Fatalf("completion = %+v, want %+v", completed, current)
		}
	case "cancelled":
		if !errors.Is(completed.err, core.ErrConflict) || len(completed.page.Items) != 0 {
			t.Fatalf("completion after cancellation = %+v", completed)
		}
	default:
		t.Fatalf("review stayed active: %+v", current)
	}
}

func TestReviewQuotas(t *testing.T) {
	s := memory(t.Context(), t)
	c := invite(t, s)
	for i := range 100 {
		c.Op = fmt.Sprintf("request%d", i)
		applyReview(t, s, c)
	}
	c.Op = "overflow"
	refuseReview(t, s, c, core.ErrQuota)
	work := applyReview(t, s, reviewCommand("owl", "inbox"))
	if len(work) != 100 {
		t.Fatalf("inbox size %d", len(work))
	}
	reply := reviewCommand("owl", "respond")
	reply.ID, reply.Op, reply.State, reply.Revision = work[0].ID, "start", "accepted", 1
	applyReview(t, s, reply)
	reply.State = "progress"
	for i := range 20 {
		reply.Op, reply.Revision = fmt.Sprintf("step%d", i), int64(i+2)
		applyReview(t, s, reply)
	}
	reply.Op, reply.Revision = "extra", 22
	refuseReview(t, s, reply, core.ErrQuota)
	reply.State, reply.Op = "completed", "done"
	applyReview(t, s, reply)
	applyReview(t, s, c)
}

func TestReviewRetainedLimit(t *testing.T) {
	ctx := t.Context()
	s := memory(ctx, t)
	c := invite(t, s)
	// Model a full retention window after participant churn. Keep this independent
	// of the much smaller live invitation limit.
	_, err := s.db.ExecContext(ctx, `WITH RECURSIVE ids(n) AS
 (VALUES(1) UNION ALL SELECT n+1 FROM ids WHERE n<4096)
 INSERT INTO review_request(id,text,reply,state,revision,created_ms,updated_ms,deadline_ms,retain_until)
 SELECT printf('%032x',n),'','','revoked',1,0,0,0,? FROM ids`, c.Now+1)
	must(t, err)
	refuseReview(t, s, c, core.ErrQuota)
	c.Now++
	applyReview(t, s, c)
}
