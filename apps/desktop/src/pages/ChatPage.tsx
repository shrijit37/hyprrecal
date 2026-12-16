import { useMemo } from "react";

import { RawPage } from "@/components/raw-data";
import { useIsActivePage } from "@/App";
import { useUiSnapshot } from "@/hooks/use-ui-snapshot";
import { configSection } from "@/lib/raw-data-view";

/** Chat: one shared snapshot, with a memoized page-specific view. */
export function ChatPage() {
  const isActive = useIsActivePage();
  const { raw, error, loading, refresh } = useUiSnapshot(isActive);
  const panels = useMemo(
    () => [
        {
          title: "Chat config",
          format: "ChatConfig · application/json",
          data: configSection(raw?.config, "chat"),
        },
        {
          title: "MCP servers",
          format: "McpConfig · application/json",
          data: configSection(raw?.config, "mcp"),
        },
        {
          title: "Transcript",
          format: "ChatMessage[] · application/json",
          data: [],
          notice: "TODO(backend): no chat transcript endpoint is exposed yet.",
        },
    ],
    [raw],
  );

  return (
    <RawPage
      title="Chat"
      description="Copilot configuration and MCP servers as raw data. No transcript endpoint exists yet."
      raw={raw}
      error={error}
      loading={loading}
      refresh={refresh}
      panels={panels}
    />
  );
}
