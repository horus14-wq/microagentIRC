package core

import (
	"context"
	"errors"
	"slices"
)

// MachinePolicy is one immutable, validated role assigned to an authenticated machine.
type MachinePolicy struct {
	Role           string
	Rooms          []string // Bare room keys, empty grants no room access.
	Send           string   // none, rooms, private or both.
	Recipients     []string // Nil allows any PM recipient permitted by the token mode.
	MaxRecipients  int
	SendsPerMinute int // Zero leaves only the existing cooldowns.
	Notices        bool
	Reviews        bool // Allow private peer reviews, subject to PM permissions.
}

// ErrRoomDenied is independent of whether a particular room exists.
var ErrRoomDenied = errors.New("room not allowed")

// ErrSendBudget indicates that the machine has used its current minute's send allowance.
var ErrSendBudget = errors.New("send budget exhausted")

// AllowsRoom checks a normalized room key. A nil policy leaves rooms unrestricted.
func (p *MachinePolicy) AllowsRoom(key string) bool {
	return p == nil || slices.Contains(p.Rooms, key)
}

// CanSendPrivate reports whether the role permits PMs, subject to its recipient rules.
func (p *MachinePolicy) CanSendPrivate() bool {
	return p == nil || p.Send == "private" || p.Send == "both"
}

// CanSendRooms reports whether the role permits public sends in any allowed room.
func (p *MachinePolicy) CanSendRooms() bool {
	return p == nil || (len(p.Rooms) > 0 && (p.Send == "rooms" || p.Send == "both"))
}

type (
	policyKey      struct{}
	reservationKey struct{}
	denialKey      struct{}
)

// WithDenialRecorder attaches a callback to audit policy refusals without recording message contents.
func WithDenialRecorder(ctx context.Context, record func()) context.Context {
	return context.WithValue(ctx, denialKey{}, record)
}

// RecordDenial records a refused operation when the daemon provides a policy audit sink.
func RecordDenial(ctx context.Context) {
	if record, _ := ctx.Value(denialKey{}).(func()); record != nil {
		record()
	}
}

// WithPolicy scopes chat reads and writes to the authenticated request's immutable role.
func WithPolicy(ctx context.Context, p *MachinePolicy) context.Context {
	return context.WithValue(ctx, policyKey{}, p)
}

// PolicyFrom returns the request's role or nil for unrestricted access.
func PolicyFrom(ctx context.Context) *MachinePolicy {
	p, _ := ctx.Value(policyKey{}).(*MachinePolicy)
	return p
}

// WithSendReservation attaches a daemon-owned budget check to the current request.
func WithSendReservation(ctx context.Context, reserve func() (func(bool), error)) context.Context {
	return context.WithValue(ctx, reservationKey{}, reserve)
}

// ReserveSend reserves one message after retry lookup. Finish with true after commit or false
// on failure. The first call to finish wins. ErrSendBudget refuses a new send at capacity.
func ReserveSend(ctx context.Context) (func(bool), error) {
	reserve, _ := ctx.Value(reservationKey{}).(func() (func(bool), error))
	if reserve == nil {
		return func(bool) {}, nil
	}
	return reserve()
}
