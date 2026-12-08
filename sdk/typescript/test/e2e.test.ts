// End to end against the real daemon: $MAIRC_BIN, else bin/mairc at the repository root. Skipped when neither exists.

import assert from "node:assert/strict";
import { type ChildProcess, spawn } from "node:child_process";
import { once } from "node:events";
import { existsSync, mkdtempSync, writeFileSync } from "node:fs";
import { createServer } from "node:net";
import { tmpdir } from "node:os";
import { join, resolve } from "node:path";
import { createInterface } from "node:readline";
import { after, before, describe, it } from "node:test";

import { Mairc, MaircError } from "../src/index.ts";

const bin = process.env.MAIRC_BIN || resolve(import.meta.dirname, "..", "..", "..", "bin", "mairc");
const skip = existsSync(bin) ? false : `no mairc binary at ${bin} (run: task build, or set MAIRC_BIN)`;

function freePort(): Promise<number> {
  return new Promise((ok, fail) => {
    const s = createServer();
    s.once("error", fail);
    s.listen(0, "127.0.0.1", () => {
      const port = (s.address() as { port: number }).port;
      s.close(() => ok(port));
    });
  });
}

/** Wait until /healthz answers ok: the daemon is a separate process, so this is the one wait there is. */
async function healthy(url: string, daemon: ChildProcess): Promise<void> {
  for (let i = 0; i < 250; i++) {
    if (daemon.exitCode !== null) throw new Error(`daemon exited with ${daemon.exitCode}`);
    try {
      const r = await fetch(url + "/healthz");
      if ((await r.text()) === "ok") return;
    } catch {
      // not listening yet
    }
    await new Promise((r) => setTimeout(r, 20));
  }
  throw new Error("daemon did not become healthy in 5 s");
}

describe("against mairc daemon", { skip }, () => {
  let daemon: ChildProcess;
  let home: string;
  let url: string;

  before(async () => {
    home = mkdtempSync(join(tmpdir(), "mairc-sdk-e2e-"));
    const listen = `127.0.0.1:${await freePort()}`;
    writeFileSync(join(home, "config.json"), JSON.stringify({ listen }));
    url = `http://${listen}`;
    daemon = spawn(bin, ["daemon"], { env: { ...process.env, MAIRC_HOME: home }, stdio: "ignore" });
    await healthy(url, daemon);
  });

  after(() => {
    daemon?.kill("SIGTERM");
  });

  it("two clients chat in the room and privately", async () => {
    const env = { MAIRC_HOME: home };
    const ann = new Mairc({ env, seat: "@e2e/env:ann" });
    const bob = new Mairc({ env, seat: "@e2e/env:bob" });
    assert.equal(ann.url, url);
    assert.equal(await ann.name("ann"), "ann");
    assert.equal(await bob.name("Bob"), "bob");
    assert.deepEqual(await bob.who(), ["bob", "ann"]);

    await ann.send("hello room");
    await ann.send("just you", "bob");
    const got = await bob.read();
    assert.deepEqual(
      got.map((m) => [m.kind, m.sender, m.text]),
      [
        ["pm", "ann", "just you"],
        ["room", "ann", "hello room"],
      ],
    );
    await assert.rejects(ann.send("again"), (e: unknown) => e instanceof MaircError && /^cooldown \d+s$/.test(e.message));
    await assert.rejects(bob.name("ann"), (e: unknown) => e instanceof MaircError && e.message === "name taken");

    // A fresh client in the same seat gets the remembered name back.
    const ann2 = new Mairc({ env, seat: "@e2e/env:ann" });
    assert.equal(await ann2.name(), "ann");
  });

  it("a script started by an agent acts as that agent", async () => {
    // This test process plays the agent CLI: it runs a real `mairc stdio`, whose shim reports this process's pid.
    const agentEnv: NodeJS.ProcessEnv = { ...process.env, MAIRC_HOME: home, MAIRC_SEAT: "agent-pane" };
    for (const k of ["CLAUDE_CODE_SESSION_ID", "GEMINI_SESSION_ID", "GROK_SESSION_ID"]) delete agentEnv[k];
    const shim = spawn(bin, ["stdio"], { env: agentEnv, stdio: ["pipe", "pipe", "ignore"] });
    try {
      const lines = createInterface({ input: shim.stdout! });
      const answers = new Map<number, (v: unknown) => void>();
      lines.on("line", (line) => {
        const msg = JSON.parse(line) as { id?: number };
        if (typeof msg.id === "number") answers.get(msg.id)?.(msg);
      });
      const ask = (id: number, method: string, params: unknown) =>
        new Promise<{ result?: { content: { text: string }[] } }>((ok) => {
          answers.set(id, ok as (v: unknown) => void);
          shim.stdin!.write(JSON.stringify({ jsonrpc: "2.0", id, method, params }) + "\n");
        });
      await ask(1, "initialize", { protocolVersion: "2025-06-18", capabilities: {}, clientInfo: { name: "t", version: "0" } });
      shim.stdin!.write(JSON.stringify({ jsonrpc: "2.0", method: "notifications/initialized" }) + "\n");
      const named = await ask(2, "tools/call", { name: "irc_name", arguments: { name: "agent" } });
      assert.equal(named.result?.content[0].text, "you are agent");

      const script = new Mairc({ env: { MAIRC_HOME: home, MAIRC_SEAT: "script" }, pids: [process.pid] });
      assert.equal(await script.name(), "agent");
      await assert.rejects(script.name("other"), (e: unknown) => e instanceof MaircError && e.message === "name taken");

      const cy = new Mairc({ env: { MAIRC_HOME: home }, seat: "@e2e/env:cy", asAgent: false });
      await cy.name("cy");
      await script.send("from code", "cy");
      assert.deepEqual(
        (await cy.read()).filter((m) => m.kind === "pm").map((m) => [m.sender, m.text]),
        [["agent", "from code"]],
      );
      // Not started by the agent: a participant of its own.
      const stranger = new Mairc({ env: { MAIRC_HOME: home, MAIRC_SEAT: "stranger" }, pids: [1234567] });
      assert.notEqual(await stranger.name(), "agent");
    } finally {
      // End of input is how an agent CLI ends its shim.
      const exited = once(shim, "exit");
      shim.stdin!.end();
      await exited;
    }
  });
});
