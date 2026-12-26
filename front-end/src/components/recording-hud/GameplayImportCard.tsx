import { useEffect, useState } from "react";
import { Video } from "lucide-react";
import { api, GameplayImportStatus } from "../../lib/ipc";

const BUSY = ["waiting", "aligning", "converting"];

function describe(status: GameplayImportStatus): string {
  switch (status.state) {
    case "waiting":
      return "Waiting for NVIDIA to finish its video…";
    case "aligning":
      return "Matching the game sound…";
    case "converting":
      return `Converting to a steady frame rate… ${Math.floor(status.progress * 100)}%`;
    case "done":
      return "Added to the project";
    default:
      return "Not in the project";
  }
}

/** The gameplay video on its way into the finished project. */
export function GameplayImportCard({ projectPath }: { projectPath: string }) {
  const [status, setStatus] = useState<GameplayImportStatus>();
  const [error, setError] = useState<string>();
  const [round, setRound] = useState(0);

  useEffect(() => {
    let timer: ReturnType<typeof setTimeout> | undefined;
    let current = true;
    const poll = async () => {
      try {
        const next = await api.gameplayImportStatus();
        if (!current) return;
        setStatus(next);
        if (BUSY.includes(next.state)) timer = setTimeout(() => void poll(), 500);
      } catch (err) {
        if (current) setError(String(err));
      }
    };
    void poll();
    return () => {
      current = false;
      clearTimeout(timer);
    };
  }, [round]);

  const choose = async () => {
    setError(undefined);
    try {
      if (await api.gameplayImportChoose(projectPath)) setRound((n) => n + 1);
    } catch (err) {
      setError(String(err));
    }
  };

  if (!status && !error) return null;
  const busy = status !== undefined && BUSY.includes(status.state);
  const missing = status === undefined || status.state === "failed" || status.state === "idle";
  return (
    <div className="rounded-lg border border-studio-800/80 bg-studio-950/50 px-3 py-2">
      <div className="flex items-center justify-between gap-3">
        <span className="flex items-center gap-2 font-medium text-studio-200">
          <Video aria-hidden="true" className="h-4 w-4 text-indigo-400" />
          NVIDIA gameplay
        </span>
        <span role="status" className="text-[11px] text-studio-400">{status ? describe(status) : "Unknown"}</span>
      </div>
      {busy && (
        <>
          <div className="mt-2 h-1 overflow-hidden rounded bg-studio-800">
            <div className="h-full bg-indigo-500" style={{ width: `${status.progress * 100}%` }} />
          </div>
          <p className="mt-1.5 text-[11px] text-studio-400">Open the project in the editor when this is done.</p>
        </>
      )}
      {(error ?? status?.error) && <p role="alert" className="mt-1.5 text-rose-300">{error ?? status?.error}</p>}
      {status?.warnings.map((warning) => (
        <p key={warning} className="mt-1.5 text-amber-300">{warning}</p>
      ))}
      {missing && (
        <button
          type="button"
          onClick={() => void choose()}
          className="mt-2 rounded bg-studio-800 px-2.5 py-1 text-studio-200 hover:bg-studio-700 hover:text-white"
        >
          Choose the video…
        </button>
      )}
    </div>
  );
}
