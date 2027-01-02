"""Run the staged discovery CLI against private homes and a refusing loopback proxy."""

import json
import os
import secrets
import shutil
import socketserver
import sqlite3
import subprocess
import sys
import tempfile
import threading
import time
from contextlib import closing, contextmanager
from pathlib import Path


@contextmanager
def _refusing_proxy():
    """Reject SOCKS5 explicitly so a filtered port cannot turn refusal into timeout."""
    greetings = []

    class _Refuse(socketserver.StreamRequestHandler):
        def handle(self):
            """Read only the greeting and refuse every authentication method."""
            self.connection.settimeout(3)
            greetings.append(self.rfile.read(3))
            self.wfile.write(b"\x05\xff")

    with socketserver.TCPServer(("127.0.0.1", 0), _Refuse) as server:
        thread = threading.Thread(target=server.serve_forever, args=(0.05,))
        thread.start()
        try:
            yield {"tor": f"127.0.0.1:{server.server_address[1]}"}
        finally:
            server.shutdown()
            thread.join()
    assert greetings == [b"\x05\x01\x00"] * 8, "unexpected SOCKS5 attempts"


def _private_store(folder):
    if os.name != "nt":
        folder.mkdir(mode=0o700)
        return
    # Python's 0700 ACL includes administrators. The Rust store requires a
    # protected, single-ACE DACL and an explicit token-user owner at creation.
    shell = (
        Path(os.environ["SystemRoot"])
        / "System32/WindowsPowerShell/v1.0/powershell.exe"
    )
    script = """
    $ErrorActionPreference = 'Stop'
    $sid = [Security.Principal.WindowsIdentity]::GetCurrent().User.Value
    $acl = [Security.AccessControl.DirectorySecurity]::new()
    $acl.SetSecurityDescriptorSddlForm("O:${sid}D:P(A;;FA;;;${sid})")
    [void][IO.Directory]::CreateDirectory($env:STORE_PATH, $acl)
    """
    subprocess.run(
        [shell, "-NoProfile", "-NonInteractive", "-Command", script],
        check=True,
        timeout=20,
        env={**_environment(folder.parent), "STORE_PATH": str(folder)},
    )


def _environment(root):
    env = {
        name: str(root)
        for name in (
            "HOME",
            "USERPROFILE",
            "APPDATA",
            "LOCALAPPDATA",
            "XDG_DATA_HOME",
            "XDG_CONFIG_HOME",
            "XDG_STATE_HOME",
            "XDG_RUNTIME_DIR",
            "MAIRC_HOME",
            "TMPDIR",
            "TMP",
            "TEMP",
        )
    }
    if "SystemRoot" in os.environ:
        env["SystemRoot"] = os.environ["SystemRoot"]
    return env


def _seed_cache(publisher, reader, preview, relay, *, tamper=False):
    # Only in disposable stores, between processes. Simulate a cached result
    # without adding a test trust anchor or an import command to the CLI.
    def snapshot(db):
        return json.loads(
            db.execute("SELECT body FROM snapshot WHERE id=1").fetchone()[0]
        )

    with closing(
        sqlite3.connect(
            (publisher / "publisher-v1.sqlite").as_uri() + "?mode=ro", uri=True
        )
    ) as db:
        event = snapshot(db)["current"]["event"]
    assert event["sig"] and {k: v for k, v in event.items() if k != "sig"} == preview
    if tamper:
        # Valid listing shape, but the event signature no longer covers it.
        listing = json.loads(event["content"])
        listing["label"] = "Other"
        event["content"] = json.dumps(listing, separators=(",", ":"))
    with (
        closing(
            sqlite3.connect(
                (reader / "browser-v1.sqlite").as_uri() + "?mode=rw", uri=True
            )
        ) as db,
        db,
    ):
        cache = snapshot(db)
        cache["authors"][event["pubkey"]] = {"event": event, "sources": [relay]}
        db.execute("UPDATE snapshot SET body=? WHERE id=1", (json.dumps(cache),))


def exercise(binary: Path, root: Path) -> None:
    """Exercise two disposable installs with separate profiles and no public traffic."""
    if not __debug__:
        raise ValueError("process smoke requires Python assertions")
    binary = binary.resolve(strict=True)
    root = root.resolve(strict=True)
    with tempfile.TemporaryDirectory(dir=root, prefix="reader install ") as directory:
        copy = Path(directory) / binary.name
        shutil.copyfile(binary, copy)
        if os.name == "posix":
            copy.chmod(0o700)
        _exercise(binary, copy, root)


