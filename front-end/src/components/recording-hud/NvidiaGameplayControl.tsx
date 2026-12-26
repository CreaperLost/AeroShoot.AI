import { useEffect, useState } from "react";
import { api, NvidiaRecorderCheck } from "../../lib/ipc";
import { useSettingsStore } from "../../stores/settingsStore";
import { Switch } from "../ui/controls";

const LABEL = "Record the game with NVIDIA";

/** Gaming mode: let the NVIDIA app record the game, with its generated frames. */
export function NvidiaGameplayControl({ disabled }: { disabled: boolean }) {
  const { nvidiaGameplay, setNvidiaGameplay } = useSettingsStore();
  const [check, setCheck] = useState<NvidiaRecorderCheck>();
  const [problem, setProblem] = useState<string>();

  useEffect(() => {
    if (!nvidiaGameplay) return;
    let current = true;
    const refresh = () => {
      api
        .nvidiaRecorderCheck()
        .then((found) => {
          if (!current) return;
          setCheck(found);
          setProblem(undefined);
        })
        .catch((err) => { if (current) setProblem(String(err)); });
    };
    refresh();
    // Its settings are changed in another window.
    window.addEventListener("focus", refresh);
    return () => {
      current = false;
      window.removeEventListener("focus", refresh);
    };
  }, [nvidiaGameplay]);

  return (
    <div className="rounded-lg border border-studio-700 bg-studio-850 px-3 py-2.5">
      <div className="flex items-center justify-between gap-3">
        <span className="text-[13px] font-medium text-white">{LABEL}</span>
        <Switch label={LABEL} checked={nvidiaGameplay} onChange={setNvidiaGameplay} disabled={disabled} />
      </div>
      <p className="mt-1 text-xs leading-snug text-studio-400">
        For games with frame generation. AeroShoot records your camera, mic and game sound, runs NVIDIA&apos;s
        recorder beside them, and adds its video to the project afterwards.
      </p>
      {nvidiaGameplay && problem && <p role="alert" className="mt-1.5 text-xs text-rose-300">{problem}</p>}
      {nvidiaGameplay && !problem && check?.warning && (
        <p role="status" className="mt-1.5 text-xs text-amber-300">{check.warning}</p>
      )}
      {nvidiaGameplay && !problem && check && !check.warning && (
        <p className="mt-1.5 text-xs text-studio-400">Ready at {check.fps} fps, as set in NVIDIA. AeroShoot presses {check.shortcut} for you, so don&apos;t press it yourself.</p>
      )}
    </div>
  );
}
