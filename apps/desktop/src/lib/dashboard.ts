import { invoke } from "@tauri-apps/api/core";

import type { DashboardSnapshot } from "@/types/dashboard";

/** The only GUI read path for daemon data. No mock data, no fallback figures. */
export function fetchDashboardSnapshot(): Promise<DashboardSnapshot> {
  return invoke<DashboardSnapshot>("dashboard_snapshot");
}

export function runningInsideTauri(): boolean {
  return typeof window !== "undefined" && "__TAURI_INTERNALS__" in window;
}
