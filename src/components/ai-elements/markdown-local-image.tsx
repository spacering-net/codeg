"use client"

import {
  createContext,
  useContext,
  useEffect,
  useMemo,
  useState,
  type ReactNode,
} from "react"
import type { Components } from "streamdown"
import { ImageOff, Loader2 } from "lucide-react"
import { useTranslations } from "next-intl"
import { readFileBase64, readWorkspaceFileBase64 } from "@/lib/api"
import {
  createLocalImageLoader,
  resolveLocalImage,
} from "@/lib/markdown-local-image"
import {
  ImageActions,
  useImageActions,
} from "@/components/message/image-actions"
import { ImagePreviewDialog } from "@/components/ui/image-preview-dialog"
import { LOCAL_IMAGE_TAG } from "./remark-local-images"

type ImageScope = {
  /** Null for a transcript whose folder is unknown. */
  root: string | null
  load: ReturnType<typeof createLocalImageLoader>
}
const LocalImageContext = createContext<ImageScope | null>(null)

/**
 * Scope belongs to this transcript, never the globally active folder. Without
 * a folder, an absolute path still names its file. Markdown from outside any
 * transcript, an issue body for one, has no scope and loads no local file.
 */
export function MarkdownImageProvider({
  rootPath,
  children,
}: {
  rootPath: string | null
  children: ReactNode
}) {
  const root = rootPath || null
  const scope = useMemo(
    () => ({
      root,
      // Outside the root: the file panel's own reader, as for a path the
      // user clicks.
      load: createLocalImageLoader(
        root,
        readWorkspaceFileBase64,
        readFileBase64
      ),
    }),
    [root]
  )
  return (
    <LocalImageContext.Provider value={scope}>
      {children}
    </LocalImageContext.Provider>
  )
}

/**
 * This transcript's working directory — the root its local Markdown images
 * resolve against — for anything else in the thread that names a file by a
 * relative path. Same rule: never the globally active folder, which a
 * background conversation from another folder does not share. `null` outside
 * a transcript, or for one with no folder.
 */
export function useTranscriptRoot(): string | null {
  return useContext(LocalImageContext)?.root ?? null
}

/**
 * The bytes of the local image file `source` names (a path or a `file:`
 * URI), read through this transcript's image scope the way a Markdown image
 * is. `data` is `undefined` while the read is out and `null` when it failed;
 * the whole result is `null` when there is nothing to read (no source, no
 * transcript scope, not an image file).
 */
export function useLocalImageFile(
  source: string | null
): { name: string; data: string | null | undefined } | null {
  const scope = useContext(LocalImageContext)
  const target = scope && source ? resolveLocalImage(source, scope.root) : null
  const path = target?.path
  const [result, setResult] = useState<{
    scope: ImageScope
    path: string
    data: string | null
  } | null>(null)
  useEffect(() => {
    if (!scope || !path) return
    let cancelled = false
    void scope.load(path).then((data) => {
      if (!cancelled) setResult({ scope, path, data })
    })
    return () => {
      cancelled = true
    }
  }, [scope, path])
  if (!target) return null
  // Never the bytes of another file or transcript while this one loads.
  const data =
    result?.scope === scope && result?.path === path ? result.data : undefined
  return { name: target.name, data }
}

