import { Badge } from "@/components/kino/badge";
import {
  Card,
  CardAction,
  CardContent,
  CardDescription,
  CardHeader,
  CardTitle,
} from "@/components/kino/card";
import { Skeleton, SkeletonText } from "@/components/kino/skeleton";
import { formatTime } from "@/lib/format";
import type { FocusCardData } from "@/types/dashboard";

interface CurrentFocusCardProps {
  focus: FocusCardData | null;
  loading: boolean;
}

export function CurrentFocusCard({ focus, loading }: CurrentFocusCardProps) {
  const title = focus?.title.trim() ? focus.title : "No focused window";
  const app = focus?.class.trim() ? focus.class : "—";

  return (
    <Card className="min-w-0">
      <CardHeader>
        <CardTitle>Current focus</CardTitle>
        <CardDescription>Most recent observed window</CardDescription>
        <CardAction>
          {loading ? (
            <Skeleton className="h-5 w-16 rounded-(--control-radius-xs)" />
          ) : focus === null ? (
            <Badge variant="secondary">No data</Badge>
          ) : (
            <Badge variant={focus.skipped ? "warning" : "success"}>
              {focus.skipped ? "Skipped" : "Recorded"}
            </Badge>
          )}
        </CardAction>
      </CardHeader>
      <CardContent className="flex min-w-0 flex-col gap-(--surface-gap)">
        {loading ? (
          <>
            <SkeletonText className="w-3/4" />
            <SkeletonText className="w-1/2" />
          </>
        ) : (
          <>
            <div className="flex min-w-0 flex-col gap-0.5">
              <span className="truncate text-base font-medium">{title}</span>
              <span className="text-muted-foreground truncate text-sm">
                {app}
              </span>
            </div>
            <div className="text-muted-foreground flex flex-wrap items-center gap-x-4 gap-y-1 text-xs tabular-nums">
              <span>Workspace {focus?.workspace ?? "—"}</span>
              <span>Monitor {focus?.monitor ?? "—"}</span>
              <span>Seen {focus ? formatTime(focus.observedAt) : "—"}</span>
            </div>
            {focus?.skipReason ? (
              <p className="text-muted-foreground truncate text-xs">
                {focus.skipReason}
              </p>
            ) : null}
          </>
        )}
      </CardContent>
    </Card>
  );
}
