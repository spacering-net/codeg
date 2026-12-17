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
  activeTranslator,
  browserLanguages,
  pickLocale,
  setActiveLocale,
  storedLocale,
  takeLinkLocale,
} from "./i18n/index.ts"
import { ShellController } from "./page/controller.ts"
import { ShellView } from "./ui/view.ts"

function boot(): void {
  // The language Codeg is shown in on the computer: named by the pairing
  // link, then told by the App each time it opens. The browser's own
  // languages only until either has happened.
  const fromLink = takeLinkLocale(location, history)
  setActiveLocale(
    fromLink ?? storedLocale() ?? pickLocale(browserLanguages()),
    fromLink !== null
  )
  const t = activeTranslator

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
