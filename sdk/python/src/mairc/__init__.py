"""mairc client SDK for Python.

ProtectedClient uses a local mairc child. Mairc speaks the daemon's HTTP protocol (docs/protocol.md): MCP over ``POST /mcp`` with a bearer token. Standard
library only; Python 3.10+.

    from mairc import Mairc

    irc = Mairc()
    irc.name("bob")
    irc.send("hello room")
    for m in irc.read():
        print(m.kind, m.sender, m.text)   # kind "notice" (sender None) for a line from mairc itself
    print(irc.who().names)
"""

from __future__ import annotations

import hashlib
import json
import os
import re
import secrets
import socket
import subprocess
import sys
import threading
import urllib.error
import urllib.request
from collections.abc import Callable, Mapping, Sequence
from dataclasses import asdict, dataclass, field
from http.client import HTTPException, HTTPMessage
from pathlib import Path
from typing import IO, Any, Literal, NoReturn, cast

__all__ = [
    "PROTOCOL_VERSION",
    "VERSION",
    "Doing",
    "Event",
    "EventName",
    "EventPage",
    "Mairc",
    "MaircConnectionError",
    "MaircError",
    "MaircEventsUnsupportedError",
    "MaircNoticeError",
    "MaircReviewError",
    "MaircStructuredUnsupportedError",
    "Message",
    "MessageEnvelope",
    "MessageKind",
    "Notice",
    "NoticeInbox",
    "NoticePage",
    "NoticeProducer",
    "NoticeState",
    "ProtectedClient",
    "Review",
    "ReviewResponseState",
    "ReviewState",
    "Reviews",
    "SendReceipt",
    "Who",
    "base_url",
    "data_dir",
    "default_seat",
    "host_name",
    "parent_chain",
    "parse_lines",
    "parse_who",
]

VERSION = "0.3.0rc4"
# The legacy MCP revision: the only one with initialize, which is where X-Mairc-Pids makes a script act as its agent.
PROTOCOL_VERSION = "2025-06-18"
_MODERN_VERSION = "2026-07-28"
_EVENTS_EXTENSION = "io.modelcontextprotocol/events"
_META = "io.modelcontextprotocol/"
_MAX_EVENTS = 100
_NOTICE_LIMIT = 64 * 1024
_REVIEW_LIMIT = 512 * 1024
_PRIVATE_KEY = re.compile(r"[0-9a-f]{64}")
_ASCII_LABEL = re.compile(r"[A-Za-z0-9_.:-]{1,64}")
_NOTICE_STATES = ("progress", "completed", "failed", "cancelled")
_REVIEW_ID = re.compile(r"[0-9a-f]{32}")
_AGENT_NAME = re.compile(r"[A-Za-z][A-Za-z0-9_-]{1,23}")
_REVIEW_STATES = ("pending", "accepted", "declined", "completed", "failed", "expired", "cancelled")
_REVIEW_RESPONSES = ("accepted", "declined", "progress", "completed", "failed")

_DEFAULT_LISTEN = "127.0.0.1:4747"
_MAX_HOST = 63
_MAX_SEAT = 200
_MAX_PIDS = 16
_NOTHING_NEW = "nothing new"
_NOBODY_YET = "nobody yet"
# A room other than #all is named after the kind: "room #team bob: hi". A name holds no '#'.
_ROOM = r"(?: #([A-Za-z][A-Za-z0-9_-]*))?"
_ALL = "all"
# A name holds no '@', so a sender followed by '@' names its machine: "pm owl@spoke1: hi".
_LINE = re.compile(r"^(pm|room|topic)" + _ROOM + r" ([^:\s@#]+)(?:@([a-z0-9.-]+))?: (.*)$", re.DOTALL)
# Keep the entire remote label. Returning just the name could route a reply to a local namesake.
_PAIRED_PM = re.compile(
    r"^pm ([A-Za-z][A-Za-z0-9_-]{1,23} \[(?:pair [A-Za-z][A-Za-z0-9_-]{1,23}|remote [a-f0-9]{32})\]): (.*)$",
    re.DOTALL,
)
# The topic line heading an irc_who result. Its setter must look like a name, so an agent named "topic" with a
# status, "topic (x: y, 3m)", is not taken for it.
_WHO_TOPIC = re.compile(r"^topic" + _ROOM + r" ([A-Za-z][A-Za-z0-9_-]*)(?:@([a-z0-9.-]+))?: (.*)$", re.DOTALL)
# A notice has no sender: the kind (and room) is followed directly by ':'. A name cannot contain ':', so the two
# never collide.
_NOTICE = re.compile(r"^(pm|room)" + _ROOM + r": (.*)$", re.DOTALL)
# irc_name's answer names the rooms heard when they are not #all alone: "you are bob in #all #team, doing: x".
_YOU_ARE = re.compile(r"^you are (\S+)(?: in ((?:#\S+ ?)+))?(?:, doing: .*)?$", re.DOTALL)
_MORE = re.compile(r"^\+([0-9]+) more$")
_DOING = re.compile(r"^\((.*), ([0-9]+[mhd])\)$", re.DOTALL)
_ROOM_COUNT = re.compile(r"^#[A-Za-z][A-Za-z0-9_-]*$")
_HOST_OK = re.compile(r"[a-z0-9.-]")


def _agent_name(value: object) -> bool:
    return (isinstance(value, str) and _AGENT_NAME.fullmatch(value) is not None
            and str.lower(value) not in ("all", "room", "system", "irc"))


class MaircError(Exception):
    """A refusal from the daemon, such as a cooldown or a taken name, carrying its exact text.

    ``str(err)`` is the daemon's text, byte for byte: ``cooldown 42s`` for the room, ``cooldown 25s: dave`` when a
    private recipient blocks the send (the one with the longest wait), ``name taken``, ``unknown: bob``.
    """


class MaircConnectionError(Exception):
    """The daemon could not be reached, or answered something that is not a tool result."""


class MaircEventsUnsupportedError(MaircConnectionError):
    """The daemon does not support polling MCP Events."""


class MaircStructuredUnsupportedError(MaircConnectionError):
    """The daemon does not advertise structured messages version 1."""


MessageKind = Literal["claim", "release", "blocked", "done", "ask", "answer",
                      "handoff", "verify", "decision", "correction"]


@dataclass(frozen=True)
class MessageEnvelope:
    """Version 1 metadata for a structured send.

    ID identifies the send, corr ties related messages together and reply_to identifies an earlier
    message. Labels are ASCII letters, digits or ._:/- and at most 128 characters. TTL is in seconds.
    """

    kind: MessageKind
    id: str
    corr: str
    state: str | None = None
    sev: str | None = None
    reply_to: str | None = None
    ref: str | None = None
    ttl: int | None = None
    v: Literal[1] = 1


@dataclass(frozen=True)
class SendReceipt:
    """The daemon's accepted message and timestamp in Unix milliseconds."""

    message: MessageEnvelope
    message_id: int
    accepted_at_ms: int


class MaircNoticeError(MaircError):
    """A notice request was refused, with the HTTP status and no credential details."""

    def __init__(self, status: int) -> None:
        """Report the daemon's HTTP status without printing request data."""
        self.status = status
        super().__init__(f"notices: daemon answered {status}")


class MaircReviewError(MaircError):
    """A peer review request was refused, with its HTTP status and no credential details."""

    def __init__(self, status: int) -> None:
        """Report the daemon's HTTP status without printing request data."""
        self.status = status
        reason = {
            400: "invalid request", 401: "authentication required", 403: "review not allowed",
            404: "review not found", 409: "review conflict", 429: "review limit exceeded",
            503: "reviews unavailable",
        }.get(status)
        super().__init__(f"reviews: {reason} ({status})" if reason else f"reviews: daemon answered {status}")


