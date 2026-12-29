// Line-based TOML text reading and editing for the Codex helpers.

function parseTomlStringLiteral(raw: string): string | null {
  const text = raw.trim()
  if (!text) return null

  if (text.startsWith('"')) {
    let escaped = false
    for (let i = 1; i < text.length; i += 1) {
      const ch = text[i]
      if (escaped) {
        escaped = false
        continue
      }
      if (ch === "\\") {
        escaped = true
        continue
      }
      if (ch === '"') {
        const literal = text.slice(0, i + 1)
        try {
          return JSON.parse(literal) as string
        } catch {
          return literal.slice(1, -1)
        }
      }
    }
    return null
  }

  if (text.startsWith("'")) {
    const end = text.indexOf("'", 1)
    if (end <= 0) return null
    return text.slice(1, end)
  }

  return null
}

export function parseTomlStringAssignment(
  rawLine: string
): { key: string; value: string } | null {
  const key = parseTomlAssignmentKey(rawLine)
  if (!key) return null
  const line = rawLine.trim()
  const equalsIndex = line.indexOf("=")
  const valueText = line.slice(equalsIndex + 1)
  const value = parseTomlStringLiteral(valueText)
  if (value === null) return null
  return { key, value: value.trim() }
}

export function parseTomlAssignmentKey(rawLine: string): string | null {
  const line = rawLine.trim()
  if (!line || line.startsWith("#")) return null
  const equalsIndex = line.indexOf("=")
  if (equalsIndex <= 0) return null
  const key = line.slice(0, equalsIndex).trim()
  if (!/^[A-Za-z0-9_.-]+$/.test(key)) return null
  return key
}

/**
 * What `rawLine` has after the `=` (a trailing comment included) when it
 * assigns exactly the single key `key` — bare, `"key"` or `'key'` (all one
 * TOML key). `null` when the line assigns anything else.
 *
 * Kept apart from {@link parseTomlAssignmentKey} on purpose: teaching the
 * shared parser quoted keys widens every scanner that uses it (a quoted
 * multi-line `model_provider` would then be half-deleted by the root writer).
 * Only the root booleans and integers that need it read and write through
 * this.
 */
