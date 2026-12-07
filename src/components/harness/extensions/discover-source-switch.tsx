"use client"

/**
 * The discovery page's source switch (prototype ⑩, plan §10.4): "Official"
 * plus each added index; an index's entries come from
 * `extensions_index_entries` and install through their `latest` spec. U1
 * replaces this file and wires it into the discovery page. Export name and
 * props are final.
 */

/** `"official"` (SRN), or an index URL. */
export type DiscoverSource = "official" | { index: string }

export interface DiscoverSourceSwitchProps {
  value: DiscoverSource
  onChange: (next: DiscoverSource) => void
}

export function DiscoverSourceSwitch({ value }: DiscoverSourceSwitchProps) {
  // NOT_IMPLEMENTED(U1)
  return (
    <div
      data-ext-stub="U1"
      data-source={value === "official" ? "official" : value.index}
    />
  )
}
