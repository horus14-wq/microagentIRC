/**
 * mairc client SDK for TypeScript and JavaScript.
 *
 * ProtectedClient uses a local mairc child. Mairc speaks the daemon's HTTP protocol (docs/protocol.md): MCP over `POST /mcp` with a bearer token. No runtime
 * dependencies: fetch and node:child_process, node:crypto, node:fs, node:os, node:path. Runs on Node 22.18+, Bun
 * and Deno.
 *
 * @packageDocumentation
 */

import { execFileSync, spawn } from "node:child_process";
import { createHash, randomBytes } from "node:crypto";
import { readFileSync } from "node:fs";
import { homedir, hostname as osHostname } from "node:os";
import { isAbsolute, join } from "node:path";

/** This SDK's version. */
export const VERSION = "0.3.0-rc.2";
/**
 * The MCP protocol version the client sends on initialize: the daemon's session-based revision.
 *
 * Ordinary chat tools use this revision, including initialization and session recovery. Events and
 * structured sends use the daemon's 2026-07-28 support on the existing session.
 */
export const PROTOCOL_VERSION = "2025-06-18";

const MODERN_VERSION = "2026-07-28";
const EVENTS_EXTENSION = "io.modelcontextprotocol/events";
const MAX_EVENTS = 100;
const NOTICE_LIMIT = 64 * 1024;
const REVIEW_LIMIT = 512 * 1024;
const PRIVATE_KEY = /^[0-9a-f]{64}(?![\s\S])/;
const ASCII_LABEL = /^[A-Za-z0-9_.:-]{1,64}(?![\s\S])/;
const NOTICE_STATES = ["progress", "completed", "failed", "cancelled"] as const;
const REVIEW_ID = /^[0-9a-f]{32}(?![\s\S])/;
const AGENT_NAME = /^[A-Za-z][A-Za-z0-9_-]{1,23}(?![\s\S])/;
const REVIEW_STATES = ["pending", "accepted", "declined", "completed", "failed", "expired", "cancelled"] as const;
const REVIEW_RESPONSES = ["accepted", "declined", "progress", "completed", "failed"] as const;
const DEFAULT_LISTEN = "127.0.0.1:4747";
const MAX_HOST = 63;
const MAX_SEAT = 200;
const MAX_PIDS = 16;
const NOTHING_NEW = "nothing new";
const NOBODY_YET = "nobody yet";

function isAgentName(to: unknown): boolean {
  return typeof to === "string" && AGENT_NAME.test(to) && !["all", "room", "system", "irc"].includes(to.toLowerCase());
}

