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
import { hostPlatform } from "../lib/platform";
import { readSetting, writeSetting } from "../lib/settingsStorage";
import {
  loadSourceChoices,
  MIC_GAIN_LIMIT_DB,
  resolveSource,
  saveSourceChoices,
  SourceChoices,
} from "../lib/sourceChoices";

interface SettingsStore {
  /** Tutorial or gaming; each keeps its own quality, tracking and countdown. */
  mode: RecordingMode;
  /** Page Up / Page Down control recording from any app (Windows). */
  hotkeys: boolean;
  /** In gaming mode, the NVIDIA app records the game instead of AeroShoot. */
  nvidiaGameplay: boolean;
  selectedSourceId: string | null;
  availableSourceFallbackId: string | null;
  selectedCameraId: string | null;
  selectedMicId: string | null;
  /** What the user picked, even while a device is off or unplugged. Saved. */
  sourceChoices: SourceChoices;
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
  setNvidiaGameplay: (enabled: boolean) => void;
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
const NVIDIA_GAMEPLAY_KEY = "aeroshoot.nvidiaGameplay";
const CAPTURE_KEYBOARD_KEY = "aeroshoot.captureKeyboard";

/** A remembered on/off choice. */
function loadEnabled(key: string, fallback = true): boolean {
  const stored = readSetting(key);
  return stored === null ? fallback : stored !== "false";
}

function saveEnabled(key: string, enabled: boolean) {
  writeSetting(key, String(enabled));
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
  const stored = readSetting(COUNTDOWN_KEY);
  const seconds = stored === null ? Number.NaN : Number(stored);
  return (COUNTDOWN_SECONDS as readonly number[]).includes(seconds) ? seconds : DEFAULT_COUNTDOWN_SECONDS;
}

function saveCountdownSeconds(seconds: number) {
  writeSetting(COUNTDOWN_KEY, String(seconds));
}

const PROJECT_NAME_KEY = "aeroshoot.projectName";
export const PROJECT_NAME_MAX_LENGTH = 80;
const PROJECT_NAME_SAVE_DELAY_MS = 400;
let projectNameTimer: ReturnType<typeof setTimeout> | undefined;

function loadProjectName(): string {
  const stored = readSetting(PROJECT_NAME_KEY) ?? "";
  return stored.length <= PROJECT_NAME_MAX_LENGTH ? stored : "";
}

/** Save a project name still waiting for a pause in typing. */
export function flushProjectName() {
  if (projectNameTimer === undefined) return;
  clearTimeout(projectNameTimer);
  projectNameTimer = undefined;
  const { projectName } = useSettingsStore.getState();
  if (projectName.length <= PROJECT_NAME_MAX_LENGTH) writeSetting(PROJECT_NAME_KEY, projectName);
}

/**
 * Stop remembering a name once a recording has used it: a second recording
 * with the same name is refused, so it must not come back after a restart.
 */
export function forgetUsedProjectName() {
  clearTimeout(projectNameTimer);
  projectNameTimer = undefined;
  writeSetting(PROJECT_NAME_KEY, "");
}

const initialSources = loadSourceChoices();

export const useSettingsStore = create<SettingsStore>((set, get) => ({
  mode: loadRecordingMode(),
  hotkeys: loadEnabled(HOTKEYS_KEY, MODE_PRESETS[loadRecordingMode()].hotkeys),
  nvidiaGameplay: loadEnabled(NVIDIA_GAMEPLAY_KEY, false),
  selectedSourceId: null,
  availableSourceFallbackId: null,
  selectedCameraId: null,
  selectedMicId: null,
  sourceChoices: initialSources,
  captureSystemAudio: initialSources.systemAudio,
  fps: initialQuality.fps,
  resolution: initialQuality.resolution,
  videoBitrateMbps: initialQuality.videoBitrateMbps,
  cameraResolution: initialCameraQuality.resolution,
  cameraFormats: {},
  cameraFps: initialCameraQuality.fps,
  cameraBitrateMbps: initialCameraQuality.bitrateMbps,
  selectionsReady: false,
  projectName: loadProjectName(),
  projectDir: null,
  createdProjectPath: null,
  layoutOwnedByProject: false,
  micGainDb: initialSources.micGainDb,
  captureMouse: loadEnabled(CAPTURE_MOUSE_KEY),
  captureKeyboard: loadEnabled(CAPTURE_KEYBOARD_KEY),
  countdownSeconds: loadCountdownSeconds(),

  setProjectName: (projectName) => {
    set({ projectName });
    clearTimeout(projectNameTimer);
    projectNameTimer = setTimeout(flushProjectName, PROJECT_NAME_SAVE_DELAY_MS);
  },
  setProjectDir: (projectDir) => set({ projectDir }),
  setCreatedProjectPath: (createdProjectPath) => set({ createdProjectPath }),

  cameraBubble: {
    enabled: initialSources.camera.on,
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

  setSelectedSourceId: (id) => {
    set({ selectedSourceId: id });
    const { screen } = get().sourceChoices;
    choose({ screen: { on: id !== null, id: id ?? screen.id } });
  },
  setSelectedCameraId: (id) => {
    set({ selectedCameraId: id });
    choose({ camera: { ...get().sourceChoices.camera, id } });
  },
  setSelectedMicId: (id) => {
    set({ selectedMicId: id });
    const { mic } = get().sourceChoices;
    choose({ mic: { on: id !== null, id: id ?? mic.id } });
  },
  setCaptureSystemAudio: (enabled) => {
    set({ captureSystemAudio: enabled });
    choose({ systemAudio: enabled });
  },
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
  setNvidiaGameplay: (nvidiaGameplay) => {
    set({ nvidiaGameplay });
    saveEnabled(NVIDIA_GAMEPLAY_KEY, nvidiaGameplay);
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
    if (!Number.isFinite(micGainDb)) return;
    const clamped = Math.max(-MIC_GAIN_LIMIT_DB, Math.min(MIC_GAIN_LIMIT_DB, micGainDb));
    set({ micGainDb: clamped });
    choose({ micGainDb: clamped });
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
  updateCameraBubble: (settings) => {
    set((state) => ({ cameraBubble: { ...state.cameraBubble, ...settings } }));
    if (settings.enabled !== undefined) {
      choose({ camera: { ...get().sourceChoices.camera, on: settings.enabled } });
    }
  },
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

    // Falling back to another device is not the user's choice, so it is not saved.
    const { screen, camera, mic } = state.sourceChoices;
    const sourceFallbackId = safeSources.find((s) => s.sourceType === "display")?.id ?? safeSources[0]?.id ?? null;
    const nextSourceId = resolveSource(screen, state.selectedSourceId, safeSources, sourceFallbackId);
    const nextCameraId = resolveSource(
      { ...camera, on: true },
      state.selectedCameraId,
      safeCameras,
      safeCameras.find((c) => c.isDefault)?.id ?? safeCameras[0]?.id ?? null,
    );
    const nextMicId = resolveSource(
      mic,
      state.selectedMicId,
      safeMics,
      safeMics.find((m) => m.isDefault)?.id ?? safeMics[0]?.id ?? null,
    );

    set({
      selectedSourceId: nextSourceId,
      availableSourceFallbackId: sourceFallbackId,
      selectedCameraId: nextCameraId,
      cameraFormats: Object.fromEntries(safeCameras.map((camera) => [camera.id, camera.formats])),
      selectedMicId: nextMicId,
      cameraBubble: {
        ...state.cameraBubble,
        enabled: safeCameras.length > 0 && camera.on,
      },
      selectionsReady:
        Array.isArray(sources) && Array.isArray(cameras) && Array.isArray(mics),
    });
  },
}));

/** Remember and save a change to what is recorded. */
function choose(change: Partial<SourceChoices>) {
  const sourceChoices = { ...useSettingsStore.getState().sourceChoices, ...change };
  useSettingsStore.setState({ sourceChoices });
  saveSourceChoices(sourceChoices);
}

if (typeof window !== "undefined") window.addEventListener("pagehide", flushProjectName);

/** The NVIDIA app records the game: gaming mode on Windows, when turned on. */
export function selectNvidiaGameplay(state: SettingsStore): boolean {
  return state.mode === "gaming" && state.nvidiaGameplay && hostPlatform === "windows";
}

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
