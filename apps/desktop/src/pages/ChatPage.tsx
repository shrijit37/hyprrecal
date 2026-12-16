import { RawPage } from "@/components/raw-data";
import { useRawData } from "@/hooks/use-raw-data";
import { configSection } from "@/lib/raw-data-view";

/** Chat: everything the backend currently holds for the copilot screen. */
export function ChatPage() {
  const { raw, error, loading, refresh } = useRawData(true);

  return (
    <RawPage
      title="Chat"
      description="Copilot configuration and MCP servers as raw data. No transcript endpoint exists yet."
      raw={raw}
      error={error}
      loading={loading}
      refresh={refresh}
      panels={[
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
      ]}
    />
  );
}
