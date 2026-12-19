/**
 * The chat composer's editor ceiling: the 15rem the box itself was capped at
 * before it moved onto `ComposerFrame`, less the action row and the border.
 * On the editor rather than the box because the frame eases to its grid's
 * height — a cap on the box would clip the text instead of scrolling it — and
 * never more than 40% of a short (phone) screen. The box has no floor: on one
 * line it is its own height, and opened it is as tall as its text and its row
 * of buttons, as the assistant's box.
 */
export const COMPOSER_EDITOR_MAX_HEIGHT = "max-h-[min(12.375rem,40dvh)]"
