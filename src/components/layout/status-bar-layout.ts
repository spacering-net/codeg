/**
 * The status bar's root: a group the labels below key off. `watchStatusBarFit`
 * sets `data-compact` on it when its entries don't fit with their words.
 */
export const STATUS_BAR_ROOT = "group/status-bar"

/**
 * The words after a status-bar icon ("2157 conversations", "Limits", "Add
 * command", …). When the bar has no room for them they leave the screen but
 * stay in the accessibility tree (`sr-only`), so the entry keeps its name;
 * give the entry a `title` too, so hovering still says it. `sr-only` also
 * takes the label out of the flex flow, so the capsule's gap goes with it and
 * the icon sits centred.
 */
export const STATUS_BAR_LABEL = "group-data-[compact=true]/status-bar:sr-only"

/**
 * Marks a part that may be cut short rather than make the labels go: only its
 * first child counts towards the room the bar needs (the limits summary, whose
 * accounts beyond the first already give way one by one).
 */
export const STATUS_BAR_ELASTIC = "data-status-bar-elastic"

/** The least room kept between the bar's leading and trailing clusters. */
const CLUSTER_GAP_PX = 12

/**
 * Whether the bar's clusters (its element children) fit side by side with
 * every label shown. Measured, not guessed from a breakpoint: how wide the
 * words are depends on the language, the counts and which entries are on.
 * Synchronous and undone before returning, so nothing of it is painted.
 */
export function statusBarFitsLabels(bar: HTMLElement): boolean {
  const clusters = Array.from(bar.children) as HTMLElement[]
  if (clusters.length === 0) return true
  const style = getComputedStyle(bar)
  const available =
    bar.clientWidth -
    (Number.parseFloat(style.paddingLeft) || 0) -
    (Number.parseFloat(style.paddingRight) || 0)

  const elastic = Array.from(
    bar.querySelectorAll<HTMLElement>(`[${STATUS_BAR_ELASTIC}]`)
  )
  const elasticWidths = elastic.map(
    (el) => el.firstElementChild?.getBoundingClientRect().width ?? 0
  )

  const compact = bar.dataset.compact
  const clusterStyles = clusters.map((el) => el.style.cssText)
  const elasticStyles = elastic.map((el) => el.style.cssText)
  bar.dataset.compact = "false"
  for (const el of clusters) {
    el.style.flexShrink = "0"
    el.style.minWidth = "max-content"
  }
  elastic.forEach((el, i) => {
    el.style.maxWidth = `${elasticWidths[i]}px`
  })

  let need = CLUSTER_GAP_PX * (clusters.length - 1)
  for (const el of clusters) need += el.getBoundingClientRect().width

  clusters.forEach((el, i) => {
    el.style.cssText = clusterStyles[i]
  })
  elastic.forEach((el, i) => {
    el.style.cssText = elasticStyles[i]
  })
  if (compact === undefined) delete bar.dataset.compact
  else bar.dataset.compact = compact

  return need <= available
}

/**
 * Keeps `data-compact` on the status bar in step with whether its labels fit:
 * on mount, when the bar is resized, and when what it shows changes (a count,
 * an entry coming or going, the language). Attach it as the bar root's `ref`;
 * the observers go with the element (a React 19 ref cleanup). The attribute is
 * set here, not rendered, so a re-render of the bar never resets it.
 */
export function watchStatusBarFit(
  bar: HTMLElement | null
): (() => void) | void {
  if (!bar) return
  const update = () => {
    const next = statusBarFitsLabels(bar) ? "false" : "true"
    if (bar.dataset.compact !== next) bar.dataset.compact = next
  }
  update()
  // Only the bar itself is watched for size: its width comes from the window,
  // never from its entries, so hiding the labels cannot feed back into
  // another resize. Its entries' changes come in as mutations.
  const resize =
    typeof ResizeObserver === "undefined" ? null : new ResizeObserver(update)
  resize?.observe(bar)
  const mutation =
    typeof MutationObserver === "undefined"
      ? null
      : new MutationObserver(update)
  mutation?.observe(bar, {
    childList: true,
    characterData: true,
    subtree: true,
  })
  return () => {
    resize?.disconnect()
    mutation?.disconnect()
  }
}