function parseTomlNamedAssignment(rawLine: string, key: string): string | null {
  const match = rawLine
    .trim()
    // `[\s\S]`, not `.`: a comment may hold U+2028/U+2029, which `.` skips.
    .match(/^("[^"]*"|'[^']*'|[A-Za-z0-9_-]+)\s*=\s*([\s\S]*)$/)
  if (!match) return null
  const written = match[1]
  const name = /^["']/.test(written) ? written.slice(1, -1) : written
  return name === key ? match[2] : null
}

/** The boolean `rawLine` assigns to `key`, else `null`. TOML allows a comment
 *  after it with or without whitespace (`true# note`). */
export function parseTomlNamedBooleanAssignment(
  rawLine: string,
  key: string
): boolean | null {
  const match = parseTomlNamedAssignment(rawLine, key)?.match(
    /^(true|false)\s*(?:#[\s\S]*)?$/
  )
  return match ? match[1] === "true" : null
}

/** The integer `rawLine` assigns to `key`, else `null`; TOML allows a `_`
 *  between two digits. */
function parseTomlNamedIntegerAssignment(
  rawLine: string,
  key: string
): number | null {
  const match = parseTomlNamedAssignment(rawLine, key)?.match(
    /^([+-]?\d(?:_?\d)*)\s*(?:#[\s\S]*)?$/
  )
  return match ? Number(match[1].replace(/_/g, "")) : null
}

/** Index of the ROOT-table line that assigns `key`, whatever the value, in any
 *  of the spellings {@link parseTomlNamedAssignment} reads; -1 if none. */
function findTomlRootNamedIndex(lines: string[], key: string): number {
  const rootEnd = findTomlRootEndIndex(lines)
  const inString = tomlLinesInsideMultilineString(lines)
  for (let i = 0; i < rootEnd; i += 1) {
    if (inString[i]) continue
    if (parseTomlNamedAssignment(lines[i], key) !== null) return i
  }
  return -1
}

/** A ROOT-table integer; `null` when it isn't set, or is no integer. */
export function readTomlRootInteger(
  configTomlText: string,
  key: string
): number | null {
  const lines = configTomlText.split(/\r?\n/)
  const index = findTomlRootNamedIndex(lines, key)
  return index < 0 ? null : parseTomlNamedIntegerAssignment(lines[index], key)
}

export function parseTomlBooleanAssignment(
  rawLine: string
): { key: string; value: boolean } | null {
  const key = parseTomlAssignmentKey(rawLine)
  if (!key) return null
  const line = rawLine.trim()
  const equalsIndex = line.indexOf("=")
  const valueText = line.slice(equalsIndex + 1).trim()
  const boolMatch = valueText.match(/^(true|false)(?:\s+#.*)?$/)
  if (!boolMatch) return null
  return { key, value: boolMatch[1] === "true" }
}

/**
 * Whether a line opens a new TOML table — `[table]` or `[[array]]` — allowing
 * the trailing comment TOML permits after a header. Matching `[x]` exactly
 * (what these helpers used to do) makes `[features] # flags` invisible, which
 * is not a cosmetic miss: the scanner then keeps treating the lines below it as
 * root-table keys, so an upsert appends a SECOND `[features]` and the file
 * stops parsing.
 */
export function isTomlSectionHeader(rawLine: string): boolean {
  const line = rawLine.trim()
  return line.startsWith("[") && /^\[.*\]\s*(?:#.*)?$/.test(line)
}

/**
 * The table name from a `[table]` header, or null for anything else —
 * including `[[array]]`, which is not a plain table. Surrounding whitespace is
 * insignificant in TOML (`[ features ]` names `features`), so it is trimmed.
 */
export function tomlSectionHeaderName(rawLine: string): string | null {
  const match = rawLine.trim().match(/^\[([^[\]]*)\]\s*(?:#.*)?$/)
  return match ? match[1].trim() : null
}

/**
 * For each line, whether it begins inside a multi-line string — a `"""` or
 * `'''` value opened on an earlier line — and so is string content rather than
 * TOML structure. Exported for tests.
 *
 * Every line scanner in this file must skip such lines. codex's config.toml
 * takes multi-line values (`developer_instructions`, `compact_prompt`), and a
 * line inside one that looks like `[model_providers.x]` or `key = value` is
 * neither a header nor an assignment. Treating it as one makes a writer edit
 * the user's text, or delete a closing delimiter and break the document.
 *
 * A lexer, not a parser: it tracks basic and literal strings (single- and
 * multi-line) and comments, which is all it takes to know where a multi-line
 * string starts and ends.
 */
export function tomlLinesInsideMultilineString(lines: string[]): boolean[] {
  const inside: boolean[] = []
  let open: '"""' | "'''" | null = null
  for (const line of lines) {
    inside.push(open !== null)
    let i = 0
    while (i < line.length) {
      if (open !== null) {
        // A backslash escapes the next character in a basic string only.
        if (open === '"""' && line[i] === "\\") {
          i += 2
          continue
        }
        if (line.startsWith(open, i)) {
          // Up to two more quotes may sit just inside the closing delimiter.
          let end = i + 3
          for (let extra = 0; extra < 2 && line[end] === open[0]; extra += 1) {
            end += 1
          }
          i = end
          open = null
          continue
        }
        i += 1
        continue
      }
      const ch = line[i]
      if (ch === "#") break
      if (line.startsWith('"""', i) || line.startsWith("'''", i)) {
        open = ch === '"' ? '"""' : "'''"
        i += 3
        continue
      }
      if (ch === '"') {
        i += 1
        while (i < line.length && line[i] !== '"') {
          i += line[i] === "\\" ? 2 : 1
        }
        i += 1
        continue
      }
      if (ch === "'") {
        const end = line.indexOf("'", i + 1)
        i = end < 0 ? line.length : end + 1
        continue
      }
      i += 1
    }
  }
  return inside
}

function findTomlRootEndIndex(lines: string[]): number {
  const inString = tomlLinesInsideMultilineString(lines)
  for (let i = 0; i < lines.length; i += 1) {
    if (!inString[i] && isTomlSectionHeader(lines[i])) return i
  }
  return lines.length
}

function findTomlRootAssignmentIndex(lines: string[], key: string): number {
  const rootEnd = findTomlRootEndIndex(lines)
  const inString = tomlLinesInsideMultilineString(lines)
  for (let i = 0; i < rootEnd; i += 1) {
    if (inString[i]) continue
    const assignmentKey = parseTomlAssignmentKey(lines[i])
    if (assignmentKey === key) return i
  }
  return -1
}

function preferredTomlRootInsertionIndex(lines: string[], key: string): number {
  if (key === "model") {
    const providerIndex = findTomlRootAssignmentIndex(lines, "model_provider")
    return providerIndex >= 0 ? providerIndex : 0
  }
  let insertAt = findTomlRootEndIndex(lines)
  while (insertAt > 0 && lines[insertAt - 1].trim() === "") {
    insertAt -= 1
  }
  return insertAt
}

export function updateTomlRootStringKey(
  configTomlText: string,
  key: string,
  value: string
): string {
  const lineText = `${key} = ${JSON.stringify(value)}`
  const lines = configTomlText.split(/\r?\n/)
  const assignmentIndex = findTomlRootAssignmentIndex(lines, key)

  const nextValue = value.trim()
  if (!nextValue) {
    if (assignmentIndex >= 0) {
      lines.splice(assignmentIndex, 1)
    }
    return lines.join("\n").trim()
  }

  const insertAt = preferredTomlRootInsertionIndex(lines, key)
  if (assignmentIndex >= 0) {
    lines[assignmentIndex] = lineText
  } else {
    lines.splice(Math.max(0, insertAt), 0, lineText)
  }
  return lines.join("\n").trim()
}

/**
 * Set (a boolean or an integer) or remove (`null`) a ROOT-table key. A new key
 * goes at the end of the root table — only the assignment line, no separator,
 * so switching on and back off returns the original text exactly.
 *
 * Every other byte is kept: no trimming, and the file's own line ending
 * (CRLF stays CRLF). Only the one assignment line is added or dropped, or
 * the value in it replaced — the way the user wrote its key, and what they
 * noted behind it, stay.
 */
export function updateTomlRootPlainKey(
  configTomlText: string,
  key: string,
  value: boolean | number | null
): string {
  const eol = configTomlText.includes("\r\n") ? "\r\n" : "\n"
  const lines = configTomlText.split(/\r?\n/)
  const assignmentIndex = findTomlRootNamedIndex(lines, key)
  if (value === null) {
    if (assignmentIndex >= 0) {
      lines.splice(assignmentIndex, 1)
    }
    return lines.join(eol)
  }

  const lineText = `${key} = ${value}`
  if (assignmentIndex >= 0) {
    const written = lines[assignmentIndex].match(
      /^([^=]*=\s*)(?:true|false|[+-]?\d(?:_?\d)*)(\s*(?:#[\s\S]*)?)$/
    )
    lines[assignmentIndex] = written
      ? `${written[1]}${value}${written[2]}`
      : lineText
    return lines.join(eol)
  }
  const insertAt = Math.max(0, preferredTomlRootInsertionIndex(lines, key))
  lines.splice(insertAt, 0, lineText)
  return lines.join(eol)
}

export function findTomlSectionRange(
  lines: string[],
  sectionName: string
): { start: number; end: number } | null {
  const inString = tomlLinesInsideMultilineString(lines)
  let sectionStart = -1
  let sectionEnd = lines.length
  for (let i = 0; i < lines.length; i += 1) {
    if (inString[i]) continue
    if (sectionStart < 0) {
      if (tomlSectionHeaderName(lines[i]) === sectionName) {
        sectionStart = i
      }
      continue
    }
    if (isTomlSectionHeader(lines[i])) {
      sectionEnd = i
      break
    }
  }
  if (sectionStart < 0) return null
  return { start: sectionStart, end: sectionEnd }
}

/**
 * Index of the first line in `[start, end)` that assigns `key`, skipping
 * string content (see {@link tomlLinesInsideMultilineString}); -1 if none.
 */
export function findTomlKeyInRange(
  lines: string[],
  start: number,
  end: number,
  key: string
): number {
  const inString = tomlLinesInsideMultilineString(lines)
  for (let i = start; i < end; i += 1) {
    if (!inString[i] && parseTomlAssignmentKey(lines[i]) === key) return i
  }
  return -1
}

/**
 * Drop any ROOT-level `<section>.<key> = …` line — the dotted spelling of the
 * very key this upsert is about to write into `[section]`.
 *
 * TOML treats `features.skills = true` and `[features]` + `skills = true` as
 * the same key, but they cannot coexist: the dotted form defines the `features`
 * table implicitly, so a later `[features]` header is a hard
 * "trying to redefine an already defined table" parse error. Leaving the dotted
 * line in place therefore breaks both directions — turning the switch OFF would
 * not remove the value the reader still sees (the control snaps back), and
 * turning it ON would emit a config.toml the backend refuses to persist.
 *
 * Only lines above the FIRST section header are considered: inside
 * `[model_providers.codeg]`, `features.skills` means
 * `model_providers.codeg.features.skills`, an unrelated key we must not touch.
 */
function stripRootDottedKey(
  lines: string[],
  sectionName: string,
  key: string
): void {
  const dotted = `${sectionName}.${key}`
  for (
    let index = findTomlRootAssignmentIndex(lines, dotted);
    index >= 0;
    index = findTomlRootAssignmentIndex(lines, dotted)
  ) {
    lines.splice(index, 1)
  }
}

/**
 * Index of the last ROOT-level `<section>.…` dotted assignment, or -1.
 *
 * A surviving sibling means the root table already defines `[section]`
 * implicitly, so emitting a `[section]` header would be a redefinition. Writing
 * the new key in the same dotted spelling keeps the document valid and leaves
 * the sibling — someone else's setting — exactly where the user put it.
 */
function lastRootDottedSiblingIndex(
  lines: string[],
  sectionName: string
): number {
  const prefix = `${sectionName}.`
  const rootEnd = findTomlRootEndIndex(lines)
  const inString = tomlLinesInsideMultilineString(lines)
  let last = -1
  for (let i = 0; i < rootEnd; i += 1) {
    if (inString[i]) continue
    if (parseTomlAssignmentKey(lines[i])?.startsWith(prefix)) last = i
  }
  return last
}

export function upsertTomlSectionBooleanKey(
  configTomlText: string,
  sectionName: string,
  key: string,
  value: boolean | null
): string {
  const lines = configTomlText.split(/\r?\n/)
  stripRootDottedKey(lines, sectionName, key)
  const section = findTomlSectionRange(lines, sectionName)

  if (section) {
    const assignmentIndex = findTomlKeyInRange(
      lines,
      section.start + 1,
      section.end,
      key
    )

    if (value === null) {
      if (assignmentIndex >= 0) {
        lines.splice(assignmentIndex, 1)
      }
      const refreshedSection = findTomlSectionRange(lines, sectionName)
      if (refreshedSection) {
        const hasEntries = lines
          .slice(refreshedSection.start + 1, refreshedSection.end)
          .some((rawLine) => {
            const line = rawLine.trim()
            return line !== "" && !line.startsWith("#")
          })
        if (!hasEntries) {
          const before = lines.slice(0, refreshedSection.start)
          const after = lines.slice(refreshedSection.end)
          while (before.length > 0 && before[before.length - 1].trim() === "") {
            before.pop()
          }
          while (after.length > 0 && after[0].trim() === "") {
            after.shift()
          }
          const merged =
            before.length > 0 && after.length > 0
              ? [...before, "", ...after]
              : [...before, ...after]
          return merged.join("\n").trim()
        }
      }
      return lines.join("\n").trim()
    }

    const lineText = `${key} = ${value ? "true" : "false"}`
    if (assignmentIndex >= 0) {
      lines[assignmentIndex] = lineText
    } else {
      let insertAt = section.end
      for (let i = section.end - 1; i > section.start; i -= 1) {
        if (lines[i].trim() !== "") {
          insertAt = i + 1
          break
        }
      }
      lines.splice(insertAt, 0, lineText)
    }
    return lines.join("\n").trim()
  }

  // No `[section]` to edit. Removing is still not a no-op: a root-level dotted
  // spelling of this key may have just been stripped above, and that IS the
  // value the reader was showing.
  if (value === null) {
    return lines.join("\n").trim()
  }

  const lineText = `${key} = ${value ? "true" : "false"}`

  // The root table may already define this section through a dotted sibling we
  // must not touch (`features.skills = true` while we write
  // `features.default_mode_request_user_input`). Join it in its own spelling
  // rather than opening a header that would redefine the table.
  const sibling = lastRootDottedSiblingIndex(lines, sectionName)
  if (sibling >= 0) {
    lines.splice(sibling + 1, 0, `${sectionName}.${lineText}`)
    return lines.join("\n").trim()
  }

  const insertAt = findTomlRootEndIndex(lines)
  const prefixBlank =
    insertAt > 0 && lines[insertAt - 1].trim() !== "" ? [""] : []
  const suffixBlank =
    insertAt < lines.length && lines[insertAt].trim() !== "" ? [""] : []
  lines.splice(
    insertAt,
    0,
    ...prefixBlank,
    `[${sectionName}]`,
    lineText,
    ...suffixBlank
  )
  return lines.join("\n").trim()
}
