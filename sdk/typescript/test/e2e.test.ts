// End to end against the real daemon: $MAIRC_BIN, else bin/mairc at the repository root. Skipped when neither exists.

import assert from "node:assert/strict";
import { type ChildProcess, spawn } from "node:child_process";
import { existsSync, mkdtempSync, writeFileSync } from "node:fs";
import { createServer } from "node:net";
import { tmpdir } from "node:os";
import { join, resolve } from "node:path";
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
});
