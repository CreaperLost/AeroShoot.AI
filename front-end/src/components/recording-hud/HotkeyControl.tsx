import { useSettingsStore } from "../../stores/settingsStore";
import { hostPlatform } from "../../lib/platform";
import { SettingRow, Switch } from "../ui/controls";

const LABEL = "Page Up / Page Down recording keys";

/** Global recording keys; Windows only. */
export function HotkeyControl({ disabled }: { disabled: boolean }) {
  const { hotkeys, setHotkeys } = useSettingsStore();
  if (hostPlatform !== "windows") return null;
  return (
    <SettingRow
      title={LABEL}
      description={
        hotkeys
          ? "Page Up records, then pauses and resumes. Page Down ends the recording. They work in any app and don't reach it."
          : "Page Up and Page Down work as usual in your apps."
      }
    >
      <Switch label={LABEL} checked={hotkeys} onChange={setHotkeys} disabled={disabled} />
    </SettingRow>
  );
}
