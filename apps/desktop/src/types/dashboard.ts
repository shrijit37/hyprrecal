/** Mirrors `dashboard.rs`. All instants are RFC 3339 with an offset. */
export interface DaemonStatus {
  running: boolean;
  pid: number | null;
  captureIntervalSecs: number;
  captureTimeoutMs: number;
  databaseConfigured: boolean;
  ocrEnabled: boolean;
  embeddingsEnabled: boolean;
  skipRulesEnabled: boolean;
  retentionMode: string;
  dashboardRefreshSecs: number;
}

export interface TodayMetrics {
  date: string;
  captures: number;
  changed: number;
  idle: number;
  idleRatio: number;
  activeMinutes: number;
  skipped: number;
  focusUnavailable: number;
  ocrResults: number;
  embeddings: number;
  errors: number;
}

export interface FocusCardData {
  class: string;
  title: string;
  workspace: number;
  monitor: number;
  observedAt: string;
  skipped: boolean;
  skipReason: string | null;
}

export interface TimelineEntryData {
  at: string;
  kind: string;
  title: string;
  detail: string | null;
}

export interface DashboardSnapshot {
  generatedAt: string;
  daemon: DaemonStatus;
  today: TodayMetrics;
  currentFocus: FocusCardData | null;
  timeline: TimelineEntryData[];
  logAvailable: boolean;
  notice: string | null;
}
