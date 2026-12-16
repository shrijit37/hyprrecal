import { Badge } from "@/components/kino/badge";
import {
  Card,
  CardAction,
  CardDescription,
  CardHeader,
  CardSection,
  CardTitle,
} from "@/components/kino/card";
import {
  Empty,
  EmptyDescription,
  EmptyHeader,
  EmptyTitle,
} from "@/components/kino/empty";
import {
  Item,
  ItemContent,
  ItemDescription,
  ItemGroup,
  ItemSeparator,
  ItemTitle,
} from "@/components/kino/item";
import { SkeletonText } from "@/components/kino/skeleton";
import { formatTime } from "@/lib/format";
import type { TimelineEntryData } from "@/types/dashboard";
import { Fragment } from "react";

interface TodayTimelineProps {
  entries: TimelineEntryData[];
  loading: boolean;
}

const tone = (kind: string) => {
  switch (kind) {
    case "skipped":
      return "warning" as const;
    case "error":
      return "destructive" as const;
    case "change":
      return "success" as const;
    default:
      return "secondary" as const;
  }
};

export function TodayTimeline({ entries, loading }: TodayTimelineProps) {
  return (
    <Card className="min-w-0">
      <CardHeader className="border-b">
        <CardTitle>Today’s timeline</CardTitle>
        <CardDescription>Time-backed observations and captures</CardDescription>
        <CardAction>
          <Badge variant="secondary">{entries.length}</Badge>
        </CardAction>
      </CardHeader>
      <CardSection>
        {loading ? (
          <div className="flex flex-col gap-(--control-padding) p-(--surface-padding)">
            {Array.from({ length: 5 }, (_, index) => (
              <SkeletonText key={index} className="w-full" />
            ))}
          </div>
        ) : entries.length === 0 ? (
          <Empty variant="outline" className="m-(--surface-padding)">
            <EmptyHeader>
              <EmptyTitle>Nothing recorded yet</EmptyTitle>
              <EmptyDescription>
                Start the daemon to build today’s timeline.
              </EmptyDescription>
            </EmptyHeader>
          </Empty>
        ) : (
          <ItemGroup>
            {entries.map((entry, index) => (
              <Fragment key={`${entry.at}-${entry.kind}-${index}`}>
                {index > 0 ? <ItemSeparator /> : null}
                <Item size="sm">
                  <ItemContent>
                    <ItemTitle className="flex min-w-0 items-center gap-2">
                      <span className="truncate">{entry.title}</span>
                      <Badge variant={tone(entry.kind)}>{entry.kind}</Badge>
                    </ItemTitle>
                    <ItemDescription className="truncate tabular-nums">
                      {formatTime(entry.at)}
                      {entry.detail ? ` · ${entry.detail}` : ""}
                    </ItemDescription>
                  </ItemContent>
                </Item>
              </Fragment>
            ))}
          </ItemGroup>
        )}
      </CardSection>
    </Card>
  );
}
