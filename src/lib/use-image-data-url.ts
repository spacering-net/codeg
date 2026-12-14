"use client"

import { useMemo } from "react"

/** The base64 payload codeg carries for an image (attachment or generated). */
export interface ImageDataLike {
  data: string
  mime_type: string
}

/**
 * The `data:` URL for an image, built once per (data, mime) pair.
 *
 * These payloads reach multi-megabytes; composing `data:${mime};base64,${data}`
 * inline in JSX rebuilt the whole string on every render — including every
 * streaming commit while a turn produced other content. The URL is pure, so
 * memoizing it cannot change what the browser sees.
 */
export function useImageDataUrl(
  image: ImageDataLike | null | undefined
): string {
  const data = image?.data
  const mime = image?.mime_type
  return useMemo(
    () => (data && mime ? `data:${mime};base64,${data}` : ""),
    [data, mime]
  )
}
