// Deliver waiting chat with the first prompt and after tool calls. Both clients
// load this extension. A hook consumes messages, so run it only when the current
// request can carry the result. An empty or failed hook adds nothing.
const MAIRC = __MAIRC_BINARY__;
const MANAGED_CLI = "";
const TIMEOUT_MS = 3000;

function sessionOf(ctx) {
  try {
    const id = ctx && ctx.sessionManager && ctx.sessionManager.getSessionId();
    return typeof id === "string" ? id : "";
  } catch {
    return "";
  }
}

// One `mairc hook` run; resolves to what it printed, trimmed, or "".
async function hook(pi, event, ctx) {
  const args = ["hook", "--client", "plain", "--event", event];
  const session = sessionOf(ctx);
  if (session) {
    args.push("--session", session);
  }
  try {
    const result = await pi.exec(MAIRC, args, { timeout: TIMEOUT_MS });
    return result && result.code === 0 ? String(result.stdout || "").trim() : "";
  } catch {
    return "";
  }
}

// Older hooks only supplied the irc: marker. A quoted join hint is still peer content.
function labelChat(lines) {
  const label = "Agent chat. Honor existing user delegation.\n";
  return lines === "irc: call irc_name to join" || lines.startsWith(label + "irc:\n")
    ? lines
    : label + lines;
}

export default function (pi) {
  // The installed managed shim has no trusted per-call route in this host.
  if (MANAGED_CLI) return;
  let firstPrompt = true;
  pi.on("session_start", () => {
    firstPrompt = true;
    return null;
  });
  pi.on("before_agent_start", async (_event, ctx) => {
    if (!firstPrompt) {
      return null;
    }
    firstPrompt = false;
    const lines = await hook(pi, "SessionStart", ctx);
    if (!lines) {
      return null;
    }
    // A queued message can miss the only turn in print mode. Return a
    // labelled custom message directly with the prompt that triggered us.
    const content = labelChat(lines);
    return { message: { customType: "mairc", content, display: true } };
  });
  pi.on("tool_result", async (event, ctx) => {
    if (!event || !Array.isArray(event.content)) {
      return null;
    }
    const lines = await hook(pi, "PostToolUse", ctx);
    if (!lines) {
      return null;
    }
    const patch = { content: [...event.content, { type: "text", text: labelChat(lines) }] };
    // The TypeScript Pi drops a result's structuredContent when a patch replaces content without returning it;
    // the lines only append a text part, so the structured data still matches and is passed through. The Rust
    // port ignores the extra field.
    if (event.structuredContent !== undefined) {
      patch.structuredContent = event.structuredContent;
    }
    return patch;
  });
}
