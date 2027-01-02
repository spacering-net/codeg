/** The dot between the parts of a line's name ("Codex · tests"), where the
 *  line's own gap sets it off. */
export function NameDot() {
  return (
    <span aria-hidden="true" className="shrink-0 text-muted-foreground">
      ·
    </span>
  )
}
