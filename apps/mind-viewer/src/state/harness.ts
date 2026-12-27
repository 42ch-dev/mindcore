// Shared, read-only harness discovery and the one persisted model preference.
// Selecting here is a preference only: it never discloses data or sends a prompt.
import { Storage } from "nsh";
import { isDiscoveryFailureReason, type DiscoveryFailureReason } from "../reasoning/hub";
import { DISCOVERING_SENTENCE, selectorOf, type ConsentOffer, type SelectorView } from "./consent";

export const SELECTED_KEY_STORAGE = "selectedKey";
export const HARNESS_AUTH_MISSING = "本机 harness 的认证当前不可用，请先在本机 harness 中完成登录后再试。";
export const HARNESS_UNTRUSTED = "本机的 harness 文件未通过信任校验，因而没有使用它。";
export const HARNESS_UNAVAILABLE = "没有可用的本机 harness，请检查本机 harness 后再试。";

/** The sanitized sentence shown for an unavailable or auth-missing harness state. */
export function harnessSentence(
  failure: string | null | undefined,
  failureReason?: DiscoveryFailureReason | null,
): string {
  if (failure === "HOST_AUTH_UNAVAILABLE") return HARNESS_AUTH_MISSING;
  if (failure === "UNTRUSTED_FILE") {
    return failureReason === "untrusted_executable"
      ? "本机的 harness 可执行文件未通过信任校验，因而没有使用它。"
      : HARNESS_UNTRUSTED;
  }
  if (failure === "PROBE_FAILED" || (failureReason != null && isDiscoveryFailureReason(failureReason))) {
    switch (failureReason) {
      case "probe_timeout":
        return "检测本机 harness 超时，请稍后重新检测。";
      case "probe_output_limit":
        return "本机 harness 返回的探测信息超出上限，请检查本机 harness 后再试。";
      case "probe_spawn_failed":
        return "无法启动本机 harness 进行检测，请检查本机 harness 后再试。";
      case "probe_exited":
        return "检测本机 harness 时进程异常退出，请检查本机 harness 后再试。";
      case "probe_batches_failed":
        return "本机 harness 探测未能完成，请检查本机 harness 后再试。";
      case "untrusted_executable":
        return "本机的 harness 可执行文件未通过信任校验，因而没有使用它。";
      default:
        return "本机 harness 探测失败，请检查本机 harness 后再试。";
    }
  }
  return HARNESS_UNAVAILABLE;
}

/** The preferred harness/model key persisted across launches. */
export interface PreferenceStore {
  get(): Promise<string | null>;
  set(key: string): Promise<void>;
}

export const storagePreferences: PreferenceStore = {
  get: () => Storage.getItem(SELECTED_KEY_STORAGE),
  set: (key) => Storage.setItem(SELECTED_KEY_STORAGE, key),
};

export function memoryPreferences(initial: string | null = null): PreferenceStore & { value: string | null } {
  return {
    value: initial,
    async get() { return this.value; },
    async set(key) { this.value = key; },
  };
}

export type HarnessStatus = "discovering" | "ready" | "unavailable";

/** What onboarding and the rail render: the active harness, trust tier, model and switchers. */
export interface HarnessView {
  status: HarnessStatus;
  /** The discovering or sanitized unavailable sentence; empty while ready. */
  sentence: string;
  selector: SelectorView;
  /** Active harness with its trust tier, or null before discovery resolves. */
  activeHarness: string | null;
  activeModel: string | null;
}

export function harnessViewOf(
  discovering: boolean,
  offer: ConsentOffer | null,
  preferredKey: string | null,
): HarnessView {
  const selector = selectorOf(offer?.choices ?? [], preferredKey);
  if (discovering) {
    return {
      status: "discovering", sentence: DISCOVERING_SENTENCE, selector,
      activeHarness: null, activeModel: null,
    };
  }
  if (selector.choice === null) {
    return {
      status: "unavailable", sentence: harnessSentence(offer?.failure, offer?.failureReason), selector,
      activeHarness: null, activeModel: null,
    };
  }
  return {
    status: "ready",
    sentence: "",
    selector,
    activeHarness: selector.harnesses.find((harness) => harness.entry === selector.selectedHarness)?.label ?? null,
    activeModel: selector.models.find((model) => model.key === selector.selectedModel)?.label ?? null,
  };
}
