import { AnimatedNumber } from "@/components/kino/animated-number";
import { Card, CardContent } from "@/components/kino/card";
import { Meter, MeterLabel, MeterValue } from "@/components/kino/meter";
import { Skeleton, SkeletonText } from "@/components/kino/skeleton";

interface KpiTileProps {
  label: string;
  value: number;
  hint: string;
  loading: boolean;
  format?: Intl.NumberFormatOptions;
  meter?: boolean;
}

export function KpiTile({
  label,
  value,
  hint,
  loading,
  format,
  meter = false,
}: KpiTileProps) {
  return (
    <Card>
      <CardContent className="flex flex-col gap-(--surface-gap)">
        <div className="flex flex-col gap-1">
          {loading ? (
            <SkeletonText className="w-24" />
          ) : (
            <span className="text-muted-foreground text-sm">{label}</span>
          )}
          {loading ? (
            <Skeleton className="h-9 w-20 rounded-(--control-radius)" />
          ) : (
            <AnimatedNumber
              value={value}
              locale="en-US"
              format={format}
              className="text-3xl font-medium tracking-tight"
            />
          )}
        </div>
        {meter ? (
          <Meter value={Math.round(value * 100)} max={100} aria-label={label}>
            <MeterLabel>Idle share</MeterLabel>
            <MeterValue>
              {({ value: reading }) => `${Math.round(reading)}%`}
            </MeterValue>
          </Meter>
        ) : null}
        {loading ? null : (
          <span className="text-muted-foreground text-xs">{hint}</span>
        )}
      </CardContent>
    </Card>
  );
}
