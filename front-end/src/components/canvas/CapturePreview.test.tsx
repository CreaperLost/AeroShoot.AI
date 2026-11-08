import { render, waitFor } from "@testing-library/react";
import { beforeEach, describe, expect, it, vi } from "vitest";

const ipc = vi.hoisted(() => ({
  capturePreviewConfigure: vi.fn(),
  capturePreviewSetMicGain: vi.fn(),
}));
vi.mock("../../lib/ipc", () => ({ api: ipc, isTauriEnvironment: () => true }));
vi.mock("./NativePreviewHost", () => ({ NativePreviewHost: () => null }));

import { CapturePreview } from "./CapturePreview";

describe("CapturePreview", () => {
  beforeEach(() => {
    ipc.capturePreviewConfigure.mockReset().mockResolvedValue(undefined);
    ipc.capturePreviewSetMicGain.mockReset().mockResolvedValue(undefined);
  });

  it("applies a burst of gain changes live without restarting capture", async () => {
    const props = { sourceId: "display:1", micId: "mic-1", enabled: true };
    const { rerender } = render(<CapturePreview {...props} micGainDb={0} />);
    await waitFor(() => expect(ipc.capturePreviewConfigure).toHaveBeenCalledTimes(1));

    for (const gain of [1, 2, 3, 4, 5, 6]) rerender(<CapturePreview {...props} micGainDb={gain} />);

    await waitFor(() => expect(ipc.capturePreviewSetMicGain).toHaveBeenLastCalledWith(6));
    expect(ipc.capturePreviewConfigure).toHaveBeenCalledTimes(1);
    expect(ipc.capturePreviewConfigure).not.toHaveBeenCalledWith(false);
  });

  it("applies only the latest of several queued device configurations", async () => {
    let release!: () => void;
    ipc.capturePreviewConfigure.mockImplementationOnce(() => new Promise<void>((resolve) => { release = resolve; }));
    const { rerender } = render(<CapturePreview sourceId="display:1" enabled />);
    await waitFor(() => expect(ipc.capturePreviewConfigure).toHaveBeenCalledTimes(1));

    rerender(<CapturePreview sourceId="display:2" enabled />);
    rerender(<CapturePreview sourceId="display:3" enabled />);
    release();

    await waitFor(() => expect(ipc.capturePreviewConfigure).toHaveBeenCalledTimes(2));
    expect(ipc.capturePreviewConfigure).toHaveBeenLastCalledWith(true, "display:3", undefined, true, false, undefined, 0);
  });
});
