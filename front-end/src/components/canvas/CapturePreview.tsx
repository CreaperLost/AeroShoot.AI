import { useEffect, useRef, useState } from "react";
import { NativePreviewHost } from "./NativePreviewHost";
import { api, isTauriEnvironment } from "../../lib/ipc";

type PreviewConfiguration = Parameters<typeof api.capturePreviewConfigure>;

// Serialize lifecycle requests, including StrictMode cleanup and device changes.
// Requests are coalesced: one that is superseded before its turn comes is
// skipped, so a burst of changes applies only the latest configuration.
let configuration: Promise<unknown> = Promise.resolve();
let latestRequest = 0;
function configurePreview(...args: PreviewConfiguration) {
  const request = ++latestRequest;
  const next = configuration.catch(() => undefined).then(() => request === latestRequest ? api.capturePreviewConfigure(...args) : undefined);
  configuration = next;
  return next;
}

/** Whether the window can be seen; a minimized app must not keep capturing. */
function usePageVisible() {
  const [visible, setVisible] = useState(() => !document.hidden);
  useEffect(() => {
    const update = () => setVisible(!document.hidden);
    document.addEventListener("visibilitychange", update);
    return () => document.removeEventListener("visibilitychange", update);
  }, []);
  return visible;
}

export function CapturePreview({ sourceId, cameraId, micId, micGainDb = 0, captureScreen = true, captureSystemAudio = false, enabled, surfaceVisible = true }: { sourceId?: string; cameraId?: string; micId?: string; micGainDb?: number; captureScreen?: boolean; captureSystemAudio?: boolean; enabled: boolean; surfaceVisible?: boolean }) {
  const [error, setError] = useState<string>();
  const pageVisible = usePageVisible();
  // Gain only scales the live meter: it is read when devices (re)open and is
  // otherwise updated in place, never by restarting capture.
  const gain = useRef(micGainDb);
  gain.current = micGainDb;
  useEffect(() => {
    if (!isTauriEnvironment()) return;
    let active = true;
    setError(undefined);
    void configurePreview(enabled && pageVisible && Boolean(sourceId) && (captureScreen || captureSystemAudio || Boolean(cameraId) || Boolean(micId)), sourceId, cameraId, captureScreen, captureSystemAudio, micId, gain.current)
      // The slider may have moved while the devices were opening.
      .then(() => { if (active && micId) return api.capturePreviewSetMicGain(gain.current); })
      .catch(err => {
        if (active) setError(String(err));
      });
    return () => { active = false; void configurePreview(false).catch(() => undefined); };
  }, [sourceId, cameraId, micId, captureScreen, captureSystemAudio, enabled, pageVisible]);
  useEffect(() => {
    if (!isTauriEnvironment() || !micId) return;
    void api.capturePreviewSetMicGain(micGainDb).catch(() => undefined);
  }, [micId, micGainDb]);
  if (!isTauriEnvironment()) return <p>Open the AeroShoot desktop app to preview and record devices.</p>;
  return <div className="w-full h-full min-h-0 flex flex-col items-center gap-2">
    <NativePreviewHost surfaceVisible={surfaceVisible} />
    {error && <p role="alert" className="text-sm text-rose-300">{error}</p>}
    {!enabled && <p className="text-xs text-studio-400">Preview waits for Screen Recording permission.</p>}
  </div>;
}
