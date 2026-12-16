"use client";

import {
  useCallback,
  useEffect,
  useLayoutEffect,
  useMemo,
  useRef,
  useState,
  type PointerEvent as ReactPointerEvent,
  type ReactNode,
} from "react";
import {
  CalendarDaysIcon,
  CheckIcon,
  ChevronLeftIcon,
  ChevronRightIcon,
} from "lucide-react";
import {
  AnimatePresence,
  animate,
  motion,
  useMotionValue,
  useReducedMotion,
  useSpring,
  useTransform,
  type HTMLMotionProps,
  type SpringOptions,
  type Transition,
} from "motion/react";

import { Button } from "@/components/kino/button";
import { feelPreference } from "@/components/kino/preferences";
import { feels, type MotionSpring } from "@/lib/motion-tokens";
import { cn } from "@/lib/utils";
import type {
  TodoCalendarAdapter,
  TodoCalendarItem,
} from "@/types/todo-calendar";
import { usePreference } from "@ui-sdk/react/preferences";

export type { TodoCalendarAdapter, TodoCalendarItem } from "@/types/todo-calendar";

export interface TodoCalendarProps
  extends Omit<HTMLMotionProps<"section">, "children" | "defaultValue" | "onChange"> {
  /** Initial items when there is no adapter. Prefer `adapter` for new code. */
  items?: readonly TodoCalendarItem[];
  /** The data seam. When present its `listItems` result replaces `items`. */
  adapter?: TodoCalendarAdapter;
  value?: Date;
  defaultValue?: Date;
  onValueChange?: (date: Date) => void;
  onItemToggle?: (item: TodoCalendarItem) => void;
  /** Optional action beside the calendar toggle, such as an add-to-do dialog. */
  addTodoAction?: ReactNode;
  locale?: string;
  weekStartsOn?: 0 | 1;
  defaultCalendarOpen?: boolean;
  ariaLabel?: string;
}

type Box = { x: number; y: number; w: number; h: number };

/** How long the highlights keep re-measuring their target after rows move. */
const TRACK_MS = 1100;
/** How long a selection change may travel with a spring before it follows the cell exactly. */
const TRAVEL_MS = 700;

function springSettleMs(
  transition: { visualDuration?: number; bounce?: number } | undefined,
  fallbackSec: number,
) {
  const duration = transition?.visualDuration ?? fallbackSec;
  const bounce = transition?.bounce ?? 0;
  return Math.round(duration * (1.4 + bounce * 1.6) * 1000) + 80;
}

/** Kino's motion roles, as motion values, so the calendar never times itself. */
function useCalendarMotion() {
  const { value: feel } = usePreference(feelPreference);
  const reduce = useReducedMotion() ?? false;
  const role = feels[feel] ?? feels.calm;
  const options = (spring: MotionSpring): SpringOptions => ({
    visualDuration: reduce ? 0 : spring.visualDuration,
    bounce: reduce ? 0 : spring.bounce,
  });
  return {
    reduce,
    spring: {
      snappy: options(role.press),
      smooth: options(role.exit),
      morph: options(role.morph),
    },
    bounce: { subtle: Math.min(role.morph.bounce, 0.25), crisp: role.morph.bounce },
    duration: {
      fast: role.exit.visualDuration,
      standard: role.enter.visualDuration,
      considered: role.layout.visualDuration,
    },
  };
}

const springTransition = (options: SpringOptions): Transition => ({
  type: "spring",
  ...options,
});

/** Items from the adapter, with optimistic toggles that roll back on failure. */
function useCalendarItems(
  items: readonly TodoCalendarItem[] | undefined,
  adapter: TodoCalendarAdapter | undefined,
  onItemToggle: ((item: TodoCalendarItem) => void) | undefined,
) {
  const [local, setLocal] = useState<readonly TodoCalendarItem[]>(() => items ?? []);

  // Without an adapter the parent owns the list, so later `items` updates must
  // be mirrored. A stable signature (not array identity) prevents an effect
  // loop when a parent passes a fresh array on every render. When an adapter
  // exists it owns the state, and `load()` below is the only writer.
  const itemsRef = useRef(items);
  itemsRef.current = items;
  const itemsKey = items
    ? JSON.stringify(
        items.map((item) => [
          item.id,
          item.title,
          new Date(item.date).getTime(),
          item.description ?? null,
          Boolean(item.completed),
        ]),
      )
    : "";
  useEffect(() => {
    if (!adapter && itemsRef.current) {
      setLocal(
        itemsRef.current.map((item) => ({ ...item, date: new Date(item.date) })),
      );
    }
  }, [adapter, itemsKey]);

  // Only the newest list request may write state, so a slow older response
  // cannot overwrite a newer optimistic change or reload.
  const requestRef = useRef(0);
  const localRef = useRef(local);
  useEffect(() => {
    localRef.current = local;
  }, [local]);

  const load = useCallback(async () => {
    if (!adapter) return;
    const request = ++requestRef.current;
    try {
      const next = await adapter.listItems();
      if (request !== requestRef.current) return;
      setLocal(next.map((item) => ({ ...item, date: new Date(item.date) })));
    } catch {
      // Keep the last known list: a backend failure must not blank the UI.
    }
  }, [adapter]);

  useEffect(() => {
    void load();
    return () => {
      requestRef.current += 1;
    };
  }, [load]);

  const toggle = useCallback(
    (item: TodoCalendarItem) => {
      const completed = !item.completed;
      setLocal((prev) =>
        prev.map((entry) =>
          entry.id === item.id ? { ...entry, completed } : entry,
        ),
      );
      onItemToggle?.({ ...item, completed });
      const result = adapter?.setCompleted(item.id, completed);
      if (result && typeof (result as Promise<void>).catch === "function") {
        (result as Promise<void>).catch(() => {
          // Roll back just this item without clobbering other changes.
          setLocal((prev) =>
            prev.map((entry) =>
              entry.id === item.id
                ? { ...entry, completed: item.completed }
                : entry,
            ),
          );
          if (adapter) void load();
          // Tell the parent too, so uncontrolled state is rolled back rather
          // than left showing the optimistic value.
          onItemToggle?.(item);
        });
      }
    },
    [adapter, load, onItemToggle],
  );

  return [local, toggle] as const;
}

