/** Mirrors `raw_data.rs`. A verbatim, read-only view of daemon data. */
export interface RawSnapshot {
  generatedAt: string;
  /** `daemon-socket` when live, `log-file` when read from disk. */
  source: string;
  pid: number | null;
  /** Config with secrets redacted. Only env var *names* are kept. */
  config: Record<string, unknown>;
  /** Raw log envelopes: `{ seq, timestamp, event_type, payload }`. */
  events: RawEvent[];
  notice: string | null;
}

export interface RawEvent {
  seq?: number;
  timestamp?: string;
  event_type?: string;
  payload?: unknown;
  [key: string]: unknown;
}
