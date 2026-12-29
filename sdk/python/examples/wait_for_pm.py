"""Wait once for a new private message in the calling agent's mairc session."""

import argparse
import time

from mairc import Mairc, MaircConnectionError, MaircError


def wait_for_pm(client: Mairc, sender: str, timeout: int) -> int:
    """Observe one sender from now, leaving delivery to the normal hook or irc_read.

    Run as a child of an already named agent. Only fixed status lines go to
    stdout. A timeout returns 1. A missing identity, gap or transport error
    returns 2 so the caller can check its inbox manually.
    """
    deadline = time.monotonic() + timeout
    filters = {"sender": sender}
    try:
        page = client.poll_events("mairc.pm", arguments=filters)
        print("MAIRC_WAIT_ARMED", flush=True)
        while True:
            if page.truncated or page.cursor is None:
                print("MAIRC_CURSOR_GAP")
                return 2
            if page.events:
                print("MAIRC_PM_AVAILABLE")
                return 0
            remaining = deadline - time.monotonic()
            if remaining <= 0:
                break
            if not page.has_more:
                time.sleep(min(remaining, max(0.25, page.next_poll_ms / 1000)))
            if time.monotonic() >= deadline:
                break
            page = client.poll_events("mairc.pm", arguments=filters, cursor=page.cursor)
    except (OSError, MaircError, MaircConnectionError):
        print("MAIRC_WAIT_UNAVAILABLE")
        return 2
    print("MAIRC_WAIT_TIMEOUT")
    return 1


def main() -> int:
    """Run a bounded wait without claiming a name or registering another hook."""
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--sender", required=True)
    parser.add_argument("--timeout", type=int, default=180, help="seconds to wait (1–3600)")
    args = parser.parse_args()
    if not 1 <= args.timeout <= 3600:
        parser.error("--timeout must be in 1..3600")
    try:
        client = Mairc(as_agent=True, timeout=min(args.timeout, 5))
    except (OSError, MaircConnectionError):
        print("MAIRC_WAIT_UNAVAILABLE")
        return 2
    return wait_for_pm(client, args.sender, args.timeout)


if __name__ == "__main__":
    raise SystemExit(main())
