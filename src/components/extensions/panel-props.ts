import type {
  ExtensionContributions,
  PanelContext,
  PanelPlacement,
  PanelView,
} from "@/lib/extensions/types.gen"

/**
 * What `<ExtensionPanelHost>` hands to a panel renderer (declarative or
 * frame). Frozen: the renderers' streams replace their files, not this.
 */
export interface ExtensionPanelRenderProps {
  /** The panel, its key, its current spec and state (from the store). */
  view: PanelView
  /** The extension it belongs to (instance, activation, title, media). */
  extension: ExtensionContributions
  /** Where it is shown: a workspace side panel tab or a full page. */
  placement: PanelPlacement
  /** The window's workspace folder and conversation, sent with requests. */
  context: PanelContext | null
  className?: string
}
