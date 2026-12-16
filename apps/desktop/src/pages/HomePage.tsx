import { RawPage } from "@/components/raw-data";
import { useDashboard } from "@/hooks/use-dashboard";
import { useRawData } from "@/hooks/use-raw-data";

/** Dashboard: the aggregated snapshot and the raw records behind it. */
export function HomePage() {
  const { raw, error, loading, refresh } = useRawData(true);
  const { snapshot } = useDashboard(true);

  return (
    <RawPage
      title="Dashboard"
      description="Raw data for this screen. No design yet — the snapshot and the records it was derived from."
      raw={raw}
      error={error}
      loading={loading}
      refresh={refresh}
      panels={[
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
      ]}
    />
  );
}
