// @vitest-environment jsdom
import { act, cleanup, fireEvent, render, screen } from "@testing-library/react";
import { afterEach, beforeEach, describe, expect, it, vi } from "vitest";
import { api, GameplayImportStatus } from "../../lib/ipc";
import { useSettingsStore } from "../../stores/settingsStore";
import { GameplayImportCard } from "./GameplayImportCard";
import { NvidiaGameplayControl } from "./NvidiaGameplayControl";

const status = (change: Partial<GameplayImportStatus>): GameplayImportStatus => ({
  state: "idle", progress: 0, warnings: [], ...change,
});

beforeEach(() => {
  localStorage.clear();
  useSettingsStore.setState({ nvidiaGameplay: false });
});
afterEach(() => {
  cleanup();
  vi.restoreAllMocks();
  vi.useRealTimers();
});

describe("NvidiaGameplayControl", () => {
  it("is off until chosen, is remembered, and says what NVIDIA needs", async () => {
    const check = vi.spyOn(api, "nvidiaRecorderCheck").mockResolvedValue({
      shortcut: "Alt+F9", folder: "C:\\Videos", fps: 30, warning: "NVIDIA is set to 20 fps.",
    });
    render(<NvidiaGameplayControl disabled={false} />);
    expect(check).not.toHaveBeenCalled();
    fireEvent.click(screen.getByRole("switch"));
    expect(await screen.findByText("NVIDIA is set to 20 fps.")).toBeTruthy();
    expect(localStorage.getItem("aeroshoot.nvidiaGameplay")).toBe("true");
    check.mockResolvedValue({ shortcut: "Alt+F9", folder: "C:\\Videos", fps: 30 });
    fireEvent.focus(window);
    expect(await screen.findByText(/Ready at 30 fps.*presses Alt\+F9 for you/)).toBeTruthy();
    check.mockRejectedValue("NVIDIA Overlay is off.");
    fireEvent.focus(window);
    expect((await screen.findByRole("alert")).textContent).toBe("NVIDIA Overlay is off.");
  });
});

describe("GameplayImportCard", () => {
  it("follows the import to the end", async () => {
    vi.useFakeTimers();
    const poll = vi.spyOn(api, "gameplayImportStatus").mockResolvedValue(status({ state: "converting", progress: 0.426 }));
    await act(async () => { render(<GameplayImportCard projectPath="p" />); });
    expect(screen.getByRole("status").textContent).toContain("42%");
    poll.mockResolvedValue(status({ state: "done", progress: 1, warnings: ["Check the start."] }));
    await act(async () => { await vi.advanceTimersByTimeAsync(600); });
    expect(screen.getByRole("status").textContent).toBe("Added to the project");
    expect(screen.getByText("Check the start.")).toBeTruthy();
    expect(screen.queryByRole("button")).toBeNull();
    await act(async () => { await vi.advanceTimersByTimeAsync(5000); });
    expect(poll).toHaveBeenCalledTimes(2);
  });

  it("offers to choose the video after a failure", async () => {
    vi.spyOn(api, "gameplayImportStatus")
      .mockResolvedValueOnce(status({ state: "failed", error: "NVIDIA recorded no video." }))
      .mockResolvedValue(status({ state: "done" }));
    const choose = vi.spyOn(api, "gameplayImportChoose").mockResolvedValue(true);
    render(<GameplayImportCard projectPath="C:\\a.aero" />);
    expect((await screen.findByRole("alert")).textContent).toBe("NVIDIA recorded no video.");
    fireEvent.click(screen.getByRole("button"));
    expect(await screen.findByText("Added to the project")).toBeTruthy();
    expect(choose).toHaveBeenCalledTimes(1);
  });
});
