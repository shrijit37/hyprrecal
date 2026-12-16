import type {
  TodoCalendarAdapter,
  TodoCalendarItem,
} from "@/types/todo-calendar";

/**
 * In-memory adapter. The daemon has no to-do API yet, so this keeps the
 * calendar usable and gives the UI one typed seam for the real backend.
 *
 * TODO(backend): replace the calls here with typed Tauri IPC commands (or a
 * repository over the existing store) once to-dos are persisted. The calendar
 * component needs no changes when that happens.
 */
export function createInMemoryAdapter(
  initial: readonly TodoCalendarItem[] = [],
): TodoCalendarAdapter {
  let items = initial.map((item) => ({ ...item, date: new Date(item.date) }));

  return {
    listItems: () => items.map((item) => ({ ...item, date: new Date(item.date) })),
    setCompleted: (id, completed) => {
      items = items.map((entry) =>
        entry.id === id ? { ...entry, completed } : entry,
      );
    },
  };
}

/** Dev-only fixture for exercising the agenda before a backend exists. */
export function sampleTodoItems(now = new Date()): TodoCalendarItem[] {
  const today = new Date(now.getFullYear(), now.getMonth(), now.getDate());
  const tomorrow = new Date(today.getFullYear(), today.getMonth(), today.getDate() + 1);
  return [
    {
      id: "sample-review-captures",
      title: "Review today's captures",
      description: "Sample item — replace with backend data",
      date: today,
      completed: true,
    },
    {
      id: "sample-plan-tomorrow",
      title: "Plan tomorrow",
      description: "Sample item — replace with backend data",
      date: tomorrow,
    },
  ];
}
