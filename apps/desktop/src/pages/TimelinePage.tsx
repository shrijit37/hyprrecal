import { useMemo } from "react";

import { RawPage } from "@/components/raw-data";
import { useIsActivePage } from "@/App";
import { useUiSnapshot } from "@/hooks/use-ui-snapshot";

/** Timeline: one shared snapshot, with a memoized page-specific view. */
export function TimelinePage() {
  const isActive = useIsActivePage();
  const { raw, snapshot, error, loading, refresh } = useUiSnapshot(isActive);
  const panels = useMemo(
    () => [
        {
          title: "Derived timeline",
          format: "TimelineEntry[] · application/json",
          data: snapshot?.timeline ?? [],
          notice: "The dashboard's timeline view, limited to its newest entries.",
        },
        {
          title: "All log events",
          format: "LogEnvelope[] · application/json",
          data: raw?.events ?? [],
        },
    ],
    [raw, snapshot],
  );

  return (
    <RawPage
      title="Timeline"
      description="Time-backed observations, diffs, OCR and project events as raw records."
      raw={raw}
      error={error}
      loading={loading}
      refresh={refresh}
      panels={panels}
    />
  );
}
