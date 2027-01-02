// React focus events bubble to the ask even from a menu portalled to
// document.body. Remember its focused element for keyboard shortcuts
// and for keeping the caret on the side the user is editing.
let askPanelFocusedElement: Element | null = null

export function setAskPanelFocusElement(element: Element | null): void {
  askPanelFocusedElement = element
}

export function clearAskPanelFocusElement(element?: Element | null): void {
  if (!element || askPanelFocusedElement === element) {
    askPanelFocusedElement = null
  }
}

export function isAskPanelElement(element: Element | null): boolean {
  if (!element) return false
  if (element.closest("[data-ask-panel]") != null) return true
  return (
    askPanelFocusedElement != null &&
    askPanelFocusedElement.isConnected &&
    (askPanelFocusedElement === element ||
      askPanelFocusedElement.contains(element))
  )
}
