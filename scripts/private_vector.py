#!/usr/bin/env python3
"""Regenerate the synthetic v1 authenticated HPKE vector with PyHPKE 0.6.5.

Run this optional interoperability check outside the application environment.
The three constant input strings are public test fixture data only.
"""

import argparse
import base64
import json

import pyhpke
from cryptography.hazmat.primitives.asymmetric.ed25519 import Ed25519PrivateKey


def compact(value):
    """Encode the exact typed field order used by mairc."""
    return json.dumps(value, ensure_ascii=True, separators=(",", ":")).encode()


def encode(value):
    """Return unpadded URL-safe base64 for a binary wire field."""
    return base64.urlsafe_b64encode(value).rstrip(b"=").decode()


def vector():
    """Create a deterministic Auth-mode single-message fixture and open it independently."""
    suite = pyhpke.CipherSuite.new(pyhpke.KEMId(32), pyhpke.KDFId(1), pyhpke.AEADId(3))
    sender, receiver, ephemeral = [suite.kem.derive_key_pair(bytes([i]) * 32) for i in (1, 2, 3)]
    proof = Ed25519PrivateKey.from_private_bytes(bytes([4]) * 32)
    binding = {"version": 1, "hub": "a1" * 16, "agent": "b2" * 16, "name": "Ember", "generation": 1,
                   "proof": proof.public_key().public_bytes_raw().hex(),
                   "encryption": sender.public_key.to_public_bytes().hex(),
                   "key_version": 1, "issued": 1800000000, "expires": 1807776000}
    card = {"binding": binding, "signature": proof.sign(b"mairc/agent-card/1\0" + compact(binding)).hex()}
    header = {"v": 1, "purpose": "private", "source_hub": binding["hub"], "source": binding["agent"],
                  "source_key": 1, "destination_hub": "c3" * 16, "recipient": "d4" * 16,
                  "recipient_key": 1, "id": "e5" * 16, "created": 1800000000, "expires": 1800000300}
    info = b"mairc/private/1/DHKEM-X25519-HKDF-SHA256/ChaCha20Poly1305"
    text = "independent vector \u2603"
    enc, tx = suite.create_sender_context(receiver.public_key, info, sender.private_key, eks=ephemeral)
    body = tx.seal(text.encode(), compact(header))
    rx = suite.create_recipient_context(enc, receiver.private_key, info, sender.public_key)
    assert rx.open(body, compact(header)).decode() == text
    return {"sender": card, "envelope": {"header": header, "enc": encode(enc), "body": encode(body)}, "text": text}


def conversation():
    """Encode and independently sign a single-use, synthetic attachment challenge."""
    proof = Ed25519PrivateKey.from_private_bytes(bytes([4]) * 32)
    challenge = {
        "hub": "a1" * 16, "agent": "b2" * 16, "public": proof.public_key().public_bytes_raw().hex(),
        "scope": "22" * 32, "session": "33" * 16, "generation": 7,
        "nonce": "44" * 32, "operation": "attach",
    }
    transcript = "\n".join(["mairc/conversation/v1", *map(str, challenge.values())])
    signature = proof.sign(transcript.encode())
    proof.public_key().verify(signature, transcript.encode())
    return {"challenge": challenge, "transcript": transcript, "signature": signature.hex()}


if __name__ == "__main__":
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--conversation", action="store_true")
    print(json.dumps(conversation() if parser.parse_args().conversation else vector(), indent=2))
