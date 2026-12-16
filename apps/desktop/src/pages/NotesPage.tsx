import { RawPage } from "@/components/raw-data";
import { useRawData } from "@/hooks/use-raw-data";
import { eventsOfType } from "@/lib/raw-data-view";

/** Notes: any note events in the log; there is no notes endpoint yet. */
export function NotesPage() {
  const { raw, error, loading, refresh } = useRawData(true);

  return (
    <RawPage
      title="Notes"
      description="Note records from the log, raw."
      raw={raw}
      error={error}
      loading={loading}
      refresh={refresh}
      panels={[
        {
          title: "Note events",
          format: "note[] · application/json",
          data: eventsOfType(raw?.events, ["note", "note_created", "note_updated"]),
          notice: "TODO(backend): no note persistence or IPC command exists yet.",
        },
      ]}
    />
  );
}
