// SPDX-License-Identifier: MIT OR Apache-2.0
// Copyright (c) 2026 dravr.ai

// ABOUTME: The one reader of a chat turn's response body — SSE frames and the single-JSON answer alike
// ABOUTME: Every surface's send path funnels through parseTurnBody; nothing else parses a turn off the wire

import type { ReplyBlock, TurnEnvelope, TurnProgress } from '@pierre/shared-types';

/**
 * What a caller learns while a turn is in flight and when it finishes.
 *
 * Exactly one terminal callback fires per turn: `onDone` with the envelope,
 * or `onError` with the reason. A caller that registers both has a complete
 * outcome contract and needs no `try`/`catch` around the send.
 */
export interface TurnCallbacks {
  /** A tool call the turn observed, with its latest known status. */
  onProgress?: (progress: TurnProgress) => void;
  /** The next slice of assistant text to append to the in-flight bubble. */
  onDelta?: (delta: string) => void;
  /**
   * The text streamed so far is not the reply — words before a tool call, a
   * stream that broke off before the turn re-ran elsewhere, a refusal, a
   * reply a later check replaced. Empty the in-flight bubble; the next
   * `onDelta` starts it again, and `onDone` still carries the reply.
   */
  onRetract?: () => void;
  /**
   * One renderable piece of the finished reply, in the order the server put
   * them in. Fired for every block before `onDone`, so a client lays out what
   * it was given in one walk instead of hunting the list for each block type
   * it happens to draw.
   */
  onBlock?: (block: ReplyBlock) => void;
  /** The finished turn. Terminal. */
  onDone?: (turn: TurnEnvelope) => void;
  /** The turn did not finish. Terminal. */
  onError?: (error: Error) => void;
}

/**
 * A turn the server refused before it began.
 *
 * Carries the status and the decoded error body so a caller can format the
 * refusal the way it formats every other API refusal — a quota 429 names the
 * limit it hit rather than degrading to "request failed". `sendTurn` bypasses
 * axios to read frames, so this is what stands in for `AxiosError.response`.
 */
export class TurnRequestError extends Error {
  /** HTTP status the server answered with. */
  readonly status: number;
  /** The decoded error body, or `null` when it was not JSON. */
  readonly body: unknown;

  constructor(message: string, status: number, body: unknown) {
    super(message);
    this.name = 'TurnRequestError';
    this.status = status;
    this.body = body;
  }

  /**
   * The same two facts under the names an `AxiosError` uses.
   *
   * A turn is the one request that cannot ride axios — it is read frame by
   * frame — so its refusals used to arrive in a second shape, and every
   * formatter grew a branch to unwrap whichever carrier it was handed. Wearing
   * the axios shape means one classifier reads both, and a client asking "what
   * went wrong" never has to ask "which transport asked".
   */
  get response(): { status: number; data: unknown } {
    return { status: this.status, data: this.body };
  }
}

/**
 * A turn that began and then did not finish.
 *
 * The server ends such a turn with a `failed` frame carrying what a refused
 * request's JSON body would: a stable error `code` (`ResourceUnavailable`,
 * `QuotaExceeded`, …), the HTTP status it maps to, the structured `details`
 * (a quota's `limit_type`, counts and `reason`) and an English description.
 * The code is what a client words the failure by, from its own catalogue.
 * `code` and `status` are `null` when the body ended without any terminal
 * frame the reader could use — the turn broke, and nothing said why.
 */
export class TurnFailedError extends Error {
  /** The server's stable error code, or `null` when it named none. */
  readonly code: string | null;
  /** The structured details the server attached (a quota's counts), if any. */
  readonly details: unknown;
  /** The HTTP status the failure maps to, or `null` when the frame named none. */
  readonly status: number | null;

  constructor(
    message: string,
    code: string | null,
    details: unknown = null,
    status: number | null = null,
  ) {
    super(message);
    this.name = 'TurnFailedError';
    this.code = code;
    this.details = details;
    this.status = status;
  }

