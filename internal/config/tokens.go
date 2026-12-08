package config

import (
	cryptorand "crypto/rand"
	"crypto/sha256"
	"encoding/hex"
	"encoding/json"
	"errors"
	"os"
	"path/filepath"
	"sort"
	"strings"
	"time"

	"github.com/horus14-wq/microagentIRC/internal/core"
	"github.com/horus14-wq/microagentIRC/internal/names"
)

// Tokens. The daemon accepts two kinds of bearer token:
//
//   - the hub token, in the file `token`: the machine the daemon runs on uses it, and it may do everything;
//   - machine tokens, one per other machine that joins this daemon. The hub keeps only their SHA-256, in
//     `machines.json`; the token itself exists only on the machine it was made for. A machine token may act only for
//     seats on that machine, and can be revoked alone.

// machinesFile is the file beside the token that lists the machine tokens.
const machinesFile = "machines.json"

// MachinesPath returns where the machine tokens of the installation with this token file are listed.
func MachinesPath(tokenPath string) string {
	return filepath.Join(filepath.Dir(tokenPath), machinesFile)
}

// usedFile is the file beside the token where the daemon records when each machine token was last used. It is
// apart from machines.json so that the daemon never writes the file `mairc token` changes: a write from each could
// lose the other's, and a lost revoke would put a token back in force.
const usedFile = "machines-used.json"

// UsedPath returns where the daemon of the installation with this token file records machine tokens' last use.
func UsedPath(tokenPath string) string {
	return filepath.Join(filepath.Dir(tokenPath), usedFile)
}

// Use is when a machine token was last used, as the daemon records it: at most once an hour per token, so it may
// be up to an hour older than the true last use.
type Use struct {
	SHA256 string `json:"sha256"` // of the token used, so that a token made again for the machine starts unused
	At     string `json:"at"`     // RFC 3339, UTC
}

// LoadUsed reads the recorded last uses, by machine name. A missing file is none.
func LoadUsed(path string) (map[string]Use, error) {
	raw, err := os.ReadFile(path) // #nosec G304 -- machines-used.json in mairc's own data directory
	if errors.Is(err, os.ErrNotExist) {
		return map[string]Use{}, nil
	}
	if err != nil {
		return nil, err
	}
	out := map[string]Use{}
	if err := json.Unmarshal(raw, &out); err != nil {
		return nil, errors.New(path + ": " + err.Error())
	}
	return out, nil
}

// SaveUsed writes the recorded last uses, mode 0600, through a file beside it. Only the daemon calls it.
func SaveUsed(path string, used map[string]Use) error {
	raw, err := json.Marshal(used) // map keys are written in order
	if err != nil {
		return err
	}
	return writePrivate(path, append(raw, '\n'))
}

// Machine is one machine token as the hub stores it.
type Machine struct {
	SHA256  string `json:"sha256"`  // of the token, hex
	Created string `json:"created"` // RFC 3339, UTC
	// Until, when set, is when the token stops working by itself (RFC 3339, UTC). It is set on the entry that keeps
	// a rotated hub token alive for the hub's own agents for a while (KeepPrevious).
	Until string `json:"until,omitempty"`
	// Mode is what the machine's agents may send: "" (everything), ModeRead or ModePM followed by names.
	Mode string `json:"mode,omitempty"`
}

// The modes of a machine token (`mairc token mode`). Reading is never restricted.
const (
	// ModeFull lets the machine's agents send everything; it is stored as no mode at all.
	ModeFull = "full"
	// ModeRead refuses every send from the machine's agents.
	ModeRead = "read"
	// ModePM, followed by comma-separated names, lets the machine's agents send private messages to those names
	// only.
	ModePM = "pm:"
)

// errMode is the error for a mode that is none of the three.
var errMode = errors.New("mode: full, read or send-to <names>")

// ParseMode returns the limit a mode puts on sending, and the mode in the form it is stored in ("" for full).
// It fails with "mode: full, read or send-to <names>" for an unknown mode, and with "bad name: ..." for a
// recipient that cannot be a name.
func ParseMode(mode string) (stored string, limit core.SendLimit, err error) {
	switch mode {
	case "", ModeFull:
		return "", core.SendLimit{}, nil
	case ModeRead:
		return ModeRead, core.SendLimit{ReadOnly: true}, nil
	}
	list, found := strings.CutPrefix(mode, ModePM)
	if !found {
		return "", core.SendLimit{}, errMode
	}
	to := strings.FieldsFunc(list, func(r rune) bool { return r == ',' || r == ' ' })
	if len(to) == 0 {
		return "", core.SendLimit{}, errMode
	}
	for _, name := range to {
		if !names.Valid(name) {
			return "", core.SendLimit{}, errors.New(core.ErrNameInvalid.Error() + ": " + name)
		}
	}
	return ModePM + strings.Join(to, ","), core.SendLimit{To: to}, nil
}

// Limit returns what the machine's agents may send. A mode that does not parse (machines.json edited by hand) is
// an error, so that the daemon refuses to take it rather than guess.
func (m Machine) Limit() (core.SendLimit, error) {
	_, limit, err := ParseMode(m.Mode)
	return limit, err
}

// Live reports whether the token is still good at now: one without an end always is.
func (m Machine) Live(now time.Time) bool {
	if m.Until == "" {
		return true
	}
	until, err := time.Parse(time.RFC3339, m.Until)
	return err == nil && now.Before(until)
}

