import { RawPage } from "@/components/raw-data";
import { useDashboard } from "@/hooks/use-dashboard";
import { useRawData } from "@/hooks/use-raw-data";
import { configSection } from "@/lib/raw-data-view";

/** Settings: the live config (secrets redacted) plus derived daemon status. */
export function SettingsPage() {
  const { raw, error, loading, refresh } = useRawData(true);
  const { snapshot } = useDashboard(true);

  return (
    <RawPage
      title="Settings"
      description="The config the daemon is actually running with. Secret values are redacted; only env var names remain."
      raw={raw}
      error={error}
      loading={loading}
      refresh={refresh}
      panels={[
        {
          title: "Full config",
          format: "Config · application/json",
          data: raw?.config ?? null,
        },
        {
          title: "GUI settings",
          format: "GuiSettings · application/json",
          data: configSection(raw?.config, "gui_settings"),
        },
        {
          title: "Daemon status",
          format: "DaemonStatus · application/json",
          data: snapshot?.daemon ?? null,
        },
      ]}
    />
  );
}