  /**
   * The refusal under the names an `AxiosError` uses, when the frame named
   * its status — so the shared classifier words a quota the turn hit
   * mid-stream from `details.limit_type` and `details.reason` exactly as it
   * words the same refusal arriving as a 4xx body.
   */
  get response(): { status: number; data: unknown } | undefined {
    if (this.status === null) return undefined;
    return {
      status: this.status,
      data: { code: this.code ?? undefined, message: this.message, details: this.details },
    };
  }
}

/**
 * What {@link ChatApi.sendTurn} reports when the idle watch dropped a turn.
 *
 * It carries no athlete-facing words. The server kept going after the stream
 * closed, so the reply may well be written by the time the athlete reads the
 * note; each client renders `chat.turnIdleAborted` from the shared catalogue,
 * in the athlete's language, and hides it once a re-read of the conversation
 * shows the reply. The message below is for logs and tests only.
 */
export class TurnIdleAbortedError extends Error {
  constructor() {
    super('The idle stop dropped the turn stream; the server may still have finished the reply.');
    this.name = 'TurnIdleAbortedError';
  }
}

/**
 * A turn the server saved but will answer in the thread rather than on this
 * stream: an older turn of the same thread still holds it (carnet#1352).
 *
 * Not a failure — sending the question again would ask it twice. The message
 * is the server-rendered sentence that tells the athlete so, already in their
 * language; `key` names the catalogue entry it was rendered from, or is
 * `null` when the frame named none. The client never renders the key itself.
 */
export class TurnQueuedError extends Error {
  /** The catalogue key the server rendered the message from, when it said. */
  readonly key: string | null;

  constructor(message: string, key: string | null) {
    super(message);
    this.name = 'TurnQueuedError';
    this.key = key;
  }
}

/** Prefixes that mark a body as a `text/event-stream` document. */
const SSE_LINE_PREFIXES = ['event:', 'data:', 'id:', 'retry:', ':'] as const;

/** Frames are separated by a blank line, in either newline convention. */
const FRAME_SEPARATORS = ['\n\n', '\r\n\r\n'] as const;

/**
 * Does this body announce itself as an event stream?
 *
 * Read off the bytes rather than off a `Content-Type` header, because the
 * same endpoint answers a slash command with a single JSON document and an
 * LLM turn with a frame stream, and a client that sniffed the header had two
 * readers to keep in agreement. An SSE body's very first line always carries
 * one of the field prefixes; a JSON document's first character is `{`.
 */
function looksLikeEventStream(buffer: string): boolean {
  // \uFEFF spelled out rather than pasted: an invisible BOM in a regex is
  // unreadable in review and easy to delete by accident.
  const trimmed = buffer.replace(/^\uFEFF/, '').trimStart();
  return SSE_LINE_PREFIXES.some((prefix) => trimmed.startsWith(prefix));
}

/** Split off the first complete frame, or `null` while one is still arriving. */
function takeFrame(buffer: string): { frame: string; rest: string } | null {
  let cut = -1;
  let width = 0;
  for (const separator of FRAME_SEPARATORS) {
    const at = buffer.indexOf(separator);
    if (at !== -1 && (cut === -1 || at < cut)) {
      cut = at;
      width = separator.length;
    }
  }
  if (cut === -1) return null;
  return { frame: buffer.slice(0, cut), rest: buffer.slice(cut + width) };
}

/** One SSE frame decoded into its event name and joined data payload. */
export interface SseFrame {
  /** The frame's `event:` name, or `"message"` when it carried none. */
  event: string;
  /** The frame's `data:` lines, joined with newlines. */
  data: string;
}

/**
 * Decode one frame's lines.
 *
 * Returns `null` for a frame that carries no `data:` line — the keep-alive
 * comments the server sends every 15 seconds to hold the connection open
 * through nginx are exactly that shape.
 */
