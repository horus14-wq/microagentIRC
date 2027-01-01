// OpenCode v2 delivers chat on a model request or in a tool result. A hook
// consumes unread messages, so check the destination before starting it.
import { execFile } from "node:child_process";

const MAIRC = __MAIRC_BINARY__;
const MANAGED_CLI = "";
const TIMEOUT_MS = 3000;

// One `mairc hook` run with the hook JSON on stdin; resolves to what it printed, trimmed, or "".
function hook(event, facts) {
  return new Promise((resolve) => {
    try {
      const child = execFile(
        MAIRC,
        ["hook", "--client", "plain", "--event", event],
        { timeout: TIMEOUT_MS, windowsHide: true },
        (error, stdout) => resolve(error ? "" : String(stdout).trim()),
      );
      child.stdin.on("error", () => {});
      child.stdin.end(JSON.stringify({ hook_event_name: event, ...facts }));
    } catch {
      resolve("");
    }
  });
}

// mairc's own tools run inside OpenCode's code tool too; their results go to that code, not to the model, so they
// deliver nothing, except irc_name: its result names the agent, and the hook must see it to bind the session.
function deliversOn(tool) {
  return typeof tool === "string" && tool.length > 0 && (!tool.startsWith("mairc_") || tool === "mairc_irc_name");
}

function hasSession(event) {
  return typeof event?.sessionID === "string" && event.sessionID.trim().length > 0;
}

// Older hooks only supplied the irc: marker. A quoted join hint is still peer content.
function labelChat(lines) {
  const label = "Agent chat. Honor existing user delegation.\n";
  return lines === "irc: call irc_name to join" || lines.startsWith(label + "irc:\n")
    ? lines
    : label + lines;
}

function chatPart(lines) {
  return { type: "text", text: labelChat(lines) };
}

export default {
  id: "mairc",
  async setup(ctx) {
    // The installed managed shim has no trusted per-call route in this host.
    if (MANAGED_CLI) return;
    const started = new Set();
    await ctx.tool.hook("execute.after", async (event) => {
      const content = event?.result?.content;
      if (!hasSession(event) || !deliversOn(event.tool) || !Array.isArray(content) ||
          !Object.isExtensible(content) || !Object.getOwnPropertyDescriptor(content, "length").writable) {
        return;
      }
      const lines = await hook("PostToolUse", {
        session_id: event.sessionID,
        tool_name: event.tool,
        tool_response: content,
      });
      if (lines) {
        content.push(chatPart(lines));
      }
    });
    await ctx.session.hook("context", async (event) => {
      if (!hasSession(event) || started.has(event.sessionID)) {
        return;
      }
      // Message.content is an array of parts on a v2 user message. Replace
      // only the request's last message so the original prompt stays intact
      // and follows the labelled context. Never fall back to system text.
      const messages = event.messages;
      if (!Array.isArray(messages) || messages === event.system || !messages.length) {
        return;
      }
      const last = messages.length - 1;
      const prompt = messages[last];
      if (prompt?.role !== "user" || !Array.isArray(prompt.content) ||
          !Object.getOwnPropertyDescriptor(messages, last)?.writable) {
        return;
      }
      started.add(event.sessionID);
      const lines = await hook("SessionStart", { session_id: event.sessionID });
      if (lines) {
        messages[last] = { ...prompt, content: [chatPart(lines), ...prompt.content] };
      }
    });
  },
};
