#!/usr/bin/env python3
"""Check reviewed dependencies and bundled SQLite against Cargo.lock."""

import re
import tomllib
from pathlib import Path

ROOT = Path(__file__).resolve().parents[1]
RUNTIME = frozenset(
    """
    axum base64 chacha20poly1305 ed25519-dalek futures-util hex hostname hpke hyper hyper-util
    http-body-util libc libp2p-identity nostr rand reqwest rusqlite rustls security-framework
    tokio-rustls tokio-socks tokio-tungstenite webpki-roots
    serde serde_json sha2 subtle time tokio tokio-stream tokio-util
    unicode-general-category url windows-sys zeroize
""".split()
)
NET_RUNTIME = frozenset(
    """
    async-socks5 data-encoding futures-util hex iroh libc libp2p libp2p-core
    libp2p-identity libp2p-noise libp2p-yamux multistream-select rand_core
    rustix serde serde_json tokio tokio-util windows-sys x25519-dalek yamux
""".split()
)
REGISTRY = "registry+https://github.com/rust-lang/crates.io-index"
TRANSPORT_FEATURES = {
    ("dependencies", "iroh"): {"tls-ring"},
    ("dependencies", "libp2p"): {
        "dcutr",
        "ed25519",
        "kad",
        "macros",
        "noise",
        "relay",
        "tcp",
        "tokio",
        "yamux",
    },
    ("dev-dependencies", "iroh-relay"): {"server", "test-utils"},
}

PROTECTION_FEATURES = {
    "hpke": {"alloc", "chacha", "getrandom", "x25519"},
    "libp2p-identity": {"ed25519", "peerid", "serde"},
    "nostr": {"std", "os-rng"},
    "tokio-rustls": {"ring", "tls12"},
    "tokio-tungstenite": {"handshake", "rustls-tls-webpki-roots"},
}


def check_protection(manifest):
    """Keep public discovery and the codec opt-in and freeze cryptographic providers."""
    deps = manifest["dependencies"]
    features = manifest.get("features", {})
    if set(features) != {"discovery", "sqlcipher"} or features["sqlcipher"] != [
        "rusqlite/bundled-sqlcipher-vendored-openssl"
    ]:
        raise SystemExit("review optional codec and discovery features")
    if set(deps["rusqlite"].get("features", [])) != {"bundled"}:
        raise SystemExit("the executable must include SQLite without a default codec")
    optional = {
        "nostr", "tokio-tungstenite", "tokio-socks", "tokio-rustls",
        "webpki-roots", "http-body-util", "libp2p-identity",
    }
    if {k for k, v in deps.items() if isinstance(v, dict) and v.get("optional")} != optional:
        raise SystemExit("review optional discovery dependencies")
    if set(features["discovery"]) != {f"dep:{k}" for k in optional} | {
        "futures-util/sink", "hyper/client"
    }:
        raise SystemExit("review public discovery features")
    for name, enabled in PROTECTION_FEATURES.items():
        spec = deps.get(name)
        if (
            not isinstance(spec, dict)
            or spec.get("default-features") is not False
            or set(spec.get("features", [])) != enabled
            or any(name in g.get("dependencies", {}) for g in manifest.get("target", {}).values())
        ):
            raise SystemExit(f"review the protection features for {name}")
    if deps["nostr"].get("version") != "=0.45.12":
        raise SystemExit("review the Nostr event implementation")


def dependency_names(manifest, section):
    """Collect direct dependency names and reject alternate sources and renames."""
    names = set()
    for group in (manifest, *manifest.get("target", {}).values()):
        for name, spec in group.get(section, {}).items():
            if isinstance(spec, dict) and (
                spec.get("package", name) != name
                or any(
                    key in spec
                    for key in (
                        "path",
                        "git",
                        "registry",
                        "registry-index",
                        "workspace",
                    )
                )
            ):
                raise SystemExit(f"unreviewed dependency specification for {name}")
            names.add(name)
    return names


def main():
    """Reject unreviewed members, direct crates and unpinned sources before building."""
    manifest = tomllib.loads((ROOT / "Cargo.toml").read_text(encoding="utf-8"))
    workspace = manifest.get("workspace", {})
    if (
        workspace.get("members") != ["crates/mairc-net"]
        or workspace.get("exclude")
        or workspace.get("default-members") != ["."]
    ):
        raise SystemExit("review the workspace member change")
    if manifest.get("package", {}).get("name") != "mairc":
        raise SystemExit("review the root package change")
    net = tomllib.loads(
        (ROOT / "crates/mairc-net/Cargo.toml").read_text(encoding="utf-8")
    )
    if net.get("package", {}).get("name") != "mairc-net":
        raise SystemExit("review the network package change")
    for (section, name), features in TRANSPORT_FEATURES.items():
        spec = net.get(section, {}).get(name)
        if (
            not isinstance(spec, dict)
            or spec.get("default-features") is not False
            or set(spec.get("features", [])) != features
            or any(
                name in target.get(section, {})
                for target in net.get("target", {}).values()
            )
        ):
            raise SystemExit(f"review the network features for {name}")
    for package, expected, dev in (
        (manifest, RUNTIME, {"rusqlite", "tempfile"}),
        (net, NET_RUNTIME, {"iroh-relay", "tempfile", "tokio"}),
    ):
        runtime = dependency_names(package, "dependencies")
        if runtime != expected:
            raise SystemExit(
                f"review the runtime dependency change: {sorted(runtime ^ expected)}"
            )
        if dependency_names(package, "dev-dependencies") != dev:
            raise SystemExit("review the development dependency change")
        if dependency_names(package, "build-dependencies"):
            raise SystemExit("review the build dependency change")
    check_protection(manifest)
    locked = tomllib.loads((ROOT / "Cargo.lock").read_text(encoding="utf-8"))["package"]
    local = set()
    for package in locked:
        if "source" not in package:
            name = package["name"]
            if name not in {"mairc", "mairc-net"} or name in local:
                raise SystemExit(f"unreviewed dependency source for {name}")
            local.add(name)
            continue
        if package["source"] != REGISTRY:
            raise SystemExit(f"unreviewed dependency source for {package['name']}")
        if not re.fullmatch("[0-9a-f]{64}", package.get("checksum", "")):
            raise SystemExit(f"missing checksum for {package['name']}")
    if local != {"mairc", "mairc-net"}:
        raise SystemExit("missing workspace package in lockfile")
    print(
        f"Reviewed {len(RUNTIME)} mairc and {len(NET_RUNTIME)} mairc-net runtime "
        f"dependencies, {len(locked) - len(local)} pinned crates"
    )


if __name__ == "__main__":
    main()
