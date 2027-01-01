"""Check both source or installed SDKs against a staged Linux binary in disposable profiles."""

import argparse
import json
import os
import shutil
import socket
import subprocess
import sys
import tempfile
from pathlib import Path

if __package__:
    from .test_conversations import _daemon, _shim
    from .test_protected import _card, _keys, _pin, _profile, _scan
else:
    from test_conversations import _daemon, _shim
    from test_protected import _card, _keys, _pin, _profile, _scan

_SDK = Path(__file__).resolve().parents[1] / "sdk"

_PYTHON = """
import os
import sys
from mairc import ProtectedClient, MessageEnvelope, MaircConnectionError, MaircError

binary = sys.argv[1]
with ProtectedClient(binary) as owner:
    assert owner.name("Ember") == "Ember"
    assert "Brook" in owner.who().names
    with ProtectedClient(binary, delegate=True) as child:
        assert child.name() == "Ember"
        try:
            child.name("Other")
        except MaircError:
            pass
        else:
            raise AssertionError("rename allowed")
        assert "Brook" in child.who().names
        assert [m.text for m in child.read()] == ["sdk-inbound-marker"]
        assert child.name() == "Ember"  # The prior delivery acknowledgment has completed.
        assert not owner.read()
        child.send_private("sdk-outbound-marker", to="Brook")
        receipt = owner.send_structured("sdk-structured-marker", "Brook", MessageEnvelope("ask", "one", "job"))
        assert receipt.message_id > 0
try:
    with ProtectedClient(binary, delegate=True) as stale:
        stale.name()
except (MaircConnectionError, MaircError):
    pass
else:
    raise AssertionError("delegate attached without owner")

os.environ["MAIRC_DELEGATE"] = "read"
with ProtectedClient(binary) as owner:
    assert owner.name() == "Ember"
    with ProtectedClient(binary, delegate=True) as child:
        assert not child.read()
        try:
            child.send("sdk-denied-marker", "Brook")
        except MaircError:
            pass
        else:
            raise AssertionError("read-only delegate sent a PM")
"""

_NODE = """
import assert from "node:assert/strict";
import { ProtectedClient, MaircError } from "mairc-source";
const binary = process.argv[2];
const owner = await ProtectedClient.open(binary);
try {
  assert.equal(await owner.name("Ember"), "Ember");
  assert.ok((await owner.who()).names.includes("Brook"));
  const child = await ProtectedClient.open(binary, { delegate: true });
  try {
    assert.equal(await child.name(), "Ember");
    await assert.rejects(child.name("Other"), MaircError);
    assert.ok((await child.who()).names.includes("Brook"));
    assert.deepEqual((await child.read()).map(m => m.text), ["sdk-inbound-marker"]);
    assert.equal(await child.name(), "Ember");
    assert.deepEqual(await owner.read(), []);
    await owner.sendPrivate({ text: "sdk-outbound-marker", to: "Brook" });
    const receipt = await child.sendStructured("sdk-structured-marker", "Brook", {kind:"ask", id:"one", corr:"job"});
    assert.ok(receipt.messageId > 0);
  } finally { await child.close(); }
} finally { await owner.close(); }
await assert.rejects(ProtectedClient.open(binary, { delegate: true }));

process.env.MAIRC_DELEGATE = "send";
const next = await ProtectedClient.open(binary);
try {
  assert.equal(await next.name(), "Ember");
  const child = await ProtectedClient.open(binary, { delegate: true });
  try {
    assert.equal(await child.name(), "Ember");
    await assert.rejects(child.read(), MaircError);
    await assert.rejects(child.who(), MaircError);
  } finally { await child.close(); }
} finally { await next.close(); }
"""


def _exchange(binary, env, bot, peer, node, entry, installed):
    """Have one SDK address the other, including an offline reply across a restart."""
    python = [*_python(installed), binary]
    js = [node, "--input-type=module", "-", binary]
    root = Path(env["HOME"])
    runner = _profile_env(bot, installed)
    prepare = """
import sys
from mairc import ProtectedClient
with ProtectedClient(sys.argv[1]) as client:
    assert client.name() == "Ember"
    client.send_private("sdk-python-to-node-marker", to="Brook")
"""
    answer = """
import assert from "node:assert/strict";
import { ProtectedClient } from "mairc-source";
const peer = await ProtectedClient.open(process.argv[2]);
try {
  assert.equal(await peer.name(), "Brook");
  assert.deepEqual((await peer.read()).map(m => m.text), ["sdk-python-to-node-marker"]);
  assert.deepEqual(await peer.read(), []);
  await peer.sendPrivate({text:"sdk-node-to-python-marker", to:"Ember"});
} finally { await peer.close(); }
""".replace("mairc-source", entry)
    receive = """
import sys
from mairc import ProtectedClient
with ProtectedClient(sys.argv[1]) as client:
    assert client.name() == "Ember"
    assert [m.text for m in client.read()] == ["sdk-node-to-python-marker"]
    assert not client.read()
"""
    for command, owner, script in ((python, runner, prepare), (js, peer, answer), (python, runner, receive)):
        with _daemon(binary, env):
            subprocess.run(
                command, env=owner, cwd=root, input=script, text=True,
                capture_output=True, check=True, timeout=60,
            )
    _scan(root, "sdk-python-to-node-marker")
    _scan(root, "sdk-node-to-python-marker")


