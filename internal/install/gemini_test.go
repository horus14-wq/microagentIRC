package install

import (
	"encoding/json"
	"os"
	"path/filepath"
	"strings"
	"testing"
)

func TestGeminiInstallMergeStatusAndUninstall(t *testing.T) {
	for _, scope := range []string{"user", "project"} {
		t.Run(scope, func(t *testing.T) {
			home, project := t.TempDir(), t.TempDir()
			base := home
			if scope == "project" {
				base = project
			}
			path := filepath.Join(base, ".gemini", "settings.json")
			original := `{"theme":"dark","mcpServers":{"other":{"command":"other"}},"hooks":{"AfterTool":[{"hooks":[{"type":"command","command":"other"}]}]}}`
			write(t, path, original, 0o600)
			o := Options{Binary: nativeTestBinary(testBinary), Home: home, Project: project, Scope: scope, Only: []string{"gemini"}}
			if code, out := runRaw(o); code != 0 {
				t.Fatalf("install: %d %s", code, out)
			}
			first := read(t, path)
			var settings struct {
				MCP   map[string]json.RawMessage `json:"mcpServers"`
				Hooks map[string][]struct {
					Hooks []struct {
						Command string `json:"command"`
						Timeout int    `json:"timeout"`
					} `json:"hooks"`
				} `json:"hooks"`
			}
			if err := json.Unmarshal(first, &settings); err != nil {
				t.Fatal(err)
			}
			if settings.MCP["other"] == nil || settings.MCP["mairc"] == nil {
				t.Fatal("MCP merge lost entries")
			}
			for _, event := range []string{"BeforeAgent", "AfterTool"} {
				found := false
				for _, group := range settings.Hooks[event] {
					for _, h := range group.Hooks {
						if h.Command == geminiHookCommand(o.Binary) && h.Timeout == 5000 {
							found = true
						}
					}
				}
				if !found {
					t.Fatalf("%s missing Gemini hook", event)
				}
			}
			status := statusFor(t, o, "gemini")
			if !status.MCPPresent || !status.HookPresent || status.MCPPath != path || status.HookPath != path {
				t.Fatalf("status %+v", status)
			}
			if code, out := runRaw(o); code != 0 || string(read(t, path)) != string(first) {
				t.Fatalf("repeat: %d %s", code, out)
			}
			o.Uninstall = true
			if code, out := runRaw(o); code != 0 {
				t.Fatalf("uninstall: %d %s", code, out)
			}
			var remaining map[string]any
			if err := json.Unmarshal(read(t, path), &remaining); err != nil {
				t.Fatal(err)
			}
			if remaining["theme"] != "dark" || !strings.Contains(string(read(t, path)), `"other"`) || strings.Contains(string(read(t, path)), `"mairc"`) {
				t.Fatal("uninstall lost unrelated settings")
			}
			if scope == "project" {
				if _, err := os.Stat(filepath.Join(home, ".gemini", "skills")); !os.IsNotExist(err) {
					t.Fatal("project install wrote user skill")
				}
			}
		})
	}
}

func TestGeminiDetectionAndShellPaths(t *testing.T) {
	home := t.TempDir()
	if err := os.MkdirAll(filepath.Join(home, ".gemini", "config"), 0o700); err != nil {
		t.Fatal(err)
	}
	o := Options{Home: home, LookPath: lookPathOf()}
	if detect(gemini(), o) {
		t.Fatal("Antigravity directory detected as Gemini")
	}
	write(t, filepath.Join(home, ".gemini", "settings.json"), "{}", 0o600)
	if !detect(gemini(), o) || !detect(gemini(), Options{Home: t.TempDir(), LookPath: lookPathOf("gemini")}) {
		t.Fatal("Gemini not detected")
	}
	for _, binary := range []string{"/Users/a b/mairc", "/Users/o'neil/mairc", `C:\Users\a b\mairc.exe`} {
		h := geminiHookHandler(binary)
		if !isGeminiHook(h) || !strings.HasSuffix(geminiHookCommand(binary), " hook --client gemini") {
			t.Fatalf("bad shell path %q", binary)
		}
	}
}
