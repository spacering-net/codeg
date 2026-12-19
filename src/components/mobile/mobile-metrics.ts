/**
 * The phone UI's one measure, so its screens line up with each other.
 *
 * Text and content stand 1rem in from the sides (`MOBILE_GUTTER`) — a tab's
 * large title, a list's rows and headings, a settings card, the conversation
 * and its input box.
 *
 * A header row (`MOBILE_HEADER_ROW`) is 3.25rem tall, its round 2.5rem
 * buttons (`MOBILE_ICON_BUTTON`) 0.25rem in from its sides. What lines up
 * is the glyph as drawn, not its box: a 1.25rem icon (`MOBILE_ICON`) draws
 * about 1/12 of its box in from either side (lucide's 2px of 24), so its
 * box edge 0.625rem in from the button's puts the drawn edge on the 1rem
 * gutter — a corner button's glyph ends where the content does.
 *
 * The back button is the same button at the other end, the same 0.25rem
 * in, with the same wash: its arrow (`ArrowLeft`) draws 1/6 of its box in,
 * about the width of the glyphs at the right, so it stands on the gutter as
 * they do — a chevron, a third of its box in, would stand short of it.
 */
export const MOBILE_GUTTER = "px-4"
export const MOBILE_HEADER_ROW = "h-13 px-1"
/** The title of a header row with no back button, on the gutter (the row's
 *  0.25rem and this 0.75rem). */
export const MOBILE_HEADER_TITLE_START = "ps-3"
export const MOBILE_ICON_BUTTON =
  "relative inline-flex size-10 shrink-0 items-center justify-center rounded-full text-foreground hover:bg-muted active:bg-muted"
export const MOBILE_ICON = "size-5"
/** The back arrow (`ArrowLeft`), turned round in a right-to-left
 *  layout. */
export const MOBILE_BACK_ICON = "size-5 rtl:rotate-180"
