import { fireEvent, render } from "@testing-library/react"
import { afterEach, beforeEach, describe, expect, it, vi } from "vitest"

const mocks = vi.hoisted(() => ({
  openFilePreview: vi.fn(),
  openUrl: vi.fn(),
  toastError: vi.fn(),
  isDesktop: vi.fn(() => false),
  getActiveRemoteConnectionId: vi.fn(() => null),
}))

vi.mock("next-intl", () => ({
  useTranslations: () => (key: string) => key,
}))

vi.mock("sonner", () => ({
  toast: { error: mocks.toastError },
}))

vi.mock("@/lib/platform", () => ({
  openUrl: mocks.openUrl,
}))

vi.mock("@/lib/transport", () => ({
  isDesktop: mocks.isDesktop,
  getActiveRemoteConnectionId: mocks.getActiveRemoteConnectionId,
  isRemoteDesktopMode: () =>
    mocks.isDesktop() && mocks.getActiveRemoteConnectionId() !== null,
}))

vi.mock("@/contexts/active-folder-context", () => ({
  useActiveFolder: () => ({ activeFolder: { path: "/repo" } }),
}))

vi.mock("@/contexts/workspace-context", () => ({
  useOptionalWorkspaceActions: () => null,
  useWorkspaceActions: () => ({ openFilePreview: mocks.openFilePreview }),
}))

import { MessageResponse } from "./message"
import { ReasoningMarkdown } from "./reasoning"
import { extractInlineCodeHttpUrl } from "./remark-inline-code-http-links"

describe("extractInlineCodeHttpUrl", () => {
  it.each([
    [
      "http://mp.weixin.qq.com/s?__biz=Mzg3ODk3MTk0Nw==&tempkey=abc&chksm=123#rd",
      "http://mp.weixin.qq.com/s?__biz=Mzg3ODk3MTk0Nw==&tempkey=abc&chksm=123#rd",
    ],
    [
      "https://img.huacai.one/huacai-blog/2026/12/10/1e93bcd53049.webp",
      "https://img.huacai.one/huacai-blog/2026/12/10/1e93bcd53049.webp",
    ],
    ["  https://example.com/docs  ", "https://example.com/docs"],
    ["http://localhost:3080/chat", "http://localhost:3080/chat"],
    ["http://127.0.0.1:8080/api?a=1&b=2", "http://127.0.0.1:8080/api?a=1&b=2"],
    ["http://internal-api:8080/health", "http://internal-api:8080/health"],
  ])("extracts concrete HTTP(S) URL: %s", (input, expected) => {
    expect(extractInlineCodeHttpUrl(input)).toBe(expected)
  })

  it.each([
    "curl https://example.com",
    "https://a.com https://b.com",
    "https://img.huacai.one/...",
    "https://example.com/.../file",
    "https://example.com/…",
    "https://example.com/<id>",
    "https://example.com/{id}",
    "https://example.com/*",
    "https://*.example.com",
    "https://example.com/assets/*.js",
    "https://example.com/users/*/avatar",
    "http://[::1]:3000/status",
    "https://host",
    "file:///tmp/a.png",
    "socks5h://127.0.0.1:1080",
    "javascript:alert(1)",
    "codeg://session/1",
    "mailto:hi@example.com",
    "m-IjLD8v4Gtf4pn8dI_wRcgQ8NmVfp3fxXqC1MIxLbpC5lGgf2bQLbePPpyPcVdC",
  ])("leaves non-clickable inline code untouched: %s", (input) => {
    expect(extractInlineCodeHttpUrl(input)).toBeNull()
  })
})

