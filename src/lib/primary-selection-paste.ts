/**
 * Middle-click paste of the PRIMARY selection in the Linux desktop app.
 *
 * On X11 / Wayland a middle click pastes PRIMARY (the text last selected
 * anywhere), not CLIPBOARD (the last Ctrl+C). WebKitGTK gets this right only
 * in its own default insertion: the `paste` event it fires for the middle
 * click carries CLIPBOARD's contents in `clipboardData` (WebKit's
 * `Editor::paste` always builds the event's data from the copy-and-paste
 * pasteboard). The chat composer (ProseMirror), the terminal (xterm.js) and
 * the code editor (Monaco) all cancel the event and insert `clipboardData`
 * themselves, so a middle click in any of them pasted the Ctrl+C text.
 *
 * WebKit fires that `paste` synchronously while handling the middle button's
 * release, after the page's `mouseup`. So a middle `mouseup` arms a claim on
 * the next trusted `paste`; that event is cancelled before any editor sees it,
 * PRIMARY is read from the app (`read_primary_selection`), and the paste is
 * re-dispatched at the same target carrying PRIMARY's text — every editor then
 * takes it through its own paste path, exactly as a keyboard paste. When
 * nothing claims the re-dispatched event (a plain input), the text is inserted
 * the way the browser's own paste would have.
 *
 * Desktop app on Linux only: browsers on Linux already hand a middle-click
 * paste PRIMARY's text, and no other desktop has a PRIMARY selection.
 */

/**
 * How long a middle-button release stays armed. The paste it causes arrives
 * in the same task, so this only has to outlive that task; a timer can never
 * fire inside it however long the page's own `mouseup` handlers take.
 */
const ARM_MS = 50

/** The pastes {@link deliverPaste} dispatched, which are never claimed again. */
const redispatched = new WeakSet<Event>()

/**
 * Hand `text` to `target` as a paste. The event is re-dispatched so whichever
 * editor owns the target pastes it its own way; when none takes it (it was
 * neither cancelled nor stopped on the way up to the window), the text is
 * inserted at the selection as the browser's default paste would.
 */
export function deliverPaste(
  win: Window,
  target: EventTarget,
  text: string
): void {
  const doc = win.document
  let event: ClipboardEvent | null = null
  try {
    const data = new DataTransfer()
    data.setData("text/plain", text)
    event = new ClipboardEvent("paste", {
      clipboardData: data,
      bubbles: true,
      cancelable: true,
      composed: true,
    })
  } catch {
    event = null
  }
  // An engine that drops `clipboardData` from the init dictionary would make
  // every editor paste nothing; insert the text directly instead.
  if (!event || event.clipboardData?.getData("text/plain") !== text) {
    doc.execCommand("insertText", false, text)
    return
  }

  let reachedWindow = false
  const onBubble = (e: Event) => {
    if (e === event) reachedWindow = true
  }
  win.addEventListener("paste", onBubble)
  redispatched.add(event)
  try {
    target.dispatchEvent(event)
  } finally {
    win.removeEventListener("paste", onBubble)
  }
  // A handler that stops the event without cancelling it (xterm.js) has
  // pasted it already; inserting as well would paste twice.
  if (reachedWindow && !event.defaultPrevented) {
    doc.execCommand("insertText", false, text)
  }
}

/**
 * Install the middle-click claim on `win`. `readPrimary` resolves to the
 * PRIMARY selection's text, or null when nothing is selected. Returns the
 * uninstaller.
 */
export function installPrimarySelectionPaste(
  win: Window,
  readPrimary: () => Promise<string | null>
): () => void {
  let armed = false
  let disarmTimer: number | null = null

  const disarm = () => {
    armed = false
    if (disarmTimer !== null) {
      win.clearTimeout(disarmTimer)
      disarmTimer = null
    }
  }

  const onMouseUp = (event: MouseEvent) => {
    if (event.button !== 1) return
    disarm()
    armed = true
    disarmTimer = win.setTimeout(disarm, ARM_MS)
  }

  const onPaste = (event: ClipboardEvent) => {
    if (!armed || redispatched.has(event)) return
    disarm()
    const target = event.target
    if (!target) return
    event.preventDefault()
    event.stopImmediatePropagation()

    const doc = win.document
    const focused = doc.activeElement
    // Should PRIMARY be unreadable, paste what WebKit offered: no worse than
    // before this claim existed.
    const offered = event.clipboardData?.getData("text/plain") ?? ""
    void readPrimary()
      .catch((error: unknown) => {
        console.warn("[primary-selection] reading PRIMARY failed:", error)
        return offered
      })
      .then((text) => {
        if (!text) return
        // Focus moved on while PRIMARY was read: the paste no longer has
        // anywhere it was meant to go.
        if (doc.activeElement !== focused) return
        if (target instanceof Node && !target.isConnected) return
        deliverPaste(win, target, text)
      })
  }

  win.addEventListener("mouseup", onMouseUp, true)
  win.addEventListener("paste", onPaste, true)
  return () => {
    disarm()
    win.removeEventListener("mouseup", onMouseUp, true)
    win.removeEventListener("paste", onPaste, true)
  }
}

/** The PRIMARY selection's text, from the desktop app's GTK clipboard. */
export async function readPrimarySelection(): Promise<string | null> {
  const { invoke } = await import("@tauri-apps/api/core")
  return invoke<string | null>("read_primary_selection")
}
