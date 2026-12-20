/**
 * The app's launcher page (`launcher.js`, loaded as a module by the
 * launcher's `index.html`), shown in the language of the phone.
 */
import { onBackButtonPress } from "@tauri-apps/api/app"
import type { PluginListener } from "@tauri-apps/api/core"

import { browserLanguages, pickLocale } from "../i18n/index.ts"
import { applyLocale, nativeTranslator } from "./i18n.ts"
import { tauriNative } from "./ipc.ts"
import { Launcher } from "./launcher.ts"

/**
 * Android's back button, while the camera is up: `onBack` instead of the
 * WebView going back (a listener replaces Tauri's default). iOS has none.
 */
function holdBack(onBack: () => void): () => void {
  let released = false
  let listener: PluginListener | null = null
  onBackButtonPress(() => onBack()).then(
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
  const launcher = new Launcher(mount, tauriNative, nativeTranslator(locale), {
    search: location.search,
    replaceUrl: (search) => history.replaceState(null, "", search),
    holdBack,
  })
  // Back from a computer's page, the WebView may show this page as it was
  // left (bfcache): "Opening…". Show the list again instead.
  window.addEventListener("pageshow", (event) => {
    if (event.persisted) void launcher.resume()
  })
  void launcher.start()
}

boot()
