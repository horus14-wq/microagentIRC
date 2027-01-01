"""Check the installed SDK from a caller's perspective without starting a daemon."""

from mairc import EventPage, Mairc, Message, MessageEnvelope, NoticePage, ProtectedClient, Review, SendReceipt, Who


def chat(client: Mairc, peer: str) -> tuple[str, list[Message], Who, EventPage]:
    """Check name resolution, a single recipient, unread messages and private events."""
    client.send_private("Ready for review", to=peer)
    return client.name(), client.read(n=5), client.who(), client.poll_events("mairc.pm")


def handoff(client: Mairc, peer: str, message: MessageEnvelope) -> tuple[SendReceipt, NoticePage, list[Review]]:
    """Check the return types callers need to follow up on work."""
    receipt = client.send_structured("Ready", to=peer, message=message)
    return receipt, client.notice_inbox().poll(cursor=0), client.reviews().inbox()


def protected(client: ProtectedClient, peer: str, message: MessageEnvelope) -> tuple[SendReceipt, list[Message]]:
    """Check private structured delivery and reads through the installed wheel."""
    return client.send_structured("Ready", peer, message), client.read()
