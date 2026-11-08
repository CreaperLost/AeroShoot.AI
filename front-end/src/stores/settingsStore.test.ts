import { describe, expect, it } from "vitest";
import { loadCountdownSeconds, useSettingsStore } from "./settingsStore";

describe("keyboard telemetry setting", () => {
  it("is on by default and remembers being switched off", () => {
    expect(useSettingsStore.getState().captureKeyboard).toBe(true);
    useSettingsStore.getState().setCaptureKeyboard(false);
    expect(useSettingsStore.getState().captureKeyboard).toBe(false);
    expect(localStorage.getItem("aeroshoot.captureKeyboard")).toBe("false");
  });
});

describe("countdown setting", () => {
  it("defaults to 3 seconds and ignores unknown stored values", () => {
    expect(loadCountdownSeconds()).toBe(3);
    localStorage.setItem("aeroshoot.countdownSeconds", "7");
    expect(loadCountdownSeconds()).toBe(3);
  });

  it("remembers the chosen countdown, including Off", () => {
    useSettingsStore.getState().setCountdownSeconds(0);
    expect(useSettingsStore.getState().countdownSeconds).toBe(0);
    expect(loadCountdownSeconds()).toBe(0);
  });
});