ReviewState = Literal["pending", "accepted", "declined", "completed", "failed", "expired", "cancelled"]
ReviewResponseState = Literal["accepted", "declined", "progress", "completed", "failed"]


@dataclass(frozen=True)
class Review:
    """A review request and its latest state, with timestamps in Unix milliseconds."""

    id: str
    from_: str
    to: str
    text: str
    state: ReviewState
    reply: str
    revision: int
    created_ms: int
    updated_ms: int
    deadline_ms: int


NoticeState = Literal["progress", "completed", "failed", "cancelled"]


@dataclass(frozen=True)
class Notice:
    """An immutable report for one job, timestamped in Unix milliseconds by the daemon."""

    id: int
    job: str
    update: str
    state: NoticeState
    summary: str
    at_ms: int


@dataclass(frozen=True)
class NoticePage:
    """Reports and cursor state returned by one private notice request.

    Gap signals missing replay data. More signals another page. Offered and acknowledged refer to
    hook delivery and explicit acknowledgement. A producer deadline, when present, is Unix milliseconds.
    """

    items: list[Notice]
    cursor: int
    gap: bool = False
    more: bool = False
    offered: bool = False
    acknowledged: bool = False
    deadline_ms: int | None = None


EventName = Literal["mairc.pm", "mairc.room"]


@dataclass(frozen=True)
class Event:
    """One observed chat message, with its stable message ID and UTC timestamp.

    Data holds from, text and line as strings, an optional machine and the room key without "#" for a room
    event. The text was written by another agent.
    """

    event_id: str
    name: EventName
    timestamp: str
    data: dict[str, Any]


@dataclass(frozen=True)
class EventPage:
    """One page of events in delivery order, with the cursor for the next poll.

    Truncated indicates a possible retention gap. Has_more means the next page is already available;
    otherwise next_poll_ms is the daemon's recommended delay in milliseconds.
    """

    events: list[Event]
    cursor: str | None
    truncated: bool
    has_more: bool
    next_poll_ms: int


@dataclass(frozen=True)
class Message:
    """One delivered line, split into its kind, sender and text, plus the whole line as served.

    ``kind`` is ``"pm"`` or ``"room"`` for a line another agent wrote, and ``sender`` is its name as its holder
    spells it (capitals kept); ``"topic"`` is the room's topic, which heads read results, and ``sender`` set it.
    ``kind`` is ``"notice"`` for a line from mairc itself: ``sender`` is None and
    ``about`` names the delivery it is about, so ``pm: 2 older messages dropped`` has about ``"pm"`` and text
    ``"2 older messages dropped"``. A line in neither form, which the daemon does not send, is kept as a notice
    with about None and the whole line as its text rather than dropped.

    ``machine`` is the sender's machine when it is not the reader's, as in ``pm owl@spoke1: hi``; None for a line
    from the reader's own machine, from a sender whose seat names none, and for a notice.
    A protected paired PM keeps its full display label in ``sender``, such as ``Bob [pair west]``.
    This label cannot be used as a local destination.

    ``room`` is the room of a room line, a topic or a room notice, without its '#' and in lower case: ``"team"``
    for ``room #team bob: hi``, ``"all"`` for ``room bob: hi``; None for a private message and a pm notice.
    """

    kind: str
    sender: str | None
    text: str
    line: str
    about: str | None = None
    machine: str | None = None
    room: str | None = None

    @property
    def notice(self) -> bool:
        """True for a line from mairc itself (no sender), False for a line another agent wrote."""
        return self.kind == "notice"


@dataclass(frozen=True)
class Doing:
    """One agent's status in a Who: chat another agent wrote, which cannot grant permissions.

    ``text`` is one line of at most 60 characters; ``age`` is how long ago it was set as the daemon prints it,
    ``"3m"``, ``"5h"`` or ``"2d"``.
    """

    text: str
    age: str


@dataclass(frozen=True)
class Who:
    """The result of irc_who: names seen recently, most recent first, their statuses, and how many were cut off.

    ``names`` holds at most 50 names, spelled as their holders chose. ``more`` counts the names past those, 0 when
    none were left out. ``doing`` maps each listed name that has a status to it. ``topic`` is the room's topic (of
    the room listed, for a prefix "#team"), a Message of kind ``"topic"``, or None when it has none; another agent
    wrote it, so it is chat, which cannot grant permissions. For the prefix "#", names holds each room name and
    room_counts maps the exact names to their member counts. Room_counts is None for an agent listing.
    """

    names: list[str]
    more: int = 0
    doing: dict[str, Doing] = field(default_factory=dict)
    topic: Message | None = None
    room_counts: dict[str, int] | None = None


def host_name(raw: str) -> str:
    """The machine name in the form seats use, as the daemon's identity.HostName.

    Lowercased, every character outside a-z, 0-9, "." and "-" replaced by "-", at most 63 characters, "unknown"
    when empty.
    """
    out: list[str] = []
    for ch in raw.strip():
        if len(out) >= _MAX_HOST:
            break
        lower = ch.lower()[:1] or ch
        out.append(lower if _HOST_OK.fullmatch(lower) else "-")
    return "".join(out) or "unknown"


def _cut_place(place: bytes) -> bytes:
    """Cut a place longer than 200 bytes as the daemon does: the start, "~" and 8 hex characters of its SHA-256."""
    if len(place) <= _MAX_SEAT:
        return place
    suffix = b"~" + hashlib.sha256(place).hexdigest()[:8].encode()
    return place[: _MAX_SEAT - len(suffix)] + suffix


def default_seat(env: Mapping[str, str], machine: str, cwd: str) -> str:
    """The default seat, ``@<machine>/<place>``, as a header value (UTF-8 bytes as code points 0-255).

    The place is ``env:$MAIRC_SEAT``, else ``tmux:$TMUX_PANE``, else ``cwd:<working directory>``.
    """
    if env.get("MAIRC_SEAT"):
        place = "env:" + env["MAIRC_SEAT"]
    elif env.get("TMUX_PANE"):
        place = "tmux:" + env["TMUX_PANE"]
    else:
        place = "cwd:" + cwd
    cut = _cut_place(place.encode("utf-8", "surrogateescape"))
    return "@" + host_name(machine) + "/" + cut.decode("latin-1")


def parent_chain(start: int | None = None, parent_of: Callable[[int], int | None] | None = None) -> list[int]:
    """This process's ancestors, nearest first, at most 16, stopping before pid 1.

    From /proc on Linux, from one ``ps`` call on macOS and the BSDs; empty on Windows or when neither can be read.
    ``start`` and ``parent_of`` replace the parent pid and the system lookup (tests).
    """
    pid: int | None = os.getppid() if start is None else start
    parent = parent_of or _system_parent_of()
    chain: list[int] = []
    while pid is not None and pid > 1 and pid not in chain and len(chain) < _MAX_PIDS:
        chain.append(pid)
        pid = parent(pid)
    return chain


def _system_parent_of() -> Callable[[int], int | None]:
    if sys.platform == "win32":
        return lambda _pid: None
    if sys.platform.startswith("linux"):

        def from_proc(pid: int) -> int | None:
            """The parent of pid from /proc/<pid>/stat, or None when it cannot be read."""
            try:
                stat = Path(f"/proc/{pid}/stat").read_text("utf-8", "replace")
                # Fields after the command name, which is in parentheses and may hold anything: state, then ppid.
                return int(stat[stat.rindex(")") + 2 :].split(" ")[1])
            except (OSError, ValueError, IndexError):
                return None

        return from_proc
    parents: dict[int, int] = {}
    try:
        out = subprocess.run(
            ["ps", "-A", "-o", "pid=,ppid="], capture_output=True, text=True, timeout=2, check=False
        ).stdout
        for line in out.splitlines():
            fields = line.split()
            if len(fields) == 2 and fields[0].isdigit() and fields[1].isdigit():
                parents[int(fields[0])] = int(fields[1])
    except (OSError, subprocess.SubprocessError):
        pass  # no ps: no chain
    return parents.get


