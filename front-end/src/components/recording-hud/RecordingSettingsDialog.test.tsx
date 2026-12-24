import { act, fireEvent, render, screen, waitFor } from "@testing-library/react";
import { beforeEach, describe, expect, it, vi } from "vitest";

const ipc = vi.hoisted(() => ({
  mouseTelemetryPermission: vi.fn(async () => ({ supported: true, authorized: true })),
  setRecordingHotkeys: vi.fn(),
}));
vi.mock("../../lib/ipc", () => ({ api: ipc }));
vi.mock("../../lib/platform", async (original) => ({
  ...(await original<typeof import("../../lib/platform")>()),
  hostPlatform: "windows",
}));

import { SAVE_FAILED, useSaveError } from "../../lib/settingsStorage";
import { useSettingsStore } from "../../stores/settingsStore";
import { RecordingSettingsDialog } from "./RecordingSettingsDialog";

const dialog = (open = true, hotkeyError?: string) => (
  <RecordingSettingsDialog open={open} onClose={() => undefined} cameraOn disabled={false} hotkeyError={hotkeyError} />
);
const keysSwitch = () => screen.getByRole("switch", { name: /recording keys/ });
const savedKeys = () => localStorage.getItem("aeroshoot.hotkeys");

describe("RecordingSettingsDialog", () => {
  beforeEach(() => {
    ipc.setRecordingHotkeys.mockReset().mockResolvedValue(undefined);
    useSettingsStore.setState({ hotkeys: false, projectName: "" });
    useSaveError.setState({ error: undefined });
  });

  it("saves a frame rate as soon as it is picked", async () => {
    render(dialog());
    fireEvent.change(screen.getAllByLabelText("Frame rate")[0], { target: { value: "24" } });
    expect(JSON.parse(localStorage.getItem("aeroshoot.recordingQuality")!)).toMatchObject({ fps: 24 });
    expect(await screen.findByText("Changes save automatically")).toBeTruthy();
  });

  it("saves the project name on blur and when the dialog closes", async () => {
    const { rerender } = render(dialog());
    const field = screen.getByLabelText("Project name");
    fireEvent.change(field, { target: { value: "Boss" } });
    fireEvent.blur(field);
    expect(localStorage.getItem("aeroshoot.projectName")).toBe("Boss");
    fireEvent.change(field, { target: { value: "Boss 2" } });
    rerender(dialog(false));
    expect(localStorage.getItem("aeroshoot.projectName")).toBe("Boss 2");
  });

  it("saves the recording keys once they are registered", async () => {
    render(dialog());
    fireEvent.click(keysSwitch());
    await waitFor(() => expect(savedKeys()).toBe("true"));
    expect(ipc.setRecordingHotkeys).toHaveBeenCalledWith(true, false);
    expect(keysSwitch().getAttribute("aria-checked")).toBe("true");
  });

  it("leaves the recording keys off and unsaved when they are refused", async () => {
    ipc.setRecordingHotkeys.mockRejectedValue("Page Up is used by another app as a hotkey");
    render(dialog());
    fireEvent.click(keysSwitch());
    expect((await screen.findByRole("alert")).textContent).toBe(
      "Not turned on: Page Up is used by another app as a hotkey.",
    );
    expect(keysSwitch().getAttribute("aria-checked")).toBe("false");
    expect(savedKeys()).toBeNull();
  });

  it("shows why keys that are already on do not work", async () => {
    useSettingsStore.setState({ hotkeys: true });
    render(dialog(true, "Page Up is used by another app as a hotkey"));
    expect((await screen.findByRole("alert")).textContent).toContain("Not working: Page Up");
  });

  it("shows a failed save", async () => {
    render(dialog());
    act(() => useSaveError.setState({ error: SAVE_FAILED }));
    expect((await screen.findByRole("alert")).textContent).toBe(SAVE_FAILED);
    expect(screen.queryByText("Changes save automatically")).toBeNull();
  });
});
