"""Exercise two temporary user Keychains on a disposable GitHub-hosted Mac only."""

import argparse
import contextlib
import ctypes as ffi
import hashlib
import json
import os
import secrets
import socket
import subprocess
import sys
import tempfile
from pathlib import Path

if __package__:
    from . import test_native_managed as smoke
else:
    import test_native_managed as smoke

_USER = 0
_NO_ITEM = -25300
_SERVICE = b"mairc-keyd-v1"


def _hosted():
    return sys.platform == "darwin" and os.geteuid() != 0 and all(
        os.environ.get(key) == value for key, value in {
            "GITHUB_ACTIONS": "true",
            "GITHUB_EVENT_NAME": "workflow_dispatch",
            "RUNNER_ENVIRONMENT": "github-hosted",
            "RUNNER_OS": "macOS",
        }.items()
    )


def _framework():
    # Use the same file-based Security.framework API as the service. Keep the
    # temporary passwords in this process, outside argv and the environment.
    security = ffi.CDLL("/System/Library/Frameworks/Security.framework/Security")
    cf = ffi.CDLL("/System/Library/Frameworks/CoreFoundation.framework/CoreFoundation")
    ref, number, flag, data = ffi.c_void_p, ffi.c_uint32, ffi.c_ubyte, ffi.c_char_p
    out = ffi.POINTER(ref)
    signatures = {
        "SetUserInteractionAllowed": [flag],
        "CopyDomainDefault": [number, out],
        "SetDomainDefault": [number, ref],
        "CopyDomainSearchList": [number, out],
        "SetDomainSearchList": [number, ref],
        "Create": [data, number, data, flag, ref, out],
        "Lock": [ref],
        "GetPath": [ref, ffi.POINTER(number), ref],
        "GetStatus": [ref, ffi.POINTER(number)],
        "Unlock": [ref, number, data, flag],
        "Delete": [ref],
        "FindGenericPassword": [ref, number, data, number, data, ref, ref, ref],
    }
    for name, types in signatures.items():
        func = getattr(security, "SecKeychain" + name)
        func.argtypes = types
        func.restype = ffi.c_int32
    cf.CFRelease.argtypes = [ref]
    cf.CFRelease.restype = None

    def call(name, *args, expected=0):
        result = getattr(security, "SecKeychain" + name)(*args)
        if result != expected:
            raise RuntimeError(f"Keychain {name} returned {result}, expected {expected}")

    return call, cf.CFRelease


def _keychain_path(call, ref):
    path = ffi.create_string_buffer(4096)
    length = ffi.c_uint32(ffi.sizeof(path))
    call("GetPath", ref, ffi.byref(length), path)
    return Path(os.fsdecode(path.value))


def _check_default(expected):
    """Check a fresh process sees the disposable, unlocked user Keychain."""
    call, release = _framework()
    call("SetUserInteractionAllowed", False)
    ref = ffi.c_void_p()
    call("CopyDomainDefault", _USER, ffi.byref(ref))
    try:
        if not _keychain_path(call, ref).samefile(expected):
            raise RuntimeError("service process selected a different user Keychain")
        status = ffi.c_uint32()
        call("GetStatus", ref, ffi.byref(status))
        smoke._expect(status.value & 1, 1, "service Keychain unlocked")
    finally:
        release(ref)


def _verify_child(call, ref, env):
    """Refuse to start the service if a child would select the login Keychain."""
    if not _hosted():
        raise RuntimeError("requires a disposable macOS workflow runner")
    expected = _keychain_path(call, ref)
    root = Path(env["MAIRC_HOME"])
    if expected.resolve(strict=True).parent != root:
        raise RuntimeError("unexpected disposable Keychain location")
    probe = (
        "import runpy,sys; from pathlib import Path; "
        "sys.path.insert(0, str(Path(sys.argv[1]).parent)); "
        "runpy.run_path(sys.argv[1])['_check_default'](sys.argv[2])"
    )
    subprocess.run([sys.executable, "-IB", "-c", probe, Path(__file__).resolve(), expected],
                   env=env, cwd=root, check=True, timeout=15)


