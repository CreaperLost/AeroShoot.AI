import { useState } from "react";
import { useSettingsStore } from "../../stores/settingsStore";
import { api } from "../../lib/ipc";
import { hostPlatform } from "../../lib/platform";
import { SettingRow, Switch } from "../ui/controls";

const LABEL = "Page Up / Page Down recording keys";

/** Global recording keys; Windows only. `error` is why they are on but not working. */
export function HotkeyControl({ disabled, error }: { disabled: boolean; error?: string }) {
  const { hotkeys, setHotkeys } = useSettingsStore();
  const [refused, setRefused] = useState<string>();
  const [checking, setChecking] = useState(false);
  if (hostPlatform !== "windows") return null;

  // Switched on, and saved, only once Windows grants the key.
  const change = async (on: boolean) => {
    setRefused(undefined);
    if (!on) {
      setHotkeys(false);
      return;
    }
    setChecking(true);
    try {
      await api.setRecordingHotkeys(true, false);
      setHotkeys(true);
    } catch (err) {
      setRefused(`Not turned on: ${String(err)}.`);
    } finally {
      setChecking(false);
    }
  };

  const problem = refused ?? (hotkeys && error ? `Not working: ${error}.` : undefined);
  return (
    <SettingRow
      title={LABEL}
      description={
        <>
          {hotkeys
            ? "Page Up records, then pauses and resumes. Page Down ends the recording. They work in any app and don't reach it."
            : "Page Up and Page Down work as usual in your apps."}
          {problem && (
            <span role="alert" className="mt-1 block text-rose-300">
              {problem}
            </span>
          )}
        </>
      }
    >
      <Switch label={LABEL} checked={hotkeys} onChange={(on) => void change(on)} disabled={disabled || checking} />
    </SettingRow>
  );
}
