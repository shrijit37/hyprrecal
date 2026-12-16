import { useMemo } from "react";

import { RawPage } from "@/components/raw-data";
import { useIsActivePage } from "@/App";
import { useUiSnapshot } from "@/hooks/use-ui-snapshot";
import { eventsOfType } from "@/lib/raw-data-view";

/** Notes: one shared snapshot, with a memoized page-specific view. */
export function NotesPage() {
  const isActive = useIsActivePage();
  const { raw, error, loading, refresh } = useUiSnapshot(isActive, ["note","note_created","note_updated"]);
  const panels = useMemo(
    () => [
        {
          title: "Note events",
          format: "note[] · application/json",
          data: eventsOfType(raw?.events, ["note", "note_created", "note_updated"]),
          notice: "TODO(backend): no note persistence or IPC command exists yet.",
        },
    ],
    [raw],
  );

  return (
    <RawPage
      title="Notes"
      description="Note records from the log, raw."
      raw={raw}
      error={error}
      loading={loading}
      refresh={refresh}
      panels={panels}
    />
  );
}
