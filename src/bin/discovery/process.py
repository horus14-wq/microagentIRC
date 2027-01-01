"""Run the staged discovery CLI against private homes and a refusing loopback proxy."""

import json
import os
import secrets
import socket
import subprocess
import sys
import tempfile
import time
from pathlib import Path


def exercise(binary: Path, root: Path) -> None:
    """Check independent grants, exact preview, restart, refusal and cancellation."""
    publisher, reader = root / "publisher", root / "reader"
    for folder in (publisher, reader):
        folder.mkdir(mode=0o700)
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
            "MAIRC_HOME",
            "TMPDIR",
        )
    }
    if "SystemRoot" in os.environ:
        env["SystemRoot"] = os.environ["SystemRoot"]
    secret = secrets.token_bytes(32)

    def invoke(*args, signing=False, success=True):
        result = subprocess.run(
            [binary, *args],
            input=secret if signing else b"",
            capture_output=True,
            timeout=20,
            env=env,
            cwd=root,
            check=False,
        )
        if (
            secret in result.stdout + result.stderr
            or secret.hex().encode() in result.stdout + result.stderr
        ):
            raise RuntimeError("credential leaked")
        if (result.returncode == 0) != success:
            raise RuntimeError("unexpected CLI status for " + args[0])
        return result.stdout

    with socket.socket() as proxy:
        # Bound but never listening. The only approved route must fail closed.
        proxy.bind(("127.0.0.1", 0))
        route = {"tor": "127.0.0.1:" + str(proxy.getsockname()[1])}
        author = invoke("fingerprint", signing=True).decode().strip()
        if os.name == "posix":
            env["CREDENTIALS_DIRECTORY"] = str(root)
            credential = root / "mairc-listing"
            credential.touch(mode=0o600)
            credential.write_bytes(secret)
            assert invoke("--service-key", "fingerprint").decode().strip() == author
            credential.chmod(0o644)
            invoke("--service-key", "fingerprint", signing=True, success=False)
            credential.chmod(0o600)
            invoke("--service-key", "inspect", reader, author, success=False)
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
                "introduction": {"type": "https", "value": "https://example.org/contact"},
                "expires_at": created + 86400,
            },
        }
        path = root / "grant.json"
        path.write_text(json.dumps(grant))
        preview = json.loads(invoke("preview", path))
        event = preview["event_before_signature"]
        assert json.loads(event["content"]) == grant["listing"]
        assert event["pubkey"] == author and preview["route"] == route
        approval = preview["approval"]
        invoke("publish", publisher, path, "wrong", success=False)
        invoke("publish", publisher, path, approval, success=False)
        invoke("find", reader, path, "--browse", success=False)
        assert not list(publisher.iterdir()) and not list(reader.iterdir())
        for _ in range(2):
            invoke("publish", publisher, path, approval, signing=True, success=False)
            status = json.loads(invoke("status", publisher))
            assert status["id"] == event["id"]
            assert status["outcomes"][relay] == "NIP-40 unavailable"
        withdraw = dict(
            grant,
            created_at=created + 1,
            listing={"version": 1, "state": "withdrawn", "expires_at": created + 86401},
        )
        stop = root / "withdraw.json"
        stop.write_text(json.dumps(withdraw))
        token = json.loads(invoke("preview", stop))["approval"]
        invoke("withdraw", publisher, stop, token, signing=True, success=False)
        invoke("publish", publisher, path, approval, signing=True, success=False)
        assert json.loads(invoke("status", publisher))["state"] == "withdrawn"
        query = root / "query.json"
        query.write_text(json.dumps({"browse_relays": [relay], "route": route}))
        invoke("find", reader, query, success=False)
        assert not list(reader.iterdir())
        output = invoke("find", reader, query, "--browse", success=False)
        assert json.loads(output.splitlines()[0])["coverage"] == "proxy failed"
        assert json.loads(invoke("inspect", reader, author)) == {
            "leads": 0,
            "offline": True,
        }
        assert not (reader / "publisher-v1.sqlite").exists()
        assert not (publisher / "browser-v1.sqlite").exists()


if __name__ == "__main__":
    with tempfile.TemporaryDirectory() as directory:
        exercise(Path(sys.argv[1]).resolve(strict=True), Path(directory))
    print("discovery process smoke passed")
