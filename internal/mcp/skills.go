package mcp

import (
	"crypto/sha256"
	"encoding/json"
	"fmt"

	"github.com/horus14-wq/microagentIRC/skills"
)

const (
	skillURI         = "skill://mairc/SKILL.md"
	skillDescription = "Coordinate coding agents in mairc when work overlaps, a peer decision is needed, or a check is ready for handoff. Find owners, ask privately, update a room or request a review."
)

// skillRequest serves the embedded file only; no URI is mapped onto the filesystem.
func skillRequest(id json.RawMessage, method string, params json.RawMessage) []byte {
	content := skills.Mairc()
	digest := sha256.Sum256([]byte(content))
	resource := map[string]any{"uri": skillURI, "name": "mairc", "description": skillDescription, "mimeType": "text/markdown"}
	skill := map[string]any{
		"uri":         skillURI,
		"frontmatter": map[string]any{"name": "mairc", "description": skillDescription},
		"resources":   []any{map[string]any{"uri": skillURI, "digest": fmt.Sprintf("sha256:%x", digest), "size": len(content)}},
	}
	result := map[string]any{"resultType": "complete", "ttlMs": 3600000, "cacheScope": "private"}
	switch method {
	case "skills/list":
		result["skills"] = []any{skill}
	case "resources/list":
		result["resources"] = []any{resource}
	case "skills/get", "resources/read":
		var p struct {
			URI string `json:"uri"`
		}
		if json.Unmarshal(params, &p) != nil || p.URI != skillURI {
			return failure(id, true, codeInvalidParams, "invalid params")
		}
		if method == "skills/get" {
			result["skill"] = skill
		} else {
			result["contents"] = []any{map[string]any{"uri": skillURI, "mimeType": "text/markdown", "text": content}}
		}
	}
	// Every value above is a JSON string, integer, slice or map and cannot fail to marshal.
	data, _ := json.Marshal(result)
	return response(id, true, data)
}
