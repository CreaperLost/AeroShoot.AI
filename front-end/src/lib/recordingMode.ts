import {
  CameraQuality,
  DEFAULT_CAMERA_QUALITY,
  DEFAULT_QUALITY,
  parseCameraQuality,
  parseRecordingQuality,
  RecordingQuality,
} from "./recordingQuality";

/** What is being recorded. Each mode starts from a preset and keeps its own settings. */
export const RECORDING_MODES = ["tutorial", "gaming"] as const;
export type RecordingMode = (typeof RECORDING_MODES)[number];

export const COUNTDOWN_SECONDS = [0, 3, 5] as const;

/** The settings a mode decides; sources, names and folders are shared. */
export interface ModeSettings {
  screen: RecordingQuality;
  camera: CameraQuality;
  captureMouse: boolean;
  captureKeyboard: boolean;
  countdownSeconds: number;
  /** Page Up / Page Down control recording from any app (Windows). */
  hotkeys: boolean;
}

export const MODE_PRESETS: Record<RecordingMode, ModeSettings> = {
  tutorial: {
    screen: DEFAULT_QUALITY,
    camera: DEFAULT_CAMERA_QUALITY,
    captureMouse: true,
    captureKeyboard: true,
    countdownSeconds: 3,
    // Page Up and Page Down are for scrolling here.
    hotkeys: false,
  },
  gaming: {
    screen: { fps: 60, resolution: "1080p", videoBitrateMbps: 30 },
    camera: DEFAULT_CAMERA_QUALITY,
    // System-wide input hooks sit in the path of every mouse report, and the
    // editor's click zooms have no use in gameplay.
    captureMouse: false,
    captureKeyboard: false,
    // Time to switch back to the game.
    countdownSeconds: 5,
    hotkeys: true,
  },
};

const MODE_KEY = "aeroshoot.recordingMode";
const settingsKey = (mode: RecordingMode) => `aeroshoot.modeSettings.${mode}`;

export function loadRecordingMode(): RecordingMode {
  try {
    return localStorage.getItem(MODE_KEY) === "gaming" ? "gaming" : "tutorial";
  } catch {
    return "tutorial";
  }
}

export function saveRecordingMode(mode: RecordingMode) {
  try {
    localStorage.setItem(MODE_KEY, mode);
  } catch {
    // Storage can be unavailable; the choice still applies for this session.
  }
}

/** The settings last used in `mode`, or its preset the first time. */
export function loadModeSettings(mode: RecordingMode): ModeSettings {
  const preset = MODE_PRESETS[mode];
  try {
    const raw = JSON.parse(localStorage.getItem(settingsKey(mode)) ?? "null") as Partial<ModeSettings> | null;
    return {
      screen: parseRecordingQuality(raw?.screen, preset.screen),
      camera: parseCameraQuality(raw?.camera, preset.camera),
      captureMouse: typeof raw?.captureMouse === "boolean" ? raw.captureMouse : preset.captureMouse,
      captureKeyboard: typeof raw?.captureKeyboard === "boolean" ? raw.captureKeyboard : preset.captureKeyboard,
      countdownSeconds: (COUNTDOWN_SECONDS as readonly unknown[]).includes(raw?.countdownSeconds)
        ? (raw?.countdownSeconds as number)
        : preset.countdownSeconds,
      hotkeys: typeof raw?.hotkeys === "boolean" ? raw.hotkeys : preset.hotkeys,
    };
  } catch {
    return preset;
  }
}

export function saveModeSettings(mode: RecordingMode, settings: ModeSettings) {
  try {
    localStorage.setItem(settingsKey(mode), JSON.stringify(settings));
  } catch {
    // Storage can be unavailable; the choice still applies for this session.
  }
}
