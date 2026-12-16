import { useMemo } from "react";

import { RawPage } from "@/components/raw-data";
import { useIsActivePage } from "@/App";
import { useUiSnapshot } from "@/hooks/use-ui-snapshot";
import { eventsOfType } from "@/lib/raw-data-view";
import { configSection } from "@/lib/raw-data-view";

/** Projects: one shared snapshot, with a memoized page-specific view. */
export function ProjectsPage() {
  const isActive = useIsActivePage();
  const { raw, error, loading, refresh } = useUiSnapshot(isActive, ["project_inference"]);
  const panels = useMemo(
    () => [
        {
          title: "Project inference events",
          format: "project_inference[] · application/json",
          data: eventsOfType(raw?.events, ["project_inference"]),
          notice: "Empty when no inference job has run yet.",
        },
        {
          title: "Project tracking config",
          format: "ProjectTrackingConfig · application/json",
          data: configSection(raw?.config, "project_tracking"),
        },
    ],
    [raw],
  );

  return (
    <RawPage
      title="Projects"
      description="Project inference events and project-tracking configuration, raw."
      raw={raw}
      error={error}
      loading={loading}
      refresh={refresh}
      panels={panels}
    />
  );
}
