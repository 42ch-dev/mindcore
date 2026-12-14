// The application-owned omp settings overlay: one pinned model, no fallback
// trigger, no advisor or magic keywords, and no catalog or update traffic.
// It is a config.yml-style document, separate from the app-owned .env that
// carries the public NULL_PROMPT flag.
import type { HostConsent } from "./prelude";

export const OVERLAY_FILE_NAME = "overlay.yml";

function yamlString(value: string): string {
  return JSON.stringify(value);
}

export function renderOverlay(consent: Pick<HostConsent, "provider" | "modelId">): string {
  if (consent.provider.length === 0 || consent.modelId.length === 0) {
    throw new Error("the overlay needs a provider and a model id");
  }
  const pinned = `${consent.provider}/${consent.modelId}`;
  return [
    "enabledModels:",
    `  - ${yamlString(pinned)}`,
    "retry:",
    "  modelFallback: false",
    "  fallbackOn: any",
    "providers:",
    `  ${yamlString(consent.provider)}:`,
    "    serverSideFallback: false",
    "advisor:",
    "  enabled: false",
    "magicKeywords:",
    "  enabled: false",
    "models:",
    "  offline: true",
    "  noJudge: true",
    "  noSpotlight: true",
    "update:",
    "  auto: false",
    "telemetry:",
    "  otlpExportEnabled: false",
    "",
  ].join("\n");
}
