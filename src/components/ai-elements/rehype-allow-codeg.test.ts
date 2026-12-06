import { describe, expect, it } from "vitest"
import { defaultRehypePlugins } from "streamdown"

import { rehypePluginsAllowingCodeg } from "./rehype-allow-codeg"
import { LOCAL_IMAGE_TAG } from "./remark-local-images"

/** Pull the href protocol allow-list out of a `[rehypeSanitize, schema]` tuple. */
function hrefProtocols(plugin: unknown): string[] | undefined {
  if (!Array.isArray(plugin)) return undefined
  const schema = plugin[1] as { protocols?: { href?: string[] } } | undefined
  return schema?.protocols?.href
}

/** Pull one tag's attribute allow-list out of the same tuple. */
function tagAttributes(plugin: unknown, tag: string): unknown[] | undefined {
  if (!Array.isArray(plugin)) return undefined
  const schema = plugin[1] as
    | { attributes?: Record<string, unknown[]> }
    | undefined
  return schema?.attributes?.[tag]
}

/** Pull the tag allow-list out of the same tuple. */
function tagNames(plugin: unknown): string[] | undefined {
  if (!Array.isArray(plugin)) return undefined
  return (plugin[1] as { tagNames?: string[] } | undefined)?.tagNames
}

describe("rehypePluginsAllowingCodeg", () => {
  it("adds `codeg` to the sanitize schema's href protocol allow-list", () => {
    // Guards against an upstream rename of the `sanitize` key — the whole fix
    // hinges on this entry existing.
    const sanitizeIndex = Object.keys(defaultRehypePlugins).indexOf("sanitize")
    expect(sanitizeIndex).toBeGreaterThanOrEqual(0)

    const href = hrefProtocols(
      rehypePluginsAllowingCodeg(defaultRehypePlugins)[sanitizeIndex]
    )
    expect(href).toContain("codeg")
    // Exactly once — no duplicate even if re-derived.
    expect(href?.filter((p) => p === "codeg")).toHaveLength(1)
    // Pre-existing protocols are preserved (https is always present).
    expect(href).toContain("https")
  })

  it("allows the local-image element and its attributes under both hast spellings", () => {
    const sanitizeIndex = Object.keys(defaultRehypePlugins).indexOf("sanitize")
    const sanitize =
      rehypePluginsAllowingCodeg(defaultRehypePlugins)[sanitizeIndex]
    const tags = tagNames(sanitize)
    expect(tags).toContain(LOCAL_IMAGE_TAG)
    expect(tags?.filter((tag) => tag === LOCAL_IMAGE_TAG)).toHaveLength(1)
    // The shipped tags are all still there.
    for (const tag of tagNames(defaultRehypePlugins.sanitize) ?? []) {
      expect(tags).toContain(tag)
    }
    // The camelCased names are what sanitize sees while `rehype-raw` runs
    // ahead of it; the dashed ones are what it would see without that
    // round-trip. Neither spelling alone is safe to rely on across upgrades.
    expect(tagAttributes(sanitize, LOCAL_IMAGE_TAG)).toEqual(
      expect.arrayContaining([
        "dataCodegLocalImage",
        "dataCodegImageLinked",
        "data-codeg-local-image",
        "data-codeg-image-linked",
      ])
    )
    // A span no longer carries a local image (raw HTML naming one stays text).
    const span = tagAttributes(sanitize, "span")
    expect(span).not.toContain("dataCodegLocalImage")
    expect(span).toEqual(expect.arrayContaining(["dataCodegForgeImage"]))
    // The shipped schema's own `span` entries (if any) are preserved.
    for (const attribute of tagAttributes(
      defaultRehypePlugins.sanitize,
      "span"
    ) ?? []) {
      expect(span).toContainEqual(attribute)
    }
  })

  it("preserves plugin count and order, passing raw/harden through by reference", () => {
    const keys = Object.keys(defaultRehypePlugins)
    const result = rehypePluginsAllowingCodeg(defaultRehypePlugins)
    expect(result).toHaveLength(keys.length)
    keys.forEach((key, i) => {
      if (key !== "sanitize") {
        expect(result[i]).toBe(defaultRehypePlugins[key])
      }
    })
  })

  it("clones rather than mutating the shipped sanitize schema", () => {
    // The shipped default must not already contain codeg, else the fix is moot.
    expect(hrefProtocols(defaultRehypePlugins.sanitize)).not.toContain("codeg")
    rehypePluginsAllowingCodeg(defaultRehypePlugins)
    // Still absent on the original after deriving — we built a new schema.
    expect(hrefProtocols(defaultRehypePlugins.sanitize)).not.toContain("codeg")
  })
})
