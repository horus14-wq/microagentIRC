package config

import (
	"bytes"
	"encoding/json"
	"errors"
	"fmt"
	"io"
	"os"
	"path/filepath"
	"slices"
	"unicode/utf8"

	"github.com/horus14-wq/microagentIRC/internal/core"
	"github.com/horus14-wq/microagentIRC/internal/names"
)

const maxPolicyBytes = 64 << 10

// PolicyPath returns the path of the optional machine policy beside the installation's token.
func PolicyPath(tokenPath string) string {
	return filepath.Join(filepath.Dir(tokenPath), "policy.json")
}

// LoadPolicy reads optional machine permissions from policy.json beside the installation's token.
// It returns nil if there is no file and a non-nil map for every valid policy, including an empty policy.
// Policies are read-only snapshots shared by machines with the same role. Invalid files return an error.
func LoadPolicy(tokenPath string) (map[string]*core.MachinePolicy, error) {
	path := PolicyPath(tokenPath)
	info, err := os.Lstat(path)
	if errors.Is(err, os.ErrNotExist) {
		return nil, nil
	}
	if err != nil {
		return nil, fmt.Errorf("policy: %w", err)
	}
	if info.Mode()&os.ModeSymlink != 0 {
		// A configured link with a missing target is a read error, not an absent policy.
		info, err = os.Stat(path)
		if err != nil {
			return nil, fmt.Errorf("policy: %w", err)
		}
	}
	if !info.Mode().IsRegular() {
		return nil, errors.New("policy: expected a regular file")
	}
	f, err := os.Open(path) // #nosec G304 -- policy.json belongs to the caller's installation
	if err != nil {
		return nil, fmt.Errorf("policy: %w", err)
	}
	defer func() { _ = f.Close() }()
	raw, err := io.ReadAll(io.LimitReader(f, maxPolicyBytes+1))
	if err != nil {
		return nil, fmt.Errorf("policy: %w", err)
	}
	if len(raw) > maxPolicyBytes {
		return nil, errors.New("policy: file exceeds 64 KiB")
	}
	if !utf8.Valid(raw) {
		return nil, errors.New("policy: invalid UTF-8")
	}
	return decodePolicy(raw)
}

func decodePolicy(raw []byte) (map[string]*core.MachinePolicy, error) {
	fields, err := policyObject(raw, "version", "roles", "machines")
	if err != nil {
		return nil, fmt.Errorf("policy: %w", err)
	}
	version := 0
	if json.Unmarshal(fields["version"], &version) != nil || version != 1 {
		return nil, errors.New("policy: version must be 1")
	}
	roleFields, err := policyObject(fields["roles"])
	if err != nil {
		return nil, fmt.Errorf("policy: roles: %w", err)
	}
	roles := make(map[string]*core.MachinePolicy, len(roleFields))
	for role, raw := range roleFields {
		if !validPolicyRole(role) {
			return nil, errors.New("policy: invalid role name")
		}
		policy, err := decodePolicyRole(role, raw)
		if err != nil {
			return nil, fmt.Errorf("policy: role %s: %w", role, err)
		}
		roles[role] = policy
	}
	machines, err := policyObject(fields["machines"])
	if err != nil {
		return nil, fmt.Errorf("policy: machines: %w", err)
	}
	out := make(map[string]*core.MachinePolicy, len(machines))
	for machine, raw := range machines {
		if !ValidMachine(machine) {
			return nil, errors.New("policy: invalid machine name")
		}
		var role string
		if json.Unmarshal(raw, &role) != nil || roles[role] == nil {
			return nil, fmt.Errorf("policy: machine %s: expected a defined role", machine)
		}
		out[machine] = roles[role]
	}
	return out, nil
}

func validPolicyRole(role string) bool {
	if len(role) == 0 || len(role) > 32 || role[0] < 'a' || role[0] > 'z' {
		return false
	}
	for i := 1; i < len(role); i++ {
		c := role[i]
		if (c < 'a' || c > 'z') && (c < '0' || c > '9') && c != '-' && c != '_' {
			return false
		}
	}
	return true
}

