import { create } from "zustand";

export const SAVE_FAILED = "Settings can't be saved right now. Your changes last until you close AeroShoot.";

/** Writes that failed. They are retried with the next save, and read back until then. */
const unsaved = new Map<string, string>();

/** Why some settings are not saved, while that is the case. */
export const useSaveError = create<{ error?: string }>(() => ({}));

/** Save one setting now. A failure is reported through `useSaveError`. */
export function writeSetting(key: string, value: string) {
  unsaved.set(key, value);
  for (const [pendingKey, pendingValue] of [...unsaved]) {
    try {
      localStorage.setItem(pendingKey, pendingValue);
      unsaved.delete(pendingKey);
    } catch (err) {
      console.warn(`[Settings] could not save ${pendingKey}:`, err);
    }
  }
  const error = unsaved.size > 0 ? SAVE_FAILED : undefined;
  if (useSaveError.getState().error !== error) useSaveError.setState({ error });
}

/** The setting's last value, or null if it was never set or storage is unavailable. */
export function readSetting(key: string): string | null {
  const pending = unsaved.get(key);
  if (pending !== undefined) return pending;
  try {
    return localStorage.getItem(key);
  } catch {
    return null;
  }
}
