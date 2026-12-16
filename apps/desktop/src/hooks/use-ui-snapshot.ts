import { useCallback, useEffect, useMemo, useState } from "react";

import { asRawSnapshot, fetchUiSnapshot } from "@/lib/ui-snapshot";
import type { DashboardSnapshot } from "@/types/dashboard";
import type { RawSnapshot } from "@/types/raw-data";

/** One cached snapshot serves every page with the same event filter. */
export interface UiSnapshotState {
  raw: RawSnapshot | null;
  snapshot: DashboardSnapshot | null;
  error: string | null;
  loading: boolean;
  refresh: () => Promise<void>;
}

interface CacheEntry {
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

const caches = new Map<string, CacheEntry>();

function keyFor(types: readonly string[]): string {
  return [...types].sort().join(",");
}

function entryFor(types: readonly string[]): CacheEntry {
  const key = keyFor(types);
  let entry = caches.get(key);
  if (!entry) {
    entry = {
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
    caches.set(key, entry);
  }
  return entry;
}

function notify(entry: CacheEntry) {
  for (const listener of entry.subscribers) listener();
}

function intervalSecs(entry: CacheEntry): number {
  const settings = entry.raw?.config?.gui_settings;
  if (settings && typeof settings === "object" && "dashboard_refresh_secs" in settings) {
    const value = (settings as Record<string, unknown>).dashboard_refresh_secs;
    if (typeof value === "number" && Number.isFinite(value) && value > 0) return value;
  }
  return 5;
}

function stopPoll(entry: CacheEntry) {
  if (entry.timer !== null) {
    window.clearInterval(entry.timer);
    entry.timer = null;
  }
}

function schedulePoll(types: readonly string[], entry: CacheEntry) {
  stopPoll(entry);
  const backoff = 2 ** Math.min(entry.failures, 4);
  entry.timer = window.setInterval(
    () => {
      if (entry.subscribers.size > 0 && document.visibilityState === "visible") {
        void refreshCache(types, entry);
      }
    },
    intervalSecs(entry) * 1_000 * backoff,
  );
}

async function refreshCache(types: readonly string[], entry: CacheEntry): Promise<void> {
  if (entry.inFlight) return entry.inFlight;
  if (!("__TAURI_INTERNALS__" in window)) {
    entry.error = "Run inside the Tauri shell to read daemon data.";
    entry.loading = false;
    notify(entry);
    return;
  }
  entry.loading = true;
  entry.inFlight = (async () => {
    try {
      const next = await fetchUiSnapshot({ eventTypes: [...types], limit: 2_000 });
      const { generatedAt: _generatedAt, ...data } = next;
      const { generatedAt: _dashboardGeneratedAt, ...dashboardData } = data.dashboard;
      const version = JSON.stringify({ ...data, dashboard: dashboardData });
      if (version !== entry.version) {
        entry.raw = asRawSnapshot(next);
        entry.snapshot = next.dashboard;
        entry.version = version;
      }
      entry.failures = 0;
      if (entry.subscribers.size > 0) schedulePoll(types, entry);
      entry.error = null;
    } catch (cause) {
      entry.failures += 1;
      entry.error = cause instanceof Error ? cause.message : String(cause);
      if (entry.subscribers.size > 0) schedulePoll(types, entry);
    } finally {
      entry.loading = false;
      entry.inFlight = null;
      notify(entry);
    }
  })();
  notify(entry);
  return entry.inFlight;
}

/** Cached snapshot with coalesced fetches, dedupe and adaptive polling per filter. */
export function useUiSnapshot(
  enabled = true,
  eventTypes: readonly string[] = [],
): UiSnapshotState {
  const [, force] = useState(0);
  const typesKey = eventTypes.join(",");
  const types = useMemo(() => [...eventTypes], [typesKey]);

  useEffect(() => {
    if (!enabled) return;
    const entry = entryFor(types);
    const listener = () => force((value) => value + 1);
    entry.subscribers.add(listener);
    void refreshCache(types, entry);
    schedulePoll(types, entry);
    return () => {
      entry.subscribers.delete(listener);
      if (entry.subscribers.size === 0) stopPoll(entry);
    };
  }, [enabled, types]);

  const refresh = useCallback(async () => {
    await refreshCache(types, entryFor(types));
  }, [types]);

  const entry = entryFor(types);
  return {
    raw: entry.raw,
    snapshot: entry.snapshot,
    error: entry.error,
    loading: entry.loading,
    refresh,
  };
}
