package install

import (
	"bytes"
	"encoding/json"
	"os"
	"runtime"
	"slices"
	"strings"
	"testing"
)

func TestPlatformHookPathsAndMerge(t *testing.T) {
	cases := []struct {
		name, binary, command string
		args                  []string
	}{
		{"linux unchanged", "/opt/mairc/bin/mairc", "/opt/mairc/bin/mairc hook --client claude", nil},
		{"mac spaces", "/Users/a b/bin/mairc", "'/Users/a b/bin/mairc' hook --client claude", nil},
		{"mac apostrophe", "/Users/O'Neil/bin/mairc", "'/Users/O'\"'\"'Neil/bin/mairc' hook --client claude", nil},
		{"mac shell characters", "/Users/a $HOME & b/bin/mairc", "'/Users/a $HOME & b/bin/mairc' hook --client claude", nil},
		{"windows drive", `C:\Users\a b\bin\mairc.exe`, `"C:\Users\a b\bin\mairc.exe" hook --client claude`, nil},
		{"windows forward slash", "C:/Users/a b/bin/mairc.exe", `"C:/Users/a b/bin/mairc.exe" hook --client claude`, nil},
		{"windows shell characters", `C:\Users\a '$HOME & %TEMP%\mairc.exe`, `"C:\Users\a '$HOME & %TEMP%\mairc.exe" hook --client claude`, nil},
		{"windows UNC", `\\server\share\a b\mairc.exe`, `"\\server\share\a b\mairc.exe" hook --client claude`, nil},
		{"windows UNC forward slash", "//server/share/mairc.exe", `"//server/share/mairc.exe" hook --client claude`, nil},
	}
	for _, tc := range cases {
		t.Run(tc.name, func(t *testing.T) {
			var got struct {
				Type    string   `json:"type"`
				Command string   `json:"command"`
				Args    []string `json:"args"`
				Timeout int      `json:"timeout"`
			}
			if err := json.Unmarshal(hookHandler(tc.binary).bytes(), &got); err != nil {
				t.Fatal(err)
			}
			if got.Type != "command" || got.Command != tc.command || (got.Args == nil) != (tc.args == nil) || !slices.Equal(got.Args, tc.args) || got.Timeout != 5 {
				t.Fatalf("handler = %+v; want command %q, args %v, timeout 5", got, tc.command, tc.args)
			}
			for _, content := range []string{otherMCP, otherSettings} {
				root, err := parse([]byte(content))
				if err != nil {
					t.Fatal(err)
				}
				original := root.bytes()
				// mairc-x2y: the Claude row's two files through the generic JSON writer (formerly hooksEdit/mcpEdit).
				claudeFiles := claudeCode().files("user", Options{Home: t.TempDir()})
				spec := claudeFiles[1]
				if content == otherMCP {
					spec = claudeFiles[0]
				}
				edit := func(r *node) (bool, bool) { return applyJSON(r, spec, tc.binary, false) }
				remove := func(r *node) (bool, bool) { return applyJSON(r, spec, tc.binary, true) }
				if changed, ok := edit(root); !changed || !ok || !json.Valid(root.bytes()) {
					t.Fatal("first merge must produce valid JSON")
				}
				if content == otherMCP {
					command, _ := root.get("mcpServers").get("mairc").get("command").stringValue()
					if command != tc.binary {
						t.Fatalf("MCP binary changed: %q, want %q", command, tc.binary)
					}
				}
				first := root.bytes()
				if changed, ok := edit(root); changed || !ok || !bytes.Equal(first, root.bytes()) {
					t.Fatal("second merge must be byte-identical")
				}
				if changed, ok := remove(root); !changed || !ok || !bytes.Equal(original, root.bytes()) {
					t.Fatal("uninstall must preserve every unrelated key and its order")
				}
			}
		})
	}
}