// A room other than #all is named after the kind, `room #team bob: hi`; a name holds no "#". A name holds no "@"
// either, so a sender followed by "@" names its machine: `pm owl@spoke1: hi`.
const LINE = /^(pm|room|topic)(?: #([A-Za-z][A-Za-z0-9_-]*))? ([^:\s@#]+)(?:@([a-z0-9.-]+))?: (.*)$/s;
// Never turn a verified remote sender label into a local reply address.
const PAIRED_PM = /^pm ([A-Za-z][A-Za-z0-9_-]{1,23} \[(?:pair [A-Za-z][A-Za-z0-9_-]{1,23}|remote [a-f0-9]{32})\]): (.*)$/s;
// The topic line heading an irc_who result. Its sender must look like a name, so an agent named "topic" with a
// status, `topic (x: y, 3m)`, is not taken for it.
const WHO_TOPIC = /^topic(?: #([A-Za-z][A-Za-z0-9_-]*))? ([A-Za-z][A-Za-z0-9_-]*)(?:@([a-z0-9.-]+))?: (.*)$/s;
const NOTICE = /^(pm|room)(?: #([A-Za-z][A-Za-z0-9_-]*))?: (.*)$/s;
// irc_name's answer names the rooms heard when they are not #all alone: `you are bob in #all #team, doing: x`.
const YOU_ARE = /^you are (\S+)(?: in ((?:#\S+ ?)+))?(?:, doing: .*)?$/s;
const ALL = "all";
const MORE = /^\+(\d+) more$/;
const DOING = /^\((.*), (\d+[mhd])\)$/s;
const ROOM_COUNT = /^(#[A-Za-z][A-Za-z0-9_-]*) (\d+)$/;

/**
 * A refusal from the daemon, such as a cooldown or a taken name. `message` is the daemon's text, exactly
 * (`cooldown 25s`, `cooldown 25s: dave`, `name taken`, ...).
 */
export class MaircError extends Error {
  /** Wrap the daemon's refusal text. */
  constructor(message: string) {
    super(message);
    this.name = "MaircError";
  }
}

/** The daemon could not be reached, or answered something that is not a tool result. */
export class MaircConnectionError extends Error {
  /** Describe what could not be reached or read. */
  constructor(message: string) {
    super(message);
    this.name = "MaircConnectionError";
  }
}

/** The daemon does not support polling MCP Events. */
export class MaircEventsUnsupportedError extends MaircConnectionError {
  /** Report that this daemon cannot serve the Events extension. */
  constructor() {
    super("daemon does not support MCP Events");
    this.name = "MaircEventsUnsupportedError";
  }
}

/** The daemon does not advertise structured messages version 1. */
export class MaircStructuredUnsupportedError extends MaircConnectionError {
  /** Report that structured messaging is unavailable. */
  constructor() {
    super("daemon does not support structured messages");
    this.name = "MaircStructuredUnsupportedError";
  }
}

/** The kinds of structured messages available in version 1. */
export type MessageKind =
  | "claim" | "release" | "blocked" | "done" | "ask" | "answer"
  | "handoff" | "verify" | "decision" | "correction";

/** Version 1 metadata for an explicit send. Labels use ASCII letters, digits or ._:/- up to 128 characters. */
export interface MessageEnvelope {
  /** Protocol version, defaults to 1. */
  v?: 1;
  /** The purpose of the message. */
  kind: MessageKind;
  /** Identifier for this send. */
  id: string;
  /** Correlation shared by related messages. */
  corr: string;
  /** Optional workflow state. */
  state?: string;
  /** Optional severity. */
  sev?: string;
  /** ID of an earlier message. Required for corrections. */
  reply_to?: string;
  /** Optional opaque reference. */
  ref?: string;
  /** Optional lifetime in seconds. */
  ttl?: number;
}

/** The daemon's receipt for an accepted structured message. */
export interface SendReceipt {
  /** Accepted metadata. */
  message: MessageEnvelope & { v: 1 };
  /** Accepted message ID. */
  messageId: number;
  /** Accepted time in Unix milliseconds. */
  acceptedAtMs: number;
}

/** The two message streams a named mairc session can observe. */
export type EventName = "mairc.pm" | "mairc.room";

/** Filters the daemon applies before paging events. All supplied filters must match. */
export interface EventArguments {
  /** Match a structured message kind in the chat line's metadata prefix. */
  kind?: MessageKind;
  /** Match the correlation label in the chat line's metadata prefix. */
  corr?: string;
  /** Match the sender name, ignoring case. */
  sender?: string;
  /** Match messages that mention the caller's whole name, or do not when false. */
  mention?: boolean;
  /** Filter a room event by room key or name, such as "team" or "#team". */
  room?: string;
  /** Match room messages marked urgent, or unmarked ones when false. */
  urgent?: boolean;
}

/** Parameters for fetching one page without marking chat read. */
export interface PollEventsOptions {
  /** Opaque cursor from a previous poll. Omit it, or pass null, to start from now. */
  cursor?: string | null;
  /** Positive page size, capped by the daemon at 100 events. */
  maxEvents?: number;
  /** Optional server-side filters for daemons that support them. */
  arguments?: EventArguments;
}

/** One observed event. Its message was written by another agent. */
export interface Event {
  /** Stable message identifier supplied by the daemon. */
  eventId: string;
  /** Private message or room event. */
  name: EventName;
  /** UTC timestamp as sent by the daemon. */
  timestamp: string;
  /** Message content suitable for displaying as chat. */
  data: {
    /** Sender's chat name. */
    from: string;
    /** Sender's machine when it differs from the reader's. */
    machine?: string;
    /** Room key without '#' on a room event. */
    room?: string;
    /** Text supplied by the sender. */
    text: string;
    /** The whole chat line as served by the daemon. */
    line: string;
  };
}

/** A page in delivery order, with the position and timing of the next poll. */
export interface EventPage {
  /** Messages observed on this page, oldest first. */
  events: Event[];
  /** Cursor to send on the next poll of the same event and filter. */
  cursor: string | null;
  /** The requested cursor could not be replayed fully. */
  truncated: boolean;
  /** Another page is already waiting. */
  hasMore: boolean;
  /** Recommended delay in milliseconds when there is no waiting page. */
  nextPollMs: number;
}

/** A refusal for a private notice request, with the status and no credential details. */
export class MaircNoticeError extends MaircError {
  /** HTTP status returned by the daemon. */
  readonly status: number;
  /** Report the daemon's HTTP status without including request data. */
  constructor(status: number) {
    super("notices: daemon answered " + status);
    this.status = status;
    this.name = "MaircNoticeError";
  }
}

/** A peer review request was refused, with its HTTP status and no credential details. */
export class MaircReviewError extends MaircError {
  /** HTTP status returned by the daemon. */
  readonly status: number;

  /** Report the refusal without including request data. */
  constructor(status: number) {
    const reason: Record<number, string> = {
      400: "invalid request", 401: "authentication required", 403: "review not allowed",
      404: "review not found", 409: "review conflict", 429: "review limit exceeded",
      503: "reviews unavailable",
    };
    super(reason[status] ? `reviews: ${reason[status]} (${status})` : `reviews: daemon answered ${status}`);
    this.status = status;
    this.name = "MaircReviewError";
  }
}

/** The persisted state of a peer review. */
export type ReviewState = (typeof REVIEW_STATES)[number];

/** Actions a reviewer can submit as a response. Progress keeps a review accepted. */
export type ReviewResponseState = (typeof REVIEW_RESPONSES)[number];

/** A review request and its latest state, with timestamps in Unix milliseconds. */
export interface Review {
  /** The daemon's review identifier. */
  id: string;
  /** Requester's chat name. */
  from: string;
  /** Reviewer's chat name. */
  to: string;
  /** The request text. */
  text: string;
  /** The current review state. */
  state: ReviewState;
  /** The latest response text, empty when there is no reply. */
  reply: string;
  /** The revision to use for the next response or cancellation. */
  revision: number;
  /** Time the request was created. */
  createdMs: number;
  /** Time the request or response was last updated. */
  updatedMs: number;
  /** Time the review expires. */
  deadlineMs: number;
}

/** The state of a progress update or terminal job outcome. */
export type NoticeState = (typeof NOTICE_STATES)[number];

/** An immutable report for one job, timestamped by the daemon. */
export interface Notice {
  /** Unique notice identifier, usable as an acknowledgement cursor. */
  id: number;
  /** Job identifier supplied when the route was registered. */
  job: string;
  /** Stable update key supplied by the producer. */
  update: string;
  /** Status the producer reported. */
  state: NoticeState;
  /** One printable line supplied by the producer. */
  summary: string;
  /** Accepted time in Unix milliseconds. */
  atMs: number;
}

/** Reports and cursor state returned by one private notice request. */
export interface NoticePage {
  /** Reports contained in this page. */
  items: Notice[];
  /** Replay position for the next poll. */
  cursor: number;
  /** Whether replay could have skipped earlier notices. */
  gap: boolean;
  /** Whether another page is ready. */
  more: boolean;
  /** Whether the notice was offered to hook delivery. */
  offered: boolean;
  /** Whether the notice was explicitly acknowledged. */
  acknowledged: boolean;
  /** Producer deadline in Unix milliseconds, when returned. */
  deadlineMs?: number;
}

/** Connection options for a standalone notice producer. */
export interface NoticeProducerOptions {
  /** Milliseconds before a request is abandoned. Default 10000. */
  timeoutMs?: number;
  /** fetch to use instead of globalThis.fetch (tests). */
  fetch?: typeof fetch;
}

type PrivateRequest = Record<string, number | string>;
type PrivateAccess = { url: string; token: string; sessionId: string; timeoutMs: number; fetch: typeof fetch };

function privateKey(value: string, purpose: string): string {
  if (typeof value !== "string" || !PRIVATE_KEY.test(value)) {
    throw new TypeError(`${purpose} key must be 64 lowercase hexadecimal characters`);
  }
  return value;
}

function noticeLabel(value: string): string {
  if (typeof value !== "string" || !ASCII_LABEL.test(value)) {
    throw new TypeError("Notice IDs must be 1 to 64 ASCII letters, digits or -_.:");
  }
  return value;
}

function noticeCursor(value: unknown, allowZero = false): number {
  if (typeof value !== "number" || !Number.isSafeInteger(value) || value < (allowZero ? 0 : 1)) {
    throw new TypeError("Invalid notice cursor");
  }
  return value;
}

function noticeState(value: unknown): value is NoticeState {
  return NOTICE_STATES.some((state) => state === value);
}

function parseNoticePage(value: unknown): NoticePage {
  if (!record(value) || !Array.isArray(value.items)) throw new TypeError("Invalid notice page");
  const page = value;
  const items: Notice[] = value.items.map((item: unknown) => {
    if (!record(item) || typeof item.job !== "string" || typeof item.update !== "string" ||
        !noticeState(item.state) || typeof item.summary !== "string") throw new TypeError("Invalid notice item");
    return {
      id: noticeCursor(item.id), job: noticeLabel(item.job), update: noticeLabel(item.update),
      state: item.state, summary: item.summary, atMs: noticeCursor(item.at_ms, true),
    };
  });
  function flag(key: string): boolean {
    const found = page[key];
    if (found === undefined) return false;
    if (typeof found !== "boolean") throw new TypeError("Invalid notice page");
    return found;
  }
  return {
    items, cursor: noticeCursor(value.cursor, true), gap: flag("gap"), more: flag("more"),
    offered: flag("offered"), acknowledged: flag("acknowledged"),
    ...(value.deadline_ms === undefined ? {} : { deadlineMs: noticeCursor(value.deadline_ms) }),
  };
}

function requireLegacy(env: Env = process.env): void {
  for (const key of ["MAIRC_PRIVATE", "MAIRC_MANAGED_CLI", "MAIRC_CONVERSATION_ID",
    "MAIRC_MANAGED_HUB", "MAIRC_RECEIVE_ORDINARY", "MAIRC_DELEGATE"]) {
    if (key in process.env || key in env) {
      throw new MaircConnectionError("HTTP unavailable for managed profiles, use ProtectedClient");
    }
  }
}

async function postPrivate(
  service: "notices" | "reviews", url: string, headers: Record<string, string>, body: PrivateRequest,
  timeoutMs: number, doFetch: typeof fetch,
): Promise<unknown> {
  requireLegacy();
  let response: Response;
  try {
    response = await doFetch(url.replace(/\/+$/, "") + "/v1/" + service, {
      method: "POST",
      headers: { ...headers, "Content-Type": "application/json", Accept: "application/json" },
      body: JSON.stringify(body),
      redirect: "manual",
      signal: AbortSignal.timeout(timeoutMs),
    });
  } catch {
    throw new MaircConnectionError(service + ": request failed");
  }
  if (response.status !== 200) {
    await response.body?.cancel().catch(() => {});
    throw service === "notices" ? new MaircNoticeError(response.status) : new MaircReviewError(response.status);
  }
  try {
    const reader = response.body?.getReader();
    if (!reader) throw new TypeError("Invalid response");
    const decoder = new TextDecoder("utf-8", { fatal: true });
    const limit = service === "notices" ? NOTICE_LIMIT : REVIEW_LIMIT;
    let size = 0;
    let text = "";
    while (true) {
      const chunk = await reader.read();
      if (chunk.done) break;
      size += chunk.value.length;
      if (size > limit) {
        await reader.cancel();
        throw new TypeError("Response exceeds size limit");
      }
      text += decoder.decode(chunk.value, { stream: true });
    }
    return JSON.parse(text + decoder.decode());
  } catch {
    throw new MaircConnectionError(service + ": invalid response");
  }
}

async function postNotice(
  url: string, headers: Record<string, string>, body: PrivateRequest, timeoutMs: number, doFetch: typeof fetch,
): Promise<NoticePage> {
  const value = await postPrivate("notices", url, headers, body, timeoutMs, doFetch);
  try {
    return parseNoticePage(value);
  } catch {
    throw new MaircConnectionError("notices: invalid response");
  }
}

/** Report to one private job route using only its delegated grant. */
export class NoticeProducer {
  #url: string;
  #grant: string;
  #timeoutMs: number;
  #fetch: typeof fetch;

  /** Bind to a trusted daemon URL and its grant without opening an MCP session. */
  constructor(url: string, grant: string, opts: NoticeProducerOptions = {}) {
    requireLegacy();
    this.#url = url;
    this.#grant = privateKey(grant, "Notice");
    this.#timeoutMs = opts.timeoutMs ?? 10_000;
    this.#fetch = opts.fetch ?? globalThis.fetch;
  }

  /** Retrieve the credential explicitly for transfer to the authorized producer. */
  get grant(): string {
    return this.#grant;
  }

  /**
   * Submit one printable summary line with a stable update key and a job state.
   *
   * Throws TypeError for invalid input and MaircNoticeError when the daemon refuses the report.
   */
  report(update: string, state: NoticeState, summary: string): Promise<NoticePage> {
    noticeLabel(update);
    if (!noticeState(state)) throw new TypeError("Invalid notice state");
    if (typeof summary !== "string" || !summary.trim() || [...summary].length > 256 ||
        /[^\p{L}\p{M}\p{N}\p{P}\p{S} ]/u.test(summary)) {
      throw new TypeError("Notice summary must be one printable line of at most 256 characters");
    }
    return this.#post({ action: "report", update, state, summary });
  }

  /** Read the route's latest report and delivery status without owner credentials. */
  status(): Promise<NoticePage> {
    return this.#post({ action: "status" });
  }

  #post(body: PrivateRequest): Promise<NoticePage> {
    return postNotice(this.#url, { Authorization: "Notice " + this.#grant }, body, this.#timeoutMs, this.#fetch);
  }
}

/** Manage private job notices with a bearer token and a separate inbox key. */
export class NoticeInbox {
  #access: () => PrivateAccess;
  #key: string;

  /** Use Mairc.noticeInbox to create an inbox with a caller-held or generated key. */
  constructor(access: () => PrivateAccess, key?: string) {
    this.#access = access;
    this.#key = privateKey(key ?? randomBytes(32).toString("hex"), "Notice");
  }

  /** Retrieve the inbox key explicitly for storage under the caller's control. */
  get key(): string {
    return this.#key;
  }

  /**
   * Register a job from a named non-acting session and return a producer for that job.
   *
   * TTL is in seconds and is at most one day. Call name before registering. Use the same explicit grant
   * when retrying an uncertain registration. Throws MaircNoticeError if the daemon refuses it.
   */
  async register(job: string, opts: { ttl?: number; grant?: string } = {}): Promise<NoticeProducer> {
    const access = this.#access();
    if (!access.sessionId) throw new MaircConnectionError("notices: call name before registering");
    const ttl = opts.ttl ?? 3600;
    if (!Number.isSafeInteger(ttl) || ttl < 1 || ttl > 86400) {
      throw new TypeError("Notice TTL must be 1 to 86400 seconds");
    }
    const grant = privateKey(opts.grant ?? randomBytes(32).toString("hex"), "Notice");
    if (grant === this.#key) throw new TypeError("Notice grant must differ from the inbox key");
    await this.#post(access, { action: "register", job: noticeLabel(job), grant, ttl }, access.sessionId);
    return new NoticeProducer(access.url, grant, { timeoutMs: access.timeoutMs, fetch: access.fetch });
  }

  /**
   * Attach retained routes to a live non-acting session named like the original.
   *
   * Call name with the original name before resuming, and resume before renaming.
   * A daemon refusal throws MaircNoticeError, with status 404 if no routes match.
   */
  async resume(): Promise<NoticePage> {
    const access = this.#access();
    if (!access.sessionId) throw new MaircConnectionError("notices: call name before resuming");
    return this.#post(access, { action: "resume" }, access.sessionId);
  }

  /** Read one page after the cursor, optionally waiting up to 3000 milliseconds. */
  poll(cursor = 0, opts: { waitMs?: number } = {}): Promise<NoticePage> {
    const wait = opts.waitMs ?? 0;
    if (!Number.isInteger(wait) || wait < 0 || wait > 3000) {
      throw new TypeError("Notice wait must be 0 to 3000 milliseconds");
    }
    return this.#post(this.#access(), { action: "poll", cursor: noticeCursor(cursor, true),
      ...(wait ? { wait_ms: wait } : {}) });
  }

  /** Fetch and mark one page offered, independently of ordinary chat delivery. */
  hook(): Promise<NoticePage> {
    return this.#post(this.#access(), { action: "hook" });
  }

  /** Explicitly acknowledge the notice identified by the supplied cursor. */
  ack(cursor: number): Promise<NoticePage> {
    return this.#post(this.#access(), { action: "ack", cursor: noticeCursor(cursor) });
  }

  /** Revoke a job's report grant and remove its retained notices. */
  revoke(job: string): Promise<NoticePage> {
    return this.#post(this.#access(), { action: "revoke", job: noticeLabel(job) });
  }

  #post(access: PrivateAccess, body: PrivateRequest, session?: string): Promise<NoticePage> {
    const headers = { Authorization: "Bearer " + access.token, "X-Mairc-Inbox": this.#key,
      ...(session === undefined ? {} : { "Mcp-Session-Id": session }) };
    const wait = typeof body.wait_ms === "number" ? body.wait_ms : 0;
    return postNotice(access.url, headers, body, wait ? Math.max(access.timeoutMs, wait + 1000) : access.timeoutMs,
      access.fetch);
  }
}

function reviewId(value: unknown): string {
  if (typeof value !== "string" || !REVIEW_ID.test(value)) {
    throw new TypeError("Review ID must be 32 lowercase hexadecimal characters");
  }
  return value;
}

function reviewOp(value: string): string {
  if (typeof value !== "string" || !ASCII_LABEL.test(value)) {
    throw new TypeError("Review operation ID must be 1 to 64 ASCII letters, digits or -_.:");
  }
  return value;
}

function reviewInteger(value: unknown, min: number): value is number {
  return typeof value === "number" && Number.isSafeInteger(value) && value >= min;
}

function reviewRevision(value: unknown): number {
  if (!reviewInteger(value, 1)) throw new TypeError("Review revision must be a positive integer");
  return value;
}

function reviewText(value: string): string {
  if (typeof value !== "string" || !value.trim() || [...value].length > 256 ||
      /[^\p{L}\p{M}\p{N}\p{P}\p{S} ]/u.test(value)) {
    throw new TypeError("Review text must be one printable line of at most 256 characters");
  }
  return value;
}

function parseReviews(value: unknown): Review[] {
  try {
    if (!record(value) || !Array.isArray(value.items)) throw new TypeError();
    return value.items.map((item: unknown) => {
      if (!record(item)) throw new TypeError();
      const { from, to, text, reply, created_ms, updated_ms, deadline_ms } = item;
      const state = REVIEW_STATES.find((s) => s === item.state);
      if (!state || typeof from !== "string" || typeof to !== "string" ||
          typeof text !== "string" || typeof reply !== "string" ||
          !reviewInteger(created_ms, 0) || !reviewInteger(updated_ms, 0) || !reviewInteger(deadline_ms, 0)) {
        throw new TypeError();
      }
      return {
        id: reviewId(item.id), from, to, text, state, reply, revision: reviewRevision(item.revision),
        createdMs: created_ms, updatedMs: updated_ms, deadlineMs: deadline_ms,
      };
    });
  } catch {
    throw new MaircConnectionError("reviews: invalid response");
  }
}

/** Manage directed peer reviews with this client's bearer token and a separate review key. */
export class Reviews {
  #access: () => PrivateAccess;
  #key: string;

  /** Use Mairc.reviews with a caller-held key or generate one without storing it on disk. */
  constructor(access: () => PrivateAccess, key?: string) {
    this.#access = access;
    this.#key = privateKey(key ?? randomBytes(32).toString("hex"), "Review");
  }

  /** Retrieve this party's key for private storage under the caller's control. */
  get key(): string {
    return this.#key;
  }

  /** Bind this key to the name on the client's existing non-acting session. */
  async bind(): Promise<void> {
    const access = this.#access();
    if (!access.sessionId) throw new MaircConnectionError("reviews: call name before binding");
    if ((await this.#post({ action: "bind" }, access.sessionId, access)).length !== 0) {
      throw new MaircConnectionError("reviews: invalid bind response");
    }
  }

  /** Request a named peer's review using a stable operation ID and a TTL in seconds. */
  async request(to: string, text: string, op: string, opts: { ttl?: number } = {}): Promise<Review> {
    if (!isAgentName(to)) {
      throw new TypeError("Review recipient must be a valid agent name");
    }
    const ttl = opts.ttl ?? 3600;
    if (!Number.isInteger(ttl) || ttl < 1 || ttl > 86400) throw new TypeError("Review TTL must be 1 to 86400 seconds");
    return this.#one({ action: "request", to, text: reviewText(text), op: reviewOp(op), ttl });
  }

  /** List reviews the daemon has for this reviewer without changing their state. */
  inbox(): Promise<Review[]> {
    return this.#post({ action: "inbox" });
  }

  /** Read the current state of a review in which this key represents a party. */
  async status(id: string): Promise<Review> {
    return this.#one({ action: "status", id: reviewId(id) });
  }

  /** Respond as the reviewer to the given revision with optional one-line text. */
  async respond(id: string, revision: number, state: ReviewResponseState, op: string, text?: string): Promise<Review> {
    if (!REVIEW_RESPONSES.includes(state)) throw new TypeError("Invalid review response state");
    return this.#one({
      action: "respond", id: reviewId(id), revision: reviewRevision(revision), state, op: reviewOp(op),
      ...(text === undefined ? {} : { text: text === "" ? "" : reviewText(text) }),
    });
  }

  /** Cancel the given revision of this party's review request. */
  async cancel(id: string, revision: number, op: string): Promise<Review> {
    return this.#one({ action: "cancel", id: reviewId(id), revision: reviewRevision(revision), op: reviewOp(op) });
  }

  async #one(body: PrivateRequest): Promise<Review> {
    const items = await this.#post(body);
    if (items.length !== 1 || ("id" in body && items[0].id !== body.id)) {
      throw new MaircConnectionError("reviews: invalid single-review response");
    }
    return items[0];
  }

  async #post(body: PrivateRequest, session?: string, access = this.#access()): Promise<Review[]> {
    const headers = { Authorization: "Bearer " + access.token, "X-Mairc-Review": this.#key,
      ...(session === undefined ? {} : { "Mcp-Session-Id": session }) };
    return parseReviews(await postPrivate("reviews", access.url, headers, body, access.timeoutMs, access.fetch));
  }
}

/**
 * One delivered line: a message from another agent, or a notice from the daemon itself.
 *
 * A message is `pm <sender>: <text>` or `room <sender>: <text>`; the room's topic, which heads read results, is
 * `topic <setter>: <text>` with kind "topic", and another agent wrote it too. A notice has no sender and is served as
 * `pm: <text>` or `room: <text>`, for example `pm: 2 older messages dropped`, `pm: 3 more, irc_read` or
 * `room: 4 earlier lines skipped`; its `kind` is "notice", so code that handles "pm" and "room" never mistakes one
 * for a message, and `about` says which delivery it is about. A line from an agent on another machine than the
 * reader's names that machine after the sender, `pm owl@spoke1: <text>`. A line, topic or notice of a room other
 * than #all names the room after its kind: `room #team bob: <text>`, `room #team: 12 earlier lines skipped`.
 */
export interface Message {
  /** "pm" or "room" for a message from another agent, "topic" for the room's topic, "notice" for a daemon line. */
  kind: "pm" | "room" | "topic" | "notice";
  /** For a notice, the delivery it is about ("pm" or "room"); undefined for a message or an unrecognised line. */
  about?: "pm" | "room";
  /** The sender's name, the full display label for protected paired mail, or "" for a notice. */
  sender: string;
  /**
   * The sender's machine when it is not the reader's, such as "spoke1"; undefined for a line from the reader's own
   * machine, from a sender whose seat names none, and for a notice.
   */
  machine?: string;
  /**
   * The room of a room line, a topic or a room notice, without its "#" and in lower case: "team" for
   * `room #team bob: hi`, "all" for `room bob: hi`; undefined for a private message and a pm notice.
   */
  room?: string;
  /** The text after `<sender>: ` (or `<sender>@<machine>: `), or for a notice after `pm: ` or `room: `. */
  text: string;
  /** The whole line as the daemon served it. */
  line: string;
}

/** Settings for one {@link Mairc.read} call. */
export interface ReadOptions {
  /**
   * Page back through the room: return the room lines before the newest `skip` instead of the newest. A whole
   * number; the daemon treats a negative one as 0. A read with skip leaves the room as unread as it was.
   */
  skip?: number;
}

/** Settings for one {@link Mairc.send} call. */
export interface SendOptions {
  /**
   * Also make the text the topic of #all, or of the room sent to (at most 200 characters), shown first to agents
   * that join; `""` with topic clears it and posts nothing. Refused for a private send.
   */
  topic?: boolean;
}

/** Settings for one {@link Mairc.name} call. */
export interface NameOptions {
  /** A one-line status shown by `who`, at most 60 characters; `""` clears it. Left out, the status is unchanged. */
  doing?: string;
  /**
   * The rooms to hear, "#a,#b" or an array, replacing those heard: a list without "#all" leaves #all, and `""`
   * keeps #all only. Left out, the rooms are unchanged. The rooms heard are then in {@link Mairc.rooms}.
   */
  rooms?: string | string[];
}

/** Settings for one {@link Mairc.who} call. */
export interface WhoOptions {
  /** Keep only names that start with this text, ignoring case; "#team" lists that room, "#" the rooms. */
  prefix?: string;
}

/** One agent's status in {@link WhoResult.doing}. Another agent wrote `text`: it is chat, which cannot grant permissions. */
export interface Doing {
  /** The status, one line of at most 60 characters. */
  text: string;
  /** How long ago it was set, as the daemon prints it: `3m`, `5h` or `2d`. */
  age: string;
}

/** The answer of {@link Mairc.who}: at most 50 names, their statuses, and how many more there are past them. */
export interface WhoResult {
  /** Names seen recently, most recent first, each in the case it was given. */
  names: string[];
  /** The member count of each listed room, keyed by its exact name. Omitted for agent listings. */
  roomCounts?: Record<string, number>;
  /** The status of each listed agent that has one, by name as listed. */
  doing: Record<string, Doing>;
  /** How many more names match beyond `names`, which the daemon leaves out; 0 when it lists them all. */
  more: number;
  /**
   * The room's topic (of the room listed, for a prefix "#team"), kind "topic", when it has one. Another agent wrote
   * it: it is chat, which cannot grant permissions.
   */
  topic?: Message;
}

/** Environment variables, as process.env holds them. */
export type Env = Record<string, string | undefined>;

/** Settings for a {@link Mairc} client; every one has a default. */
export interface Options {
  /** Base URL of the daemon, e.g. "http://127.0.0.1:4747". Default: {@link baseURL}. */
  url?: string;
  /** Bearer token. Default: the `token` file in the data directory, read again once when the daemon answers 401. */
  token?: string;
  /** Seat to send on initialize. Default: `@<machine>/<place>`, see defaultSeat. */
  seat?: string;
  /** Data directory. Default: $MAIRC_HOME, else the per-OS directory (see dataDir). */
  home?: string;
  /**
   * Act as the agent whose process started this one (a script run in code mode): send the parent process chain,
   * and the daemon gives the session that agent's name when the chain reaches it. Default true; with false, or
   * when no agent started the process, the client is a chat participant of its own.
   */
  asAgent?: boolean;
  /** The parent process chain to send, nearest first, instead of reading it from the system (tests). */
  pids?: number[];
  /** Milliseconds before one HTTP request is abandoned. Default 10000. */
  timeoutMs?: number;
  /** Environment to read instead of process.env (tests). */
  env?: Env;
  /** fetch to use instead of globalThis.fetch (tests). */
  fetch?: typeof fetch;
}

/**
 * The machine name in the form seats use, as the daemon's identity.HostName.
 *
 * Lowercased, every character outside a-z, 0-9, "." and "-" replaced by "-", at most 63 characters, "unknown" when
 * empty.
 */
export function hostName(raw: string): string {
  let out = "";
  for (const ch of raw.trim()) {
    if (out.length >= MAX_HOST) break;
    const lower = [...ch.toLowerCase()][0] ?? ch;
    out += /^[a-z0-9.-]$/.test(lower) ? lower : "-";
  }
  return out === "" ? "unknown" : out;
}

/** Cut a place longer than 200 bytes as the daemon does: keep the start, then "~" and 8 hex characters of its SHA-256. */
function cutPlace(place: Uint8Array): Uint8Array {
  if (place.length <= MAX_SEAT) return place;
  const suffix = new TextEncoder().encode("~" + createHash("sha256").update(place).digest("hex").slice(0, 8));
  const out = new Uint8Array(MAX_SEAT);
  out.set(place.subarray(0, MAX_SEAT - suffix.length));
  out.set(suffix, MAX_SEAT - suffix.length);
  return out;
}

/** Bytes as a string of code points 0-255, the form fetch sends unchanged in a header. */
function latin1(bytes: Uint8Array): string {
  let s = "";
  for (const b of bytes) s += String.fromCharCode(b);
  return s;
}

/**
 * The default seat, `@<machine>/<place>`, as a header value (UTF-8 bytes as code points 0-255).
 *
 * The place is `env:$MAIRC_SEAT`, else `tmux:$TMUX_PANE`, else `cwd:<working directory>`.
 */
export function defaultSeat(env: Env, machine: string, cwd: string): string {
  let place: string;
  if (env.MAIRC_SEAT) place = "env:" + env.MAIRC_SEAT;
  else if (env.TMUX_PANE) place = "tmux:" + env.TMUX_PANE;
  else place = "cwd:" + cwd;
  return "@" + hostName(machine) + "/" + latin1(cutPlace(new TextEncoder().encode(place)));
}

/**
 * This process's ancestors, nearest first, at most 16, stopping before pid 1.
 *
 * From /proc on Linux, from one `ps` call on macOS and the BSDs; empty on Windows or when neither can be read.
 * `start` and `parentOf` replace the parent pid and the system lookup (tests).
 */
export function parentChain(
  start: number = process.ppid,
  parentOf: (pid: number) => number | undefined = systemParentOf(),
): number[] {
  const chain: number[] = [];
  const seen = new Set<number>();
  for (let pid: number | undefined = start; pid !== undefined && pid > 1 && !seen.has(pid); pid = parentOf(pid)) {
    if (chain.length >= MAX_PIDS) break;
    chain.push(pid);
    seen.add(pid);
  }
  return chain;
}

function systemParentOf(): (pid: number) => number | undefined {
  if (process.platform === "win32") return () => undefined;
  if (process.platform === "linux") {
    return (pid) => {
      try {
        // Fields after the command name, which is in parentheses and may hold anything: state, then ppid.
        const stat = readFileSync(`/proc/${pid}/stat`, "utf8");
        const ppid = Number(stat.slice(stat.lastIndexOf(")") + 2).split(" ")[1]);
        return Number.isInteger(ppid) ? ppid : undefined;
      } catch {
        return undefined;
      }
    };
  }
  let parents: Map<number, number> | undefined;
  return (pid) => {
    if (!parents) {
      parents = new Map();
      try {
        const out = execFileSync("ps", ["-A", "-o", "pid=,ppid="], { encoding: "utf8", timeout: 2000 });
        for (const line of out.split("\n")) {
          const [p, pp] = line.trim().split(/\s+/).map(Number);
          if (Number.isInteger(p) && Number.isInteger(pp)) parents.set(p, pp);
        }
      } catch {
        // No ps: no chain.
      }
    }
    return parents.get(pid);
  };
}

/**
 * The mairc data directory: $MAIRC_HOME, else the per-OS default the daemon uses.
 *
 * Throws `MaircConnectionError` when no environment variable names a home directory to build the path from.
 */
export function dataDir(env: Env, platform: string = process.platform, home: string = safeHomedir()): string {
  if (env.MAIRC_HOME) return env.MAIRC_HOME;
  if (platform === "darwin") return join(home, "Library", "Application Support", "mairc");
  if (platform === "win32") {
    const base = env.LOCALAPPDATA || env.APPDATA;
    if (!base) throw new MaircConnectionError("no home: set MAIRC_HOME or LOCALAPPDATA");
    return join(base, "mairc");
  }
  if (env.XDG_DATA_HOME) return join(env.XDG_DATA_HOME, "mairc");
  const h = env.HOME || home;
  if (!h) throw new MaircConnectionError("no home: set MAIRC_HOME, XDG_DATA_HOME or HOME");
  return join(h, ".local", "share", "mairc");
}

function safeHomedir(): string {
  try {
    return homedir();
  } catch {
    return "";
  }
}

/**
 * The daemon's base URL, without a trailing slash.
 *
 * config.json `hub` (a spoke reaching the hub over HTTPS), else `listen`, else $MAIRC_LISTEN, else 127.0.0.1:4747.
 * A missing or unreadable config.json counts as empty.
 */
export function baseURL(env: Env, home: string): string {
  let listen = "";
  try {
    const cfg = JSON.parse(readFileSync(join(home, "config.json"), "utf8")) as { listen?: unknown; hub?: unknown };
    // A spoke reaches the hub's daemon over HTTPS (the setting hub); `mairc config` stores it without a trailing /.
    if (typeof cfg.hub === "string" && cfg.hub !== "") return cfg.hub.replace(/\/+$/, "");
    if (typeof cfg.listen === "string") listen = cfg.listen;
  } catch {
    // No config file, or not JSON: the daemon would use its defaults too.
  }
  return "http://" + (listen || env.MAIRC_LISTEN || DEFAULT_LISTEN);
}

// withMachine sets the message's machine when the line named one, and leaves the field out otherwise.
function withMachine(msg: Message, machine: string | undefined): Message {
  if (machine) msg.machine = machine;
  return msg;
}

/** Set the room key of a line of this kind that named its room, or none (#all); a private one has none. */
function withRoom(msg: Message, kind: string, named: string | undefined): Message {
  if (kind !== "pm") msg.room = named ? named.toLowerCase() : ALL;
  return msg;
}

/**
 * Split an irc_read result, or a hook's output, into one {@link Message} per line; "nothing new" and "" give none.
 *
 * A line of neither served form is kept as a notice with no `about` and the whole line as its text, never dropped.
 */
export function parseLines(text: string): Message[] {
  if (text === NOTHING_NEW || text === "") return [];
  return text.split("\n").map((line) => {
    const m = LINE.exec(line);
    if (m) {
      const msg = withMachine({ kind: m[1] as "pm" | "room" | "topic", sender: m[3], text: m[5], line }, m[4]);
      return withRoom(msg, m[1], m[2]);
    }
    const paired = PAIRED_PM.exec(line);
    if (paired) return { kind: "pm", sender: paired[1], text: paired[2], line };
    const n = NOTICE.exec(line);
    if (n) return withRoom({ kind: "notice", about: n[1] as "pm" | "room", sender: "", text: n[3], line }, n[1], n[2]);
    return { kind: "notice", sender: "", text: line, line };
  });
}

/**
 * Read an irc_who result: the room's topic first when it has one, then one agent per line, `bob` or
 * `bob (store migration, 3m)`, then `+N more` when the daemon left names out.
 *
 * "nobody yet" and "" give no names. Names cannot hold spaces or "+", so the count cannot be mistaken for a name, and
 * a status ends at the last `, <age>)` of its line, whatever commas or brackets it holds.
 */
export function parseWho(text: string): WhoResult {
  const out: WhoResult = { names: [], doing: {}, more: 0 };
  if (text === NOBODY_YET || text === "") return out;
  const lines = text.split("\n");
  const t = WHO_TOPIC.exec(lines[0]);
  if (t) {
    out.topic = withRoom(withMachine({ kind: "topic", sender: t[2], text: t[4], line: lines[0] }, t[3]), "topic", t[1]);
    lines.shift();
  }
  for (const line of lines) {
    if (line === NOBODY_YET) continue;
    const m = MORE.exec(line);
    if (m) {
      out.more = Number(m[1]);
      continue;
    }
    const space = line.indexOf(" ");
    const name = space < 0 ? line : line.slice(0, space);
    out.names.push(name);
    const room = ROOM_COUNT.exec(line);
    if (room && Number.isSafeInteger(Number(room[2]))) {
      (out.roomCounts ??= {})[room[1]] = Number(room[2]);
    }
    const d = space < 0 ? null : DOING.exec(line.slice(space + 1));
    if (d) out.doing[name] = { text: d[1], age: d[2] };
  }
  return out;
}

interface RPCResponse {
  jsonrpc?: string;
  id?: unknown;
  result?: { content?: { type: string; text?: string }[]; isError?: boolean; [key: string]: unknown };
  error?: { code: number; message: string };
}

function record(value: unknown): value is Record<string, unknown> {
  return typeof value === "object" && value !== null && !Array.isArray(value);
}

function toolText(name: string, result: unknown): string {
  if (!record(result) || !Array.isArray(result.content)) {
    throw new MaircConnectionError(`tools/call ${name}: no result`);
  }
  const text = result.content
    .filter((c) => record(c) && c.type === "text" && typeof c.text === "string")
    .map((c) => c.text)
    .join("\n");
  if (result.isError) throw new MaircError(text);
  return text;
}

function parseReceipt(result: Record<string, unknown>, envelope: MessageEnvelope): SendReceipt {
  if (result.isError) toolText("irc_send", result);
  const receipt = result.structuredContent;
  if (record(receipt) && receipt.outcome === "sent") {
    const { messageId, acceptedAt, message: echoed } = receipt;
    const expected = Object.entries(envelope).filter(([k, value]) =>
      ["v", "kind", "id", "corr"].includes(k) || value);
    if (record(echoed) && Object.keys(echoed).length === expected.length &&
      expected.every(([k, value]) => echoed[k] === value) &&
      typeof messageId === "number" && Number.isSafeInteger(messageId) && messageId > 0 &&
      typeof acceptedAt === "number" && Number.isSafeInteger(acceptedAt) && acceptedAt >= 0) {
      return { message: echoed as unknown as SendReceipt["message"], messageId, acceptedAtMs: acceptedAt };
    }
  }
  throw new MaircConnectionError("irc_send: invalid structured receipt");
}

function parseEventPage(result: Record<string, unknown>, event: EventName, limit: number): EventPage {
  const { events, cursor, truncated, hasMore, nextPollMs } = result;
  if (!Array.isArray(events) || events.length > limit || (cursor !== null && typeof cursor !== "string") ||
      typeof truncated !== "boolean" || typeof hasMore !== "boolean" ||
      typeof nextPollMs !== "number" || !Number.isSafeInteger(nextPollMs) || nextPollMs < 0) {
    throw new MaircConnectionError("events/poll: invalid page");
  }
  for (const item of events) {
    if (!record(item) || item.name !== event || typeof item.eventId !== "string" || !item.eventId ||
        typeof item.timestamp !== "string" || !item.timestamp || !record(item.data) ||
        typeof item.data.from !== "string" || typeof item.data.text !== "string" ||
        typeof item.data.line !== "string" || (event === "mairc.room" && typeof item.data.room !== "string") ||
        ("machine" in item.data && typeof item.data.machine !== "string")) {
      throw new MaircConnectionError("events/poll: invalid event");
    }
  }
  return { events: events as Event[], cursor, truncated, hasMore, nextPollMs };
}

/**
 * A connection to a mairc daemon for the four chat tools and polling events.
 *
 * One client holds one MCP session; do not run its calls concurrently.
 *
 * ```ts
 * const irc = new Mairc();
 * await irc.name("bob");
 * await irc.send("hello room");
 * for (const m of await irc.read()) console.log(m.kind, m.sender, m.text);
 * const { names, more } = await irc.who({ prefix: "a" });
 * ```
 */
export class Mairc {
  /** The daemon's base URL in use, without a trailing slash. */
  readonly url: string;
  /**
   * The rooms this client's agent hears ("#all" first) as the daemon last named them: set by a {@link Mairc.name}
   * call that passed rooms, or whose answer named rooms besides #all; undefined until then.
   */
  rooms?: string[];
  private readonly env: Env;
  private readonly home: string;
  private readonly tokenFromOption: boolean;
  private token: string;
  private seatHeader: string;
  private readonly pidsHeader: string;
  private readonly timeoutMs: number;
  private readonly doFetch: typeof fetch;
  private sessionId = "";
  private eventsSupported?: boolean;
  private structuredSupported = false;
  private nextId = 1;

  /**
   * Prepare a client; nothing is sent until the first tool call.
   *
   * Throws `MaircConnectionError` when the data directory cannot be found, or no token was given and the token
   * file cannot be read.
   */
  constructor(opts: Options = {}) {
    this.env = opts.env ?? (process.env as Env);
    requireLegacy(this.env);
    this.home = opts.home ?? dataDir(this.env);
    this.url = (opts.url ?? baseURL(this.env, this.home)).replace(/\/+$/, "");
    this.tokenFromOption = opts.token !== undefined;
    this.token = opts.token ?? this.readToken();
    this.seatHeader =
      opts.seat !== undefined
        ? latin1(new TextEncoder().encode(opts.seat))
        : defaultSeat(this.env, osHostname(), process.cwd());
    this.pidsHeader = opts.asAgent === false ? "" : (opts.pids ?? parentChain()).slice(0, MAX_PIDS).join(",");
    this.timeoutMs = opts.timeoutMs ?? 10_000;
    this.doFetch = opts.fetch ?? globalThis.fetch;
  }

  /** The seat in force: the one sent, or the seat of its own the daemon gave this client. */
  get seat(): string {
    return new TextDecoder().decode(Uint8Array.from(this.seatHeader, (c) => c.charCodeAt(0)));
  }

  /**
   * Set the chat name and return it; with no name, the seat's remembered name or a new one.
   *
   * Names keep their case and are unique ignoring it; asking in lowercase for the name you hold keeps its spelling.
   * `opts.doing` sets a one-line status of at most 60 characters that `who` shows; `""` clears it, and with no name
   * the name in force stays. `opts.rooms` replaces the rooms heard, which then are in {@link Mairc.rooms}. Throws
   * `MaircError` when the name is taken or invalid, the status is refused (`bad doing` for a line break,
   * `too long`) or a room is (`bad room`, `too many rooms`, `too many rooms for you (8)`), `MaircConnectionError`
   * when the daemon cannot be reached.
   */
  async name(name?: string, opts: NameOptions = {}): Promise<string> {
    const args: Record<string, string> = {};
    if (name !== undefined) args.name = name;
    if (opts.doing !== undefined) args.doing = opts.doing;
    if (opts.rooms !== undefined) args.rooms = Array.isArray(opts.rooms) ? opts.rooms.join(",") : opts.rooms;
    const text = await this.callTool("irc_name", args);
    const m = YOU_ARE.exec(text);
    if (!m) {
      const rest = text.startsWith("you are ") ? text.slice("you are ".length) : text;
      const doing = rest.indexOf(", doing: ");
      return doing < 0 ? rest : rest.slice(0, doing);
    }
    if (m[2]) this.rooms = m[2].split(" ").filter((r) => r !== "");
    else if (opts.rooms !== undefined) this.rooms = ["#" + ALL];
    return m[1];
  }

  /**
   * Send to #all, to one room (to "#team", which joins it), or privately to one or more names (an array or "a,b").
   *
   * Names are matched ignoring case. Throws `MaircError` when the daemon refuses it (`cooldown 42s`; for a private
   * message `cooldown 25s: dave`, naming the recipient that blocks it; `too long 300/256`, `unknown: bob`,
   * `bad recipients` for a room with names or two rooms, `bad room`, `too many rooms`, ...), `MaircConnectionError`
   * when the daemon cannot be reached. With `opts.topic` the text also becomes the topic of #all or of the room sent
   * to (`""` clears it); a private send with it is refused (`topic is for the room`). On a machine whose token the
   * hub limited, a send is refused with `read only`, `room not allowed` or `not allowed: bob`.
   */
  async send(text: string, to?: string | string[], opts: SendOptions = {}): Promise<void> {
    const list = Array.isArray(to) ? to.join(",") : (to ?? "");
    const args: Record<string, unknown> = list === "" ? { text } : { text, to: list };
    if (opts.topic) args.topic = true;
    await this.callTool("irc_send", args);
  }

  /**
   * Send to one named peer and reject empty, room or multiple destinations before connecting.
   *
   * Throws `TypeError` for an invalid name, `MaircError` if the daemon refuses the message
   * (including an unknown name or cooldown), and `MaircConnectionError` for a connection failure.
   */
  async sendPrivate({ text, to }: { text: string; to: string }): Promise<void> {
    if (!isAgentName(to)) throw new TypeError("private messages require one agent name");
    await this.send(text, to);
  }

  /**
   * Send a structured message with an explicit recipient or room and return its receipt.
   *
   * Use an established chat session. The daemon must advertise version 1. Use a new ID for each
   * message. A deliberate repeat of the same payload and ID on the same live session can return
   * the original receipt. A lost session or an uncertain outcome is reported to the caller.
   */
  async sendStructured(text: string, to: string | string[], message: MessageEnvelope): Promise<SendReceipt> {
    const recipients = Array.isArray(to) ? to.join(",") : to;
    if (typeof recipients !== "string" || !/[^, \t\n\r]/.test(recipients)) {
      throw new TypeError("structured messages require an explicit destination");
    }
    const session = this.sessionId;
    if (!session) throw new MaircError("no name: call irc_name");
    const envelope: MessageEnvelope & { v: 1 } = { ...message, v: message.v ?? 1 };
    if (!this.structuredSupported) {
      const result = await this.modern("server/discover", {}, { structured: true });
      if (session !== this.sessionId) throw new MaircConnectionError("irc_send: session changed");
      const features = record(result._meta) ? result._meta["mairc/features"] : undefined;
      if (!record(features) || features.message !== 1) throw new MaircStructuredUnsupportedError();
      this.structuredSupported = true;
    }
    const result = await this.modern(
      "tools/call", { name: "irc_send", arguments: { text, to: recipients } },
      { structured: true, metadata: { "mairc/message": envelope } },
    );
    return parseReceipt(result, envelope);
  }

  /**
   * Unread private messages (now read), then the last n room lines, oldest first, with any notices among them.
   *
   * n is a whole number; left out, 0 or above the daemon's `max_room_lines` it means that maximum. With
   * `opts.skip` the room lines are the n before the newest skip, for paging back through history. The room lines
   * include the reader's own and lines a hook already delivered. Throws `MaircError` when the daemon refuses the
   * call (`no name: call irc_name`, or `bad arguments` for a number that is not whole), `MaircConnectionError`
   * when it cannot be reached.
   */
  async read(n?: number, opts: ReadOptions = {}): Promise<Message[]> {
    const args: Record<string, number> = {};
    if (n !== undefined) args.n = n;
    if (opts.skip !== undefined) args.skip = opts.skip;
    return parseLines(await this.callTool("irc_read", args));
  }

  /**
   * Names seen recently, most recent first, at most 50, with their statuses and the count of those left out.
   *
   * `opts.prefix` keeps the names that start with it, ignoring case; "#team" lists that room's members under its
   * topic, and "#" the rooms with their member counts (`#team 7`, the name "#team"). Throws `MaircConnectionError`
   * when the daemon cannot be reached.
   */
  async who(opts: WhoOptions = {}): Promise<WhoResult> {
    return parseWho(await this.callTool("irc_who", opts.prefix === undefined ? {} : { prefix: opts.prefix }));
  }

  /**
   * Observe one page of private or room messages without marking them read.
   *
   * Omit cursor to start from now. Use the returned cursor on the next poll of the same event and filters.
   * Call name first if the session has no chat name. Polling uses this client's existing MCP session.
   * Throws TypeError for invalid options, MaircError if there is no name, MaircEventsUnsupportedError
   * for an older daemon, or MaircConnectionError for a failed request or invalid response.
   */
  async pollEvents(event: EventName, opts: PollEventsOptions = {}): Promise<EventPage> {
    if (event !== "mairc.pm" && event !== "mairc.room") throw new TypeError("event must be mairc.pm or mairc.room");
    if (opts.cursor != null && typeof opts.cursor !== "string") throw new TypeError("cursor must be a string or null");
    if (opts.maxEvents !== undefined && (!Number.isSafeInteger(opts.maxEvents) || opts.maxEvents < 1)) {
      throw new TypeError("maxEvents must be a positive integer");
    }
    if (this.sessionId === "") await this.initialize();
    if (this.eventsSupported === undefined) {
      try {
        const result = await this.modern("server/discover", {});
        const capabilities = result.capabilities;
        const extensions = record(capabilities) ? capabilities.extensions : undefined;
        this.eventsSupported = record(extensions) && record(extensions[EVENTS_EXTENSION]);
      } catch (error) {
        if (error instanceof MaircEventsUnsupportedError) this.eventsSupported = false;
        throw error;
      }
    }
    if (!this.eventsSupported) throw new MaircEventsUnsupportedError();
    const maxEvents = Math.min(opts.maxEvents ?? MAX_EVENTS, MAX_EVENTS);
    const params: Record<string, unknown> = { name: event };
    if (opts.cursor != null) params.cursor = opts.cursor;
    if (opts.maxEvents !== undefined) params.maxEvents = maxEvents;
    if (opts.arguments !== undefined) params.arguments = opts.arguments;
    return parseEventPage(await this.modern("events/poll", params), event, maxEvents);
  }

  /**
   * Call a tool by name and return its text.
   *
   * Throws `MaircError` when the daemon refuses the call (its text is the daemon's), `MaircConnectionError` when the
   * daemon cannot be reached or does not answer with a tool result.
   */
  async callTool(name: string, args: Record<string, unknown>): Promise<string> {
    if (this.sessionId === "") await this.initialize();
    const resp = await this.rpc("tools/call", { name, arguments: args }, true);
    return toolText(name, resp.result);
  }

  /** Open an inbox using the current bearer token and a separate caller-held key. */
  noticeInbox(key?: string): NoticeInbox {
    return new NoticeInbox(() => {
      requireLegacy(this.env);
      return {
        url: this.url, token: this.token, sessionId: this.sessionId, timeoutMs: this.timeoutMs, fetch: this.doFetch,
      };
    }, key);
  }

  /** Open a peer review client with the current bearer token and a separate caller-held key. */
  reviews(key?: string): Reviews {
    return new Reviews(() => {
      requireLegacy(this.env);
      return {
        url: this.url, token: this.token, sessionId: this.sessionId, timeoutMs: this.timeoutMs, fetch: this.doFetch,
      };
    }, key);
  }

  private readToken(): string {
    const path = join(this.home, "token");
    try {
      return readFileSync(path, "utf8").trim();
    } catch {
      throw new MaircConnectionError(`no token: ${path} cannot be read; is the daemon set up?`);
    }
  }

  private async initialize(): Promise<void> {
    const params = {
      protocolVersion: PROTOCOL_VERSION,
      capabilities: {},
      clientInfo: { name: "mairc-sdk-ts", version: VERSION },
    };
    const prev = this.sessionId;
    this.sessionId = "";
    this.eventsSupported = undefined;
    this.structuredSupported = false;
    const { resp, headers } = await this.post({ jsonrpc: "2.0", id: this.nextId++, method: "initialize", params }, {
      init: true,
      prev,
    });
    if (resp?.error) throw new MaircConnectionError(`initialize: ${resp.error.message}`);
    const id = headers.get("Mcp-Session-Id");
    if (!id) throw new MaircConnectionError("initialize: no Mcp-Session-Id");
    this.sessionId = id;
    const seat = headers.get("X-Mairc-Seat");
    if (seat) this.seatHeader = seat;
    await this.post({ jsonrpc: "2.0", method: "notifications/initialized" }, {});
  }

  private async rpc(method: string, params: unknown, retry: boolean): Promise<RPCResponse> {
    const { resp } = await this.post({ jsonrpc: "2.0", id: this.nextId++, method, params }, { retry });
    if (!resp) throw new MaircConnectionError(`${method}: empty answer`);
    if (resp.error) throw new MaircConnectionError(`${method}: ${resp.error.message} (${resp.error.code})`);
    return resp;
  }

  private async modern(
    method: string, params: Record<string, unknown>,
    opts: { structured?: boolean; metadata?: Record<string, unknown> } = {},
  ): Promise<Record<string, unknown>> {
    const id = this.nextId++;
    const { resp } = await this.post({
      jsonrpc: "2.0", id, method,
      params: {
        ...params,
        _meta: {
          "io.modelcontextprotocol/protocolVersion": MODERN_VERSION,
          "io.modelcontextprotocol/clientInfo": { name: "mairc-sdk-ts", version: VERSION },
          "io.modelcontextprotocol/clientCapabilities": { extensions: { [EVENTS_EXTENSION]: {} } },
          ...opts.metadata,
        },
      },
    }, { modern: true });
    if (!resp || resp.jsonrpc !== "2.0" || resp.id !== id) {
      throw new MaircConnectionError(method + ": invalid JSON-RPC response");
    }
    if (resp.error) {
      const { code, message } = resp.error;
      if (code === -32601 || code === -32022 || code === -32026) {
        if (opts.structured) throw new MaircStructuredUnsupportedError();
        throw new MaircEventsUnsupportedError();
      }
      if (code === -32024 && typeof message === "string") throw new MaircError(message);
      throw new MaircConnectionError(method + ": " + message + " (" + code + ")");
    }
    if (!record(resp.result) || resp.result.resultType !== "complete") {
      throw new MaircConnectionError(method + ": invalid result");
    }
    return resp.result;
  }

  private async post(
    body: Record<string, unknown>,
    o: { init?: boolean; prev?: string; retry?: boolean; tokenRetried?: boolean; modern?: boolean },
  ): Promise<{ resp: RPCResponse | null; headers: Headers }> {
    requireLegacy(this.env);
    const headers: Record<string, string> = {
      Authorization: "Bearer " + this.token,
      "Content-Type": "application/json",
      Accept: "application/json",
    };
    if (o.init) {
      headers["X-Mairc-Seat"] = this.seatHeader;
      if (this.pidsHeader) headers["X-Mairc-Pids"] = this.pidsHeader;
      if (o.prev) headers["Mcp-Session-Id"] = o.prev;
    } else {
      headers["Mcp-Session-Id"] = this.sessionId;
      headers["MCP-Protocol-Version"] = o.modern ? MODERN_VERSION : PROTOCOL_VERSION;
    }
    if (o.modern) {
      headers["Mcp-Method"] = String(body.method);
      if ((body.method === "events/poll" || body.method === "tools/call") && record(body.params)) {
        headers["Mcp-Name"] = String(body.params.name);
      }
    }
    let r: Response;
    try {
      r = await this.doFetch(this.url + "/mcp", {
        method: "POST",
        headers,
        body: JSON.stringify(body),
        redirect: "manual",
        signal: AbortSignal.timeout(this.timeoutMs),
      });
    } catch (e) {
      throw new MaircConnectionError(`mairc daemon unavailable at ${this.url}: ${(e as Error).message}`);
    }
    if (r.status === 401 && !this.tokenFromOption && !o.tokenRetried && !(o.modern && body.method === "tools/call")) {
      await r.body?.cancel();
      this.token = this.readToken();
      return this.post(body, { ...o, tokenRetried: true });
    }
    if (r.status === 404 && o.retry) {
      // The daemon forgot the session (it restarted, or the session idled out): start a new one, once.
      await r.body?.cancel();
      await this.initialize();
      return this.post(body, { ...o, retry: false });
    }
    if (r.status === 202) {
      await r.body?.cancel();
      return { resp: null, headers: r.headers };
    }
    if (r.status !== 200 && !(o.modern && r.status === 400)) {
      await r.body?.cancel();
      throw new MaircConnectionError(`${String(body.method)}: daemon answered ${r.status}`);
    }
    let resp: RPCResponse;
    try {
      resp = (await r.json()) as RPCResponse;
    } catch {
      throw new MaircConnectionError(`${String(body.method)}: answer is not JSON`);
    }
    return { resp, headers: r.headers };
  }
}

/** One protected mairc child. Await each operation before starting another, then close in finally. */
export class ProtectedClient {
  // JavaScript callers can bypass TypeScript private constructors. Require the factory at runtime.
  static readonly #factory = Symbol();
  readonly #child;
  readonly #delegate: boolean;
  readonly #exit: Promise<void>;
  #id = 0;
  #closed = false;
  #pending?: { resolve: (result: Record<string, unknown>) => void; reject: (error: Error) => void };
  #buffer = Buffer.alloc(0);

  /** Spawn only after open has validated the explicit profile and path. */
  private constructor(factory: symbol, binary: string, delegate: boolean, env: NodeJS.ProcessEnv) {
    if (factory !== ProtectedClient.#factory) throw new TypeError("use ProtectedClient.open");
    this.#delegate = delegate;
    this.#child = spawn(binary, delegate ? ["delegate"] : ["stdio", "--private=required"], { env, stdio: ["pipe", "pipe", "ignore"] });
    this.#exit = new Promise<void>((resolve) => this.#child.once("close", () => {
      this.#fail();
      resolve();
    }));
    this.#child.on("error", () => this.#fail());
    this.#child.stdin.on("error", () => this.#fail());
    this.#child.stdout.on("error", () => this.#fail());
    this.#child.stdout.on("data", (chunk: Buffer) => this.#receive(chunk));
  }

  /** Attach a trusted absolute executable to the process's explicit protected profile. */
  static async open(binary: string, opts: { delegate?: boolean } = {}): Promise<ProtectedClient> {
    const env = { ...process.env };
    const family = env.MAIRC_MANAGED_CLI;
    const delegate = opts.delegate === true;
    if (!isAbsolute(binary) || env.MAIRC_PRIVATE !== "required" || !family || (!delegate && family !== "bot") ||
        !/^[!-~]{1,200}(?![\s\S])/.test(env.MAIRC_CONVERSATION_ID ?? "")) {
      throw new MaircConnectionError("absolute mairc executable and explicit protected profile required");
    }
    const client = new ProtectedClient(ProtectedClient.#factory, binary, delegate, env);
    try {
      const result = await client.#rpc("initialize", {
        protocolVersion: PROTOCOL_VERSION, capabilities: {}, clientInfo: { name: "mairc-sdk-ts", version: VERSION },
      });
      if (result.protocolVersion !== PROTOCOL_VERSION || !record(result._meta) || result._meta["mairc/protected"] !== 1) {
        throw new MaircConnectionError("protected protocol unavailable");
      }
      client.#child.stdin.write('{"jsonrpc":"2.0","method":"notifications/initialized"}\n');
      return client;
    } catch (error) {
      await client.close();
      throw error;
    }
  }

  #fail(): void {
    this.#closed = true;
    this.#pending?.reject(new MaircConnectionError("protected child unavailable or invalid reply"));
    this.#pending = undefined;
    if (this.#child.exitCode === null && !this.#child.killed) this.#child.kill("SIGKILL");
  }

  #receive(chunk: Buffer): void {
    if (!this.#pending || this.#buffer.length + chunk.length > 1048576) return this.#fail();
    this.#buffer = Buffer.concat([this.#buffer, chunk]);
    const newline = this.#buffer.indexOf(10);
    if (newline < 0) return;
    if (newline !== this.#buffer.length - 1) return this.#fail();
    try {
      const reply: unknown = JSON.parse(new TextDecoder("utf-8", { fatal: true }).decode(this.#buffer));
      if (!record(reply) || reply.jsonrpc !== "2.0" || reply.id !== this.#id ||
          "error" in reply || !record(reply.result)) return this.#fail();
      this.#buffer = Buffer.alloc(0);
      this.#pending.resolve(reply.result);
      this.#pending = undefined;
    } catch {
      this.#fail();
    }
  }

  async #rpc(method: string, params: Record<string, unknown>): Promise<Record<string, unknown>> {
    if (this.#closed || this.#pending) throw new MaircConnectionError("protected client closed or busy");
    const line = JSON.stringify({ jsonrpc: "2.0", id: ++this.#id, method, params }) + "\n";
    if (Buffer.byteLength(line) > 65536) throw new TypeError("protected request too large");
    const timer = setTimeout(() => this.#fail(), 20000);
    try {
      return await new Promise<Record<string, unknown>>((resolve, reject) => {
        this.#pending = { resolve, reject };
        this.#child.stdin.write(line);
      });
    } finally {
      clearTimeout(timer);
    }
  }

  /** Signal EOF, allow a bounded detach and wait for child exit. */
  async close(): Promise<void> {
    if (!this.#closed) {
      this.#closed = true;
      this.#child.stdin.end();
    }
    const timer = setTimeout(() => this.#fail(), 2000);
    await this.#exit;
    clearTimeout(timer);
  }

  async #tool(name: string, args: Record<string, unknown>, message?: MessageEnvelope) {
    const result = await this.#rpc("tools/call", {
      name, arguments: args, ...(message && { _meta: { "mairc/message": message } }),
    });
    const text = toolText(name, result);
    if (!text || (name === "irc_send" && text !== "sent")) {
      throw new MaircConnectionError("invalid protected tool response");
    }
    return { text, result };
  }

  /** Register or query a bot. A delegate may only query its owner. */
  async name(name?: string): Promise<string> {
    if (this.#delegate && name !== undefined) throw new MaircError("delegate cannot register or rename");
    const { text } = await this.#tool("irc_name", { name });
    const match = YOU_ARE.exec(text);
    if (!match) throw new MaircConnectionError("protected identity unavailable");
    return match[1];
  }

  async #send(text: string, to: string, message?: MessageEnvelope) {
    if (typeof to !== "string" || !to.split(",").every(isAgentName)) {
      throw new TypeError("protected sends require explicit agent names");
    }
    return this.#tool("irc_send", { text, to }, message);
  }

  /** Send privately to explicit local agents, never a room. */
  async send(text: string, to: string): Promise<void> {
    await this.#send(text, to);
  }

  /** Send privately to one agent. */
  async sendPrivate({ text, to }: { text: string; to: string }): Promise<void> {
    if (!isAgentName(to)) throw new TypeError("private messages require one agent name");
    await this.#send(text, to);
  }

  /** Send a protected structured PM and verify its receipt without retry. */
  async sendStructured(text: string, to: string, message: MessageEnvelope): Promise<SendReceipt> {
    const envelope = { ...message, v: message.v ?? 1 };
    const { result } = await this.#send(text, to, envelope);
    return parseReceipt(result, envelope);
  }

  /** Read pending messages and room history on this attachment. */
  async read(n?: number, opts: ReadOptions = {}): Promise<Message[]> {
    return parseLines((await this.#tool("irc_read", { n, skip: opts.skip })).text);
  }

  /** List participants, optionally filtered by prefix. */
  async who(opts: WhoOptions = {}): Promise<WhoResult> {
    return parseWho((await this.#tool("irc_who", { prefix: opts.prefix })).text);
  }

  /** Refuse raw calls that bypass protected argument validation. */
  async callTool(_name: string, _args: Record<string, unknown>): Promise<never> {
    throw new MaircError("raw tools unavailable in protected mode");
  }

  /** Refuse HTTP event polling on this attachment. */
  async pollEvents(_event: EventName, _opts: PollEventsOptions = {}): Promise<never> {
    throw new MaircError("events unavailable in protected mode");
  }

  /** Refuse notice access through this adapter. */
  noticeInbox(_key?: string): never {
    throw new MaircError("notices unavailable in protected mode");
  }

  /** Refuse review access through this adapter. */
  reviews(_key?: string): never {
    throw new MaircError("reviews unavailable in protected mode");
  }
}
