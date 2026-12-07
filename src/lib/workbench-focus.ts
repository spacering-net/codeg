/**
 * "Open this workbench page on what I was looking at" — the hand-off from the
 * aux panel's work tabs to the full Automations / Tasks pages.
 *
 * The route pages are not kept mounted (WorkbenchRoutePage renders only the
 * active route), so the request is parked here for the page to pick up as it
 * mounts, then the caller switches routes. The page READS it in its state
 * initializers — so its first paint is already focused, with no frame of the
 * unfocused page — and CLEARS it from an effect: under StrictMode an initializer
 * runs twice, and consuming there would hand the second run nothing.
 *
 * A Tasks page already on screen also hears a request as it is parked
 * ({@link subscribeTasksFocus}) and applies it then.
 */

export interface AutomationsFocus {
  /** Project folder to filter the list by. */
  folderId: number | null
  /** Automation to select (and, with `intent: "edit"`, to open the editor on). */
  automationId?: number | null
  /** `create` opens the template gallery, its drafts defaulting to `folderId`. */
  intent?: "edit" | "create"
}

export interface TasksFocus {
  /** Project folder to filter the board by. */
  folderId: number | null
  /** A task to open the detail of once the board has it. */
  taskId?: number | null
}

let automationsFocus: AutomationsFocus | null = null
let tasksFocus: TasksFocus | null = null
const tasksFocusListeners = new Set<() => void>()

/** Park a focus for the Automations page (the caller then switches routes). */
export function requestAutomationsFocus(focus: AutomationsFocus): void {
  automationsFocus = focus
}

/** The parked focus, left in place — see the module comment. */
export function peekAutomationsFocus(): AutomationsFocus | null {
  return automationsFocus
}

/** Drop the focus a page has applied — only that one, so a newer request
 *  parked meanwhile survives for the page that is about to mount. */
export function clearAutomationsFocus(focus: AutomationsFocus | null): void {
  if (focus != null && automationsFocus === focus) automationsFocus = null
}

/** Park a focus for the Tasks page (the caller then switches routes). */
export function requestTasksFocus(focus: TasksFocus): void {
  tasksFocus = focus
  for (const listener of [...tasksFocusListeners]) listener()
}

/** Hear every request parked for the Tasks page: for the page while it is
 *  mounted (a request made then would otherwise wait for the next visit). */
export function subscribeTasksFocus(listener: () => void): () => void {
  tasksFocusListeners.add(listener)
  return () => {
    tasksFocusListeners.delete(listener)
  }
}

export function peekTasksFocus(): TasksFocus | null {
  return tasksFocus
}

export function clearTasksFocus(focus: TasksFocus | null): void {
  if (focus != null && tasksFocus === focus) tasksFocus = null
}
