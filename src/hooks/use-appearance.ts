"use client"

import { useContext, useMemo } from "react"
import {
  AppearanceContext,
  ChatAnimationsContext,
} from "@/components/appearance-provider"
import {
  applyChatContentWidth,
  commitChatContentWidth,
  readChatContentWidth,
} from "@/lib/chat-content-width"
import { resolveFontStack } from "@/lib/font-presets"
import { DEFAULT_ISLAND_GAP, type IslandGap } from "@/lib/island-gap"
import type { DecorRun } from "@/lib/theme-decor"

export function useAppearance() {
  const ctx = useContext(AppearanceContext)
  if (!ctx) {
    throw new Error("useAppearance must be used within AppearanceProvider")
  }
  return ctx
}

/** 语义化包装：只关心主题色的调用点用这个 */
export function useThemeColor() {
  const { themeColor, setThemeColor } = useAppearance()
  return { themeColor, setThemeColor }
}

/** 语义化包装：只关心缩放档位的调用点用这个 */
export function useZoomLevel() {
  const { zoomLevel, setZoomLevel } = useAppearance()
  return { zoomLevel, setZoomLevel }
}

/** 聊天区域动画开关（设置页用）。 */
export function useChatAnimationsSetting() {
  const { chatAnimations, setChatAnimations } = useAppearance()
  return { chatAnimations, setChatAnimations }
}

/**
 * 聊天区域是否播放动画。供 JS 驱动的动画（平滑滚动等）读取；
 * 在 Provider 之外（测试、独立窗口）回退为开启，不抛错。读的是只装这一个布尔值的
 * ChatAnimationsContext，其它外观设置变化不会让这些热路径组件重渲染。
 */
export function useChatAnimationsEnabled(): boolean {
  return useContext(ChatAnimationsContext)
}

/**
 * 聊天内容宽度（100% 缩放下的 px）。拖拽手柄与外观设置页共用。在 Provider 之外
 * （测试、独立窗口）回退为直接读写 lib 层（同一份 localStorage / CSS 变量），不抛错。
 */
export function useChatContentWidth() {
  const ctx = useContext(AppearanceContext)
  return {
    chatContentWidth: ctx ? ctx.chatContentWidth : readChatContentWidth(),
    setChatContentWidth: ctx?.setChatContentWidth ?? commitChatContentWidth,
    previewChatContentWidth:
      ctx?.previewChatContentWidth ?? applyChatContentWidth,
    /** The stored width as of now, not as of the last render. */
    getChatContentWidth: ctx?.getChatContentWidth ?? readChatContentWidth,
  }
}

const noopSetIslandGap: (gap: IslandGap) => void = () => {}

/**
 * 工作区岛屿间距（工作区布局与外观设置页共用）。在 Provider 之外（测试、独立窗口）
 * 回退为紧凑、设置为空操作，不抛错。
 */
export function useIslandGap(): {
  islandGap: IslandGap
  setIslandGap: (gap: IslandGap) => void
} {
  const ctx = useContext(AppearanceContext)
  return {
    islandGap: ctx ? ctx.islandGap : DEFAULT_ISLAND_GAP,
    setIslandGap: ctx ? ctx.setIslandGap : noopSetIslandGap,
  }
}

/** 界面字体（普通组件）。stack 已解析，可直接用于 style 或 CSS 变量。 */
export function useUiFont() {
  const { uiFont, setUiFont } = useAppearance()
  return {
    uiFont,
    setUiFont,
    uiFontStack: resolveFontStack(uiFont.id, uiFont.custom, "sans"),
  }
}

/** 编辑器字体（Monaco）：含字号、连字与自动换行。stack 已解析。 */
export function useEditorFont() {
  const {
    editorFont,
    setEditorFont,
    editorFontSize,
    setEditorFontSize,
    editorLigatures,
    setEditorLigatures,
    editorWordWrap,
    setEditorWordWrap,
  } = useAppearance()
  return {
    editorFont,
    setEditorFont,
    editorFontStack: resolveFontStack(editorFont.id, editorFont.custom, "mono"),
    editorFontSize,
    setEditorFontSize,
    editorLigatures,
    setEditorLigatures,
    editorWordWrap,
    setEditorWordWrap,
  }
}

/** 终端字体（xterm）：含字号与连字。stack 已解析。 */
export function useTerminalFont() {
  const {
    terminalFont,
    setTerminalFont,
    terminalFontSize,
    setTerminalFontSize,
    terminalLigatures,
    setTerminalLigatures,
  } = useAppearance()
  return {
    terminalFont,
    setTerminalFont,
    terminalFontStack: resolveFontStack(
      terminalFont.id,
      terminalFont.custom,
      "mono"
    ),
    terminalFontSize,
    setTerminalFontSize,
    terminalLigatures,
    setTerminalLigatures,
  }
}