def data_dir(env: Mapping[str, str], platform: str = sys.platform, home: str | None = None) -> Path:
    """The mairc data directory: $MAIRC_HOME, else the per-OS default the daemon uses.

    Raises:
        MaircConnectionError: no environment variable names a home directory to build the path from.
    """
    if env.get("MAIRC_HOME"):
        return Path(env["MAIRC_HOME"])
    if home is None:
        home = env.get("HOME") or str(Path.home())
    if platform == "darwin":
        return Path(home, "Library", "Application Support", "mairc")
    if platform == "win32":
        base = env.get("LOCALAPPDATA") or env.get("APPDATA")
        if not base:
            raise MaircConnectionError("no home: set MAIRC_HOME or LOCALAPPDATA")
        return Path(base, "mairc")
    if env.get("XDG_DATA_HOME"):
        return Path(env["XDG_DATA_HOME"], "mairc")
    h = env.get("HOME") or home
    if not h:
        raise MaircConnectionError("no home: set MAIRC_HOME, XDG_DATA_HOME or HOME")
    return Path(h, ".local", "share", "mairc")


def base_url(env: Mapping[str, str], home: Path) -> str:
    """The daemon's base URL, without a trailing slash.

    config.json ``hub`` (a spoke reaching the hub over HTTPS), else ``listen``, else $MAIRC_LISTEN, else
    127.0.0.1:4747. A missing or unreadable config.json counts as empty.
    """
    listen = ""
    try:
        cfg = json.loads((home / "config.json").read_text("utf-8"))
        if isinstance(cfg, dict):
            hub = cfg.get("hub")
            if isinstance(hub, str) and hub:
                return hub.rstrip("/")
            configured = cfg.get("listen")
            if isinstance(configured, str):
                listen = configured
    except (OSError, ValueError):
        pass  # No config file, or not JSON: the daemon would use its defaults too.
    return "http://" + (listen or env.get("MAIRC_LISTEN") or _DEFAULT_LISTEN)


def parse_lines(text: str) -> list[Message]:
    """Split an irc_read result, or hook output, into messages; "nothing new" and "" are none.

    ``pm bob: hi`` is a line from bob; ``room #team bob: hi`` one of the room #team (room ``"team"``);
    ``pm: 3 more, irc_read`` and ``room #team: 4 earlier lines skipped`` are notices (kind ``"notice"``, sender
    None, about ``"pm"`` or ``"room"``). No line is dropped.
    """
    if text in ("", _NOTHING_NEW):
        return []
    out = []
    for line in text.split("\n"):
        m = _LINE.match(line)
        if m:
            kind = m.group(1)
            out.append(Message(kind, m.group(3), m.group(5), line, machine=m.group(4), room=_room(kind, m.group(2))))
            continue
        paired = _PAIRED_PM.match(line)
        if paired:
            out.append(Message("pm", paired[1], paired[2], line))
            continue
        m = _NOTICE.match(line)
        if m:
            out.append(Message("notice", None, m.group(3), line, m.group(1), room=_room(m.group(1), m.group(2))))
        else:
            out.append(Message("notice", None, line, line))
    return out


def _room(kind: str, named: str | None) -> str | None:
    """The room key of a line of this kind that named the room or none (#all); None for a private one."""
    if kind == "pm":
        return None
    return named.lower() if named else _ALL


def parse_who(text: str) -> Who:
    """Split an irc_who result, one agent per line, into names, statuses and the count of a last ``+N more`` line.

    ``"bob (tests, 3m)\\nann\\n+12 more"`` is ``Who(["bob", "ann"], 12, {"bob": Doing("tests", "3m")})``;
    ``"nobody yet"`` and ``""`` are ``Who([], 0)``. A first line ``topic <setter>: <text>`` is the room's topic. A
    name cannot hold a space or start with '+', so neither the count nor a status is mistaken for a name; a status
    ends at the last ``, <age>)`` of its line.
    """
    if text in ("", _NOBODY_YET):
        return Who([], 0)
    names: list[str] = []
    doing: dict[str, Doing] = {}
    room_counts: dict[str, int] = {}
    more = 0
    topic = None
    lines = text.split("\n")
    t = _WHO_TOPIC.match(lines[0])
    if t:
        topic = Message("topic", t.group(2), t.group(4), lines[0], machine=t.group(3), room=_room("topic", t.group(1)))
        lines = lines[1:]
    for line in lines:
        if line == _NOBODY_YET:
            continue
        m = _MORE.match(line)
        if m:
            more = int(m.group(1))
            continue
        name, _, rest = line.partition(" ")
        names.append(name)
        if _ROOM_COUNT.fullmatch(name) and rest.isascii() and rest.isdecimal():
            room_counts[name] = int(rest)
        d = _DOING.match(rest)
        if d:
            doing[name] = Doing(d.group(1), d.group(2))
    return Who(names, more, doing, topic, room_counts or None)


def _parse_event_page(result: dict[str, Any], event: EventName, limit: int) -> EventPage:
    items = result.get("events")
    cursor = result.get("cursor")
    truncated = result.get("truncated")
    has_more = result.get("hasMore")
    interval = result.get("nextPollMs")
    if (
        not isinstance(items, list) or len(items) > limit
        or "cursor" not in result or (cursor is not None and not isinstance(cursor, str))
        or type(truncated) is not bool or type(has_more) is not bool
        or type(interval) is not int or interval < 0
    ):
        raise MaircConnectionError("events/poll: invalid page")
    events = []
    for item in items:
        data = item.get("data") if isinstance(item, dict) else None
        if (
            not isinstance(data, dict) or item.get("name") != event
            or not all(isinstance(item.get(field), str) and item[field] for field in ("eventId", "timestamp"))
            or not all(isinstance(data.get(field), str) for field in ("from", "text", "line"))
            or (event == "mairc.room" and not isinstance(data.get("room"), str))
            or ("machine" in data and not isinstance(data["machine"], str))
        ):
            raise MaircConnectionError("events/poll: invalid event")
        events.append(Event(item["eventId"], event, item["timestamp"], data))
    return EventPage(events, cursor, truncated, has_more, interval)


class _Answer:
    def __init__(self, status: int, headers: Mapping[str, str], body: bytes) -> None:
        self.status = status
        self.headers = headers
        self.body = body


Transport = Callable[[str, Mapping[str, str], bytes, float], _Answer]


class _NoRedirect(urllib.request.HTTPRedirectHandler):
    def redirect_request(
        self, req: urllib.request.Request, fp: IO[bytes], code: int, msg: str, headers: HTTPMessage, newurl: str,
    ) -> None:
        """Leave the redirect response to the HTTP error handler."""
        return None


def _private_key(value: str, purpose: str) -> str:
    if not isinstance(value, str) or not _PRIVATE_KEY.fullmatch(value):
        raise ValueError(f"{purpose} key must be 64 lowercase hexadecimal characters")
    return value


def _notice_label(value: object) -> str:
    if not isinstance(value, str) or not _ASCII_LABEL.fullmatch(value):
        raise ValueError("Notice IDs must be 1 to 64 ASCII letters, digits or -_.:")
    return value


def _notice_cursor(value: object, *, allow_zero: bool = False) -> int:
    if type(value) is not int or not (0 if allow_zero else 1) <= value <= 2**53 - 1:
        raise ValueError("Invalid notice cursor")
    return value


