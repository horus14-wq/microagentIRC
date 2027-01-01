"""Check managed installer output inside verify-release's disposable profile."""

import json
import os
import tomllib


def check_install(run, binary, home):
    """Check all nine family tags, preservation, repeat install and removal."""
    devin = "AppData/Roaming/devin" if os.name == "nt" else ".config/devin"
    servers = {
        "claude": (".claude.json", ("mcpServers", "mairc")),
        "codex": (".codex/config.toml", ("mcp_servers", "mairc")),
        "grok": (".grok/config.toml", ("mcp_servers", "mairc")),
        "devin": (f"{devin}/mcp_config.json", ("mcpServers", "mairc")),
        "opencode": (".config/opencode/opencode.json", ("mcp", "servers", "mairc")),
        "prime-agent": (".prime/agent/settings.json", ("mcpServers", "mairc")),
        "agy": (".gemini/config/mcp_config.json", ("mcpServers", "mairc")),
        "pi": (".pi/agent/mcp.json", ("mcpServers", "mairc")),
        "gemini": (".gemini/settings.json", ("mcpServers", "mairc")),
    }
    hooks = {
        "claude": ".claude/settings.json",
        "codex": ".codex/hooks.json",
        "grok": ".grok/hooks/mairc.json",
        "devin": f"{devin}/config.json",
        "agy": ".gemini/config/hooks.json",
        "gemini": ".gemini/settings.json",
    }
    plugins = {"pi": ".pi/agent/extensions/mairc.js", "opencode": ".config/opencode/plugins/mairc.js"}
    paths = {home / path for path in [*(item[0] for item in servers.values()), *hooks.values(), *plugins.values()]}
    clients = ["--only", ",".join(servers)]

    def snapshot():
        return {path: path.read_bytes() for path in paths if path.exists()}

    def command_args(path, keys):
        raw = (home / path).read_text(encoding="utf-8")
        node = tomllib.loads(raw) if path.endswith(".toml") else json.loads(raw)
        for key in keys:
            node = node[key]
        return node["args"] if "args" in node else node["command"][1:]

    preview = run(binary, "install", *clients, "--managed", "--dry-run", "--yes")
    for family in ("devin", "grok", "opencode", "pi", "prime-agent"):
        warning = f"{family}: managed chat stays pending here. Use a dedicated stdio profile or keep legacy mode."
        if preview.splitlines().count(warning) != 1:
            raise ValueError(f"missing dedicated profile notice for {family}")
    if "gemini: automatic managed chat requires a dedicated native executable." not in preview:
        raise ValueError("missing Gemini interpreter notice")
    if snapshot():
        raise ValueError("managed preview modified client settings")
    run(binary, "install", *clients, "--yes")
    for path, keys in servers.values():
        if command_args(path, keys) != ["stdio"]:
            raise ValueError("legacy install opted into managed identity")
    for path in hooks.values():
        if "--managed-cli=" in (home / path).read_text(encoding="utf-8"):
            raise ValueError("legacy install tagged a hook")

    run(binary, "install", *clients, "--managed", "--yes")
    for family, (path, keys) in servers.items():
        if command_args(path, keys) != ["stdio", f"--managed-cli={family}"]:
            raise ValueError(f"invalid managed stdio command for {family}")
    for family, path in hooks.items():
        if f"--managed-cli={family}" not in (home / path).read_text(encoding="utf-8"):
            raise ValueError(f"missing managed hook tag for {family}")
    for family, path in plugins.items():
        if f'const MANAGED_CLI = "{family}";' not in (home / path).read_text(encoding="utf-8"):
            raise ValueError(f"missing managed plugin guard for {family}")
    before = snapshot()
    for flags in ((), ("--managed",)):
        run(binary, "install", *clients, *flags, "--yes")
        if snapshot() != before:
            raise ValueError("repeat install changed managed client settings")
    run(binary, "install", *clients, "--uninstall", "--yes")
    if snapshot():
        raise ValueError("uninstall left a managed client entry")