function localDate(date: Date) {
  return new Date(date.getFullYear(), date.getMonth(), date.getDate());
}

function addDays(date: Date, amount: number) {
  return new Date(date.getFullYear(), date.getMonth(), date.getDate() + amount);
}

function addMonths(date: Date, amount: number) {
  return new Date(date.getFullYear(), date.getMonth() + amount, 1);
}

function firstOfMonth(date: Date) {
  return new Date(date.getFullYear(), date.getMonth(), 1);
}

function startOfWeek(date: Date, weekStartsOn: 0 | 1) {
  const offset = (date.getDay() - weekStartsOn + 7) % 7;
  return addDays(date, -offset);
}

function buildWeekDays(weekStart: Date) {
  return Array.from({ length: 7 }, (_, index) => addDays(weekStart, index));
}

function monthWeeks(month: Date, weekStartsOn: 0 | 1) {
  const start = startOfWeek(firstOfMonth(month), weekStartsOn);
  return Array.from({ length: 6 }, (_, week) =>
    Array.from({ length: 7 }, (__, day) => addDays(start, week * 7 + day)),
  );
}

function isSameDay(first: Date, second: Date) {
  return (
    first.getFullYear() === second.getFullYear() &&
    first.getMonth() === second.getMonth() &&
    first.getDate() === second.getDate()
  );
}

function dateKey(date: Date) {
  return `${date.getFullYear()}-${date.getMonth() + 1}-${date.getDate()}`;
}

function weekKey(week: readonly Date[]) {
  return dateKey(week[0] ?? new Date(0));
}

/**
 * A box that follows a target with a spring. `place(box, true)` jumps to it,
 * `place(box, false)` lets the spring travel there.
 */
function useBoxFollower(reduceMotion: boolean, springConfig: SpringOptions) {
  const targetX = useMotionValue(0);
  const targetY = useMotionValue(0);
  const targetW = useMotionValue(0);
  const targetH = useMotionValue(0);
  const x = useSpring(targetX, springConfig);
  const y = useSpring(targetY, springConfig);
  const width = useSpring(targetW, springConfig);
  const height = useSpring(targetH, springConfig);

  const place = useCallback(
    (box: Box, immediate: boolean) => {
      targetX.set(box.x);
      targetY.set(box.y);
      targetW.set(box.w);
      targetH.set(box.h);
      if (immediate || reduceMotion) {
        x.jump(box.x);
        y.jump(box.y);
        width.jump(box.w);
        height.jump(box.h);
      }
    },
    [height, reduceMotion, targetH, targetW, targetX, targetY, width, x, y],
  );

  return { style: { x, y, width, height }, place };
}

/** Animates its own height to match its content, so rows can appear and vanish smoothly. */
function AutoHeight({
  openTransition,
  closeTransition,
  className,
  children,
}: {
  openTransition: Transition;
  closeTransition: Transition;
  className?: string;
  children: ReactNode;
}) {
  const innerRef = useRef<HTMLDivElement>(null);
  const [heightState, setHeightState] = useState<{
    current: number | undefined;
    expanding: boolean;
  }>({ current: undefined, expanding: false });

  useEffect(() => {
    const element = innerRef.current;
    if (!element) return;
    const report = () => {
      const next = Math.ceil(element.getBoundingClientRect().height);
      setHeightState((prev) => {
        if (prev.current === next) return prev;
        return {
          current: next,
          expanding: prev.current !== undefined && next > prev.current,
        };
      });
    };
    report();
    const observer = new ResizeObserver(report);
    observer.observe(element);
    return () => observer.disconnect();
  }, []);

  return (
    <motion.div
      className={cn("overflow-hidden", className)}
      initial={false}
      animate={{ height: heightState.current ?? "auto" }}
      transition={heightState.expanding ? openTransition : closeTransition}
    >
      <div ref={innerRef} className="relative flow-root">
        {children}
      </div>
    </motion.div>
  );
}

