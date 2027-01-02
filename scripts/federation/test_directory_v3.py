"""Exercise private directory discovery, scope checks and repair on disposable loopback peers."""

import argparse
import asyncio
import hashlib
import json
import tempfile
from contextlib import AsyncExitStack, asynccontextmanager
from pathlib import Path
from subprocess import PIPE

import test_directory_v2 as v2


_NETWORK = "1a" * 16
_TIMEOUT = 45
_CONTACT = {"type": "onion", "value": "a" * 56 + ".onion:9451"}


async def _invoke(binary, root, profile, command, request, *, refuse=False):
    proc = await asyncio.create_subprocess_exec(
        binary, command, profile, stdin=PIPE, stdout=PIPE, stderr=PIPE,
        cwd=root, env=v2._environment(root),
    )
    try:
        out, err = await asyncio.wait_for(proc.communicate(v2._compact(request) + b"\n"), _TIMEOUT)
        if refuse:
            if not proc.returncode or out or b"invalid directory input" not in err:
                raise AssertionError("unsafe configuration was not refused")
            return None
        if proc.returncode or err:
            raise AssertionError(f"grant command failed with exit {proc.returncode}")
        return json.loads(out)
    finally:
        if proc.returncode is None:
            proc.kill()
            await proc.wait()


class Control:
    """Drive one independent operator command stream with a single outstanding request."""

    def __init__(self, proc):
        """Attach to a newly spawned child."""
        self.proc = proc
        self.serial = 0

    async def exchange(self, body):
        """Exchange one bounded frame and detect unexpected termination."""
        self.proc.stdin.write(v2._compact(body) + b"\n")
        await asyncio.wait_for(self.proc.stdin.drain(), _TIMEOUT)
        raw = await asyncio.wait_for(self.proc.stdout.readline(), _TIMEOUT)
        if not raw or len(raw) > 16384:
            raise AssertionError("missing or oversized directory response")
        return json.loads(raw)

    async def command(self, op, **fields):
        """Require a matching operator command ID."""
        self.serial += 1
        result = await self.exchange({"op": op, "id": self.serial, **fields})
        if result["id"] != self.serial:
            raise AssertionError("mismatched receipt ID")
        return result


@asynccontextmanager
async def start(binary, root, path, config):
    """Wait for the running directory to bind and stop only that child at exit."""
    proc = await asyncio.create_subprocess_exec(
        binary, "directory-v3", path, stdin=PIPE, stdout=PIPE, stderr=PIPE,
        cwd=root, env=v2._environment(root),
    )
    try:
        agent = Control(proc)
        ready = await agent.exchange(config)
        scope = hashlib.sha256(v2._compact([3, config["network"], config["access"]])).hexdigest()
        if ready != {"status": "ready", "peer_id": config["member"]["peer_id"], "scope": scope}:
            raise AssertionError("unexpected v3 directory binding")
        yield agent
        proc.stdin.close()
        if await asyncio.wait_for(proc.wait(), _TIMEOUT) or await proc.stderr.read() or await proc.stdout.read():
            raise AssertionError("unclean directory shutdown")
    finally:
        if proc.returncode is None:
            proc.kill()
            await proc.wait()


async def _routes(node, expected):
    async with asyncio.timeout(_TIMEOUT):
        while True:
            receipt = await node.command("refresh")
            if receipt["status"] != "refreshed":
                raise AssertionError("refresh was rejected")
            if receipt["routes"] >= expected:
                return


