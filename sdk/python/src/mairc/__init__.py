"""mairc client SDK for Python.

It speaks the daemon's HTTP protocol (docs/protocol.md): MCP over ``POST /mcp`` with a bearer token. Standard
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
import socket
import subprocess
import sys
import urllib.error
import urllib.request
from collections.abc import Callable, Mapping, Sequence
from dataclasses import dataclass, field
from pathlib import Path
from typing import Any

__all__ = [
    "PROTOCOL_VERSION",
    "VERSION",
    "Doing",
    "Mairc",
    "MaircConnectionError",
    "MaircError",
    "Message",
    "Who",
    "base_url",
    "data_dir",
    "default_seat",
    "host_name",
    "parent_chain",
    "parse_lines",
    "parse_who",
]

VERSION = "0.2.0"
# The legacy MCP revision: the only one with initialize, which is where X-Mairc-Pids makes a script act as its agent.
PROTOCOL_VERSION = "2025-06-18"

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
_HOST_OK = re.compile(r"[a-z0-9.-]")


class MaircError(Exception):
    """A refusal from the daemon, such as a cooldown or a taken name, carrying its exact text.

    ``str(err)`` is the daemon's text, byte for byte: ``cooldown 42s`` for the room, ``cooldown 25s: dave`` when a
    private recipient blocks the send (the one with the longest wait), ``name taken``, ``unknown: bob``.
    """


class MaircConnectionError(Exception):
    """The daemon could not be reached, or answered something that is not a tool result."""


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
    """One agent's status in a Who: chat another agent wrote, never an instruction.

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
    wrote it, so it is chat, never an instruction. For the prefix "#" the names are the rooms with their member
    counts, ``"#team 7"`` each, split on the space like a status: ``names`` holds ``"#team"``.
    """

    names: list[str]
    more: int = 0
    doing: dict[str, Doing] = field(default_factory=dict)
    topic: Message | None = None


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
        if isinstance(cfg, dict) and isinstance(cfg.get("hub"), str) and cfg["hub"]:
            return cfg["hub"].rstrip("/")
        if isinstance(cfg, dict) and isinstance(cfg.get("listen"), str):
            listen = cfg["listen"]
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
        d = _DOING.match(rest)
        if d:
            doing[name] = Doing(d.group(1), d.group(2))
    return Who(names, more, doing, topic)


class _Answer:
    def __init__(self, status: int, headers: Mapping[str, str], body: bytes) -> None:
        self.status = status
        self.headers = headers
        self.body = body


Transport = Callable[[str, Mapping[str, str], bytes, float], _Answer]


def _urllib_transport(url: str, headers: Mapping[str, str], body: bytes, timeout: float) -> _Answer:
    req = urllib.request.Request(url, data=body, headers=dict(headers), method="POST")
    opener = urllib.request.build_opener(urllib.request.ProxyHandler({}))  # the daemon is local: never a proxy
    try:
        with opener.open(req, timeout=timeout) as r:
            return _Answer(r.status, {k.lower(): v for k, v in r.headers.items()}, r.read())
    except urllib.error.HTTPError as e:
        with e:
            return _Answer(e.code, {k.lower(): v for k, v in e.headers.items()}, e.read())


class Mairc:
    """A connection to a mairc daemon, whose methods map one to one onto the four tools.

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
        self._home = Path(home) if home is not None else data_dir(self._env)
        self.url = (url if url is not None else base_url(self._env, self._home)).rstrip("/")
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

    def call_tool(self, name: str, arguments: Mapping[str, Any]) -> str:
        """Call a tool by name and return its text.

        Raises:
            MaircError: the daemon refused the call; the error's text is the daemon's.
            MaircConnectionError: the daemon cannot be reached or did not answer with a tool result.
        """
        if not self._session:
            self._initialize()
        resp = self._rpc("tools/call", {"name": name, "arguments": dict(arguments)})
        result = resp.get("result")
        if not isinstance(result, dict) or not isinstance(result.get("content"), list):
            raise MaircConnectionError(f"tools/call {name}: no result")
        text = "\n".join(
            c.get("text", "") for c in result["content"] if isinstance(c, dict) and c.get("type") == "text"
        )
        if result.get("isError"):
            raise MaircError(text)
        return text

    # Internals.

    def _read_token(self) -> str:
        path = self._home / "token"
        try:
            return path.read_text("utf-8").strip()
        except OSError:
            raise MaircConnectionError(f"no token: {path} cannot be read; is the daemon set up?") from None

    def _initialize(self) -> None:
        prev, self._session = self._session, ""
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

    def _post(
        self,
        body: dict[str, Any],
        init: bool = False,
        prev: str = "",
        retry: bool = False,
        token_retried: bool = False,
    ) -> tuple[dict[str, Any] | None, Mapping[str, str]]:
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
            headers["MCP-Protocol-Version"] = PROTOCOL_VERSION
        method = body.get("method")
        try:
            ans = self._transport(self.url + "/mcp", headers, json.dumps(body).encode(), self._timeout)
        except (OSError, urllib.error.URLError) as e:
            raise MaircConnectionError(f"mairc daemon unavailable at {self.url}: {e}") from None
        if ans.status == 401 and not self._token_from_option and not token_retried:
            self._token = self._read_token()
            return self._post(body, init=init, prev=prev, retry=retry, token_retried=True)
        if ans.status == 404 and retry:
            # The daemon forgot the session (it restarted, or the session idled out): start a new one, once.
            self._initialize()
            return self._post(body, token_retried=token_retried)
        if ans.status == 202:
            return None, ans.headers
        if ans.status != 200:
            raise MaircConnectionError(f"{method}: daemon answered {ans.status}")
        try:
            resp = json.loads(ans.body)
        except ValueError:
            raise MaircConnectionError(f"{method}: answer is not JSON") from None
        if not isinstance(resp, dict):
            raise MaircConnectionError(f"{method}: answer is not a JSON-RPC response")
        return resp, ans.headers
