import {
  HubRefusal,
  type HostTurn,
  type ResolvedDestination,
  type RoleFrameRequest,
} from "../reasoning/hub";
import type { TurnHost } from "./turn";

export const DESTINATION: ResolvedDestination = {
  provider: "loopback",
  modelId: "synthetic-model",
  api: "openai-completions",
  baseUrl: "https://first.invalid/v1",
};

export function shapeOf(request: RoleFrameRequest): string {
  const schema: unknown = request.outputSchema;
  if (schema !== null && typeof schema === "object" && "properties" in schema) {
    const properties: unknown = schema.properties;
    if (properties !== null && typeof properties === "object") {
      for (const shape of ["access", "claims", "judgments", "decisions"]) {
        if (shape in properties) {
          return shape;
        }
      }
    }
  }
  return "";
}

interface HostScript {
  /** The destination `prepare` reports for its n-th check, or the reason it cannot. */
  prepared: (attempt: number) => ResolvedDestination | Error;
  /** The completed reply text, the error the turn throws, or a turn that never answers. */
  answer: (request: RoleFrameRequest) => string | Error | "hang";
}

interface ScriptedHost extends TurnHost {
  readonly frames: RoleFrameRequest[];
  readonly prepares: number;
  readonly closed: boolean;
}

/** A host that never spawns anything: it answers exactly the script it was given. */
export function scriptedHost(script: HostScript): ScriptedHost {
  const frames: RoleFrameRequest[] = [];
  let prepares = 0;
  let closed = false;
  let target: ResolvedDestination = DESTINATION;
  return {
    frames,
    get prepares() {
      return prepares;
    },
    get closed() {
      return closed;
    },
    async prepare(): Promise<ResolvedDestination> {
      const value = script.prepared(prepares);
      prepares += 1;
      if (value instanceof Error) {
        throw value;
      }
      target = value;
      return { ...value };
    },
    async prompt(request: RoleFrameRequest): Promise<HostTurn> {
      const reply = script.answer(request);
      if (reply instanceof HubRefusal) throw reply;
      frames.push(request);
      if (reply instanceof Error) {
        throw reply;
      }
      if (reply === "hang") {
        return new Promise<HostTurn>(() => {});
      }
      return {
        text: reply,
        delivery: "sent",
        stopReason: "end_turn",
        frames: [],
      };
    },
    close() {
      closed = true;
    },
  };
}
