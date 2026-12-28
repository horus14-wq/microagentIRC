//go:build !windows

package main

import (
	"os"
	"path/filepath"
	"strings"
	"syscall"
	"testing"
)

func TestReviewKeyUnixPermissions(t *testing.T) {
	dir := t.TempDir()
	path := filepath.Join(dir, "key")
	if err := os.WriteFile(path, []byte(strings.Repeat("a", 64)), 0o600); err != nil {
		t.Fatal(err)
	}
	if err := os.Chmod(path, 0o644); err != nil { // #nosec G302 -- exercise rejection of unsafe permissions
		t.Fatal(err)
	}
	if readReviewKey(path) != "" {
		t.Fatal("accepted world-readable key")
	}
	if err := os.Chmod(path, 0o600); err != nil {
		t.Fatal(err)
	}
	if readReviewKey(path) == "" {
		t.Fatal("rejected private key")
	}
	fifo := filepath.Join(dir, "fifo")
	if err := syscall.Mkfifo(fifo, 0o600); err != nil {
		t.Fatal(err)
	}
	if readReviewKey(fifo) != "" {
		t.Fatal("accepted fifo")
	}
}
