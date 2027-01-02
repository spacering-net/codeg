"use client"

import { memo, useState } from "react"
import Image from "next/image"
import { AlertCircle, Download, ImageOff, ImagePlus } from "lucide-react"
import { useTranslations } from "next-intl"
import type { UserImageDisplay } from "@/lib/adapters/ai-elements-adapter"
import type { ToolCallStatus } from "@/lib/types"
import { ImagePreviewDialog } from "@/components/ui/image-preview-dialog"
import { useLocalImageFile } from "@/components/ai-elements/markdown-local-image"
import { ImageActions, useImageActions } from "./image-actions"
import { cn } from "@/lib/utils"

interface GeneratedImagesBlockProps {
  /**
   * Card heading. Codex image generation leaves this unset so the
   * translated "Image generation" copy is used. A Read, screenshot, or
   * fetched page passes the tool/page name instead.
   */
  label?: string | null
  /**
   * codex's revised prompt — what the model rewrote the user's request
   * into before passing to the image API. `null` when codex didn't echo
   * one back (e.g. failed generations) or it hasn't streamed in yet.
   */
  revisedPrompt: string | null
  /**
   * `null` while the agent has emitted the ToolCall but the image hasn't
   * arrived. The component renders an image-shaped skeleton placeholder
   * for this case so the user sees acknowledgement of work in progress
   * before the (often multi-second) image bytes land.
   *
   * NB: with codex-rs versions that don't emit `image_generation_begin`
   * events (≤ 0.122.0 at time of writing), there is no in-flight window
   * — `image` arrives populated on the very first tool_call event. The
   * placeholder branch is reached only when codex-rs upgrades to a
   * version that emits begin events.
   */
  image: UserImageDisplay | null
  /**
   * Live tool-call status. When `image` is null and `status === "failed"`,
   * the renderer shows a failure slot instead of a perpetual skeleton.
   * `null` (Rust-emitted JSONL replay blocks) is treated as success — by
   * definition such blocks always carry a present `image`.
   */
  status?: ToolCallStatus | null
  /**
   * Text an ordinary tool returned next to its image. It can run to a whole
   * source file, so it gets its own full-width, height-capped block instead of
   * the prompt's column.
   */
  outputText?: string | null
  className?: string
}

/**
 * Renders one codex-acp v0.14+ image-generation `ContentBlock` as a
 * labeled, in-position card showing the optional revised prompt and a
 * single generated image.
 *
 * Layout uses a container query (`@container/genimg`):
 *   - wide (≥ 28rem available): prompt on the left, image on the right
 *     (so the prompt fills the empty space next to a square thumbnail)
 *   - narrow: image stacks below the prompt, mirroring the original
 *     vertical layout
 *
 * Download is platform-aware:
 *   - desktop: native "Save As" via Tauri command
 *   - web: blob `<a download>`
 */