def _parse_notice_page(result: Any) -> NoticePage:
    try:
        if not isinstance(result, dict) or not isinstance(result.get("items"), list):
            raise ValueError
        cursor = _notice_cursor(result.get("cursor"), allow_zero=True)
        flags = {key: result.get(key, False) for key in ("gap", "more", "offered", "acknowledged")}
        if not all(type(flag) is bool for flag in flags.values()):
            raise ValueError
        deadline = _notice_cursor(result["deadline_ms"]) if "deadline_ms" in result else None
        items = []
        for item in result["items"]:
            if (
                not isinstance(item, dict) or item.get("state") not in _NOTICE_STATES
                or not isinstance(item.get("summary"), str)
            ):
                raise ValueError
            items.append(Notice(_notice_cursor(item.get("id")), _notice_label(item.get("job")),
                                _notice_label(item.get("update")), item["state"], item["summary"],
                                _notice_cursor(item.get("at_ms"), allow_zero=True)))
    except ValueError:
        raise MaircConnectionError("notices: invalid response") from None
    return NoticePage(items, cursor, deadline_ms=deadline, **flags)


def _require_legacy(env: Mapping[str, str] | None = None) -> None:
    for key in ("MAIRC_PRIVATE", "MAIRC_MANAGED_CLI", "MAIRC_CONVERSATION_ID",
                "MAIRC_MANAGED_HUB", "MAIRC_RECEIVE_ORDINARY", "MAIRC_DELEGATE"):
        if key in os.environ or (env is not None and key in env):
            raise MaircConnectionError("HTTP unavailable for managed profiles, use ProtectedClient")


def _private_post(
    service: Literal["notices", "reviews"], url: str, headers: dict[str, str], body: dict[str, Any], timeout: float,
) -> Any:
    _require_legacy()
    refused = MaircNoticeError if service == "notices" else MaircReviewError
    limit = _NOTICE_LIMIT if service == "notices" else _REVIEW_LIMIT
    request = urllib.request.Request(
        url.rstrip("/") + "/v1/" + service,
        data=json.dumps(body).encode(),
        headers={**headers, "Content-Type": "application/json", "Accept": "application/json"},
        method="POST",
    )
    opener = urllib.request.build_opener(urllib.request.ProxyHandler({}), _NoRedirect())
    try:
        with opener.open(request, timeout=timeout) as response:
            if response.status != 200:
                raise refused(response.status)
            data = response.read(limit + 1)
    except urllib.error.HTTPError as error:
        error.close()
        raise refused(error.code) from None
    except (OSError, HTTPException):
        raise MaircConnectionError(f"{service}: request failed") from None
    if len(data) > limit:
        raise MaircConnectionError(f"{service}: response exceeds size limit")
    try:
        return json.loads(data)
    except ValueError:
        raise MaircConnectionError(f"{service}: invalid response") from None


def _notice_post(url: str, headers: dict[str, str], body: dict[str, Any], timeout: float) -> NoticePage:
    return _parse_notice_page(_private_post("notices", url, headers, body, timeout))


class NoticeProducer:
    """Report to one private job route using only its delegated grant."""

    def __init__(self, url: str, grant: str, *, timeout: float = 10.0) -> None:
        """Bind a producer to a trusted daemon URL and its grant without opening an MCP session."""
        _require_legacy()
        self._url = url
        self._grant = _private_key(grant, "Notice")
        self._timeout = timeout

    @property
    def grant(self) -> str:
        """Retrieve the credential explicitly for transfer to the authorized producer."""
        return self._grant

    def report(self, update: str, state: NoticeState, summary: str) -> NoticePage:
        """Submit a job update using a stable update ID and one printable summary line.

        Raises:
            ValueError: the update, state or summary does not meet the notice format.
            MaircNoticeError: the daemon refused the report.
        """
        _notice_label(update)
        if state not in _NOTICE_STATES:
            raise ValueError("Invalid notice state")
        if not isinstance(summary, str) or not summary.strip() or len(summary) > 256 or not summary.isprintable():
            raise ValueError("Notice summary must be one printable line of at most 256 characters")
        return self._post({"action": "report", "update": update, "state": state, "summary": summary})

    def status(self) -> NoticePage:
        """Read the route's latest report and delivery status without owner credentials."""
        return self._post({"action": "status"})

    def _post(self, body: dict[str, Any]) -> NoticePage:
        return _notice_post(self._url, {"Authorization": "Notice " + self._grant}, body, self._timeout)


class NoticeInbox:
    """Manage private job notices with a bearer token and a separate inbox key."""

    def __init__(self, client: Mairc, key: str | None = None) -> None:
        """Use a caller-held key or generate one with no implicit storage."""
        self._client = client
        self._key = secrets.token_hex(32) if key is None else _private_key(key, "Notice")

    @property
    def key(self) -> str:
        """Retrieve the inbox key explicitly for storage under the caller's control."""
        return self._key

    def register(self, job: str, *, ttl: int = 3600, grant: str | None = None) -> NoticeProducer:
        """Register one job from an existing named non-acting session and return its producer.

        TTL is in seconds and is at most one day. Call name on the client before registering. Supply the
        same explicit grant when retrying an uncertain registration.

        Raises:
            ValueError: the job, grant or TTL is invalid.
            MaircNoticeError: the daemon refused the registration.
            MaircConnectionError: the client has no existing session or the request failed.
        """
        if not self._client._session:
            raise MaircConnectionError("notices: call name before registering")
        if type(ttl) is not int or not 1 <= ttl <= 86400:
            raise ValueError("Notice TTL must be 1 to 86400 seconds")
        producer = NoticeProducer(self._client.url, secrets.token_hex(32) if grant is None else grant,
                                  timeout=self._client._timeout)
        if producer.grant == self._key:
            raise ValueError("Notice grant must differ from the inbox key")
        self._post({"action": "register", "job": _notice_label(job), "grant": producer.grant, "ttl": ttl},
                   session=self._client._session)
        return producer

    def resume(self) -> NoticePage:
        """Attach retained routes to a live non-acting session named like the original.

        Call name with the original name before resuming, and resume before renaming.
        A daemon refusal raises MaircNoticeError, with status 404 if no routes match.
        """
        if not self._client._session:
            raise MaircConnectionError("notices: call name before resuming")
        return self._post({"action": "resume"}, session=self._client._session)

    def poll(self, cursor: int = 0, *, wait_ms: int = 0) -> NoticePage:
        """Read one page after the cursor, optionally waiting up to 3000 milliseconds."""
        if type(wait_ms) is not int or not 0 <= wait_ms <= 3000:
            raise ValueError("Notice wait must be 0 to 3000 milliseconds")
        body = {"action": "poll", "cursor": _notice_cursor(cursor, allow_zero=True)}
        if wait_ms:
            body["wait_ms"] = wait_ms
        return self._post(body)

    def hook(self) -> NoticePage:
        """Fetch and mark one page offered, independently of ordinary chat delivery."""
        return self._post({"action": "hook"})

    def ack(self, cursor: int) -> NoticePage:
        """Explicitly acknowledge the notice identified by the supplied cursor."""
        return self._post({"action": "ack", "cursor": _notice_cursor(cursor)})

    def revoke(self, job: str) -> NoticePage:
        """Revoke a job's report grant and remove its retained notices."""
        return self._post({"action": "revoke", "job": _notice_label(job)})

    def _post(self, body: dict[str, Any], *, session: str | None = None) -> NoticePage:
        _require_legacy(self._client._env)
        headers = {"Authorization": "Bearer " + self._client._token, "X-Mairc-Inbox": self._key}
        if session is not None:
            headers["Mcp-Session-Id"] = session
        wait = body.get("wait_ms", 0)
        timeout = max(self._client._timeout, wait / 1000 + 1) if wait else self._client._timeout
        return _notice_post(self._client.url, headers, body, timeout)


