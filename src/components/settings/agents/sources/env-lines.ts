/** Variables as `NAME=value` lines, sorted by name. */
export function formatEnv(env: Readonly<Record<string, string>>): string {
  return Object.keys(env)
    .sort()
    .map((name) => `${name}=${env[name]}`)
    .join("\n")
}

export interface EnvLines {
  env: Record<string, string>
  /** The lines (from 1) that are no `NAME=value`. */
  badLines: number[]
}

/** Blank lines and `#` comments are skipped; a value is everything after the
 *  first `=`. */
export function parseEnvLines(text: string): EnvLines {
  const env: Record<string, string> = {}
  const badLines: number[] = []
  text.split(/\r?\n/).forEach((line, index) => {
    const trimmed = line.trim()
    if (!trimmed || trimmed.startsWith("#")) return
    const at = trimmed.indexOf("=")
    const name = at === -1 ? "" : trimmed.slice(0, at).trim()
    if (!/^[A-Za-z_][A-Za-z0-9_]*$/.test(name)) badLines.push(index + 1)
    else env[name] = trimmed.slice(at + 1)
  })
  return { env, badLines }
}
