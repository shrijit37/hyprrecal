import { useCallback, useEffect, useState } from "react";

import { fetchRawSnapshot } from "@/lib/raw-data";
import { runningInsideTauri } from "@/lib/dashboard";
import type { RawSnapshot } from "@/types/raw-data";

interface RawDataState {
  raw: RawSnapshot | null;
  error: string | null;
  loading: boolean;
  refresh: () => Promise<void>;
}

/** Polls the raw snapshot at the cadence configured for the dashboard. */
export function useRawData(enabled: boolean): RawDataState {
  const [raw, setRaw] = useState<RawSnapshot | null>(null);
  const [error, setError] = useState<string | null>(null);
  const [loading, setLoading] = useState(true);

  const refresh = useCallback(async () => {
    if (!runningInsideTauri()) {
      setError("Run inside the Tauri shell to read daemon data.");
      setLoading(false);
      return;
    }
    try {
      const next = await fetchRawSnapshot();
      setRaw(next);
      setError(null);
    } catch (cause) {
      setError(cause instanceof Error ? cause.message : String(cause));
    } finally {
      setLoading(false);
    }
  }, []);

  const guiSettings = raw?.config?.gui_settings;
  const refreshSecs =
    guiSettings !== null &&
    typeof guiSettings === "object" &&
    "dashboard_refresh_secs" in guiSettings
      ? (guiSettings as Record<string, unknown>).dashboard_refresh_secs
      : undefined;
  const intervalSecs =
    typeof refreshSecs === "number" && refreshSecs > 0 ? refreshSecs : 5;

  useEffect(() => {
    if (!enabled) return;
    void refresh();
    const timer = window.setInterval(() => {
      if (document.visibilityState === "visible") void refresh();
    }, intervalSecs * 1_000);
    return () => window.clearInterval(timer);
  }, [enabled, refresh, intervalSecs]);

  return { raw, error, loading, refresh };
}