function decodeFrame(raw: string): SseFrame | null {
  let event = 'message';
  const data: string[] = [];
  for (const line of raw.split(/\r?\n/)) {
    if (line.startsWith('event:')) {
      event = line.slice(line[6] === ' ' ? 7 : 6).trim();
    } else if (line.startsWith('data:')) {
      data.push(line.slice(line[5] === ' ' ? 6 : 5));
    }
  }
  if (data.length === 0) return null;
  return { event, data: data.join('\n') };
}

function parseJson<T>(raw: string): T | null {
  try {
    return JSON.parse(raw) as T;
  } catch {
    return null;
  }
}

/**
 * Read a response body that may or may not be an event stream.
 *
 * The single frame reader in the workspace. Whether the body is announced as
 * an event stream is read off its own first bytes rather than off a
 * `Content-Type` header, because the chat endpoint answers a slash command
 * with a single JSON document and an LLM turn with a frame stream — a client
 * that sniffed the header had two readers to keep in agreement.
 *
 * @param chunks the body as it arrives.
 * @param onFrame called with each complete frame; return `true` to stop
 *   reading (the stream reached a terminal event).
 * @param onDocument called once with the whole body when it was not an event
 *   stream. Omit it where the endpoint only ever streams.
 */
export async function readEventStream(
  chunks: AsyncIterable<string>,
  onFrame: (frame: SseFrame) => boolean | void,
  onDocument?: (body: string) => void,
): Promise<void> {
  let buffer = '';
  let streaming: boolean | null = null;

  for await (const chunk of chunks) {
    buffer += chunk;
    if (streaming === null && buffer.trimStart().length > 0) {
      streaming = looksLikeEventStream(buffer);
    }
    if (!streaming) continue;

    for (let next = takeFrame(buffer); next !== null; next = takeFrame(buffer)) {
      buffer = next.rest;
      const frame = decodeFrame(next.frame);
      if (frame && onFrame(frame) === true) return;
    }
  }

  if (streaming === false) {
    onDocument?.(buffer);
  }
}

/** What a `failed` frame carries: the same facts a refused request's body does. */
interface FailedFrame {
  error?: string;
  status?: number;
  code?: string;
  details?: unknown;
}

/** The error a `failed` frame ends a turn with. */
function failedFrameError(data: string): TurnFailedError {
  const parsed = parseJson<FailedFrame>(data);
  return new TurnFailedError(
    parsed?.error ?? 'The server ended the turn with an error.',
    typeof parsed?.code === 'string' ? parsed.code : null,
    parsed?.details ?? null,
    typeof parsed?.status === 'number' ? parsed.status : null,
  );
}

/** What a `queued` frame carries: the athlete's sentence and its key. */
interface QueuedFrame {
  key?: string;
  message?: string;
}

/** The outcome a `queued` frame ends a turn with. */
function queuedFrameError(data: string): TurnQueuedError {
  const parsed = parseJson<QueuedFrame>(data);
  return new TurnQueuedError(parsed?.message ?? '', parsed?.key ?? null);
}

/** The frames that end a turn: nothing the turn says follows one. */
const TERMINAL_FRAMES: ReadonlySet<string> = new Set(['done', 'failed', 'queued']);

/** The live half of {@link TurnCallbacks}: what a caller learns mid-turn. */
export type TurnProgressSink = Pick<TurnCallbacks, 'onDelta' | 'onRetract' | 'onProgress' | 'onBlock'>;