export function TodoCalendar({
  items,
  adapter,
  value,
  defaultValue,
  onValueChange,
  onItemToggle,
  addTodoAction,
  locale = "en-US",
  weekStartsOn = 0,
  defaultCalendarOpen = false,
  ariaLabel = "To-do calendar",
  className,
  ...props
}: TodoCalendarProps) {
  const today = useMemo(() => localDate(new Date()), []);
  const initialDate = useMemo(() => localDate(value ?? defaultValue ?? today), []);
  const [internalValue, setInternalValue] = useState(initialDate);
  const selectedDate = value ? localDate(value) : internalValue;
  const [cursorMonth, setCursorMonth] = useState(firstOfMonth(initialDate));
  const [stripWeekStart, setStripWeekStart] = useState(() =>
    startOfWeek(initialDate, weekStartsOn),
  );
  const [controlledStamp, setControlledStamp] = useState(value?.getTime());
  const [calendarOpen, setCalendarOpen] = useState(defaultCalendarOpen);
  const [animateGrid, setAnimateGrid] = useState(false);
  const [hoveredDate, setHoveredDate] = useState<string | null>(null);
  const [hoverVisible, setHoverVisible] = useState(false);
  const [ready, setReady] = useState(false);
  const [selectedVisible, setSelectedVisible] = useState(false);
  const motionTokens = useCalendarMotion();
  const reduceMotion = motionTokens.reduce;
  const motionTokensRef = useRef(motionTokens);
  useEffect(() => {
    motionTokensRef.current = motionTokens;
  }, [motionTokens]);

  const [calendarItems, toggleItem] = useCalendarItems(items, adapter, onItemToggle);

  const gridRef = useRef<HTMLDivElement>(null);
  const stripViewportRef = useRef<HTMLDivElement>(null);
  const stripTrackRef = useRef<HTMLDivElement>(null);
  const readyRef = useRef(false);
  const selectedVisibleRef = useRef(false);
  const hoverJumpRef = useRef(false);
  const travelUntilRef = useRef(0);
  const collapseTimerRef = useRef<ReturnType<typeof setTimeout> | null>(null);
  const gridSettleTimerRef = useRef<ReturnType<typeof setTimeout> | null>(null);
  const selectedDateRef = useRef(selectedDate);
  const stripWeekStartRef = useRef(stripWeekStart);

  const stripOffset = useMotionValue(0);
  const stripAnimRef = useRef<ReturnType<typeof animate> | null>(null);
  const stripShiftingRef = useRef(false);
  const suppressStripClickRef = useRef(false);
  const stripWheelCooldownRef = useRef(0);
  const stripDragRef = useRef<{
    pointerId: number;
    startX: number;
    startY: number;
    lastX: number;
    lastTime: number;
    velocityX: number;
    dragging: boolean;
    lockedVertical: boolean;
  } | null>(null);

  useEffect(() => {
    selectedDateRef.current = selectedDate;
  }, [selectedDate]);

  useEffect(() => {
    stripWeekStartRef.current = stripWeekStart;
  }, [stripWeekStart]);

  const selectedFollower = useBoxFollower(reduceMotion, motionTokens.spring.snappy);
  const hoverFollower = useBoxFollower(reduceMotion, motionTokens.spring.smooth);
  const placeSelected = selectedFollower.place;
  const placeHover = hoverFollower.place;
  const selectedDisplayX = useTransform(
    [selectedFollower.style.x, stripOffset],
    ([baseX, ox]: number[]) => (baseX ?? 0) + (ox ?? 0),
  );
  const hoverDisplayX = useTransform(
    [hoverFollower.style.x, stripOffset],
    ([baseX, ox]: number[]) => (baseX ?? 0) + (ox ?? 0),
  );

  if (value && value.getTime() !== controlledStamp) {
    setControlledStamp(value.getTime());
    setCursorMonth(firstOfMonth(value));
    const nextStripWeek = startOfWeek(value, weekStartsOn);
    setStripWeekStart((prev) =>
      prev.getTime() === nextStripWeek.getTime() ? prev : nextStripWeek,
    );
  }

  const clearCollapseTimer = useCallback(() => {
    if (collapseTimerRef.current) {
      clearTimeout(collapseTimerRef.current);
      collapseTimerRef.current = null;
    }
  }, []);

  const clearGridSettleTimer = useCallback(() => {
    if (gridSettleTimerRef.current) {
      clearTimeout(gridSettleTimerRef.current);
      gridSettleTimerRef.current = null;
    }
  }, []);

  useEffect(
    () => () => {
      clearCollapseTimer();
      clearGridSettleTimer();
    },
    [clearCollapseTimer, clearGridSettleTimer],
  );

  const dateFormatter = useMemo(
    () =>
      new Intl.DateTimeFormat(locale, {
        day: "numeric",
        month: "long",
        year: "numeric",
      }),
    [locale],
  );
  const monthFormatter = useMemo(
    () => new Intl.DateTimeFormat(locale, { month: "long", year: "numeric" }),
    [locale],
  );
  const weekdayFormatter = useMemo(
    () => new Intl.DateTimeFormat(locale, { weekday: "short" }),
    [locale],
  );
  const accessibleDateFormatter = useMemo(
    () =>
      new Intl.DateTimeFormat(locale, {
        weekday: "long",
        day: "numeric",
        month: "long",
        year: "numeric",
      }),
    [locale],
  );

  const weeks = useMemo(
    () => monthWeeks(cursorMonth, weekStartsOn),
    [cursorMonth, weekStartsOn],
  );
  const stripWeeks = useMemo(
    () => [
      buildWeekDays(addDays(stripWeekStart, -7)),
      buildWeekDays(stripWeekStart),
      buildWeekDays(addDays(stripWeekStart, 7)),
    ],
    [stripWeekStart],
  );
  const stripWeek = stripWeeks[1]!;
  const activeWeekIndex = weeks.findIndex((week) =>
    isSameDay(week[0]!, stripWeekStart),
  );
  const needsExtraRow = activeWeekIndex < 0 && !calendarOpen;
  const monthVisibleWeeks = needsExtraRow ? [stripWeek, ...weeks] : weeks;
  const visibleWeeks = calendarOpen || animateGrid ? monthVisibleWeeks : [stripWeek];
  const activeRow =
    calendarOpen || animateGrid ? (needsExtraRow ? 0 : activeWeekIndex) : 0;

  const selectedKey = dateKey(selectedDate);
  const lastSelectedKeyRef = useRef(selectedKey);
  const selectedItems = calendarItems.filter((item) =>
    isSameDay(item.date, selectedDate),
  );
  const itemDates = useMemo(
    () => new Set(calendarItems.map((item) => dateKey(item.date))),
    [calendarItems],
  );
  const weekdays = useMemo(() => {
    const start = startOfWeek(new Date(2024, 0, 7), weekStartsOn);
    return Array.from({ length: 7 }, (_, index) =>
      weekdayFormatter.format(addDays(start, index)),
    );
  }, [weekdayFormatter, weekStartsOn]);

  /** Position of a day cell inside the shared grid container, measured from the DOM. */
  const measure = useCallback(
    (key: string | null): Box | null => {
      const grid = gridRef.current;
      if (!grid || !key) return null;
      const scope = !calendarOpen && stripTrackRef.current ? stripTrackRef.current : grid;
      const cell = scope.querySelector<HTMLElement>(`[data-day-key="${key}"]`);
      if (!cell) return null;
      const gridBox = grid.getBoundingClientRect();
      const box = cell.getBoundingClientRect();
      const isInStrip = !calendarOpen && stripTrackRef.current?.contains(cell);
      const ox = isInStrip ? stripOffset.get() : 0;
      return {
        x: box.left - gridBox.left - ox,
        y: box.top - gridBox.top,
        w: box.width,
        h: box.height,
      };
    },
    [calendarOpen, stripOffset],
  );

  const stripWeekStamp = stripWeekStart.getTime();
  const prevLayoutTriggerRef = useRef({ stamp: stripWeekStamp, open: calendarOpen });
  useLayoutEffect(() => {
    const prev = prevLayoutTriggerRef.current;
    if (prev.stamp === stripWeekStamp && prev.open === calendarOpen) return;
    prevLayoutTriggerRef.current = { stamp: stripWeekStamp, open: calendarOpen };
    stripAnimRef.current?.stop();
    stripAnimRef.current = null;
    stripShiftingRef.current = false;
    stripOffset.jump(0);
    const selectedBox = measure(selectedKey);
    if (selectedBox) placeSelected(selectedBox, true);
  }, [
    calendarOpen,
    measure,
    placeSelected,
    selectedKey,
    stripOffset,
    stripWeekStamp,
  ]);

  /** Keeps the two highlights on their cells while rows expand, collapse or resize. */
  useEffect(() => {
    const grid = gridRef.current;
    if (!grid) return;

    if (selectedKey !== lastSelectedKeyRef.current) {
      lastSelectedKeyRef.current = selectedKey;
      travelUntilRef.current = performance.now() + TRAVEL_MS;
    }

    let forceHoverJump = hoverJumpRef.current;
    hoverJumpRef.current = false;
    let frame = 0;
    const end = performance.now() + TRACK_MS;

    const sync = () => {
      const selectedBox = measure(selectedKey);
      if (selectedBox) {
        const wasReady = readyRef.current;
        const wasVisible = selectedVisibleRef.current;
        const travelling = performance.now() < travelUntilRef.current;
        placeSelected(selectedBox, !wasReady || !wasVisible || !travelling);
        if (!wasReady) {
          readyRef.current = true;
          setReady(true);
        }
        if (!wasVisible) {
          selectedVisibleRef.current = true;
          setSelectedVisible(true);
        }
      } else if (selectedVisibleRef.current) {
        selectedVisibleRef.current = false;
        setSelectedVisible(false);
      }

      if (hoveredDate) {
        const hoverBox = measure(hoveredDate);
        if (hoverBox) {
          placeHover(hoverBox, forceHoverJump);
          forceHoverJump = false;
        }
      }
    };

    const tick = () => {
      sync();
      if (performance.now() < end) frame = requestAnimationFrame(tick);
    };
    tick();

    const observer = new ResizeObserver(sync);
    observer.observe(grid);

    return () => {
      cancelAnimationFrame(frame);
      observer.disconnect();
    };
  }, [
    animateGrid,
    calendarOpen,
    cursorMonth,
    hoveredDate,
    hoverVisible,
    measure,
    placeHover,
    placeSelected,
    selectedKey,
    stripWeekStamp,
  ]);

  const shiftStripWeek = useCallback(
    (direction: -1 | 1) => {
      if (stripShiftingRef.current) return;
      clearCollapseTimer();
      clearGridSettleTimer();
      setAnimateGrid(false);
      setHoverVisible(false);

      if (reduceMotion) {
        setStripWeekStart((prev) => addDays(prev, direction * 7));
        return;
      }

      const width = stripViewportRef.current?.clientWidth || 360;
      const targetX = direction === 1 ? -width : width;
      stripShiftingRef.current = true;
      stripAnimRef.current?.stop();
      stripAnimRef.current = animate(stripOffset, targetX, {
        type: "spring",
        ...motionTokensRef.current.spring.snappy,
        bounce: motionTokensRef.current.bounce.subtle,
        onComplete: () => {
          stripShiftingRef.current = false;
          setStripWeekStart((prev) => addDays(prev, direction * 7));
        },
      });
    },
    [clearCollapseTimer, clearGridSettleTimer, reduceMotion, stripOffset],
  );

  // Horizontal trackpad / wheel swipe across the week strip.
  useEffect(() => {
    const viewport = stripViewportRef.current;
    if (!viewport || calendarOpen) return;

    const handleWheel = (event: WheelEvent) => {
      if (
        Math.abs(event.deltaX) <= Math.abs(event.deltaY) ||
        Math.abs(event.deltaX) < 12
      )
        return;
      event.preventDefault();
      const now = performance.now();
      if (now < stripWheelCooldownRef.current || stripShiftingRef.current) return;
      stripWheelCooldownRef.current = now + 320;
      shiftStripWeek(event.deltaX > 0 ? 1 : -1);
    };

    viewport.addEventListener("wheel", handleWheel, { passive: false });
    return () => viewport.removeEventListener("wheel", handleWheel);
  }, [calendarOpen, shiftStripWeek]);

  useEffect(
    () => () => {
      stripAnimRef.current?.stop();
    },
    [],
  );

  const handleStripPointerDown = (event: ReactPointerEvent<HTMLDivElement>) => {
    if (calendarOpen || event.button !== 0 || stripShiftingRef.current) return;
    stripAnimRef.current?.stop();
    stripDragRef.current = {
      pointerId: event.pointerId,
      startX: event.clientX,
      startY: event.clientY,
      lastX: event.clientX,
      lastTime: performance.now(),
      velocityX: 0,
      dragging: false,
      lockedVertical: false,
    };
  };

  const handleStripPointerMove = (event: ReactPointerEvent<HTMLDivElement>) => {
    const drag = stripDragRef.current;
    if (!drag || drag.pointerId !== event.pointerId || drag.lockedVertical) return;

    const dx = event.clientX - drag.startX;
    const dy = event.clientY - drag.startY;

    if (!drag.dragging) {
      if (Math.abs(dy) > 10 && Math.abs(dy) > Math.abs(dx)) {
        drag.lockedVertical = true;
        return;
      }
      if (Math.abs(dx) > 8 && Math.abs(dx) > Math.abs(dy)) {
        drag.dragging = true;
        clearCollapseTimer();
        clearGridSettleTimer();
        setAnimateGrid(false);
        setHoverVisible(false);
        event.currentTarget.setPointerCapture(event.pointerId);
      } else {
        return;
      }
    }

    const now = performance.now();
    const dt = Math.max(now - drag.lastTime, 1);
    drag.velocityX = ((event.clientX - drag.lastX) / dt) * 1000;
    drag.lastX = event.clientX;
    drag.lastTime = now;

    const width = stripViewportRef.current?.clientWidth || 360;
    stripOffset.set(Math.max(-width, Math.min(width, dx)));
  };

  const finishStripDrag = (event: ReactPointerEvent<HTMLDivElement>) => {
    const drag = stripDragRef.current;
    if (!drag || drag.pointerId !== event.pointerId) return;
    stripDragRef.current = null;

    if (!drag.dragging) return;
    if (event.currentTarget.hasPointerCapture(event.pointerId)) {
      event.currentTarget.releasePointerCapture(event.pointerId);
    }
    suppressStripClickRef.current = true;
    requestAnimationFrame(() => {
      suppressStripClickRef.current = false;
    });

    const width = stripViewportRef.current?.clientWidth || 360;
    const currentOffset = stripOffset.get();
    const threshold = width * 0.22;
    const config = motionTokens.spring.snappy;

    if (reduceMotion) {
      stripOffset.jump(0);
      if (currentOffset <= -threshold || drag.velocityX <= -340) {
        setStripWeekStart((prev) => addDays(prev, 7));
      } else if (currentOffset >= threshold || drag.velocityX >= 340) {
        setStripWeekStart((prev) => addDays(prev, -7));
      }
      return;
    }

    if (currentOffset <= -threshold || drag.velocityX <= -340) {
      stripShiftingRef.current = true;
      stripAnimRef.current = animate(stripOffset, -width, {
        type: "spring",
        ...config,
        onComplete: () => {
          stripShiftingRef.current = false;
          setStripWeekStart((prev) => addDays(prev, 7));
        },
      });
    } else if (currentOffset >= threshold || drag.velocityX >= 340) {
      stripShiftingRef.current = true;
      stripAnimRef.current = animate(stripOffset, width, {
        type: "spring",
        ...config,
        onComplete: () => {
          stripShiftingRef.current = false;
          setStripWeekStart((prev) => addDays(prev, -7));
        },
      });
    } else {
      stripAnimRef.current = animate(stripOffset, 0, {
        type: "spring",
        ...config,
        bounce: motionTokens.bounce.crisp,
      });
    }
  };

  const selectDate = (date: Date) => {
    if (suppressStripClickRef.current) return;
    const next = localDate(date);
    clearCollapseTimer();
    if (value === undefined) setInternalValue(next);
    setCursorMonth(firstOfMonth(next));
    const nextStripWeek = startOfWeek(next, weekStartsOn);
    setStripWeekStart((prev) =>
      prev.getTime() === nextStripWeek.getTime() ? prev : nextStripWeek,
    );
    setHoverVisible(false);
    onValueChange?.(next);
    adapter?.selectDate?.(next);
  };

  const toggleCalendar = () => {
    setHoverVisible(false);
    clearCollapseTimer();
    clearGridSettleTimer();
    stripAnimRef.current?.stop();
    stripShiftingRef.current = false;
    stripOffset.jump(0);

    const settleMs = reduceMotion
      ? 0
      : springSettleMs(
          !calendarOpen ? motionTokens.spring.morph : motionTokens.spring.smooth,
          motionTokens.duration.considered,
        );

    if (!calendarOpen) {
      const selectedWeek = startOfWeek(selectedDate, weekStartsOn);
      const targetMonth = isSameDay(selectedWeek, stripWeekStart)
        ? firstOfMonth(selectedDate)
        : firstOfMonth(addDays(stripWeekStart, 3));
      setCursorMonth(targetMonth);
      setAnimateGrid(!reduceMotion);
      setCalendarOpen(true);
      if (!reduceMotion) {
        gridSettleTimerRef.current = setTimeout(() => {
          gridSettleTimerRef.current = null;
          setAnimateGrid(false);
        }, settleMs);
      }
      return;
    }

    const nextStripWeek = startOfWeek(selectedDate, weekStartsOn);
    setStripWeekStart((prev) =>
      prev.getTime() === nextStripWeek.getTime() ? prev : nextStripWeek,
    );
    setAnimateGrid(!reduceMotion);
    setCalendarOpen(false);
    const selectedMonth = firstOfMonth(selectedDate);
    if (reduceMotion) {
      if (selectedMonth.getTime() !== cursorMonth.getTime()) {
        setCursorMonth(selectedMonth);
      }
      return;
    }

    collapseTimerRef.current = setTimeout(() => {
      collapseTimerRef.current = null;
      setAnimateGrid(false);
      setCursorMonth(firstOfMonth(selectedDateRef.current));
    }, settleMs);
  };

  const panelSpring = calendarOpen
    ? motionTokens.spring.morph
    : motionTokens.spring.smooth;
  const heightTransition: Transition = reduceMotion
    ? { duration: 0 }
    : {
        height: springTransition(panelSpring),
        opacity: { duration: motionTokens.duration.fast },
      };
  const rowHeightTransition: Transition = animateGrid
    ? heightTransition
    : { duration: 0 };

  const stripSpring = calendarOpen
    ? motionTokens.spring.smooth
    : motionTokens.spring.morph;
  const stripControlTransition: Transition = reduceMotion
    ? { duration: 0 }
    : {
        width: springTransition(stripSpring),
        marginLeft: springTransition(stripSpring),
        marginRight: springTransition(stripSpring),
        opacity: { duration: motionTokens.duration.fast },
      };
  const highlightFade: Transition = reduceMotion
    ? { duration: 0 }
    : { duration: motionTokens.duration.fast };

  const renderDayCell = (
    date: Date,
    options: { inMonthGrid: boolean; focusable: boolean },
  ) => {
    const key = dateKey(date);
    const selected = isSameDay(date, selectedDate);
    const outside = date.getMonth() !== cursorMonth.getMonth();
    const hasItems = itemDates.has(key);

    return (
      <button
        key={key}
        type="button"
        role="gridcell"
        data-day-key={key}
        aria-label={accessibleDateFormatter.format(date)}
        aria-selected={selected}
        tabIndex={options.focusable ? 0 : -1}
        onClick={() => selectDate(date)}
        onPointerEnter={() => {
          if (stripDragRef.current?.dragging || stripShiftingRef.current) return;
          if (selected) {
            setHoverVisible(false);
            return;
          }
          hoverJumpRef.current = !hoverVisible;
          setHoveredDate(key);
          setHoverVisible(true);
        }}
        className={cn(
          "relative grid min-h-14 place-items-center rounded-(--control-radius) px-1 py-2 text-sm font-medium outline-none transition-colors duration-(--motion-enter-duration) ease-(--motion-enter-easing) motion-reduce:duration-0 sm:min-h-16",
          "focus-visible:ring-2 focus-visible:ring-ring focus-visible:ring-offset-2 focus-visible:ring-offset-card",
          outside &&
            options.inMonthGrid &&
            "text-muted-foreground/50",
          selected && "text-primary-foreground",
        )}
      >
        <span className="relative z-1 grid place-items-center gap-1">
          {!options.inMonthGrid ? (
            <span className="text-[0.62rem] uppercase tracking-[0.08em] opacity-70">
              {weekdayFormatter.format(date).slice(0, 2)}
            </span>
          ) : null}
          <span className="tabular-nums">{date.getDate()}</span>
          {hasItems ? (
            <span className="size-1 rounded-full bg-current" aria-hidden="true" />
          ) : null}
        </span>
      </button>
    );
  };

  return (
    <motion.section
      {...props}
      aria-label={ariaLabel}
      className={cn(
        "w-full max-w-[34rem] overflow-hidden rounded-(--surface-radius) border border-border bg-card p-(--surface-padding) text-card-foreground sm:p-(--surface-padding-lg)",
        className,
      )}
    >
      <header className="flex items-start justify-between gap-4 border-b border-border pb-4">
        <div className="min-w-0">
          <p className="mb-1 text-xs font-semibold uppercase tracking-[0.12em] text-muted-foreground">
            Selected date
          </p>
          <span className="block max-w-full text-2xl font-medium leading-tight tracking-tight sm:text-[1.75rem]">
            {dateFormatter.format(selectedDate)}
          </span>
        </div>
        <div className="flex shrink-0 items-center gap-2">
          {addTodoAction}
          <Button
            variant="outline"
            size="icon-sm"
            aria-label={calendarOpen ? "Show week strip" : "Open compact calendar"}
            aria-expanded={calendarOpen}
            onClick={toggleCalendar}
          >
            <CalendarDaysIcon data-icon="inline-start" />
          </Button>
        </div>
      </header>

      <div className="mt-4">
        <motion.div
          className="overflow-hidden"
          initial={false}
          animate={{
            height: calendarOpen ? "auto" : 0,
            opacity: calendarOpen ? 1 : 0,
          }}
          transition={heightTransition}
          aria-hidden={!calendarOpen}
        >
          <div className="flex items-center justify-between gap-3 pb-3">
            <div className="flex items-center gap-1">
              <Button
                variant="ghost"
                size="icon-sm"
                aria-label="Previous month"
                tabIndex={calendarOpen ? 0 : -1}
                onClick={() => setCursorMonth((month) => addMonths(month, -1))}
              >
                <ChevronLeftIcon />
              </Button>
              <Button
                variant="ghost"
                size="icon-sm"
                aria-label="Next month"
                tabIndex={calendarOpen ? 0 : -1}
                onClick={() => setCursorMonth((month) => addMonths(month, 1))}
              >
                <ChevronRightIcon />
              </Button>
            </div>
            <span className="text-sm font-medium">
              {monthFormatter.format(cursorMonth)}
            </span>
            <Button
              variant="ghost"
              size="sm"
              tabIndex={calendarOpen ? 0 : -1}
              onClick={() => selectDate(today)}
            >
              Today
            </Button>
          </div>
          <div className="grid grid-cols-7 pb-1" role="row">
            {weekdays.map((weekday) => (
              <span
                key={weekday}
                role="columnheader"
                className="grid h-8 place-items-center text-[0.68rem] font-semibold uppercase tracking-[0.08em] text-muted-foreground"
              >
                {weekday.slice(0, 2)}
              </span>
            ))}
          </div>
        </motion.div>

        <div className="flex items-center">
          <motion.div
            className={cn("shrink-0", (calendarOpen || animateGrid) && "overflow-hidden")}
            initial={false}
            animate={{
              width: calendarOpen ? 0 : "auto",
              marginRight: calendarOpen ? 0 : 4,
              opacity: calendarOpen ? 0 : 1,
            }}
            transition={stripControlTransition}
            aria-hidden={calendarOpen}
          >
            <Button
              variant="ghost"
              size="icon-sm"
              aria-label="Previous week"
              tabIndex={calendarOpen ? -1 : 0}
              onClick={() => shiftStripWeek(-1)}
            >
              <ChevronLeftIcon />
            </Button>
          </motion.div>

          {/* The highlights live inside the shared grid so expand, collapse and strip swipes stay continuous. */}
          <div
            ref={gridRef}
            className="relative isolate flex min-w-0 flex-1 flex-col overflow-hidden"
            role="grid"
            aria-label={
              calendarOpen
                ? monthFormatter.format(cursorMonth)
                : `Week of ${accessibleDateFormatter.format(stripWeekStart)}`
            }
            onPointerLeave={() => setHoverVisible(false)}
          >
            <motion.span
              aria-hidden="true"
              className="pointer-events-none absolute left-0 top-0 z-0 rounded-(--control-radius) bg-muted/40 ring-1 ring-inset ring-ring/20"
              style={{ ...hoverFollower.style, x: hoverDisplayX }}
              initial={false}
              animate={{ opacity: ready && hoverVisible ? 1 : 0 }}
              transition={highlightFade}
            />
            <motion.span
              aria-hidden="true"
              className="pointer-events-none absolute left-0 top-0 z-0 rounded-(--control-radius) bg-primary"
              style={{ ...selectedFollower.style, x: selectedDisplayX }}
              initial={false}
              animate={{ opacity: ready && selectedVisible ? 1 : 0 }}
              transition={highlightFade}
            />

            {visibleWeeks.map((week, index) => {
              const visible = calendarOpen || index === activeRow;
              const isInteractiveStrip = !calendarOpen && index === activeRow;
              return (
                <motion.div
                  key={weekKey(week)}
                  role="row"
                  className={cn("overflow-hidden", !visible && "pointer-events-none")}
                  initial={
                    animateGrid && index !== activeRow
                      ? { height: 0, opacity: 0 }
                      : false
                  }
                  animate={{ height: visible ? "auto" : 0, opacity: visible ? 1 : 0 }}
                  transition={rowHeightTransition}
                  aria-hidden={!visible}
                >
                  {isInteractiveStrip ? (
                    <div
                      ref={stripViewportRef}
                      className="w-full touch-pan-y overflow-hidden select-none"
                      onPointerDown={handleStripPointerDown}
                      onPointerMove={handleStripPointerMove}
                      onPointerUp={finishStripDrag}
                      onPointerCancel={finishStripDrag}
                      onKeyDown={(event) => {
                        if (event.key === "PageUp") {
                          event.preventDefault();
                          shiftStripWeek(-1);
                        } else if (event.key === "PageDown") {
                          event.preventDefault();
                          shiftStripWeek(1);
                        }
                      }}
                    >
                      <div className="w-full -translate-x-full">
                        <motion.div
                          ref={stripTrackRef}
                          className="flex w-full"
                          style={{ x: stripOffset }}
                        >
                          {stripWeeks.map((stripCandidate, weekIdx) => {
                            const isCenter = weekIdx === 1;
                            return (
                              <div
                                key={weekKey(stripCandidate)}
                                aria-hidden={!isCenter}
                                className="grid w-full shrink-0 grid-cols-7 gap-1 pb-1"
                              >
                                {stripCandidate.map((date) =>
                                  renderDayCell(date, {
                                    inMonthGrid: false,
                                    focusable: isCenter,
                                  }),
                                )}
                              </div>
                            );
                          })}
                        </motion.div>
                      </div>
                    </div>
                  ) : (
                    <div className="grid grid-cols-7 gap-1 pb-1">
                      {week.map((date) =>
                        renderDayCell(date, {
                          inMonthGrid: calendarOpen,
                          focusable: visible,
                        }),
                      )}
                    </div>
                  )}
                </motion.div>
              );
            })}
          </div>

          <motion.div
            className={cn("shrink-0", (calendarOpen || animateGrid) && "overflow-hidden")}
            initial={false}
            animate={{
              width: calendarOpen ? 0 : "auto",
              marginLeft: calendarOpen ? 0 : 4,
              opacity: calendarOpen ? 0 : 1,
            }}
            transition={stripControlTransition}
            aria-hidden={calendarOpen}
          >
            <Button
              variant="ghost"
              size="icon-sm"
              aria-label="Next week"
              tabIndex={calendarOpen ? -1 : 0}
              onClick={() => shiftStripWeek(1)}
            >
              <ChevronRightIcon />
            </Button>
          </motion.div>
        </div>
      </div>

      {/* Agenda sits below so changing dates never shifts the calendar above it. */}
      <AutoHeight
        openTransition={
          reduceMotion ? { duration: 0 } : springTransition(motionTokens.spring.morph)
        }
        closeTransition={
          reduceMotion ? { duration: 0 } : springTransition(motionTokens.spring.smooth)
        }
        className="-mx-1 px-1"
      >
        <AnimatePresence initial={false} mode="popLayout">
          {selectedItems.length ? (
            <motion.ul
              key={selectedKey}
              className="mt-3 grid gap-2 border-t border-border pb-1 pt-4"
              initial={reduceMotion ? false : { opacity: 0, y: 10 }}
              animate={{
                opacity: 1,
                y: 0,
                transition: reduceMotion
                  ? { duration: 0 }
                  : {
                      opacity: {
                        duration: motionTokens.duration.standard,
                      },
                      y: springTransition(motionTokens.spring.snappy),
                    },
              }}
              exit={
                reduceMotion
                  ? { opacity: 0, transition: { duration: 0 } }
                  : {
                      opacity: 0,
                      y: -6,
                      transition: {
                        opacity: { duration: motionTokens.duration.fast },
                        y: springTransition(motionTokens.spring.smooth),
                      },
                    }
              }
              aria-label={`Agenda for ${accessibleDateFormatter.format(selectedDate)}`}
            >
              {selectedItems.map((item) => {
                const content = (
                  <>
                    <span
                      className={cn(
                        "grid size-5 shrink-0 place-items-center rounded-full border",
                        item.completed
                          ? "border-success bg-success/15 text-success"
                          : "border-border text-transparent",
                      )}
                      aria-hidden="true"
                    >
                      <CheckIcon size={13} strokeWidth={2.4} />
                    </span>
                    <span className="min-w-0 flex-1">
                      <span
                        className={cn(
                          "block text-sm font-medium",
                          item.completed && "text-muted-foreground line-through",
                        )}
                      >
                        {item.title}
                      </span>
                      {item.description ? (
                        <span className="mt-0.5 block text-xs text-muted-foreground">
                          {item.description}
                        </span>
                      ) : null}
                    </span>
                  </>
                );

                return (
                  <li key={item.id}>
                    <button
                      type="button"
                      className="flex w-full items-center gap-3 rounded-(--control-radius) bg-muted px-3.5 py-3 text-left outline-none transition-colors duration-(--motion-enter-duration) ease-(--motion-enter-easing) hover:bg-muted/70 focus-visible:ring-2 focus-visible:ring-ring motion-reduce:duration-0"
                      aria-pressed={item.completed}
                      onClick={() => toggleItem(item)}
                    >
                      {content}
                    </button>
                  </li>
                );
              })}
            </motion.ul>
          ) : null}
        </AnimatePresence>
      </AutoHeight>
    </motion.section>
  );
}
