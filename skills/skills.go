// Package skills carries the agent skills that ship in this folder, so that `mairc install` writes the very bytes
// the repository and its agent plugin serve; a skill is edited here as Markdown, never in Go.
package skills

import _ "embed" // the skill is an embedded Markdown file

//go:embed mairc/SKILL.md
var mairc string

// Mairc returns skills/mairc/SKILL.md as built into this binary: its YAML frontmatter (name, description) and the
// instructions under it, the content `mairc install` writes as <CLI skills folder>/mairc/SKILL.md.
func Mairc() string { return mairc }