def _python(installed):
    return [sys.executable, *(["-I"] if installed else []), "-B", "-"]


def _profile_env(bot, installed):
    if installed:
        return dict(bot)
    return dict(bot, PYTHONPATH=str(_SDK / "python/src"))


def _entry(node, installed):
    if not installed:
        return (_SDK / "typescript/src/index.ts").resolve(strict=True).as_uri()
    # The bot runs in a fresh temporary home. Resolve the package as a consumer
    # first and require its compiled export, without searching any global paths.
    expected = Path.cwd() / "node_modules" / "mairc" / "dist" / "index.js"
    actual = subprocess.check_output(
        [node, "--input-type=module", "-e", 'console.log(import.meta.resolve("mairc"))'],
        text=True, timeout=15, env={"PATH": os.defpath},
    ).strip()
    if expected.resolve(strict=True) != expected or expected.as_uri() != actual:
        raise ValueError("expected the locally installed mairc package entry")
    return actual


def _run(binary, runtime, source, *, installed, cross=None):
    with tempfile.TemporaryDirectory(prefix="mairc-sdk-") as folder:
        root = Path(folder)
        home = root / "hub"
        home.mkdir(mode=0o700)
        env = {key: folder for key in (
            "HOME", "USERPROFILE", "APPDATA", "LOCALAPPDATA", "TMPDIR",
            "XDG_CONFIG_HOME", "XDG_STATE_HOME", "XDG_RUNTIME_DIR", "XDG_DATA_HOME",
        )}
        env.update(PATH=os.defpath, MAIRC_HOME=str(home))
        with socket.socket() as listener:
            listener.bind(("127.0.0.1", 0))
            address = f"127.0.0.1:{listener.getsockname()[1]}"
        (home / "config.json").write_text(json.dumps({"listen": address, "private_cooldown_s": 0}))
        bot, peer = (
            dict(_profile(env, tag), MAIRC_MANAGED_CLI="bot", MAIRC_FIXTURE_STDIO_FLAG="--private=required")
            for tag in ("bot", "peer")
        )
        try:
            with _daemon(binary, env), _shim(binary, peer) as brook:
                assert brook("name", name="Brook") == "you are Brook"
                with _shim(binary, bot) as ember:
                    assert ember("name", name="Ember") == "you are Ember"
                    _pin(binary, bot, _card(binary, peer, "Brook"))
                    _pin(binary, peer, _card(binary, bot, "Ember"))
                assert brook("send", to="Ember", text="sdk-inbound-marker") == "sent"
                runner = dict(_profile_env(bot, installed), MAIRC_DELEGATE="read,send")
                subprocess.run(
                    [*runtime, binary], env=runner,
                    cwd=root, input=source, text=True, capture_output=True, check=True, timeout=60,
                )
                assert [brook("read"), brook("read")] == [
                    "pm Ember: sdk-outbound-marker",
                    "pm Ember: v=1 kind=ask id=one corr=job | sdk-structured-marker",
                ]
                assert brook("read") == "nothing new"
                for direction in ("inbound", "outbound", "structured", "denied"):
                    _scan(root, f"sdk-{direction}-marker")
            if cross:
                _exchange(binary, env, bot, peer, *cross, installed)
        finally:
            for client in (bot, peer):
                _keys(binary, client, "stop", ok=None)


def main():
    """Exercise standalone registration, delegation, private mail and structured receipts."""
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("binary", type=Path)
    parser.add_argument("--installed", action="store_true",
                        help="use this interpreter's installed wheel and the local npm installation")
    args = parser.parse_args()
    binary = args.binary.resolve(strict=True)
    node = shutil.which("node")
    if not node:
        parser.error("Node 22.18+ required")
    entry = _entry(node, args.installed)
    _run(binary, _python(args.installed), _PYTHON, installed=args.installed, cross=(node, entry))
    print("Python protected SDK and Python/TypeScript round trip passed")
    source = _NODE.replace("mairc-source", entry)
    _run(binary, [node, "--input-type=module", "-"], source, installed=args.installed)
    print("TypeScript protected SDK passed")


if __name__ == "__main__":
    main()
