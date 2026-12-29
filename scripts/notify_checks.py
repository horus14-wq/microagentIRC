#!/usr/bin/env python3
"""Route a completed Rust check to module owners using private, fixed-format notices.

Dry-run by default. Use --send from the coordinating agent's process to send
one PM per owner. Only explicit route prefixes can appear in outgoing messages.
No daemon or inbox access is needed to preview the notices.
"""

from __future__ import annotations

import argparse
import hashlib
import json
import os
import re
import sys
import tempfile
from dataclasses import dataclass, field
from pathlib import Path
from typing import Callable

REPO = Path(__file__).resolve().parents[1]
_SDK = REPO / "sdk" / "python" / "src"
if _SDK.is_dir() and str(_SDK) not in sys.path:
    sys.path.insert(0, str(_SDK))

from mairc import Mairc, MaircConnectionError, MaircError  # noqa: E402

MODULE = re.compile(r"^[A-Za-z_][A-Za-z0-9_]*(?:::[A-Za-z_][A-Za-z0-9_]*)*$")
AGENT = re.compile(r"^[A-Za-z][A-Za-z0-9_-]{1,23}$")
RESERVED = {"all", "room", "system", "irc"}

TEST_RESULT = re.compile(
    r"^test result: (ok|FAILED)\. ([0-9]{1,10}) passed; ([0-9]{1,10}) failed; ([0-9]{1,10}) ignored"
)
TEST_FAIL = re.compile(r"^test (\S+) \.\.\. FAILED")
FAILURES_HEAD = re.compile(r"^failures:$")
FAILURES_ITEM = re.compile(r"^    (\S+)\s*$")
CLIPPY_LOC = re.compile(r"^\s*--> (src/[^\s:]+\.rs):([0-9]{1,10}):([0-9]{1,10})")
CLIPPY_COUNT = re.compile(r"due to ([0-9]{1,10}) previous errors?")
CLIPPY_ERROR = re.compile(r"^error(\[|:| )")
LINE_CAP = 8192
MAX_MODULES_PER_NOTICE = 8
NOTICE_LIMIT = 256


@dataclass
class Report:
    """What one log says: the check kind and the failing module paths found."""

    kind: str
    modules: list[str] = field(default_factory=list)
    passed: int = 0
    failed: int = 0
    ignored: int = 0
    errors: int = 0


def _module_ok(path: str) -> bool:
    return len(path) <= 200 and MODULE.fullmatch(path) is not None


def _iter_lines(text: str):
    for line in text.splitlines():
        yield line[:LINE_CAP]


def parse_test_log(text: str) -> Report:
    """Failing test module paths and pass/fail counts from a cargo test log."""
    report = Report(kind="test")
    failing: set[str] = set()
    in_failures = False
    for line in _iter_lines(text):
        m = TEST_RESULT.search(line)
        if m:
            report.passed += int(m.group(2))
            report.failed += int(m.group(3))
            report.ignored += int(m.group(4))
            in_failures = False
            continue
        m = TEST_FAIL.match(line)
        if m:
            failing.add(m.group(1))
            continue
        if FAILURES_HEAD.match(line):
            in_failures = True
            continue
        if in_failures:
            m = FAILURES_ITEM.match(line)
            if m:
                failing.add(m.group(1))
            elif line.strip():
                in_failures = False
    for path in sorted(failing):
        module = path.rsplit("::", 1)[0] if "::" in path else path
        if _module_ok(path) and _module_ok(module):
            report.modules.append(module)
    return report


def parse_clippy_log(text: str) -> Report:
    """Failing module paths (from ``--> src/…`` locations) and the error count."""
    report = Report(kind="clippy")
    modules: set[str] = set()
    errors = 0
    counted = False
    diagnostic = False
    for line in _iter_lines(text):
        if line and not line[0].isspace():
            diagnostic = bool(CLIPPY_ERROR.match(line))
        m = CLIPPY_LOC.match(line) if diagnostic else None
        if m:
            rel = m.group(1)[len("src/") :]
            module = rel[: -len(".rs")].replace("/", "::") if rel.endswith(".rs") else ""
            if module == "mod":
                module = ""
            elif module.endswith("::mod"):
                module = module[: -len("::mod")]
            if _module_ok(module):
                modules.add(module)
        m = CLIPPY_COUNT.search(line)
        if m:
            report.errors = max(report.errors, int(m.group(1)))
            counted = True
        elif CLIPPY_ERROR.match(line):
            errors += 1
    if not counted:
        report.errors = errors
    report.modules = sorted(modules)
    return report


def detect_kind(text: str) -> str | None:
    """'test' for cargo test output, 'clippy' for lint output, None when neither fits."""
    if "test result:" in text:
        return "test"
    if ("error:" in text or "error[" in text) and "-->" in text:
        return "clippy"
    return None


def parse_log(text: str, kind: str) -> Report | None:
    """Parse with an explicit kind, or detect it; None when the log fits neither."""
    kind = kind if kind != "auto" else (detect_kind(text) or "")
    if kind == "test":
        return parse_test_log(text)
    if kind == "clippy":
        return parse_clippy_log(text)
    return None


