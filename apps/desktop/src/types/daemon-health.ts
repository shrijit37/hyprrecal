/** Mirrors `health.rs`. Every level is derived from observed signals, never
 * from configuration alone: a silent but configured endpoint reports
 * "unknown", not "ok". */

export type HealthLevel = "ok" | "degraded" | "error" | "unknown";

export interface ComponentHealth {
  id: string;
  label: string;
  level: HealthLevel;
  detail: string | null;
  checkedAt: string | null;
}

export interface HealthSummary {
  ok: number;
  degraded: number;
  error: number;
  unknown: number;
  /** Human aggregate, e.g. `All okay`, `1 warning`, `2 errors`. */
  label: string;
}

export interface DaemonHealth {
  daemonRunning: boolean;
  pid: number | null;
  components: ComponentHealth[];
  summary: HealthSummary;
  checkedAt: string | null;
}

/** Worst level across components, for the chip colour. */
export function worstLevel(health: DaemonHealth | null): HealthLevel {
  // No data yet is not an error; only a known stopped daemon is.
  if (!health) return "unknown";
  if (!health.daemonRunning) return "error";
  let worst: HealthLevel = "ok";
  for (const component of health.components) {
    worst = rank(component.level) > rank(worst) ? component.level : worst;
  }
  return worst;
}

function rank(level: HealthLevel): number {
  switch (level) {
    case "error":
      return 3;
    case "degraded":
      return 2;
    case "unknown":
      return 1;
    default:
      return 0;
  }
}

export function levelVariant(level: HealthLevel): "success" | "warning" | "destructive" | "secondary" | "outline" {
  switch (level) {
    case "ok":
      return "success";
    case "degraded":
      return "warning";
    case "error":
      return "destructive";
    default:
      return "outline";
  }
}
