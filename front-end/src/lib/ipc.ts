import {
  StopRecordingResult,
  PreviewStatus,
  PreviewViewport,
  PreviewHitMode,
  CaptureSource,
  CameraDevice,
  AudioDevice,
  SessionState,
  PermissionBundle,
  PermissionState,
  MouseTelemetryPermission,
  EditLayout,
} from "./types";

/** Page Up ("record") starts, pauses and resumes; Page Down stops. */
export type RecordingHotkey = "record" | "stop";

declare global {
  interface Window {
    __TAURI_INTERNALS__?: unknown;
    __TAURI__?: unknown;
  }
}

export const isTauriEnvironment = (): boolean => {
  return typeof window !== "undefined" && (Boolean(window.__TAURI_INTERNALS__) || Boolean(window.__TAURI__));
};

export interface NvidiaRecorderCheck {
  shortcut: string;
  folder: string;
  /** The frame rate the gameplay gets, set by NVIDIA's. */
  fps: number;
  warning?: string | null;
}

export interface GameplayImportStatus {
  state: "idle" | "waiting" | "aligning" | "converting" | "done" | "failed";
  /** 0 to 1, while converting. */
  progress: number;
  projectPath?: string | null;
  videoPath?: string | null;
  error?: string | null;
  warnings: string[];
}

// Generic invoker that uses Tauri invoke when available or falls back to synthetic data
async function invokeTauri<T>(cmd: string, args?: Record<string, unknown>): Promise<T> {
  if (isTauriEnvironment()) {
    try {
      const { invoke } = await import("@tauri-apps/api/core");
      return await invoke<T>(cmd, args);
    } catch (err) {
      console.warn(`[Tauri IPC] Failed invoking ${cmd}:`, err);
      throw err;
    }
  }

  // Emulated synthetic backend for browser dev environment
  return emulateCommand<T>(cmd, args);
}

const ALL_AUTHORIZED: PermissionBundle = {
  screenRecording: "authorized",
  camera: "authorized",
  microphone: "authorized",
};

/**
 * Best-effort normalization from whatever the native bridge returns into our
 * typed `PermissionBundle`. Today the Rust side returns three booleans; once
 * it returns the typed bundle this function is a no-op.
 */
function normalizePermissionBundle(raw: unknown): PermissionBundle {
  if (!raw || typeof raw !== "object") {
    return { screenRecording: "unknown", camera: "unknown", microphone: "unknown" };
  }
  const r = raw as Record<string, unknown>;

  const toState = (value: unknown): PermissionState => {
    if (typeof value === "string") {
      switch (value) {
        case "notDetermined":
        case "authorized":
        case "denied":
        case "restricted":
        case "unknown":
          return value;
      }
    }
    if (typeof value === "boolean") {
      return value ? "authorized" : "denied";
    }
    if (typeof value === "number") {
      switch (value) {
        case 1:
          return "notDetermined";
        case 2:
          return "authorized";
        case 3:
          return "denied";
        case 4:
          return "restricted";
        default:
          return "unknown";
      }
    }
    return "unknown";
  };

  return {
    screenRecording: toState(r.screenRecording ?? r.screen_recording),
    camera: toState(r.camera),
    microphone: toState(r.microphone),
  };
}

/**
 * Mouse telemetry is a boolean pair. Do not run it through
 * `normalizePermissionBundle` — that path is screen/camera/microphone.
 */
function normalizeMouseTelemetryPermission(raw: unknown): MouseTelemetryPermission {
  if (!raw || typeof raw !== "object") {
    return { supported: false, authorized: false };
  }
  const r = raw as Record<string, unknown>;
  if ("screenRecording" in r || "screen_recording" in r) {
    return { supported: false, authorized: false };
  }
  return {
    supported: r.supported === true,
    authorized: r.authorized === true,
  };
}

export function getRealDisplays(): CaptureSource[] {
  if (typeof window === "undefined" || typeof window.screen === "undefined") {
    return [];
  }

  const dpr = window.devicePixelRatio || 1;
  const width = Math.round(window.screen.width * dpr);
  const height = Math.round(window.screen.height * dpr);

  return [
    {
      id: "display-primary",
      name: `Main Display (${width} × ${height})`,
      sourceType: "display",
      width: width || 1920,
      height: height || 1080,
    },
  ];
}