// KeepPrevious lists the hub token that was just replaced as a machine token of the hub's own machine, good until
// the given time. A shim holds its token in memory, and one started by a mairc older than the re-read on 401 can
// never learn the new token: without this, a rotation cuts every such running agent off (it did, on a real host).
// Listed this way the old token works only for seats on the hub's machine, cannot change settings or tokens, and
// ends by itself. An entry of the same name is replaced.
func KeepPrevious(path, hubMachine, oldToken string, now, until time.Time) error {
	if !ValidMachine(hubMachine) {
		return errors.New("this machine's host name cannot name a machine token: " + hubMachine)
	}
	machines, err := LoadMachines(path)
	if err != nil {
		return err
	}
	machines[hubMachine] = Machine{
		SHA256: HashToken(oldToken), Created: now.UTC().Format(time.RFC3339), Until: until.UTC().Format(time.RFC3339),
	}
	return SaveMachines(path, machines)
}

// NewToken returns a fresh token: 32 random bytes as 64 hexadecimal characters.
func NewToken() (string, error) {
	var raw [32]byte
	if _, err := cryptorand.Read(raw[:]); err != nil {
		return "", err
	}
	return hex.EncodeToString(raw[:]), nil
}

// HashToken returns the SHA-256 of a token, hex: what the hub stores for a machine token.
func HashToken(token string) string {
	sum := sha256.Sum256([]byte(token))
	return hex.EncodeToString(sum[:])
}

// WriteToken replaces the token file with token, mode 0600, by writing beside it and renaming, so that a reader
// never sees half a token.
func WriteToken(path, token string) error {
	return writePrivate(path, []byte(token))
}

// ValidMachine reports whether name can name a machine: what identity.HostName produces (lowercase letters, digits,
// "." and "-", at most 63 characters), and not "unknown", which is what a machine without a readable name is called.
func ValidMachine(name string) bool {
	if name == "" || len(name) > 63 || name == "unknown" {
		return false
	}
	for i := range len(name) {
		c := name[i]
		if (c < 'a' || c > 'z') && (c < '0' || c > '9') && c != '.' && c != '-' {
			return false
		}
	}
	return true
}

// LoadMachines reads the machine tokens. A missing file is an empty list.
func LoadMachines(path string) (map[string]Machine, error) {
	raw, err := os.ReadFile(path) // #nosec G304 -- machines.json in mairc's own data directory
	if errors.Is(err, os.ErrNotExist) {
		return map[string]Machine{}, nil
	}
	if err != nil {
		return nil, err
	}
	out := map[string]Machine{}
	if err := json.Unmarshal(raw, &out); err != nil {
		return nil, errors.New(path + ": " + err.Error())
	}
	return out, nil
}

// SaveMachines writes the machine tokens, mode 0600, names in order.
func SaveMachines(path string, machines map[string]Machine) error {
	names := make([]string, 0, len(machines))
	for name := range machines {
		names = append(names, name)
	}
	sort.Strings(names)
	ordered := make([]byte, 0, 128*len(names)+4)
	ordered = append(ordered, "{\n"...)
	for i, name := range names {
		key, err := json.Marshal(name)
		if err != nil {
			return err
		}
		value, err := json.Marshal(machines[name])
		if err != nil {
			return err
		}
		ordered = append(ordered, "  "...)
		ordered = append(ordered, key...)
		ordered = append(ordered, ": "...)
		ordered = append(ordered, value...)
		if i < len(names)-1 {
			ordered = append(ordered, ',')
		}
		ordered = append(ordered, '\n')
	}
	ordered = append(ordered, "}\n"...)
	return writePrivate(path, ordered)
}

// AddMachine makes a token for a machine with a mode (see ParseMode), records its hash and returns the token. The
// token is not stored.
func AddMachine(path, name, mode string, now time.Time) (string, error) {
	if !ValidMachine(name) {
		return "", errors.New("machine: the machine's host name in lower case (letters, digits, . and -)")
	}
	stored, _, err := ParseMode(mode)
	if err != nil {
		return "", err
	}
	machines, err := LoadMachines(path)
	if err != nil {
		return "", err
	}
	if _, exists := machines[name]; exists {
		return "", errors.New("machine " + name + " already has a token: revoke it first")
	}
	token, err := NewToken()
	if err != nil {
		return "", err
	}
	machines[name] = Machine{SHA256: HashToken(token), Created: now.UTC().Format(time.RFC3339), Mode: stored}
	return token, SaveMachines(path, machines)
}

// SetMode changes what a machine's agents may send (see ParseMode); the token stays. It reports whether the machine
// has a token.
func SetMode(path, name, mode string) (bool, error) {
	stored, _, err := ParseMode(mode)
	if err != nil {
		return false, err
	}
	machines, err := LoadMachines(path)
	if err != nil {
		return false, err
	}
	m, exists := machines[name]
	if !exists {
		return false, nil
	}
	m.Mode = stored
	machines[name] = m
	return true, SaveMachines(path, machines)
}

// RevokeMachine removes a machine's token. It reports whether there was one.
func RevokeMachine(path, name string) (bool, error) {
	machines, err := LoadMachines(path)
	if err != nil {
		return false, err
	}
	if _, exists := machines[name]; !exists {
		return false, nil
	}
	delete(machines, name)
	return true, SaveMachines(path, machines)
}

// writePrivate replaces path with data, mode 0600, through a file beside it.
func writePrivate(path string, data []byte) error {
	tmp := path + ".new"
	if err := os.WriteFile(tmp, data, 0o600); err != nil {
		return err
	}
	if err := os.Rename(tmp, path); err != nil {
		_ = os.Remove(tmp)
		return err
	}
	return nil
}
