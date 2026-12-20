// The Codeg mobile app's own native pieces on Android (see `src/lib.rs`):
// the share sheet, the save dialog, the system bars' style and insets, and
// the back key. Called from the app's Rust only, but for the launcher's
// `back` listener.

package app.codeg.nativeshell

import android.app.Activity
import android.content.ClipData
import android.content.Intent
import android.net.Uri
import android.webkit.WebView
import androidx.activity.OnBackPressedCallback
import androidx.activity.result.ActivityResult
import androidx.appcompat.app.AppCompatActivity
import androidx.core.content.FileProvider
import androidx.core.view.ViewCompat
import androidx.core.view.WindowCompat
import androidx.core.view.WindowInsetsCompat
import app.tauri.Logger
import app.tauri.annotation.ActivityCallback
import app.tauri.annotation.Command
import app.tauri.annotation.InvokeArg
import app.tauri.annotation.TauriPlugin
import app.tauri.plugin.Invoke
import app.tauri.plugin.JSObject
import app.tauri.plugin.Plugin
import java.io.File

@InvokeArg
class FileArgs {
  lateinit var path: String
  lateinit var name: String
  lateinit var mime: String
}

@InvokeArg
class ThemeArgs {
  var dark: Boolean = false
}

/** The launcher's own address (Tauri serves it as plain http on Android). */
private const val LAUNCHER_URL = "http://tauri.localhost/"

/** The launcher's listener for the back key, while it has a use for it. */
private const val BACK_EVENT = "back"

@TauriPlugin
class CodegNativePlugin(private val activity: Activity) : Plugin(activity) {
  private var webView: WebView? = null

  /** The file a save dialog is open for. */
  private var pendingSave: File? = null

  private val back = object : OnBackPressedCallback(true) {
    override fun handleOnBackPressed() {
      onBack()
    }
  }

  override fun load(webView: WebView) {
    this.webView = webView
    // The latest callback added is the one the system calls: this one goes
    // in after Tauri's own (which goes back in the WebView whatever page it
    // shows, and closes the app at the end).
    back.remove()
    (activity as AppCompatActivity).onBackPressedDispatcher.addCallback(back)
  }

  /**
   * In a computer's page (the app's loopback listeners, and a `data:` or
   * `blob:` document it opened), back in its history; its first page goes
   * back to the launcher, which is the entry before it. On the launcher,
   * the app goes to the background: it stays where it was rather than
   * starting over. The launcher, while it shows something to go back from
   * (the camera), takes the key itself.
   */
  private fun onBack() {
    if (hasListener(BACK_EVENT)) {
      trigger(BACK_EVENT, JSObject())
      return
    }
    val view = webView
    val url = view?.url?.let(Uri::parse)
    val onLauncher = url == null || (url.scheme == "http" && url.host == "tauri.localhost")
    if (view != null && !onLauncher) {
      if (view.canGoBack()) {
        view.goBack()
      } else {
        // `from`: the launcher shows the list rather than opening a
        // computer by itself.
        view.loadUrl("$LAUNCHER_URL?from=back")
      }
      return
    }
    activity.moveTaskToBack(true)
  }

  /**
   * Android's share sheet, through the app's file provider (declared in the
   * app's manifest, `gen/android/app/src/main/AndroidManifest.xml`, with a
   * `cache-path` that holds the files handed over).
   */
  @Command
  fun share(invoke: Invoke) {
    try {
      val args = invoke.parseArgs(FileArgs::class.java)
      val uri = FileProvider.getUriForFile(
        activity, "${activity.packageName}.fileprovider", File(args.path)
      )
      val send = Intent(Intent.ACTION_SEND).apply {
        type = args.mime
        putExtra(Intent.EXTRA_STREAM, uri)
        // Shown as the file's name, and lets the receiving app read it.
        clipData = ClipData.newRawUri(args.name, uri)
        addFlags(Intent.FLAG_GRANT_READ_URI_PERMISSION)
      }
      activity.startActivity(Intent.createChooser(send, null))
      // The chooser does not tell whether something was picked.
      invoke.resolve(JSObject().put("done", true))
    } catch (ex: Exception) {
      Logger.error("could not share a file: ${ex.message}")
      invoke.reject(ex.message ?: "could not share the file")
    }
  }

  /**
   * The system's dialog for saving a document; the file is copied there.
   * One at a time: its answer does not say which file it was for.
   */
  @Command
  fun save(invoke: Invoke) {
    if (pendingSave != null) {
      invoke.reject("another file is being saved")
      return
    }
    try {
      val args = invoke.parseArgs(FileArgs::class.java)
      pendingSave = File(args.path)
      val intent = Intent(Intent.ACTION_CREATE_DOCUMENT).apply {
        addCategory(Intent.CATEGORY_OPENABLE)
        type = args.mime
        putExtra(Intent.EXTRA_TITLE, args.name)
      }
      startActivityForResult(invoke, intent, "saveResult")
    } catch (ex: Exception) {
      pendingSave = null
      Logger.error("could not save a file: ${ex.message}")
      invoke.reject(ex.message ?: "could not save the file")
    }
  }

  @ActivityCallback
  fun saveResult(invoke: Invoke, result: ActivityResult) {
    val source = pendingSave
    pendingSave = null
    val target = result.data?.data
    if (result.resultCode != Activity.RESULT_OK || target == null || source == null) {
      invoke.resolve(JSObject().put("done", false))
      return
    }
    // Off the main thread: the file can be large.
    Thread {
      try {
        val output = activity.contentResolver.openOutputStream(target)
          ?: throw IllegalStateException("the chosen place cannot be written")
        output.use { out -> source.inputStream().use { input -> input.copyTo(out) } }
        invoke.resolve(JSObject().put("done", true))
      } catch (ex: Exception) {
        Logger.error("could not write the saved file: ${ex.message}")
        invoke.reject(ex.message ?: "could not write the file")
      }
    }.start()
  }

  /** Light bar content on a dark page, dark on a light one. */
  @Command
  fun setTheme(invoke: Invoke) {
    val args = invoke.parseArgs(ThemeArgs::class.java)
    activity.runOnUiThread {
      val window = activity.window
      val controller = WindowCompat.getInsetsController(window, window.decorView)
      controller.isAppearanceLightStatusBars = !args.dark
      controller.isAppearanceLightNavigationBars = !args.dark
      invoke.resolve()
    }
  }

  /**
   * What the system's bars and the display cutout cover of the WebView,
   * in CSS pixels (the page's viewport is the device's width: one CSS
   * pixel to a density-independent pixel).
   */
  @Command
  fun insets(invoke: Invoke) {
    activity.runOnUiThread {
      val insets = webView?.let { ViewCompat.getRootWindowInsets(it) }
        ?.getInsets(WindowInsetsCompat.Type.systemBars() or WindowInsetsCompat.Type.displayCutout())
      val density = activity.resources.displayMetrics.density
      val px = { value: Int? -> (value ?: 0) / density.toDouble() }
      invoke.resolve(
        JSObject()
          .put("top", px(insets?.top))
          .put("right", px(insets?.right))
          .put("bottom", px(insets?.bottom))
          .put("left", px(insets?.left))
      )
    }
  }
}