export async function getBrowserDevices(): Promise<{ cameras: CameraDevice[]; mics: AudioDevice[] }> {
  try {
    if (typeof navigator !== "undefined" && navigator.mediaDevices?.enumerateDevices) {
      let devices = await navigator.mediaDevices.enumerateDevices();

      // Modern browsers conceal hardware device labels until media permissions are requested.
      // If hardware devices are present but have blank labels, trigger a silent probe to reveal real OS names.
      const hasBlankLabels = devices.some(
        (d) => (d.kind === "videoinput" || d.kind === "audioinput") && !d.label
      );

      if (hasBlankLabels && navigator.mediaDevices.getUserMedia) {
        try {
          const probeStream = await navigator.mediaDevices
            .getUserMedia({ video: true, audio: true })
            .catch(async () => {
              return await navigator.mediaDevices.getUserMedia({ video: true }).catch(async () => {
                return await navigator.mediaDevices.getUserMedia({ audio: true }).catch(() => null);
              });
            });

          if (probeStream) {
            probeStream.getTracks().forEach((track) => track.stop());
            devices = await navigator.mediaDevices.enumerateDevices();
          }
        } catch (permErr) {
          console.warn("[IPC] Media permissions probe skipped or denied:", permErr);
        }
      }

      // Filter and deduplicate real camera hardware
      const rawCameras = devices.filter((d) => d.kind === "videoinput");
      const cameras: CameraDevice[] = [];
      const seenCamIds = new Set<string>();

      rawCameras.forEach((d, idx) => {
        const id = d.deviceId || `camera-${idx}`;
        if (seenCamIds.has(id)) return;
        seenCamIds.add(id);

        let name = d.label.trim();
        if (!name) {
          name = idx === 0 ? "Default Camera (Built-in)" : `Camera ${idx + 1}`;
        }
        cameras.push({
          id,
          name,
          isDefault: idx === 0,
        });
      });

      // Filter and deduplicate real microphone hardware
      const rawMics = devices.filter((d) => d.kind === "audioinput");
      const mics: AudioDevice[] = [];
      const seenMicIds = new Set<string>();

      rawMics.forEach((d, idx) => {
        const id = d.deviceId || `mic-${idx}`;
        if (seenMicIds.has(id)) return;
        seenMicIds.add(id);

        let name = d.label.trim();
        if (!name) {
          name = idx === 0 ? "Default Microphone" : `Microphone ${idx + 1}`;
        }
        mics.push({
          id,
          name,
          isDefault: idx === 0,
        });
      });

      return { cameras, mics };
    }
  } catch (e) {
    console.warn("[IPC] Browser device enumeration error:", e);
  }
  return { cameras: [], mics: [] };
}

// Emulation layer
let mockSessionState: SessionState = "idle";
let mockSessionStartUs = 0;

