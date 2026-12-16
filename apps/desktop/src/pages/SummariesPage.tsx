import { RawPage } from "@/components/raw-data";
import { useRawData } from "@/hooks/use-raw-data";
import { configSection, eventsOfType } from "@/lib/raw-data-view";

/** Summaries: hourly/daily summary records and their config, raw. */
export function SummariesPage() {
  const { raw, error, loading, refresh } = useRawData(true);

  return (
    <RawPage
      title="Summaries"
      description="Summary job output and summary configuration, raw."
      raw={raw}
      error={error}
      loading={loading}
      refresh={refresh}
      panels={[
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
      ]}
    />
  );
}
