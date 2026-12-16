/** A to-do shown by the calendar. `date` is a local calendar day, not an instant. */
export interface TodoCalendarItem {
  id: string;
  title: string;
  date: Date;
  description?: string;
  completed?: boolean;
}

/**
 * The calendar's only connection to data. The UI never imports a client or
 * reads storage itself, so a Tauri IPC / HTTP implementation can be dropped
 * in later without touching the component.
 */
export interface TodoCalendarAdapter {
  /** Items to show. May be async; a failure keeps the last known list. */
  listItems: () => Promise<readonly TodoCalendarItem[]> | readonly TodoCalendarItem[];
  /**
   * Persist an explicit completion state, not a toggle: the UI has already
   * applied it optimistically and passes the target value, so the backend
   * must set it rather than invert it.
   */
  setCompleted: (id: string, completed: boolean) => Promise<void> | void;
  /** Persist the selected day, if the backend keeps it. */
  selectDate?: (date: Date) => void;
}
