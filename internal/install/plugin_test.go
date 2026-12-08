package install

import (
	"encoding/json"
	"path/filepath"
	"regexp"
	"slices"
	"strings"
	"testing"
)

// The Agent Plugins 1.0 manifests at the repository root (mairc-agent-plugin-8ja) keep to the spec's fields,
// schema identifiers and name rule, and point the MCP server at `mairc stdio`.
func TestAgentPluginManifests(t *testing.T) {
	root := filepath.Join("..", "..")
	var plugin map[string]json.RawMessage
	if err := json.Unmarshal(read(t, filepath.Join(root, "plugin.json")), &plugin); err != nil {
		t.Fatalf("plugin.json: %v", err)
	}
	allowed := []string{
		"$schema", "name", "version", "description", "author", "homepage", "repository", "license", "keywords",
		"extensions",
	}
	for key := range plugin {
		if !slices.Contains(allowed, key) {
			t.Errorf("plugin.json: field %q is not in the spec", key)
		}
	}
	text := func(m map[string]json.RawMessage, key string) string {
		t.Helper()
		var s string
		if err := json.Unmarshal(m[key], &s); err != nil {
			t.Fatalf("%s: %v", key, err)
		}
		return s
	}
	if got := text(plugin, "$schema"); got != "https://agent-plugins.org/schemas/1.0.0/plugin.schema.json" {
		t.Errorf("plugin.json $schema: %q", got)
	}
	name := text(plugin, "name")
	if len(name) < 1 || len(name) > 64 || strings.Contains(name, "--") || strings.Contains(name, "..") ||
		!regexp.MustCompile(`^[a-z0-9]([a-z0-9.-]*[a-z0-9])?$`).MatchString(name) {
		t.Errorf("plugin.json name %q breaks the spec's rule", name)
	}

	var mcp map[string]json.RawMessage
	if err := json.Unmarshal(read(t, filepath.Join(root, "mcp.json")), &mcp); err != nil {
		t.Fatalf("mcp.json: %v", err)
	}
	keys := make([]string, 0, len(mcp))
	for key := range mcp {
		keys = append(keys, key)
	}
	slices.Sort(keys)
	if !slices.Equal(keys, []string{"$schema", "mcpServers"}) {
		t.Errorf("mcp.json top-level fields: %v", keys)
	}
	// The same spec version as plugin.json.
	if got := text(mcp, "$schema"); got != "https://agent-plugins.org/schemas/1.0.0/mcp.schema.json" {
		t.Errorf("mcp.json $schema: %q", got)
	}
	var servers map[string]map[string]json.RawMessage
	if err := json.Unmarshal(mcp["mcpServers"], &servers); err != nil {
		t.Fatalf("mcpServers: %v", err)
	}
	server, ok := servers["mairc"]
	if !ok || len(servers) != 1 {
		t.Fatalf("mcpServers: %v", servers)
	}
	for key := range server {
		if !slices.Contains([]string{"type", "command", "args", "env", "cwd"}, key) {
			t.Errorf("mcpServers.mairc: field %q is not allowed for stdio", key)
		}
	}
	if got := text(server, "type"); got != "stdio" {
		t.Errorf("type: %q", got)
	}
	if command := text(server, "command"); command == "" || strings.ContainsAny(command, " \t\n") {
		t.Errorf("command %q is not a single token", command)
	}
	var args []string
	if err := json.Unmarshal(server["args"], &args); err != nil || !slices.Equal(args, []string{"stdio"}) {
		t.Errorf("args: %v %v", args, err)
	}
}

// Each skill sits one level under skills/, and its frontmatter name is its directory's name.
func TestSkillNameMatchesItsDirectory(t *testing.T) {
	dirs, err := filepath.Glob(filepath.Join("..", "..", "skills", "*", "SKILL.md"))
	if err != nil || len(dirs) == 0 {
		t.Fatalf("no skills/<name>/SKILL.md: %v", err)
	}
	for _, path := range dirs {
		want := filepath.Base(filepath.Dir(path))
		front, _, ok := strings.Cut(strings.TrimPrefix(string(read(t, path)), "---\n"), "\n---\n")
		if !ok {
			t.Fatalf("%s: no frontmatter", path)
		}
		var got string
		for line := range strings.SplitSeq(front, "\n") {
			if v, found := strings.CutPrefix(line, "name: "); found {
				got = strings.TrimSpace(v)
			}
		}
		if got != want {
			t.Errorf("%s: frontmatter name %q, directory %q", path, got, want)
		}
	}
}
