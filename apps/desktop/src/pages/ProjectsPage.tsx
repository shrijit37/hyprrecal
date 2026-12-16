import { RawPage } from "@/components/raw-data";
import { useRawData } from "@/hooks/use-raw-data";
import { configSection, eventsOfType } from "@/lib/raw-data-view";

/** Projects: project inference records and the config that gates them. */
export function ProjectsPage() {
  const { raw, error, loading, refresh } = useRawData(true);

  return (
    <RawPage
      title="Projects"
      description="Project inference events and project-tracking configuration, raw."
      raw={raw}
      error={error}
      loading={loading}
      refresh={refresh}
      panels={[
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
      ]}
    />
  );
}
