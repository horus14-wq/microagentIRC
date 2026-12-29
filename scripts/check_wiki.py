#!/usr/bin/env python3
"""Check that the architecture wiki cites real sources and resolves its local links."""

import re
import sys
from pathlib import Path

WIKI = Path(__file__).resolve().parents[1] / "docs" / "mermwiki"
SOURCE = re.compile(r'^\s*- \{ id: ([a-z0-9-]+), resource: ([^,]+), title: ".*" \}\s*$')
FOOTNOTE = re.compile(r"\[\^([^\]]+)\]")
LINK = re.compile(r"\]\(([^)\s]+)\)")


def prose(body):
    """Strip fenced and inline code before looking for links or footnotes."""
    fenced = False
    for line in body.splitlines():
        if line.strip().startswith("```"):
            fenced = not fenced
        elif not fenced:
            yield "".join(line.split("`")[::2])


def problems(page):
    """Yield all broken source, footnote and link references on a wiki page."""
    raw = page.read_text(encoding="utf-8")
    front, separator, body = raw.removeprefix("---\n").partition("\n---\n")
    if not raw.startswith("---\n") or not separator:
        yield "no frontmatter"
        return
    sources = set()
    for line in front.splitlines():
        match = SOURCE.fullmatch(line)
        if match:
            key, target = match.groups()
            sources.add(key)
            if not (page.parent / target.strip()).exists():
                yield f"source {key} refers to missing {target}"
    visible = "\n".join(prose(body))
    for key in FOOTNOTE.findall(visible):
        if key not in sources:
            yield f"footnote [^{key}] has no source"
    for link in LINK.findall(visible):
        if "://" in link or link.startswith(("#", "mailto:")):
            continue
        if not (page.parent / link.partition("#")[0]).exists():
            yield f"link {link} does not resolve"


def main():
    """Return a failing exit status if the wiki is empty or has broken references."""
    pages = sorted(WIKI.rglob("*.md"))
    if not pages:
        sys.exit(f"no pages in {WIKI}")
    errors = [f"{page}: {issue}" for page in pages for issue in problems(page)]
    if errors:
        sys.exit("\n".join(errors))
    print(f"Verified sources, footnotes and links on {len(pages)} wiki pages")


if __name__ == "__main__":
    main()