def run_id(log_bytes: bytes) -> str:
    """An opaque, stable id for this exact log: safe to print, useless for finding it."""
    return "run-" + hashlib.sha256(log_bytes).hexdigest()[:12]


def check_agent(name: str) -> str:
    """A route target must be a usable agent name, never a room or reserved word."""
    if not AGENT.fullmatch(name) or name.lower() in RESERVED:
        raise argparse.ArgumentTypeError(f"not a usable agent name: {name!r}")
    return name


def check_module(prefix: str) -> str:
    """A route prefix is a leading chain of Rust identifiers."""
    if not _module_ok(prefix):
        raise argparse.ArgumentTypeError(f"not a module prefix: {prefix!r}")
    return prefix


def route_arg(value: str) -> tuple[str, str]:
    """``MODULE=AGENT`` from --route; both halves validated."""
    module, sep, agent = value.partition("=")
    if not sep:
        raise argparse.ArgumentTypeError("--route wants MODULE=AGENT")
    return check_module(module.strip()), check_agent(agent.strip())


def load_routes_file(path: Path) -> tuple[list[tuple[str, str]], set[str]]:
    """Routes and opt-outs from a local JSON file; never from chat or the network."""
    try:
        data = json.loads(path.read_text("utf-8"))
    except (OSError, ValueError) as e:
        raise SystemExit(f"--routes {path}: {e}") from e
    if not isinstance(data, dict):
        raise SystemExit(f"--routes {path}: expected a JSON object")
    raw_routes = data.get("routes", data)
    opt_out = data.get("opt_out", [])
    if not isinstance(raw_routes, dict) or not isinstance(opt_out, list):
        raise SystemExit(f"--routes {path}: want a JSON object with routes and opt_out")
    routes = []
    for module, agent in raw_routes.items():
        if not isinstance(module, str) or not isinstance(agent, str):
            continue
        try:
            routes.append((check_module(module), check_agent(agent)))
        except argparse.ArgumentTypeError as e:
            raise SystemExit(f"--routes {path}: {e}") from e
    try:
        opted_out = {check_agent(a) for a in opt_out if isinstance(a, str)}
    except argparse.ArgumentTypeError as e:
        raise SystemExit(f"--routes {path}: {e}") from e
    return routes, opted_out


def group_failures(report: Report, routes: list[tuple[str, str]]) -> tuple[dict[str, list[str]], int]:
    """Group only configured prefixes by recipient, ignoring case in agent names.

    The longest configured prefix wins, so ``install::clis`` beats ``install``.
    """
    by_agent: dict[str, set[str]] = {}
    unrouted = 0
    ordered = sorted(routes, key=lambda r: -r[0].count("::"))
    spelling = {}
    for module in report.modules:
        for prefix, agent in ordered:
            if module == prefix or module.startswith(prefix + "::"):
                # Even a valid Rust identifier from a panic log can contain private material.
                owner = spelling.setdefault(agent.lower(), agent)
                by_agent.setdefault(owner, set()).add(prefix)
                break
        else:
            unrouted += 1
    return {agent: sorted(mods) for agent, mods in by_agent.items()}, unrouted


def notice_text(report: Report, rid: str, exit_code: int, modules: list[str]) -> str:
    """The fixed one-private-notice body: kind, run id, exit, counts and modules only."""
    if report.kind == "test":
        counts = f"{report.failed} failed of {report.passed + report.failed + report.ignored} tests"
    else:
        counts = f"{report.errors} errors"
    if not re.fullmatch(r"run-[0-9a-f]{12}", rid):
        raise ValueError("invalid run id")
    head = f"check {report.kind} {rid}: exit {exit_code}, {counts}: "
    kept: list[str] = []
    for mod in modules[:MAX_MODULES_PER_NOTICE]:
        trial = kept + [mod]
        more = len(modules) - len(trial)
        suffix = f", +{more} more" if more > 0 else ""
        if len(head + ", ".join(trial) + suffix) > NOTICE_LIMIT:
            break
        kept = trial
    if not kept:
        return (head + f"+{len(modules)} modules")[:NOTICE_LIMIT]
    more = len(modules) - len(kept)
    suffix = f", +{more} more" if more > 0 else ""
    return head + ", ".join(kept) + suffix


def default_state_file() -> Path:
    """$XDG_STATE_HOME/notify-checks/sent.json, else ~/.local/state/notify-checks/sent.json."""
    base = os.environ.get("XDG_STATE_HOME") or str(Path.home() / ".local" / "state")
    return Path(base) / "notify-checks" / "sent.json"


def load_state(path: Path) -> dict:
    """The suppression ledger; a missing or corrupt file means nothing was sent yet."""
    try:
        data = json.loads(path.read_text("utf-8"))
        return data if isinstance(data, dict) else {}
    except (OSError, ValueError):
        return {}