func decodePolicyRole(role string, raw []byte) (*core.MachinePolicy, error) {
	fields, err := policyObject(raw, "rooms", "send", "recipients", "max_recipients", "sends_per_minute", "notices", "reviews")
	if err != nil {
		return nil, err
	}
	var spec struct {
		Rooms          []string `json:"rooms"`
		Send           string   `json:"send"`
		Recipients     []string `json:"recipients"`
		MaxRecipients  int      `json:"max_recipients"`
		SendsPerMinute int      `json:"sends_per_minute"`
		Notices        bool     `json:"notices"`
		Reviews        bool     `json:"reviews"`
	}
	spec.MaxRecipients = core.MaxRecipients
	if err := json.Unmarshal(raw, &spec); err != nil {
		return nil, errors.New("invalid field type")
	}
	if spec.Rooms == nil || !normalizePolicyNames(spec.Rooms, core.ValidRoom, core.RoomKey) {
		return nil, errors.New("rooms must list unique room names")
	}
	switch spec.Send {
	case "none", "private", "rooms", "both":
	default:
		return nil, errors.New("send must be none, private, rooms or both")
	}
	if _, present := fields["recipients"]; present &&
		(len(spec.Recipients) == 0 || !normalizePolicyNames(spec.Recipients, names.Valid, names.Key)) {
		return nil, errors.New("recipients must list one or more unique agent names")
	}
	if spec.MaxRecipients < 1 || spec.MaxRecipients > core.MaxRecipients {
		return nil, fmt.Errorf("max_recipients must be between 1 and %d", core.MaxRecipients)
	}
	if spec.SendsPerMinute < 0 {
		return nil, errors.New("sends_per_minute must be nonnegative")
	}
	return &core.MachinePolicy{
		Role: role, Rooms: spec.Rooms, Send: spec.Send, Recipients: spec.Recipients,
		MaxRecipients: spec.MaxRecipients, SendsPerMinute: spec.SendsPerMinute, Notices: spec.Notices,
		Reviews: spec.Reviews,
	}, nil
}

func normalizePolicyNames(values []string, valid func(string) bool, key func(string) string) bool {
	seen := make(map[string]bool, len(values))
	for i, value := range values {
		if !valid(value) {
			return false
		}
		value = key(value)
		if seen[value] {
			return false
		}
		seen[value] = true
		values[i] = value
	}
	return true
}

// Object keys must be exact and unique before typed decoding. Unknown and null values could otherwise
// become permissive defaults. The remaining schema values are scalars or arrays of strings.
func policyObject(raw []byte, allowed ...string) (map[string]json.RawMessage, error) {
	dec := json.NewDecoder(bytes.NewReader(raw))
	token, err := dec.Token()
	if err != nil || token != json.Delim('{') {
		return nil, errors.New("expected a JSON object")
	}
	fields := make(map[string]json.RawMessage)
	for dec.More() {
		token, err := dec.Token()
		key, ok := token.(string)
		if err != nil || !ok {
			return nil, errors.New("invalid JSON object key")
		}
		if len(allowed) != 0 && !slices.Contains(allowed, key) {
			return nil, errors.New("unknown field")
		}
		if _, seen := fields[key]; seen {
			return nil, errors.New("duplicate key")
		}
		var value json.RawMessage
		if err := dec.Decode(&value); err != nil {
			return nil, errors.New("invalid JSON field value")
		}
		if bytes.Equal(value, []byte("null")) {
			return nil, errors.New("null field value")
		}
		fields[key] = value
	}
	if _, err := dec.Token(); err != nil {
		return nil, errors.New("invalid end of JSON object")
	}
	if _, err := dec.Token(); !errors.Is(err, io.EOF) {
		return nil, errors.New("unexpected data after JSON object")
	}
	return fields, nil
}
