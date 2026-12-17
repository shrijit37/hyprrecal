'use client'

import { useState } from "react"

import { Badge } from "@/components/kino/badge"
import { Button } from "@/components/kino/button"
import {
  Card,
  CardContent,
  CardDescription,
  CardHeader,
  CardTitle,
} from "@/components/kino/card"
import {
  Drawer,
  DrawerBody,
  DrawerContent,
  DrawerDescription,
  DrawerTitle,
} from "@/components/kino/drawer"
import { Tooltip, TooltipContent, TooltipTrigger } from "@/components/kino/tooltip"
import { XIcon } from "lucide-react"
import { useDaemonHealth } from "@/hooks/use-daemon-health"
import { levelVariant, worstLevel } from "@/types/daemon-health"
import { cn } from "@/lib/utils"

function relativeTime(iso: string | null): string {
  if (!iso) return "never"
  const ms = Date.now() - new Date(iso).getTime()
  if (ms < 60_000) return "just now"
  const secs = Math.floor(ms / 1_000)
  if (secs < 60) return `${secs}s ago`
  const mins = Math.floor(secs / 60)
  if (mins < 60) return `${mins}m ago`
  const hours = Math.floor(mins / 60)
  if (hours < 24) return `${hours}h ago`
  return `${Math.floor(hours / 24)}d ago`
}

function levelLabel(level: string | null): string {
  switch (level) {
    case "ok":
      return "Okay"
    case "degraded":
      return "Degraded"
    case "error":
      return "Error"
    default:
      return "No data"
  }
}

/** Bottom-of-sidebar card: daemon health at a glance, realtime diagnostics on click. */
export function DaemonHealthCard() {
  const { health, error, loading, refresh } = useDaemonHealth()
  const [open, setOpen] = useState(false)
  const level = worstLevel(health)
  const summary = health?.summary

  const ok = summary?.ok ?? 0
  const degraded = summary?.degraded ?? 0
  const errors = summary?.error ?? 0
  const unknown = summary?.unknown ?? 0
  const total = ok + degraded + errors + unknown

  const chipLabel = loading
    ? "Checking…"
    : !health
      ? error
        ? "Unavailable"
        : "No data"
      : !health.daemonRunning
        ? "Daemon stopped"
        : summary?.label ?? "No data"

  const line = loading || !health
    ? error ?? "Contacting the daemon…"
    : !health.daemonRunning
      ? "The daemon process is not running; nothing is captured."
      : `Daemon up (pid ${health.pid ?? "?"}) · ${ok}/${total} components reporting`

  return (
    <>
      <Tooltip>
        <TooltipTrigger
          render={
            <Card
              role="button"
              tabIndex={0}
              aria-label={`Daemon health: ${chipLabel}`}
              onClick={() => setOpen(true)}
              onKeyDown={(event) => {
                if (event.key === "Enter" || event.key === " ") {
                  event.preventDefault()
                  setOpen(true)
                }
              }}
              className={cn(
                "cursor-pointer",
                '[data-state]:not([data-state=open]):hover:bg-muted/50',
                'data-[state=open]:bg-muted data-[state=open]:border-muted-foreground/50',
              )}
              data-state={open ? "open" : "closed"}
            >
              <CardHeader>
                <div className="flex items-center gap-2">
                  <CardTitle className="text-xs font-medium">Daemon health</CardTitle>
                </div>
                <Badge variant={levelVariant(level)}>{chipLabel}</Badge>
              </CardHeader>
              <CardDescription>{line}</CardDescription>
            </Card>
          }
        >
          <TooltipContent side="end">
            Daemon health: {chipLabel}. Click for realtime diagnostics.
          </TooltipContent>
        </TooltipTrigger>
      </Tooltip>

      <Drawer open={open} onOpenChange={setOpen} side="bottom">
        <DrawerContent>
          <DrawerTitle>Daemon diagnostics</DrawerTitle>
          <DrawerDescription>
            Each level is derived from the daemon's own event log — actual
            observations, not configuration guesses. Levels refresh every few
            seconds while the drawer is open.
          </DrawerDescription>
          <DrawerBody className="space-y-3">
            <CardContent>
              <div className="text-xs text-muted-foreground">
                {loading || !health
                  ? "Unable to contact the daemon."
                  : `Last checked ${relativeTime(health.checkedAt)}`}
              </div>
              {health ? (
                <div className="mt-2 space-y-2">
                  {health.components.map((component) => (
                    <div
                      key={component.id}
                      className="px-3 py-2 rounded-(--control-radius-sm) border border-transparent hover:bg-muted/50"
                    >
                      <div className="flex items-center justify-between gap-2">
                        <span className="text-sm leading-none">{component.label}</span>
                        <Badge variant={levelVariant(component.level)}>
                          {levelLabel(component.level)}
                        </Badge>
                      </div>
                      {component.detail && (
                        <div className="mt-1 text-xs text-muted-foreground">
                          {component.detail}
                        </div>
                      )}
                    </div>
                  ))}
                </div>
              ) : null}
              <div className="mt-3 space-y-1 text-xs text-muted-foreground">
                <div>
                  <b className="text-foreground">Daemon:</b>{" "}
                  {health ? (health.daemonRunning ? "running" : "stopped") : "—"}
                </div>
                <div>
                  <b className="text-foreground">Process:</b>{" "}
                  {health ? (health.pid != null ? String(health.pid) : "—") : "—"}
                </div>
                <div>
                  <b className="text-foreground">Summary:</b>{" "}
                  {health ? summary?.label ?? "—" : "—"}
                </div>
                {error && <div className="text-destructive">{`Reader error: ${error}`}</div>}
              </div>
              <div className="flex items-center gap-2">
                <Button variant="outline" size="sm" onClick={() => void refresh()}>
                  Refresh
                </Button>
                <Button
                  variant="ghost"
                  size="icon-sm"
                  onClick={() => setOpen(false)}
                  aria-label="Close diagnostics"
                >
                  <XIcon aria-hidden />
                </Button>
              </div>
            </CardContent>
          </DrawerBody>
        </DrawerContent>
      </Drawer>
    </>
  )
}