function LocalMarkdownImage({
  source,
  alt,
  linked,
}: {
  source: string
  alt: string
  linked: boolean
}) {
  const scope = useContext(LocalImageContext)
  const t = useTranslations("Folder.chat.messageList")
  const target = scope ? resolveLocalImage(source, scope.root) : null
  const path = target?.path
  const [result, setResult] = useState<{
    scope: ImageScope
    path: string
    data: string | null
  } | null>(null)
  const [preview, setPreview] = useState<{
    scope: ImageScope
    path: string
  } | null>(null)
  const { canCopy, copy, download } = useImageActions()
  useEffect(() => {
    if (!scope || !path) return
    let cancelled = false
    void scope.load(path).then((data) => {
      if (!cancelled) setResult({ scope, path, data })
    })
    return () => {
      cancelled = true
    }
  }, [scope, path])

  // A source or transcript change must never paint bytes from the previous
  // scope while its replacement is loading (including out-of-order reads).
  const current =
    result?.scope === scope && result?.path === path ? result : null
  const label = alt || target?.name || source
  if (!scope || !target || current?.data === null) {
    return (
      <span
        role="img"
        aria-label={label}
        className="inline-flex max-w-full items-center gap-1.5 text-muted-foreground"
      >
        <ImageOff aria-hidden="true" className="size-4 shrink-0" />
        <span className="wrap-anywhere">{label}</span>
      </span>
    )
  }
  if (!current) {
    return (
      <span
        role="status"
        className="inline-flex max-w-full items-center gap-1.5 text-muted-foreground"
      >
        <Loader2 aria-hidden="true" className="size-4 shrink-0 animate-spin" />
        <span className="wrap-anywhere">{label}</span>
      </span>
    )
  }
  const image = {
    name: target.name,
    mime_type: target.mime,
    data: current.data!,
    uri: null,
  }
  const src = `data:${image.mime_type};base64,${image.data}`
  const picture = (
    // eslint-disable-next-line @next/next/no-img-element
    <img
      key={target.path}
      {...localImageSource(pathAsDestination(target.path), src)}
      alt={label}
      className="h-auto max-h-96 max-w-full object-contain"
      onError={() => setResult({ scope, path: target.path, data: null })}
    />
  )
  return (
    <>
      <ImageActions
        image={image}
        as="span"
        className="inline-block max-w-full align-middle"
      >
        {linked ? (
          picture
        ) : (
          <button
            type="button"
            className="inline-block max-w-full cursor-zoom-in"
            aria-label={label}
            onClick={() => setPreview({ scope, path: target.path })}
          >
            {picture}
          </button>
        )}
      </ImageActions>
      <ImagePreviewDialog
        src={src}
        alt={label}
        open={preview?.scope === scope && preview?.path === target.path}
        onOpenChange={(open) =>
          setPreview(open ? { scope, path: target.path } : null)
        }
        onDownload={() => void download(image)}
        onCopy={canCopy ? () => void copy(image) : undefined}
        copyLabel={t("copyImage")}
        downloadLabel={t("downloadImage")}
        renderImage={(preview) => (
          <ImageActions image={image}>{preview}</ImageActions>
        )}
      />
    </>
  )
}

/**
 * The `<img>` attributes for a local image shown from the bytes read for it:
 * the picture comes from `srcSet`, and `src` keeps a Markdown destination
 * naming the file. Streamdown's table copy and download (2.8+) write each
 * image as `![alt](src)` from its `src` attribute — with the data URL there, a
 * table holding one screenshot copied a megabyte of base64 and failed against
 * its size limit. With a 1x candidate in `srcset` a browser never requests
 * `src`, so the destination goes only where Markdown is wanted.
 *
 * Only on an `<img>` made with them: React sets `srcset` before `src` when it
 * creates an image, but in prop order when it updates one, and WebKit starts
 * loading `src` as soon as it is set — so the caller keys the element to the
 * file, and a bare `src` is never handed over while the bytes load.
 */
export function localImageSource(destination: string, shown: string) {
  return { srcSet: shown, src: destination }
}

/**
 * A file path as a destination that reads back as the same file: `%`, `#`
 * and `?` escaped, which `localImagePath` takes for an escape, a fragment and
 * a query (and Streamdown's export leaves as they are). Never a `file:` URL or
 * any other address.
 */
function pathAsDestination(path: string): string {
  return path.replace(/[%#?]/g, (c) => encodeURIComponent(c))
}

/** A local image's element (`remarkLocalImages`), drawn as the image. */
function MarkdownLocalImage({
  children,
  ...props
}: {
  node?: unknown
  children?: ReactNode
  "data-codeg-local-image"?: string
  "data-codeg-image-linked"?: string
}) {
  // Non-empty, not merely present: `remarkLocalImages` only ever emits a
  // destination it already parsed, so a valueless attribute can only come from
  // author-written raw HTML — leave that element as the plain text it is
  // instead of decorating it with a broken-image icon.
  const source = props["data-codeg-local-image"]
  if (source) {
    return (
      <LocalMarkdownImage
        source={source}
        alt={typeof children === "string" ? children : ""}
        linked={props["data-codeg-image-linked"] === "true"}
      />
    )
  }
  return <span>{children}</span>
}

/** Local images only: a `<span>` is left to render as itself (see
 *  `LOCAL_IMAGE_TAG`). */
export const markdownLocalImageComponents: Components = {
  [LOCAL_IMAGE_TAG]: MarkdownLocalImage as Components[string],
}
