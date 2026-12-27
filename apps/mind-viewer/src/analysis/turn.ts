// One role call: the library's request becomes the host's frame, the completed
// turn becomes the library's reply. The payload is forwarded verbatim, never
// authored or repaired here; the reply is parsed once and checked against the
// schema the library sent. Every terminal event that is not a completed turn
// answers `failed`, so the library marks the call retryable instead of
// succeeding; a destination that can no longer be verified sends nothing.
import type { RoleReply, RoleRequest } from "mindcore";

import {
  DestinationChanged,
  HubRefusal,
  isPreflightRefusalCode,
  turnFailureCause,
  type Delivery,
  type HostTurn,
  type ResolvedDestination,
  type RoleFrameRequest,
  type TurnFailureCause,
} from "../reasoning/hub";
import { schemaSatisfied } from "./schema";
import { strictOutputSchema, structuredShotTarget, type StructuredShotTarget } from "./tiers";

/** What one turn needs of the host; the real hub adapter satisfies it. */
export type TurnHost = {
  /** Canonical harness entry when known; Tier 1 consent may name it. */
  readonly harness?: string;
  /** Set only by a Tier 2 host: its honest target, with no host or base URL. */
  readonly structured?: StructuredShotTarget;
  /** Destination preflight; a Tier 2 host refuses here because it attests no host. */
  prepare(): Promise<ResolvedDestination>;
  prompt(
    request: RoleFrameRequest,
    callId?: string,
    onWritten?: () => void,
  ): Promise<HostTurn>;
  /** Aborts an in-flight turn; the unanswered call is reported as interrupted. */
  cancel?(): Promise<void>;
  close(): void | Promise<void>;
};

/** What one role call answered. */
export type TurnResult =
  /** The library's reply: an output the schema admits, or a failure it retries. */
  | {
      kind: "reply";
      reply: RoleReply;
      written?: boolean;
      timedOut?: boolean;
      cause?: TurnFailureCause;
      delivery: Delivery;
    }
  /** The final preflight verified a different destination before writing. */
  | { kind: "destination_changed"; code: "DESTINATION_CHANGED"; delivery: "blocked" }
  /** The upstream endpoint changed before writing. */
  | { kind: "upstream_changed"; code: "UPSTREAM_CHANGED"; delivery: "blocked" }
  /** No exact destination could be verified. */
  | { kind: "unknown_destination"; code: string; delivery: "blocked" }
  /** A stable refusal stopped the call before any prompt byte was written. */
  | { kind: "refused"; code: "HOST_AUTH_UNAVAILABLE" | "UNTRUSTED_FILE" | "INVALID_INPUT"; delivery: "blocked" };

/** The longest one role call may take before the run is interrupted; 10 minutes. */
export const DEFAULT_DEADLINE_MS = 600_000;

/** The longest failure detail the library is given, in characters. */
const MAX_DETAIL_CHARS = 500;

class Deadline extends Error {}

/** The library's failed reply: no checkpoint is written, so the call is asked again. */
export function roleFailure(detail: string): RoleReply {
  const text = [...detail].slice(0, MAX_DETAIL_CHARS).join("");
  return { kind: "failed", value: null, detail: text };
}

/** Settles for the work, or rejects with a deadline once `ms` passed. */
function withinDeadline<T>(work: Promise<T>, ms: number): Promise<T> {
  return new Promise<T>((resolve, reject) => {
    const timer = setTimeout(() => reject(new Deadline()), ms);
    work.then(resolve, reject).finally(() => clearTimeout(timer));
  });
}

function failureDetail(cause: TurnFailureCause): string {
  switch (cause) {
    case "timeout":
      return "the role call timed out";
    case "rate_limited":
      return "the role call was rate limited";
    case "quota_exceeded":
      return "the role call exceeded quota";
    case "model_not_found":
      return "the requested model was not found";
    case "context_overflow":
      return "the role call exceeded the context window";
    case "protocol_error":
      return "the role call failed with a protocol error";
    default:
      return "the role call failed";
  }
}

