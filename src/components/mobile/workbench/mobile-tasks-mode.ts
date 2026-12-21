/** What the tasks tab shows: the to-do tasks, or the repository's pull
 *  requests or issues. */
export type MobileTasksMode = "todo" | "prs" | "issues"
export const MOBILE_TASKS_MODES: readonly MobileTasksMode[] = [
  "todo",
  "prs",
  "issues",
]

const STORAGE_KEY = "codeg:mobile-tasks-mode"
export const SHOW_TODO_EVENT = "codeg:mobile-tasks-todo"

export function loadTasksMode(): MobileTasksMode {
  try {
    const raw = window.localStorage.getItem(STORAGE_KEY)
    return MOBILE_TASKS_MODES.includes(raw as MobileTasksMode)
      ? (raw as MobileTasksMode)
      : "todo"
  } catch {
    return "todo"
  }
}

export function saveTasksMode(mode: MobileTasksMode): void {
  try {
    window.localStorage.setItem(STORAGE_KEY, mode)
  } catch {
    // Not remembered: the tab opens on the to-do tasks next time.
  }
}

/**
 * The tasks tab on its to-do tasks — for a task opened from elsewhere (the
 * side panel, an extension), which would otherwise land on the pull
 * requests or issues the tab was left on. Remembered for a tab not mounted
 * yet; told to one that is.
 */
export function showTodoTasks(): void {
  saveTasksMode("todo")
  window.dispatchEvent(new Event(SHOW_TODO_EVENT))
}
