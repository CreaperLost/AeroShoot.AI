import { act, renderHook, waitFor } from "@testing-library/react";
import { beforeEach, describe, expect, it, vi } from "vitest";

const ipc = vi.hoisted(() => ({
  press: undefined as undefined | ((action: string) => void),
  setRecordingHotkeys: vi.fn(),
  onRecordingHotkey: vi.fn(),
}));
vi.mock("../lib/ipc", () => ({ api: ipc }));

import { useRecordingHotkeys } from "./useRecordingHotkeys";
import type { SessionState } from "../lib/types";

const actions = { onStart: vi.fn(), onPause: vi.fn(), onResume: vi.fn(), onStop: vi.fn() };

async function setup(sessionState: SessionState, overrides = {}) {
  const props = { enabled: true, sessionState, canStart: true, ...actions, ...overrides };
  const view = renderHook((p: typeof props) => useRecordingHotkeys(p), { initialProps: props });
  await waitFor(() => expect(ipc.press).toBeDefined());
  return { ...view, props };
}
const press = (action: string) => act(async () => ipc.press?.(action));
const called = () => Object.entries(actions).filter(([, fn]) => fn.mock.calls.length > 0).map(([name]) => name);

describe("useRecordingHotkeys", () => {
  beforeEach(() => {
    ipc.press = undefined;
    ipc.setRecordingHotkeys.mockReset().mockResolvedValue(undefined);
    ipc.onRecordingHotkey.mockReset().mockImplementation(async (handler) => {
      ipc.press = handler;
      return () => undefined;
    });
    for (const fn of Object.values(actions)) fn.mockReset().mockResolvedValue(undefined);
  });

  it.each([
    ["idle", "record", ["onStart"]],
    ["recording", "record", ["onPause"]],
    ["paused", "record", ["onResume"]],
    ["recording", "stop", ["onStop"]],
    ["paused", "stop", ["onStop"]],
    ["idle", "stop", []],
    ["preparing", "record", []],
    ["stopping", "record", []],
  ] as const)("while %s, %s runs %j", async (state, key, expected) => {
    await setup(state);
    await press(key);
    expect(called()).toEqual(expected);
  });

  it("does not start when recording cannot start", async () => {
    await setup("idle", { canStart: false });
    await press("record");
    expect(called()).toEqual([]);
  });

  it("ignores presses while an action is still running", async () => {
    let finish!: () => void;
    actions.onPause.mockImplementationOnce(() => new Promise<void>((resolve) => { finish = resolve; }));
    await setup("recording");
    await press("record");
    await press("record");
    expect(actions.onPause).toHaveBeenCalledTimes(1);
    await act(async () => finish());
  });

  it("takes Page Down only during a recording and nothing when off", async () => {
    const { rerender, props } = await setup("idle");
    expect(ipc.setRecordingHotkeys).toHaveBeenLastCalledWith(true, false);
    rerender({ ...props, sessionState: "recording" });
    expect(ipc.setRecordingHotkeys).toHaveBeenLastCalledWith(true, true);
    rerender({ ...props, enabled: false });
    expect(ipc.setRecordingHotkeys).toHaveBeenLastCalledWith(false, false);
  });

  it("reports keys another app already uses", async () => {
    ipc.setRecordingHotkeys.mockRejectedValue("Page Up is used by another app as a hotkey");
    const { result } = await setup("idle");
    await waitFor(() => expect(result.current).toContain("another app"));
  });
});
