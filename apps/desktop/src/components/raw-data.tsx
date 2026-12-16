import { useEffect, useMemo, useState } from "react";

import { Badge } from "@/components/kino/badge";
import { Button } from "@/components/kino/button";
import {
  Card,
  CardContent,
  CardHeader,
  CardTitle,
} from "@/components/kino/card";
import { ScrollArea } from "@/components/kino/scroll-area";
import { Spinner } from "@/components/kino/spinner";
import type { RawSnapshot } from "@/types/raw-data";
import {
  ChevronDownIcon,
  ChevronRightIcon,
  RotateCwIcon,
} from "lucide-react";

// Large containers start closed and long strings start truncated so a big
// response still fits on screen. Every node can be opened individually, or all
// at once with the controls above the tree.
const AUTO_COLLAPSE_DEPTH = 2;
const AUTO_COLLAPSE_ITEMS = 8;
const MAX_STRING_CHARS = 240;
const MAX_PREVIEW_CHARS = 6_000;

type Mode = "auto" | "expand" | "collapse";

function isContainer(value: unknown): value is Record<string, unknown> | unknown[] {
  return value !== null && typeof value === "object";
}

function entriesOf(value: Record<string, unknown> | unknown[]): [string, unknown][] {
  return Array.isArray(value)
    ? value.map((item, index) => [String(index), item])
    : Object.entries(value);
}

function sizeLabel(text: string): string {
  const bytes = new TextEncoder().encode(text).length;
  if (bytes < 1_024) return `${bytes} B`;
  if (bytes < 1_024 * 1_024) return `${(bytes / 1_024).toFixed(1)} KB`;
  return `${(bytes / (1_024 * 1_024)).toFixed(1)} MB`;
}

function PrimitiveNode({ name, value }: { name?: string; value: unknown }) {
  const [showFull, setShowFull] = useState(false);
  const text = value === undefined ? "undefined" : (JSON.stringify(value) ?? String(value));
  const tooLong = text.length > MAX_STRING_CHARS;
  const shown = tooLong && !showFull ? `${text.slice(0, MAX_STRING_CHARS)}…` : text;

  return (
    <div className="flex min-w-0 items-start gap-1 py-px font-mono text-xs leading-5">
      <span className="w-4 shrink-0" aria-hidden />
      {name !== undefined ? (
        <span className="shrink-0 text-muted-foreground">{name}:</span>
      ) : null}
      <span className="min-w-0 whitespace-pre-wrap break-all">{shown}</span>
      {tooLong ? (
        <Button
          size="xs"
          variant="ghost"
          className="h-5 shrink-0 px-1.5 text-[10px]"
          onClick={() => setShowFull((current) => !current)}
        >
          {showFull ? "less" : `+${text.length - MAX_STRING_CHARS} chars`}
        </Button>
      ) : null}
    </div>
  );
}

function ContainerNode({
  name,
  value,
  depth,
  mode,
}: {
  name?: string;
  value: Record<string, unknown> | unknown[];
  depth: number;
  mode: Mode;
}) {
  const entries = useMemo(() => entriesOf(value), [value]);
  const count = entries.length;
  const array = Array.isArray(value);
  const shouldOpen =
    mode === "expand" ||
    (mode === "auto" && depth < AUTO_COLLAPSE_DEPTH && count <= AUTO_COLLAPSE_ITEMS);
  const [open, setOpen] = useState(shouldOpen);

  useEffect(() => setOpen(shouldOpen), [shouldOpen]);

  const toggle = () => setOpen((current) => !current);
  const openBracket = array ? "[" : "{";
  const closeBracket = array ? "]" : "}";

  return (
    <div className="min-w-0">
      <div className="flex min-w-0 items-start gap-1 py-px font-mono text-xs leading-5">
        <button
          type="button"
          onClick={toggle}
          aria-expanded={open}
          aria-label={open ? "Collapse node" : "Expand node"}
          className="text-muted-foreground inline-flex size-4 shrink-0 items-center justify-center rounded-sm hover:bg-foreground/5"
        >
          {open ? <ChevronDownIcon className="size-3" /> : <ChevronRightIcon className="size-3" />}
        </button>
        {name !== undefined ? (
          <span className="shrink-0 text-muted-foreground">{name}:</span>
        ) : null}
        <button type="button" onClick={toggle} className="min-w-0 truncate text-left">
          {open ? openBracket : `${openBracket} … ${closeBracket}`}
        </button>
        {!open ? (
          <span className="text-muted-foreground shrink-0 text-[10px]">
            {count} {array ? "items" : "keys"}
          </span>
        ) : null}
      </div>
      {open ? (
        <div className="ml-1.5 border-l pl-2">
          {entries.map(([childName, childValue]) => (
            <JsonNode
              key={childName}
              name={childName}
              value={childValue}
              depth={depth + 1}
              mode={mode}
            />
          ))}
          <div className="font-mono text-xs leading-5 text-muted-foreground">{closeBracket}</div>
        </div>
      ) : null}
    </div>
  );
}

function JsonNode({
  name,
  value,
  depth,
  mode,
}: {
  name?: string;
  value: unknown;
  depth: number;
  mode: Mode;
}) {
  return isContainer(value) ? (
    <ContainerNode name={name} value={value} depth={depth} mode={mode} />
  ) : (
    <PrimitiveNode name={name} value={value} />
  );
}

function JsonTree({ data, mode }: { data: unknown; mode: Mode }) {
  return (
    <div className="min-w-0 py-1 pr-1">
      <JsonNode value={data} depth={0} mode={mode} />
    </div>
  );
}

