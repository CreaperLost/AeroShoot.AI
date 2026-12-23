import { Gamepad2, GraduationCap } from "lucide-react";
import { RECORDING_MODES, RecordingMode } from "../../lib/recordingMode";
import { useSettingsStore } from "../../stores/settingsStore";

const MODES: Record<RecordingMode, { label: string; icon: typeof Gamepad2; description: string }> = {
  tutorial: {
    label: "Tutorial",
    icon: GraduationCap,
    description: "Tracks clicks and shortcuts so the editor can zoom and redraw the pointer.",
  },
  gaming: {
    label: "Gaming",
    icon: Gamepad2,
    description: "Lowest impact on your game: no click tracking, and AeroShoot minimizes when you record.",
  },
};

/** Switches every recording setting between the tutorial and gaming presets. */
export function RecordingModeControl({ disabled }: { disabled: boolean }) {
  const { mode, setMode } = useSettingsStore();
  return (
    <div>
      <div
        role="radiogroup"
        aria-label="Recording mode"
        className="grid grid-cols-2 gap-1 rounded-lg border border-studio-700 bg-studio-950 p-1"
      >
        {RECORDING_MODES.map((value) => {
          const { label, icon: Icon } = MODES[value];
          const checked = value === mode;
          return (
            <label
              key={value}
              className={`flex cursor-pointer items-center justify-center gap-2 rounded-md px-3 py-1.5 text-[13px] font-medium transition-colors has-[:focus-visible]:outline has-[:focus-visible]:outline-2 has-[:focus-visible]:outline-indigo-400 has-[:disabled]:cursor-not-allowed has-[:disabled]:opacity-50 ${
                checked ? "bg-indigo-500 text-white" : "text-studio-300 hover:bg-studio-800"
              }`}
            >
              <input
                type="radio"
                name="recording-mode"
                className="sr-only"
                checked={checked}
                disabled={disabled}
                onChange={() => setMode(value)}
              />
              <Icon aria-hidden="true" className="h-4 w-4" />
              {label}
            </label>
          );
        })}
      </div>
      <p className="mt-1.5 text-xs leading-snug text-studio-400">{MODES[mode].description}</p>
    </div>
  );
}