// Keep the original Unix golden bytes exact there, and assert the double-quoted Windows shell form on Windows.
func nativeTestBinary(binary string) string {
	if runtime.GOOS == "windows" && strings.HasPrefix(binary, "/") {
		return "C:" + strings.ReplaceAll(binary, "/", `\`) + ".exe"
	}
	return binary
}

func nativeFileMode(mode os.FileMode) os.FileMode {
	if runtime.GOOS != "windows" {
		return mode
	}
	// Go exposes Windows' readonly attribute, not Unix owner/group/other permissions.
	if mode&0o200 == 0 {
		return 0o444
	}
	return 0o666
}

func nativeHookWords() (path, count string) {
	if runtime.GOOS != "windows" {
		return testBinary + " hook --client claude", "mairc hook"
	}
	quoted, _ := json.Marshal(`"` + nativeTestBinary(testBinary) + `" hook --client claude`)
	return string(quoted[1 : len(quoted)-1]), "hook --client claude"
}

func nativeGolden(b []byte) []byte {
	if runtime.GOOS != "windows" {
		return b
	}
	binary := nativeTestBinary(testBinary)
	quoted, _ := json.Marshal(binary)
	command, _ := json.Marshal(`"` + binary + `" hook --client claude`)
	s := strings.ReplaceAll(string(b), `"command": "/opt/mairc/bin/mairc hook --client claude",`,
		`"command": `+string(command)+",")
	s = strings.ReplaceAll(s, `"command": "/opt/mairc/bin/mairc"`, `"command": `+string(quoted))
	s = strings.ReplaceAll(s, "MCP (stdio): "+testBinary+" stdio", "MCP (stdio): "+binary+" stdio")
	s = strings.ReplaceAll(s, testBinary+" hook --client plain", binary+" hook --client plain")
	return []byte(s)
}

func TestHookOwnershipDoesNotRemoveUnrelatedCommands(t *testing.T) {
	for _, command := range []string{"echo /opt/mairc hook --client claude", "/usr/bin/other hook --client claude", "/opt/not-mairc hook"} {
		if isOurHook(object("command", str(command))) {
			t.Fatalf("unrelated command classified as ours: %q", command)
		}
	}
	if isOurHook(object("command", str(`C:\Tools\mairc.exe`), "args", array(str("version")))) {
		t.Fatal("a different executable subcommand is not our hook")
	}
}

// ourHandlers collects every hook handler under n that runs mairc's hook.
func ourHandlers(n *node, out []*node) []*node {
	if n == nil {
		return out
	}
	if n.kind == objectNode && n.get("command") != nil && isOurHook(n) {
		return append(out, n)
	}
	for _, item := range n.items {
		out = ourHandlers(item, out)
	}
	return out
}

// Every CLI that gets mairc's hook, in both scopes, gets the double-quoted shell form with no "args" for a Windows
// binary, and the unchanged Unix form otherwise (GitHub issue #3: Devin drops "args"). It goes through each CLI's
// own file specs, so it runs on any OS (Run accepts only a binary path absolute on this one).
func TestWindowsHookFormForEveryTarget(t *testing.T) {
	for _, binary := range []string{`C:\Users\a b\mairc.exe`, "/usr/local/bin/mairc"} {
		want := hookCommand(binary)
		if windowsBinary(binary) {
			want = `"` + binary + `" hook --client claude`
		}
		targets := 0
		for _, cli := range clis() {
			for _, scope := range []string{"user", "project"} {
				for _, f := range cli.files(scope, Options{Home: t.TempDir(), Project: t.TempDir(), Binary: binary}) {
					if f.hooks == nil {
						continue
					}
					targets++
					root := object()
					if _, ok := applyJSON(root, f, binary, false); !ok {
						t.Fatalf("%s %s %s: merge failed", cli.name, scope, f.path)
					}
					handlers := ourHandlers(root, nil)
					if len(handlers) != len(f.hooks.events) {
						t.Fatalf("%s %s: %d handlers for %d events", cli.name, scope, len(handlers), len(f.hooks.events))
					}
					for _, h := range handlers {
						command, _ := h.get("command").stringValue()
						expected := want
						if cli.name == "gemini" {
							expected = geminiHookCommand(binary)
						}
						if command != expected || h.get("args") != nil {
							t.Errorf("%s %s %s: handler %s, want command %q and no args", cli.name, scope, f.path,
								h.bytes(), expected)
						}
					}
				}
			}
		}
		// claude and devin in both scopes, codex in both, grok at user scope at least.
		if targets < 5 {
			t.Fatalf("only %d hook targets checked", targets)
		}
	}
}

// An entry an older version wrote in exec form is replaced by the quoted form, not kept beside it.
func TestInstallReplacesAnOldExecFormHook(t *testing.T) {
	binary := `C:\Users\a b\mairc.exe`
	old := object()
	for _, event := range hookEvents() {
		old.set(event, array(object("hooks", array(object("type", str("command"), "command", str(binary),
			"args", array(str("hook"), str("--client"), str("claude")), "timeout", num(hookTimeoutSeconds))))))
	}
	root, err := parse(object("hooks", old).bytes())
	if err != nil {
		t.Fatal(err)
	}
	spec := claudeCode().files("user", Options{Home: t.TempDir()})[1]
	if _, ok := applyJSON(root, spec, binary, false); !ok {
		t.Fatal("merge failed")
	}
	handlers := ourHandlers(root, nil)
	if len(handlers) != len(hookEvents()) {
		t.Fatalf("%d of our handlers, want one per event:\n%s", len(handlers), root.bytes())
	}
	for _, h := range handlers {
		if h.get("args") != nil {
			t.Fatalf("the old exec form is still there:\n%s", root.bytes())
		}
	}
}

// A dry run shows no "args" in any hook file, for this OS's binary path (the quoted form on Windows).
func TestDryRunShowsNoHookArgs(t *testing.T) {
	binary := nativeTestBinary(testBinary)
	want, _ := hookHandler(binary).get("command").stringValue()
	command, _ := json.Marshal(want)
	var out bytes.Buffer
	o := Options{
		Binary: binary, Home: t.TempDir(), Out: &out, DryRun: true,
		Only: []string{"claude", "devin", "codex", "grok"},
	}
	if code := Run(o); code != 0 {
		t.Fatalf("dry run = %d: %s", code, out.String())
	}
	if text := out.String(); strings.Contains(text, `"hook",`) || !strings.Contains(text, string(command)) {
		t.Fatalf("dry run output, want %s and no hook args:\n%s", command, text)
	}
}

// Every form mairc ever wrote is recognized, so status, doctor and uninstall find it and install replaces it.
func TestHookOwnershipForms(t *testing.T) {
	cases := []struct {
		name    string
		handler *node
		ours    bool
	}{
		{"windows quoted", object("command", str(`"C:\Users\a b\mairc.exe" hook --client claude`)), true},
		{"windows quoted, agy", object("command", str(`"C:\x\mairc.exe" hook --client agy --event BeforeAgent`)), true},
		{"old exec form", object("command", str(`C:\Users\a b\mairc.exe`), "args", array(str("hook"), str("--client"), str("claude"))), true},
		{"single-quoted", object("command", str(`'/Users/a b/bin/mairc' hook --client claude`)), true},
		{"bare unix path", object("command", str(`/opt/mairc/bin/mairc hook --client claude`)), true},
		{"another program, quoted", object("command", str(`"C:\x\other.exe" hook --client claude`)), false},
		{"quoted mairc, other subcommand", object("command", str(`"C:\x\mairc.exe" version`)), false},
		{"quoted mairc, hookish word", object("command", str(`"C:\x\mairc.exe" hooks`)), false},
		{"unterminated quote", object("command", str(`"C:\x\mairc.exe hook --client claude`)), false},
	}
	for _, tc := range cases {
		t.Run(tc.name, func(t *testing.T) {
			if got := isOurHook(tc.handler); got != tc.ours {
				t.Fatalf("isOurHook = %v, want %v", got, tc.ours)
			}
		})
	}
}