@contextlib.contextmanager
def _temporary_user_keychains(root):
    if not _hosted():
        raise RuntimeError("requires a disposable macOS workflow runner")
    call, release = _framework()
    call("SetUserInteractionAllowed", False)
    with contextlib.ExitStack() as stack:
        # Snapshot both user preferences before creating anything. Register
        # cleanup so restoration precedes deletion even on a failed assertion.
        original, search = ffi.c_void_p(), ffi.c_void_p()
        call("CopyDomainDefault", _USER, ffi.byref(original))
        stack.callback(release, original)
        call("CopyDomainSearchList", _USER, ffi.byref(search))
        stack.callback(release, search)
        owned = stack.enter_context(contextlib.ExitStack())
        stack.callback(call, "SetDomainSearchList", _USER, search)
        stack.callback(call, "SetDomainDefault", _USER, original)

        def create(label):
            path = root / (label + ".keychain-db")
            password, ref = secrets.token_hex(32).encode("ascii"), ffi.c_void_p()
            call("Create", os.fsencode(path), len(password), password, False, None, ffi.byref(ref))
            owned.callback(release, ref)
            owned.callback(call, "Delete", ref)
            call("Unlock", ref, len(password), password, True)
            return ref, password

        live, password = create("primary")
        empty, _ = create("empty")
        call("SetDomainDefault", _USER, live)

        @contextlib.contextmanager
        def locked():
            call("Lock", live)
            try:
                status = ffi.c_uint32()
                call("GetStatus", live, ffi.byref(status))
                smoke._expect(status.value & 1, 0, "test Keychain locked")
                yield
            finally:
                call("Unlock", live, len(password), password, True)

        yield call, live, empty, locked()


def _exercise(binary, root):
    if not _hosted():
        raise RuntimeError("requires a disposable macOS workflow runner")
    env = smoke._environment(root)
    profiles = []
    for tag in ("a", "b"):
        # Security.framework user preferences must match the process that chose
        # the temporary Keychain. All mairc paths and working files stay in root.
        profiles.append(dict(env, HOME=os.environ["HOME"], MAIRC_KEY_HOME=str(root / tag),
                             MAIRC_MANAGED_CLI="codex",
                             MAIRC_CONVERSATION_ID="native-managed-smoke", MAIRC_SEAT=tag,
                             MAIRC_PRIVATE="required"))
    with socket.socket() as listener:
        listener.bind(("127.0.0.1", 0))
        port = listener.getsockname()[1]
    (root / "config.json").write_text(json.dumps({
        "listen": f"127.0.0.1:{port}", "private_cooldown_s": 0,
    }), encoding="utf-8")
    left, right = profiles
    with _temporary_user_keychains(root) as (call, live, empty, outage):
        _verify_child(call, live, left)
        smoke._exercise(binary, env, port, left, right, outage)
        # Request item existence only. Supplying null outputs avoids reading
        # the wrapping secret into the fixture.
        account = hashlib.sha256(os.fsencode(root / "a")).hexdigest().encode("ascii")
        query = (len(_SERVICE), _SERVICE, len(account), account, None, None, None)
        call("FindGenericPassword", live, *query)
        call("SetDomainDefault", _USER, empty)
        _verify_child(call, empty, left)
        call("FindGenericPassword", empty, *query, expected=_NO_ITEM)
        result = smoke._command(binary, left, "keyd")
        smoke._expect((result.returncode, result.stderr), (1, "key vault locked or unavailable\n"),
                      "missing Keychain item must prevent startup")
        call("FindGenericPassword", empty, *query, expected=_NO_ITEM)
        call("SetDomainDefault", _USER, live)
        _verify_child(call, live, left)
        with smoke._keyd(binary, left):
            smoke._identity(binary, left)


def main():
    """Check lock, unlock, absent-item refusal and delivery in the optional native job."""
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("binary", type=Path)
    parser.add_argument("--disposable-github-mac", action="store_true")
    args = parser.parse_args()
    if not (args.disposable_github_mac and _hosted()):
        parser.error("only for the disposable GitHub-hosted macOS verification job")
    binary = args.binary.resolve(strict=True)
    if not binary.is_file() or not os.access(binary, os.X_OK):
        parser.error("expected an executable staged mairc")
    with tempfile.TemporaryDirectory(prefix="ma-kc-", dir="/private/tmp") as folder:
        _exercise(binary, Path(folder).resolve(strict=True))
    print("PASS macOS Keychain lock, unlock, queued mail recovery and missing item refusal")


if __name__ == "__main__":
    main()