def save_state(path: Path, data: dict) -> None:
    """Write the ledger atomically so a crash never leaves a half file."""
    path.parent.mkdir(parents=True, exist_ok=True)
    with tempfile.TemporaryDirectory(dir=path.parent) as scratch:
        tmp = Path(scratch) / "sent.json"
        tmp.write_text(json.dumps(data, sort_keys=True), encoding="utf-8")
        tmp.chmod(0o600)
        tmp.replace(path)


def sdk_send_factory(timeout: float = 10.0) -> Callable[[str, str], None]:
    """One code-mode client, created lazily on first send; speaks as the running agent."""
    client = None

    def send(text: str, to: str) -> None:
        nonlocal client
        if client is None:
            client = Mairc(as_agent=True, timeout=timeout)
        client.send_private(text, to=to)

    return send


def deliver(owner: str, text: str, send: Callable[[str, str], None]) -> bool:
    """Report a failed private send without printing its response body."""
    try:
        send(text, owner)
        return True
    except (MaircError, MaircConnectionError, OSError, ValueError) as e:
        print(f"notify-checks: pm to {owner} failed ({type(e).__name__})", file=sys.stderr)
        return False


def main(argv: list[str] | None = None, send: Callable[[str, str], None] | None = None) -> int:
    """Return the original process status even when a notification cannot be delivered."""
    parser = argparse.ArgumentParser(
        description=__doc__, formatter_class=argparse.RawDescriptionHelpFormatter
    )
    parser.add_argument("--log", required=True, type=Path, help="completed check log to parse")
    parser.add_argument(
        "--exit-code", required=True, type=int, help="the check's own exit status; the script exits with it"
    )
    parser.add_argument(
        "--kind",
        choices=["auto", "test", "clippy"],
        default="auto",
        help="log kind (default: detect from contents)",
    )
    parser.add_argument(
        "--route",
        action="append",
        default=[],
        type=route_arg,
        metavar="MODULE=AGENT",
        help="route a module prefix to an agent (repeatable)",
    )
    parser.add_argument("--routes", type=Path, help="JSON file with routes and opt_out")
    parser.add_argument(
        "--opt-out",
        action="append",
        default=[],
        type=check_agent,
        metavar="AGENT",
        help="never notify this agent (repeatable)",
    )
    parser.add_argument(
        "--state-file",
        type=Path,
        default=None,
        help="repeated-run suppression state (default ~/.local/state/notify-checks/sent.json)",
    )
    parser.add_argument("--send", action="store_true", help="actually send; default is dry-run")
    args = parser.parse_args(argv)

    if args.exit_code == 0:
        print("notify-checks: check succeeded")
        return 0
    try:
        log_bytes = args.log.read_bytes()
    except OSError:
        print("notify-checks: cannot read log", file=sys.stderr)
        return args.exit_code
    text = log_bytes.decode("utf-8", "replace")
    report = parse_log(text, args.kind)
    if report is None:
        print("notify-checks: unrecognized log (no test result or compiler errors)", file=sys.stderr)
        return args.exit_code

    rid = run_id(log_bytes)
    routes = list(args.route)
    opt_out = set(args.opt_out)
    if args.routes is not None:
        file_routes, file_opt_out = load_routes_file(args.routes)
        routes.extend(file_routes)
        opt_out |= file_opt_out

    opt_out = {name.lower() for name in opt_out}
    grouped, unrouted = group_failures(report, routes)
    state_path = args.state_file or default_state_file()
    state = load_state(state_path)
    sent_before = state.get(rid, [])
    if not isinstance(sent_before, list) or not all(isinstance(s, str) for s in sent_before):
        sent_before = []

    print(
        f"check={report.kind} run={rid} exit={args.exit_code} "
        f"failed={report.failed} passed={report.passed} ignored={report.ignored} "
        f"errors={report.errors} modules={len(report.modules)} unrouted={unrouted}"
    )
    if not report.modules:
        print("notify-checks: no failing modules; nothing to route")
        return args.exit_code

    off = os.environ.get("NOTIFY_CHECKS_OFF") == "1"
    sender = send or sdk_send_factory()
    delivered = set()
    for owner in sorted(grouped):
        mods = ", ".join(grouped[owner])
        if owner.lower() in opt_out:
            print(f"owner {owner}: opt-out ({mods})")
            continue
        if owner.lower() in sent_before:
            print(f"owner {owner}: suppressed, already notified for this run ({mods})")
            continue
        body = notice_text(report, rid, args.exit_code, grouped[owner])
        if not args.send or off:
            why = "off (NOTIFY_CHECKS_OFF=1)" if off else "dry-run"
            print(f'owner {owner}: {why} "{body}"')
            continue
        if deliver(owner, body, sender):
            delivered.add(owner.lower())
            print(f'owner {owner}: sent "{body}"')
        else:
            print(f"owner {owner}: send failed ({mods})")
    if unrouted:
        print(f"notify-checks: {unrouted} failing module(s) have no route; not notified")

    if args.send and not off and delivered:
        state[rid] = sorted(set(sent_before) | delivered)
        try:
            save_state(state_path, state)
        except OSError:
            print("notify-checks: cannot record delivery", file=sys.stderr)
    return args.exit_code


if __name__ == "__main__":
    raise SystemExit(main())
