import { useMemo } from "react";

import { RawPage } from "@/components/raw-data";
import { useIsActivePage } from "@/App";
import { useUiSnapshot } from "@/hooks/use-ui-snapshot";
import { eventsOfType } from "@/lib/raw-data-view";
import { configSection } from "@/lib/raw-data-view";

/** Privacy / Data: one shared snapshot, with a memoized page-specific view. */
export function PrivacyPage() {
  const isActive = useIsActivePage();
  const { raw, error, loading, refresh } = useUiSnapshot(isActive, ["capture_skipped","focus_unavailable"]);
  const panels = useMemo(
    () => [
        {
          title: "Privacy config",
          format: "PrivacyConfig · application/json",
          data: configSection(raw?.config, "privacy"),
        },
        {
          title: "Skip events",
          format: "capture_skipped | focus_unavailable[] · application/json",
          data: eventsOfType(raw?.events, ["capture_skipped", "focus_unavailable"]),
          notice: "Skipped windows are recorded as events, never as frame content.",
        },
    ],
    [raw],
  );

  return (
    <RawPage
      title="Privacy / Data"
      description="Skip rules, skip events and retention settings as recorded by the daemon."
      raw={raw}
      error={error}
      loading={loading}
      refresh={refresh}
      panels={panels}
    />
  );
}
