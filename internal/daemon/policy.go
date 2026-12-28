package daemon

import (
	"context"
	"errors"
	"net/http"
	"slices"
	"sync"
	"time"

	"github.com/horus14-wq/microagentIRC/internal/core"
)

// A manifest only narrows the machine token file. The administrative hub token
// remains available to recover from a mistaken or empty assignment.
func (t tokens) scoped() tokens {
	if t.policies == nil {
		return t
	}
	machines := make(map[string]string)
	limits := make(map[string]core.SendLimit)
	for hash, name := range t.machines {
		role := t.policies[name]
		if role == nil {
			continue
		}
		limit := t.limits[name]
		limit.Policy = role
		limits[name] = limit
		machines[hash] = name
	}
	t.machines, t.limits = machines, limits
	return t
}

// Only a policy error leaves a complete, validated set of credentials.
type policyLoadError struct{ error }

// Serialize timer and manual reloads. A broken manifest must not drop existing
// restrictions or prevent a separate credential revocation from taking effect.
func (s *server) refreshTokens() error {
	s.refreshMu.Lock()
	defer s.refreshMu.Unlock()
	t, err := s.loadTokens()
	if _, ok := errors.AsType[*policyLoadError](err); err != nil && !ok {
		return err
	}
	s.authMu.RLock()
	previous := s.policies
	s.authMu.RUnlock()
	if previous != nil && t.policies == nil && err == nil {
		err = errors.New("policy.json missing, keeping the last valid policy")
	}
	if err != nil {
		t.policies = previous
	}
	s.setTokens(t)
	return err
}

// Equivalent reloads keep subscriptions open. Any role change makes a stream
// reconnect under its new filters before receiving another event.
func sameRole(a, b *core.MachinePolicy) bool {
	if a == nil || b == nil {
		return a == b
	}
	return a.Role == b.Role && a.Send == b.Send && a.MaxRecipients == b.MaxRecipients &&
		a.SendsPerMinute == b.SendsPerMinute && a.Notices == b.Notices && a.Reviews == b.Reviews &&
		slices.Equal(a.Rooms, b.Rooms) && slices.Equal(a.Recipients, b.Recipients)
}

// A fixed minute window is shared across sessions, destinations and token
// rotations of the same machine. It is intentionally local to this daemon.
type sendBudgets struct {
	mu     sync.Mutex
	minute int64
	counts map[string]int
}

func (b *sendBudgets) reserve(machine string, maxSends int, now time.Time) (func(bool), error) {
	b.mu.Lock()
	defer b.mu.Unlock()
	minute := now.Unix() / 60
	if b.counts == nil || b.minute != minute {
		b.counts = make(map[string]int)
		b.minute = minute
	}
	if b.counts[machine] >= maxSends {
		return nil, core.ErrSendBudget
	}
	b.counts[machine]++
	var once sync.Once
	return func(accepted bool) {
		once.Do(func() {
			if !accepted {
				b.mu.Lock()
				defer b.mu.Unlock()
				if b.minute == minute {
					b.counts[machine]--
				}
			}
		})
	}, nil
}

func (s *server) scopedContext(ctx context.Context, machine, path string, role *core.MachinePolicy) context.Context {
	ctx = core.WithPolicy(ctx, role)
	ctx = core.WithDenialRecorder(ctx, func() { s.noteRefused(path, http.StatusForbidden, "machine:"+machine) })
	if role.SendsPerMinute == 0 {
		return ctx
	}
	return core.WithSendReservation(ctx, func() (func(bool), error) {
		finish, err := s.budgets.reserve(machine, role.SendsPerMinute, s.clock.Now())
		if err != nil {
			s.noteRefused(path, http.StatusTooManyRequests, "machine:"+machine)
		}
		return finish, err
	})
}
