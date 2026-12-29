"""Smoke-test an unpacked MAIRC release in a disposable user home."""

import http.client
import json
import os
from pathlib import Path
import socket
import subprocess
import sys
import tempfile
import time


def _discovered_version(port, hub):
    """Read the advertised version from this archive's temporary daemon."""
    protocol = "2026-07-28"
    meta = {"io.modelcontextprotocol/protocolVersion": protocol,
            "io.modelcontextprotocol/clientCapabilities": {}}
    body = json.dumps({"jsonrpc": "2.0", "id": 1, "method": "server/discover",
                       "params": {"_meta": meta}})
    token = (hub / "token").read_text(encoding="ascii").strip()
    headers = {"Content-Type": "application/json", "Mcp-Method": "server/discover",
               "MCP-Protocol-Version": protocol, "Authorization": "Bearer " + token}
    conn = http.client.HTTPConnection("127.0.0.1", port, timeout=5)
    try:
        conn.request("POST", "/mcp", body, headers)
        response = conn.getresponse()
        if response.status != 200:
            raise RuntimeError(f"discovery failed with HTTP {response.status}")
        result = json.load(response)["result"]
        return result["_meta"]["io.modelcontextprotocol/serverInfo"]["version"]
    finally:
        conn.close()


def verify(binary, expected):
    """Test the executable, embedded skill, hook setup and local daemon together."""
    with tempfile.TemporaryDirectory(prefix="mairc-verify-") as temp:
        home = Path(temp)
        hub = home / "hub"
        hub.mkdir(mode=0o700)
        env = {key: os.environ[key] for key in ("PATH", "SystemRoot", "COMSPEC", "PATHEXT", "WINDIR")
               if key in os.environ}
        env.update(HOME=temp, USERPROFILE=temp, MAIRC_HOME=str(hub), APPDATA=temp,
                   LOCALAPPDATA=temp, TMPDIR=temp, TEMP=temp, TMP=temp)
        with socket.socket() as listener:
            listener.bind(("127.0.0.1", 0))
            port = listener.getsockname()[1]
        (hub / "config.json").write_text(json.dumps({"listen": f"127.0.0.1:{port}"}), encoding="utf-8")

        def run(*args):
            result = subprocess.run([binary, *args], env=env, cwd=home, stdin=subprocess.DEVNULL,
                                    stdout=subprocess.PIPE, encoding="utf-8", timeout=20)
            if result.returncode:
                print(result.stdout, file=sys.stderr)
                result.check_returncode()
            return result.stdout

        if run("version").strip() != expected:
            raise ValueError("binary version differs from tag")
        clients = ["--only", "codex,gemini"]
        run("install", *clients, "--dry-run", "--yes")
        config = home / ".codex/config.toml"
        if config.exists():
            raise ValueError("preview modified client settings")
        daemon = subprocess.Popen([binary, "daemon"], cwd=home, env=env, stdin=subprocess.DEVNULL)
        try:
            deadline = time.monotonic() + 15
            while daemon.poll() is None and time.monotonic() < deadline:
                if (hub / "token").is_file():
                    status = subprocess.run([binary, "status"], env=env, cwd=home, capture_output=True,
                                            encoding="utf-8", timeout=5)
                    if status.returncode == 0 and status.stdout.startswith(f"running {expected},"):
                        break
                time.sleep(0.1)
            else:
                raise RuntimeError("local verification daemon did not start")
            if _discovered_version(port, hub) != expected:
                raise ValueError("MCP discovery version differs from tag")
            run("install", *clients, "--yes")
            run("doctor", *clients)
            skill = (binary.parent / "skills/mairc/SKILL.md").read_bytes()
            for directory in (".agents", ".gemini"):
                if (home / directory / "skills/mairc/SKILL.md").read_bytes() != skill:
                    raise ValueError("embedded skill differs from archived skill")
            before = config.read_bytes()
            run("install", *clients, "--yes")
            if config.read_bytes() != before:
                raise ValueError("repeat installation changed client settings")
            run("install", *clients, "--uninstall", "--yes")
            if config.exists() or (home / ".gemini/settings.json").exists():
                raise ValueError("uninstall left managed settings")
        finally:
            if daemon.poll() is None:
                daemon.terminate()
            daemon.wait(timeout=10)


if __name__ == "__main__":
    verify(Path(sys.argv[1]).resolve(strict=True), sys.argv[2])
