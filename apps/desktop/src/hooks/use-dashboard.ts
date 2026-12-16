import { useCallback, useEffect, useState } from "react";

import { fetchDashboardSnapshot, runningInsideTauri } from "@/lib/dashboard";
import type { DashboardSnapshot } from "@/types/dashboard";

interface DashboardState {
  snapshot: DashboardSnapshot | null;
  error: string | null;
  loading: boolean;
  refresh: () => Promise<void>;
}

/** Refreshes at the cadence configured in config.json, only while visible. */
export function useDashboard(enabled: boolean): DashboardState {
  const [snapshot, setSnapshot] = useState<DashboardSnapshot | null>(null);
  const [error, setError] = useState<string | null>(null);
  const [loading, setLoading] = useState(true);

  const refresh = useCallback(async () => {
    if (!runningInsideTauri()) {
      setError("Run inside the Tauri shell to read daemon data.");
      setLoading(false);
      return;
    }
    try {
      const next = await fetchDashboardSnapshot();
      setSnapshot(next);
      setError(null);
    } catch (cause) {
      setError(cause instanceof Error ? cause.message : String(cause));
    } finally {
      setLoading(false);
    }
  }, []);

  const refreshSecs = snapshot?.daemon.dashboardRefreshSecs ?? 5;
  useEffect(() => {
    if (!enabled) return;
    void refresh();
    const timer = window.setInterval(() => {
      if (document.visibilityState === "visible") void refresh();
    }, refreshSecs * 1_000);
    return () => window.clearInterval(timer);
  }, [enabled, refresh, refreshSecs]);

  return { snapshot, error, loading, refresh };
}
