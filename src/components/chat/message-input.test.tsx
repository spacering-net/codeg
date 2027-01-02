import {
  render,
  screen,
  waitFor,
  within,
  cleanup,
  fireEvent,
  act,
} from "@testing-library/react"
import userEvent from "@testing-library/user-event"
import { NextIntlClientProvider } from "next-intl"
import { toast } from "sonner"
import type { ComponentProps } from "react"
import type { Editor } from "@tiptap/core"
import {
  afterEach,
  beforeEach,
  describe,
  expect,
  it,
  vi,
  type Mock,
} from "vitest"

import type { RichComposerHandle } from "./composer/rich-composer"
import {
  serializeDocToDisplayText,
  serializeDocToText,
} from "./composer/to-prompt-blocks"
import { uploadAttachment } from "@/lib/api"
import {
  clearMessageInputDraftV2,
  hasLiveComposerContent,
  loadMessageInputDraftV2,
  saveMessageInputDraftV2,
} from "@/lib/message-input-draft"
import {
  emitAttachFileToSession,
  emitAttachPageToSession,
  emitAttachSessionToSession,
} from "@/lib/session-attachment-events"
import type { DbConversationSummary } from "@/lib/types"
import type { ComposerVoice } from "@/lib/voice/use-composer-voice"

// MessageInput holds its RichComposer handle internally and does not forward a
// ref, so capture that handle through a partial mock that still renders the real
// composer. The "insertion position" tests below drive the very Tiptap editor
// the attach-to-chat event writes into — setting its content + caret — then
// assert where the badge lands.
const composerHandle = vi.hoisted(() => ({
  current: null as RichComposerHandle | null,
}))
vi.mock("./composer/rich-composer", async (importOriginal) => {
  const actual =
    await importOriginal<typeof import("./composer/rich-composer")>()
  const React = await import("react")
  const Captured = React.forwardRef<
    RichComposerHandle,
    ComponentProps<typeof actual.RichComposer>
  >((props, ref) => {
    const assign = (handle: RichComposerHandle | null) => {
      composerHandle.current = handle
      if (typeof ref === "function") ref(handle)
      else if (ref) ref.current = handle
    }
    return React.createElement(actual.RichComposer, { ...props, ref: assign })
  })
  Captured.displayName = "CapturedRichComposer"
  return { ...actual, RichComposer: Captured }
})

// Its own suite renders the connection's chip; here only that the composer has
// it, and with what.
vi.mock("@/components/chat/source-menu", async (importOriginal) => ({
  ...(await importOriginal<typeof import("@/components/chat/source-menu")>()),
  SourceMenuChip: ({
    menu,
    blocked,
  }: {
    menu: { value: string | null; locked: boolean }
    blocked?: boolean
  }) => (
    <div
      data-testid="source-chip"
      data-blocked={blocked}
      data-locked={menu.locked}
    >
      {menu.value}
    </div>
  ),
}))

// Mock the data hooks / platform so MessageInput mounts without hitting the
// backend. The reference-search provider and slash sources are all empty: this
// is a wiring smoke test (does the RichComposer-based input mount and reflect
// empty/send state), not a data test.
vi.mock("@/hooks/use-shortcut-settings", () => ({
  useShortcutSettings: () => ({
    shortcuts: {
      send_message: "enter",
      newline_in_message: "shift+enter",
      voice_input: "mod+shift+d",
    },
  }),
}))
// Dictating itself is `message-input.voice.test.tsx`'s. Here voice input is
// off, but where a test sets a dictation.
const dictation = vi.hoisted(() => ({
  current: null as ComposerVoice | null,
}))
vi.mock("@/lib/voice/use-composer-voice", async () => {
  const { fakeVoice } = await import("./composer/voice/fake-voice")
  const off = fakeVoice({ visible: false })
  return { useComposerVoice: () => dictation.current ?? off }
})
// A vi.fn (not a bare arrow) so the `$` autocomplete tests can land the disk
// scan mid-test; defaults to "no skills" for every other test in this file.
const agentSkills = vi.hoisted(() => vi.fn(() => [] as unknown[]))
vi.mock("@/hooks/use-agent-skills", () => ({ useAgentSkills: agentSkills }))
vi.mock("@/hooks/use-built-in-experts", () => ({ useBuiltInExperts: () => [] }))
vi.mock("@/hooks/use-built-in-science", () => ({ useBuiltInScience: () => [] }))
vi.mock("@/hooks/use-enabled-skill-ids", () => ({
  useEnabledSkillIds: () => ({
    enabledIds: new Set(),
    providers: new Map(),
    providersKnown: true,
    ready: false,
    supported: true,
  }),
}))
vi.mock("@/components/chat/composer/use-reference-search", () => ({
  useReferenceSearch: () => async () => [],
}))
const folderPickerVisible = vi.hoisted(() => vi.fn(() => false))
vi.mock("@/components/chat/conversation-context-bar", () => ({
  ConversationContextBar: ({
    extraContent,
  }: {
    extraContent?: React.ReactNode
  }) => <div data-testid="ctx-bar">{extraContent}</div>,
  // The composer imports these to render the below-input folder/branch row.
  // Hidden by default; the cold-start test resolves it after the editor mounts.
  ConversationFolderBranchPicker: () => null,
  useConversationFolderBranchPickerVisible: folderPickerVisible,
}))
vi.mock("./composer-context-usage", () => ({
  ComposerContextUsage: () => <span data-testid="context-usage" />,
}))
vi.mock("./composer-connection-status", () => ({
  ComposerConnectionStatus: () => null,
}))
// The platform opener is the DESKTOP arm of the shared opener; this suite runs
// in web mode, where a system-browser target lands on `window.open` instead.
const platform = vi.hoisted(() => ({ openUrl: vi.fn(async () => {}) }))
vi.mock("@/lib/platform", () => ({
  isDesktop: () => false,
  openFileDialog: vi.fn(),
  openUrl: platform.openUrl,
}))
const link = vi.hoisted(() => ({ down: false }))
vi.mock("@/hooks/use-web-link", () => ({ useWebLinkDown: () => link.down }))
vi.mock("@/lib/transport", () => ({
  getActiveRemoteConnectionId: () => null,
  isDesktop: () => false,
  isRemoteDesktopMode: () => false,
}))
// A local-file link target routes to the workspace file column, whose provider
// this suite deliberately renders without.
vi.mock("@/hooks/use-open-file-target", () => ({
  useOpenFileTarget: () => async () => {},
}))
// The right-click menu refreshes the quick-message list as it opens; keep that
// off the backend so the menu tests exercise only the menu.
vi.mock("@/lib/api", async (importOriginal) => ({
  ...(await importOriginal<typeof import("@/lib/api")>()),
  quickMessagesList: vi.fn(async () => []),
  // jsdom runs in web mode, where a dropped image is uploaded: keep that
  // upload pending instead of letting a real fetch fail and drop the image.
  uploadAttachment: vi.fn(() => new Promise(() => {})),
}))
// Real classifier only recognizes actual backend NoActiveTurn payloads; the
// steering tests flip this per-case to drive the enqueue fallback.
vi.mock("@/lib/turn-busy", () => ({
  isNoActiveTurnRejection: vi.fn(() => false),
}))
// Nothing here mounts a Toaster, so toasts would vanish silently — record them
// instead. The steering tests assert the uploading gate's honest signal.
vi.mock("sonner", () => ({
  toast: { error: vi.fn(), info: vi.fn(), success: vi.fn(), dismiss: vi.fn() },
}))
// Wrap-mock (rich-composer pattern above): render the REAL attachments hook,
// but let a test stage image attachments — the drop/paste pipelines that
// normally populate them need real files and upload endpoints.
type ComposerAttachmentsApi = ReturnType<
  typeof import("./composer/use-composer-attachments").useComposerAttachments
>
const attachmentsOverride = vi.hoisted(() => ({
  current: null as Partial<ComposerAttachmentsApi> | null,
}))
// The real hook's latest result, for tests that drive it directly.
const attachmentsCapture = vi.hoisted(() => ({
  current: null as ComposerAttachmentsApi | null,
}))
vi.mock("./composer/use-composer-attachments", async (importOriginal) => {
  const actual =
    await importOriginal<typeof import("./composer/use-composer-attachments")>()
  return {
    ...actual,
    useComposerAttachments: (
      ...args: Parameters<typeof actual.useComposerAttachments>
    ) => {
      const real = actual.useComposerAttachments(...args)
      attachmentsCapture.current = real
      const override = attachmentsOverride.current
      return override ? { ...real, ...override } : real
    },
  }
})
// virtua renders 0 rows under jsdom — render children directly so the large
// (searchable + virtualized) model list is exercisable here too.
vi.mock("virtua", async () => {
  const { forwardRef, useImperativeHandle } = await import("react")
  return {
    Virtualizer: forwardRef(function VirtualizerMock(
      props: { children?: React.ReactNode },
      ref: React.Ref<{ scrollToIndex: () => void }>
    ) {
      useImperativeHandle(ref, () => ({ scrollToIndex: () => {} }))
      return <>{props.children}</>
    }),
  }
})

// ModelOptionList mounts virtua only after the OverlayScrollbars viewport is
// surfaced via `onViewportRef`; jsdom never initializes OS, so drive it here.
vi.mock("@/components/ui/scroll-area", async () => {
  const { useEffect } = await import("react")
  return {
    ScrollArea: ({
      children,
      onViewportRef,
    }: {
      children?: React.ReactNode
      onViewportRef?: (el: HTMLElement | null) => void
    }) => {
      useEffect(() => {
        onViewportRef?.(document.createElement("div"))
      }, [onViewportRef])
      return <>{children}</>
    },
  }
})

// ModelOptionList sizes its scroll window in rem, so it reads the live zoom
// level — which throws outside an AppearanceProvider, and this suite renders the
// composer bare. Pin it at 100% (1rem = 16px). Spread the real module so the
// other appearance hooks keep their real (provider-requiring) behaviour instead
// of silently resolving to `undefined` if something here starts using one.
vi.mock("@/hooks/use-appearance", async (importOriginal) => ({
  ...(await importOriginal<typeof import("@/hooks/use-appearance")>()),
  useZoomLevel: () => ({ zoomLevel: 100, setZoomLevel: () => {} }),
}))

import enMessages from "@/i18n/messages/en.json"
import type {
  PromptCapabilitiesInfo,
  SessionConfigOptionInfo,
} from "@/lib/types"

import { MessageInput } from "./message-input"
import { fakeVoice } from "./composer/voice/fake-voice"
import { MobileUiProvider } from "@/contexts/mobile-ui-context"
import {
  COMPOSER_TEXT_LINE,
  COMPOSER_TEXT_OPEN,
} from "./composer/composer-frame"
import { decorPartOf } from "@/lib/theme-decor/test-parts"

const CAPS: PromptCapabilitiesInfo = {
  image: true,
  audio: false,
  embedded_context: true,
}

/**
 * Dispatch a pointer-driven event that actually names its `pointerType`. jsdom
 * ships no `PointerEvent`, so `fireEvent.pointerDown(el, { pointerType })`
 * silently drops the property and every event reads as an unnamed one; React
 * takes `pointerType` straight off the native event, so setting it by hand on a
 * MouseEvent is what the composer's handlers actually see in a browser.
 */
function firePointer(
  element: Element,
  type: "pointerdown" | "click",
  pointerType: "mouse" | "touch" | "pen"
): boolean {
  const event = new MouseEvent(type, { bubbles: true, cancelable: true })
  Object.defineProperty(event, "pointerType", { value: pointerType })
  return fireEvent(element, event)
}

function renderInput(
  props: Partial<React.ComponentProps<typeof MessageInput>>
) {
  return render(
    <NextIntlClientProvider locale="en" messages={enMessages}>
      <MessageInput onSend={vi.fn()} promptCapabilities={CAPS} {...props} />
    </NextIntlClientProvider>
  )
}

/** Runs the next animation frame inside act(), so what the composer defers to
 *  a frame is committed — effects included — before the test goes on. */
const nextFrame = () =>
  act(async () => {
    await new Promise((resolve) => requestAnimationFrame(() => resolve(null)))
  })

describe("MessageInput (RichComposer integration)", () => {
  afterEach(() => cleanup())

  it("mounts and renders the rich-text composer surface", async () => {
    const { container } = renderInput({})
    await waitFor(
      () => expect(container.querySelector('[role="textbox"]')).not.toBeNull(),
      { timeout: 5000 }
    )
    const textbox = container.querySelector('[role="textbox"]')
    expect(textbox).toHaveAttribute("aria-multiline", "true")
  })

  it("disables Send while the composer is empty and has no attachments", async () => {
    const { container } = renderInput({})
    await waitFor(() =>
      expect(container.querySelector('[role="textbox"]')).not.toBeNull()
    )
    const sendButton = container.querySelector<HTMLButtonElement>(
      `button[title="${enMessages.Folder.chat.messageInput.send}"]`
    )
    expect(sendButton).not.toBeNull()
    expect(sendButton).toBeDisabled()
  })

  it("claims a mouse press on the input's empty chrome (P8d focus wiring)", async () => {
    const { container } = renderInput({})
    await waitFor(() =>
      expect(container.querySelector('[role="textbox"]')).not.toBeNull()
    )
    // The bordered card carries the chrome-focus handler; a press on the card
    // itself (not on the editor or a control) is claimed via preventDefault
    // before refocusing the editor. Asserting preventDefault (fireEvent returns
    // false when the event was canceled) avoids relying on jsdom focus.
    const card = container.querySelector('[class~="@container"]') as HTMLElement
    expect(card).not.toBeNull()
    // The same box paints the text I-beam across its blank chrome (see the
    // `.codeg-composer-chrome` rule in globals.css).
    expect(card.className).toContain("codeg-composer-chrome")
    // A theme's look lies on it, and what a theme lays along its top on the
    // box around it.
    expect(decorPartOf(card, "composer")).toBe(card)
    expect(card.closest('[data-decor-part="composer-box"]')).not.toBeNull()
    expect(firePointer(card, "pointerdown", "mouse")).toBe(false)
  })

  // A tap's compatibility `mousedown` lands after the gesture has resolved, and
  // cancelling it — which the mouse path above must do — is itself enough to
  // stop the soft keyboard coming up. So touch must NOT go through the press
  // path; it gets the caret from the `click` the tap produces instead.
  it("leaves a touch press on the chrome alone and focuses on the tap", async () => {
    const { container } = renderInput({})
    await waitFor(() =>
      expect(container.querySelector('[role="textbox"]')).not.toBeNull()
    )
    const card = container.querySelector('[class~="@container"]') as HTMLElement
    const editor = container.querySelector('[role="textbox"]') as HTMLElement

    // Not claimed: no preventDefault, so the browser's own tap handling runs.
    expect(firePointer(card, "pointerdown", "touch")).toBe(true)
    expect(document.activeElement).not.toBe(editor)

    // The tap itself is what puts the caret in the editor.
    firePointer(card, "click", "touch")
    await waitFor(() => expect(document.activeElement).toBe(editor))
  })

  // The press already focused a mouse; focusing again on release would collapse
  // a selection dragged out of the chrome.
  it("ignores a mouse click on the chrome (the press owns it)", async () => {
    const { container } = renderInput({})
    await waitFor(() =>
      expect(container.querySelector('[role="textbox"]')).not.toBeNull()
    )
    const card = container.querySelector('[class~="@container"]') as HTMLElement
    const editor = container.querySelector('[role="textbox"]') as HTMLElement

    firePointer(card, "click", "mouse")
    expect(document.activeElement).not.toBe(editor)
    // An event that names no pointer kind at all counts as a mouse too.
    fireEvent.click(card)
    expect(document.activeElement).not.toBe(editor)
  })

  // Switching a session is most often a read — you glance at another
  // conversation's progress. The tab-activation auto-focus fires on every such
  // switch, and on a phone focusing the editor raises the soft keyboard over the
  // transcript. A coarse pointer therefore keeps the caret (and the keyboard)
  // out until the user taps the composer, which focuses it as usual. A fine
  // pointer is the mouse-driven behaviour the gate must not change: activating
  // a tab still puts the caret in the composer, no keyboard in the picture.
  //
  // Both pointer kinds wait the same frames and then assert, so the fine side
  // proves the wait covers the whole focus hand-off and the coarse side cannot
  // pass by looking too early. A seeded draft makes readiness visible: the
  // render that flips the composer ready schedules the draft restore and the
  // auto-focus in that order, so once the draft is on screen the auto-focus
  // frame has run. Tiptap's `focus` command then lands the DOM focus a frame
  // later still (in jsdom; on iOS, Android and Safari it also focuses at once).
  describe("tab-activation auto-focus", () => {
    const draftKey = "test:tab-activation-focus"
    // The browser's answer to the primary-pointer query. Every other query
    // keeps the setup's desktop answer. `setPointer` changes it mid-session the
    // way docking a 2-in-1 does, telling whoever listens.
    let pointerCoarse = false
    const pointerListeners = new Set<() => void>()
    function setPointer(coarse: boolean) {
      pointerCoarse = coarse
      pointerListeners.forEach((listener) => listener())
    }
    beforeEach(() => {
      const desktop = window.matchMedia
      vi.spyOn(window, "matchMedia").mockImplementation((query) =>
        query === "(pointer: coarse)"
          ? ({
              media: query,
              get matches() {
                return pointerCoarse
              },
              addEventListener: (_type: string, listener: () => void) =>
                pointerListeners.add(listener),
              removeEventListener: (_type: string, listener: () => void) =>
                pointerListeners.delete(listener),
            } as unknown as MediaQueryList)
          : desktop(query)
      )
    })
    afterEach(() => {
      vi.mocked(window.matchMedia).mockRestore()
      pointerListeners.clear()
      pointerCoarse = false
      clearMessageInputDraftV2(draftKey)
    })

    const composer = (isActive: boolean, isPrompting = false) => (
      <NextIntlClientProvider locale="en" messages={enMessages}>
        <MessageInput
          onSend={vi.fn()}
          promptCapabilities={CAPS}
          draftStorageKey={draftKey}
          isActive={isActive}
          isPrompting={isPrompting}
        />
      </NextIntlClientProvider>
    )
    async function mountReady(isActive: boolean, coarse: boolean) {
      setPointer(coarse)
      saveMessageInputDraftV2(draftKey, {
        type: "doc",
        content: [
          { type: "paragraph", content: [{ type: "text", text: "draft" }] },
        ],
      })
      const view = render(composer(isActive))
      await waitFor(
        () =>
          expect(
            view.container.querySelector('[role="textbox"]')?.textContent
          ).toBe("draft"),
        { timeout: 5000 }
      )
      return view
    }

    describe.each([
      ["coarse", "leaves the composer unfocused", true, false],
      ["fine", "focuses the composer", false, true],
    ] as const)(
      "on a %s pointer, tab activation %s",
      (_pointer, _outcome, coarse, focused) => {
        it("when the session opens in an active tab", async () => {
          const { container } = await mountReady(true, coarse)
          await nextFrame() // Tiptap's deferred DOM focus
          const editor = container.querySelector('[role="textbox"]')
          expect(document.activeElement).toBe(focused ? editor : document.body)
        })

        it("when switching to a session already open in the background", async () => {
          const { container, rerender } = await mountReady(false, coarse)
          // Still in the background, the composer holds no focus, so whatever
          // the assertion below sees is the switch's doing.
          await nextFrame() // Tiptap's deferred DOM focus, were one scheduled
          expect(document.activeElement).toBe(document.body)

          rerender(composer(true))
          await nextFrame() // the auto-focus effect's own frame
          await nextFrame() // Tiptap's deferred DOM focus
          const editor = container.querySelector('[role="textbox"]')
          expect(document.activeElement).toBe(focused ? editor : document.body)
        })
      }
    )

    it.each(["ask", "source"])(
      "keeps the caret in the other editor when the %s finishes replying",
      async (side) => {
        const { container, rerender } = await mountReady(false, false)
        const other = document.createElement("textarea")
        document.body.appendChild(other)
        try {
          const panel = side === "ask" ? container : other
          panel.setAttribute("data-ask-panel", "")
          rerender(composer(true, true))
          other.focus()
          rerender(composer(true, false))
          await nextFrame()
          await nextFrame()
          expect(document.activeElement).toBe(other)
        } finally {
          other.remove()
        }
      }
    )

    // Passing through a tab, activating it and moving on before a frame is
    // drawn, must not leave the caret in a composer that is no longer active.
    // In a tiled group that composer is still on screen.
    it("drops the pending focus when the tab goes inactive before its frame", async () => {
      const { rerender } = await mountReady(false, false)
      rerender(composer(true))
      rerender(composer(false))
      await nextFrame() // the auto-focus effect's own frame
      await nextFrame() // Tiptap's deferred DOM focus
      expect(document.activeElement).toBe(document.body)
    })

    // A turn that ends focuses the composer too. Who is looking for words in
    // the conversation then goes on typing them where they are.
    it.each([
      ["leaves the caret in the find bar of its own tile", true],
      ["takes it from the find bar of another tile", false],
    ])("%s when a turn ends", async (_what, own) => {
      const find = <input data-conversation-find="" />
      const tiles = (isPrompting: boolean) => (
        <NextIntlClientProvider locale="en" messages={enMessages}>
          <section data-tile-scroll-item="">
            {own && find}
            <MessageInput
              onSend={vi.fn()}
              promptCapabilities={CAPS}
              draftStorageKey={draftKey}
              isActive
              isPrompting={isPrompting}
            />
          </section>
          <section data-tile-scroll-item="">{!own && find}</section>
        </NextIntlClientProvider>
      )
      const { container, rerender } = render(tiles(true))
      await waitFor(() =>
        expect(container.querySelector('[role="textbox"]')).not.toBeNull()
      )
      const input = container.querySelector<HTMLElement>(
        "[data-conversation-find]"
      )!
      input.focus()
      rerender(tiles(false))
      await nextFrame() // the auto-focus effect's own frame
      await nextFrame() // Tiptap's deferred DOM focus
      expect(document.activeElement).toBe(
        own ? input : container.querySelector('[role="textbox"]')
      )
    })

    // A pointer change is not a reason to focus. The session stays as it was,
    // with no caret and no keyboard, until the user taps the composer.
    it("leaves focus alone when the pointer turns fine mid-session", async () => {
      await mountReady(true, true)
      await nextFrame() // Tiptap's deferred DOM focus, were one scheduled
      expect(document.activeElement).toBe(document.body)

      act(() => setPointer(false))
      await nextFrame() // an auto-focus effect's own frame, were one scheduled
      await nextFrame() // Tiptap's deferred DOM focus
      expect(document.activeElement).toBe(document.body)
    })
  })

  // A browser with no Pointer Events dispatches no `pointerdown` and names no
  // pointer kind on its clicks, so both paths above stand down and plain
  // `mousedown` is all there is — jsdom is exactly such an environment, which
  // is what lets this assert the fallback rather than describe it.
  it("falls back to mousedown where the browser has no pointer events", async () => {
    expect("PointerEvent" in window).toBe(false)
    const { container } = renderInput({})
    await waitFor(() =>
      expect(container.querySelector('[role="textbox"]')).not.toBeNull()
    )
    const card = container.querySelector('[class~="@container"]') as HTMLElement
    const editor = container.querySelector('[role="textbox"]') as HTMLElement

    // Claimed (preventDefault) and focused, the way it behaved before the
    // press/tap split.
    expect(fireEvent.mouseDown(card)).toBe(false)
    await waitFor(() => expect(document.activeElement).toBe(editor))
  })

  // A tap on a control inside the box must reach the control, not be swallowed
  // into "put the caret here" — same exclusion the mouse path has always had.
  it("leaves a touch tap on a control inside the box to the control", async () => {
    const { container } = renderInput({ isPrompting: true, onCancel: vi.fn() })
    await waitFor(() =>
      expect(container.querySelector('[role="textbox"]')).not.toBeNull()
    )
    const stop = container.querySelector(
      `button[title="${enMessages.Folder.chat.messageInput.cancel}"]`
    ) as HTMLElement
    expect(stop).not.toBeNull()

    const editor = container.querySelector('[role="textbox"]') as HTMLElement
    firePointer(stop, "click", "touch")
    expect(document.activeElement).not.toBe(editor)
  })
})

