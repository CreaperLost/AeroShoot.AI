import { create } from "zustand";
import {
  CameraBubbleSettings,
  CanvasSettings,
  CaptureSource,
  CameraDevice,
  CameraFormat,
  AudioDevice,
  EditLayout,
  canvasFromLayout,
  cameraFromLayout,
} from "../lib/types";
import {
  CameraQuality,
  CameraResolution,
  effectiveCameraQuality,
  loadCameraQuality,
  loadRecordingQuality,
  Resolution,
  saveCameraQuality,
  saveRecordingQuality,
} from "../lib/recordingQuality";

import {
  COUNTDOWN_SECONDS,
  loadModeSettings,
  loadRecordingMode,
  MODE_PRESETS,
  RecordingMode,
  saveModeSettings,
  saveRecordingMode,
} from "../lib/recordingMode";

interface SettingsStore {
  /** Tutorial or gaming; each keeps its own quality, tracking and countdown. */
  mode: RecordingMode;
  /** Page Up / Page Down control recording from any app (Windows). */
  hotkeys: boolean;
  selectedSourceId: string | null;
  availableSourceFallbackId: string | null;
  selectedCameraId: string | null;
  selectedMicId: string | null;
  captureSystemAudio: boolean;
  fps: number;
  resolution: Resolution;
  /** Screen video bitrate in Mbps (10, 20 or 30). */
  videoBitrateMbps: number;
  /** Camera video, recorded as its own track with its own settings. */
  cameraResolution: CameraResolution;
  cameraFps: number;
  cameraBitrateMbps: number;
  /** Native modes per camera ID, from the last device listing. */
  cameraFormats: Record<string, CameraFormat[] | undefined>;
  cameraBubble: CameraBubbleSettings;
  canvas: CanvasSettings;
  selectionsReady: boolean;
  projectName: string;
  projectDir: string | null;
  createdProjectPath: string | null;
  layoutOwnedByProject: boolean;
  /// Microphone gain in decibels applied to the mic track on the native
  /// side and shown on the live meters. Clamped to ±24 dB; 0 = unity.
  micGainDb: number;
  /** Log pointer motion and clicks during screen recordings. On by default. */
  captureMouse: boolean;
  /**
   * Log keyboard shortcuts and typing activity (never typed text) during
   * screen recordings. On by default.
   */
  captureKeyboard: boolean;
  /** Seconds of countdown before recording begins: 0 (off), 3 or 5. */
  countdownSeconds: number;

  setProjectName: (name: string) => void;
  setProjectDir: (dir: string | null) => void;
  setCreatedProjectPath: (path: string | null) => void;
  setSelectedSourceId: (id: string | null) => void;
  setSelectedCameraId: (id: string | null) => void;
  setSelectedMicId: (id: string | null) => void;
  setCaptureSystemAudio: (enabled: boolean) => void;
  setMode: (mode: RecordingMode) => void;
  setHotkeys: (enabled: boolean) => void;
  setFps: (fps: number) => void;
  setResolution: (res: Resolution) => void;
  setVideoBitrateMbps: (mbps: number) => void;
  setCameraResolution: (resolution: CameraResolution) => void;
  setCameraFps: (fps: number) => void;
  setCameraBitrateMbps: (mbps: number) => void;
  setMicGainDb: (gainDb: number) => void;
  setCaptureMouse: (enabled: boolean) => void;
  setCaptureKeyboard: (enabled: boolean) => void;
  setCountdownSeconds: (seconds: number) => void;
  updateCameraBubble: (settings: Partial<CameraBubbleSettings>) => void;
  updateCanvas: (settings: Partial<CanvasSettings>) => void;
  hydrateLayout: (layout: EditLayout) => void;
  reconcileSelections: (
    sources: CaptureSource[],
    cameras: CameraDevice[],
    mics: AudioDevice[],
  ) => void;
}

const initialQuality = loadRecordingQuality();
const initialCameraQuality = loadCameraQuality();

const CAPTURE_MOUSE_KEY = "aeroshoot.captureMouse";
const HOTKEYS_KEY = "aeroshoot.hotkeys";
const CAPTURE_KEYBOARD_KEY = "aeroshoot.captureKeyboard";

/** A remembered on/off choice. */
function loadEnabled(key: string, fallback = true): boolean {
  try {
    const stored = localStorage.getItem(key);
    return stored === null ? fallback : stored !== "false";
  } catch {
    return fallback;
  }
}

function saveEnabled(key: string, enabled: boolean) {
  try {
    localStorage.setItem(key, String(enabled));
  } catch {
    // Storage can be unavailable; the choice still applies for this session.
  }
}

