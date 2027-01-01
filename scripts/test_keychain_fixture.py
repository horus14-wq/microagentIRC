"""Verify hosted Mac fixture boundaries with no real Keychain calls."""

import ctypes as ffi
import tempfile
from pathlib import Path
from unittest import TestCase
from unittest.mock import patch

from scripts import test_macos_keychain as trial


class KeychainBoundary(TestCase):
    """Exercise the runner guard and failure cleanup without any OS credentials."""

    def test_no_security_api_outside_hosted_runner(self):
        """Deny non-hosted and incorrectly triggered runners before loading frameworks."""
        with (
            patch.dict(trial.os.environ, {}, clear=True),
            patch.object(trial, "_framework") as load,
            self.assertRaises(RuntimeError),
            trial._temporary_user_keychains(Path("/fixture")),
        ):
            self.fail("unexpected access")
        load.assert_not_called()

    def test_child_default_must_match_and_be_unlocked(self):
        """Release the copied handle on success, domain mismatch and lock refusal."""
        with tempfile.TemporaryDirectory() as directory:
            expected = Path(directory) / "primary"
            other = Path(directory) / "other"
            expected.touch()
            other.touch()
            for selected, status, works in [(expected, 1, True), (other, 1, False),
                                            (expected, 0, False)]:
                def invoke(op, *args):
                    if op == "CopyDomainDefault":
                        ffi.cast(args[-1], ffi.POINTER(ffi.c_void_p))[0] = 23
                    if op == "GetStatus":
                        ffi.cast(args[-1], ffi.POINTER(ffi.c_uint32))[0] = status

                released = []
                with (
                    self.subTest(selected=selected.name, status=status),
                    patch.object(trial, "_framework",
                                 return_value=(invoke, lambda ref: released.append(ref.value))),
                    patch.object(trial, "_keychain_path", return_value=selected),
                ):
                    if works:
                        trial._check_default(expected)
                    else:
                        with self.assertRaises((RuntimeError, AssertionError)):
                            trial._check_default(expected)
                    self.assertEqual(released, [23])

    def test_probe_refuses_outside_disposable_directory(self):
        """Keep a different user Keychain out of the child even on a hosted runner."""
        with tempfile.TemporaryDirectory() as directory:
            root = Path(directory)
            other = root / "other"
            other.touch()
            with (
                patch.object(trial, "_hosted", return_value=True),
                patch.object(trial, "_keychain_path", return_value=other),
                patch.object(trial.subprocess, "run") as child,
                self.assertRaisesRegex(RuntimeError, "unexpected disposable"),
            ):
                trial._verify_child(None, None, {"MAIRC_HOME": str(root / "fixture")})
            child.assert_not_called()

    def test_restore_preferences_before_delete(self):
        """Even a failed test inside the lock scope must restore both prior settings."""
        calls = []
        handles = iter([1, 2, 3, 4])

        def invoke(op, *args):
            if op.startswith("Copy") or op == "Create":
                ffi.cast(args[-1], ffi.POINTER(ffi.c_void_p))[0] = next(handles)
            if op in {"SetDomainDefault", "SetDomainSearchList", "Lock", "Unlock", "Delete"}:
                ref = args[1] if op.startswith("Set") else args[0]
                calls.append((op, ref.value))

        def release(ref):
            calls.append(("release", ref.value))

        with (
            patch.object(trial, "_hosted", return_value=True),
            patch.object(trial, "_framework", return_value=(invoke, release)),
            self.assertRaisesRegex(RuntimeError, "interrupted"),
            trial._temporary_user_keychains(Path("/fixture")) as (_, _, _, outage),
            outage,
        ):
            raise RuntimeError("interrupted")
        self.assertEqual(calls, [
            ("Unlock", 3), ("Unlock", 4), ("SetDomainDefault", 3), ("Lock", 3), ("Unlock", 3),
            ("SetDomainDefault", 1), ("SetDomainSearchList", 2),
            ("Delete", 4), ("release", 4), ("Delete", 3), ("release", 3),
            ("release", 2), ("release", 1),
        ])