/**
 * Read a turn off its response body.
 *
 * The one rail a turn arrives on. Handles both shapes the chat endpoint
 * answers with, in one pass and with no content-type sniff:
 *
 * - a `text/event-stream` body: `progress` frames report the stage or tool
 *   the turn is working on, `delta` frames append assistant text, a
 *   `retract` frame takes back the text streamed so far, `block`
 *   frames carry each renderable piece of the reply as the server decides it,
 *   a `failed` frame ends the turn, a `queued` frame says it will be answered
 *   in the thread instead, and the `done` frame carries the finished
 *   {@link TurnEnvelope};
 * - a single JSON document: a slash command answers before the streaming
 *   branch is ever chosen, so the whole body *is* the envelope, and its block
 *   list is walked here so the caller's `onBlock` fires either way.
 *
 * Frames are dispatched as they complete, so a caller passing `onDelta`
 * renders text while the turn is still running; a body that arrives in one
 * piece drives the same callbacks, just all at once.
 *
 * The turn is over at its terminal frame, and this resolves there. The server
 * keeps the body open a moment longer while it does what the reply still
 * owes — queueing the check that notifies an athlete who left before the reply
 * landed — and that work runs only while the request is live, so the rest of
 * the body is read to its end in the background, never cancelled.
 *
 * @param chunks the body as it arrives — one chunk where the runtime has no
 *   streaming reader, many where it does.
 * @param sink live callbacks for progress, deltas and reply blocks.
 * @returns the finished turn.
 * @throws {TurnFailedError} when the body carried a `failed` frame, or ended
 *   without a reply.
 * @throws {TurnQueuedError} when the body carried a `queued` frame.
 */
export async function parseTurnBody(
  chunks: AsyncIterable<string>,
  sink: TurnProgressSink = {},
): Promise<TurnEnvelope> {
  // Held in an object rather than in `let`s: the reader writes them from
  // inside callbacks, where narrowing a plain local would leave the compiler
  // convinced nothing was ever assigned.
  const outcome: {
    envelope: TurnEnvelope | null;
    failure: Error | null;
    streamedBlocks: boolean;
  } = { envelope: null, failure: null, streamedBlocks: false };

  let terminal: () => void = () => undefined;
  const reachedTerminal = new Promise<void>(resolve => {
    terminal = resolve;
  });
  const reading = readEventStream(
    chunks,
    frame => {
      if (TERMINAL_FRAMES.has(frame.event)) terminal();
      if (frame.event === 'progress') {
        const parsed = parseJson<TurnProgress>(frame.data);
        if (parsed?.kind) sink.onProgress?.(parsed);
      } else if (frame.event === 'delta') {
        const parsed = parseJson<{ delta?: string }>(frame.data);
        if (parsed?.delta) sink.onDelta?.(parsed.delta);
      } else if (frame.event === 'retract') {
        sink.onRetract?.();
      } else if (frame.event === 'block') {
        const parsed = parseJson<ReplyBlock>(frame.data);
        if (parsed?.type) {
          outcome.streamedBlocks = true;
          sink.onBlock?.(parsed);
        }
      } else if (frame.event === 'done') {
        outcome.envelope = parseJson<TurnEnvelope>(frame.data);
        if (!outcome.envelope) {
          outcome.failure = new TurnFailedError('The turn finished with an unreadable payload.', null);
        }
      } else if (frame.event === 'failed') {
        outcome.failure = failedFrameError(frame.data);
      } else if (frame.event === 'queued') {
        outcome.failure = queuedFrameError(frame.data);
      }
    },
    // A slash command answers before the streaming branch is ever chosen, so
    // the whole body is the envelope.
    body => {
      outcome.envelope = parseJson<TurnEnvelope>(body);
    },
  );
  // Settled at the terminal frame, or at the body's end when none came. A
  // read that fails after the terminal frame changes nothing about the turn.
  await Promise.race([reachedTerminal, reading]);
  void reading.catch(() => undefined);

  if (outcome.failure) throw outcome.failure;
  if (!outcome.envelope?.assistant) {
    throw new TurnFailedError('The turn ended without a reply.', null);
  }
  // A document body carried no `block` frames, so its pieces are walked here.
  // Streamed turns already fired them in the order the server decided.
  if (!outcome.streamedBlocks) {
    for (const block of outcome.envelope.assistant.blocks ?? []) {
      sink.onBlock?.(block);
    }
  }
  return outcome.envelope;
}
