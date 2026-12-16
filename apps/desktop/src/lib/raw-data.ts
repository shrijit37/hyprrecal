import { invoke } from "@tauri-apps/api/core";

import type { RawSnapshot } from "@/types/raw-data";

/** The GUI's read-only path to the daemon's raw config and log tail. */
export function fetchRawSnapshot(): Promise<RawSnapshot> {
  return invoke<RawSnapshot>("raw_snapshot");
}