export interface DataPanelProps {
  title: string;
  /** Shown at the top of the panel, e.g. `DashboardSnapshot · application/json`. */
  format: string;
  data: unknown;
  notice?: string | null;
}

/** One raw-data surface: format label, size, collapsible JSON, raw-text fallback. */
export function DataPanel({ title, format, data, notice }: DataPanelProps) {
  const [mode, setMode] = useState<Mode>("auto");
  const [view, setView] = useState<"tree" | "text">("tree");
  const [showAllText, setShowAllText] = useState(false);

  const text = useMemo(() => JSON.stringify(data, null, 2) ?? "null", [data]);
  const long = text.length > MAX_PREVIEW_CHARS;
  const preview = !showAllText && long ? `${text.slice(0, MAX_PREVIEW_CHARS)}\n… truncated` : text;
  const count =
    Array.isArray(data)
      ? `${data.length} items`
      : isContainer(data)
        ? `${Object.keys(data).length} keys`
        : "value";

  return (
    <Card className="min-w-0">
      <CardHeader className="border-b">
        <div className="flex flex-wrap items-center justify-between gap-2">
          <div className="flex min-w-0 flex-wrap items-center gap-2">
            <CardTitle className="text-base">{title}</CardTitle>
            <Badge variant="secondary" className="font-mono text-[10px]">
              {format}
            </Badge>
            <Badge variant="outline" className="font-mono text-[10px]">
              {count}
            </Badge>
            <Badge variant="outline" className="font-mono text-[10px]">
              {sizeLabel(text)}
            </Badge>
          </div>
          <div className="flex shrink-0 flex-wrap items-center gap-1">
            <Button
              size="xs"
              variant={mode === "auto" ? "secondary" : "ghost"}
              onClick={() => setMode("auto")}
            >
              Auto
            </Button>
            <Button
              size="xs"
              variant={mode === "expand" ? "secondary" : "ghost"}
              onClick={() => setMode("expand")}
            >
              Expand all
            </Button>
            <Button
              size="xs"
              variant={mode === "collapse" ? "secondary" : "ghost"}
              onClick={() => setMode("collapse")}
            >
              Collapse all
            </Button>
            <Button
              size="xs"
              variant={view === "tree" ? "secondary" : "ghost"}
              onClick={() => setView("tree")}
            >
              Tree
            </Button>
            <Button
              size="xs"
              variant={view === "text" ? "secondary" : "ghost"}
              onClick={() => setView("text")}
            >
              Raw text
            </Button>
          </div>
        </div>
      </CardHeader>
      <CardContent className="min-w-0">
        {notice ? (
          <p className="text-warning-foreground mb-2 text-xs">{notice}</p>
        ) : null}
        <ScrollArea
          className="max-h-[min(55vh,640px)] rounded-(--control-radius) border bg-background/40"
          aria-label={`${title} JSON`}
        >
          {view === "tree" ? (
            <JsonTree data={data} mode={mode} />
          ) : (
            <div className="min-w-0 p-2">
              <pre className="font-mono text-xs leading-5 whitespace-pre-wrap break-all">
                {preview}
              </pre>
              {long ? (
                <Button
                  size="xs"
                  variant="ghost"
                  className="mt-2"
                  onClick={() => setShowAllText((current) => !current)}
                >
                  {showAllText
                    ? "Truncate"
                    : `Show remaining ${text.length - MAX_PREVIEW_CHARS} chars`}
                </Button>
              ) : null}
            </div>
          )}
        </ScrollArea>
      </CardContent>
    </Card>
  );
}

export interface RawPageProps {
  title: string;
  description?: string;
  raw: RawSnapshot | null;
  error: string | null;
  loading: boolean;
  refresh: () => Promise<void>;
  panels: DataPanelProps[];
}

/** Page shell: source/format header, refresh, notice, then the raw panels. */
export function RawPage({
  title,
  description,
  raw,
  error,
  loading,
  refresh,
  panels,
}: RawPageProps) {
  const notice = error ?? raw?.notice ?? null;

  return (
    <section className="@container flex w-full flex-col gap-(--surface-gap)">
      <header className="flex flex-wrap items-start justify-between gap-3">
        <div className="flex min-w-0 flex-col gap-1">
          <h1 className="text-2xl font-medium tracking-tight">{title}</h1>
          <p className="text-muted-foreground text-sm tabular-nums">
            {raw ? `${raw.source} · pid ${raw.pid ?? "—"} · ${raw.generatedAt}` : "Loading…"}
          </p>
          {description ? (
            <p className="text-muted-foreground text-xs">{description}</p>
          ) : null}
        </div>
        <div className="flex shrink-0 items-center gap-2">
          {raw?.pid != null ? <Badge variant="success">Daemon running</Badge> : null}
          <Button
            size="sm"
            variant="outline"
            onClick={() => void refresh()}
            disabled={loading}
          >
            {loading ? (
              <Spinner data-icon="inline-start" />
            ) : (
              <RotateCwIcon data-icon="inline-start" />
            )}
            Refresh
          </Button>
        </div>
      </header>

      {notice ? (
        <Card className="border-warning/30">
          <CardContent className="flex flex-wrap items-center gap-2 text-sm">
            <Badge variant="warning">Notice</Badge>
            <span className="text-muted-foreground min-w-0 flex-1">{notice}</span>
          </CardContent>
        </Card>
      ) : null}

      {panels.map((panel) => (
        <DataPanel key={panel.title} {...panel} />
      ))}
    </section>
  );
}