describe("MessageResponse — inline-code HTTP(S) links (real Streamdown)", () => {
  beforeEach(() => {
    mocks.openUrl.mockReset()
    mocks.openFilePreview.mockReset()
    mocks.toastError.mockReset()
    mocks.isDesktop.mockReturnValue(false)
    mocks.getActiveRemoteConnectionId.mockReturnValue(null)
    vi.spyOn(window, "open").mockReturnValue(null)
  })

  afterEach(() => {
    vi.restoreAllMocks()
  })

  it("renders inline-code http/https URLs as clickable web hyperlinks and opens on click / Cmd-click / Ctrl-click", () => {
    const wechatUrl =
      "http://mp.weixin.qq.com/s?__biz=Mzg3ODk3MTk0Nw==&tempkey=MTQwNF9&chksm=4f0adb48#rd"
    const r2Url =
      "https://img.huacai.one/huacai-blog/2026/12/10/1e93bcd53049.webp"

    const { container } = render(
      <MessageResponse>
        {`上传到了 R2（\`${r2Url}\`）\n\n- **最新临时预览链接**：\`${wechatUrl}\`\n- **新草稿 ID**：\`m-IjLD8v4Gtf\``}
      </MessageResponse>
    )

    const links = Array.from(
      container.querySelectorAll<HTMLButtonElement>(
        'button[data-streamdown="link"][data-resource-kind="web"]'
      )
    )
    expect(links).toHaveLength(2)
    expect(links[0]).toHaveTextContent(r2Url)
    expect(links[1]).toHaveTextContent(wechatUrl)
    expect(links[1].className).toContain("cursor-pointer")

    // Draft ID stays inline code.
    const codes = Array.from(container.querySelectorAll("code"))
    expect(codes).toHaveLength(1)
    expect(codes[0]).toHaveTextContent("m-IjLD8v4Gtf")

    // Plain click opens in a new tab.
    fireEvent.click(links[1])
    expect(window.open).toHaveBeenLastCalledWith(
      wechatUrl,
      "_blank",
      "noreferrer"
    )

    // Cmd+click (macOS) opens in a new tab.
    fireEvent.click(links[1], { metaKey: true })
    expect(window.open).toHaveBeenLastCalledWith(
      wechatUrl,
      "_blank",
      "noreferrer"
    )

    // Ctrl+click (Windows/Linux) opens in a new tab.
    fireEvent.click(links[0], { ctrlKey: true })
    expect(window.open).toHaveBeenLastCalledWith(r2Url, "_blank", "noreferrer")

    // Middle-click opens in a new tab.
    fireEvent(
      links[0],
      new MouseEvent("auxclick", { bubbles: true, cancelable: true, button: 1 })
    )
    expect(window.open).toHaveBeenCalledTimes(4)
  })

  it("does not double-wrap inline code already inside a markdown link", () => {
    const { container } = render(
      <MessageResponse>
        {"[`https://display.example.com`](https://target.example.com)"}
      </MessageResponse>
    )

    const links = container.querySelectorAll('button[data-streamdown="link"]')
    expect(links).toHaveLength(1)
    expect(links[0]).toHaveAttribute("title", "https://target.example.com/")
    expect(links[0].querySelector("code")).toHaveTextContent(
      "https://display.example.com"
    )
  })

  it("leaves fenced code blocks containing URLs untouched", () => {
    const { container } = render(
      <MessageResponse>
        {"```text\nhttps://example.com/in-fence\n```"}
      </MessageResponse>
    )

    expect(container.querySelector('button[data-streamdown="link"]')).toBeNull()
  })

  it("keeps a backtick-delimited URL whole across CJK punctuation", () => {
    const wiki = "https://zh.wikipedia.org/wiki/北京（城市）"
    const tail = "https://a.com/x）。y"
    const { container } = render(
      <MessageResponse>{`见 \`${wiki}\` 和 \`${tail}\``}</MessageResponse>
    )

    const links = Array.from(
      container.querySelectorAll<HTMLButtonElement>(
        'button[data-streamdown="link"][data-resource-kind="web"]'
      )
    )
    expect(links.map((link) => link.textContent)).toEqual([wiki, tail])
    expect(links[0]).toHaveAttribute("title", new URL(wiki).href)
    expect(links[1]).toHaveAttribute("title", new URL(tail).href)
  })

  it("keeps a bare CJK-tailed autolink trimmed as before", () => {
    const { container } = render(
      <MessageResponse>
        {"见 https://github.com/o/hap_api)。 和 `https://a.com/x`"}
      </MessageResponse>
    )

    const links = Array.from(
      container.querySelectorAll<HTMLButtonElement>(
        'button[data-streamdown="link"][data-resource-kind="web"]'
      )
    )
    expect(links.map((link) => link.textContent)).toEqual([
      "https://github.com/o/hap_api",
      "https://a.com/x",
    ])
  })

  it("opens an upper-case scheme instead of blocking it", () => {
    const { container } = render(
      <MessageResponse>{"`HTTPS://Example.com/docs`"}</MessageResponse>
    )

    const link = container.querySelector<HTMLButtonElement>(
      'button[data-streamdown="link"][data-resource-kind="web"]'
    )
    expect(link).not.toBeNull()
    expect(link).toHaveTextContent("HTTPS://Example.com/docs")
    expect(link).toHaveAttribute("title", "https://example.com/docs")
    expect(container.textContent).not.toContain("[blocked]")
  })

  it("keeps the middle-button press from starting autoscroll", () => {
    const { container } = render(
      <MessageResponse>{"`https://example.com/a`"}</MessageResponse>
    )
    const link = container.querySelector<HTMLButtonElement>(
      'button[data-streamdown="link"]'
    )!
    expect(fireEvent.mouseDown(link, { button: 1 })).toBe(false)
    expect(fireEvent.mouseDown(link, { button: 0 })).toBe(true)
  })

  it("also promotes inline-code HTTP(S) links inside ReasoningMarkdown", () => {
    const { container } = render(
      <ReasoningMarkdown isStreaming={false}>
        {"checked `https://example.com/trace`"}
      </ReasoningMarkdown>
    )

    const link = container.querySelector<HTMLButtonElement>(
      'button[data-streamdown="link"][data-resource-kind="web"]'
    )
    expect(link).not.toBeNull()
    expect(link).toHaveTextContent("https://example.com/trace")
  })
})
