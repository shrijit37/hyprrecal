import { useMemo } from "react";

import { RawPage } from "@/components/raw-data";
import { useIsActivePage } from "@/App";
import { useUiSnapshot } from "@/hooks/use-ui-snapshot";

/** Dashboard: one shared snapshot, with a memoized page-specific view. */
export function HomePage() {
  const isActive = useIsActivePage();
  const { raw, snapshot, error, loading, refresh } = useUiSnapshot(isActive);
  const panels = useMemo(
    () => [
        {
          title: "Dashboard snapshot",
          format: "DashboardSnapshot · application/json",
          data: snapshot,
          notice: snapshot?.notice,
        },
        {
          title: "Raw daemon records",
          format: "RawSnapshot · application/json",
          data: raw,
        },
    ],
    [raw, snapshot],
  );

  return (
    <RawPage
      title="Dashboard"
      description="Raw data for this screen. No design yet — the snapshot and the records it was derived from."
      raw={raw}
      error={error}
      loading={loading}
      refresh={refresh}
      panels={panels}
    />
  );
}