async function emulateCommand<T>(cmd: string, args?: Record<string, unknown>): Promise<T> {
  console.log(`[Synthetic Backend] ${cmd}`, args);

  switch (cmd) {
    case "list_capture_sources":
      return Promise.resolve(getRealDisplays() as unknown as T);

    case "list_devices": {
      const devices = await getBrowserDevices();
      return devices as unknown as T;
    }

    case "start_recording":
      mockSessionState = "recording";
      mockSessionStartUs = Date.now() * 1000;
      return Promise.resolve({
        sessionId: "sess-" + Math.random().toString(36).substring(2, 9),
        state: mockSessionState,
        startedAtUs: mockSessionStartUs,
      } as unknown as T);

    case "pause_recording":
      mockSessionState = "paused";
      return Promise.resolve({ state: mockSessionState } as unknown as T);

    case "resume_recording":
      mockSessionState = "recording";
      return Promise.resolve({ state: mockSessionState } as unknown as T);

    case "capture_preview_configure":
      return Promise.resolve(undefined as unknown as T);

    case "open_project":
    case "close_project":
    case "project_rename":
    case "project_segments":
    case "project_waveform":
    case "project_zoom_suggestions":
    case "project_zoom_accept":
    case "project_zoom_dismiss":
    case "project_zoom_update":
    case "project_zoom_add":
    case "project_zoom_delete":
    case "project_layout_update":
    case "project_ripple_cuts":
    case "detect_silence":
    case "project_undo":
    case "project_redo":
    case "playback_status":
    case "playback_play":
    case "playback_pause":
    case "playback_seek":
    case "preview_attach":
    case "preview_layout":
    case "preview_present_fixed":
    case "preview_present_fixture":
    case "preview_status":
    case "preview_hit_test":
    case "preview_detach":
    case "media_interop_status":
    case "media_run_parity":
    case "export_start":
    case "export_status":
    case "export_cancel":
      throw new Error("Opening real projects requires the desktop app.");

    case "stop_recording":
      mockSessionState = "completed";
      return Promise.resolve({
        projectPath: "",
        sessionId: "sess-completed",
        state: mockSessionState,
        durationUs: 0,
      } as unknown as T);

    case "get_session_status":
      return Promise.resolve({
        state: mockSessionState,
        elapsedUs: mockSessionState === "recording" ? Date.now() * 1000 - mockSessionStartUs : 0,
        droppedFrames: 0,
        audioBufferUnderflows: 0,
      } as unknown as T);

    case "mouse_telemetry_permission":
      return { supported: false, authorized: false } as T;

    case "get_permission_status":
      return Promise.resolve(ALL_AUTHORIZED as unknown as T);

    case "request_capture_permissions":
      return Promise.resolve(ALL_AUTHORIZED as unknown as T);

    case "open_system_privacy_settings": {
      const pane = (args?.pane as string) || "ScreenCapture";
      if (typeof window !== "undefined") {
        try {
          window.open(`x-apple.systempreferences:com.apple.preference.security?Privacy_${pane}`);
        } catch {
          // ignore
        }
      }
      return Promise.resolve({ opened: true } as unknown as T);
    }

    case "get_default_projects_dir":
      return Promise.resolve("Documents/AeroShootRec" as unknown as T);

    case "pick_project_folder":
      throw new Error("Opening a project folder requires the desktop app.");

    case "pick_save_directory":
      throw new Error("Choosing a save location requires the desktop app.");

    case "pick_export_destination":
      throw new Error("Choosing an export destination requires the desktop app.");

    case "pick_wallpaper_source":
      throw new Error("Choosing a wallpaper file requires the desktop app.");

    case "studio_preview_attach":
      return Promise.resolve({
        attached: true,
        windowLabel: args?.windowLabel ?? null,
        generation: 1,
        layoutRevision: 0,
        arrangement: "child_overlay",
        supported: false,
        presentedKind: "none",
        copiesPerPresent: 1,
        copies: 0,
        presentedBytes: 0,
        backingScale: 1,
        physical: null,
        visible: true,
        occluded: false,
        hitMode: args?.hitMode ?? "consume",
        diagnostics: [],
      } as unknown as T);

    case "studio_preview_layout":
    case "studio_preview_status":
    case "studio_preview_detach":
      return Promise.resolve({
        attached: true,
        windowLabel: "main",
        generation: 1,
        layoutRevision: 0,
        arrangement: "child_overlay",
        supported: false,
        presentedKind: "none",
        copiesPerPresent: 1,
        copies: 0,
        presentedBytes: 0,
        backingScale: 1,
        physical: null,
        visible: true,
        occluded: false,
        hitMode: "consume",
        diagnostics: [],
      } as unknown as T);

    case "set_window_title": {
      const title = args?.title as string | undefined;
      if (typeof document !== "undefined" && typeof title === "string") {
        document.title = title;
      }
      return Promise.resolve({} as T);
    }

    case "show_in_finder":
      console.log("[Synthetic] show_in_finder:", args?.path);
      return Promise.resolve({} as T);

    default:
      return Promise.resolve({} as T);
  }
}