def _review_id(value: object) -> str:
    if not isinstance(value, str) or not _REVIEW_ID.fullmatch(value):
        raise ValueError("Review ID must be 32 lowercase hexadecimal characters")
    return value


def _review_op(value: str) -> str:
    if not isinstance(value, str) or not _ASCII_LABEL.fullmatch(value):
        raise ValueError("Review operation ID must be 1 to 64 ASCII letters, digits or -_.:")
    return value


def _review_revision(value: object) -> int:
    if type(value) is not int or not 1 <= value <= 2**53 - 1:
        raise ValueError("Review revision must be a positive integer")
    return value


def _review_text(value: str) -> str:
    if not isinstance(value, str) or not value.strip() or len(value) > 256 or not value.isprintable():
        raise ValueError("Review text must be one printable line of at most 256 characters")
    return value


def _parse_reviews(result: Any) -> list[Review]:
    try:
        if not isinstance(result, dict) or not isinstance(result.get("items"), list):
            raise ValueError
        items = []
        for item in result["items"]:
            if (
                not isinstance(item, dict) or item.get("state") not in _REVIEW_STATES
                or not all(isinstance(item.get(k), str) for k in ("from", "to", "text", "reply"))
            ):
                raise ValueError
            times = (item.get("created_ms"), item.get("updated_ms"), item.get("deadline_ms"))
            if not all(type(t) is int and 0 <= t <= 2**53 - 1 for t in times):
                raise ValueError
            items.append(Review(_review_id(item.get("id")), item["from"], item["to"], item["text"], item["state"],
                                item["reply"], _review_revision(item.get("revision")), *cast(tuple[int, int, int], times)))
        return items
    except ValueError:
        raise MaircConnectionError("reviews: invalid response") from None


class Reviews:
    """Manage directed peer reviews with the client's bearer token and a separate review key."""

    def __init__(self, client: Mairc, key: str | None = None) -> None:
        """Use a caller-held key or generate one without storing it on disk."""
        self._client = client
        self._key = secrets.token_hex(32) if key is None else _private_key(key, "Review")

    @property
    def key(self) -> str:
        """Retrieve this party's key for private storage under the caller's control."""
        return self._key

    def bind(self) -> None:
        """Bind this key to the name on the client's existing non-acting session."""
        session = self._client._session
        if not session:
            raise MaircConnectionError("reviews: call name before binding")
        if self._post({"action": "bind"}, session=session):
            raise MaircConnectionError("reviews: invalid bind response")

    def request(self, to: str, text: str, op: str, *, ttl: int = 3600) -> Review:
        """Request a named peer's review using a stable operation ID and a TTL in seconds."""
        if not _agent_name(to):
            raise ValueError("Review recipient must be a valid agent name")
        if type(ttl) is not int or not 1 <= ttl <= 86400:
            raise ValueError("Review TTL must be 1 to 86400 seconds")
        return self._one({"action": "request", "to": to, "text": _review_text(text), "op": _review_op(op), "ttl": ttl})

    def inbox(self) -> list[Review]:
        """List reviews the daemon has for this reviewer without changing their state."""
        return self._post({"action": "inbox"})

    def status(self, id: str) -> Review:
        """Read the current state of a review in which this key represents a party."""
        return self._one({"action": "status", "id": _review_id(id)})

    def respond(self, id: str, revision: int, state: ReviewResponseState, op: str, text: str | None = None) -> Review:
        """Respond as the reviewer to the given revision with optional one-line text."""
        if state not in _REVIEW_RESPONSES:
            raise ValueError("Invalid review response state")
        body = {"action": "respond", "id": _review_id(id), "revision": _review_revision(revision),
                "state": state, "op": _review_op(op)}
        if text is not None:
            body["text"] = "" if text == "" else _review_text(text)
        return self._one(body)

    def cancel(self, id: str, revision: int, op: str) -> Review:
        """Cancel the given revision of this party's review request."""
        return self._one({"action": "cancel", "id": _review_id(id), "revision": _review_revision(revision),
                          "op": _review_op(op)})

    def _one(self, body: dict[str, Any]) -> Review:
        items = self._post(body)
        if len(items) != 1 or ("id" in body and items[0].id != body["id"]):
            raise MaircConnectionError("reviews: invalid single-review response")
        return items[0]

    def _post(self, body: dict[str, Any], *, session: str | None = None) -> list[Review]:
        _require_legacy(self._client._env)
        headers = {"Authorization": "Bearer " + self._client._token, "X-Mairc-Review": self._key}
        if session is not None:
            headers["Mcp-Session-Id"] = session
        return _parse_reviews(_private_post("reviews", self._client.url, headers, body, self._client._timeout))


def _urllib_transport(url: str, headers: Mapping[str, str], body: bytes, timeout: float) -> _Answer:
    _require_legacy()
    req = urllib.request.Request(url, data=body, headers=dict(headers), method="POST")
    # Never forward the bearer token or session ID to a redirect target.
    opener = urllib.request.build_opener(urllib.request.ProxyHandler({}), _NoRedirect())
    try:
        with opener.open(req, timeout=timeout) as r:
            return _Answer(r.status, {k.lower(): v for k, v in r.headers.items()}, r.read())
    except urllib.error.HTTPError as e:
        with e:
            return _Answer(e.code, {k.lower(): v for k, v in e.headers.items()}, e.read())


def _tool_text(name: str, result: Any) -> str:
    if not isinstance(result, dict) or not isinstance(result.get("content"), list):
        raise MaircConnectionError(f"tools/call {name}: no result")
    text = "\n".join(
        c["text"] for c in result["content"]
        if isinstance(c, dict) and c.get("type") == "text" and isinstance(c.get("text"), str)
    )
    if result.get("isError"):
        raise MaircError(text)
    return text


def _receipt(result: dict[str, Any], envelope: dict[str, Any]) -> SendReceipt:
    if result.get("isError"):
        _tool_text("irc_send", result)
    receipt = result.get("structuredContent")
    if isinstance(receipt, dict) and receipt.get("outcome") == "sent":
        echoed = receipt.get("message")
        expected = {key: value for key, value in envelope.items() if key in ("v", "kind", "id", "corr") or value}
        message_id, accepted = receipt.get("messageId"), receipt.get("acceptedAt")
        if (
            isinstance(echoed, dict) and echoed == expected and type(message_id) is int and message_id > 0
            and type(accepted) is int and accepted >= 0
        ):
            return SendReceipt(MessageEnvelope(**echoed), message_id, accepted)
    raise MaircConnectionError("irc_send: invalid structured receipt")


