import { invoke } from "@tauri-apps/api/core";

import type { DashboardSnapshot } from "@/types/dashboard";
import type { RawEvent, RawSnapshot } from "@/types/raw-data";

export interface UiSnapshot {
  generatedAt: string;
  source: string;
  pid: number | null;
  config: Record<string, unknown>;
  events: unknown[];
  notice: string | null;
  dashboard: DashboardSnapshot;
}

export interface SnapshotOptions {
  limit?: number;
  eventTypes?: string[];
}

/** One bounded IPC read per poll, shared by every page. */
export function fetchUiSnapshot(options: SnapshotOptions = {}): Promise<UiSnapshot> {
  return invoke<UiSnapshot>("ui_snapshot", {
    options: {
      limit: options.limit ?? 2_000,
      eventTypes: options.eventTypes ?? [],
    },
  });
}

export function asRawSnapshot(snapshot: UiSnapshot): RawSnapshot {
  return {
    generatedAt: snapshot.generatedAt,
    source: snapshot.source,
    pid: snapshot.pid,
    config: snapshot.config,
    events: snapshot.events as RawEvent[],
    notice: snapshot.notice,
  };
}
