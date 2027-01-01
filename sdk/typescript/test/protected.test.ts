import assert from "node:assert/strict";
import { chmodSync, copyFileSync, mkdtempSync, rmSync } from "node:fs";
import { tmpdir } from "node:os";
import { join } from "node:path";
import { afterEach, beforeEach, test } from "node:test";
import { Mairc, MaircConnectionError, MaircError, NoticeProducer, ProtectedClient } from "../src/index.ts";

let saved: NodeJS.ProcessEnv;
let root: string;
let binary: string;

beforeEach(() => {
  saved = process.env;
  process.env = { ...saved, MAIRC_MANAGED_CLI: "bot", MAIRC_CONVERSATION_ID: "stable", MAIRC_PRIVATE: "required" };
  root = mkdtempSync(join(tmpdir(), "mairc-sdk-"));
  binary = join(root, "mairc");
  copyFileSync(new URL("../../python/tests/protected_child.py", import.meta.url), binary);
  chmodSync(binary, 0o700);
});

afterEach(() => {
  process.env = saved;
  rmSync(root, { recursive: true });
});

test("HTTP is blocked for managed environments, including late changes", async () => {
  const managed = process.env;
  process.env = {};
  let calls = 0;
  const fetch = async () => { calls++; throw new Error("unexpected HTTP"); };
  const old = new Mairc({ token: "fixture", env: {}, fetch });
  const producer = new NoticeProducer("http://127.0.0.1:1", "0".repeat(64), { fetch });
  for (const key of ["MAIRC_PRIVATE", "MAIRC_CONVERSATION_ID", "MAIRC_MANAGED_CLI", "MAIRC_DELEGATE"]) {
    assert.throws(() => new Mairc({ token: "fixture", env: { [key]: "" } }), MaircConnectionError);
  }
  process.env = managed;
  assert.throws(() => new Mairc({ token: "fixture", env: {} }), MaircConnectionError);
  await assert.rejects(old.send("hello", "Brook"), MaircConnectionError);
  await assert.rejects(producer.report("one", "progress", "hello"), MaircConnectionError);
  assert.equal(calls, 0);
});

test("requires an absolute executable and explicit protected bot profile", async () => {
  assert.throws(() => Reflect.construct(ProtectedClient, [binary]), /use ProtectedClient.open/);
  await assert.rejects(ProtectedClient.open("mairc"), /absolute mairc/);
  for (const key of ["MAIRC_PRIVATE", "MAIRC_CONVERSATION_ID", "MAIRC_MANAGED_CLI"]) {
    const value = process.env[key];
    process.env[key] = "";
    await assert.rejects(ProtectedClient.open(binary), /explicit protected profile/);
    process.env[key] = value;
  }
});

const posix = { skip: process.platform === "win32" };
test("paired sender labels cannot address the local namesake", posix, async () => {
  process.env.MAIRC_CONVERSATION_ID = "paired";
  const client = await ProtectedClient.open(binary);
  try {
    const [paired, local, remote] = await client.read();
    assert.deepEqual([paired.sender, local.sender, remote.sender], [
      "Brook [pair west]", "Brook", "Brook [remote 11111111111111111111111111111111]",
    ]);
    for (const msg of [paired, remote]) {
      assert.deepEqual([msg.kind, msg.text, msg.machine], ["pm", "hello", undefined]);
      await assert.rejects(client.sendPrivate({ text: "hello", to: msg.sender }), TypeError);
    }
    await client.sendPrivate({ text: "hello", to: local.sender });
  } finally {
    await client.close();
  }
});

test("protected calls stay on one child and delegates cannot rename", posix, async () => {
  for (const delegate of [true, false]) {
    const client = await ProtectedClient.open(binary, { delegate });
    try {
      if (delegate) await assert.rejects(client.name("Other"), MaircError);
      assert.equal(await client.name(delegate ? undefined : "Ember"), "Ember");
      for (const to of ["", "#all", "Brook,#room"]) await assert.rejects(client.send("hello", to), TypeError);
      await assert.rejects(client.callTool("irc_send", {}), MaircError);
      await assert.rejects(client.pollEvents("mairc.pm"), MaircError);
      assert.throws(() => client.noticeInbox(), MaircError);
      assert.throws(() => client.reviews(), MaircError);
      await client.sendPrivate({ text: "hello", to: "Brook" });
      const receipt = await client.sendStructured("hello", "Brook", { kind: "ask", id: "one", corr: "job" });
      assert.equal(receipt.messageId, 7);
      assert.equal((await client.read())[0].text, "welcome");
      assert.deepEqual((await client.who()).names, ["Brook"]);
    } finally {
      await client.close();
    }
    await assert.rejects(client.read(), MaircConnectionError);
  }
});

test("no downgrade, replay or reconnect", posix, async () => {
  process.env.MAIRC_CONVERSATION_ID = "legacy";
  await assert.rejects(ProtectedClient.open(binary), /protected protocol unavailable/);
  await assert.rejects(ProtectedClient.open(join(root, "missing")), MaircConnectionError);
  process.env.MAIRC_CONVERSATION_ID = "bad-receipt";
  const bad = await ProtectedClient.open(binary);
  try {
    await assert.rejects(bad.sendStructured("hello", "Brook", { kind: "ask", id: "one", corr: "job" }),
      /invalid structured receipt/);
  } finally {
    await bad.close();
  }
  for (const mode of ["wrong-id", "exit"]) {
    process.env.MAIRC_CONVERSATION_ID = mode;
    const client = await ProtectedClient.open(binary);
    try {
      await assert.rejects(client.name("Ember"), MaircConnectionError);
      await assert.rejects(client.read(), MaircConnectionError);
    } finally {
      await client.close();
    }
  }
});
