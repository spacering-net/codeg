/**
 * The app's launcher page (`launcher.js`, loaded as a module by the
 * launcher's `index.html`), shown in the language of the phone.
 */
import { addPluginListener, type PluginListener } from "@tauri-apps/api/core"

import { browserLanguages, pickLocale } from "../i18n/index.ts"
import { applyLocale, nativeTranslator } from "./i18n.ts"
import {
  listenForLinks,
  listenForProgress,
  listenForPushOpens,
  tauriNative,
} from "./ipc.ts"
import { Launcher } from "./launcher.ts"
import { outdatedWebView, renderWebViewGate } from "./webview.ts"

/** What the app tells every page about itself (`native_marker_script`). */
interface AppMarker {
  platform?: string
}

/**
 * Android's back button, while the camera is up: `onBack` instead of the
 * app's own handling (which, on the launcher, sends the app to the
 * background). The app's plugin (`plugins/codeg-native`) hands the key to
 * its `back` listener while there is one. iOS has no back button.
 */
function holdBack(onBack: () => void): () => void {
  let released = false
  let listener: PluginListener | null = null
  addPluginListener("codeg-native", "back", () => onBack()).then(
    (registered) => {
      if (released) void registered.unregister()
      else listener = registered
    },
    () => {}
  )
  return () => {
    released = true
    void listener?.unregister()
  }
}

function boot(): void {
  const locale = pickLocale(browserLanguages())
  applyLocale(document, locale)
  let mount = document.getElementById("launcher")
  if (!mount) {
    mount = document.createElement("div")
    mount.id = "launcher"
    document.body.append(mount)
  }
  const t = nativeTranslator(locale)
  // A WebView too old for the computers' pages: no computer is opened.
  const marker = (window as { __CODEG_MOBILE__?: AppMarker }).__CODEG_MOBILE__
  const outdated = outdatedWebView(marker?.platform, navigator.userAgent)
  if (outdated !== null) {
    renderWebViewGate(mount, t, outdated)
    return
  }
  const launcher = new Launcher(mount, tauriNative, t, {
    search: location.search,
    replaceUrl: (search) => history.replaceState(null, "", search),
    holdBack,
    locale,
  })
  // Back from a computer's page, the WebView may show this page as it was
  // left (bfcache): "Opening…". Show the list again instead.
  window.addEventListener("pageshow", (event) => {
    if (event.persisted) void launcher.resume()
  })
  // A pairing link the system opens the app with while this page is up, and
  // a notification tapped meanwhile. Listening before starting: one that
  // comes meanwhile is either nudged here or taken by `start`.
  void Promise.allSettled([
    listenForLinks(() => void launcher.takeLink()),
    listenForPushOpens(() => void launcher.takePushOpen()),
    listenForProgress((progress) => launcher.progress(progress)),
  ]).finally(() => void launcher.start())
}

boot()
