import { useCallback, useEffect, useState } from "react";

import { fetchDaemonHealth } from "@/lib/daemon-health";
import type { DaemonHealth } from "@/types/daemon-health";

export interface DaemonHealthState {
  health: DaemonHealth | null;
  error: string | null;
  loading: boolean;
  refresh: () => Promise<void>;
}

/** Shared cache: the sidebar footer is always mounted, so one cache serves every page. */
let cached: DaemonHealth | null = null;
let subscribers = new Set<() => void>();
let timer: number | null = null;
let failures = 0;
let error: string | null = null;
let loading = true;
let generation = 0;

function notify() {
  for (const listener of subscribers) listener();
}

function stopPoll() {
  if (timer !== null) {
    window.clearInterval(timer);
    timer = null;
  }
}

function schedulePoll() {
  stopPoll();
  const backoff = 2 ** Math.min(failures, 4);
  timer = window.setInterval(
    () => {
      if (subscribers.size > 0 && document.visibilityState === "visible") {
        void refreshCache();
      }
    },
    5_000 * backoff,
  );
}

async function refreshCache(): Promise<void> {
  // Only the newest invocation may apply its result: polls, mount effects and
  // manual refreshes can overlap, and a slow older read must not overwrite
  // fresh health or clobber its backoff state.
  const mine = ++generation;
  if (!("__TAURI_INTERNALS__" in window)) {
    error = "Run inside the Tauri shell to read daemon data.";
    loading = false;
    notify();
    // Keep the polling loop alive outside Tauri too: an explicit refresh (or a
    // shell appearing later) must not leave the cache permanently stale.
    if (subscribers.size > 0) schedulePoll();
    return;
  }
  try {
    const next = await fetchDaemonHealth();
    if (mine !== generation) return;
    cached = next;
    failures = 0;
    error = null;
  } catch (cause) {
    if (mine !== generation) return;
    failures += 1;
    error = cause instanceof Error ? cause.message : String(cause);
    // Do not present an earlier success as current while reads keep failing.
    cached = null;
  } finally {
    if (mine !== generation) return;
    loading = false;
    notify();
    if (subscribers.size > 0) schedulePoll();
  }
}

/** Cached daemon health with adaptive polling, polled only while visible. */
export function useDaemonHealth(): DaemonHealthState {
  const [, force] = useState(0);
  // A stable listener is required: notify() renders this component, and an
  // unstable identity would re-run the effect (and refreshCache) on every
  // notify, creating an endless refresh loop.
  const listener = useCallback(() => force((value) => value + 1), []);

  useEffect(() => {
    subscribers.add(listener);
    void refreshCache();
    schedulePoll();
    return () => {
      subscribers.delete(listener);
      if (subscribers.size === 0) stopPoll();
    };
  }, [listener]);

  useEffect(() => {
    const onVisible = () => {
      if (document.visibilityState === "visible") void refreshCache();
    };
    document.addEventListener("visibilitychange", onVisible);
    return () => document.removeEventListener("visibilitychange", onVisible);
  }, []);

  const refresh = useCallback(async () => {
    await refreshCache();
  }, []);

  return { health: cached, error, loading, refresh };
}
