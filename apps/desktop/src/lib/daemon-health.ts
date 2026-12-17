import { invoke } from "@tauri-apps/api/core";

import type { DaemonHealth } from "@/types/daemon-health";

/** One bounded IPC read of the daemon's observed health. */
export function fetchDaemonHealth(): Promise<DaemonHealth> {
  return invoke<DaemonHealth>("daemon_health");
}
