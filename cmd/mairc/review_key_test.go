package main

import (
	"os"
	"path/filepath"
	"strings"
	"testing"
)

func TestReadReviewKey(t *testing.T) {
	key := strings.Repeat("a1", 32)
	path := filepath.Join(t.TempDir(), "key")
	for _, tc := range []struct{ contents, want string }{
		{key, key},
		{key + "\n", key},
		{key + "\r\n", key},
		{strings.ToUpper(key), ""},
		{key + "\n\n", ""},
		{key + "x", ""},
		{strings.Repeat("a", 1024), ""},
	} {
		if err := os.WriteFile(path, []byte(tc.contents), 0o600); err != nil {
			t.Fatal(err)
		}
		if got := readReviewKey(path); got != tc.want {
			t.Fatal("incorrect key validation")
		}
	}
	if err := os.WriteFile(path, []byte(key), 0o600); err != nil {
		t.Fatal(err)
	}
	snapshot := readReviewKey(path)
	if err := os.WriteFile(path, []byte(strings.Repeat("b", 64)), 0o600); err != nil {
		t.Fatal(err)
	}
	if snapshot != key {
		t.Fatal("key was not copied")
	}
	link := filepath.Join(t.TempDir(), "link")
	if err := os.Symlink(path, link); err == nil && readReviewKey(link) != "" {
		t.Fatal("accepted symlink")
	}
	if readReviewKey(filepath.Dir(path)) != "" || readReviewKey("") != "" {
		t.Fatal("accepted invalid path")
	}
}
