// Exercise MAIRC_BIN or the local Rust release build. Skip if neither exists.

import assert from "node:assert/strict";
import { type ChildProcess, spawn } from "node:child_process";
import { once } from "node:events";
import { existsSync, mkdtempSync, writeFileSync } from "node:fs";
import { createServer } from "node:net";
import { tmpdir } from "node:os";
import { join, resolve } from "node:path";
import { createInterface } from "node:readline";
import { after, before, describe, it } from "node:test";

import { Mairc, MaircError, MaircNoticeError, type MessageEnvelope, NoticeProducer } from "../src/index.ts";

const exe = process.platform === "win32" ? "mairc.exe" : "mairc";
const bin = process.env.MAIRC_BIN || resolve(import.meta.dirname, "..", "..", "..", "target", "release", exe);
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
    // A name keeps its capitals; it is unique, and addressed, ignoring them.
    assert.equal(await bob.name("Bob"), "Bob");
    assert.equal(await bob.name("bob"), "Bob");
    assert.deepEqual(await bob.who(), { names: ["Bob", "ann"], doing: {}, more: 0 });
    // A status: set with only doing (the name stays), shown by who, then cleared.
    assert.equal(await ann.name(undefined, { doing: "e2e, (both) SDKs" }), "ann");
    const seen = await bob.who();
    assert.deepEqual(seen.doing, { ann: { text: "e2e, (both) SDKs", age: "0m" } });
    await assert.rejects(ann.name(undefined, { doing: "a\nb" }), (e: unknown) => e instanceof MaircError && e.message === "bad doing");
    assert.equal(await ann.name(undefined, { doing: "" }), "ann");
    assert.deepEqual((await bob.who()).doing, {});

    await ann.send("hello room");
    await ann.sendPrivate({ text: "just you", to: "bob" });
    const got = await bob.read();
    assert.deepEqual(
      got.map((m) => [m.kind, m.sender, m.text]),
      [
        ["pm", "ann", "just you"],
        ["room", "ann", "hello room"],
      ],
    );
    await assert.rejects(ann.send("again"), (e: unknown) => e instanceof MaircError && /^cooldown \d+s$/.test(e.message));
    // A private refusal names the recipient that blocks it, in the spelling its holder chose.
    await assert.rejects(
      ann.send("again", "BOB"),
      (e: unknown) => e instanceof MaircError && /^cooldown \d+s: Bob$/.test(e.message),
    );
    await assert.rejects(bob.name("ann"), (e: unknown) => e instanceof MaircError && e.message === "name taken");
    await assert.rejects(bob.name("ANN"), (e: unknown) => e instanceof MaircError && e.message === "name taken");

    // A fresh client in the same seat gets the remembered name back.
    const ann2 = new Mairc({ env, seat: "@e2e/env:ann" });
    assert.equal(await ann2.name(), "ann");
  });

  it("pages back through the room with skip, and filters who by prefix", async () => {
    const env = { MAIRC_HOME: home };
    const pages = ["PgA", "pgB", "pgC"].map((n) => ({ n, irc: new Mairc({ env, seat: `@e2e/env:${n}`, asAgent: false }) }));
    for (const { n, irc } of pages) {
      assert.equal(await irc.name(n), n);
      await irc.send(`line from ${n}`); // one room line each: the room cooldown is per sender
    }
    const reader = pages[0].irc;
    const room = async (n: number, skip?: number) =>
      (await reader.read(n, skip === undefined ? {} : { skip })).map((m) => [m.kind, m.sender, m.text]);
    assert.deepEqual(await room(1), [["room", "pgC", "line from pgC"]]);
    assert.deepEqual(await room(1, 1), [["room", "pgB", "line from pgB"]]);
    assert.deepEqual(await room(2, 1), [
      ["room", "PgA", "line from PgA"],
      ["room", "pgB", "line from pgB"],
    ]);
    assert.deepEqual(await room(1, -5), [["room", "pgC", "line from pgC"]]); // negative counts as 0

    const pg = await reader.who({ prefix: "PG" });
    assert.deepEqual([...pg.names].sort(), ["PgA", "pgB", "pgC"]);
    assert.equal(pg.more, 0);
    assert.deepEqual(await reader.who({ prefix: "pgb" }), { names: ["pgB"], doing: {}, more: 0 });
    assert.deepEqual(await reader.who({ prefix: "zz" }), { names: [], doing: {}, more: 0 });
  });

  it("polls private pages and a filtered room without consuming unread chat", async () => {
    const client = (name: string) => new Mairc({ env: { MAIRC_HOME: home }, seat: "@e2e/env:" + name, asAgent: false });
    const reader = client("pollreader");
    const one = client("pollsender");
    const two = client("pollother");
    await reader.name("PollReader", { rooms: ["#pollroom", "#pollother"] });
    await one.name("PollSender");
    await two.name("PollOther");
    const pm = await reader.pollEvents("mairc.pm");
    const room = await reader.pollEvents("mairc.room");
    assert.deepEqual(pm.events, []);
    assert.deepEqual(room.events, []);

    await one.send("first private", "PollReader");
    await two.send("second private", "PollReader");
    await one.send("chosen room", "#pollroom");
    await two.send("other room", "#pollother");

    const first = await reader.pollEvents("mairc.pm", { cursor: pm.cursor, maxEvents: 1 });
    assert.equal(first.hasMore, true);
    assert.deepEqual(first.events.map((event) => event.data.text), ["first private"]);
    const second = await reader.pollEvents("mairc.pm", { cursor: first.cursor, maxEvents: 1 });
    assert.equal(second.hasMore, false);
    assert.deepEqual(second.events.map((event) => event.data.text), ["second private"]);
    assert.deepEqual((await reader.pollEvents("mairc.pm", { cursor: second.cursor })).events, []);
    const filtered = await reader.pollEvents("mairc.room", { cursor: room.cursor, arguments: { room: "#POLLROOM" } });
    assert.deepEqual(filtered.events.map((event) => [event.data.room, event.data.text]), [["pollroom", "chosen room"]]);
    assert.equal((await reader.pollEvents("mairc.room", { cursor: "expired-cursor" })).truncated, true);
    assert.deepEqual((await reader.who({ prefix: "PollReader" })).names, ["PollReader"]);
    assert.deepEqual((await reader.read()).filter((message) => message.kind === "pm").map((message) => message.text),
      ["first private", "second private"]);
  });

  it("returns a structured handoff receipt and delivers once", async () => {
    const env = { MAIRC_HOME: home };
    const sender = new Mairc({ env, seat: "@e2e/env:handoff", asAgent: false });
    const reader = new Mairc({ env, seat: "@e2e/env:review", asAgent: false });
    await sender.name("Handoff");
    await reader.name("Review");
    const message: MessageEnvelope = { kind: "handoff", id: "item-3", corr: "queue-3", ref: "notes.md" };
    const receipt = await sender.sendStructured("review the notes", "Review", message);
    assert.deepEqual(receipt.message, { ...message, v: 1 });
    assert.ok(receipt.messageId > 0);
    assert.ok(receipt.acceptedAtMs > 0);
    assert.deepEqual(await sender.sendStructured("review the notes", "Review", message), receipt);
    assert.deepEqual((await reader.read()).filter((m) => m.kind === "pm").map((m) => m.text), [
      "v=1 kind=handoff id=item-3 corr=queue-3 ref=notes.md | review the notes",
    ]);
  });

  it("isolates a private notice producer to its job grant", async () => {
    const owner = new Mairc({ env: { MAIRC_HOME: home }, seat: "@e2e/env:notice-owner", asAgent: false });
    await owner.name("NoticeOwner");
    const inbox = owner.noticeInbox();
    const route = await inbox.register("job-fixture");
    const producer = new NoticeProducer(owner.url, route.grant);
    assert.deepEqual((await producer.status()).items, []);
    const first = await producer.report("step-1", "completed", "Fixture completed");
    assert.equal((await producer.report("step-1", "completed", "Fixture completed")).cursor, first.cursor);
    assert.deepEqual((await inbox.poll()).items.map((notice) => notice.summary), ["Fixture completed"]);
    assert.deepEqual((await inbox.poll(first.cursor, { waitMs: 10 })).items, []);
    assert.deepEqual((await owner.noticeInbox().poll()).items, []);
    assert.deepEqual((await owner.read()).filter((message) => message.kind === "pm"), []);
    assert.deepEqual((await inbox.hook()).items, first.items);
    assert.equal((await producer.status()).offered, true);
    assert.deepEqual((await inbox.hook()).items, []);
    assert.equal((await inbox.ack(first.cursor)).acknowledged, true);
    assert.equal((await producer.status()).acknowledged, true);
    await inbox.revoke("job-fixture");
    await assert.rejects(producer.status(), (error: unknown) => error instanceof MaircNoticeError && error.status === 404);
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

  it("a topic heads who and read until it is cleared", async () => {
    const env = { MAIRC_HOME: home };
    const setter = new Mairc({ env, seat: "@e2e/env:tset", asAgent: false });
    const clearer = new Mairc({ env, seat: "@e2e/env:tclr", asAgent: false });
    await setter.name("tset");
    await clearer.name("tclr");
    await assert.rejects(
      setter.send("goal: e2e", "tclr", { topic: true }),
      (e: unknown) => e instanceof MaircError && e.message === "topic is for the room",
    );
    await setter.send("goal: e2e", undefined, { topic: true });
    const topic = { kind: "topic", sender: "tset", text: "goal: e2e", line: "topic tset: goal: e2e", room: "all" };
    assert.deepEqual((await clearer.who({ prefix: "tclr" })).topic, topic);
    const read = await clearer.read(1);
    assert.deepEqual(read[0], topic);
    assert.deepEqual(read[1], {
      kind: "room",
      sender: "tset",
      text: "goal: e2e",
      line: "room tset: goal: e2e",
      room: "all",
    });
    await clearer.send("", undefined, { topic: true }); // its first room send: no cooldown yet
    assert.equal((await clearer.who()).topic, undefined);
  });
});