def _exercise(binary, reader_binary, root):
    owner, browser = root / "owner", root / "browser"
    publisher, reader = owner / "publisher", browser / "reader"
    for folder in (publisher, reader):
        folder.parent.mkdir(mode=0o700)
        _private_store(folder)
    secret = secrets.token_bytes(32)

    def invoke(*args, signing=False, success=True):
        reading = args[0] in ("find", "inspect", "seed")
        profile = browser if reading else owner
        env = _environment(profile)
        if args[0] == "--service-key":
            env["CREDENTIALS_DIRECTORY"] = str(owner)
        result = subprocess.run(
            [reader_binary if reading else binary, *args],
            input=secret if signing else b"",
            capture_output=True,
            timeout=20,
            env=env,
            cwd=profile,
            check=False,
        )
        if (
            secret in result.stdout + result.stderr
            or secret.hex().encode() in result.stdout + result.stderr
        ):
            raise RuntimeError("credential leaked")
        if result.returncode != (0 if success else 1):
            raise RuntimeError("unexpected CLI status for " + args[0])
        return result.stdout

    with _refusing_proxy() as route:
        author = invoke("fingerprint", signing=True).decode().strip()
        if os.name == "posix":
            credential = owner / "mairc-listing"
            credential.touch(mode=0o600)
            credential.write_bytes(secret)
            assert invoke("--service-key", "fingerprint").decode().strip() == author
            invoke("--service-key", "inspect", reader, author, success=False)
            credential.chmod(0o644)
            invoke("--service-key", "fingerprint", signing=True, success=False)
            credential.unlink()
        created = int(time.time()) - 10
        relay = "wss://relay.invalid/"
        grant = {
            "author": author,
            "created_at": created,
            "nip40": True,
            "route": route,
            "publish_relays": [relay],
            "listing": {
                "version": 1,
                "state": "active",
                "label": "Orchard",
                "capabilities": ["paired_direct_messages"],
                "introduction": {
                    "type": "https",
                    "value": "https://example.org/contact",
                },
                "expires_at": created + 86400,
            },
        }
        path = owner / "grant.json"
        path.write_text(json.dumps(grant))
        preview = json.loads(invoke("preview", path))
        event = preview["event_before_signature"]
        assert json.loads(event["content"]) == grant["listing"]
        assert event["pubkey"] == author and preview["route"] == route
        approval = preview["approval"]
        invoke("publish", publisher, path, "wrong", success=False)
        invoke("publish", publisher, path, approval, success=False)
        query = browser / "query.json"
        filters = {
            "browse_relays": [relay],
            "route": route,
            "label": "orchard",
            "capability": "paired_direct_messages",
        }
        query.write_text(json.dumps(grant))
        invoke("find", reader, query, "--browse", success=False)
        query.write_text(json.dumps(filters))
        invoke("find", reader, query, success=False)
        assert not list(publisher.iterdir()) and not list(reader.iterdir())
        for _ in range(2):
            invoke("publish", publisher, path, approval, signing=True, success=False)
            status = json.loads(invoke("status", publisher))
            assert status["id"] == event["id"]
            assert status["outcomes"][relay] == "NIP-40 unavailable"

        def search():
            output = invoke("find", reader, query, "--browse", success=False)
            coverage, *rows = map(json.loads, output.splitlines())
            assert coverage == {"relay": relay, "coverage": "proxy failed"}
            return rows

        def inspect():
            return list(map(json.loads, invoke("inspect", reader, author).splitlines()))

        assert search() == [{"leads": 0, "offline": False}]
        _seed_cache(publisher, reader, event, relay, tamper=True)
        assert not invoke("inspect", reader, author, success=False)
        _seed_cache(publisher, reader, event, relay)
        lead, summary = search()
        assert summary == {"leads": 1, "offline": False}
        assert lead["unverified_lead"] == author and lead["id"] == event["id"]
        assert lead["sources"] == [relay] and lead["cached_only"] is True
        assert lead["listing"] == grant["listing"]
        query.write_text(json.dumps(dict(filters, label="Other")))
        assert search() == [{"leads": 0, "offline": False}]
        query.write_text(json.dumps(filters))
        inspected, summary = inspect()
        assert summary == {"leads": 1, "offline": True}
        assert inspected.pop("age_seconds") >= lead.pop("age_seconds")
        assert inspected == lead

        # Never dial the endpoint. Exercise the offline selection boundary
        # on a signed, disposable revision with a refused relay connection.
        reference = {
            "network": "a7" * 16,
            "peer_id": "12D3KooWMMCTprdAZocxAYQ4y7gduJSWvK3gxppEk8upnhVdw1An",
            "address": "1.1.1.1:19451",
        }
        seed_listing = {
            "version": 2, "label": "Orchard", "state": "active",
            "capabilities": ["directory_v3"], "expires_at": created + 3600,
            "introduction": {"type": "directory_v3", "value": reference},
        }
        offer = owner / "seed.json"
        offer.write_text(json.dumps(dict(grant, created_at=created + 1, listing=seed_listing)))
        seed_preview = json.loads(invoke("preview", offer))
        assert "listening address" in seed_preview["warning"]
        assert not invoke("publish", publisher, offer, approval, signing=True, success=False)
        invoke("publish", publisher, offer, seed_preview["approval"], signing=True, success=False)
        offered = seed_preview["event_before_signature"]
        select = ("seed", reader, author, offered["id"], reference["network"])
        assert not invoke(*select, success=False)
        _seed_cache(publisher, reader, offered, relay, tamper=True)
        assert not invoke(*select, success=False)
        _seed_cache(publisher, reader, offered, relay)
        assert not invoke(*select[:-1], "00" * 16, success=False)
        assert json.loads(invoke(*select)) == {
            "seed": reference, "expires_at": seed_listing["expires_at"],
        }

        withdraw = dict(
            grant,
            created_at=created + 2,
            listing={"version": 1, "state": "withdrawn", "expires_at": created + 86402},
        )
        stop = owner / "withdraw.json"
        stop.write_text(json.dumps(withdraw))
        inactive = json.loads(invoke("preview", stop))
        token = inactive["approval"]
        invoke("withdraw", publisher, stop, token, signing=True, success=False)
        invoke("publish", publisher, path, approval, signing=True, success=False)
        assert json.loads(invoke("status", publisher))["state"] == "withdrawn"
        _seed_cache(publisher, reader, inactive["event_before_signature"], relay)
        assert search() == [{"leads": 0, "offline": False}]
        assert inspect() == [{"leads": 0, "offline": True}]
        assert not invoke(*select, success=False)
        assert not (reader / "publisher-v1.sqlite").exists()
        assert not (publisher / "browser-v1.sqlite").exists()


if __name__ == "__main__":
    with tempfile.TemporaryDirectory() as directory:
        exercise(Path(sys.argv[1]).resolve(strict=True), Path(directory))
    print("discovery process smoke passed")