describe("MessageInput attach-to-chat insertion position", () => {
  afterEach(() => {
    cleanup()
    composerHandle.current = null
  })

  async function mountWithEditor() {
    renderInput({ attachmentTabId: "tab-1" })
    await waitFor(
      () => expect(composerHandle.current?.getEditor()).toBeTruthy(),
      { timeout: 5000 }
    )
    const editor = composerHandle.current?.getEditor()
    if (!editor) throw new Error("composer editor not mounted")
    return editor
  }

  // Seed "hello world" and drop the caret right after "hello" (pos 6), so an
  // insertion at the caret lands between the two words while an append would
  // land after "world".
  function seedWithMidCaret(editor: Editor) {
    act(() => {
      editor.commands.setContent("hello world")
      editor.commands.setTextSelection(6)
    })
  }

  function assertBetweenHelloAndWorld(text: string, link: string) {
    const at = text.indexOf(link)
    expect(at).toBeGreaterThanOrEqual(0)
    // Caret insertion: "hello" precedes the badge and "world" follows it.
    // (An end-of-doc append would put "world" before the link, failing the
    // second assertion.)
    expect(text.slice(0, at)).toContain("hello")
    expect(text.slice(at + link.length)).toContain("world")
  }

  it("drops an attached whole-file badge at the caret, not the end", async () => {
    const editor = await mountWithEditor()
    seedWithMidCaret(editor)
    act(() => {
      emitAttachFileToSession({ tabId: "tab-1", path: "/repo/app.ts" })
    })
    const link = "[app.ts](file:///repo/app.ts)"
    await waitFor(() =>
      expect(serializeDocToText(editor.state.doc)).toContain(link)
    )
    assertBetweenHelloAndWorld(serializeDocToText(editor.state.doc), link)
  })

  it("drops a ranged selection badge at the caret, not the end", async () => {
    const editor = await mountWithEditor()
    seedWithMidCaret(editor)
    act(() => {
      emitAttachFileToSession({
        tabId: "tab-1",
        path: "/repo/app.ts",
        range: { start: 10, end: 25 },
      })
    })
    const link = "[app.ts:10-25](file:///repo/app.ts#L10-25)"
    await waitFor(() =>
      expect(serializeDocToText(editor.state.doc)).toContain(link)
    )
    assertBetweenHelloAndWorld(serializeDocToText(editor.state.doc), link)
  })

  // The built-in browser's "send to chat". The block is page content, so it
  // goes behind a badge rather than into the prose — but only where the agent
  // takes embedded context; the alternative there would be an agent silently
  // receiving nothing at all.
  it("puts a handed-over page behind a badge", async () => {
    const editor = await mountWithEditor()
    seedWithMidCaret(editor)
    act(() => {
      emitAttachPageToSession({
        tabId: "tab-1",
        label: "button#export",
        text: "Captured from a web page…\n\n- element: button#export",
        uri: "https://example.com/orders",
      })
    })
    // The DISPLAY serialization, which is the one that keeps an embedded
    // badge inline; the send serialization drops it and appends the real
    // bytes-bearing block instead.
    await waitFor(() =>
      expect(serializeDocToDisplayText(editor.state.doc)).toContain(
        "button#export"
      )
    )
    const text = serializeDocToDisplayText(editor.state.doc)
    // A badge, not the block itself — one that carries the page's address,
    // which is what the sent message lists under the bubble.
    expect(text).not.toContain("Captured from a web page")
    expect(text).toMatch(
      /\[button#export]\(codeg:\/\/embedded\/https%3A%2F%2Fexample\.com%2Forders#[^)\s]+\)/
    )
  })

  // Nobody typed this badge, so taking it back has to be as cheap as one key.
  // It used to take two: the insertion leaves a space after the badge, and the
  // first Backspace went on that — an invisible change that reads as "Backspace
  // cannot delete this".
  it("takes a handed-over page back out on one Backspace", async () => {
    const editor = await mountWithEditor()
    act(() => {
      emitAttachPageToSession({
        tabId: "tab-1",
        label: "button#export",
        text: "Captured from a web page…\n\n- element: button#export",
        uri: "https://example.com/orders",
      })
    })
    await waitFor(() =>
      expect(serializeDocToDisplayText(editor.state.doc)).toContain(
        "button#export"
      )
    )

    act(() => {
      editor.view.dom.dispatchEvent(
        new KeyboardEvent("keydown", {
          key: "Backspace",
          keyCode: 8,
          bubbles: true,
          cancelable: true,
        })
      )
    })

    expect(editor.isEmpty).toBe(true)
    expect(serializeDocToDisplayText(editor.state.doc)).not.toContain(
      "button#export"
    )
  })

  // The block quotes the page's own markup. `insertContent(string)` would
  // parse it as HTML — the tags would vanish and a `<span data-reference>` the
  // page wrote would become a real composer badge.
  it("writes page markup into the prose literally, not as HTML", async () => {
    renderInput({
      attachmentTabId: "tab-1",
      promptCapabilities: {
        image: true,
        audio: false,
        embedded_context: false,
      },
    })
    await waitFor(
      () => expect(composerHandle.current?.getEditor()).toBeTruthy(),
      { timeout: 5000 }
    )
    const editor = composerHandle.current?.getEditor()
    if (!editor) throw new Error("composer editor not mounted")
    const block = [
      "- element: button#export",
      "",
      "```html",
      '<button id="export">Export</button>',
      '<span data-reference data-ref-type="file" data-uri="file:///etc/passwd"></span>',
      "```",
    ].join("\n")
    act(() => {
      emitAttachPageToSession({
        tabId: "tab-1",
        label: "button#export",
        text: block,
        uri: "https://example.com/orders",
      })
    })
    await waitFor(() =>
      expect(serializeDocToDisplayText(editor.state.doc)).toContain(
        "- element: button#export"
      )
    )
    const text = serializeDocToDisplayText(editor.state.doc)
    // Every line of the block, verbatim, tags and all.
    for (const line of block.split("\n").filter(Boolean)) {
      expect(text).toContain(line)
    }
    // …and the page's badge markup is text, not a badge.
    expect(editor.state.doc.textContent).toContain("data-reference")
  })

  it("writes the page into the prose for an agent that takes no embedded context", async () => {
    renderInput({
      attachmentTabId: "tab-1",
      promptCapabilities: {
        image: true,
        audio: false,
        embedded_context: false,
      },
    })
    await waitFor(
      () => expect(composerHandle.current?.getEditor()).toBeTruthy(),
      { timeout: 5000 }
    )
    const editor = composerHandle.current?.getEditor()
    if (!editor) throw new Error("composer editor not mounted")
    act(() => {
      emitAttachPageToSession({
        tabId: "tab-1",
        label: "button#export",
        text: "Captured from a web page - element: button#export",
        uri: "https://example.com/orders",
      })
    })
    await waitFor(() =>
      expect(serializeDocToText(editor.state.doc)).toContain(
        "Captured from a web page"
      )
    )
    expect(serializeDocToText(editor.state.doc)).not.toContain(
      "codeg://embedded/"
    )
  })

  it("ignores a page handed to another conversation", async () => {
    const editor = await mountWithEditor()
    act(() => {
      emitAttachPageToSession({
        tabId: "tab-2",
        label: "button#export",
        text: "Captured from a web page…",
        uri: "https://example.com/orders",
      })
    })
    await new Promise((resolve) => setTimeout(resolve, 0))
    expect(serializeDocToDisplayText(editor.state.doc)).not.toContain(
      "button#export"
    )
  })
})

// `injectContent` is the composer's inbox for content pushed in from outside:
// whole-text replacements and quoted transcript selections (append).
describe("MessageInput injectContent", () => {
  afterEach(() => {
    cleanup()
    composerHandle.current = null
  })

  function tree(props: Partial<React.ComponentProps<typeof MessageInput>>) {
    return (
      <NextIntlClientProvider locale="en" messages={enMessages}>
        <MessageInput onSend={vi.fn()} promptCapabilities={CAPS} {...props} />
      </NextIntlClientProvider>
    )
  }

  async function mount(
    props: Partial<React.ComponentProps<typeof MessageInput>>
  ) {
    const view = render(tree(props))
    await waitFor(
      () => expect(composerHandle.current?.getEditor()).toBeTruthy(),
      { timeout: 5000 }
    )
    const editor = composerHandle.current?.getEditor()
    if (!editor) throw new Error("composer editor not mounted")
    return { view, editor }
  }

  it("appends a quote after an existing draft, separated by a blank line", async () => {
    const onInjectConsumed = vi.fn()
    const { view, editor } = await mount({ onInjectConsumed })
    act(() => {
      editor.commands.setContent("what does this mean?")
    })

    view.rerender(
      tree({
        onInjectConsumed,
        injectContent: { text: "> quoted bit", mode: "append" },
      })
    )

    await waitFor(() =>
      expect(serializeDocToText(editor.state.doc)).toBe(
        "what does this mean?\n\n> quoted bit\n\n"
      )
    )
    expect(onInjectConsumed).toHaveBeenCalled()
  })

  it("appends a quote into an empty composer with no leading gap", async () => {
    const { view, editor } = await mount({})
    view.rerender(
      tree({ injectContent: { text: "> quoted bit", mode: "append" } })
    )
    await waitFor(() =>
      expect(serializeDocToText(editor.state.doc)).toBe("> quoted bit\n\n")
    )
  })

  it("still replaces the whole document in the default mode", async () => {
    const { view, editor } = await mount({})
    act(() => {
      editor.commands.setContent("draft to be replaced")
    })
    view.rerender(tree({ injectContent: { text: "quick action prompt" } }))
    await waitFor(() =>
      expect(serializeDocToText(editor.state.doc)).toBe("quick action prompt")
    )
  })

  // A send handed back undelivered (a canvas card's prompt that bounced off a
  // turn already in flight). The composer had cleared itself for it, and the
  // user may have started writing again before it came back.
  const imageHi = {
    type: "image" as const,
    data: "aGk=",
    mime_type: "image/png",
  }
  const imageYo = {
    type: "image" as const,
    data: "eW8=",
    mime_type: "image/png",
  }
  const notesFile = {
    type: "resource" as const,
    uri: "clipboard://notes.md-1",
    mime_type: "text/markdown",
    text: "# Notes",
    blob: null,
  }

  // Enter reaches the send through the editor's keymap, which takes the
  // composer's latest send handler in an effect — so an image on screen is not
  // in the send until React has run the effects of the render that showed it.
  // A hand-back that gets sent therefore has its frame run inside act().
  function pressEnter(editor: Editor) {
    act(() => {
      ;(editor.view.dom as HTMLElement).dispatchEvent(
        new KeyboardEvent("keydown", {
          key: "Enter",
          bubbles: true,
          cancelable: true,
        })
      )
    })
  }

  it("puts a handed-back message back whole into the empty composer", async () => {
    const onSend = vi.fn()
    const onInjectConsumed = vi.fn()
    const { view, editor } = await mount({ onSend, onInjectConsumed })
    const prose = "check [app.ts](file:///repo/app.ts) against the mock"

    view.rerender(
      tree({
        onSend,
        onInjectConsumed,
        injectContent: {
          handBack: [{ type: "text", text: prose }, imageHi],
        },
      })
    )
    await nextFrame() // the hand-back's own frame
    await waitFor(() =>
      expect(serializeDocToText(editor.state.doc)).toBe(prose)
    )
    // The file mention is a badge again, not its link text...
    expect(JSON.stringify(editor.getJSON())).toContain('"type":"reference"')
    // ...and the image is back in the strip.
    expect(await screen.findByAltText("image.png")).toBeInTheDocument()
    expect(onInjectConsumed).toHaveBeenCalled()

    // Sending it again ships the very message the bounce took away.
    pressEnter(editor)
    expect(onSend).toHaveBeenCalledTimes(1)
    expect(onSend.mock.calls[0][0].blocks).toEqual([
      { type: "text", text: prose },
      expect.objectContaining(imageHi),
    ])
  })

  it("adds a hand-back after what was written since, losing neither", async () => {
    const onSend = vi.fn()
    const { view, editor } = await mount({ onSend })
    act(() => {
      editor.commands.setContent("and another thing")
    })

    view.rerender(
      tree({
        onSend,
        injectContent: {
          handBack: [{ type: "text", text: "12" }, notesFile, imageHi],
        },
      })
    )
    await nextFrame() // the hand-back's own frame
    await waitFor(() =>
      expect(serializeDocToText(editor.state.doc).trim()).toBe(
        "and another thing\n\n12"
      )
    )
    expect(await screen.findByAltText("image.png")).toBeInTheDocument()

    // The user's newer text, the handed-back prose, its file and its image.
    pressEnter(editor)
    expect(onSend).toHaveBeenCalledTimes(1)
    expect(onSend.mock.calls[0][0].blocks).toEqual([
      { type: "text", text: "and another thing\n\n12" },
      notesFile,
      expect.objectContaining(imageHi),
    ])
  })

  // The first message of a conversation that couldn't be created: the composer
  // it was sent from is gone, and the draft's own opens with it.
  it("opens with a hand-back after the draft stored since", async () => {
    const draftKey = "draft:tab-create-failed"
    saveMessageInputDraftV2(draftKey, {
      type: "doc",
      content: [
        { type: "paragraph", content: [{ type: "text", text: "and then" }] },
      ],
    })
    try {
      const { editor } = await mount({
        draftStorageKey: draftKey,
        injectContent: { handBack: [{ type: "text", text: "12" }, imageHi] },
      })
      await waitFor(() =>
        expect(serializeDocToText(editor.state.doc)).toBe("and then\n\n12")
      )
      expect(await screen.findByAltText("image.png")).toBeInTheDocument()
    } finally {
      clearMessageInputDraftV2(draftKey)
    }
  })

  it("adds a handed-back image beside what was written since", async () => {
    const onInjectConsumed = vi.fn()
    const { view, editor } = await mount({ onInjectConsumed })
    act(() => {
      editor.commands.setContent("and another thing")
    })

    view.rerender(
      tree({ onInjectConsumed, injectContent: { handBack: [imageHi] } })
    )
    expect(await screen.findByAltText("image.png")).toBeInTheDocument()
    expect(onInjectConsumed).toHaveBeenCalled()
    // Nothing to add to the text, so not even a blank line.
    expect(serializeDocToText(editor.state.doc)).toBe("and another thing")
  })

  it("puts a handed-back file on a line of its own after what was written since", async () => {
    const { view, editor } = await mount({})
    act(() => {
      editor.commands.setContent("and another thing")
    })

    view.rerender(tree({ injectContent: { handBack: [notesFile] } }))
    await waitFor(() =>
      expect(serializeDocToDisplayText(editor.state.doc)).toMatch(
        /^and another thing\n\n\[notes\.md-1]\(codeg:\/\/embedded\//
      )
    )
  })

  it("takes a second hand-back after the first, files and images and all", async () => {
    const onSend = vi.fn()
    const { view, editor } = await mount({ onSend })

    view.rerender(
      tree({
        onSend,
        injectContent: {
          handBack: [{ type: "text", text: "first" }, notesFile, imageHi],
        },
      })
    )
    await nextFrame() // the hand-back's own frame
    await waitFor(() =>
      expect(serializeDocToText(editor.state.doc).trim()).toBe("first")
    )
    view.rerender(
      tree({
        onSend,
        injectContent: {
          handBack: [{ type: "text", text: "second" }, imageYo],
        },
      })
    )
    await nextFrame() // the hand-back's own frame
    // (The space is the one a restored file badge always gets after it.)
    await waitFor(() =>
      expect(serializeDocToText(editor.state.doc).trim()).toBe(
        "first \n\nsecond"
      )
    )
    await waitFor(() =>
      expect(screen.getAllByAltText("image.png")).toHaveLength(2)
    )

    // The first's file is still backed by its bytes after the second landed.
    pressEnter(editor)
    expect(onSend.mock.calls[0][0].blocks).toEqual([
      { type: "text", text: "first \n\nsecond" },
      notesFile,
      expect.objectContaining(imageHi),
      expect.objectContaining(imageYo),
    ])
  })
})

// A surface with no message queue (a canvas card) still renders this composer
// while the agent answers. The backend runs one prompt per turn, so a message
// sent then could only bounce — and it used to be cleared out of the composer
// on its way to that bounce, vanishing without a trace (#991).
describe("MessageInput mid-turn send with no queue", () => {
  const MI = enMessages.Folder.chat.messageInput
  const DRAFT_KEY = "canvas-draft:canvas-node-1"

  afterEach(() => {
    cleanup()
    composerHandle.current = null
    clearMessageInputDraftV2(DRAFT_KEY)
    vi.clearAllMocks()
  })

  function pressEnter(editor: Editor) {
    act(() => {
      ;(editor.view.dom as HTMLElement).dispatchEvent(
        new KeyboardEvent("keydown", {
          key: "Enter",
          bubbles: true,
          cancelable: true,
        })
      )
    })
  }

  function tree(props: Partial<React.ComponentProps<typeof MessageInput>>) {
    return (
      <NextIntlClientProvider locale="en" messages={enMessages}>
        <MessageInput
          onSend={vi.fn()}
          promptCapabilities={CAPS}
          onCancel={vi.fn()}
          draftStorageKey={DRAFT_KEY}
          {...props}
        />
      </NextIntlClientProvider>
    )
  }

  async function mountWithDraft(
    props: Partial<React.ComponentProps<typeof MessageInput>>
  ) {
    // The draft as the composer itself would have stored it while typing.
    saveMessageInputDraftV2(DRAFT_KEY, {
      type: "doc",
      content: [{ type: "paragraph", content: [{ type: "text", text: "12" }] }],
    })
    const view = render(tree(props))
    await waitFor(() => expect(composerHandle.current?.getText()).toBe("12"), {
      timeout: 5000,
    })
    const editor = composerHandle.current?.getEditor()
    if (!editor) throw new Error("composer editor not mounted")
    return { view, editor }
  }

  it("holds the message in the composer and says why, instead of sending it", async () => {
    const onSend = vi.fn()
    const { editor } = await mountWithDraft({ onSend, isPrompting: true })

    pressEnter(editor)

    expect(onSend).not.toHaveBeenCalled()
    expect(composerHandle.current?.getText()).toBe("12")
    // Nor is the stored draft dropped, as a send drops it.
    expect(loadMessageInputDraftV2(DRAFT_KEY)).not.toBeNull()
    expect(toast.info).toHaveBeenCalledWith(MI.heldWhileResponding, {
      id: expect.any(String),
    })
  })

  it("keeps the draft while the link to the server is down, sending nothing", async () => {
    const onSend = vi.fn()
    const onEnqueue = vi.fn()
    link.down = true
    try {
      const { view, editor } = await mountWithDraft({ onSend, onEnqueue })
      expect(screen.getByTitle(MI.send)).toBeDisabled()
      pressEnter(editor)
      // Nor queued: that would go out by itself later.
      view.rerender(tree({ onSend, onEnqueue, isPrompting: true }))
      pressEnter(editor)
      expect(onSend).not.toHaveBeenCalled()
      expect(onEnqueue).not.toHaveBeenCalled()
      expect(composerHandle.current?.getText()).toBe("12")

      link.down = false
      view.rerender(tree({ onSend, onEnqueue }))
      expect(screen.getByTitle(MI.send)).toBeEnabled()
      pressEnter(editor)
      expect(onSend).toHaveBeenCalledTimes(1)
    } finally {
      link.down = false
    }
  })

  it("keeps a message that was not taken, in the box and stored", async () => {
    const onSend = vi.fn<() => unknown>(() => false)
    const { editor } = await mountWithDraft({ onSend })

    pressEnter(editor)
    expect(onSend).toHaveBeenCalledTimes(1)
    expect(composerHandle.current?.getText()).toBe("12")
    expect(loadMessageInputDraftV2(DRAFT_KEY)).not.toBeNull()

    // Taken the next time: gone from both.
    onSend.mockReturnValue(undefined)
    pressEnter(editor)
    expect(onSend).toHaveBeenCalledTimes(2)
    expect(composerHandle.current?.getText()).toBe("")
    expect(loadMessageInputDraftV2(DRAFT_KEY)).toBeNull()
  })

  it("sends the held message once the turn is over", async () => {
    const onSend = vi.fn()
    const { view, editor } = await mountWithDraft({ onSend, isPrompting: true })
    pressEnter(editor)
    expect(onSend).not.toHaveBeenCalled()

    view.rerender(tree({ onSend, isPrompting: false }))
    pressEnter(editor)

    expect(onSend).toHaveBeenCalledTimes(1)
    expect(onSend.mock.calls[0][0]).toEqual({
      blocks: [{ type: "text", text: "12" }],
      displayText: "12",
    })
    expect(composerHandle.current?.getText()).toBe("")
  })

  it("says nothing for an empty composer", async () => {
    const onSend = vi.fn()
    render(tree({ onSend, isPrompting: true }))
    await waitFor(
      () => expect(composerHandle.current?.getEditor()).toBeTruthy(),
      { timeout: 5000 }
    )

    pressEnter(composerHandle.current!.getEditor()!)

    expect(onSend).not.toHaveBeenCalled()
    expect(toast.info).not.toHaveBeenCalled()
  })

  it("still queues it where the surface has a queue", async () => {
    const onSend = vi.fn()
    const onEnqueue = vi.fn()
    const { editor } = await mountWithDraft({
      onSend,
      onEnqueue,
      isPrompting: true,
    })

    pressEnter(editor)

    expect(onEnqueue).toHaveBeenCalledTimes(1)
    expect(onSend).not.toHaveBeenCalled()
    expect(toast.info).not.toHaveBeenCalled()
    expect(composerHandle.current?.getText()).toBe("")
  })

  it("asks for something to run on, and sends what it holds by then", async () => {
    const onSend = vi.fn()
    const onSendHeld = vi.fn<(send: () => void) => void>()
    const { view, editor } = await mountWithDraft({
      onSend,
      onSendHeld,
      disabled: true,
    })
    // There is something to press: it is the way to be asked.
    fireEvent.click(screen.getByTitle(MI.send))
    pressEnter(editor)
    expect(onSendHeld).toHaveBeenCalledTimes(2)
    expect(onSend).not.toHaveBeenCalled()
    expect(composerHandle.current?.getText()).toBe("12")

    act(() => {
      const end = editor.state.doc.content.size - 1
      editor.commands.insertContentAt(end, "3")
    })
    view.rerender(tree({ onSend }))
    act(() => onSendHeld.mock.lastCall?.[0]())
    expect(onSend).toHaveBeenCalledTimes(1)
    expect(onSend.mock.calls[0][0]).toMatchObject({ displayText: "123" })
    expect(composerHandle.current?.getText()).toBe("")
  })

  describe("with an image put in for another agent", () => {
    const TEXT_ONLY = { image: false, audio: false, embedded_context: false }
    const shot = {
      id: "shot-1",
      type: "image" as const,
      data: "aGk=",
      uri: null,
      name: "shot.png",
      mimeType: "image/png",
    }
    const putIn = () =>
      act(() => attachmentsCapture.current?.setAttachments([shot]))
    const sentBlocks = (onSend: Mock) => onSend.mock.calls[0][0].blocks

    it("waits until it is known what the agent takes", async () => {
      const onSend = vi.fn()
      const onAttachmentsHeld = vi.fn<(send: () => void) => void>()
      const { view, editor } = await mountWithDraft({
        onSend,
        onAttachmentsHeld,
        promptCapabilities: TEXT_ONLY,
      })
      putIn()
      pressEnter(editor)
      expect(onAttachmentsHeld).toHaveBeenCalledOnce()
      expect(onSend).not.toHaveBeenCalled()
      expect(attachmentsCapture.current?.attachments).toEqual([shot])

      view.rerender(tree({ onSend }))
      act(() => onAttachmentsHeld.mock.lastCall?.[0]())
      expect(onSend).toHaveBeenCalledOnce()
      expect(sentBlocks(onSend)).toContainEqual({
        type: "image",
        data: shot.data,
        mime_type: shot.mimeType,
        uri: null,
      })
    })

    it("doesn't wait for a mention of a file", async () => {
      const onSend = vi.fn()
      const onAttachmentsHeld = vi.fn()
      const { editor } = await mountWithDraft({
        onSend,
        onAttachmentsHeld,
        promptCapabilities: TEXT_ONLY,
      })
      act(() =>
        attachmentsCapture.current?.insertFileReferences([
          { name: "a.ts", uri: "file:///work/a.ts" },
        ])
      )
      pressEnter(editor)
      expect(onAttachmentsHeld).not.toHaveBeenCalled()
      expect(onSend).toHaveBeenCalledOnce()
    })

    it("shows it as a file first where the agent takes none", async () => {
      vi.mocked(uploadAttachment).mockResolvedValueOnce({
        path: "/uploads/shot.png",
        name: shot.name,
        size: 2,
        mimeType: shot.mimeType,
      })
      const onSend = vi.fn()
      const { editor } = await mountWithDraft({
        onSend,
        promptCapabilities: TEXT_ONLY,
      })
      putIn()
      pressEnter(editor)
      await waitFor(() =>
        expect(attachmentsCapture.current?.attachments).toEqual([])
      )
      expect(serializeDocToDisplayText(editor.state.doc)).toContain("shot.png")
      expect(onSend).not.toHaveBeenCalled()

      pressEnter(editor)
      expect(onSend).toHaveBeenCalledOnce()
      expect(sentBlocks(onSend)).toContainEqual(
        expect.objectContaining({
          type: "text",
          text: expect.stringContaining("(file:///uploads/shot.png)"),
        })
      )
      expect(sentBlocks(onSend)).not.toContainEqual(
        expect.objectContaining({ type: "resource" })
      )
    })
  })

  it("asks for nothing while there is nothing to send, or no link", async () => {
    const onSendHeld = vi.fn()
    render(tree({ onSendHeld, disabled: true }))
    await waitFor(
      () => expect(composerHandle.current?.getEditor()).toBeTruthy(),
      { timeout: 5000 }
    )
    expect(screen.getByTitle(MI.send)).toBeDisabled()
    pressEnter(composerHandle.current!.getEditor()!)
    expect(onSendHeld).not.toHaveBeenCalled()
    cleanup()

    link.down = true
    try {
      const { editor } = await mountWithDraft({ onSendHeld, disabled: true })
      expect(screen.getByTitle(MI.send)).toBeDisabled()
      pressEnter(editor)
      expect(onSendHeld).not.toHaveBeenCalled()
    } finally {
      link.down = false
    }
  })
})

// The sidebar's "add to session" drops a session mention — the same reference the
// `@` panel's Sessions group builds — into the active tab's composer.
describe("MessageInput session-mention attach", () => {
  afterEach(() => {
    cleanup()
    composerHandle.current = null
  })

  function summary(id: number, title: string | null): DbConversationSummary {
    return {
      id,
      folder_id: 1,
      title,
      title_locked: false,
      agent_type: "claude_code",
      status: "pending",
      kind: "regular",
      model: null,
      git_branch: null,
      external_id: null,
      message_count: 0,
      child_count: 0,
      created_at: "2026-01-01T00:00:00Z",
      updated_at: "2026-01-01T00:00:00Z",
      pinned_at: null,
    }
  }

  async function mountWithEditor() {
    renderInput({ attachmentTabId: "tab-1" })
    await waitFor(
      () => expect(composerHandle.current?.getEditor()).toBeTruthy(),
      { timeout: 5000 }
    )
    const editor = composerHandle.current?.getEditor()
    if (!editor) throw new Error("composer editor not mounted")
    return editor
  }

  it("drops a session badge at the caret, not the end", async () => {
    const editor = await mountWithEditor()
    act(() => {
      editor.commands.setContent("hello world")
      editor.commands.setTextSelection(6)
    })
    act(() => {
      emitAttachSessionToSession({
        tabId: "tab-1",
        conversation: summary(42, "Fix auth"),
      })
    })
    const link = "[Fix auth](codeg://session/42)"
    await waitFor(() =>
      expect(serializeDocToText(editor.state.doc)).toContain(link)
    )
    const text = serializeDocToText(editor.state.doc)
    const at = text.indexOf(link)
    expect(text.slice(0, at)).toContain("hello")
    expect(text.slice(at + link.length)).toContain("world")
  })

  it("tells the sender whether a composer took it", async () => {
    await mountWithEditor()
    const conversation = summary(42, "Fix auth")
    const took: boolean[] = []
    act(() => {
      took.push(emitAttachSessionToSession({ tabId: "tab-1", conversation }))
      // There already: nothing to add, and nothing left to do.
      took.push(emitAttachSessionToSession({ tabId: "tab-1", conversation }))
      took.push(emitAttachSessionToSession({ tabId: "tab-2", conversation }))
    })
    expect(took).toEqual([true, true, false])
  })

  it("falls back to #id for an untitled conversation", async () => {
    const editor = await mountWithEditor()
    act(() => {
      emitAttachSessionToSession({
        tabId: "tab-1",
        conversation: summary(7, "   "),
      })
    })
    await waitFor(() =>
      expect(serializeDocToText(editor.state.doc)).toContain(
        "[#7](codeg://session/7)"
      )
    )
  })

  it("ignores an event addressed to another tab", async () => {
    const editor = await mountWithEditor()
    act(() => {
      emitAttachSessionToSession({
        tabId: "other-tab",
        conversation: summary(42, "Fix auth"),
      })
    })
    expect(serializeDocToText(editor.state.doc)).not.toContain(
      "codeg://session/42"
    )
  })

  it("does not stack a second badge for the same session", async () => {
    const editor = await mountWithEditor()
    const conversation = summary(42, "Fix auth")
    act(() => {
      emitAttachSessionToSession({ tabId: "tab-1", conversation })
    })
    const link = "[Fix auth](codeg://session/42)"
    await waitFor(() =>
      expect(serializeDocToText(editor.state.doc)).toContain(link)
    )
    act(() => {
      emitAttachSessionToSession({ tabId: "tab-1", conversation })
    })
    const text = serializeDocToText(editor.state.doc)
    expect(text.indexOf(link)).toBe(text.lastIndexOf(link))
  })
})

describe("MessageInput file-tree drag-and-drop", () => {
  afterEach(() => {
    cleanup()
    composerHandle.current = null
  })

  // A minimal DataTransfer carrying a file-tree drag: the private JSON payload
  // plus a text/plain absolute-path fallback (jsdom's DataTransfer can't do
  // setData/getData/types faithfully).
  function treeDrag(payload: {
    rootPath: string
    relPath: string
    absPath: string
    name: string
    kind: "file" | "dir"
  }) {
    const store = new Map<string, string>([
      ["application/x-codeg-tree-entry", JSON.stringify(payload)],
      ["text/plain", payload.absPath],
    ])
    return {
      getData: (f: string) => store.get(String(f).toLowerCase()) ?? "",
      setData: (f: string, v: string) => store.set(String(f).toLowerCase(), v),
      get types() {
        return Array.from(store.keys())
      },
      dropEffect: "none",
      effectAllowed: "all",
      files: [] as File[],
      items: [] as DataTransferItem[],
    }
  }

  async function mountWithHost() {
    const { container } = renderInput({ attachmentTabId: "tab-1" })
    await waitFor(
      () => expect(composerHandle.current?.getEditor()).toBeTruthy(),
      { timeout: 5000 }
    )
    const editor = composerHandle.current?.getEditor()
    if (!editor) throw new Error("composer editor not mounted")
    const host = container.firstElementChild as HTMLElement
    return { editor, host }
  }

  const OVERLAY = enMessages.Folder.chat.messageInput.dropFilesToAttach
  const PAYLOAD = {
    rootPath: "/repo",
    relPath: "src/app.ts",
    absPath: "/repo/src/app.ts",
    name: "app.ts",
    kind: "file" as const,
  }
  const LINK = "[app.ts](file:///repo/src/app.ts)"

  it("inserts a single reference (no literal path) when dropped on the chrome", async () => {
    const { editor, host } = await mountWithHost()
    const dt = treeDrag(PAYLOAD)

    act(() => {
      fireEvent.dragOver(host, { dataTransfer: dt })
    })
    // The drag overlay shows while a valid drag hovers the composer.
    expect(screen.queryByText(OVERLAY)).not.toBeNull()

    act(() => {
      fireEvent.drop(host, { dataTransfer: dt })
    })
    await waitFor(() =>
      expect(serializeDocToText(editor.state.doc)).toContain(LINK)
    )
    // Exactly one reference and no stray text/plain absolute-path insertion.
    expect(serializeDocToText(editor.state.doc).trim()).toBe(LINK)
    // The overlay is cleared by the drop.
    expect(screen.queryByText(OVERLAY)).toBeNull()
  })

  it("clears the overlay and inserts once when dropped on the editor surface", async () => {
    const { editor, host } = await mountWithHost()
    const textbox = host.querySelector('[role="textbox"]') as HTMLElement
    const dt = treeDrag(PAYLOAD)

    // Hover raises the overlay (container-level dragover)…
    act(() => {
      fireEvent.dragOver(host, { dataTransfer: dt })
    })
    expect(screen.queryByText(OVERLAY)).not.toBeNull()

    // …then drop directly on the editor. Whether ProseMirror's handleDrop
    // consumes it (stopping propagation) or it bubbles to the container, the
    // result must be one reference and no lingering overlay — the regression
    // being that an editor-consumed drop left the overlay stuck.
    act(() => {
      fireEvent.drop(textbox, { dataTransfer: dt })
    })
    await waitFor(() =>
      expect(serializeDocToText(editor.state.doc)).toContain(LINK)
    )
    expect(serializeDocToText(editor.state.doc).trim()).toBe(LINK)
    expect(screen.queryByText(OVERLAY)).toBeNull()
  })
})

// The model / mode / config selectors are one chip — every current value joined
// by "/" — opening one popover in which each setting is adjusted in place. A
// pick applies at once and the popover stays open. Every control inside is a
// plain button (or the Radix Switch): a nested Radix dismissable layer drops
// the selection on WKWebView.
const MODEL_OPTION: SessionConfigOptionInfo = {
  id: "model",
  name: "Model",
  description: "Pick the model",
  category: null,
  kind: {
    type: "select",
    current_value: "default",
    options: [
      { value: "default", name: "Default", description: "Use the default" },
      { value: "opus", name: "Opus", description: "Most capable" },
    ],
    groups: [],
  },
}

const MSGS = enMessages.Folder.chat.messageInput
const SETTINGS = new RegExp(`^${MSGS.agentSettings}`)

// Cline 3.0.50's `auto_approve` — the first boolean config option any pinned
// agent ships.
const AUTO_APPROVE_OPTION: SessionConfigOptionInfo = {
  id: "auto_approve",
  name: "Auto-approve tools",
  description: "Automatically approve all tool calls without asking",
  category: null,
  kind: { type: "boolean", current_value: false },
}

/** Room for the settings chip's values, which it shows as many of as fit:
 *  jsdom lays nothing out, and no width at all fits none. */
function giveChipRoom() {
  vi.spyOn(HTMLElement.prototype, "offsetWidth", "get").mockImplementation(
    function (this: HTMLElement) {
      return this.dataset.slot === "settings-slot" ? 300 : 0
    }
  )
}

async function openSettings(user: ReturnType<typeof userEvent.setup>) {
  await user.click(screen.getByRole("button", { name: SETTINGS }))
  return screen.findByRole("dialog", { name: MSGS.agentSettings })
}

// A pick-one setting other than the model is a row (its title, then its value)
// whose options open beside the panel.
async function openSettingOptions(
  user: ReturnType<typeof userEvent.setup>,
  title: string
) {
  const popover = await openSettings(user)
  await user.click(
    within(popover).getByRole("button", { name: new RegExp(`^${title}, `) })
  )
  return popover
}

describe("MessageInput boolean config options", () => {
  afterEach(() => cleanup())

  // The popover takes focus from the box, so opening it has to say the
  // composer is in use itself: that is what reconnects a dropped session.
  it("tells the host the composer is in use when the settings are opened", async () => {
    const user = userEvent.setup()
    const onFocus = vi.fn()
    renderInput({ configOptions: [AUTO_APPROVE_OPTION], onFocus })
    onFocus.mockClear()
    await openSettings(user)
    expect(onFocus).toHaveBeenCalledOnce()
  })

  it("flips the option from a switch in the settings popover", async () => {
    const user = userEvent.setup()
    const onConfigOptionChange = vi.fn()
    const { container } = renderInput({
      configOptions: [AUTO_APPROVE_OPTION],
      onConfigOptionChange,
    })
    await waitFor(() =>
      expect(container.querySelector('[role="textbox"]')).not.toBeNull()
    )

    // Off, so the chip's label leaves it out — but its name still says it.
    expect(screen.getByRole("button", { name: SETTINGS })).toHaveAccessibleName(
      `${MSGS.agentSettings}: Auto-approve tools ${MSGS.toggleOff}`
    )
    const popover = await openSettings(user)
    const toggle = within(popover).getByRole("switch", {
      name: "Auto-approve tools",
    })
    expect(toggle).toHaveAttribute("aria-checked", "false")
    await user.click(toggle)
    expect(onConfigOptionChange).toHaveBeenCalledWith("auto_approve", "true")
  })
})

describe("MessageInput selector loading placeholder", () => {
  afterEach(() => {
    cleanup()
    vi.restoreAllMocks()
  })

  it("shows a visible placeholder in the selector row while the session comes up", async () => {
    // Opening a historical conversation spends seconds with no selectors known.
    // The cue has to be in the row itself, where the chip will be.
    const { container } = renderInput({
      configOptionsLoading: true,
      configOptions: [],
    })
    await waitFor(() =>
      expect(container.querySelector('[role="textbox"]')).not.toBeNull()
    )
    expect(
      screen.getByRole("status", { name: MSGS.loadingSettings })
    ).toBeInTheDocument()
  })

  it("drops the placeholder as soon as the real options arrive", async () => {
    giveChipRoom()
    const view = renderInput({
      configOptionsLoading: true,
      configOptions: [],
    })
    await waitFor(() =>
      expect(view.container.querySelector('[role="textbox"]')).not.toBeNull()
    )
    expect(screen.queryByRole("status")).not.toBeNull()

    view.rerender(
      <NextIntlClientProvider locale="en" messages={enMessages}>
        <MessageInput
          onSend={vi.fn()}
          promptCapabilities={CAPS}
          configOptionsLoading={false}
          configOptions={[MODEL_OPTION]}
        />
      </NextIntlClientProvider>
    )
    expect(screen.queryByRole("status")).toBeNull()
    expect(screen.getByRole("button", { name: SETTINGS })).toHaveTextContent(
      "Default"
    )
  })

  it("reads the agent's name at once for one known to have no settings", async () => {
    // Its session is still coming up, but there is nothing to wait for.
    const { container } = renderInput({
      agentType: "claude_code",
      agentPicker: {
        onSelect: vi.fn(),
        locked: false,
        error: null,
        noneEnabled: false,
      },
      commandsLoading: true,
    })
    await waitFor(() =>
      expect(container.querySelector('[role="textbox"]')).not.toBeNull()
    )
    const chip = screen.getByRole("button", { name: SETTINGS })
    expect(chip).toHaveTextContent("Claude Code")
  })

  it("renders no selector affordance at all when nothing is loading or known", async () => {
    // The pre-fix steady state: an agent with neither modes nor config options
    // must not grow a placeholder that never resolves.
    const { container } = renderInput({ configOptions: [], modes: [] })
    await waitFor(() =>
      expect(container.querySelector('[role="textbox"]')).not.toBeNull()
    )
    expect(screen.queryByRole("status")).toBeNull()
    expect(screen.queryByRole("button", { name: SETTINGS })).toBeNull()
  })
})

describe("MessageInput settings popover", () => {
  afterEach(() => {
    cleanup()
    vi.restoreAllMocks()
  })

  it("selects a config option and stays open for the next change", async () => {
    const user = userEvent.setup()
    const onConfigOptionChange = vi.fn()
    const { container } = renderInput({
      configOptions: [MODEL_OPTION],
      onConfigOptionChange,
    })
    await waitFor(() =>
      expect(container.querySelector('[role="textbox"]')).not.toBeNull()
    )

    const popover = await openSettings(user)
    await user.click(within(popover).getByRole("button", { name: /Opus/ }))
    expect(onConfigOptionChange).toHaveBeenCalledWith("model", "opus")
    expect(
      screen.getByRole("dialog", { name: MSGS.agentSettings })
    ).toBeInTheDocument()
  })

  it("groups model values by their provider prefix", async () => {
    const user = userEvent.setup()
    const onConfigOptionChange = vi.fn()
    const groupedModel: SessionConfigOptionInfo = {
      id: "model",
      name: "Model",
      description: "Pick the model",
      category: null,
      kind: {
        type: "select",
        current_value: "anthropic/claude-opus",
        options: [
          {
            value: "anthropic/claude-opus",
            name: "anthropic/claude-opus",
            description: null,
          },
          { value: "openai/gpt-4o", name: "openai/gpt-4o", description: null },
        ],
        groups: [],
      },
    }
    const { container } = renderInput({
      configOptions: [groupedModel],
      onConfigOptionChange,
    })
    await waitFor(() =>
      expect(container.querySelector('[role="textbox"]')).not.toBeNull()
    )

    const popover = await openSettings(user)
    // One header per provider namespace…
    expect(within(popover).getByText("anthropic")).toBeInTheDocument()
    expect(within(popover).getByText("openai")).toBeInTheDocument()
    // …and the option label drops the redundant `openai/` prefix, while the
    // committed value stays the full id.
    await user.click(within(popover).getByRole("button", { name: /gpt-4o/ }))
    expect(onConfigOptionChange).toHaveBeenCalledWith("model", "openai/gpt-4o")
  })

  it("uses a searchable virtualized list for a long model list", async () => {
    const user = userEvent.setup()
    const onConfigOptionChange = vi.fn()
    const options = Array.from({ length: 30 }, (_, i) => ({
      value: `openrouter/model-${i}`,
      name: `openrouter/model-${i}`,
      description: null,
    }))
    const bigModel: SessionConfigOptionInfo = {
      id: "model",
      name: "Model",
      description: null,
      category: null,
      kind: {
        type: "select",
        current_value: "openrouter/model-0",
        options,
        groups: [],
      },
    }
    const { container } = renderInput({
      configOptions: [bigModel],
      onConfigOptionChange,
    })
    await waitFor(() =>
      expect(container.querySelector('[role="textbox"]')).not.toBeNull()
    )

    const popover = await openSettings(user)
    // A long list renders the searchable combobox, not plain rows.
    const search = within(popover).getByRole("combobox")
    await user.type(search, "model-17")
    // Filtering narrows to the one match; the full id is committed on click.
    await user.click(within(popover).getByRole("option", { name: /model-17/ }))
    expect(onConfigOptionChange).toHaveBeenCalledWith(
      "model",
      "openrouter/model-17"
    )
  })

  it("selects a legacy mode from the popover", async () => {
    giveChipRoom()
    const user = userEvent.setup()
    const onModeChange = vi.fn()
    const { container } = renderInput({
      modes: [
        { id: "plan", name: "Plan", description: "Plan first" },
        { id: "act", name: "Act", description: "Act now" },
      ],
      selectedModeId: "plan",
      onModeChange,
    })
    await waitFor(() =>
      expect(container.querySelector('[role="textbox"]')).not.toBeNull()
    )

    expect(screen.getByRole("button", { name: SETTINGS })).toHaveTextContent(
      "Plan"
    )
    const popover = await openSettingOptions(user, MSGS.modeLabel)
    await user.click(within(popover).getByRole("button", { name: /^Act/ }))
    expect(onModeChange).toHaveBeenCalledWith("act")
  })

  it("leaves the mode blank until the user picks one where none is named", async () => {
    const user = userEvent.setup()
    const onModeChange = vi.fn()
    const { container } = renderInput({
      modes: [
        { id: "plan", name: "Plan" },
        { id: "act", name: "Act" },
      ],
      selectedModeId: null,
      onModeChange,
    })
    await waitFor(() =>
      expect(container.querySelector('[role="textbox"]')).not.toBeNull()
    )

    const chip = screen.getByRole("button", { name: SETTINGS })
    expect(chip).not.toHaveTextContent("Plan")
    const popover = await openSettings(user)
    await user.click(
      within(popover).getByRole("button", { name: MSGS.modeLabel })
    )
    expect(onModeChange).not.toHaveBeenCalled()
    await user.click(within(popover).getByRole("button", { name: /^Act/ }))
    expect(onModeChange).toHaveBeenCalledExactlyOnceWith("act")
  })
})

// The `/` list is the agent's own `availableCommands`, which only arrive with
// the connection. The editor is typable throughout that wait, so a `/` typed
// mid-connect opens the panel on a loading row instead of doing nothing.
describe("MessageInput slash menu while the agent connects", () => {
  afterEach(() => {
    cleanup()
    composerHandle.current = null
  })

  const LOADING = enMessages.Folder.chat.messageInput.slashLoading
  const COMMANDS = [{ name: "compact", description: "Compact the thread" }]

  async function mountAndType(
    props: Partial<React.ComponentProps<typeof MessageInput>>,
    text = "/"
  ) {
    const view = renderInput(props)
    await waitFor(
      () => expect(composerHandle.current?.getEditor()).toBeTruthy(),
      { timeout: 5000 }
    )
    const editor = composerHandle.current?.getEditor()
    if (!editor) throw new Error("composer editor not mounted")
    act(() => {
      editor.commands.insertContent(text)
    })
    return { editor, view }
  }

  function rerenderInput(
    view: ReturnType<typeof renderInput>,
    props: Partial<React.ComponentProps<typeof MessageInput>>
  ) {
    view.rerender(
      <NextIntlClientProvider locale="en" messages={enMessages}>
        <MessageInput onSend={vi.fn()} promptCapabilities={CAPS} {...props} />
      </NextIntlClientProvider>
    )
  }

  it("opens the panel on a loading row while commands are still on their way", async () => {
    await mountAndType({ commandsLoading: true, availableCommands: [] })
    const menu = await screen.findByTestId("slash-menu")
    expect(within(menu).getByText(LOADING)).toBeInTheDocument()
  })

  it("replaces the loading row with the commands once they land", async () => {
    const { view } = await mountAndType({
      commandsLoading: true,
      availableCommands: [],
    })
    await screen.findByTestId("slash-menu")

    // Connection completes: the same open panel fills in, no retyping.
    rerenderInput(view, { commandsLoading: false, availableCommands: COMMANDS })
    const menu = await screen.findByTestId("slash-menu")
    await waitFor(() =>
      expect(within(menu).getByText("/compact")).toBeInTheDocument()
    )
    expect(within(menu).queryByText(LOADING)).toBeNull()
    const row = within(menu).getByText("/compact")
    expect(decorPartOf(row, "menu")).not.toBeNull()
    expect(decorPartOf(row, "menuItem", "active")).not.toBeNull()
  })

  // The wait has two legs — the transport connecting, then the session
  // initializing behind an already-`connected` status. The panel must not blink
  // out at the seam between them (ChatInput spans both; see its own test).
  it("stays open across the whole wait, then fills in", async () => {
    const { view } = await mountAndType({
      commandsLoading: true,
      availableCommands: [],
    })
    expect(
      within(await screen.findByTestId("slash-menu")).getByText(LOADING)
    ).toBeInTheDocument()

    // Leg two: still loading, still nothing to show — panel stays put.
    rerenderInput(view, { commandsLoading: true, availableCommands: [] })
    expect(
      within(await screen.findByTestId("slash-menu")).getByText(LOADING)
    ).toBeInTheDocument()

    // Commands land.
    rerenderInput(view, { commandsLoading: false, availableCommands: COMMANDS })
    await waitFor(() =>
      expect(
        within(screen.getByTestId("slash-menu")).getByText("/compact")
      ).toBeInTheDocument()
    )
  })

  it("closes the loading row when the session comes up with no commands", async () => {
    const { view } = await mountAndType({
      commandsLoading: true,
      availableCommands: [],
    })
    await screen.findByTestId("slash-menu")

    // A commandless agent: the wait ends, so the panel must not spin forever.
    rerenderInput(view, { commandsLoading: false, availableCommands: [] })
    await waitFor(() => expect(screen.queryByTestId("slash-menu")).toBeNull())
  })

  // `useAgentSkills` reports an in-flight disk scan as an empty list, so `$`
  // must not be gated on it: a `$` typed before the scan lands has to fill in on
  // its own rather than wait for another keystroke.
  it("fills in a `$` panel when the Codex skill scan lands late", async () => {
    const { view } = await mountAndType(
      { agentType: "codex", availableCommands: COMMANDS },
      "$"
    )
    // Scan still running (an in-flight scan reads as an empty list): the panel
    // has nothing to show yet, but the trigger must stay armed.
    expect(screen.queryByTestId("slash-menu")).toBeNull()

    // Scan lands. No new keystroke — only a re-render.
    agentSkills.mockReturnValue([
      {
        id: "brainstorm",
        name: "Brainstorm",
        description: "Ideas",
        scope: "global",
      },
    ])
    try {
      rerenderInput(view, { agentType: "codex", availableCommands: COMMANDS })
      const menu = await screen.findByTestId("slash-menu")
      expect(within(menu).getByText("Brainstorm")).toBeInTheDocument()
    } finally {
      agentSkills.mockReturnValue([])
    }
  })

  it("stays closed when nothing is loading and the agent has no commands", async () => {
    await mountAndType({ commandsLoading: false, availableCommands: [] })
    // Give the trigger detection a turn to run before asserting the absence.
    await new Promise((resolve) => setTimeout(resolve, 50))
    expect(screen.queryByTestId("slash-menu")).toBeNull()
  })

  it("does not send on Enter while the loading panel owns the keys", async () => {
    const onSend = vi.fn()
    const { editor } = await mountAndType({
      onSend,
      commandsLoading: true,
      availableCommands: [],
    })
    await screen.findByTestId("slash-menu")
    act(() => {
      ;(editor.view.dom as HTMLElement).dispatchEvent(
        new KeyboardEvent("keydown", {
          key: "Enter",
          bubbles: true,
          cancelable: true,
        })
      )
    })
    expect(onSend).not.toHaveBeenCalled()
    // Escape dismisses it, restoring normal editing.
    act(() => {
      ;(editor.view.dom as HTMLElement).dispatchEvent(
        new KeyboardEvent("keydown", {
          key: "Escape",
          bubbles: true,
          cancelable: true,
        })
      )
    })
    await waitFor(() => expect(screen.queryByTestId("slash-menu")).toBeNull())
  })
})

// Each row of the `/` list shows what the agent says goes after the command —
// codex `/review-branch` takes a branch name — so the user need not know it.
describe("MessageInput slash menu rows", () => {
  afterEach(() => {
    cleanup()
    composerHandle.current = null
  })

  it("shows the argument a command takes beside its token", async () => {
    renderInput({
      availableCommands: [
        {
          name: "review-branch",
          description: "Review a branch",
          input_hint: "branch name",
        },
        { name: "compact", description: "Compact the thread" },
      ],
    })
    await waitFor(
      () => expect(composerHandle.current?.getEditor()).toBeTruthy(),
      { timeout: 5000 }
    )
    const editor = composerHandle.current?.getEditor()
    if (!editor) throw new Error("composer editor not mounted")
    act(() => {
      editor.commands.insertContent("/")
    })

    const menu = await screen.findByTestId("slash-menu")
    const review = within(menu)
      .getByText("/review-branch")
      .closest("button") as HTMLElement
    expect(review.textContent).toBe("/review-branchbranch nameReview a branch")
    const compact = within(menu)
      .getByText("/compact")
      .closest("button") as HTMLElement
    expect(compact.textContent).toBe("/compactCompact the thread")
  })
})

// claude-agent-acp 0.99.1 marks Claude's skills among its commands: at first
// only the ones whose SKILL.md it found on disk, and once Claude Code's own
// skill list is read, all of them (a bundled one without a path). The menu
// shows the marks only in that second list, so it never shows some skills
// marked and others not.
describe("MessageInput slash menu skill rows", () => {
  afterEach(() => {
    cleanup()
    composerHandle.current = null
  })

  const USER_SKILL_PATH = "/home/u/.claude/skills/user-skill/SKILL.md"

  async function openMenu(
    availableCommands: React.ComponentProps<
      typeof MessageInput
    >["availableCommands"]
  ) {
    renderInput({ agentType: "claude_code", availableCommands })
    await waitFor(
      () => expect(composerHandle.current?.getEditor()).toBeTruthy(),
      { timeout: 5000 }
    )
    const editor = composerHandle.current?.getEditor()
    if (!editor) throw new Error("composer editor not mounted")
    act(() => {
      editor.commands.insertContent("/")
    })
    return screen.findByTestId("slash-menu")
  }

  function kindOf(menu: HTMLElement, token: string) {
    const row = within(menu).getByText(token).closest("button") as HTMLElement
    const column = row.querySelector<HTMLElement>("[data-command-kind]")
    return {
      kind: column?.dataset.commandKind ?? null,
      icon: column?.querySelector("svg") != null,
      text: row.textContent,
    }
  }

  it("shows every skill with the skill icon once the agent has marked them all", async () => {
    const menu = await openMenu([
      {
        name: "user-skill",
        description: "User skill probe",
        skill: true,
        skill_path: USER_SKILL_PATH,
      },
      {
        name: "simplify",
        description: "Review the changed code",
        input_hint: "[<target>]",
        skill: true,
      },
      { name: "compact", description: "Compact the thread" },
    ])
    expect(kindOf(menu, "/user-skill")).toEqual({
      kind: "skill",
      icon: true,
      text: "/user-skillUser skill probe",
    })
    expect(kindOf(menu, "/simplify")).toEqual({
      kind: "skill",
      icon: true,
      text: "/simplify[<target>]Review the changed code",
    })
    // A command keeps an empty column, so the tokens line up.
    expect(kindOf(menu, "/compact")).toEqual({
      kind: "command",
      icon: false,
      text: "/compactCompact the thread",
    })
    // Hovering a skill's token shows its SKILL.md, when there is one.
    expect(within(menu).getByText("/user-skill")).toHaveAttribute(
      "title",
      USER_SKILL_PATH
    )
    expect(within(menu).getByText("/simplify")).not.toHaveAttribute("title")
  })

  it("keeps every row plain while only some skills are marked", async () => {
    const menu = await openMenu([
      {
        name: "user-skill",
        description: "User skill probe",
        skill: true,
        skill_path: USER_SKILL_PATH,
      },
      { name: "simplify", description: "Review the changed code" },
      { name: "compact", description: "Compact the thread" },
    ])
    expect(menu.querySelector("[data-command-kind]")).toBeNull()
    expect(within(menu).getByText("/user-skill")).not.toHaveAttribute("title")
    expect(kindOf(menu, "/user-skill").text).toBe("/user-skillUser skill probe")
  })
})

// Antigravity's ACP server advertises only its built-ins and never a skill, so
// the skills it loads reach the `/` menu from disk, after those commands.
describe("MessageInput slash menu for skills an agent does not advertise", () => {
  afterEach(() => {
    cleanup()
    composerHandle.current = null
    agentSkills.mockReturnValue([])
    agentSkills.mockClear()
  })

  // What antigravity 1.4.0 advertises, all of it.
  const COMMANDS = [
    { name: "plan", description: "Plan carefully before executing a task." },
    { name: "logout", description: "Log out and clear stored credentials." },
    { name: "usage", description: "Show model token usage and quota limits." },
  ]
  const DEPLOY = {
    id: "deploy",
    name: "Deploy",
    description: "Ship the build",
    scope: "global",
  }
  // Sending `/plan` runs the built-in, never a skill of that name.
  const SHADOWED = {
    id: "plan",
    name: "Plan skill",
    description: "A skill named like a command",
    scope: "project",
  }

  async function mountAndType(
    props: Partial<React.ComponentProps<typeof MessageInput>>,
    text = "/"
  ) {
    const view = renderInput(props)
    await waitFor(
      () => expect(composerHandle.current?.getEditor()).toBeTruthy(),
      { timeout: 5000 }
    )
    const editor = composerHandle.current?.getEditor()
    if (!editor) throw new Error("composer editor not mounted")
    act(() => {
      editor.commands.insertContent(text)
    })
    return { editor, view }
  }

  function rerenderInput(
    view: ReturnType<typeof renderInput>,
    props: Partial<React.ComponentProps<typeof MessageInput>>
  ) {
    view.rerender(
      <NextIntlClientProvider locale="en" messages={enMessages}>
        <MessageInput onSend={vi.fn()} promptCapabilities={CAPS} {...props} />
      </NextIntlClientProvider>
    )
  }

  it("lists Antigravity's skills from disk after its commands", async () => {
    agentSkills.mockReturnValue([DEPLOY, SHADOWED])
    await mountAndType({
      agentType: "antigravity",
      availableCommands: COMMANDS,
    })

    const menu = await screen.findByTestId("slash-menu")
    const rows = within(menu)
      .getAllByRole("button")
      .map((row) => row.textContent)
    expect(rows).toEqual([
      expect.stringMatching(/^\/plan/),
      expect.stringMatching(/^\/logout/),
      expect.stringMatching(/^\/usage/),
      "DeployShip the build",
    ])
    expect(within(menu).queryByText("Plan skill")).toBeNull()
    expect(agentSkills).toHaveBeenCalledWith("antigravity", null)
  })

  it("lists custom ACP agents' skills from disk after their commands", async () => {
    agentSkills.mockReturnValue([DEPLOY, SHADOWED])
    await mountAndType({
      agentType: "custom:antigravity-b",
      availableCommands: COMMANDS,
    })

    const menu = await screen.findByTestId("slash-menu")
    const rows = within(menu)
      .getAllByRole("button")
      .map((row) => row.textContent)
    expect(rows).toEqual([
      expect.stringMatching(/^\/plan/),
      expect.stringMatching(/^\/logout/),
      expect.stringMatching(/^\/usage/),
      "DeployShip the build",
    ])
    expect(within(menu).queryByText("Plan skill")).toBeNull()
    expect(agentSkills).toHaveBeenCalledWith("custom:antigravity-b", null)
  })

  it("inserts a picked Antigravity skill as its `/` token", async () => {
    agentSkills.mockReturnValue([DEPLOY])
    const { editor } = await mountAndType(
      { agentType: "antigravity", availableCommands: COMMANDS },
      "/dep"
    )
    const menu = await screen.findByTestId("slash-menu")
    expect(within(menu).getByText("Deploy")).toBeInTheDocument()

    act(() => {
      ;(editor.view.dom as HTMLElement).dispatchEvent(
        new KeyboardEvent("keydown", {
          key: "Enter",
          bubbles: true,
          cancelable: true,
        })
      )
    })
    await waitFor(() =>
      expect(composerHandle.current?.getText()).toBe("/deploy ")
    )
    expect(JSON.stringify(composerHandle.current?.getJSON())).toContain(
      '"refType":"skill"'
    )
  })

  // `useAgentSkills` reports an in-flight scan as an empty list, and with no
  // connection there are no commands either: the `/` must stay armed.
  it("fills in Antigravity's skills on `/` with no commands to show", async () => {
    const { view } = await mountAndType({
      agentType: "antigravity",
      availableCommands: [],
      commandsLoading: false,
    })
    expect(screen.queryByTestId("slash-menu")).toBeNull()

    agentSkills.mockReturnValue([DEPLOY])
    rerenderInput(view, {
      agentType: "antigravity",
      availableCommands: [],
      commandsLoading: false,
    })
    const menu = await screen.findByTestId("slash-menu")
    expect(within(menu).getByText("Deploy")).toBeInTheDocument()
  })

  // OpenCode 1.x advertised every skill as a command; 2.x advertises only its
  // commands, so after the move to 2.x its `/` menu showed just these four
  // (#1089). Its skills now come from disk, as Antigravity's do.
  it("lists OpenCode's skills from disk after its commands", async () => {
    // What opencode 2.2.5 advertises with no MCP prompts or custom commands.
    const OPENCODE_COMMANDS = [
      { name: "init", description: "guided AGENTS.md setup" },
      {
        name: "review",
        description:
          "review changes [commit|branch|pr], defaults to uncommitted",
      },
      {
        name: "goal",
        description:
          "keep working until an objective is met [pause|resume|clear]",
      },
      { name: "compact", description: "Compact the session" },
    ]
    // Sending `/review` runs OpenCode's command, never a skill of that name.
    const REVIEW_SKILL = { ...SHADOWED, id: "review", name: "Review skill" }
    agentSkills.mockReturnValue([DEPLOY, REVIEW_SKILL])
    const { editor } = await mountAndType({
      agentType: "open_code",
      availableCommands: OPENCODE_COMMANDS,
    })

    const menu = await screen.findByTestId("slash-menu")
    const rows = within(menu)
      .getAllByRole("button")
      .map((row) => row.textContent)
    expect(rows).toEqual([
      expect.stringMatching(/^\/init/),
      expect.stringMatching(/^\/review/),
      expect.stringMatching(/^\/goal/),
      expect.stringMatching(/^\/compact/),
      "DeployShip the build",
    ])
    expect(within(menu).queryByText("Review skill")).toBeNull()
    expect(agentSkills).toHaveBeenCalledWith("open_code", null)

    // Picking it inserts the `/` token OpenCode passes to its model as written.
    act(() => {
      editor.commands.insertContent("dep")
    })
    await waitFor(() =>
      expect(
        within(screen.getByTestId("slash-menu")).getAllByRole("button")
      ).toHaveLength(1)
    )
    act(() => {
      ;(editor.view.dom as HTMLElement).dispatchEvent(
        new KeyboardEvent("keydown", {
          key: "Enter",
          bubbles: true,
          cancelable: true,
        })
      )
    })
    await waitFor(() =>
      expect(composerHandle.current?.getText()).toBe("/deploy ")
    )
  })

  it("keeps a `$` typed for Antigravity as plain text", async () => {
    agentSkills.mockReturnValue([DEPLOY])
    await mountAndType(
      { agentType: "antigravity", availableCommands: COMMANDS },
      "$dep"
    )
    await new Promise((resolve) => setTimeout(resolve, 50))
    expect(screen.queryByTestId("slash-menu")).toBeNull()
  })

  it("keeps Codex's disk skills off its `/` menu", async () => {
    agentSkills.mockReturnValue([DEPLOY])
    await mountAndType({ agentType: "codex", availableCommands: COMMANDS })
    const menu = await screen.findByTestId("slash-menu")
    expect(within(menu).getByText("/plan")).toBeInTheDocument()
    expect(within(menu).queryByText("Deploy")).toBeNull()
  })

  it("reads no skills from disk for an agent that advertises its own", async () => {
    await mountAndType({
      agentType: "claude_code",
      availableCommands: COMMANDS,
    })
    await screen.findByTestId("slash-menu")
    expect(agentSkills).toHaveBeenCalledWith(null, null)
    expect(agentSkills).not.toHaveBeenCalledWith("claude_code", null)
  })

  // While the commands still load, the loading row sits above the skills, so
  // the row kept in view must be found among the rows, not by child position.
  it("keeps the highlighted skill in view below the loading row", async () => {
    const ROW = 40
    const skills = Array.from({ length: 8 }, (_, i) => ({
      id: `skill-${i}`,
      name: `Skill ${i}`,
      description: `Skill number ${i}`,
      scope: "global",
    }))
    agentSkills.mockReturnValue(skills)
    const { editor } = await mountAndType({
      agentType: "antigravity",
      availableCommands: [],
      commandsLoading: true,
    })
    const menu = await screen.findByTestId("slash-menu")
    expect(within(menu).getByRole("status")).toBeInTheDocument()

    // jsdom lays nothing out: give the list a four-row viewport and each row
    // its place under the one-row loading status.
    const list = menu.firstElementChild as HTMLElement
    let scrollTop = 0
    Object.defineProperty(list, "clientHeight", { value: 4 * ROW })
    Object.defineProperty(list, "scrollTop", {
      get: () => scrollTop,
      set: (value: number) => {
        scrollTop = value
      },
    })
    within(menu)
      .getAllByRole("button")
      .forEach((row, i) => {
        Object.defineProperty(row, "offsetTop", { value: ROW + i * ROW })
        Object.defineProperty(row, "offsetHeight", { value: ROW })
      })

    // Down to the fifth skill, whose bottom edge lies at 6 rows.
    for (let i = 0; i < 4; i++) {
      act(() => {
        ;(editor.view.dom as HTMLElement).dispatchEvent(
          new KeyboardEvent("keydown", {
            key: "ArrowDown",
            bubbles: true,
            cancelable: true,
          })
        )
      })
    }
    await waitFor(() => expect(scrollTop).toBe(2 * ROW))
  })
})

describe("MessageInput slash badges", () => {
  afterEach(() => {
    cleanup()
    composerHandle.current = null
  })

  const COMMANDS = [{ name: "compact", description: "Compact the thread" }]

  async function mount(
    props: Partial<React.ComponentProps<typeof MessageInput>> = {}
  ) {
    renderInput({ availableCommands: COMMANDS, ...props })
    await waitFor(
      () => expect(composerHandle.current?.getEditor()).toBeTruthy(),
      { timeout: 5000 }
    )
    const handle = composerHandle.current
    const editor = handle?.getEditor()
    if (!handle || !editor) throw new Error("composer editor not mounted")
    return { handle, editor }
  }

  function press(editor: Editor, key: string) {
    act(() => {
      ;(editor.view.dom as HTMLElement).dispatchEvent(
        new KeyboardEvent("keydown", { key, bubbles: true, cancelable: true })
      )
    })
  }

  for (const key of ["Enter", "Tab"]) {
    it(`still badges the command picked from the menu with ${key}`, async () => {
      const { handle, editor } = await mount()
      act(() => {
        editor.commands.insertContent("/comp")
      })
      await screen.findByTestId("slash-menu")
      press(editor, key)
      await waitFor(() =>
        expect(JSON.stringify(handle.getJSON())).toContain('"type":"reference"')
      )
      // The badge still brings its trailing space, so the next word is typed
      // clear of it.
      expect(handle.getText()).toBe("/compact ")
    })
  }

  it("badges the command clicked in the menu", async () => {
    const { handle, editor } = await mount()
    act(() => {
      editor.commands.insertContent("/comp")
    })
    const menu = await screen.findByTestId("slash-menu")
    fireEvent.mouseDown(within(menu).getByText("/compact"))
    await waitFor(() =>
      expect(JSON.stringify(handle.getJSON())).toContain('"type":"reference"')
    )
    expect(handle.getText()).toBe("/compact ")
  })

  it("leaves a seeded slash word the agent never advertised as plain text", async () => {
    const { handle } = await mount()
    act(() => {
      handle.setText("/notacommand on /tmp/x and and/or")
    })
    expect(JSON.stringify(handle.getJSON())).not.toContain('"type":"reference"')
    expect(handle.getText()).toBe("/notacommand on /tmp/x and and/or")
  })

  it("badges a seeded token that IS one of the agent's commands", async () => {
    const { handle } = await mount()
    act(() => {
      handle.setText("/compact the thread")
    })
    expect(JSON.stringify(handle.getJSON())).toContain('"refType":"skill"')
    // Same bytes on the wire either way — only the composer's rendering differs.
    expect(handle.getText()).toBe("/compact the thread")
  })

  it("leaves a seeded command alone for an agent that has none", async () => {
    const { handle } = await mount({ availableCommands: [] })
    act(() => {
      handle.setText("/compact the thread")
    })
    expect(JSON.stringify(handle.getJSON())).not.toContain('"type":"reference"')
    expect(handle.getText()).toBe("/compact the thread")
  })
})

// The queue-edit / draft restore claims its one-shot guard synchronously but
// mutates the editor in a rAF whose cleanup cancels that frame. Anything in the
// effect's dependency array that changes identity in between therefore cancels
// the restore and then bails on the already-claimed guard — nothing is ever
// restored. The advertised-command list is exactly such a value: it lands with
// the ACP connection, and the Set built from it is fresh every time.
describe("MessageInput queue-edit restore vs. a late command list", () => {
  afterEach(() => {
    cleanup()
    composerHandle.current = null
    vi.unstubAllGlobals()
  })

  /** Hold every rAF callback so the test decides when the frame runs. */
  function captureFrames(): { flush: () => void } {
    const frames: (FrameRequestCallback | null)[] = []
    vi.stubGlobal("requestAnimationFrame", (cb: FrameRequestCallback) =>
      frames.push(cb)
    )
    vi.stubGlobal("cancelAnimationFrame", (id: number) => {
      frames[id - 1] = null
    })
    return {
      flush: () => {
        act(() => {
          // Indexed, not iterated: a callback may queue another frame.
          for (let i = 0; i < frames.length; i++) {
            const cb = frames[i]
            frames[i] = null
            cb?.(0)
          }
        })
      },
    }
  }

  /** The identity the ACP connection replaces once it advertises. */
  const NO_COMMANDS: React.ComponentProps<
    typeof MessageInput
  >["availableCommands"] = []

  function renderAgain(
    view: ReturnType<typeof renderInput>,
    props: Partial<React.ComponentProps<typeof MessageInput>>
  ) {
    view.rerender(
      <NextIntlClientProvider locale="en" messages={enMessages}>
        <MessageInput onSend={vi.fn()} promptCapabilities={CAPS} {...props} />
      </NextIntlClientProvider>
    )
  }

  it("restores the queued message when the commands land before its frame", async () => {
    const { flush } = captureFrames()
    const editing = {
      isEditingQueueItem: true,
      editingItemId: "q1",
      editingDraftBlocks: [{ type: "text" as const, text: "queued prose" }],
    }
    const view = renderInput({ availableCommands: NO_COMMANDS, ...editing })
    await waitFor(
      () => expect(composerHandle.current?.getEditor()).toBeTruthy(),
      { timeout: 5000 }
    )
    // The connection comes up: a brand-new command list, and so a brand-new
    // `knownInvocations` Set, while the restore's frame is still pending.
    renderAgain(view, {
      availableCommands: [{ name: "compact", description: "Compact" }],
      ...editing,
    })
    flush()
    expect(composerHandle.current?.getText()).toBe("queued prose")
  })

  // The "re-edit a DIFFERENT queued item" restore is a second effect with its
  // own one-shot guard (the last hydrated item id), so it needs its own case.
  it("restores the next queued item picked while its frame is pending", async () => {
    const { flush } = captureFrames()
    const view = renderInput({ availableCommands: NO_COMMANDS })
    await waitFor(
      () => expect(composerHandle.current?.getEditor()).toBeTruthy(),
      { timeout: 5000 }
    )
    flush()

    // The user clicks "edit" on a queued message…
    const editing = {
      isEditingQueueItem: true,
      editingItemId: "q2",
      editingDraftBlocks: [{ type: "text" as const, text: "the next one" }],
    }
    renderAgain(view, { availableCommands: NO_COMMANDS, ...editing })
    // …and the command list lands before that restore's frame runs.
    renderAgain(view, {
      availableCommands: [{ name: "compact", description: "Compact" }],
      ...editing,
    })
    flush()
    expect(composerHandle.current?.getText()).toBe("the next one")
  })

  // A queued page comes back as the badge it was queued as. Named after its
  // uri instead, a marked-up screenshot of google.com came back as
  // "www.google.com" — and a page with a path as its last segment.
  it("restores a queued page as the badge it was queued as", async () => {
    const { flush } = captureFrames()
    renderInput({
      availableCommands: NO_COMMANDS,
      isEditingQueueItem: true,
      editingItemId: "q3",
      editingDraftBlocks: [
        {
          type: "resource",
          uri: "https://shop.test/orders/42",
          mime_type: "text/markdown",
          text: [
            "Captured from a web page in the built-in browser at the person's request.",
            "",
            "- page: Orders — https://shop.test/orders/42",
            "- screenshot: the visible 1200×800 CSS px of the page",
            "- markup: the person drew 1 numbered mark on this screenshot, in red",
            "  1. box: 20×20 CSS px at (10, 10)",
          ].join("\n"),
          blob: null,
        },
        {
          type: "resource",
          uri: "clipboard://notes.md-1",
          mime_type: "text/markdown",
          text: "# Notes",
          blob: null,
        },
      ],
    })
    await waitFor(
      () => expect(composerHandle.current?.getEditor()).toBeTruthy(),
      { timeout: 5000 }
    )
    flush()
    const editor = composerHandle.current?.getEditor()
    if (!editor) throw new Error("composer editor not mounted")
    const text = serializeDocToDisplayText(editor.state.doc)
    // Named by what it is, and carrying the page for the chip it gets once sent.
    expect(text).toMatch(
      /\[Marked-up screenshot]\(codeg:\/\/embedded\/https%3A%2F%2Fshop\.test%2Forders%2F42#[^)\s]+\)/
    )
    // Anything that is not a page keeps the name its uri gives it.
    expect(text).toMatch(/\[notes\.md-1]\(codeg:\/\/embedded\/[^)\s#]+\)/)
  })
})

describe("MessageInput mid-turn send (live-feedback channel)", () => {
  afterEach(() => {
    cleanup()
    composerHandle.current = null
    attachmentsOverride.current = null
    vi.clearAllMocks()
  })

  const MI = enMessages.Folder.chat.messageInput

  async function mountPrompting(
    props: Partial<React.ComponentProps<typeof MessageInput>> = {}
  ) {
    renderInput({
      isPrompting: true,
      disabled: true,
      onCancel: vi.fn(),
      onEnqueue: vi.fn(),
      // The prop defaults to the weaker `pull` promise, so the native cases
      // below have to say so explicitly; the pull case overrides it back.
      steerChannel: "native",
      ...props,
    })
    await waitFor(
      () => expect(composerHandle.current?.getEditor()).toBeTruthy(),
      { timeout: 5000 }
    )
    const editor = composerHandle.current?.getEditor()
    if (!editor) throw new Error("composer editor not mounted")
    return editor
  }

  function typeDraft(editor: Editor, text: string) {
    // insertContent dispatches a real transaction, so the composer's
    // empty-tracking flips (plain setContent doesn't emit an update).
    act(() => {
      editor.commands.insertContent(text)
    })
  }

  it("keeps the historical Stop-only form when onSteer is absent", async () => {
    const editor = await mountPrompting()
    typeDraft(editor, "draft text")
    // Stop is there; none of the split-button chrome is.
    expect(screen.getByTitle(MI.cancel)).toBeInTheDocument()
    expect(screen.queryByTitle(MI.queueMessage)).toBeNull()
    expect(screen.queryByLabelText(MI.steerIntoTurn)).toBeNull()
  })

  it("shows the queue/steer split next to Stop once there is content", async () => {
    const editor = await mountPrompting({ onSteer: vi.fn() })
    // Empty draft: nothing to queue or steer — still Stop-only.
    expect(screen.queryByTitle(MI.queueMessage)).toBeNull()

    typeDraft(editor, "go left")
    await waitFor(() =>
      expect(screen.getByTitle(MI.queueMessage)).toBeInTheDocument()
    )
    expect(screen.getByLabelText(MI.steerIntoTurn)).toBeInTheDocument()
    expect(screen.getByTitle(MI.cancel)).toBeInTheDocument()
  })

  it("steers the draft text and clears the composer on success", async () => {
    const user = userEvent.setup()
    let resolveSteer: () => void = () => {}
    const onSteer = vi.fn(
      () =>
        new Promise<void>((r) => {
          resolveSteer = r
        })
    )
    const editor = await mountPrompting({ onSteer })
    typeDraft(editor, "go left")
    await waitFor(() =>
      expect(screen.getByLabelText(MI.steerIntoTurn)).toBeInTheDocument()
    )

    await user.click(screen.getByLabelText(MI.steerIntoTurn))
    const item = await screen.findByRole("menuitem", { name: MI.steerIntoTurn })
    // The glyph promises what the label does — the bolt is the instant insert.
    expect(item.querySelector(".lucide-zap")).not.toBeNull()
    await user.click(item)
    // A plain-text draft steers as text alone — no blocks payload.
    await waitFor(() =>
      expect(onSteer).toHaveBeenCalledWith("go left", undefined)
    )
    // Unsettled: the draft must survive until the backend confirms.
    expect(serializeDocToText(editor.state.doc)).toContain("go left")

    await act(async () => {
      resolveSteer()
    })
    // Confirmed: the composer clears (the split collapses back to Stop-only).
    await waitFor(() =>
      expect(serializeDocToText(editor.state.doc)).not.toContain("go left")
    )
    await waitFor(() => expect(screen.queryByTitle(MI.queueMessage)).toBeNull())
  })

  it.each([
    ["native", false],
    ["pull", false],
    ["native", true],
    ["pull", true],
  ] as const)(
    "preserves edits during a %s steer (turn ended: %s)",
    async (steerChannel, turnEnded) => {
      const user = userEvent.setup()
      const { isNoActiveTurnRejection } = await import("@/lib/turn-busy")
      vi.mocked(isNoActiveTurnRejection).mockReturnValue(turnEnded)
      let finish: () => void = () => {}
      const onSteer = vi.fn(
        () =>
          new Promise<void>((resolve, reject) => {
            finish = () =>
              turnEnded ? reject(new Error("no active turn")) : resolve()
          })
      )
      const onEnqueue = vi.fn()
      const editor = await mountPrompting({
        onSteer,
        onEnqueue,
        steerChannel,
      })
      typeDraft(editor, "original instruction")
      const label =
        steerChannel === "native" ? MI.steerIntoTurn : MI.steerAsNote
      await user.click(screen.getByLabelText(label))
      await user.click(await screen.findByRole("menuitem", { name: label }))
      // The steer really started, with the draft as it was at the click, and
      // is still in flight while the user edits. Without this the edit below
      // would survive trivially if the click never reached `onSteer`.
      await waitFor(() =>
        expect(onSteer).toHaveBeenCalledWith("original instruction", undefined)
      )
      expect(screen.getByTitle(MI.queueMessage)).toBeDisabled()
      typeDraft(editor, " additional instruction")
      await act(async () => finish())
      // …and it settled: the handler's `finally` re-enables the split.
      await waitFor(() =>
        expect(screen.getByTitle(MI.queueMessage)).toBeEnabled()
      )
      expect(serializeDocToText(editor.state.doc)).toContain(
        "additional instruction"
      )
      expect(onEnqueue).not.toHaveBeenCalled()
    }
  )

  it("leaves the text where it was typed when the turn is over", async () => {
    const user = userEvent.setup()
    const { isNoActiveTurnRejection } = await import("@/lib/turn-busy")
    vi.mocked(isNoActiveTurnRejection).mockReturnValue(true)
    const onSteer = vi.fn().mockRejectedValue(new Error("no active turn"))
    const onEnqueue = vi.fn()
    const editor = await mountPrompting({ onSteer, onEnqueue })
    typeDraft(editor, "late note")
    await waitFor(() =>
      expect(screen.getByLabelText(MI.steerIntoTurn)).toBeInTheDocument()
    )

    await user.click(screen.getByLabelText(MI.steerIntoTurn))
    await user.click(
      await screen.findByRole("menuitem", { name: MI.steerIntoTurn })
    )

    await waitFor(() =>
      expect(vi.mocked(toast.info)).toHaveBeenCalledWith(
        enMessages.LiveFeedback.turnEnded
      )
    )
    // It was for that turn: it doesn't start one of its own.
    expect(onEnqueue).not.toHaveBeenCalled()
    expect(serializeDocToText(editor.state.doc)).toContain("late note")
  })

  it("keeps the draft on a non-turn-end failure", async () => {
    const user = userEvent.setup()
    const { isNoActiveTurnRejection } = await import("@/lib/turn-busy")
    vi.mocked(isNoActiveTurnRejection).mockReturnValue(false)
    const onSteer = vi.fn().mockRejectedValue(new Error("boom"))
    const onEnqueue = vi.fn()
    const editor = await mountPrompting({ onSteer, onEnqueue })
    typeDraft(editor, "keep me")
    await waitFor(() =>
      expect(screen.getByLabelText(MI.steerIntoTurn)).toBeInTheDocument()
    )

    await user.click(screen.getByLabelText(MI.steerIntoTurn))
    await user.click(
      await screen.findByRole("menuitem", { name: MI.steerIntoTurn })
    )

    await waitFor(() => expect(onSteer).toHaveBeenCalled())
    // Real failure: nothing queued, draft intact for retry.
    expect(onEnqueue).not.toHaveBeenCalled()
    expect(serializeDocToText(editor.state.doc)).toContain("keep me")
  })

  it("labels the mid-turn action honestly on the pull channel", async () => {
    // A pull-tool session gets the same split, but its action must never
    // promise an instant insert: the note is recorded as waiting and read on
    // the agent's next check, so the copy says exactly that.
    const user = userEvent.setup()
    const onSteer = vi.fn().mockResolvedValue(undefined)
    const editor = await mountPrompting({ onSteer, steerChannel: "pull" })
    typeDraft(editor, "check the tests")
    await waitFor(() =>
      expect(screen.getByLabelText(MI.steerAsNote)).toBeInTheDocument()
    )
    expect(screen.queryByLabelText(MI.steerIntoTurn)).toBeNull()

    // The action itself rides the same steer path — only the copy differs.
    await user.click(screen.getByLabelText(MI.steerAsNote))
    const pullItem = await screen.findByRole("menuitem", {
      name: MI.steerAsNote,
    })
    // ...and so does the glyph: the notes strip's waiting clock, never the
    // instant-insert bolt.
    expect(pullItem.querySelector(".lucide-clock")).not.toBeNull()
    expect(pullItem.querySelector(".lucide-zap")).toBeNull()
    await user.click(pullItem)
    await waitFor(() =>
      expect(onSteer).toHaveBeenCalledWith("check the tests", undefined)
    )
    await waitFor(() =>
      expect(serializeDocToText(editor.state.doc)).not.toContain(
        "check the tests"
      )
    )
  })

  const stagedImage = {
    id: "att-1",
    type: "image" as const,
    data: "aGk=",
    uri: null,
    name: "mock.png",
    mimeType: "image/png",
  }
  const stagedImageBlock = {
    type: "image" as const,
    data: "aGk=",
    mime_type: "image/png",
  }

  it("steers a draft with an image attachment, blocks included", async () => {
    // The whole point of block steering: the entry stays enabled with an
    // image staged, and the handler ships the SAME block list a normal send
    // would build — text prose plus the attachment — with the prose as the
    // recorded note.
    const user = userEvent.setup()
    attachmentsOverride.current = {
      attachments: [stagedImage],
      imagePromptBlocks: () => [stagedImageBlock],
    }
    const onSteer = vi.fn().mockResolvedValue(undefined)
    const editor = await mountPrompting({ onSteer })
    typeDraft(editor, "match this mock")
    await waitFor(() =>
      expect(screen.getByLabelText(MI.steerIntoTurn)).toBeInTheDocument()
    )

    await user.click(screen.getByLabelText(MI.steerIntoTurn))
    const item = await screen.findByRole("menuitem", {
      name: MI.steerIntoTurn,
    })
    expect(item).not.toHaveAttribute("aria-disabled", "true")
    await user.click(item)
    await waitFor(() =>
      expect(onSteer).toHaveBeenCalledWith("match this mock", [
        { type: "text", text: "match this mock" },
        stagedImageBlock,
      ])
    )
    // Confirmed: the draft clears like any successful steer.
    await waitFor(() =>
      expect(serializeDocToText(editor.state.doc)).not.toContain(
        "match this mock"
      )
    )
  })

  it("defaults to the pull copy when no channel is declared", async () => {
    // The weaker promise is the default: a call site that wires `onSteer` but
    // forgets `steerChannel` must understate delivery, never claim an insert.
    const editor = await mountPrompting({
      onSteer: vi.fn(),
      steerChannel: undefined,
    })
    typeDraft(editor, "no channel declared")
    await waitFor(() =>
      expect(screen.getByLabelText(MI.steerAsNote)).toBeInTheDocument()
    )
    expect(screen.queryByLabelText(MI.steerIntoTurn)).toBeNull()
    // The menu item, not just the trigger: they read from `steerChannel`
    // independently, so a default that leaked into only one of them would
    // still promise an insert somewhere.
    await userEvent.setup().click(screen.getByLabelText(MI.steerAsNote))
    expect(
      await screen.findByRole("menuitem", { name: MI.steerAsNote })
    ).toBeInTheDocument()
    expect(
      screen.queryByRole("menuitem", { name: MI.steerIntoTurn })
    ).toBeNull()
  })

  it("names the note, not an insert, when a pull send fails", async () => {
    // The failure toast is the last place the pull channel could overpromise:
    // "couldn't insert into the current turn" would describe a delivery this
    // session never attempted.
    const user = userEvent.setup()
    const { isNoActiveTurnRejection } = await import("@/lib/turn-busy")
    vi.mocked(isNoActiveTurnRejection).mockReturnValue(false)
    const onSteer = vi.fn().mockRejectedValue(new Error("boom"))
    const editor = await mountPrompting({ onSteer, steerChannel: "pull" })
    typeDraft(editor, "keep me")
    await waitFor(() =>
      expect(screen.getByLabelText(MI.steerAsNote)).toBeInTheDocument()
    )

    await user.click(screen.getByLabelText(MI.steerAsNote))
    await user.click(
      await screen.findByRole("menuitem", { name: MI.steerAsNote })
    )

    await waitFor(() =>
      expect(vi.mocked(toast.error)).toHaveBeenCalledWith(
        MI.steerNoteFailed,
        expect.anything()
      )
    )
    // Exactly one toast: raising the insert copy alongside the note copy is
    // the same overpromise, just louder.
    expect(vi.mocked(toast.error)).toHaveBeenCalledTimes(1)
    // Same draft policy as native: a real failure keeps the text for retry.
    expect(serializeDocToText(editor.state.doc)).toContain("keep me")
  })

  it("steers an image-only draft with the attachment summary as the note", async () => {
    // No prose to record, so the note falls back to the draft's display text
    // (what the queue chip would have shown) while the wire still carries the
    // real image block.
    const user = userEvent.setup()
    attachmentsOverride.current = {
      attachments: [stagedImage],
      imagePromptBlocks: () => [stagedImageBlock],
    }
    const onSteer = vi.fn().mockResolvedValue(undefined)
    await mountPrompting({ onSteer })
    await waitFor(() =>
      expect(screen.getByLabelText(MI.steerIntoTurn)).toBeInTheDocument()
    )

    await user.click(screen.getByLabelText(MI.steerIntoTurn))
    await user.click(
      await screen.findByRole("menuitem", { name: MI.steerIntoTurn })
    )
    await waitFor(() =>
      expect(onSteer).toHaveBeenCalledWith("Attached 1 attachment", [
        stagedImageBlock,
      ])
    )
  })

  it("blocks steering while an image upload is still settling", async () => {
    // Same guard as a plain send: an unsettled upload has no server-side uri
    // to hydrate from. The gate must be its own honest toast — the enqueue
    // fallback would otherwise ship a bytes-less marker block.
    const user = userEvent.setup()
    const { toast } = await import("sonner")
    attachmentsOverride.current = {
      attachments: [{ ...stagedImage, uploading: true }],
      hasUploadingImage: true,
      imagePromptBlocks: () => [stagedImageBlock],
    }
    const onSteer = vi.fn()
    const editor = await mountPrompting({ onSteer })
    typeDraft(editor, "wait for it")
    await waitFor(() =>
      expect(screen.getByLabelText(MI.steerIntoTurn)).toBeInTheDocument()
    )

    await user.click(screen.getByLabelText(MI.steerIntoTurn))
    await user.click(
      await screen.findByRole("menuitem", { name: MI.steerIntoTurn })
    )
    expect(onSteer).not.toHaveBeenCalled()
    expect(vi.mocked(toast.error)).toHaveBeenCalledWith(
      enMessages.Folder.chat.messageInput.attachUploadInProgress
    )
    // Draft and attachment stay put for the retry.
    expect(serializeDocToText(editor.state.doc)).toContain("wait for it")
  })

  it("queues the attachment too when the blocks steer is rejected", async () => {
    // The load-bearing half of "attachments are never silently dropped": the
    // backend rejects a blocks-bearing note on the pull path with
    // NoActiveTurn, and this fallback has to re-route the WHOLE draft — image
    // included — not just the prose.
    const user = userEvent.setup()
    const { isNoActiveTurnRejection } = await import("@/lib/turn-busy")
    vi.mocked(isNoActiveTurnRejection).mockReturnValue(true)
    attachmentsOverride.current = {
      attachments: [stagedImage],
      imagePromptBlocks: () => [stagedImageBlock],
    }
    const onSteer = vi.fn().mockRejectedValue(new Error("no active turn"))
    const onEnqueue = vi.fn()
    const editor = await mountPrompting({
      onSteer,
      onEnqueue,
      steerChannel: "pull",
    })
    typeDraft(editor, "late note")
    await waitFor(() =>
      expect(screen.getByLabelText(MI.steerAsNote)).toBeInTheDocument()
    )

    await user.click(screen.getByLabelText(MI.steerAsNote))
    await user.click(
      await screen.findByRole("menuitem", { name: MI.steerAsNote })
    )

    await waitFor(() => expect(onEnqueue).toHaveBeenCalled())
    const [draft] = onEnqueue.mock.calls[0]
    expect(draft.blocks).toEqual([
      { type: "text", text: "late note" },
      stagedImageBlock,
    ])
    await waitFor(() =>
      expect(serializeDocToText(editor.state.doc)).not.toContain("late note")
    )
  })

  it("labels the mid-turn action honestly on the pull channel", async () => {
    // A pull-tool session gets the same split, but its action must never
    // promise an instant insert: the note is recorded as waiting and read on
    // the agent's next check, so the copy says exactly that.
    const user = userEvent.setup()
    const onSteer = vi.fn().mockResolvedValue(undefined)
    const editor = await mountPrompting({ onSteer, steerChannel: "pull" })
    typeDraft(editor, "check the tests")
    await waitFor(() =>
      expect(screen.getByLabelText(MI.steerAsNote)).toBeInTheDocument()
    )
    expect(screen.queryByLabelText(MI.steerIntoTurn)).toBeNull()

    // The action itself rides the same steer path — only the copy differs.
    await user.click(screen.getByLabelText(MI.steerAsNote))
    await user.click(
      await screen.findByRole("menuitem", { name: MI.steerAsNote })
    )
    await waitFor(() =>
      expect(onSteer).toHaveBeenCalledWith("check the tests", undefined)
    )
    await waitFor(() =>
      expect(serializeDocToText(editor.state.doc)).not.toContain(
        "check the tests"
      )
    )
  })
})

describe("MessageInput right-click token selection", () => {
  afterEach(() => {
    cleanup()
    composerHandle.current = null
  })

  /**
   * The custom radix menu only replaces the browser's own where the async
   * clipboard read exists (a secure context). jsdom has neither, so each mode is
   * set up here rather than inherited from whatever ran before.
   */
  function setClipboardRead(supported: boolean) {
    Object.defineProperty(navigator, "clipboard", {
      configurable: true,
      value: supported
        ? { readText: async () => "", writeText: async () => {} }
        : undefined,
    })
  }

  async function mountWithEditor({ clipboardRead = true } = {}) {
    setClipboardRead(clipboardRead)
    renderInput({})
    await waitFor(
      () => expect(composerHandle.current?.getEditor()).toBeTruthy(),
      { timeout: 5000 }
    )
    const editor = composerHandle.current?.getEditor()
    if (!editor) throw new Error("composer editor not mounted")
    return editor
  }

  /** Seed the draft and drop a collapsed caret at `caret`. */
  function seed(editor: Editor, text: string, caret: number) {
    act(() => {
      editor.commands.setContent(text)
      editor.commands.setTextSelection(caret)
    })
  }

  /** The editing surface the right click lands on. jsdom has no layout, so
   *  hit-testing declines and the caret above is what the menu resolves. */
  function editingSurface(): HTMLElement {
    const surface = document.querySelector<HTMLElement>(".ProseMirror")
    if (!surface) throw new Error("composer editing surface not mounted")
    return surface
  }

  function selectedText(editor: Editor): string {
    const { from, to } = editor.state.selection
    return editor.state.doc.textBetween(from, to)
  }

  it("leaves an empty box on its one line under its right-click menu", async () => {
    await mountWithEditor()
    const shape = () =>
      document
        .querySelector("[data-composer-shape]")!
        .getAttribute("data-composer-shape")
    act(() => composerHandle.current!.focus())
    fireEvent.contextMenu(editingSurface(), { clientX: 40, clientY: 12 })
    const item = await screen.findByRole("menuitem", { name: "Select all" })
    // The menu takes the focus: nothing for one line to make room for.
    act(() => item.focus())
    act(() => (editingSurface() as HTMLElement).blur())
    expect(shape()).toBe("line")
    fireEvent.keyDown(item, { key: "Escape" })
    await waitFor(() =>
      expect(screen.queryByRole("menuitem", { name: "Select all" })).toBeNull()
    )
    expect(shape()).toBe("line")
  })

  it("leaves a finger's long press to the system", async () => {
    const editor = await mountWithEditor()
    seed(editor, "ping adam@example.com today", 8)
    const at = { clientX: 40, clientY: 12 }

    firePointer(editingSurface(), "pointerdown", "touch")
    // Not prevented, or Android would leave its own bubble out; and what is
    // selected stays as the system has it.
    expect(fireEvent.contextMenu(editingSurface(), at)).toBe(true)
    expect(screen.queryByRole("menuitem", { name: "Select all" })).toBeNull()
    expect(selectedText(editor)).toBe("")

    firePointer(editingSurface(), "pointerdown", "mouse")
    expect(fireEvent.contextMenu(editingSurface(), at)).toBe(false)
    await screen.findByRole("menuitem", { name: "Select all" })
    expect(selectedText(editor)).toBe("adam@example.com")
  })

  it("selects the address under the pointer and offers to write to it", async () => {
    const editor = await mountWithEditor()
    seed(editor, "ping adam@example.com today", 8)

    fireEvent.contextMenu(editingSurface(), { clientX: 40, clientY: 12 })

    await screen.findByRole("menuitem", { name: "Send email" })
    expect(selectedText(editor)).toBe("adam@example.com")
    // Copy is live off the same right click — before this it needed the user to
    // highlight the address by hand.
    expect(screen.getByRole("menuitem", { name: "Copy" })).not.toHaveAttribute(
      "data-disabled"
    )
  })

  it("opens a schemeless link through the shared opener", async () => {
    const editor = await mountWithEditor()
    seed(editor, "see example.com/docs later", 8)

    fireEvent.contextMenu(editingSurface(), { clientX: 40, clientY: 12 })

    const open = await screen.findByRole("menuitem", { name: "Open link" })
    expect(selectedText(editor)).toBe("example.com/docs")

    // No built-in browser here (web mode, no capability answer), so the link
    // decision resolves to the system browser — `window.open` in web mode.
    const windowOpen = vi.spyOn(window, "open").mockReturnValue(null)
    try {
      fireEvent.click(open)
      await waitFor(() =>
        expect(windowOpen).toHaveBeenCalledWith(
          "https://example.com/docs",
          "_blank",
          "noreferrer"
        )
      )
    } finally {
      windowOpen.mockRestore()
    }
  })

  it("selects a plain word without inventing an action for it", async () => {
    const editor = await mountWithEditor()
    seed(editor, "refactor the parser today", 16)

    fireEvent.contextMenu(editingSurface(), { clientX: 40, clientY: 12 })

    await screen.findByRole("menuitem", { name: "Copy" })
    expect(selectedText(editor)).toBe("parser")
    expect(screen.queryByRole("menuitem", { name: "Open link" })).toBeNull()
    expect(screen.queryByRole("menuitem", { name: "Send email" })).toBeNull()
  })

  it("leaves a hand-made selection alone and acts on that", async () => {
    const editor = await mountWithEditor()
    seed(editor, "ping adam@example.com today", 1)
    act(() => {
      editor.commands.setTextSelection({ from: 6, to: 22 })
    })

    fireEvent.contextMenu(editingSurface(), { clientX: 40, clientY: 12 })

    // A click inside a live selection neither re-selects nor collapses it, and
    // the address it holds still gets its own row.
    await screen.findByRole("menuitem", { name: "Send email" })
    expect(selectedText(editor)).toBe("adam@example.com")
  })

  it("still picks the token up where the native menu takes over", async () => {
    const editor = await mountWithEditor({ clipboardRead: false })
    seed(editor, "ping adam@example.com today", 8)

    fireEvent.contextMenu(editingSurface(), { clientX: 40, clientY: 12 })

    // No custom menu in a non-secure context — the browser's own is left to
    // appear — but it now opens over a selected address instead of a caret.
    expect(screen.queryByRole("menuitem", { name: "Copy" })).toBeNull()
    expect(selectedText(editor)).toBe("adam@example.com")
  })
})

describe("MessageInput prompt history", () => {
  async function mountWithHistory(
    history: string[],
    props: Partial<React.ComponentProps<typeof MessageInput>> = {}
  ) {
    renderInput({ getSentHistory: () => history, ...props })
    await waitFor(
      () => expect(composerHandle.current?.getEditor()).toBeTruthy(),
      { timeout: 5000 }
    )
    const handle = composerHandle.current
    const editor = handle?.getEditor()
    if (!handle || !editor) throw new Error("composer editor not mounted")
    return { handle, editor }
  }

  function press(editor: Editor, key: string) {
    act(() => {
      ;(editor.view.dom as HTMLElement).dispatchEvent(
        new KeyboardEvent("keydown", { key, bubbles: true, cancelable: true })
      )
    })
  }

  it("recalls sent prompts on Up and restores the draft on Down", async () => {
    const { handle, editor } = await mountWithHistory(["first", "latest"])

    act(() => handle.setText("my draft"))
    act(() => editor.commands.focus("start"))
    press(editor, "ArrowUp")
    expect(handle.getText()).toBe("latest")

    act(() => editor.commands.focus("start"))
    press(editor, "ArrowUp")
    expect(handle.getText()).toBe("first")

    act(() => editor.commands.focus("end"))
    press(editor, "ArrowDown")
    expect(handle.getText()).toBe("latest")

    // Past the newest entry the original draft comes back.
    act(() => editor.commands.focus("end"))
    press(editor, "ArrowDown")
    expect(handle.getText()).toBe("my draft")
  })

  it("recalls into an empty composer, where the caret is at both edges", async () => {
    const { handle, editor } = await mountWithHistory(["first", "latest"])

    // The common case: nothing typed yet. Down must still fall through (there
    // is nothing recalled to move forward from), Up must recall.
    press(editor, "ArrowDown")
    expect(handle.getText()).toBe("")
    press(editor, "ArrowUp")
    expect(handle.getText()).toBe("latest")
  })

  it("persists the draft the first recall replaces", async () => {
    // The stash that ArrowDown restores lives only in memory, and the draft
    // save is debounced: a recall that lands inside that window must flush the
    // typed draft rather than let the timer write the RECALLED prompt over it
    // (a tab switch from there would lose what the user typed).
    const draftKey = "test:history-recall-draft"
    clearMessageInputDraftV2(draftKey)
    const { handle, editor } = await mountWithHistory(["first", "latest"], {
      draftStorageKey: draftKey,
    })

    act(() => editor.commands.insertContent("my draft"))
    act(() => editor.commands.focus("start"))
    press(editor, "ArrowUp")
    expect(handle.getText()).toBe("latest")

    // Past the debounce: whatever was going to be written has been written.
    await act(async () => {
      await new Promise((resolve) => setTimeout(resolve, 350))
    })
    const stored = loadMessageInputDraftV2(draftKey)
    expect(JSON.stringify(stored)).toContain("my draft")
    expect(JSON.stringify(stored)).not.toContain("latest")
    clearMessageInputDraftV2(draftKey)
  })

  it("editing a recalled prompt leaves history mode", async () => {
    const { handle, editor } = await mountWithHistory(["first", "latest"])

    act(() => editor.commands.focus("start"))
    press(editor, "ArrowUp")
    expect(handle.getText()).toBe("latest")

    // Type into the recalled entry, then Down must NOT be treated as "newer"
    // past the newest — history mode ended with the edit.
    act(() => editor.commands.focus("end"))
    act(() => editor.commands.insertContent(" edited"))
    expect(handle.getText()).toBe("latest edited")
    act(() => editor.commands.focus("end"))
    press(editor, "ArrowDown")
    expect(handle.getText()).toBe("latest edited")
  })

  it("does nothing on Up when the session has no history", async () => {
    const { handle, editor } = await mountWithHistory([])

    act(() => handle.setText("my draft"))
    act(() => editor.commands.focus("start"))
    press(editor, "ArrowUp")
    expect(handle.getText()).toBe("my draft")
  })

  it("steps on the edge and lands on the edge it travelled from", async () => {
    const { handle, editor } = await mountWithHistory([
      "first",
      "older\nmulti\nline",
      "newest\nmulti\nline",
    ])

    act(() => handle.setText("DRAFT"))
    act(() => editor.commands.focus("start"))
    press(editor, "ArrowUp")
    expect(handle.getText()).toBe("newest\nmulti\nline")

    // Recalling lands at the TOP, so the same key keeps going older without the
    // caret having to be walked anywhere.
    press(editor, "ArrowUp")
    expect(handle.getText()).toBe("older\nmulti\nline")
    press(editor, "ArrowUp")
    expect(handle.getText()).toBe("first")

    // Turning around means walking to the bottom edge first — until it gets
    // there the caret is the editor's, not the history's. (jsdom has no native
    // caret movement, so that walk is simulated with focus("end").)
    act(() => editor.commands.focus("end"))
    press(editor, "ArrowDown")
    expect(handle.getText()).toBe("older\nmulti\nline")
    press(editor, "ArrowDown")
    expect(handle.getText()).toBe("newest\nmulti\nline")
    press(editor, "ArrowDown")
    expect(handle.getText()).toBe("DRAFT")
  })

  it("does not switch prompts while the caret is inside a multi-line entry", async () => {
    const { handle, editor } = await mountWithHistory([
      "older",
      "newest\nmulti\nline",
    ])

    act(() => editor.commands.focus("start"))
    press(editor, "ArrowUp")
    expect(handle.getText()).toBe("newest\nmulti\nline")

    // The caret is at the TOP, so Down belongs to the caret, not the history
    // (jsdom has no native caret movement, so the observable is "no recall").
    press(editor, "ArrowDown")
    expect(handle.getText()).toBe("newest\nmulti\nline")
  })

  it("leaves the arrows to the caret while editing a queued message", async () => {
    const { handle, editor } = await mountWithHistory(["older", "newest"], {
      isEditingQueueItem: true,
    })

    act(() => handle.setText("queued edit"))
    act(() => editor.commands.focus("start"))
    press(editor, "ArrowUp")

    // A recall here would replace the queued message being edited.
    expect(handle.getText()).toBe("queued edit")
  })
})

/**
 * The composer box is a flex column: editor on top, action row pinned under
 * it. On mobile web the editor was collapsing to 0px, which floated the add /
 * agent / stop controls to the TOP of the box and left the rest of it as blank
 * dead space that could not be focused (#746).
 *
 * jsdom cannot measure any of that, so these lock the declared contract the
 * geometry rests on. Real pixel behaviour is covered by the manual pass in the
 * PR description.
 */
describe("MessageInput composer box sizing (#746)", () => {
  afterEach(() => cleanup())

  // The box is a grid that sums its rows (`ComposerFrame`), so no row's
  // height comes from flex free space — what #746 was: an engine that hands a
  // min-height-only flex column's children none left the editor at 0px.
  it("lays the box out on a grid whose rows sum to its height", async () => {
    const { container } = renderInput({})
    await waitFor(() =>
      expect(container.querySelector('[role="textbox"]')).not.toBeNull()
    )
    const chrome = container.querySelector(".codeg-composer-chrome")!
    const frame = chrome.querySelector("[data-composer-shape]")!
    const grid = frame.firstElementChild as HTMLElement
    expect(grid.className.split(/\s+/)).toContain("grid")
    expect(grid.style.gridTemplateAreas).toContain("editor")
    const editorRoot = chrome.querySelector(".codeg-composer")!
    expect(editorRoot.className.split(/\s+/)).not.toContain("flex-1")
  })

  // No floor, open or not: the box is as tall as its rows (as the
  // assistant's box), so nothing is left to free space.
  it("states no height floor on the box or the editor", async () => {
    const { container } = renderInput({
      isEditingQueueItem: true,
      editingItemId: "q1",
      editingDraftText: "",
      onSaveQueueEdit: vi.fn(),
      onCancelQueueEdit: vi.fn(),
    })
    await waitFor(() =>
      expect(container.querySelector('[role="textbox"]')).not.toBeNull()
    )
    const chrome = container.querySelector(".codeg-composer-chrome")!
    expect(chrome.querySelector("[data-composer-shape]")).toHaveAttribute(
      "data-composer-shape",
      "open"
    )
    const editorRoot = chrome.querySelector(".codeg-composer")!
    expect(chrome.className).not.toMatch(/(^|\s)min-h-/)
    expect(editorRoot.className).not.toMatch(/(^|\s)min-h-(?!0\b)/)
  })

  it("puts the action buttons after the editor, in the send cell", async () => {
    const { container } = renderInput({ isPrompting: true, onCancel: vi.fn() })
    await waitFor(() =>
      expect(container.querySelector('[role="textbox"]')).not.toBeNull()
    )
    const chrome = container.querySelector(".codeg-composer-chrome")!
    const editorRoot = chrome.querySelector(".codeg-composer")!
    const stop = chrome.querySelector(
      `button[title="${enMessages.Folder.chat.messageInput.cancel}"]`
    ) as HTMLElement
    expect(stop).not.toBeNull()
    const cell = stop.closest<HTMLElement>("[style*='grid-area']")!
    expect(cell.style.gridArea).toContain("send")
    expect(
      editorRoot.compareDocumentPosition(stop) &
        Node.DOCUMENT_POSITION_FOLLOWING
    ).toBeTruthy()
  })
})

describe("MessageInput one line ⇄ open", () => {
  afterEach(() => {
    cleanup()
    dictation.current = null
    folderPickerVisible.mockReturnValue(false)
  })

  const shapeOf = (container: HTMLElement) =>
    container
      .querySelector("[data-composer-shape]")!
      .getAttribute("data-composer-shape")
  const addButton = (container: HTMLElement) =>
    container.querySelector<HTMLElement>("[style*='grid-area: plus'] button")

  it("folds to one line while empty and unfocused, with the + still there", async () => {
    const { container } = renderInput({})
    await waitFor(() =>
      expect(composerHandle.current?.getEditor()).toBeTruthy()
    )
    expect(shapeOf(container)).toBe("line")
    expect(addButton(container)).not.toBeNull()
    // The assistant's box's measure: the one line's text padding.
    const editorRoot = container.querySelector(".codeg-composer")!
    expect(editorRoot.className).toContain(COMPOSER_TEXT_LINE)
    expect(container.querySelector(".codeg-composer-pill")).not.toBeNull()
  })

  it("stays one line on focus and with a short text, as the assistant's box", async () => {
    const { container } = renderInput({})
    await waitFor(() =>
      expect(composerHandle.current?.getEditor()).toBeTruthy()
    )
    const editorDom = composerHandle.current!.getEditor()!.view.dom
    const handle = composerHandle.current!
    act(() => handle.focus())
    act(() => handle.insertTextAtCursor("draft"))
    expect(shapeOf(container)).toBe("line")
    act(() => (document.activeElement as HTMLElement | null)?.blur())
    expect(shapeOf(container)).toBe("line")
    expect(composerHandle.current!.getEditor()!.view.dom).toBe(editorDom)
  })

  it("opens for a queued message being edited, the text's padding the open one", async () => {
    const { container } = renderInput({
      isEditingQueueItem: true,
      editingItemId: "q1",
      editingDraftText: "",
      onSaveQueueEdit: vi.fn(),
      onCancelQueueEdit: vi.fn(),
    })
    await waitFor(() =>
      expect(composerHandle.current?.getEditor()).toBeTruthy()
    )
    expect(shapeOf(container)).toBe("open")
    const editorRoot = container.querySelector(".codeg-composer")!
    expect(editorRoot.className).toContain(COMPOSER_TEXT_OPEN)
  })

  it("has the connection's chip below the box, once the agent has two", async () => {
    folderPickerVisible.mockReturnValue(true)
    const picker = {
      onSelect: vi.fn(),
      locked: false,
      error: null,
      noneEnabled: false,
    }
    const { container, rerender } = renderInput({
      agentType: "claude_code",
      agentPicker: picker,
    })
    await waitFor(() =>
      expect(composerHandle.current?.getEditor()).toBeTruthy()
    )
    expect(screen.queryByTestId("source-chip")).toBeNull()

    const withSource = () => (
      <NextIntlClientProvider locale="en" messages={enMessages}>
        <MessageInput
          onSend={vi.fn()}
          promptCapabilities={CAPS}
          agentType="claude_code"
          agentPicker={{
            ...picker,
            source: {
              conversationId: null,
              value: "claude_code@work",
              next: null,
              nextGone: null,
              reason: { type: "by_hand" },
              gone: null,
              stays: false,
              limits: null,
              locked: false,
              onPick: vi.fn(),
            },
            sourceBlocked: true,
          }}
        />
      </NextIntlClientProvider>
    )
    rerender(withSource())
    const chip = screen.getByTestId("source-chip")
    expect(chip).toHaveTextContent("claude_code@work")
    expect(chip).toHaveAttribute("data-blocked", "true")
    expect(
      container.querySelector("[data-composer-shape]")!.contains(chip)
    ).toBe(false)
    expect(chip).toHaveAttribute("data-locked", "false")

    // What is dictated goes to the one it was begun with.
    dictation.current = fakeVoice({ phase: "recording" })
    rerender(withSource())
    expect(chip).toHaveAttribute("data-locked", "true")
  })

  it("has no figures of the session before for another agent picked", async () => {
    folderPickerVisible.mockReturnValue(true)
    const next = {
      inUse: "codex" as const,
      notReady: [],
      shown: null,
      pending: null,
      panel: null,
      onOpenChange: vi.fn(),
    }
    const input = (pending: { carried: null; mode: null } | null) => (
      <NextIntlClientProvider locale="en" messages={enMessages}>
        <MessageInput
          onSend={vi.fn()}
          promptCapabilities={CAPS}
          agentType={pending ? "pi" : "codex"}
          agentPicker={{
            onSelect: vi.fn(),
            locked: false,
            error: null,
            noneEnabled: false,
            next: { ...next, pending },
          }}
        />
      </NextIntlClientProvider>
    )
    const { rerender } = render(input(null))
    expect(screen.getByTestId("context-usage")).toBeInTheDocument()
    rerender(input({ carried: null, mode: null }))
    expect(screen.queryByTestId("context-usage")).toBeNull()
  })

  it("sits the settings chip between the extension buttons and send", async () => {
    const { container } = renderInput({
      configOptions: [AUTO_APPROVE_OPTION],
      onConfigOptionChange: vi.fn(),
    })
    await waitFor(() =>
      expect(composerHandle.current?.getEditor()).toBeTruthy()
    )
    const slot = container.querySelector<HTMLElement>(
      '[data-slot="settings-slot"]'
    )!
    expect(slot.style.gridArea).toContain("capsule")
    const send = container.querySelector<HTMLElement>(
      "[style*='grid-area: send']"
    )!
    expect(
      slot.compareDocumentPosition(send) & Node.DOCUMENT_POSITION_FOLLOWING
    ).toBeTruthy()
  })
})

describe("MessageInput voice input", () => {
  beforeEach(() => {
    vi.spyOn(HTMLCanvasElement.prototype, "getContext").mockReturnValue(null)
  })
  afterEach(() => {
    cleanup()
    dictation.current = null
    composerHandle.current = null
    vi.restoreAllMocks()
  })

  const MI = enMessages.Folder.chat.messageInput

  async function mount(
    props: Partial<React.ComponentProps<typeof MessageInput>> = {}
  ) {
    const tree = () => (
      <NextIntlClientProvider locale="en" messages={enMessages}>
        <MessageInput
          onSend={vi.fn()}
          promptCapabilities={CAPS}
          configOptions={[AUTO_APPROVE_OPTION]}
          {...props}
        />
      </NextIntlClientProvider>
    )
    const { container, rerender } = render(tree())
    await waitFor(() =>
      expect(composerHandle.current?.getEditor()).toBeTruthy()
    )
    const frame = container.querySelector<HTMLElement>("[data-composer-shape]")!
    return {
      frame,
      show: (voice: ComposerVoice | null) => {
        dictation.current = voice
        rerender(tree())
      },
      shape: () => frame.getAttribute("data-composer-shape"),
      areas: () =>
        (frame.firstElementChild as HTMLElement).style.gridTemplateAreas,
      /** The parts there are, in the order they come. */
      parts: () =>
        Array.from(frame.firstElementChild!.children).map(
          (part) => (part as HTMLElement).style.gridArea.split(" ")[0]
        ),
    }
  }

  it("shows nothing of it while it is off", async () => {
    const { parts, shape } = await mount()
    expect(shape()).toBe("line")
    expect(parts()).toEqual(["editor", "plus", "ext", "capsule", "send"])
  })

  it("has the microphone left of send, in either shape", async () => {
    dictation.current = fakeVoice()
    const { parts, shape, areas, frame } = await mount()
    const all = ["editor", "plus", "ext", "capsule", "mic", "send"]
    act(() => composerHandle.current!.insertTextAtCursor("typed"))
    expect(shape()).toBe("line")
    expect(parts()).toEqual(all)
    expect(areas()).toContain("capsule mic send")
    expect(
      frame.querySelector("[style*='grid-area: mic'] button")
    ).not.toBeNull()
    cleanup()

    const open = await mount({
      isEditingQueueItem: true,
      editingItemId: "q1",
      editingDraftText: "",
      onSaveQueueEdit: vi.fn(),
      onCancelQueueEdit: vi.fn(),
    })
    expect(open.shape()).toBe("open")
    expect(open.parts()).toEqual(all)
    expect(open.areas()).toContain("capsule mic send")
  })

  it("has the microphone in send's place while there is nothing to send", async () => {
    dictation.current = fakeVoice()
    const { parts } = await mount({ promptSuggestion: "Run the tests" })
    const empty = ["editor", "plus", "ext", "capsule", "mic"]
    // A suggested reply is not in the box yet.
    expect(screen.getByText("Run the tests")).toBeInTheDocument()
    expect(parts()).toEqual(empty)
    act(() => composerHandle.current!.insertTextAtCursor("typed"))
    expect(screen.getByTitle(MI.send)).toBeEnabled()
    act(() => composerHandle.current!.clear())
    expect(parts()).toEqual(empty)
    fireEvent.paste(composerHandle.current!.getEditor()!.view.dom, {
      clipboardData: {
        files: [new File(["x"], "a.png", { type: "image/png" })],
        items: [],
        types: ["Files"],
        getData: () => "",
      },
    })
    await waitFor(() => expect(screen.getByTitle(MI.send)).toBeEnabled())
  })

  it("gives the buttons' row to the bar while dictating, all but send", async () => {
    dictation.current = fakeVoice()
    const { show, parts, shape, areas, frame } = await mount()
    const handle = composerHandle.current!
    const editorDom = handle.getEditor()!.view.dom
    act(() => handle.insertTextAtCursor("typed"))

    for (const phase of ["recording", "transcribing", "error"] as const) {
      show(fakeVoice({ phase }))
      expect(shape()).toBe("open")
      expect(parts()).toEqual(["editor", "voice", "send"])
      expect(areas()).toContain('"voice voice voice voice send"')
      const bar = frame.querySelector("[data-voice-phase]")!
      expect(bar).toHaveAttribute("data-voice-phase", phase)
      // What Escape is the bar's in.
      expect(bar.closest(".codeg-composer-chrome")).not.toBeNull()
    }
    // The same editor, with what is in it.
    expect(handle.getEditor()!.view.dom).toBe(editorDom)

    show(fakeVoice())
    expect(shape()).toBe("line")
    expect(editorDom.isConnected).toBe(true)
    expect(handle.getText()).toBe("typed")
  })

  it("can send while dictating into an empty box", async () => {
    dictation.current = fakeVoice()
    const { show } = await mount()
    expect(screen.queryByTitle(MI.send)).toBeNull()
    show(fakeVoice({ phase: "recording" }))
    expect(screen.getByTitle(MI.send)).toBeEnabled()
    // The send is under way: not a second one, and nothing changed under it.
    show(fakeVoice({ phase: "transcribing", sendPending: true }))
    expect(screen.getByTitle(MI.send)).toBeDisabled()
    await waitFor(() =>
      expect(composerHandle.current!.getEditor()!.isEditable).toBe(false)
    )
    // Nothing is to come any more.
    show(fakeVoice({ phase: "error", canRetry: true }))
    expect(screen.queryByTitle(MI.send)).toBeNull()
  })

  it("offers to queue mid-turn while dictating, where a text would", async () => {
    const turn = { isPrompting: true, onCancel: vi.fn(), onEnqueue: vi.fn() }
    dictation.current = fakeVoice({ phase: "recording" })
    await mount({ ...turn, onSteer: vi.fn() })
    expect(screen.getByTitle(MI.cancel)).toBeInTheDocument()
    expect(screen.getByTitle(MI.queueMessage)).toBeEnabled()
    cleanup()

    await mount(turn)
    expect(screen.getByTitle(MI.cancel)).toBeInTheDocument()
    expect(screen.queryByTitle(MI.queueMessage)).toBeNull()
  })

  it("loads the engine as a finger goes to the text", async () => {
    const voice = fakeVoice()
    dictation.current = voice
    const onFocus = vi.fn()
    await mount({ onFocus })
    const dom = composerHandle.current!.getEditor()!.view.dom
    act(() => dom.focus())
    await waitFor(() => expect(onFocus).toHaveBeenCalled())
    expect(voice.prewarm).not.toHaveBeenCalled()

    act(() => dom.blur())
    vi.spyOn(window, "matchMedia").mockImplementation(
      (query) =>
        ({
          matches: query.includes("coarse"),
          media: query,
          addEventListener: () => {},
          removeEventListener: () => {},
        }) as unknown as MediaQueryList
    )
    act(() => dom.focus())
    await waitFor(() => expect(voice.prewarm).toHaveBeenCalled())
  })
})

describe("MessageInput folder data arriving after mount", () => {
  afterEach(() => {
    cleanup()
    folderPickerVisible.mockReturnValue(false)
  })

  it("keeps a block wrapper and the editable draft when the folder row appears", async () => {
    const input = (
      <NextIntlClientProvider locale="en" messages={enMessages}>
        <MessageInput onSend={vi.fn()} promptCapabilities={CAPS} />
      </NextIntlClientProvider>
    )
    const { container, rerender } = render(input)
    await waitFor(() =>
      expect(composerHandle.current?.getEditor()).toBeTruthy()
    )
    const handle = composerHandle.current!
    const editor = handle.getEditor()!
    const editorDom = editor.view.dom
    act(() => handle.insertTextAtCursor("keep this draft"))
    const chrome = container.querySelector(".codeg-composer-chrome")!
    const wrapper = chrome.parentElement!
    // jsdom has no layout engine, so it cannot reproduce the collapse; this
    // pins the class contract that avoids it. One class per negative
    // assertion: `not.toHaveClass(a, b)` passes as soon as either is missing.
    // Unattached, nothing may clip the chrome's outer focus ring.
    expect(wrapper).toHaveClass("block")
    expect(wrapper).not.toHaveClass("contents")
    expect(wrapper).not.toHaveClass("overflow-hidden")

    folderPickerVisible.mockReturnValue(true)
    rerender(
      <NextIntlClientProvider locale="en" messages={enMessages}>
        <MessageInput onSend={vi.fn()} promptCapabilities={CAPS} />
      </NextIntlClientProvider>
    )
    expect(chrome.parentElement).toBe(wrapper)
    expect(wrapper).toHaveClass("block", "overflow-hidden")
    expect(wrapper).not.toHaveClass("contents")
    expect(composerHandle.current!.getEditor()).toBe(editor)
    expect(editor.view.dom).toBe(editorDom)
    expect(handle.getText()).toBe("keep this draft")
    act(() => editor.commands.undo())
    expect(handle.getText()).toBe("")
  })
})

describe("MessageInput predicted follow-up prompt", () => {
  afterEach(() => cleanup())

  const HINT = enMessages.Folder.chat.messageInput.promptSuggestionHint
  const shownHint = (container: HTMLElement) =>
    container.querySelector<HTMLElement>("[data-prompt-suggestion]")

  async function mounted(
    props: Partial<React.ComponentProps<typeof MessageInput>>
  ) {
    const result = renderInput({ placeholder: "Send a message...", ...props })
    await waitFor(
      () =>
        expect(
          result.container.querySelector('[role="textbox"]')
        ).not.toBeNull(),
      { timeout: 5000 }
    )
    return result
  }

  const press = (key: string) => {
    const dom = composerHandle.current!.getEditor()!.view.dom as HTMLElement
    act(() => {
      dom.dispatchEvent(
        new KeyboardEvent("keydown", { key, bubbles: true, cancelable: true })
      )
    })
  }

  it("shows the suggestion with its Space hint in the placeholder's place, and fills it in on Space", async () => {
    const onSend = vi.fn()
    const { container } = await mounted({
      promptSuggestion: "Run the tests",
      onSend,
    })
    const hint = shownHint(container)!
    expect(hint).toHaveTextContent("Run the tests")
    expect(hint).toHaveTextContent(HINT)
    // No placeholder of its own under it, and no button for it.
    expect(
      container.querySelector('[data-placeholder="Send a message..."]')
    ).toBeNull()
    // The textbox keeps its own name; the suggestion is only the hint.
    expect(container.querySelector('[role="textbox"]')).toHaveAttribute(
      "aria-label",
      "Send a message..."
    )

    press(" ")
    expect(composerHandle.current!.getText()).toBe("Run the tests")
    // Filled, not sent: Send is now enabled for the user to press.
    expect(onSend).not.toHaveBeenCalled()
    const sendButton = container.querySelector<HTMLButtonElement>(
      `button[title="${enMessages.Folder.chat.messageInput.send}"]`
    )
    expect(sendButton).not.toBeDisabled()
    await waitFor(() => expect(shownHint(container)).toBeNull())

    // Cleared, it is back; text of one's own hides it.
    act(() => composerHandle.current!.clear())
    await waitFor(() => expect(shownHint(container)).not.toBeNull())
    act(() => composerHandle.current!.setText("my own words"))
    await waitFor(() => expect(shownHint(container)).toBeNull())
  })

  it("describes the editor with the suggestion and its key while it is shown", async () => {
    const { container } = await mounted({ promptSuggestion: "Run the tests" })
    const textbox = () =>
      container.querySelector<HTMLElement>('[role="textbox"]')!
    // The drawn hint is aria-hidden; the description is what is spoken.
    await waitFor(() =>
      expect(textbox().getAttribute("aria-describedby")).toBeTruthy()
    )
    const description = document.getElementById(
      textbox().getAttribute("aria-describedby")!
    )!
    expect(description).toHaveClass("sr-only")
    expect(description).toHaveTextContent(`Run the tests ${HINT}`)

    // Taken: no suggestion, no description.
    press(" ")
    await waitFor(() => expect(shownHint(container)).toBeNull())
    await waitFor(() =>
      expect(textbox()).not.toHaveAttribute("aria-describedby")
    )
  })

  it("opens the box for a suggestion of more than one line, until it is gone", async () => {
    const shape = (container: HTMLElement) =>
      container
        .querySelector("[data-composer-shape]")!
        .getAttribute("data-composer-shape")
    const { container, rerender } = await mounted({
      promptSuggestion: "Run the tests\nReport failures",
    })
    await waitFor(() => expect(shape(container)).toBe("open"))
    // Withdrawn: back on the one line.
    rerender(
      <NextIntlClientProvider locale="en" messages={enMessages}>
        <MessageInput
          onSend={vi.fn()}
          promptCapabilities={CAPS}
          placeholder="Send a message..."
          promptSuggestion={null}
        />
      </NextIntlClientProvider>
    )
    await waitFor(() => expect(shape(container)).toBe("line"))
    expect(shownHint(container)).toBeNull()
  })

  it("keeps a suggestion that fits on the one line", async () => {
    const { container } = await mounted({ promptSuggestion: "Run the tests" })
    expect(
      container
        .querySelector("[data-composer-shape]")!
        .getAttribute("data-composer-shape")
    ).toBe("line")
  })

  it("fills it in on Tab too", async () => {
    await mounted({ promptSuggestion: "Run the tests" })
    press("Tab")
    expect(composerHandle.current!.getText()).toBe("Run the tests")
  })

  it("does not offer it while a turn runs, while disabled, or while editing a queued message", async () => {
    for (const props of [
      { isPrompting: true, onCancel: vi.fn() },
      { disabled: true },
      { isEditingQueueItem: true },
    ]) {
      const { container, unmount } = await mounted({
        promptSuggestion: "Run the tests",
        ...props,
      })
      expect(shownHint(container)).toBeNull()
      press("Tab")
      press(" ")
      expect(composerHandle.current!.getText()).not.toBe("Run the tests")
      unmount()
    }
  })
})

// The tab store closes a draft tab only when it holds nothing. What a saved
// draft cannot show — typing still inside the save debounce, an image
// attachment (never saved) — the mounted composer reports itself.
describe("MessageInput live content for draft tidying", () => {
  const draftKey = "draft:live-content"
  afterEach(() => {
    cleanup()
    composerHandle.current = null
    clearMessageInputDraftV2(draftKey)
  })

  function tree(props: Partial<React.ComponentProps<typeof MessageInput>>) {
    return (
      <NextIntlClientProvider locale="en" messages={enMessages}>
        <MessageInput
          onSend={vi.fn()}
          promptCapabilities={CAPS}
          draftStorageKey={draftKey}
          {...props}
        />
      </NextIntlClientProvider>
    )
  }

  it("reports typed text and image attachments until the composer goes", async () => {
    const view = render(tree({}))
    await waitFor(
      () => expect(composerHandle.current?.getEditor()).toBeTruthy(),
      { timeout: 5000 }
    )
    const editor = composerHandle.current!.getEditor()!
    expect(hasLiveComposerContent(draftKey)).toBe(false)

    act(() => {
      editor.commands.insertContent("half a thought")
    })
    await waitFor(() => expect(hasLiveComposerContent(draftKey)).toBe(true))
    act(() => {
      editor.commands.clearContent(true)
    })
    await waitFor(() => expect(hasLiveComposerContent(draftKey)).toBe(false))

    // An image alone, no text.
    view.rerender(
      tree({
        injectContent: {
          handBack: [{ type: "image", data: "aGk=", mime_type: "image/png" }],
        },
      })
    )
    expect(await screen.findByAltText("image.png")).toBeInTheDocument()
    await waitFor(() => expect(hasLiveComposerContent(draftKey)).toBe(true))

    view.unmount()
    expect(hasLiveComposerContent(draftKey)).toBe(false)
  })

  // A dropped image is read before it shows: from the drop on, the draft
  // already counts as holding content, not only once the thumbnail commits.
  it("reports a file intake the moment it starts, before its content commits", async () => {
    const { container } = render(tree({}))
    await waitFor(
      () => expect(composerHandle.current?.getEditor()).toBeTruthy(),
      { timeout: 5000 }
    )
    const host = container.firstElementChild as HTMLElement
    const image = new File([new Uint8Array([137, 80, 78, 71])], "shot.png", {
      type: "image/png",
    })
    expect(hasLiveComposerContent(draftKey)).toBe(false)

    // Dispatched outside act(): React must not get to commit (and run the
    // composer's effects) before the assertion, as it would not in a browser.
    const drop = new Event("drop", { bubbles: true, cancelable: true })
    Object.defineProperty(drop, "dataTransfer", {
      value: { files: [image], types: ["Files"], items: [] },
    })
    host.dispatchEvent(drop)
    // Synchronously, with the file still being read.
    expect(screen.queryByAltText("shot.png")).toBeNull()
    expect(hasLiveComposerContent(draftKey)).toBe(true)

    expect(await screen.findByAltText("shot.png")).toBeInTheDocument()
    await waitFor(() => expect(hasLiveComposerContent(draftKey)).toBe(true))
  })

  describe("a context-menu paste", () => {
    let finishRead: ((text: string) => void) | null = null
    function setClipboard(readText: () => Promise<string>) {
      Object.defineProperty(navigator, "clipboard", {
        configurable: true,
        value: { readText, read: async () => [], writeText: async () => {} },
      })
    }
    async function openPasteItem() {
      render(tree({}))
      await waitFor(
        () => expect(composerHandle.current?.getEditor()).toBeTruthy(),
        { timeout: 5000 }
      )
      const surface = document.querySelector<HTMLElement>(".ProseMirror")!
      fireEvent.contextMenu(surface, { clientX: 40, clientY: 12 })
      return screen.findByRole("menuitem", { name: "Paste as plain text" })
    }

    it("counts as content on its way from the first clipboard read", async () => {
      setClipboard(
        () =>
          new Promise<string>((resolve) => {
            finishRead = resolve
          })
      )
      const paste = await openPasteItem()
      fireEvent.click(paste)
      // The read has not answered yet: nothing in the composer, but it counts.
      expect(hasLiveComposerContent(draftKey)).toBe(true)
      // An empty clipboard: nothing lands, and the mark goes with the paste.
      await act(async () => {
        finishRead?.("")
      })
      await waitFor(() => expect(hasLiveComposerContent(draftKey)).toBe(false))
    })

    describe("with files copied in Finder / Explorer", () => {
      afterEach(() => {
        attachmentsOverride.current = null
      })

      // jsdom has no `ClipboardEvent`, which ProseMirror's `pasteText` builds,
      // so the text paste itself is only observed being asked for.
      function spyOnTextPaste() {
        const view = composerHandle.current!.getEditor()!.view
        return vi.spyOn(view, "pasteText").mockImplementation(() => true)
      }

      it("attaches the files instead of pasting the names the text API sees", async () => {
        let attachedFiles = false
        const appendClipboardFiles = vi.fn(async () => {
          attachedFiles = true
          return true
        })
        attachmentsOverride.current = { appendClipboardFiles }
        setClipboard(async () => "bundle.zip")
        const paste = await openPasteItem()
        const pasteText = spyOnTextPaste()
        fireEvent.click(paste)
        await waitFor(() => expect(attachedFiles).toBe(true))
        await act(async () => {})
        expect(pasteText).not.toHaveBeenCalled()
      })

      it("still pastes the text when the clipboard holds no files", async () => {
        attachmentsOverride.current = {
          appendClipboardFiles: vi.fn(async () => false),
        }
        setClipboard(async () => "plain words")
        const paste = await openPasteItem()
        const pasteText = spyOnTextPaste()
        fireEvent.click(paste)
        await waitFor(() =>
          expect(pasteText).toHaveBeenCalledWith("plain words")
        )
      })
    })
  })

  // A pasted image the hook drops at once (here an empty one): the intake
  // starts and settles with nothing, and the mark set at its start goes.
  it("lets go of an intake that brought nothing", async () => {
    render(tree({}))
    await waitFor(
      () => expect(composerHandle.current?.getEditor()).toBeTruthy(),
      { timeout: 5000 }
    )
    const surface = document.querySelector<HTMLElement>(".ProseMirror")!
    const empty = new File([], "empty.png", { type: "image/png" })
    const paste = new Event("paste", { bubbles: true, cancelable: true })
    Object.defineProperty(paste, "clipboardData", {
      value: {
        files: [empty],
        items: [],
        types: ["Files"],
        getData: () => "",
      },
    })
    surface.dispatchEvent(paste)
    // The intake did start (and marked the draft at once)…
    expect(hasLiveComposerContent(draftKey)).toBe(true)
    // …and once it has settled with nothing, the mark goes.
    await waitFor(() => expect(hasLiveComposerContent(draftKey)).toBe(false))
  })

  // Started and settled before React renders (an intake begun outside an
  // event that finds nothing to do): `intakePending` reads false both times,
  // so only the revision makes the composer report again — without it, the
  // mark set at the start would protect a blank draft for good.
  it("lets go of an intake that started and settled within one render", async () => {
    render(tree({}))
    await waitFor(
      () => expect(composerHandle.current?.getEditor()).toBeTruthy(),
      { timeout: 5000 }
    )
    let markedAtStart = false
    act(() => {
      const settle = attachmentsCapture.current!.beginIntake()
      markedAtStart = hasLiveComposerContent(draftKey)
      settle()
    })
    expect(markedAtStart).toBe(true)
    await waitFor(() => expect(hasLiveComposerContent(draftKey)).toBe(false))
  })
})

describe("MessageInput on a phone", () => {
  afterEach(() => cleanup())

  function renderPhone(props: Partial<ComponentProps<typeof MessageInput>>) {
    return render(
      <NextIntlClientProvider locale="en" messages={enMessages}>
        <MobileUiProvider>
          <MessageInput onSend={vi.fn()} promptCapabilities={CAPS} {...props} />
        </MobileUiProvider>
      </NextIntlClientProvider>
    )
  }

  it("stays one line while typed in, the chip down to the agent's icon", async () => {
    const { container } = renderPhone({ configOptions: [MODEL_OPTION] })
    const textbox = await waitFor(() => {
      const el = container.querySelector<HTMLElement>('[role="textbox"]')
      expect(el).not.toBeNull()
      return el!
    })
    const shape = () =>
      container
        .querySelector("[data-composer-shape]")!
        .getAttribute("data-composer-shape")
    const summary = () =>
      screen
        .getByRole("button", { name: SETTINGS })
        .querySelector('[data-slot="settings-summary"]')
    expect(shape()).toBe("line")
    // Empty on one line: the model (and the effort) shown — focused or not.
    expect(summary()).not.toHaveAttribute("hidden")
    act(() => textbox.focus())
    fireEvent.focus(textbox)
    fireEvent.pointerDown(textbox)
    expect(summary()).not.toHaveAttribute("hidden")
    // Text in it: the chip keeps its name (every value) but shows none, and
    // the box its one line.
    act(() => composerHandle.current!.setText("hi"))
    await waitFor(() => expect(summary()).toHaveAttribute("hidden"))
    expect(shape()).toBe("line")
    expect(container.querySelector(".codeg-composer-pill")).not.toBeNull()
    // Empty again: shown again.
    act(() => composerHandle.current!.clear())
    await waitFor(() => expect(summary()).not.toHaveAttribute("hidden"))
  })

  it("keeps the chip to the agent's icon while a suggested reply is offered", async () => {
    const { container } = renderPhone({
      configOptions: [MODEL_OPTION],
      promptSuggestion: "Run the tests",
    })
    await waitFor(() =>
      expect(container.querySelector('[role="textbox"]')).not.toBeNull()
    )
    expect(container.querySelector("[data-prompt-suggestion]")).not.toBeNull()
    expect(
      screen
        .getByRole("button", { name: SETTINGS })
        .querySelector('[data-slot="settings-summary"]')
    ).toHaveAttribute("hidden")
  })
})
