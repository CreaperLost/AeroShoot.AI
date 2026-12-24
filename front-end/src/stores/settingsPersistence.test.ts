import { beforeEach, describe, expect, it, vi } from "vitest";
import { SAVE_FAILED, useSaveError } from "../lib/settingsStorage";
import type { AudioDevice, CameraDevice, CaptureSource } from "../lib/types";
import { flushProjectName, forgetUsedProjectName, useSettingsStore } from "./settingsStore";

const display = (id: string): CaptureSource => ({ id, name: id, sourceType: "display", width: 1920, height: 1080 });
const device = (id: string, isDefault = false): AudioDevice & CameraDevice => ({ id, name: id, isDefault });
const DISPLAYS = [display("display:1"), display("display:2")];
const MICS = [device("mic-default", true), device("mic-usb")];
const CAMERAS = [device("cam-default", true), device("cam-usb")];

type Store = typeof useSettingsStore;

/** The store as a new launch of the app builds it, from what is on disk. */
async function restart(): Promise<Store> {
  vi.resetModules();
  return (await import("./settingsStore")).useSettingsStore;
}
const connect = (store: Store, displays = DISPLAYS, cameras = CAMERAS, mics = MICS) =>
  store.getState().reconcileSelections(displays, cameras, mics);

describe("settings survive a restart", () => {
  let store: Store;
  beforeEach(async () => {
    localStorage.clear();
    store = await restart();
  });

  it("keeps 30 fps in Gaming mode, separate from Tutorial", async () => {
    store.getState().setFps(24);
    store.getState().setMode("gaming");
    expect(store.getState().fps).toBe(60);
    store.getState().setFps(30);

    store = await restart();
    expect(store.getState()).toMatchObject({ mode: "gaming", fps: 30 });
    store.getState().setMode("tutorial");
    expect(store.getState().fps).toBe(24);
    store = await restart();
    store.getState().setMode("gaming");
    expect(store.getState().fps).toBe(30);
  });

  it("keeps every other per-mode setting", async () => {
    store.getState().setMode("gaming");
    const chosen = {
      resolution: "1440p", videoBitrateMbps: 10, cameraResolution: "1080p", cameraFps: 60,
      cameraBitrateMbps: 10, captureMouse: true, captureKeyboard: true, countdownSeconds: 0, hotkeys: false,
    } as const;
    const s = store.getState();
    s.setResolution(chosen.resolution);
    s.setVideoBitrateMbps(chosen.videoBitrateMbps);
    s.setCameraResolution(chosen.cameraResolution);
    s.setCameraFps(chosen.cameraFps);
    s.setCameraBitrateMbps(chosen.cameraBitrateMbps);
    s.setCaptureMouse(chosen.captureMouse);
    s.setCaptureKeyboard(chosen.captureKeyboard);
    s.setCountdownSeconds(chosen.countdownSeconds);
    s.setHotkeys(chosen.hotkeys);
    expect((await restart()).getState()).toMatchObject(chosen);
  });

  it("keeps the chosen devices, gain and computer audio", async () => {
    connect(store);
    expect(store.getState()).toMatchObject({
      selectedSourceId: "display:1", selectedMicId: "mic-default", selectedCameraId: "cam-default",
    });
    store.getState().setSelectedSourceId("display:2");
    store.getState().setSelectedMicId("mic-usb");
    store.getState().setSelectedCameraId("cam-usb");
    store.getState().setMicGainDb(6);
    store.getState().setCaptureSystemAudio(false);

    store = await restart();
    connect(store);
    expect(store.getState()).toMatchObject({
      selectedSourceId: "display:2", selectedMicId: "mic-usb", selectedCameraId: "cam-usb",
      micGainDb: 6, captureSystemAudio: false,
    });
  });

  it("keeps sources that were switched off, and remembers their device", async () => {
    connect(store);
    store.getState().setSelectedMicId("mic-usb");
    store.getState().setSelectedMicId(null);
    store.getState().setSelectedSourceId(null);
    store.getState().updateCameraBubble({ enabled: false });

    store = await restart();
    connect(store);
    expect(store.getState()).toMatchObject({ selectedSourceId: null, selectedMicId: null });
    expect(store.getState().cameraBubble.enabled).toBe(false);
    expect(store.getState().sourceChoices.mic).toEqual({ on: false, id: "mic-usb" });
  });

  it("falls back while a chosen device is unplugged without forgetting it", async () => {
    connect(store);
    store.getState().setSelectedMicId("mic-usb");
    store = await restart();
    connect(store, DISPLAYS, [], [MICS[0]]);
    expect(store.getState().selectedMicId).toBe("mic-default");
    expect(store.getState().cameraBubble.enabled).toBe(false);

    store = await restart();
    connect(store);
    expect(store.getState().selectedMicId).toBe("mic-usb");
    expect(store.getState().cameraBubble.enabled).toBe(true);
  });

  it("ignores unreadable or out-of-range stored choices", async () => {
    localStorage.setItem("aeroshoot.sources", JSON.stringify({ micGainDb: 99, mic: { on: "no", id: 3 } }));
    store = await restart();
    expect(store.getState().micGainDb).toBe(0);
    expect(store.getState().sourceChoices.mic).toEqual({ on: true, id: null });
    localStorage.setItem("aeroshoot.sources", "{not json");
    expect((await restart()).getState().captureSystemAudio).toBe(true);
  });
});

describe("project name", () => {
  const saved = () => localStorage.getItem("aeroshoot.projectName");

  it("saves after a pause in typing", () => {
    vi.useFakeTimers();
    try {
      useSettingsStore.getState().setProjectName("Bo");
      vi.advanceTimersByTime(300);
      useSettingsStore.getState().setProjectName("Boss");
      vi.advanceTimersByTime(300);
      expect(saved()).toBeNull();
      vi.advanceTimersByTime(200);
      expect(saved()).toBe("Boss");
    } finally {
      vi.useRealTimers();
    }
  });

  it("does not save a name that is too long", () => {
    useSettingsStore.getState().setProjectName("x".repeat(81));
    flushProjectName();
    expect(saved()).toBeNull();
  });

  it("does not come back once a recording has used it", async () => {
    useSettingsStore.getState().setProjectName("Boss");
    flushProjectName();
    expect((await restart()).getState().projectName).toBe("Boss");
    forgetUsedProjectName();
    expect((await restart()).getState().projectName).toBe("");
  });
});

describe("a failed save", () => {
  it("is reported, and retried with the next change", () => {
    const setItem = vi.spyOn(Storage.prototype, "setItem").mockImplementation(() => {
      throw new Error("disk full");
    });
    vi.spyOn(console, "warn").mockImplementation(() => undefined);
    useSettingsStore.getState().setFps(24);
    expect(useSaveError.getState().error).toBe(SAVE_FAILED);

    setItem.mockRestore();
    useSettingsStore.getState().setCountdownSeconds(5);
    expect(useSaveError.getState().error).toBeUndefined();
    expect(JSON.parse(localStorage.getItem("aeroshoot.recordingQuality")!)).toMatchObject({ fps: 24 });
  });
});
