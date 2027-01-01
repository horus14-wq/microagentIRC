#!/usr/bin/env python3
"""Freeze legacy seat behaviour on disposable rc12 profiles before opting into conversation identity."""

import argparse
import json
import shutil
import tempfile
from contextlib import ExitStack
from pathlib import Path

from parity import Bins, Run, expect


def check(binary):
    """Exercise two simulated terminal moves, reuse and explicit seat recovery."""
    with tempfile.TemporaryDirectory() as out, ExitStack() as cleanup:
        run = Run(Bins(*([binary] * 4)), "legacy-conversation", out)
        cleanup.callback(shutil.rmtree, run.dir)
        cleanup.callback(run.stop_daemon)
        run.start_daemon()

        def client(pane, native, seat=""):
            c = run.stdio("legacy-test", {"MAIRC_SEAT": seat, "TMUX_PANE": pane,
                                         "CLAUDE_CODE_SESSION_ID": native})
            cleanup.callback(c.close)
            c.initialize()
            return c

        def hook(pane, native):
            return run.proc("hook", ["hook", "--client", "plain"],
                            stdin=json.dumps({"session_id": native}),
                            env_extra={"TMUX_PANE": pane})["stdout"]

        names = ["ember", "fern"]
        for i, name in enumerate(names):
            c = client(f"%{i}", f"chat-{i}")
            c.join({"name": name})
            expect(c.agent_name() == name, "initial registration failed")
            hook(f"%{i}", f"chat-{i}")
            c.close()
        fixed = client("%3", "station", "service")
        fixed.join({"name": "stable"})
        fixed.close()
        sender = client("%9", "sender")
        sender.join({"name": "sender"})
        for name in names + ["stable"]:
            sender.ok("irc_send", {"to": name, "text": f"only-{name}"})
        sender.close()
        run.stop_daemon()
        run.start_daemon()
        for i in (1, 0):
            name = names[i]
            new_pane = f"%{i+10}"
            text = hook(new_pane, f"chat-{i}")
            expect(f"only-{name}" in text and f"only-{names[1-i]}" not in text,
                   f"legacy moved hook failed for {name}: {text!r}")
            c = client(new_pane, f"chat-{i}")
            expect(c.call("irc_name", {"name": name}) == ("name taken", True),
                   "legacy moved seat unexpectedly recovered")
            c.close()
        unrelated = client("%0", "fresh")
        unrelated.join()
        expect(unrelated.agent_name() == names[0], "legacy terminal no longer reuses name")
        unrelated.close()
        fixed = client("%13", "station", "service")
        fixed.join()
        expect(fixed.agent_name() == "stable", "explicit seat lost its name")
        expect("only-stable" in fixed.ok("irc_read"), "explicit seat lost pending mail")
        print("Legacy seats: moved hooks recover, moved MCP names conflict, reused terminal inherits, explicit seat survives")


if __name__ == "__main__":
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--binary", type=Path, required=True)
    check(str(parser.parse_args().binary.resolve(strict=True)))
