"use client"

/**
 * Files dragged from the system over an iframe panel (`frame/fileDrag`, API
 * 1.8). On the desktop Tauri takes those drags, so the iframe gets no DOM
 * drag events for them: this turns the window's events into the frame's own.
 *
 * Shown only while the frame asks for them (`frame/watchFileDrag`), and
 * renders nothing. The frame gets a drag only where it is what the user would
 * hit, and the files' paths only when they are dropped on it. In a window of
 * a remote workspace the files are uploaded first, and the paths are the
 * backend's.
 */

import { useEffect, useRef, type RefObject } from "react"
import { useTranslations } from "next-intl"

import { pointWithinElement } from "@/components/chat/composer/attachment-files"
import type { FrameBridge } from "@/components/extensions/frame/bridge"
import {
  listenOsDrag,
  osDragClientPoint,
  osDragFilePaths,
  type OsDragPosition,
} from "@/lib/os-drag"
import { uploadLocalPathsToRemote } from "@/lib/remote-path-upload"
import { getActiveRemoteConnectionId } from "@/lib/transport"

/** One time a frame asked for file drags. */
export interface FrameFileDragWatch {
  bridge: FrameBridge
  /** Aborted once the frame no longer wants them (or is gone): what comes
   *  later, such as an upload begun before, is not for it, even when it has
   *  asked again since. */
  signal: AbortSignal
}

/** `position` in the iframe's CSS pixels, or `null` when it is not what the
 *  user would hit there. */
function framePoint(
  position: OsDragPosition,
  iframe: HTMLIFrameElement | null
): OsDragPosition | null {
  if (!iframe || !pointWithinElement(position, iframe)) return null
  const point = osDragClientPoint(position)
  const rect = iframe.getBoundingClientRect()
  return {
    x: Math.max(0, Math.floor(point.x - rect.left - iframe.clientLeft)),
    y: Math.max(0, Math.floor(point.y - rect.top - iframe.clientTop)),
  }
}

export function FrameFileDrag({
  iframeRef,
  watch,
}: {
  iframeRef: RefObject<HTMLIFrameElement | null>
  watch: FrameFileDragWatch
}) {
  const t = useTranslations("Folder.chat.messageInput")
  const tRef = useRef(t)
  useEffect(() => {
    tRef.current = t
  })

  useEffect(() => {
    const { bridge, signal } = watch
    // Whether the drag in the window carries files: only `enter` and `drop`
    // say so, and a drag of the page's own (a tab, a file tree row) has none.
    let files = false
    // Where the frame last heard the files are; `null` while it has none.
    let last: OsDragPosition | null = null

    const leave = () => {
      if (!last) return
      last = null
      bridge.sendFileDrag({ kind: "leave" })
    }
    const hover = (position: OsDragPosition) => {
      const point = files ? framePoint(position, iframeRef.current) : null
      if (!point) {
        leave()
        return
      }
      // The system repeats itself while the pointer rests.
      if (last && last.x === point.x && last.y === point.y) return
      const kind = last ? "over" : "enter"
      last = point
      bridge.sendFileDrag({ kind, ...point })
    }
    const drop = (position: OsDragPosition, paths: string[]) => {
      files = false
      const point =
        paths.length > 0 ? framePoint(position, iframeRef.current) : null
      if (!point) {
        leave()
        return
      }
      if (getActiveRemoteConnectionId() === null) {
        last = null
        bridge.sendFileDrag({ kind: "drop", ...point, paths })
        return
      }
      leave()
      if (!bridge.stillCurrent()) return
      const uploaded: string[] = []
      void uploadLocalPathsToRemote(paths, {
        sessionId: null,
        logLabel: "ExtensionFrame",
        t: tRef.current,
        onUploaded: ({ index, result }) => {
          uploaded[index] = result.path
        },
      }).then(() => {
        // In the order they were dropped, without those that failed.
        const there = uploaded.filter(Boolean)
        if (!signal.aborted && there.length > 0) {
          bridge.sendFileDrag({ kind: "drop", ...point, paths: there })
        }
      })
    }

    return listenOsDrag((event) => {
      if (signal.aborted) return
      switch (event.type) {
        case "enter":
          files = osDragFilePaths(event.paths).length > 0
          hover(event.position)
          return
        case "over":
          hover(event.position)
          return
        case "drop":
          drop(event.position, osDragFilePaths(event.paths))
          return
        case "leave":
          files = false
          leave()
      }
    }, "ExtensionFrame.fileDrag")
  }, [iframeRef, watch])

  return null
}