async def exercise(binary, root):
    """Use one trusted seed per participant and test recovery without the publisher."""
    rows = await v2.make_roster(binary, root, 11)
    authority, publisher, reader, isolated, final = rows[:5]
    access = {"mode": "private", "authority": authority["peer_id"]}
    scope = hashlib.sha256(v2._compact([3, _NETWORK, access])).hexdigest()
    target = int.from_bytes(hashlib.sha256(
        b"mairc/directory/key/v3\0" + scope.encode() + publisher["peer_id"].encode()
    ).digest(), "big")
    servers = sorted(
        rows[5:], key=lambda row: target ^ int.from_bytes(
            hashlib.sha256(v2._peer_bytes(row["peer_id"])).digest(), "big"
        ),
    )
    grants = {}
    for row in [publisher, reader, final, *servers]:
        issue = {"network": _NETWORK, "peer_id": row["peer_id"], "lifetime_secs": 1800}
        if row in servers:
            issue["address"] = row["address"]
        grants[row["peer_id"]] = await _invoke(
            binary, root, root / authority["hub_id"], "directory-v3-grant", issue,
        )

    def configuration(row, seed):
        return {
            "version": 3, "network": _NETWORK, "access": access,
            "role": "server" if row in servers else "client",
            "member": grants[row["peer_id"]],
            "seeds": [grants[seed["peer_id"]]] if seed else [],
        }

    def launch(row, seed):
        return start(binary, root, root / row["hub_id"], configuration(row, seed))

    invalid = configuration(publisher, servers[0])
    for value in (
        dict(invalid, network="aa" * 16),
        dict(invalid, role="server"),
        dict(invalid, seeds=[dict(invalid["seeds"][0], address="127.0.0.1:1")]),
        dict(invalid, access={"mode": "public"}),
    ):
        await _invoke(binary, root, root / publisher["hub_id"], "directory-v3", value, refuse=True)

    async with AsyncExitStack() as all_nodes:
        initial = await all_nodes.enter_async_context(AsyncExitStack())
        services = []
        for index, row in enumerate(servers[:5]):
            context = await initial.enter_async_context(AsyncExitStack())
            seed = servers[index - 1] if index else None
            service = await context.enter_async_context(launch(row, seed))
            services.append((service, context))
            if index:
                await _routes(service, index)
        for service, _ in services:
            await _routes(service, 4)

        # A different network can reach TCP and prove a Noise identity, but
        # cannot receive contacts, credentials or address referrals.
        stranger = {
            "version": 3, "network": _NETWORK, "access": {"mode": "loopback"},
            "role": "client", "member": {"peer_id": isolated["peer_id"]},
            "seeds": [{"peer_id": servers[0]["peer_id"], "address": servers[0]["address"]}],
        }
        async with start(binary, root, root / isolated["hub_id"], stranger) as outsider:
            reply = await outsider.command("lookup", peer_id=publisher["peer_id"])
            if reply["status"] != "unreachable" or reply["responders"] or "record" in reply:
                raise AssertionError("different network crossed the membership boundary")

        async with launch(publisher, servers[0]) as origin:
            sent = await origin.command("publish", contact=_CONTACT, lifetime_secs=600)
            expected = [row["peer_id"] for row in servers[:5]]
            if sent["status"] != "published" or sent["acked"] != expected or sent["targets"] != expected:
                raise AssertionError("v3 publisher did not reach the five closest servers")

        async with launch(reader, servers[4]) as client:
            found = await client.command("lookup", peer_id=publisher["peer_id"])
            if (found["status"] != "found" or found["copies"] != 5
                    or found["record"]["body"]["contact"] != _CONTACT):
                raise AssertionError("lookup failed with publisher offline")
            status = await client.command("status")
            if status["listening"] or status["records"] or status["routes"] != 5:
                raise AssertionError("lightweight client served or retained other contacts")

        # Lose one of five replicas, then join a more distant replacement.
        # No publisher or reader is running during redistribution.
        await services[0][1].aclose()
        replacement_life = await all_nodes.enter_async_context(AsyncExitStack())
        replacement = await replacement_life.enter_async_context(launch(servers[5], servers[1]))
        await _routes(replacement, 4)
        for _ in range(4):
            for service, _ in services[1:]:
                await service.command("refresh")
            if (await replacement.command("status"))["records"]:
                break
        else:
            raise AssertionError("directory failed to replace a lost replica without its owner")
        await initial.aclose()
        async with launch(final, servers[5]) as verify:
            after = await verify.command("lookup", peer_id=publisher["peer_id"])
            if after["status"] != "found" or after["record"] != found["record"] or after["copies"] != 1:
                raise AssertionError("replacement changed or lost the original signed contact")
        # The closer server renews its grant after restart. Its profile has
        # a replay guard, but its previous live copy did not survive process
        # exit. It must recover the same signed value before the donor leaves.
        returning = servers[0]
        renewed = await _invoke(
            binary, root, root / authority["hub_id"], "directory-v3-grant",
            {"network": _NETWORK, "peer_id": returning["peer_id"],
             "address": returning["address"], "lifetime_secs": 3600},
        )
        if renewed["grant"] == grants[returning["peer_id"]]["grant"]:
            raise AssertionError("renewal did not replace the earlier grant")
        grants[returning["peer_id"]] = renewed
        restored = await all_nodes.enter_async_context(launch(returning, servers[5]))
        await _routes(restored, 1)
        async with asyncio.timeout(_TIMEOUT):
            while not (await restored.command("status"))["records"]:
                await replacement.command("refresh")
        await replacement_life.aclose()
        async with launch(final, returning) as verify:
            rejoined = await verify.command("lookup", peer_id=publisher["peer_id"])
            if (rejoined["status"] != "found" or rejoined["record"] != found["record"]
                    or rejoined["copies"] != 1):
                raise AssertionError("renewed server did not restore the signed value")
        return {"initial_servers": 5, "seeds_per_join": 1, "verified_copies": found["copies"],
                "client_listener": False, "cross_scope_refused": True,
                "replacement_only": after["status"], "renewed_only": rejoined["status"]}


def main():
    """Run the staged network binary entirely inside a temporary profile tree."""
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--binary", required=True, type=Path)
    args = parser.parse_args()
    binary = args.binary.resolve(strict=True)
    with tempfile.TemporaryDirectory(prefix="mairc-directory-v3-") as directory:
        result = asyncio.run(exercise(str(binary), Path(directory).resolve()))
    print(json.dumps(result, sort_keys=True))


if __name__ == "__main__":
    main()