// Exported high-level IPC functions
export const api = {
  listCaptureSources: async (): Promise<CaptureSource[]> => {
    if (isTauriEnvironment()) {
      try {
        const sources = await invokeTauri<CaptureSource[]>("list_capture_sources");
        return Array.isArray(sources) ? sources : [];
      } catch (err) {
        console.warn("[IPC] native source enumeration failed:", err);
        throw new Error(`Native source enumeration failed: ${String(err)}`);
      }
    }
    return getRealDisplays();
  },
  listDevices: async (): Promise<{ cameras: CameraDevice[]; mics: AudioDevice[] }> => {
    if (isTauriEnvironment()) {
      try {
        const devices = await invokeTauri<{ cameras: CameraDevice[]; mics: AudioDevice[] }>("list_devices");
        return {
          cameras: Array.isArray(devices?.cameras) ? devices.cameras : [],
          mics: Array.isArray(devices?.mics) ? devices.mics : [],
        };
      } catch (err) {
        console.warn("[IPC] native device enumeration failed:", err);
        throw new Error(`Native camera/microphone enumeration failed: ${String(err)}`);
      }
    }
    return getBrowserDevices();
  },
  /**
   * Input Monitoring preflight/request. Returns `{ supported, authorized }`
   * booleans — not a capture PermissionBundle.
   */
  mouseTelemetryPermission: async (request = false): Promise<MouseTelemetryPermission> => {
    const raw = await invokeTauri<unknown>("mouse_telemetry_permission", { request });
    return normalizeMouseTelemetryPermission(raw);
  },

  getPermissionStatus: async (): Promise<PermissionBundle> => {
    const raw = await invokeTauri<unknown>("get_permission_status");
    return normalizePermissionBundle(raw);
  },
  /**
   * Triggers the macOS permission flow for screen recording, camera, and
   * microphone. Resolves once all requested permissions have reached a
   * terminal state. Call it again after the user has visited System Settings
   * so the UI can refresh.
   */
  requestCapturePermissions: async (options?: {
    screen?: boolean;
    camera?: boolean;
    microphone?: boolean;
  }): Promise<PermissionBundle> => {
    const raw = await invokeTauri<unknown>("request_capture_permissions", {
      screen: options?.screen ?? true,
      camera: options?.camera ?? false,
      microphone: options?.microphone ?? false,
    });
    return normalizePermissionBundle(raw);
  },
  /**
   * Best-effort deep link into the matching pane of System Settings. The
   * Tauri command may not be registered yet — callers must `await` inside a
   * try/catch and fall back to inline instructions on failure.
   */
  openSystemPrivacySettings: (pane?: string): Promise<{ opened: boolean }> =>
    invokeTauri<{ opened: boolean }>("open_system_privacy_settings", { pane }),
  restartApp: (): Promise<void> => invokeTauri<void>("restart_app"),
  startRecording: (options: {
    // The native bridge requires a concrete source identifier (for example
    // `display:<CGDirectDisplayID>` on macOS), never a synthetic/null value.
    sourceId: string;
    captureScreen: boolean;
    cameraId?: string | null;
    micId?: string | null;
    captureSystemAudio: boolean;
    fps: number;
    resolution: string;
    layout?: EditLayout;
    projectName?: string;
    projectDir?: string;
    /** Camera track settings; used when a camera is recorded. */
    cameraWidth?: number;
    cameraHeight?: number;
    cameraFps?: number;
    cameraBitrateBps?: number;
    /** Microphone gain in decibels applied to the captured mic track.
     *  Omit / `undefined` when no mic is selected. */
    micGainDb?: number;
    /** Screen video bitrate in bits per second; omit for automatic. */
    videoBitrateBps?: number;
    /** Log pointer motion and clicks; the backend defaults to true. */
    captureMouse?: boolean;
    /** Log shortcuts and typing activity, never typed text; the backend defaults to true. */
    captureKeyboard?: boolean;
    /** Minimize AeroShoot and record without a live preview. */
    gameMode?: boolean;
    /** Let the NVIDIA app record the game instead of the screen (Windows). */
    nvidiaGameplay?: boolean;
    /** Countdown before recording begins; every source warms up during it. */
    startDelayMs?: number;
  }) =>
    invokeTauri<{
      sessionId: string;
      state: SessionState;
      startedAtUs: number;
      projectPath?: string;
    }>("start_recording", { options }),
  /** Register the global recording keys wanted right now (Windows). */
  setRecordingHotkeys: (record: boolean, stop: boolean): Promise<void> =>
    isTauriEnvironment() ? invokeTauri<void>("set_recording_hotkeys", { record, stop }) : Promise.resolve(),
  /** Hear global recording keys; returns the unsubscribe function. */
  onRecordingHotkey: async (handler: (action: RecordingHotkey) => void): Promise<() => void> => {
    if (!isTauriEnvironment()) return () => undefined;
    const { listen } = await import("@tauri-apps/api/event");
    return listen<RecordingHotkey>("recording-hotkey", (event) => handler(event.payload));
  },
  pauseRecording: () => invokeTauri<{ state: SessionState }>("pause_recording"),
  resumeRecording: () => invokeTauri<{ state: SessionState }>("resume_recording"),
  stopRecording: () => invokeTauri<StopRecordingResult>("stop_recording"),
  getSessionStatus: () =>
    invokeTauri<{
      state: SessionState;
      elapsedUs: number;
      droppedFrames: number;
      audioBufferUnderflows: number;
      gapsTotal: number;
      timestampRecordsDropped: number;
      lastRuntimeError?: { trackId: string; errorCode: number; message: string; recoverable: boolean };
      firstTerminalError?: { trackId: string; errorCode: number; message: string; recoverable: boolean };
      projectPath?: string;
      screenSamples: number;
      cameraSamples: number;
      systemAudioSamples: number;
      micSamples: number;
      systemAudioPeakDb?: number;
      micPeakDb?: number;
      screenLastSampleAgeMs?: number;
      cameraLastSampleAgeMs?: number;
      systemAudioLastSampleAgeMs?: number;
      micLastSampleAgeMs?: number;
      screenSegments: number;
      cameraSegments: number;
      systemAudioSegments: number;
      micSegments: number;
    }>("get_session_status"),
  /** How the NVIDIA app would record gameplay; rejects with why it cannot. */
  nvidiaRecorderCheck: () => invokeTauri<NvidiaRecorderCheck>("nvidia_recorder_check"),
  gameplayImportStatus: () => invokeTauri<GameplayImportStatus>("gameplay_import_status"),
  /** Ask for the gameplay video and add it; false when none was chosen. */
  gameplayImportChoose: (projectPath: string) =>
    invokeTauri<boolean>("gameplay_import_choose", { projectPath }),
  capturePreviewConfigure: (enabled: boolean, sourceId?: string, cameraId?: string, captureScreen = true, captureSystemAudio = false, micId?: string, micGainDb = 0) =>
    invokeTauri<void>("capture_preview_configure", { enabled, sourceId: sourceId ?? null, cameraId: cameraId ?? null, micId: micId ?? null, micGainDb, captureScreen, captureSystemAudio }),
  capturePreviewSetMicGain: (micGainDb: number) =>
    invokeTauri<void>("capture_preview_set_mic_gain", { micGainDb }),
  capturePreviewAudioLevels: () => invokeTauri<{ systemAudioPeakDb?: number; micPeakDb?: number }>("capture_preview_audio_levels"),
  studioPreviewAttach: (windowLabel: string, hitMode: PreviewHitMode = "consume") =>
    invokeTauri<PreviewStatus>("studio_preview_attach", { windowLabel, hitMode }),
  studioPreviewLayout: (viewport: PreviewViewport) =>
    invokeTauri<PreviewStatus>("studio_preview_layout", { viewport }),
  studioPreviewStatus: () => invokeTauri<PreviewStatus>("studio_preview_status"),
  studioPreviewDetach: () => invokeTauri<PreviewStatus>("studio_preview_detach"),
  getDefaultProjectsDir: () => invokeTauri<string>("get_default_projects_dir"),
  pickSaveDirectory: () => invokeTauri<string | null>("pick_save_directory"),
  showInFinder: (path: string): Promise<void> =>
    invokeTauri<void>("show_in_finder", { path }),
  setWindowTitle: async (title: string): Promise<void> => {
    if (typeof document !== "undefined") {
      document.title = title;
    }
    if (isTauriEnvironment()) {
      try {
        await invokeTauri<void>("set_window_title", { title });
      } catch {
        try {
          const { getCurrentWindow } = await import("@tauri-apps/api/window");
          await getCurrentWindow().setTitle(title);
        } catch (err) {
          console.warn("[Tauri] Failed to set window title:", err);
        }
      }
    }
  },
};