export const GeneratedImagesBlock = memo(function GeneratedImagesBlock({
  label,
  revisedPrompt,
  image: given,
  status,
  outputText,
  className,
}: GeneratedImagesBlockProps) {
  const t = useTranslations("Folder.chat.messageList")
  const [previewOpen, setPreviewOpen] = useState(false)
  // A picture the agent saved to a file comes by its `uri` alone: its bytes
  // are read from the file, the way a local Markdown image's are.
  const fromFile = given !== null && !given.data && !!given.uri
  const file = useLocalImageFile(fromFile && given ? (given.uri ?? null) : null)
  const image: UserImageDisplay | null =
    given === null
      ? null
      : given.data
        ? given
        : file?.data
          ? { ...given, data: file.data }
          : null
  const fileLoading = fromFile && file !== null && file.data === undefined
  // Only a failed call is a failure. A call that completed without a picture
  // to show (none came, or its file can't be read) says so without alarm.
  const isFailed = image === null && !fromFile && status === "failed"
  const isUnavailable =
    image === null &&
    !fileLoading &&
    (fromFile || (status === "completed" && given === null))
  const unavailableName = given?.name ?? file?.name ?? null

  const { canCopy, copy, download } = useImageActions()

  const trimmedPrompt =
    typeof revisedPrompt === "string" ? revisedPrompt.trim() : ""

  const trimmedOutput = outputText?.trim() ?? ""

  // The heading is agent-authored now (a filename, a page slug, or a tool
  // title) instead of one short fixed string, so it is bounded to a single
  // ellipsized line and carries the full text as a tooltip.
  const heading = label?.trim() || t("imageGeneration")

  return (
    <div
      className={cn(
        "@container/genimg rounded-md border border-border/70 bg-muted/20 p-3",
        className
      )}
    >
      <div className="flex items-center gap-1.5 text-sm font-medium text-foreground">
        <ImagePlus className="h-3.5 w-3.5 shrink-0 text-primary" />
        <span className="min-w-0 truncate" title={heading}>
          {heading}
        </span>
      </div>

      <div className="mt-2.5 flex flex-col gap-3 @[28rem]/genimg:flex-row @[28rem]/genimg:items-start">
        {trimmedPrompt.length > 0 ? (
          <div className="min-w-0 flex-1 whitespace-pre-wrap break-words text-xs text-muted-foreground">
            {trimmedPrompt}
          </div>
        ) : null}

        {image ? (
          <ImageActions
            image={image}
            className={cn(
              "group relative inline-block max-w-full shrink-0 overflow-hidden rounded-md border border-border/70 bg-muted/30",
              // `shrink-0` lets a wide image claim the whole row and squeeze
              // the prompt to one character per line, so cap its share.
              trimmedPrompt.length > 0 && "@[28rem]/genimg:max-w-1/2"
            )}
          >
            <button
              type="button"
              onClick={() => setPreviewOpen(true)}
              className="block cursor-pointer transition-opacity hover:opacity-80"
            >
              <Image
                src={`data:${image.mime_type};base64,${image.data}`}
                alt={image.name}
                width={256}
                height={256}
                unoptimized
                className="h-auto max-h-64 w-auto max-w-full object-contain"
              />
            </button>
            <button
              type="button"
              onClick={(e) => {
                e.stopPropagation()
                void download(image)
              }}
              className="absolute right-1 top-1 rounded-4xl bg-background/80 p-1 text-foreground/80 opacity-0 shadow-sm transition-opacity hover:bg-background hover:text-foreground group-hover:opacity-100 focus-visible:opacity-100"
              aria-label={t("downloadImage")}
              title={t("downloadImage")}
            >
              <Download className="h-3.5 w-3.5" />
            </button>
          </ImageActions>
        ) : isUnavailable ? (
          <div
            className="flex h-32 w-64 max-w-full shrink-0 items-center justify-center gap-1.5 rounded-md border border-dashed border-border/70 bg-muted/30 px-3 text-xs text-muted-foreground"
            role="img"
            aria-label={unavailableName ?? heading}
          >
            <ImageOff className="h-5 w-5 shrink-0 opacity-70" aria-hidden />
            {unavailableName ? (
              <span className="min-w-0 truncate">{unavailableName}</span>
            ) : null}
          </div>
        ) : isFailed ? (
          <div
            className="flex h-64 w-64 max-w-full shrink-0 items-center justify-center rounded-md border border-dashed border-destructive/40 bg-destructive/5 text-xs text-destructive"
            role="status"
            aria-live="polite"
          >
            <div className="flex flex-col items-center gap-1.5">
              <AlertCircle className="h-6 w-6 opacity-80" />
              <span>{t("imageGenerationFailed")}</span>
            </div>
          </div>
        ) : (
          <div
            className="flex h-64 w-64 max-w-full shrink-0 animate-pulse items-center justify-center rounded-md border border-dashed border-border/70 bg-muted/40 text-xs text-muted-foreground"
            role="status"
            aria-live="polite"
          >
            <div className="flex flex-col items-center gap-1.5">
              <ImagePlus className="h-6 w-6 opacity-60" />
              <span>
                {fileLoading
                  ? (given?.name ?? heading)
                  : t("imageGenerationPending")}
              </span>
            </div>
          </div>
        )}
      </div>

      {trimmedOutput.length > 0 ? (
        <pre
          tabIndex={0}
          className="mt-3 max-h-48 overflow-auto rounded-md border border-border/70 bg-muted/30 p-2 font-mono text-xs whitespace-pre-wrap break-words text-muted-foreground"
        >
          {trimmedOutput}
        </pre>
      ) : null}

      <ImagePreviewDialog
        src={image ? `data:${image.mime_type};base64,${image.data}` : ""}
        alt={image?.name ?? ""}
        open={previewOpen && image !== null}
        onOpenChange={(open) => setPreviewOpen(open)}
        onDownload={image ? () => void download(image) : undefined}
        downloadLabel={t("downloadImage")}
        onCopy={image && canCopy ? () => void copy(image) : undefined}
        copyLabel={t("copyImage")}
        renderImage={
          image
            ? (preview) => <ImageActions image={image}>{preview}</ImageActions>
            : undefined
        }
      />
    </div>
  )
})
