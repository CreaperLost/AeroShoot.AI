import { readSetting, writeSetting } from "./settingsStorage";

/** A source the user switched on or off, and the device they picked for it. */
export interface SourceChoice {
  on: boolean;
  /** Kept while off or unplugged; null means the default device. */
  id: string | null;
}

/** What to record, shared by both modes. */
export interface SourceChoices {
  screen: SourceChoice;
  mic: SourceChoice;
  camera: SourceChoice;
  systemAudio: boolean;
  micGainDb: number;
}

export const MIC_GAIN_LIMIT_DB = 24;

const SOURCES_KEY = "aeroshoot.sources";

const bool = (value: unknown, fallback: boolean) => (typeof value === "boolean" ? value : fallback);

function parseChoice(raw: Partial<SourceChoice> | null | undefined): SourceChoice {
  return { on: bool(raw?.on, true), id: typeof raw?.id === "string" && raw.id ? raw.id : null };
}

export function loadSourceChoices(): SourceChoices {
  let raw: Partial<SourceChoices> | null = null;
  try {
    raw = JSON.parse(readSetting(SOURCES_KEY) ?? "null") as Partial<SourceChoices> | null;
  } catch {
    // Unreadable choices become the defaults.
  }
  const gain = raw?.micGainDb;
  return {
    screen: parseChoice(raw?.screen),
    mic: parseChoice(raw?.mic),
    camera: parseChoice(raw?.camera),
    systemAudio: bool(raw?.systemAudio, true),
    micGainDb: typeof gain === "number" && Math.abs(gain) <= MIC_GAIN_LIMIT_DB ? gain : 0,
  };
}

export function saveSourceChoices(choices: SourceChoices) {
  writeSetting(SOURCES_KEY, JSON.stringify(choices));
}

/**
 * The device to use now: the user's pick if connected, else the one in use,
 * else the default. Null when the source is off or nothing is connected.
 */
export function resolveSource(
  choice: SourceChoice,
  current: string | null,
  available: readonly { id: string }[],
  fallback: string | null,
): string | null {
  if (!choice.on) return null;
  const connected = (id: string | null) => id !== null && available.some((device) => device.id === id);
  if (connected(choice.id)) return choice.id;
  return connected(current) ? current : fallback;
}
