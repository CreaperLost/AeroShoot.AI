import { useSettingsStore } from "../../stores/settingsStore";
import { SettingRow, Switch } from "../ui/controls";

const LABEL = "Record keyboard shortcuts and typing activity (no typed text is saved)";

export function KeyboardTelemetryControl({ disabled }: { disabled: boolean }) {
  const { captureKeyboard, setCaptureKeyboard } = useSettingsStore();
  return (
    <SettingRow
      title={LABEL}
      description={
        captureKeyboard
          ? "Saves shortcuts and how long you type, so the editor keeps the screen in view while you type."
          : "No keyboard activity is recorded."
      }
    >
      <Switch label={LABEL} checked={captureKeyboard} onChange={setCaptureKeyboard} disabled={disabled} />
    </SettingRow>
  );
}
