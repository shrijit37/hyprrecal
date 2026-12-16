import { useMemo } from "react";

import { RawPage } from "@/components/raw-data";
import { useIsActivePage } from "@/App";
import { useUiSnapshot } from "@/hooks/use-ui-snapshot";
import { eventsOfType } from "@/lib/raw-data-view";
import { configSection } from "@/lib/raw-data-view";

/** Summaries: one shared snapshot, with a memoized page-specific view. */
export function SummariesPage() {
  const isActive = useIsActivePage();
  const { raw, error, loading, refresh } = useUiSnapshot(isActive, ["summary"]);
  const panels = useMemo(
    () => [
        {
          title: "Summary events",
          format: "summary[] · application/json",
          data: eventsOfType(raw?.events, ["summary"]),
          notice: "Empty until the hourly/daily jobs produce a record.",
        },
        {
          title: "Summary config",
          format: "SummaryConfig · application/json",
          data: configSection(raw?.config, "summaries"),
        },
    ],
    [raw],
  );

  return (
    <RawPage
      title="Summaries"
      description="Hourly/daily summary records and their config, raw."
      raw={raw}
      error={error}
      loading={loading}
      refresh={refresh}
      panels={panels}
    />
  );
}
