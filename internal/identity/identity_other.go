//go:build !linux && !darwin && !windows

package identity

// ControllingTTY answers ok=false on a system mairc has no process-fact reader for. The process facts in this file
// answer "unknown" rather than guess: Seat then falls through to the working directory, and Ancestors stops at the
// first step. This build must compile: go build ./... is checked for every GOOS in the release.
func ControllingTTY() (string, bool) {
	return "", false
}

// ParentOf answers ok=false on a system with no process-fact reader.
func ParentOf(int) (int, bool) {
	return 0, false
}

// EnvOf answers ok=false on a system with no process-fact reader.
func EnvOf(int, string) (string, bool) {
	return "", false
}
