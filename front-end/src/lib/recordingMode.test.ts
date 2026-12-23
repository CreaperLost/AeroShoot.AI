import { beforeEach, describe, expect, it } from "vitest";
import { useSettingsStore } from "../stores/settingsStore";
import { loadModeSettings, loadRecordingMode, MODE_PRESETS } from "./recordingMode";

const store = () => useSettingsStore.getState();

describe("recording modes", () => {
  beforeEach(() => {
    store().setMode("tutorial");
    localStorage.clear();
  });

  it("applies the gaming preset and remembers the mode", () => {
    store().setMode("gaming");
    expect(store()).toMatchObject({
      mode: "gaming",
      fps: 60,
      videoBitrateMbps: 30,
      captureMouse: false,
      captureKeyboard: false,
      countdownSeconds: 5,
      hotkeys: true,
    });
    expect(loadRecordingMode()).toBe("gaming");
  });

  it("keeps each mode's own changes when switching back and forth", () => {
    store().setFps(24);
    store().setMode("gaming");
    store().setResolution("1440p");
    store().setMode("tutorial");
    expect(store()).toMatchObject({ fps: 24, resolution: "1080p", captureMouse: true, captureKeyboard: true });
    store().setMode("gaming");
    expect(store()).toMatchObject({ fps: 60, resolution: "1440p", captureMouse: false });
  });

  it("falls back to the preset for unknown stored values", () => {
    localStorage.setItem("aeroshoot.modeSettings.gaming", JSON.stringify({ screen: { fps: 7 }, countdownSeconds: 9 }));
    expect(loadModeSettings("gaming")).toEqual(MODE_PRESETS.gaming);
    localStorage.setItem("aeroshoot.modeSettings.gaming", "not json");
    expect(loadModeSettings("gaming")).toEqual(MODE_PRESETS.gaming);
  });
});