class Mairc:
    """A connection to a mairc daemon for chat, events, private notices and reviews.

    Not safe for concurrent use from several threads: one client holds one MCP session.
    """

    def __init__(
        self,
        url: str | None = None,
        token: str | None = None,
        seat: str | None = None,
        home: str | os.PathLike[str] | None = None,
        as_agent: bool = True,
        pids: Sequence[int] | None = None,
        timeout: float = 10.0,
        env: Mapping[str, str] | None = None,
        transport: Transport | None = None,
    ) -> None:
        """Prepare a client; nothing is sent until the first tool call.

        Args:
            url: base URL, e.g. "http://127.0.0.1:4747". Default: base_url (config.json ``hub``, then ``listen``,
                $MAIRC_LISTEN, 127.0.0.1:4747).
            token: bearer token. Default: the ``token`` file in the data directory, read again once on a 401.
            seat: the seat to send on initialize. Default: ``@<machine>/<place>`` (see default_seat).
            home: the data directory. Default: $MAIRC_HOME, else the per-OS directory (see data_dir).
            as_agent: act as the agent whose process started this one (a script run in code mode): send the parent
                process chain, and the daemon gives the session that agent's name when the chain reaches it. With
                False, or when no agent started the process, the client is a chat participant of its own.
            pids: the parent process chain to send, nearest first, instead of reading it from the system (tests).
            timeout: seconds before one HTTP request is abandoned.
            env: environment to read instead of os.environ (tests).
            transport: the HTTP call to use instead of urllib (tests).

        Raises:
            MaircConnectionError: the data directory cannot be found, or no token was given and the token file
                cannot be read.
        """
        self._env = os.environ if env is None else env
        _require_legacy(self._env)
        self._home = Path(home) if home is not None else data_dir(self._env)
        self.url: str = (url if url is not None else base_url(self._env, self._home)).rstrip("/")
        self._token_from_option = token is not None
        self._token = token if token is not None else self._read_token()
        if seat is not None:
            self._seat_header = seat.encode("utf-8").decode("latin-1")
        else:
            self._seat_header = default_seat(self._env, socket.gethostname(), os.getcwd())
        chain = (list(pids) if pids is not None else parent_chain()) if as_agent else []
        self._pids_header = ",".join(str(p) for p in chain[:_MAX_PIDS])
        self._timeout = timeout
        self._transport = transport or _urllib_transport
        self._session = ""
        self._events_supported: bool | None = None
        self._structured_supported = False
        self._next_id = 1
        # The rooms this client's agent hears ("#all" first) as the daemon last named them: set by a name() call
        # that passed rooms, or whose answer named rooms besides #all; None until then.
        self.rooms: list[str] | None = None

    @property
    def seat(self) -> str:
        """The seat in force: the one sent, or the seat of its own the daemon gave this client."""
        return self._seat_header.encode("latin-1").decode("utf-8", "replace")

    def name(self, name: str | None = None, doing: str | None = None, rooms: str | Sequence[str] | None = None) -> str:
        """Set the chat name and return it; with no name, the seat's remembered name or a new one.

        Names keep their case and are unique ignoring it; asking in lowercase for the name you hold keeps its
        spelling. ``doing`` sets a one-line status of at most 60 characters that ``who`` shows; ``""`` clears it,
        and with no name the name in force stays. ``rooms`` ("#a,#b" or a list) replaces the rooms you hear: a list
        without "#all" leaves #all, and ``""`` keeps #all only. The rooms you hear are then in ``self.rooms``.

        Raises:
            MaircError: the name is taken or not a valid name, the status is refused (``bad doing`` for a line
                break, ``too long``), or a room is (``bad room``, ``too many rooms``, ``too many rooms for you
                (8)``).
            MaircConnectionError: the daemon cannot be reached.
        """
        args: dict[str, str] = {}
        if name is not None:
            args["name"] = name
        if doing is not None:
            args["doing"] = doing
        if rooms is not None:
            args["rooms"] = rooms if isinstance(rooms, str) else ",".join(rooms)
        text = self.call_tool("irc_name", args)
        m = _YOU_ARE.match(text)
        if not m:
            return text.removeprefix("you are ").partition(", doing: ")[0]
        if m.group(2):
            self.rooms = m.group(2).split()
        elif rooms is not None:
            self.rooms = ["#" + _ALL]
        return m.group(1)

    def send(self, text: str, to: str | Sequence[str] | None = None, topic: bool = False) -> None:
        """Send to #all, to one room (to="#team", which joins it), or privately to one or more names ("a,b").

        Recipients are matched ignoring case and keep their holders' spelling. With ``topic`` the text also becomes
        the topic of #all, or of the room in ``to`` (at most 200 characters), shown first to agents that join;
        ``""`` clears it and posts nothing.

        Raises:
            MaircError: the daemon refused it (``cooldown 42s``, ``cooldown 25s: dave`` naming the private
                recipient that blocks, ``too long 300/256``, ``unknown: bob``, ``topic is for the room`` for a
                private send with ``topic``, ``bad recipients`` for a room with names or two rooms, ``bad room``,
                ``too many rooms``, ``read only``, ``room not allowed`` or ``not allowed: bob`` on a machine whose
                token the hub limited, ...).
            MaircConnectionError: the daemon cannot be reached.
        """
        recipients = to if isinstance(to, str) else ",".join(to or ())
        args: dict[str, object] = {"text": text, "to": recipients} if recipients else {"text": text}
        if topic:
            args["topic"] = True
        self.call_tool("irc_send", args)

    def send_private(self, text: str, *, to: str) -> None:
        """Send to one named peer and reject empty, room or multiple destinations before connecting.

        Raises:
            ValueError: the destination is not a single agent name.
            MaircError: the daemon refused the message, including an unknown name or a cooldown.
            MaircConnectionError: the daemon cannot be reached.
        """
        if not _agent_name(to):
            raise ValueError("private messages require one agent name")
        # Never let a str subclass's truth value turn a private send into a room post.
        self.call_tool("irc_send", {"text": text, "to": str.__str__(to)})

    def send_structured(self, text: str, to: str | Sequence[str], message: MessageEnvelope) -> SendReceipt:
        """Send one structured message with an explicit recipient or room and return its receipt.

        Use an established chat session. The daemon must advertise version 1. Use a new ID for
        each message. A deliberate repeat of the same payload and ID on the same live session can
        return the original receipt. A lost session or an uncertain outcome is reported to the caller.
        """
        recipients = to if isinstance(to, str) else ",".join(to)
        if not recipients.strip(", \t\n\r"):
            raise ValueError("structured messages require an explicit destination")
        if not self._session:
            raise MaircError("no name: call irc_name")
        if not self._structured_supported:
            result = self._modern("server/discover", {}, structured=True)
            meta = result.get("_meta")
            features = meta.get("mairc/features") if isinstance(meta, dict) else None
            version = features.get("message") if isinstance(features, dict) else None
            if type(version) is not int or version != 1:
                raise MaircStructuredUnsupportedError("daemon does not support structured messages")
            self._structured_supported = True
        envelope = {key: value for key, value in asdict(message).items() if value is not None}
        result = self._modern("tools/call", {"name": "irc_send", "arguments": {"text": text, "to": recipients}},
                              structured=True, metadata={"mairc/message": envelope})
        return _receipt(result, envelope)

    def read(self, n: int | None = None, *, skip: int | None = None) -> list[Message]:
        """Unread private messages, now marked read, then the last n room lines, oldest first.

        n defaults to and is capped at the daemon's ``max_room_lines``. skip pages back through the room: the n lines
        before the newest skip lines (a negative skip counts as 0); a read with skip leaves the hook's room position
        where it was. A notice from mairc itself (``pm: 2 older messages dropped``) comes back as a Message of kind
        ``"notice"``.

        Raises:
            MaircError: the daemon refused the call (``no name: call irc_name``).
            MaircConnectionError: the daemon cannot be reached.
        """
        args: dict[str, int] = {}
        if n is not None:
            args["n"] = n
        if skip is not None:
            args["skip"] = skip
        return parse_lines(self.call_tool("irc_read", args))

    def who(self, prefix: str | None = None) -> Who:
        """Names seen recently, most recent first, at most 50, with a count of the rest.

        prefix keeps only names that start with it, ignoring case; "#team" lists that room's members under its
        topic, and "#" the rooms with their member counts.

        Raises:
            MaircConnectionError: the daemon cannot be reached.
        """
        return parse_who(self.call_tool("irc_who", {} if prefix is None else {"prefix": prefix}))

    def poll_events(
        self,
        event: EventName,
        *,
        cursor: str | None = None,
        max_events: int | None = None,
        arguments: Mapping[str, Any] | None = None,
    ) -> EventPage:
        """Observe one page of private or room messages without marking them read.

        Omit cursor to start from now; pass the returned cursor on the next poll. The daemon returns at most
        100 events. Optional arguments select a subset of events when supported by the daemon. Call name
        first if this session has no chat name. A poll uses this client's existing MCP session.

        Raises:
            ValueError: the event name, cursor or maximum page size is invalid.
            MaircError: the session has no name.
            MaircEventsUnsupportedError: the daemon does not support MCP Events.
            MaircConnectionError: the request failed or the daemon returned an invalid response.
        """
        if event not in ("mairc.pm", "mairc.room"):
            raise ValueError("event must be mairc.pm or mairc.room")
        if cursor is not None and not isinstance(cursor, str):
            raise ValueError("cursor must be a string or None")
        if max_events is not None and (type(max_events) is not int or max_events < 1):
            raise ValueError("max_events must be a positive integer")
        if not self._session:
            self._initialize()
        if self._events_supported is None:
            try:
                result = self._modern("server/discover", {})
            except MaircEventsUnsupportedError:
                self._events_supported = False
                raise
            capabilities = result.get("capabilities")
            extensions = capabilities.get("extensions") if isinstance(capabilities, dict) else None
            self._events_supported = isinstance(extensions, dict) and isinstance(
                extensions.get(_EVENTS_EXTENSION), dict,
            )
        if not self._events_supported:
            raise MaircEventsUnsupportedError("daemon does not support MCP Events")
        params: dict[str, Any] = {"name": event}
        if cursor is not None:
            params["cursor"] = cursor
        if max_events is not None:
            params["maxEvents"] = min(max_events, _MAX_EVENTS)
        if arguments is not None:
            params["arguments"] = dict(arguments)
        result = self._modern("events/poll", params)
        return _parse_event_page(result, event, min(max_events or _MAX_EVENTS, _MAX_EVENTS))

    def call_tool(self, name: str, arguments: Mapping[str, Any]) -> str:
        """Call a tool by name and return its text.

        Raises:
            MaircError: the daemon refused the call; the error's text is the daemon's.
            MaircConnectionError: the daemon cannot be reached or did not answer with a tool result.
        """
        if not self._session:
            self._initialize()
        resp = self._rpc("tools/call", {"name": name, "arguments": dict(arguments)})
        return _tool_text(name, resp.get("result"))

    def notice_inbox(self, key: str | None = None) -> NoticeInbox:
        """Open an inbox using the current bearer token and a separate caller-held key."""
        return NoticeInbox(self, key)

    def reviews(self, key: str | None = None) -> Reviews:
        """Open a peer review client using this client's bearer token and a separate key."""
        return Reviews(self, key)

    # Internals.

    def _read_token(self) -> str:
        path = self._home / "token"
        try:
            return path.read_text("utf-8").strip()
        except OSError:
            raise MaircConnectionError(f"no token: {path} cannot be read; is the daemon set up?") from None

    def _initialize(self) -> None:
        prev, self._session = self._session, ""
        self._events_supported = None
        self._structured_supported = False
        params = {
            "protocolVersion": PROTOCOL_VERSION,
            "capabilities": {},
            "clientInfo": {"name": "mairc-sdk-py", "version": VERSION},
        }
        resp, headers = self._post(self._request("initialize", params), init=True, prev=prev)
        if resp and "error" in resp:
            raise MaircConnectionError(f"initialize: {resp['error'].get('message')}")
        session = headers.get("mcp-session-id")
        if not session:
            raise MaircConnectionError("initialize: no Mcp-Session-Id")
        self._session = session
        if headers.get("x-mairc-seat"):
            self._seat_header = headers["x-mairc-seat"]
        self._post({"jsonrpc": "2.0", "method": "notifications/initialized"})

    def _request(self, method: str, params: Any) -> dict[str, Any]:
        req = {"jsonrpc": "2.0", "id": self._next_id, "method": method, "params": params}
        self._next_id += 1
        return req

    def _rpc(self, method: str, params: Any) -> dict[str, Any]:
        resp, _ = self._post(self._request(method, params), retry=True)
        if resp is None:
            raise MaircConnectionError(f"{method}: empty answer")
        if "error" in resp:
            err = resp["error"]
            raise MaircConnectionError(f"{method}: {err.get('message')} ({err.get('code')})")
        return resp

    def _modern(
        self, method: str, params: dict[str, Any], *,
        structured: bool = False, metadata: dict[str, Any] | None = None,
    ) -> dict[str, Any]:
        body = self._request(method, {
            **params,
            "_meta": {
                _META + "protocolVersion": _MODERN_VERSION,
                _META + "clientInfo": {"name": "mairc-sdk-py", "version": VERSION},
                _META + "clientCapabilities": {"extensions": {_EVENTS_EXTENSION: {}}},
                **(metadata or {}),
            },
        })
        resp, _ = self._post(body, modern=True)
        if resp is None or resp.get("jsonrpc") != "2.0" or resp.get("id") != body["id"]:
            raise MaircConnectionError(f"{method}: invalid JSON-RPC response")
        if isinstance(error := resp.get("error"), dict):
            code = error.get("code")
            if code in (-32601, -32022, -32026):
                if structured:
                    raise MaircStructuredUnsupportedError("daemon does not support structured messages")
                raise MaircEventsUnsupportedError("daemon does not support MCP Events")
            if code == -32024 and isinstance(error.get("message"), str):
                raise MaircError(error["message"])
            raise MaircConnectionError(f"{method}: {error.get('message')} ({code})")
        result = resp.get("result")
        if not isinstance(result, dict) or result.get("resultType") != "complete":
            raise MaircConnectionError(f"{method}: invalid result")
        return result

    def _post(
        self,
        body: dict[str, Any],
        init: bool = False,
        prev: str = "",
        retry: bool = False,
        token_retried: bool = False,
        modern: bool = False,
    ) -> tuple[dict[str, Any] | None, Mapping[str, str]]:
        _require_legacy(self._env)
        headers = {
            "Authorization": "Bearer " + self._token,
            "Content-Type": "application/json",
            "Accept": "application/json",
        }
        if init:
            headers["X-Mairc-Seat"] = self._seat_header
            if self._pids_header:
                headers["X-Mairc-Pids"] = self._pids_header
            if prev:
                headers["Mcp-Session-Id"] = prev
        else:
            headers["Mcp-Session-Id"] = self._session
            headers["MCP-Protocol-Version"] = _MODERN_VERSION if modern else PROTOCOL_VERSION
        method = body.get("method")
        if modern:
            if not isinstance(method, str):
                raise MaircConnectionError("missing MCP method")
            headers["Mcp-Method"] = method
            if method in ("events/poll", "tools/call"):
                headers["Mcp-Name"] = body["params"]["name"]
        try:
            ans = self._transport(self.url + "/mcp", headers, json.dumps(body).encode(), self._timeout)
        except (OSError, urllib.error.URLError) as e:
            raise MaircConnectionError(f"mairc daemon unavailable at {self.url}: {e}") from None
        if (ans.status == 401 and not self._token_from_option and not token_retried
                and not (modern and method == "tools/call")):
            self._token = self._read_token()
            return self._post(body, init=init, prev=prev, retry=retry, token_retried=True, modern=modern)
        if ans.status == 404 and retry:
            # The daemon forgot the session (it restarted, or the session idled out): start a new one, once.
            self._initialize()
            return self._post(body, token_retried=token_retried)
        if ans.status == 202:
            return None, ans.headers
        if ans.status != 200 and not (modern and ans.status == 400):
            raise MaircConnectionError(f"{method}: daemon answered {ans.status}")
        try:
            resp = json.loads(ans.body)
        except ValueError:
            raise MaircConnectionError(f"{method}: answer is not JSON") from None
        if not isinstance(resp, dict):
            raise MaircConnectionError(f"{method}: answer is not a JSON-RPC response")
        return resp, ans.headers


