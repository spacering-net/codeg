import { render, screen, waitFor } from "@testing-library/react"
import { NextIntlClientProvider } from "next-intl"
import { beforeEach, describe, expect, it, vi } from "vitest"

const mocks = vi.hoisted(() => ({ read: vi.fn(), readFile: vi.fn() }))
vi.mock("@/lib/api", async (importOriginal) => ({
  ...(await importOriginal<typeof import("@/lib/api")>()),
  readWorkspaceFileBase64: mocks.read,
  readFileBase64: mocks.readFile,
}))

import { GeneratedImagesBlock } from "./generated-images-block"
import { MarkdownImageProvider } from "@/components/ai-elements/markdown-local-image"
import enMessages from "@/i18n/messages/en.json"
import type { UserImageDisplay } from "@/lib/adapters/ai-elements-adapter"

const image: UserImageDisplay = {
  name: "page-capture.png",
  data: "QUJD",
  mime_type: "image/png",
  uri: null,
}

function renderCard(props: Partial<{ label: string | null }> = {}) {
  return render(
    <NextIntlClientProvider locale="en" messages={enMessages}>
      <GeneratedImagesBlock revisedPrompt={null} image={image} {...props} />
    </NextIntlClientProvider>
  )
}

describe("GeneratedImagesBlock heading", () => {
  it("keeps the translated generation copy when no label is passed", () => {
    // codex image generation is the one caller that leaves `label` unset.
    renderCard()
    expect(screen.getByText("Image generation")).toBeInTheDocument()
  })

  it("falls back to the generation copy for a blank label", () => {
    renderCard({ label: "   " })
    expect(screen.getByText("Image generation")).toBeInTheDocument()
  })

  it("shows the tool/page name when one is passed", () => {
    renderCard({ label: "Page Capture" })
    expect(screen.getByText("Page Capture")).toBeInTheDocument()
    expect(screen.queryByText("Image generation")).not.toBeInTheDocument()
  })

  it("bounds a long heading to one line and keeps the full text reachable", () => {
    // The heading is agent-authored now, so it can be arbitrarily long.
    const long = "Read file '/Users/x/very/long/path/to/a-page-capture.png'"
    renderCard({ label: long })
    const heading = screen.getByText(long)
    expect(heading.className).toContain("truncate")
    expect(heading).toHaveAttribute("title", long)
  })
})

describe("GeneratedImagesBlock text", () => {
  function renderWith(
    props: Partial<{ revisedPrompt: string; outputText: string }>
  ) {
    return render(
      <NextIntlClientProvider locale="en" messages={enMessages}>
        <GeneratedImagesBlock
          revisedPrompt={null}
          image={image}
          label="Figma"
          {...props}
        />
      </NextIntlClientProvider>
    )
  }

  it("keeps tool output out of the image's row and caps its height", () => {
    renderWith({ outputText: "const imgBanner = 1" })
    const output = screen.getByText("const imgBanner = 1")
    const row = screen.getByRole("img").closest(".flex.flex-col")
    expect(row).not.toContainElement(output)
    expect(output.className).toContain("max-h-48")
  })

  it("caps the image's share of the row when a prompt sits beside it", () => {
    renderWith({ revisedPrompt: "a ginger kitten" })
    const box = screen.getByRole("img").closest(".group")
    expect(box?.className).toContain("max-w-1/2")
  })

  it("lets the image use the full row when there is no prompt", () => {
    renderWith({ outputText: "const imgBanner = 1" })
    const box = screen.getByRole("img").closest(".group")
    expect(box?.className).not.toContain("max-w-1/2")
  })
})

describe("GeneratedImagesBlock — a picture saved to a file", () => {
  const LIST = enMessages.Folder.chat.messageList
  const saved: UserImageDisplay = {
    name: "shot.png",
    data: "",
    mime_type: "image/png",
    uri: "file:///repo/out/shot.png",
  }

  beforeEach(() => {
    mocks.read.mockReset().mockResolvedValue(null)
    mocks.readFile.mockReset().mockResolvedValue("QUJD")
  })

  function renderSaved(
    props: Partial<{ image: UserImageDisplay | null; status: "completed" }>
  ) {
    return render(
      <NextIntlClientProvider locale="en" messages={enMessages}>
        <MarkdownImageProvider rootPath="/repo">
          <GeneratedImagesBlock revisedPrompt={null} image={saved} {...props} />
        </MarkdownImageProvider>
      </NextIntlClientProvider>
    )
  }

  it("reads the bytes from the file its uri names", async () => {
    // Inside the transcript's folder: the workspace reader, by root and path.
    mocks.read.mockResolvedValue("QUJD")
    renderSaved({ status: "completed" })
    await waitFor(() =>
      expect(screen.getByAltText("shot.png")).toBeInTheDocument()
    )
    expect(mocks.read.mock.calls[0]?.slice(0, 2)).toEqual([
      "/repo",
      "out/shot.png",
    ])
    expect(mocks.readFile).not.toHaveBeenCalled()
  })

  it("reads a file outside the transcript's folder by its full path", async () => {
    renderSaved({
      image: { ...saved, uri: "file:///tmp/shots/shot.png" },
      status: "completed",
    })
    await waitFor(() =>
      expect(screen.getByAltText("shot.png")).toBeInTheDocument()
    )
    expect(mocks.readFile.mock.calls[0]?.[0]).toBe("/tmp/shots/shot.png")
    expect(mocks.read).not.toHaveBeenCalled()
  })

  it("says the file can't be shown, not that the call failed", async () => {
    mocks.readFile.mockResolvedValue(null)
    renderSaved({ status: "completed" })
    await waitFor(() =>
      expect(screen.getByRole("img", { name: "shot.png" })).toBeInTheDocument()
    )
    expect(
      screen.queryByText(LIST.imageGenerationFailed)
    ).not.toBeInTheDocument()
  })

  it("never reads a completed call without a picture as failed", () => {
    renderSaved({ image: null, status: "completed" })
    expect(
      screen.queryByText(LIST.imageGenerationFailed)
    ).not.toBeInTheDocument()
    expect(
      screen.queryByText(LIST.imageGenerationPending)
    ).not.toBeInTheDocument()
  })
})
