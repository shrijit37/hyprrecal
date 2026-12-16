import { useCallback, useEffect, useMemo, useState } from "react";

import { asRawSnapshot, fetchUiSnapshot } from "@/lib/ui-snapshot";
import type { DashboardSnapshot } from "@/types/dashboard";
import type { RawSnapshot } from "@/types/raw-data";

/** One cached snapshot serves every page; each page selects what it needs. */
export interface UiSnapshotState {
  raw: RawSnapshot | null;
  snapshot: DashboardSnapshot | null;
  error: string | null;
  loading: boolean;
  refresh: () => Promise<void>;
}

interface Cache {
  raw: RawSnapshot | null;
  snapshot: DashboardSnapshot | null;
  version: string | null;
  error: string | null;
  loading: boolean;
  inFlight: Promise<void> | null;
  subscribers: Set<() => void>;
  timer: number | null;
  failures: number;
}

const cache: Cache = {
  raw: null,
  snapshot: null,
  version: null,
  error: null,
  loading: true,
  inFlight: null,
  subscribers: new Set(),
  timer: null,
  failures: 0,
};

function notify() {
  for (const listener of cache.subscribers) listener();
}

function intervalSecs(): number {
  const settings = cache.raw?.config?.gui_settings;
  if (settings && typeof settings === "object" && "dashboard_refresh_secs" in settings) {
    const value = (settings as Record<string, unknown>).dashboard_refresh_secs;
    if (typeof value === "number" && Number.isFinite(value) && value > 0) return value;
  }
  return 5;
}

function schedulePoll() {
  if (cache.timer !== null) window.clearInterval(cache.timer);
  const backoff = 2 ** Math.min(cache.failures, 4);
  cache.timer = window.setInterval(
    () => {
      if (cache.subscribers.size > 0 && document.visibilityState === "visible") void refreshCache();
    },
    intervalSecs() * 1_000 * backoff,
  );
}

async function refreshCache(eventTypes: readonly string[] = []): Promise<void> {
  if (cache.inFlight) return cache.inFlight;
  if (!("__TAURI_INTERNALS__" in window)) {
    cache.error = "Run inside the Tauri shell to read daemon data.";
    cache.loading = false;
    notify();
    return;
  }
  cache.inFlight = (async () => {
    try {
      const next = await fetchUiSnapshot({ eventTypes: [...eventTypes] });
      const { generatedAt: _generatedAt, ...data } = next;
      const { generatedAt: _dashboardGeneratedAt, ...dashboardData } = data.dashboard;
      const version = JSON.stringify({ ...data, dashboard: dashboardData });
      if (version !== cache.version) {
        cache.raw = asRawSnapshot(next);
        cache.snapshot = next.dashboard;
        cache.version = version;
      }
      cache.failures = 0;
      if (cache.subscribers.size > 0) schedulePoll();
      cache.error = null;
    } catch (cause) {
      cache.failures += 1;
      cache.error = cause instanceof Error ? cause.message : String(cause);
      if (cache.subscribers.size > 0) schedulePoll();
    } finally {
      cache.loading = false;
      cache.inFlight = null;
      notify();
    }
  })();
  notify();
  return cache.inFlight;
}

/** Shared snapshot with coalesced fetches, change detection and adaptive polling. */
export function useUiSnapshot(
  enabled = true,
  eventTypes: readonly string[] = [],
): UiSnapshotState {
  const [, force] = useState(0);
  const typesKey = eventTypes.join(",");
  const types = useMemo(() => [...eventTypes], [typesKey]);

  useEffect(() => {
    if (!enabled) return;
    const listener = () => force((value) => value + 1);
    cache.subscribers.add(listener);
    void refreshCache(types);
    schedulePoll();
    return () => {
      cache.subscribers.delete(listener);
      if (cache.subscribers.size === 0 && cache.timer !== null) {
        window.clearInterval(cache.timer);
        cache.timer = null;
      }
    };
  }, [enabled, types]);

  const refresh = useCallback(async () => {
    await refreshCache(types);
  }, [types]);

  return {
    raw: cache.raw,
    snapshot: cache.snapshot,
    error: cache.error,
    loading: cache.loading,
    refresh,
  };
}