function saveCamera(state: SettingsStore) {
  saveCameraQuality({
    resolution: state.cameraResolution,
    fps: state.cameraFps,
    bitrateMbps: state.cameraBitrateMbps,
  });
}

export { COUNTDOWN_SECONDS };
const COUNTDOWN_KEY = "aeroshoot.countdownSeconds";
const DEFAULT_COUNTDOWN_SECONDS = 3;

export function loadCountdownSeconds(): number {
  try {
    const stored = localStorage.getItem(COUNTDOWN_KEY);
    const seconds = stored === null ? Number.NaN : Number(stored);
    return (COUNTDOWN_SECONDS as readonly number[]).includes(seconds) ? seconds : DEFAULT_COUNTDOWN_SECONDS;
  } catch {
    return DEFAULT_COUNTDOWN_SECONDS;
  }
}

function saveCountdownSeconds(seconds: number) {
  try {
    localStorage.setItem(COUNTDOWN_KEY, String(seconds));
  } catch {
    // Storage can be unavailable; the choice still applies for this session.
  }
}

export const useSettingsStore = create<SettingsStore>((set, get) => ({
  mode: loadRecordingMode(),
  hotkeys: loadEnabled(HOTKEYS_KEY, MODE_PRESETS[loadRecordingMode()].hotkeys),
  selectedSourceId: null,
  availableSourceFallbackId: null,
  selectedCameraId: null,
  selectedMicId: null,
  captureSystemAudio: true,
  fps: initialQuality.fps,
  resolution: initialQuality.resolution,
  videoBitrateMbps: initialQuality.videoBitrateMbps,
  cameraResolution: initialCameraQuality.resolution,
  cameraFormats: {},
  cameraFps: initialCameraQuality.fps,
  cameraBitrateMbps: initialCameraQuality.bitrateMbps,
  selectionsReady: false,
  projectName: "",
  projectDir: null,
  createdProjectPath: null,
  layoutOwnedByProject: false,
  micGainDb: 0,
  captureMouse: loadEnabled(CAPTURE_MOUSE_KEY),
  captureKeyboard: loadEnabled(CAPTURE_KEYBOARD_KEY),
  countdownSeconds: loadCountdownSeconds(),

  setProjectName: (projectName) => set({ projectName }),
  setProjectDir: (projectDir) => set({ projectDir }),
  setCreatedProjectPath: (createdProjectPath) => set({ createdProjectPath }),

  cameraBubble: {
    enabled: true,
    shape: "rect",
    size: "md",
    position: "bottom-right",
    customX: 80,
    customY: 80,
    borderColor: "#6366f1",
    borderWidth: 3,
    mirror: true,
    shadow: false,
  },

  canvas: {
    backgroundType: "gradient",
    colorStart: "#312e81",
    colorEnd: "#0f172a",
    paddingPx: 32,
    cornerRadiusPx: 16,
    shadowBlurPx: 24,
    shadowOpacity: 0.5,
    aspectRatio: "16:9",
  },

  setSelectedSourceId: (id) => set({ selectedSourceId: id }),
  setSelectedCameraId: (id) => set({ selectedCameraId: id }),
  setSelectedMicId: (id) => set({ selectedMicId: id }),
  setCaptureSystemAudio: (enabled) => set({ captureSystemAudio: enabled }),
  setMode: (mode) => {
    const state = get();
    if (mode === state.mode) return;
    saveModeSettings(state.mode, {
      screen: { fps: state.fps, resolution: state.resolution, videoBitrateMbps: state.videoBitrateMbps },
      camera: {
        resolution: state.cameraResolution,
        fps: state.cameraFps,
        bitrateMbps: state.cameraBitrateMbps,
      },
      captureMouse: state.captureMouse,
      captureKeyboard: state.captureKeyboard,
      countdownSeconds: state.countdownSeconds,
      hotkeys: state.hotkeys,
    });
    const next = loadModeSettings(mode);
    set({
      mode,
      ...next.screen,
      cameraResolution: next.camera.resolution,
      cameraFps: next.camera.fps,
      cameraBitrateMbps: next.camera.bitrateMbps,
    });
    saveRecordingMode(mode);
    saveRecordingQuality(next.screen);
    saveCameraQuality(next.camera);
    state.setCaptureMouse(next.captureMouse);
    state.setCaptureKeyboard(next.captureKeyboard);
    state.setCountdownSeconds(next.countdownSeconds);
    state.setHotkeys(next.hotkeys);
  },
  setHotkeys: (hotkeys) => {
    set({ hotkeys });
    saveEnabled(HOTKEYS_KEY, hotkeys);
  },
  setFps: (fps) => {
    set({ fps });
    saveRecordingQuality(get());
  },
  setResolution: (resolution) => {
    set({ resolution });
    saveRecordingQuality(get());
  },
  setVideoBitrateMbps: (videoBitrateMbps) => {
    set({ videoBitrateMbps });
    saveRecordingQuality(get());
  },
  setCameraResolution: (cameraResolution) => {
    set({ cameraResolution });
    saveCamera(get());
  },
  setCameraFps: (cameraFps) => {
    set({ cameraFps });
    saveCamera(get());
  },
  setCameraBitrateMbps: (cameraBitrateMbps) => {
    set({ cameraBitrateMbps });
    saveCamera(get());
  },
  setMicGainDb: (micGainDb) => {
    const clamped = Math.max(-24, Math.min(24, micGainDb));
    set({ micGainDb: clamped });
  },
  setCaptureMouse: (captureMouse) => {
    set({ captureMouse });
    saveEnabled(CAPTURE_MOUSE_KEY, captureMouse);
  },
  setCaptureKeyboard: (captureKeyboard) => {
    set({ captureKeyboard });
    saveEnabled(CAPTURE_KEYBOARD_KEY, captureKeyboard);
  },
  setCountdownSeconds: (countdownSeconds) => {
    set({ countdownSeconds });
    saveCountdownSeconds(countdownSeconds);
  },
  updateCameraBubble: (settings) =>
    set((state) => ({ cameraBubble: { ...state.cameraBubble, ...settings } })),
  updateCanvas: (settings) =>
    set((state) => ({ canvas: { ...state.canvas, ...settings } })),
  hydrateLayout: (layout) =>
    set({
      canvas: canvasFromLayout(layout),
      cameraBubble: cameraFromLayout(layout),
      layoutOwnedByProject: true,
    }),

  reconcileSelections: (sources, cameras, mics) => {
    const state = get();
    const safeSources = Array.isArray(sources)
      ? sources.filter((source) => typeof source?.id === "string" && source.id.length > 0)
      : [];
    const safeCameras = Array.isArray(cameras)
      ? cameras.filter((camera) => typeof camera?.id === "string" && camera.id.length > 0)
      : [];
    const safeMics = Array.isArray(mics)
      ? mics.filter((mic) => typeof mic?.id === "string" && mic.id.length > 0)
      : [];

    const sourceIds = new Set(safeSources.map((s) => s.id));
    const cameraIds = new Set(safeCameras.map((c) => c.id));
    const micIds = new Set(safeMics.map((m) => m.id));

    const nextSourceId =
      state.selectedSourceId && sourceIds.has(state.selectedSourceId)
        ? state.selectedSourceId
        : state.selectionsReady && state.selectedSourceId === null
          ? null
          : safeSources.find((s) => s.sourceType === "display")?.id ?? safeSources[0]?.id ?? null;

    const nextCameraId =
      state.selectedCameraId && cameraIds.has(state.selectedCameraId)
        ? state.selectedCameraId
        : safeCameras.find((c) => c.isDefault)?.id ?? safeCameras[0]?.id ?? null;

    const nextMicId =
      state.selectedMicId && micIds.has(state.selectedMicId)
        ? state.selectedMicId
        : state.selectionsReady && state.selectedMicId === null
          ? null
          : safeMics.find((m) => m.isDefault)?.id ?? safeMics[0]?.id ?? null;

    set({
      selectedSourceId: nextSourceId,
      availableSourceFallbackId: safeSources.find((s) => s.sourceType === "display")?.id ?? safeSources[0]?.id ?? null,
      selectedCameraId: nextCameraId,
      cameraFormats: Object.fromEntries(safeCameras.map((camera) => [camera.id, camera.formats])),
      selectedMicId: nextMicId,
      cameraBubble: {
        ...state.cameraBubble,
        enabled: safeCameras.length === 0 ? false : state.cameraBubble.enabled,
      },
      selectionsReady:
        Array.isArray(sources) && Array.isArray(cameras) && Array.isArray(mics),
    });
  },
}));

/** The selected camera's native modes; undefined when unknown. */
export function selectedCameraFormats(state: SettingsStore): CameraFormat[] | undefined {
  return state.selectedCameraId ? state.cameraFormats[state.selectedCameraId] : undefined;
}

/** The chosen camera quality, lowered to what the selected camera delivers. */
export function selectCameraQuality(state: SettingsStore): CameraQuality {
  return effectiveCameraQuality(selectedCameraFormats(state), {
    resolution: state.cameraResolution,
    fps: state.cameraFps,
    bitrateMbps: state.cameraBitrateMbps,
  });
}
