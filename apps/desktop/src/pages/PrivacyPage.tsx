import { RawPage } from "@/components/raw-data";
import { useRawData } from "@/hooks/use-raw-data";
import { configSection, eventsOfType } from "@/lib/raw-data-view";

/** Privacy / Data: skip rules, skip events and retention configuration, raw. */
export function PrivacyPage() {
  const { raw, error, loading, refresh } = useRawData(true);

  return (
    <RawPage
      title="Privacy / Data"
      description="Skip rules, skip events and retention settings as recorded by the daemon."
      raw={raw}
      error={error}
      loading={loading}
      refresh={refresh}
      panels={[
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
      ]}
    />
  );
}
