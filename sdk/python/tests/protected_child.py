#!/usr/bin/env python3
"""Strict local stdio fixture shared by the SDK transport tests."""

import json
import os
import sys

delegate = sys.argv[1:] == ["delegate"]
assert delegate or sys.argv[1:] == ["stdio", "--private=required"]
mode = os.environ["MAIRC_CONVERSATION_ID"]
for seq, line in enumerate(sys.stdin):
    req = json.loads(line)
    assert req["jsonrpc"] == "2.0"
    if seq == 1:
        assert req == {"jsonrpc": "2.0", "method": "notifications/initialized"}
        continue
    params = req["params"]
    assert req["id"] == max(1, seq)
    if seq == 0:
        assert req["method"] == "initialize"
        assert params["protocolVersion"] == "2025-06-18"
        result = {"protocolVersion": "2025-06-18"}
        if mode != "legacy":
            result["_meta"] = {"mairc/protected": 1}
    else:
        assert req["method"] == "tools/call"
        args = params["arguments"]
        name = params["name"]
        if name == "irc_name":
            assert args == ({} if delegate else {"name": "Ember"})
            text = "you are Ember"
        elif name == "irc_send":
            assert args == {"to": "Brook", "text": "hello"}
            text = "sent"
        elif name == "irc_read":
            if mode == "paired":
                text = ("pm Brook [pair west]: hello\npm Brook: hello\n"
                        "pm Brook [remote 11111111111111111111111111111111]: hello")
            else:
                text = "pm Brook: welcome"
        else:
            assert name == "irc_who"
            text = "Brook"
        result = {"content": [{"type": "text", "text": text}]}
        if "_meta" in params:
            envelope = params["_meta"]["mairc/message"]
            assert envelope["v"] == 1 and envelope["kind"] == "ask"
            result["structuredContent"] = {"message": envelope, "outcome": "sent", "messageId": 7, "acceptedAt": 1}
            if mode == "bad-receipt":
                envelope["id"] = "wrong"
        if mode == "exit":
            break
        if mode == "wrong-id":
            req["id"] += 1
    print(json.dumps({"jsonrpc": "2.0", "id": req["id"], "result": result}), flush=True)
