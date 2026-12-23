import { useEffect, useRef, useState } from "react";
import { api, RecordingHotkey } from "../lib/ipc";
import type { SessionState } from "../lib/types";

interface HotkeyControls {
  enabled: boolean;
  sessionState: SessionState;
  canStart: boolean;
  onStart: () => Promise<unknown>;
  onPause: () => Promise<unknown>;
  onResume: () => Promise<unknown>;
  onStop: () => Promise<unknown>;
}

/**
 * Page Up records, pauses and resumes; Page Down ends the recording, from any
 * app. Returns why the keys are unavailable, if they are.
 */
export function useRecordingHotkeys(controls: HotkeyControls): string | undefined {
  const { enabled, sessionState } = controls;
  const [error, setError] = useState<string>();
  const latest = useRef(controls);
  latest.current = controls;
  // One action at a time: a second press during a transition is ignored.
  const busy = useRef(false);

  // Registered keys do nothing in other apps, so Page Down is taken only while
  // there is a recording to stop.
  const active = sessionState === "recording" || sessionState === "paused";
  useEffect(() => {
    let current = true;
    api
      .setRecordingHotkeys(enabled, enabled && active)
      .then(() => { if (current) setError(undefined); })
      .catch((err) => { if (current) setError(String(err)); });
    return () => { current = false; };
  }, [enabled, active]);

  useEffect(() => {
    let cancelled = false;
    let unsubscribe: (() => void) | undefined;
    const press = async (action: RecordingHotkey) => {
      const { enabled, sessionState, canStart, onStart, onPause, onResume, onStop } = latest.current;
      if (!enabled || busy.current) return;
      const run = (() => {
        if (sessionState === "recording") return action === "stop" ? onStop : onPause;
        if (sessionState === "paused") return action === "stop" ? onStop : onResume;
        if (sessionState === "preparing" || sessionState === "stopping") return undefined;
        return action === "record" && canStart ? onStart : undefined;
      })();
      if (!run) return;
      busy.current = true;
      try {
        await run();
      } finally {
        busy.current = false;
      }
    };
    void api
      .onRecordingHotkey((action) => void press(action))
      .then((stop) => {
        if (cancelled) stop();
        else unsubscribe = stop;
      })
      .catch((err) => setError(String(err)));
    return () => {
      cancelled = true;
      unsubscribe?.();
      void api.setRecordingHotkeys(false, false).catch(() => undefined);
    };
  }, []);

  return error;
}
