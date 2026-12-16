/**
 * The relay Shell page (`/__relay/shell.js`, loaded as a module by the
 * Shell's `index.html`). It pairs this browser with a Codeg Host, keeps an
 * end-to-end encrypted tunnel to it through the relay, and shows the Host's
 * own web UI in a frame whose every request goes through that tunnel.
 *
 * The top-level window's name is left alone: the App reads it (as its
 * parent's name) to tell Shell tabs apart.
 */
import {
  browserLanguages,
  isRtl,
  pickLocale,
  translator,
} from "./i18n/index.ts"
import { ShellController } from "./page/controller.ts"
import { ShellView } from "./ui/view.ts"

function boot(): void {
  const locale = pickLocale(browserLanguages())
  const root = document.documentElement
  root.lang = locale
  root.dir = isRtl(locale) ? "rtl" : "ltr"
  const t = translator(locale)

  let mount = document.getElementById("shell")
  if (!mount) {
    mount = document.createElement("div")
    mount.id = "shell"
    document.body.append(mount)
  }
  const view = new ShellView(mount, t)
  const controller = new ShellController(view, t)
  void controller.start()
}

boot()