/**
 * Answers one `RoleRequest` through one turn.
 *
 * The frame is the request's own system prompt, schema and payload; the call id
 * is the library's, so a retry of the same call is a fresh wire attempt under
 * the same identity. A destination the host refuses sends nothing and is
 * reported apart from a failed call.
 */
export async function answerRequest(
  host: TurnHost,
  request: RoleRequest,
  deadlineMs = DEFAULT_DEADLINE_MS,
): Promise<TurnResult> {
  if (host.structured !== undefined) {
    if (structuredShotTarget(host.structured) === null) {
      return { kind: "refused", code: "INVALID_INPUT", delivery: "blocked" };
    }
    if (!strictOutputSchema(request.outputSchema)) {
      return {
        kind: "reply",
        reply: roleFailure("the reply schema is not strict"),
        written: false,
        delivery: "blocked",
      };
    }
  }
  let turn: HostTurn;
  let written = false;
  try {
    turn = await withinDeadline(
      host.prompt(
        {
          systemPrompt: request.systemPrompt,
          outputSchema: request.outputSchema,
          payload: request.payload,
        },
        request.callId,
        () => { written = true; },
      ),
      deadlineMs,
    );
  } catch (error) {
    if (error instanceof DestinationChanged && error.delivery !== "sent") {
      return error.code === "UPSTREAM_CHANGED"
        ? { kind: "upstream_changed", code: "UPSTREAM_CHANGED", delivery: "blocked" }
        : { kind: "destination_changed", code: "DESTINATION_CHANGED", delivery: "blocked" };
    }
    if (error instanceof HubRefusal) {
      if (error.delivery !== "sent") {
        if (error.code === "HOST_AUTH_UNAVAILABLE" || error.code === "UNTRUSTED_FILE") {
          return { kind: "refused", code: error.code, delivery: "blocked" };
        }
        if (error.code === "DESTINATION_CHANGED" || error.code === "UPSTREAM_CHANGED") {
          return error.code === "UPSTREAM_CHANGED"
            ? { kind: "upstream_changed", code: "UPSTREAM_CHANGED", delivery: "blocked" }
            : { kind: "destination_changed", code: "DESTINATION_CHANGED", delivery: "blocked" };
        }
        if (isPreflightRefusalCode(error.code)) {
          return { kind: "unknown_destination", code: error.code, delivery: "blocked" };
        }
      }
      if (error.delivery === "sent") written = true;
      const cause = turnFailureCause(error.code);
      const timedOut = cause === "timeout";
      return {
        kind: "reply",
        reply: roleFailure(failureDetail(cause)),
        written,
        timedOut,
        ...(cause === "request" ? {} : { cause }),
        delivery: written ? "sent" : "blocked",
      };
    }
    // Process errors may contain credentials or excerpts from the prompt.
    const timedOut = error instanceof Deadline;
    const detail = timedOut ? "the role call timed out" : "the role call failed";
    return {
      kind: "reply",
      reply: roleFailure(detail),
      written,
      timedOut,
      delivery: written ? "sent" : "blocked",
    };
  }

  // A completed turn that did not observe acceptance is retried, never trusted.
  if (turn.delivery !== "sent") {
    return {
      kind: "reply",
      reply: roleFailure("the reply was not delivered"),
      written: false,
      delivery: "blocked",
    };
  }
  let value: unknown;
  try {
    value = JSON.parse(turn.text);
  } catch {
    return {
      kind: "reply",
      reply: roleFailure("the reply is not one JSON document"),
      written: true,
      delivery: "sent",
    };
  }
  const problem = schemaSatisfied(value, request.outputSchema);
  if (problem !== null) {
    return {
      kind: "reply",
      reply: roleFailure("the reply does not match the schema"),
      written: true,
      delivery: "sent",
    };
  }
  return {
    kind: "reply",
    reply: { kind: "output", value, detail: null },
    delivery: "sent",
  };
}
