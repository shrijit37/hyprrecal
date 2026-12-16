import { RawPage } from "@/components/raw-data";
import { useDashboard } from "@/hooks/use-dashboard";
import { useRawData } from "@/hooks/use-raw-data";

/** Timeline: the derived entries and the full raw event tail they come from. */
export function TimelinePage() {
  const { raw, error, loading, refresh } = useRawData(true);
  const { snapshot } = useDashboard(true);

  return (
    <RawPage
      title="Timeline"
      description="Time-backed observations, diffs, OCR and project events as raw records."
      raw={raw}
      error={error}
      loading={loading}
      refresh={refresh}
      panels={[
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
      ]}
    />
  );
}
