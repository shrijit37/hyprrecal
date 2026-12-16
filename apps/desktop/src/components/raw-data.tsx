import {
  memo,
  startTransition,
  useCallback,
  useDeferredValue,
  useEffect,
  useLayoutEffect,
  useMemo,
  useRef,
  useState,
} from "react";

import { Badge } from "@/components/kino/badge";
import { Button } from "@/components/kino/button";
import { Card, CardContent, CardHeader, CardTitle } from "@/components/kino/card";
import { ScrollArea } from "@/components/kino/scroll-area";
import { Skeleton, SkeletonText } from "@/components/kino/skeleton";
import { Spinner } from "@/components/kino/spinner";
import type { RawSnapshot } from "@/types/raw-data";
import { ChevronDownIcon, ChevronRightIcon, RotateCwIcon } from "lucide-react";

const AUTO_COLLAPSE_DEPTH = 2;
const AUTO_COLLAPSE_ITEMS = 8;
const MAX_STRING_CHARS = 240;
const MAX_PREVIEW_CHARS = 6_000;
const TREE_WINDOW = 100;

type Mode = "auto" | "expand" | "collapse";

function isContainer(value: unknown): value is Record<string, unknown> | unknown[] {
  return value !== null && typeof value === "object";
}

function entriesOf(value: Record<string, unknown> | unknown[]): [string, unknown][] {
  return Array.isArray(value)
    ? value.map((item, index) => [String(index), item])
    : Object.entries(value);
}

function sizeLabel(bytes: number): string {
  if (bytes < 1_024) return `${bytes} B`;
  if (bytes < 1_024 * 1_024) return `${(bytes / 1_024).toFixed(1)} KB`;
  return `${(bytes / (1_024 * 1_024)).toFixed(1)} MB`;
}

function byteLength(text: string): number {
  return new TextEncoder().encode(text).length;
}