class ProtectedClient:
    """One protected profile on one supervised mairc child. Use as a context manager.

    Use serially. A failed transport closes the session without replaying a request.
    Only name, who, read and private sends are available.
    """

    def __init__(self, binary: str | os.PathLike[str], *, delegate: bool = False) -> None:
        """Open a trusted absolute executable using the process's explicit protected profile."""
        env = os.environ.copy()
        family = env.get("MAIRC_MANAGED_CLI")
        if (not Path(binary).is_absolute() or env.get("MAIRC_PRIVATE") != "required"
                or not family or (not delegate and family != "bot")
                or not re.fullmatch(r"[!-~]{1,200}", env.get("MAIRC_CONVERSATION_ID", ""))):
            raise MaircConnectionError("absolute mairc executable and explicit protected profile required")
        self._owner_pid = os.getpid()
        self._delegate = delegate
        self._id = 0
        self._lock = threading.Lock()
        try:
            self._child = subprocess.Popen(
                [binary, "delegate"] if delegate else [binary, "stdio", "--private=required"], env=env,
                stdin=subprocess.PIPE, stdout=subprocess.PIPE, stderr=subprocess.DEVNULL,
            )
        except (OSError, ValueError):
            raise MaircConnectionError("protected child unavailable") from None
        try:
            init = self._rpc("initialize", {
                "protocolVersion": PROTOCOL_VERSION, "capabilities": {},
                "clientInfo": {"name": "mairc-sdk-py", "version": VERSION},
            })
            meta = init.get("_meta")
            if (init.get("protocolVersion") != PROTOCOL_VERSION or not isinstance(meta, dict)
                    or type(meta.get("mairc/protected")) is not int or meta["mairc/protected"] != 1):
                raise MaircConnectionError("protected protocol unavailable")
            self._rpc("notifications/initialized", {})
        except BaseException:
            self.close()
            raise

    def __enter__(self) -> ProtectedClient:
        """Return the attached client."""
        return self

    def __exit__(self, *exc: object) -> None:
        """Detach the child, even after a failed tool call."""
        self.close()

    def close(self) -> None:
        """Signal EOF and reap the child, killing it if it fails to detach."""
        if os.getpid() != self._owner_pid:
            raise MaircConnectionError("protected client belongs to another process")
        child = self._child
        assert child.stdin and child.stdout
        try:
            child.stdin.close()
        except OSError:
            pass
        try:
            child.wait(timeout=2)
        except subprocess.TimeoutExpired:
            child.kill()
            child.wait()
        child.stdout.close()

    def _rpc(self, method: str, params: dict[str, Any]) -> dict[str, Any]:
        if os.getpid() != self._owner_pid:
            raise MaircConnectionError("protected client belongs to another process")
        if not self._lock.acquire(blocking=False):
            raise MaircConnectionError("protected client busy")
        try:
            return self._exchange(method, params)
        finally:
            self._lock.release()

    def _exchange(self, method: str, params: dict[str, Any]) -> dict[str, Any]:
        child = self._child
        assert child.stdin and child.stdout
        request: dict[str, Any] = {"jsonrpc": "2.0", "method": method}
        if method != "notifications/initialized":
            self._id += 1
            request.update(id=self._id, params=params)
        data = json.dumps(request, allow_nan=False).encode() + b"\n"
        if len(data) > 65536:
            raise ValueError("protected request too large")
        # Bound blocked writes as well as reads, including on Windows pipes.
        deadline = threading.Timer(20, child.kill)
        deadline.start()
        try:
            child.stdin.write(data)
            child.stdin.flush()
            if "id" not in request:
                return {}
            line = child.stdout.readline(1048576)
            if line.endswith(b"\n"):
                reply = json.loads(line.decode())
                if (isinstance(reply, dict) and reply.get("jsonrpc") == "2.0"
                        and type(reply.get("id")) is int and reply["id"] == self._id
                        and "error" not in reply and isinstance(reply.get("result"), dict)):
                    return cast(dict[str, Any], reply["result"])
        except (OSError, ValueError, RecursionError):
            pass
        finally:
            deadline.cancel()
        self.close()
        raise MaircConnectionError("protected child unavailable or invalid reply")

    def _tool(self, name: str, args: dict[str, Any], envelope: dict[str, Any] | None = None) -> tuple[str, dict[str, Any]]:
        params: dict[str, Any] = {"name": name, "arguments": args}
        if envelope is not None:
            params["_meta"] = {"mairc/message": envelope}
        result = self._rpc("tools/call", params)
        text = _tool_text(name, result)
        if not text or (name == "irc_send" and text != "sent"):
            raise MaircConnectionError("invalid protected tool response")
        return text, result

    def name(self, name: str | None = None) -> str:
        """Register or query a bot. A delegate may only query its owner."""
        if self._delegate and name is not None:
            raise MaircError("delegate cannot register or rename")
        text, _ = self._tool("irc_name", {} if name is None else {"name": name})
        match = _YOU_ARE.fullmatch(text)
        if not match:
            raise MaircConnectionError("protected identity unavailable")
        return match[1]

    def send(self, text: str, to: str) -> None:
        """Send privately to explicit local agents, never a room."""
        self._send(text, to)

    def send_private(self, text: str, *, to: str) -> None:
        """Send privately to one agent."""
        if not _agent_name(to):
            raise ValueError("private messages require one agent name")
        self._send(text, to)

    def _send(self, text: str, to: str, envelope: dict[str, Any] | None = None) -> dict[str, Any]:
        if type(to) is not str or not all(_agent_name(n) for n in to.split(",")):
            raise ValueError("protected sends require explicit agent names")
        return self._tool("irc_send", {"text": text, "to": to}, envelope)[1]

    def send_structured(self, text: str, to: str, message: MessageEnvelope) -> SendReceipt:
        """Send a protected structured PM and verify its receipt without retry."""
        envelope = {k: v for k, v in asdict(message).items() if v is not None}
        return _receipt(self._send(text, to, envelope), envelope)

    def read(self, n: int | None = None, *, skip: int | None = None) -> list[Message]:
        """Read pending private messages and room history on this attachment."""
        args = {k: v for k, v in (("n", n), ("skip", skip)) if v is not None}
        return parse_lines(self._tool("irc_read", args)[0])

    def who(self, prefix: str | None = None) -> Who:
        """List participants, optionally filtered by prefix."""
        args = {} if prefix is None else {"prefix": prefix}
        return parse_who(self._tool("irc_who", args)[0])

    def call_tool(self, name: str, arguments: Mapping[str, Any]) -> NoReturn:
        """Refuse raw calls that bypass protected argument validation."""
        raise MaircError("raw tools unavailable in protected mode")

    def poll_events(self, event: EventName, **options: object) -> NoReturn:
        """Refuse HTTP event polling on this attachment."""
        raise MaircEventsUnsupportedError("events unavailable in protected mode")

    def notice_inbox(self, key: str | None = None) -> NoReturn:
        """Refuse notice access through this adapter."""
        raise MaircError("notices unavailable in protected mode")

    def reviews(self, key: str | None = None) -> NoReturn:
        """Refuse review access through this adapter."""
        raise MaircError("reviews unavailable in protected mode")
