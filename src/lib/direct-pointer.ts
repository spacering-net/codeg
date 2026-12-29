/** A pointer known not to be a mouse; one that isn't named is taken for one. */
export function isDirectPointer(pointerType: string | undefined): boolean {
  return pointerType === "touch" || pointerType === "pen"
}
