/**
 * A few lines of DOM building, so the Shell needs no framework. Text always
 * goes in through `textContent`: Host names and device names come from
 * outside and are never parsed as HTML.
 */

export type Child = Node | string | null | undefined | false

export interface Props {
  class?: string
  text?: string
  attrs?: Record<string, string>
  onClick?: (event: MouseEvent) => void
}

export function h<K extends keyof HTMLElementTagNameMap>(
  tag: K,
  props: Props | null = null,
  ...children: Child[]
): HTMLElementTagNameMap[K] {
  const created = document.createElement(tag)
  // Worked on as a plain HTMLElement: methods of the generic element type
  // resolve to a union of every element's overloads.
  const el: HTMLElement = created
  if (props?.class) el.className = props.class
  if (props?.text !== undefined) el.textContent = props.text
  if (props?.attrs) {
    for (const [name, value] of Object.entries(props.attrs)) {
      el.setAttribute(name, value)
    }
  }
  const onClick = props?.onClick
  if (onClick) el.addEventListener("click", (event) => onClick(event))
  for (const child of children) {
    if (child === null || child === undefined || child === false) continue
    el.append(child)
  }
  return created
}
