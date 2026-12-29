// Drives mairc's Pi extension (argv[2], an .mjs copy) with a fake `pi` whose exec runs the fake `mairc` the Go test
// supplies, and prints one JSON object describing what each event did.
import { pathToFileURL } from "node:url";
import { execFileSync } from "node:child_process";
import { writeFileSync, rmSync } from "node:fs";

const [, , extension, outFile, failFile] = process.argv;
const mod = await import(pathToFileURL(extension).href);
const handlers = {};
let hookRuns = 0;
const pi = {
  on: (name, cb) => { handlers[name] = cb; },
  exec: async (cmd, args) => {
    hookRuns++;
    try {
      return { code: 0, stdout: execFileSync(cmd, args, { encoding: "utf8" }) };
    } catch (error) {
      return { code: error.status ?? 1, stdout: String(error.stdout ?? "") };
    }
  },
};
mod.default(pi);
const ctx = { sessionManager: { getSessionId: () => "pi-session-1" } };
const report = { handlers: Object.keys(handlers).sort() };
const result = async () => {
  const out = await handlers.tool_result({ content: [{ type: "text", text: "tool output" }] }, ctx);
  return out === null ? null : out.content.map((part) => part.text);
};

writeFileSync(outFile, process.argv[5] + "irc:\npm alice: hi");
await handlers.tool_result({}, ctx);
report.invalidRuns = hookRuns;
report.delivered = await result();
// The TypeScript Pi drops structuredContent when a patch replaces content without returning it; the extension
// must pass it through (the Rust port ignores the field).
const patched = await handlers.tool_result(
  { content: [{ type: "text", text: "tool output" }], structuredContent: { kept: 1 } }, ctx);
report.structured = patched && patched.structuredContent;
rmSync(outFile);
report.nothing = await result();
writeFileSync(failFile, "");
writeFileSync(outFile, "irc:\npm alice: ready");
report.failed = await result();
rmSync(failFile);
const beforeStart = hookRuns;
await handlers.session_start({}, ctx);
report.earlyRuns = hookRuns - beforeStart;
const prompt = async () => handlers.before_agent_start({ prompt: "task", systemPrompt: "base" }, ctx);
report.first = await prompt();
report.repeated = await prompt();
await handlers.session_start({}, ctx);
report.restarted = await prompt();
const newSession = async (text) => {
  writeFileSync(outFile, text);
  await handlers.session_start({}, ctx);
  return (await prompt()).message.content;
};
const join = "irc: call irc_name to join";
report.join = await newSession(join);
report.topic = await newSession("irc:\ntopic alice: updates\n" + join);
report.quoted = await newSession("irc:\npm alice: " + join);
rmSync(outFile);
await handlers.session_start({}, ctx);
report.idle = await prompt();
pi.exec = async () => { throw new Error("denied"); };
await handlers.session_start({}, ctx);
report.denied = await prompt();
console.log(JSON.stringify(report));
