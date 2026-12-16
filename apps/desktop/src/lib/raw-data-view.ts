import type { RawEvent } from "@/types/raw-data";

/** Keep only the log envelopes whose event_type matches one of `types`. */
export function eventsOfType(
  events: RawEvent[] | undefined,
  types: string[],
): RawEvent[] {
  if (!events) return [];
  const wanted = new Set(types);
  return events.filter(
    (event) => event.event_type !== undefined && wanted.has(event.event_type),
  );
}

/** A named section of the raw config, or `null` when it is not available yet. */
export function configSection(
  config: Record<string, unknown> | null | undefined,
  key: string,
): unknown {
  return config?.[key] ?? null;
}