/**
 * 自定义样式：主题 token 覆盖 + 自由 CSS + 逃生舱状态。
 *
 * `activeTokenOverrides` 是当前明暗模式下真正生效的那一组（已把「未启用 / 已停用」
 * 折叠进去），供 Monaco 之类需要跟随实际取值的消费方直接使用，避免各处重复推导。
 */
export function useCustomStyle() {
  const {
    isDarkMode,
    customTheme,
    setCustomThemeToken,
    replaceCustomTheme,
    customThemeEnabled,
    setCustomThemeEnabled,
    customCss,
    setCustomCss,
    customCssEnabled,
    setCustomCssEnabled,
    customStyleSuspended,
    setCustomStyleSuspended,
    safeStyleRequested,
  } = useAppearance()

  const suppressed = safeStyleRequested || customStyleSuspended
  const activeTokenOverrides =
    suppressed || !customThemeEnabled
      ? {}
      : isDarkMode
        ? customTheme.dark
        : customTheme.light

  return {
    isDarkMode,
    customTheme,
    setCustomThemeToken,
    replaceCustomTheme,
    customThemeEnabled,
    setCustomThemeEnabled,
    customCss,
    setCustomCss,
    customCssEnabled,
    setCustomCssEnabled,
    customStyleSuspended,
    setCustomStyleSuspended,
    safeStyleRequested,
    /** 自定义样式当前是否被整体停用（快捷键停用 或 ?safeStyle=1 打开）。 */
    customStyleSuppressed: suppressed,
    activeTokenOverrides,
  }
}

/** 扩展主题给新会话页的装饰，供 WelcomeStage 画出来。 */
export function useThemeWelcome() {
  return useAppearance().themeWelcome
}

/** 扩展主题的装饰画不出来时调用：整套装饰拿掉，只留配色。 */
export function useThemeDecorFailed() {
  return useAppearance().themeDecorFailed
}

/** 主题画在画布上的东西怎么跑：动不动，画不出来告诉谁。 */
export function useThemeDecorRun(): DecorRun {
  const { themeMotion: moving, themeDecorFailed: failed } = useAppearance()
  return useMemo(() => ({ moving, failed }), [moving, failed])
}

/** 「主题场景」「主题动效」两个开关，和它们眼下管不管用。 */
export function useThemeDecorSettings() {
  const {
    themeHasScene,
    themeSceneEnabled,
    setThemeSceneEnabled,
    themeMotion,
    setThemeMotion,
    workspaceBgEnabled,
  } = useAppearance()
  return {
    themeHasScene,
    themeSceneEnabled,
    setThemeSceneEnabled,
    themeMotion,
    setThemeMotion,
    /** 用户自己的背景图开着，占了场景的位置。 */
    sceneCovered: workspaceBgEnabled,
  }
}

/** 扩展主题的场景，供 ThemeScene 画出来。 */
export function useThemeScene() {
  const { themeScene, setThemeSceneShown } = useAppearance()
  return { themeScene, setThemeSceneShown }
}

/** 岛是否透出身后的东西：用户的背景图，或扩展主题的场景。 */
export function useWorkspaceTranslucent(): boolean {
  return useAppearance().workspaceTranslucent
}

/** Workspace 背景图片：启用开关、遮罩/模糊/填充/面板不透明度配置、以及已解析的
 * 图片 blob URL（异步从磁盘加载）。供外观设置面板与 workspace 布局共同消费。 */
export function useWorkspaceBackground() {
  const {
    workspaceBgEnabled,
    setWorkspaceBgEnabled,
    workspaceBgMaskOpacity,
    setWorkspaceBgMaskOpacity,
    workspaceBgImageBlur,
    setWorkspaceBgImageBlur,
    workspaceBgPanelOpacity,
    setWorkspaceBgPanelOpacity,
    workspaceBgFillMode,
    setWorkspaceBgFillMode,
    workspaceBgImageUrl,
    setWorkspaceBackgroundImage,
    downloadMarketWorkspaceBackground,
    removeWorkspaceBackground,
    workspaceBgSourceUrl,
  } = useAppearance()
  return {
    workspaceBgEnabled,
    setWorkspaceBgEnabled,
    workspaceBgMaskOpacity,
    setWorkspaceBgMaskOpacity,
    workspaceBgImageBlur,
    setWorkspaceBgImageBlur,
    workspaceBgPanelOpacity,
    setWorkspaceBgPanelOpacity,
    workspaceBgFillMode,
    setWorkspaceBgFillMode,
    workspaceBgImageUrl,
    setWorkspaceBackgroundImage,
    downloadMarketWorkspaceBackground,
    removeWorkspaceBackground,
    workspaceBgSourceUrl,
  }
}
