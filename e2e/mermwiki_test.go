package e2e

import (
	"io/fs"
	"os"
	"path/filepath"
	"regexp"
	"strings"
	"testing"
)

// mermwikiDir is the architecture wiki, relative to this package.
const mermwikiDir = "../docs/mermwiki"

var (
	// sourceLine is one entry of a page's frontmatter sources list: `  - { id: x, resource: path, title: "t" }`.
	sourceLine = regexp.MustCompile(`^\s*- \{ id: ([a-z0-9-]+), resource: ([^,]+), title: ".*" \}\s*$`)
	// footnoteRef is a footnote label anywhere in the body, definitions included.
	footnoteRef = regexp.MustCompile(`\[\^([^\]]+)\]`)
	// pageLink is an inline Markdown link; the target is checked when it is a relative path.
	pageLink = regexp.MustCompile(`\]\(([^)\s]+)\)`)
)

// mermwiki-dhs: the wiki stays honest as the code moves. Every page's sources exist, every footnote names one of
// the page's sources, and every relative link resolves. Mermaid syntax is checked outside the repository (log.md).
func TestMermwikiSourcesFootnotesAndLinks(t *testing.T) {
	var pages []string
	err := filepath.WalkDir(mermwikiDir, func(path string, d fs.DirEntry, err error) error {
		if err == nil && !d.IsDir() && strings.HasSuffix(path, ".md") {
			pages = append(pages, path)
		}
		return err
	})
	if err != nil {
		t.Fatal(err)
	}
	if len(pages) == 0 {
		t.Fatal("no pages in docs/mermwiki")
	}
	for _, page := range pages {
		raw, err := os.ReadFile(page) // #nosec G304 -- a page found under docs/mermwiki
		if err != nil {
			t.Fatal(err)
		}
		front, body, ok := splitFrontmatter(string(raw))
		if !ok {
			t.Errorf("%s: no frontmatter", page)
			continue
		}
		dir := filepath.Dir(page)
		ids := map[string]bool{}
		for line := range strings.SplitSeq(front, "\n") {
			m := sourceLine.FindStringSubmatch(line)
			if m == nil {
				continue
			}
			ids[m[1]] = true
			if _, err := os.Stat(filepath.Join(dir, strings.TrimSpace(m[2]))); err != nil {
				t.Errorf("%s: source %s: %s does not exist", page, m[1], m[2])
			}
		}
		for _, m := range footnoteRef.FindAllStringSubmatch(withoutCode(body), -1) {
			if !ids[m[1]] {
				t.Errorf("%s: footnote [^%s] is not a source id of the page", page, m[1])
			}
		}
		for _, m := range pageLink.FindAllStringSubmatch(withoutCode(body), -1) {
			target := m[1]
			if strings.Contains(target, "://") || strings.HasPrefix(target, "#") || strings.HasPrefix(target, "mailto:") {
				continue
			}
			target, _, _ = strings.Cut(target, "#")
			if _, err := os.Stat(filepath.Join(dir, target)); err != nil {
				t.Errorf("%s: link %s does not resolve", page, m[1])
			}
		}
	}
}

// splitFrontmatter returns the YAML between the opening and closing `---` lines, and the rest of the page.
func splitFrontmatter(page string) (front, body string, ok bool) {
	rest, found := strings.CutPrefix(page, "---\n")
	if !found {
		return "", "", false
	}
	front, body, ok = strings.Cut(rest, "\n---\n")
	return front, body, ok
}

// withoutCode drops fenced code blocks and inline code, where brackets are code, not footnotes or links.
func withoutCode(body string) string {
	var out strings.Builder
	fenced := false
	for line := range strings.SplitSeq(body, "\n") {
		if strings.HasPrefix(strings.TrimSpace(line), "```") {
			fenced = !fenced
			continue
		}
		if fenced {
			continue
		}
		parts := strings.Split(line, "`")
		for i := 0; i < len(parts); i += 2 { // even parts are outside inline code
			out.WriteString(parts[i])
		}
		out.WriteString("\n")
	}
	return out.String()
}