const PrimitiveNode = memo(function PrimitiveNode({
  name,
  value,
}: {
  name?: string;
  value: unknown;
}) {
  const [showFull, setShowFull] = useState(false);
  const text = useMemo(
    () => (value === undefined ? "undefined" : (JSON.stringify(value) ?? String(value))),
    [value],
  );
  const tooLong = text.length > MAX_STRING_CHARS;
  const shown = tooLong && !showFull ? `${text.slice(0, MAX_STRING_CHARS)}…` : text;

  return (
    <div className="flex min-w-0 items-start gap-1 py-px font-mono text-xs leading-5">
      <span className="w-4 shrink-0" aria-hidden />
      {name !== undefined ? <span className="shrink-0 text-muted-foreground">{name}:</span> : null}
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
});

const ContainerNode = memo(function ContainerNode({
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
  const array = Array.isArray(value);
  const autoOpen =
    mode === "expand" ||
    (mode === "auto" && depth < AUTO_COLLAPSE_DEPTH && entries.length <= AUTO_COLLAPSE_ITEMS);
  const [userOpen, setUserOpen] = useState<boolean | null>(null);
  useEffect(() => setUserOpen(null), [autoOpen]);
  const open = userOpen ?? autoOpen;
  const [start, setStart] = useState(0);
  const scroller = useRef<HTMLDivElement | null>(null);
  const rows = useRef<HTMLDivElement | null>(null);
  const heights = useRef<number[]>([]);
  const prevStart = useRef(start);

  // Clamp the window when the row count shrinks; keep position on identity-only refreshes.
  useEffect(() => {
    setStart((current) => Math.min(current, Math.max(0, entries.length - 1)));
  }, [entries.length]);

  useEffect(() => {
    heights.current.length = entries.length;
  }, [entries.length]);

  const toggle = useCallback(() => setUserOpen((current) => !(current ?? autoOpen)), [autoOpen]);

  const visible = open ? entries.slice(start, start + TREE_WINDOW) : [];

  const heightOf = useCallback((index: number) => heights.current[index] ?? 22, []);
  const heightSum = useCallback(
    (from: number, to: number) => {
      let total = 0;
      const end = Math.min(to, entries.length);
      for (let i = Math.max(0, from); i < end; i++) total += heightOf(i);
      return total;
    },
    [entries.length, heightOf],
  );

  useLayoutEffect(() => {
    const rowEls = rows.current?.children;
    if (!rowEls) return;
    for (let i = 0; i < rowEls.length; i++) {
      const el = rowEls[i];
      if (el instanceof HTMLElement) heights.current[start + i] = el.getBoundingClientRect().height;
    }
  }, [start, visible.length, entries.length]);

  // Keep the viewport on the same content when the window slides: growing the
  // top spacer pushes rows down, so compensate scrollTop by the skipped height.
  useLayoutEffect(() => {
    const node = scroller.current;
    if (!node || prevStart.current === start) return;
    const delta = heightSum(prevStart.current, start);
    prevStart.current = start;
    node.scrollTop += delta;
  }, [start, heightSum]);

  // Only mounted rows exist in the DOM; scroll moves the window in batches.
  useEffect(() => {
    if (!open || entries.length <= TREE_WINDOW) return;
    const node = scroller.current;
    if (!node) return;
    const loadMore = () => {
      if (node.scrollTop < heightSum(0, Math.max(0, start - TREE_WINDOW))) {
        setStart(Math.max(0, start - TREE_WINDOW));
        return;
      }
      const remaining = entries.length - start;
      if (remaining <= TREE_WINDOW || node.scrollTop + node.clientHeight < node.scrollHeight - 160) {
        return;
      }
      setStart(Math.min(start + TREE_WINDOW, entries.length));
    };
    node.addEventListener("scroll", loadMore, { passive: true });
    return () => node.removeEventListener("scroll", loadMore);
  }, [entries.length, open, start, heightSum]);

  const openBracket = array ? "[" : "{";
  const closeBracket = array ? "]" : "}";
  const topSpacer = heightSum(0, start);
  const bottomSpacer = heightSum(start + visible.length, entries.length);

  return (
    <div className="min-w-0">
      <div className="flex min-w-0 items-start gap-1 py-px font-mono text-xs leading-5">
        <Button
          variant="ghost"
          size="icon-xs"
          onClick={toggle}
          aria-expanded={open}
          aria-label={open ? "Collapse node" : "Expand node"}
          className="text-muted-foreground"
        >
          {open ? <ChevronDownIcon /> : <ChevronRightIcon />}
        </Button>
        {name !== undefined ? <span className="shrink-0 text-muted-foreground">{name}:</span> : null}
        <Button
          variant="ghost"
          size="xs"
          onClick={toggle}
          className="h-auto min-w-0 px-1 py-px text-left"
        >
          {open ? openBracket : `${openBracket} … ${closeBracket}`}
        </Button>
        {!open ? (
          <span className="shrink-0 text-[10px] text-muted-foreground">
            {entries.length} {array ? "items" : "keys"}
          </span>
        ) : null}
      </div>
      {open ? (
        <div ref={scroller} className="ml-1.5 max-h-96 overflow-auto border-l pl-2">
          <div style={{ height: topSpacer }} aria-hidden />
          <div ref={rows}>
          {visible.map(([childName, childValue]) => (
            <JsonNode
              key={childName}
              name={childName}
              value={childValue}
              depth={depth + 1}
              mode={mode}
            />
          ))}
          </div>
          <div style={{ height: bottomSpacer }} aria-hidden />
          {entries.length > start + TREE_WINDOW ? (
            <div className="font-mono text-xs leading-5 text-muted-foreground">
              Showing {start + visible.length} of {entries.length}; scroll for more
            </div>
          ) : null}
          <div className="font-mono text-xs leading-5 text-muted-foreground">{closeBracket}</div>
        </div>
      ) : null}
    </div>
  );
});

const JsonNode = memo(function JsonNode({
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
});

function JsonTree({ data, mode }: { data: unknown; mode: Mode }) {
  return (
    <div className="min-w-0 py-1 pr-1 [content-visibility:auto] [contain-intrinsic-size:auto_320px]">
      <JsonNode value={data} depth={0} mode={mode} />
    </div>
  );
}

export interface DataPanelProps {
  title: string;
  format: string;
  data: unknown;
  notice?: string | null;
}

/** One raw-data surface: format label, size, collapsible JSON, raw-text fallback. */
export const DataPanel = memo(function DataPanel({ title, format, data, notice }: DataPanelProps) {
  const [mode, setMode] = useState<Mode>("auto");
  const [view, setView] = useState<"tree" | "text">("tree");
  const [showAllText, setShowAllText] = useState(false);
  const deferredData = useDeferredValue(data);

  const serialized = useMemo(() => JSON.stringify(deferredData, null, 2) ?? "null", [deferredData]);
  const text = view === "text" ? serialized : "";
  const bytes = useMemo(() => byteLength(serialized), [serialized]);
  const long = serialized.length > MAX_PREVIEW_CHARS;
  const preview = !showAllText && long ? `${serialized.slice(0, MAX_PREVIEW_CHARS)}\n… truncated` : "";
  const count =
    Array.isArray(deferredData)
      ? `${deferredData.length} items`
      : isContainer(deferredData)
        ? `${Object.keys(deferredData).length} keys`
        : "value";

  return (
    <Card className="min-w-0">
      <CardHeader className="border-b">
        <div className="flex flex-wrap items-center justify-between gap-2">
          <div className="flex min-w-0 flex-wrap items-center gap-2">
            <CardTitle className="text-base">{title}</CardTitle>
            <Badge variant="secondary" className="font-mono text-[10px]">{format}</Badge>
            <Badge variant="outline" className="font-mono text-[10px]">{count}</Badge>
            <Badge variant="outline" className="font-mono text-[10px]">{sizeLabel(bytes)}</Badge>
          </div>
          <div className="flex shrink-0 flex-wrap items-center gap-1">
            <Button size="xs" variant={mode === "auto" ? "secondary" : "ghost"} onClick={() => startTransition(() => setMode("auto"))}>Auto</Button>
            <Button size="xs" variant={mode === "expand" ? "secondary" : "ghost"} onClick={() => startTransition(() => setMode("expand"))}>Expand all</Button>
            <Button size="xs" variant={mode === "collapse" ? "secondary" : "ghost"} onClick={() => startTransition(() => setMode("collapse"))}>Collapse all</Button>
            <Button size="xs" variant={view === "tree" ? "secondary" : "ghost"} onClick={() => startTransition(() => setView("tree"))}>Tree</Button>
            <Button size="xs" variant={view === "text" ? "secondary" : "ghost"} onClick={() => startTransition(() => setView("text"))}>Raw text</Button>
          </div>
        </div>
      </CardHeader>
      <CardContent className="min-w-0">
        {notice ? <p className="mb-2 text-xs text-warning-foreground">{notice}</p> : null}
        <ScrollArea
          className="max-h-[min(55vh,640px)] rounded-(--control-radius) border bg-background/40"
          aria-label={`${title} JSON`}
        >
          {view === "tree" ? (
            <JsonTree data={deferredData} mode={mode} />
          ) : (
            <div className="min-w-0 p-2">
              <pre className="font-mono text-xs leading-5 whitespace-pre-wrap break-all">{preview}</pre>
              {long ? (
                <Button size="xs" variant="ghost" className="mt-2" onClick={() => setShowAllText((current) => !current)}>
                  {showAllText ? "Truncate" : `Show remaining ${text.length - MAX_PREVIEW_CHARS} chars`}
                </Button>
              ) : null}
            </div>
          )}
        </ScrollArea>
      </CardContent>
    </Card>
  );
});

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
          {description ? <p className="text-muted-foreground text-xs">{description}</p> : null}
        </div>
        <div className="flex shrink-0 items-center gap-2">
          {raw?.pid != null ? <Badge variant="success">Daemon running</Badge> : null}
          <Button size="sm" variant="outline" onClick={() => void refresh()} disabled={loading}>
            {loading ? <Spinner data-icon="inline-start" /> : <RotateCwIcon data-icon="inline-start" />}
            Refresh
          </Button>
        </div>
      </header>

      {notice ? (
        <Card className="border-warning/30">
          <CardContent className="flex flex-wrap items-center gap-2 text-sm">
            <Badge variant="warning">Notice</Badge>
            <span className="min-w-0 flex-1 text-muted-foreground">{notice}</span>
          </CardContent>
        </Card>
      ) : null}

      {loading && !raw ? (
        <div className="flex flex-col gap-3" aria-label={`${title} loading`}>
          {panels.map((panel) => (
            <Card key={panel.title} className="min-w-0">
              <CardHeader className="border-b"><Skeleton className="h-5 w-48" /></CardHeader>
              <CardContent className="flex flex-col gap-2 py-4">
                <SkeletonText className="w-full" />
                <SkeletonText className="w-3/4" />
                <SkeletonText className="w-1/2" />
              </CardContent>
            </Card>
          ))}
        </div>
      ) : (
        panels.map((panel) => <DataPanel key={panel.title} {...panel} />)
      )}
    </section>
  );
}
