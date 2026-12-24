// The Codeg mobile app's own native pieces on Android (see `src/lib.rs`):
// the share sheet, the save dialog, the system bars' style and insets, the
// screen kept on while a page records, the back key, signing in to SpaceRing
// in a Custom Tab, the links that open the app, and push notifications (the
// permission, Firebase's installation ID, the notifications tapped;
// `CodegMessagingService` shows them), and the local network permission.
// Called from the app's Rust only, but for the launcher's `back` listener.

package app.codeg.nativeshell

import android.Manifest
import android.app.Activity
import android.content.ActivityNotFoundException
import android.content.ClipData
import android.content.Intent
import android.content.pm.PackageManager
import android.content.pm.verify.domain.DomainVerificationManager
import android.content.pm.verify.domain.DomainVerificationUserState
import android.net.Uri
import android.os.Build
import android.os.Handler
import android.os.Looper
import android.provider.Settings
import android.view.WindowManager
import android.webkit.WebView
import androidx.activity.OnBackPressedCallback
import androidx.activity.result.ActivityResult
import androidx.appcompat.app.AppCompatActivity
import androidx.browser.customtabs.CustomTabsIntent
import androidx.core.app.NotificationManagerCompat
import androidx.core.content.FileProvider
import androidx.core.view.ViewCompat
import androidx.core.view.WindowCompat
import androidx.core.view.WindowInsetsCompat
import app.tauri.Logger
import app.tauri.PermissionState
import app.tauri.annotation.ActivityCallback
import app.tauri.annotation.Command
import app.tauri.annotation.InvokeArg
import app.tauri.annotation.Permission
import app.tauri.annotation.PermissionCallback
import app.tauri.annotation.TauriPlugin
import app.tauri.plugin.Channel
import app.tauri.plugin.Invoke
import app.tauri.plugin.JSObject
import app.tauri.plugin.Plugin
import com.google.android.gms.common.ConnectionResult
import com.google.android.gms.common.GoogleApiAvailability
import com.google.firebase.FirebaseApp
import com.google.firebase.messaging.FirebaseMessaging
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

@InvokeArg
class KeepAwakeArgs {
  var on: Boolean = false
}

@InvokeArg
class UrlArgs {
  lateinit var url: String
}

@InvokeArg
class LinkHandlerArgs {
  lateinit var handler: Channel
}

@InvokeArg
class OpenHostArgs {
  var host: String? = null
}

@InvokeArg
class LocalNetworkArgs {
  var ask: Boolean = false
}

/** The permissions' aliases (`@TauriPlugin`). */
private const val NOTIFICATIONS = "notifications"
private const val LOCAL_NETWORK = "localNetwork"

/**
 * The Firebase project of builds without the real `google-services.json`
 * (`gen/android/google-services.placeholder.json`): they have no push.
 */
private const val PLACEHOLDER_PROJECT = "codeg-placeholder"

/** The launcher's own address (Tauri serves it as plain http on Android). */
private const val LAUNCHER_URL = "http://tauri.localhost/"

/** The launcher's listener for the back key, while it has a use for it. */
private const val BACK_EVENT = "back"

/**
 * Where SpaceRing sends the sign-in's answer: a verified App Link of the
 * app (`MainActivity`'s intent filter, `autoVerify`), which no other app
 * can take while codeg.app's `assetlinks.json` names this one.
 */
private const val CALLBACK_HOST = "codeg.app"
private const val CALLBACK_PATH = "/srn/callback"

/**
 * A computer's direct-access invitation, `https://codeg.app/add#d=…`: the
 * app's other verified App Link (relay pairing links are not claimed on
 * Android, see the plugin's `build.rs`). Handed to the app's link handler,
 * which adds the computer.
 */
private const val ADD_PATH = "/add"

/**
 * Back in the app without the answer: how long to wait for it before the
 * sign-in counts as closed. The answer's intent arrives before the
 * activity resumes; this only covers a slow hand-over.
 */
private const val CALLBACK_GRACE_MS = 800L

@TauriPlugin(
  permissions = [
    Permission(strings = [Manifest.permission.POST_NOTIFICATIONS], alias = NOTIFICATIONS),
    Permission(strings = [Manifest.permission.ACCESS_LOCAL_NETWORK], alias = LOCAL_NETWORK),
  ]
)
class CodegNativePlugin(private val activity: Activity) : Plugin(activity) {
  private var webView: WebView? = null

  /** The file a save dialog is open for. */
  private var pendingSave: File? = null

  /** The sign-in waiting for its answer, and whether its tab took over. */
  private var pendingAuth: Invoke? = null
  private var authLeftApp = false
  private val main = Handler(Looper.getMainLooper())

  /** Where links that open the app go (the app's Rust), once it is set. */
  private var linkHandler: Channel? = null
  /** A link that came before the handler was set (the launch intent's). */
  private var pendingLink: String? = null

  /** Where tapped notifications go (the app's Rust), once it is set. */
  private var pushOpenHandler: Channel? = null
  /** A tap that came before the handler was set (the launch intent's). */
  private var pendingOpen: JSObject? = null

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
    // The launch intent's tap, read once.
    deliverPushOpen(activity.intent)
    registerForPush()
  }

  // ---- Push notifications ----------------------------------------------

  /**
   * Whether this phone and build can receive the computers' pushes: Google
   * Play services, and Firebase set up with a real project.
   */
  private fun pushAvailable(): Boolean {
    val play = GoogleApiAvailability.getInstance().isGooglePlayServicesAvailable(activity)
    if (play != ConnectionResult.SUCCESS) return false
    return try {
      val project = FirebaseApp.getInstance().options.projectId
      !project.isNullOrEmpty() && project != PLACEHOLDER_PROJECT
    } catch (ex: IllegalStateException) {
      false
    }
  }

  /** Firebase answers with the installation ID (`CodegMessagingService`). */
  private fun registerForPush() {
    if (!pushAvailable()) return
    try {
      FirebaseMessaging.getInstance().register().addOnFailureListener { ex ->
        Logger.error("could not register for push notifications: ${ex.message}")
      }
    } catch (ex: Exception) {
      Logger.error("could not register for push notifications: ${ex.message}")
    }
  }

  /** `granted`, `denied`, `prompt` (Android 13+, not asked yet) or `unsupported`. */
  private fun pushPermission(): String {
    if (!pushAvailable()) return "unsupported"
    if (NotificationManagerCompat.from(activity).areNotificationsEnabled()) return "granted"
    if (Build.VERSION.SDK_INT < Build.VERSION_CODES.TIRAMISU) return "denied"
    return when (getPermissionState(NOTIFICATIONS)) {
      PermissionState.PROMPT, PermissionState.PROMPT_WITH_RATIONALE -> "prompt"
      // Allowed, but turned off in the system's settings; or refused.
      else -> "denied"
    }
  }

  private fun pushStateObject(): JSObject {
    val state = JSObject().put("permission", pushPermission()).put("platform", "fcm")
    PushState.installationId(activity)?.let { state.put("token", it) }
    return state
  }

  /** `{permission, platform: "fcm", token?}`. */
  @Command
  fun pushState(invoke: Invoke) {
    invoke.resolve(pushStateObject())
  }

  /** The system's question (Android 13+, when not asked yet), then `pushState`. */
  @Command
  fun requestPushPermission(invoke: Invoke) {
    if (pushPermission() == "prompt") {
      requestPermissionForAlias(NOTIFICATIONS, invoke, "notificationsAnswered")
    } else {
      // Firebase does not retry a registration that failed (offline at the
      // app's start): asking again here lets the person's next try work.
      if (PushState.installationId(activity) == null) registerForPush()
      invoke.resolve(pushStateObject())
    }
  }

  @PermissionCallback
  fun notificationsAnswered(invoke: Invoke) {
    registerForPush()
    invoke.resolve(pushStateObject())
  }

  // ---- The local network ------------------------------------------------

  /** Android 17 and later keep an app off the local network until allowed. */
  private fun localNetworkAllowed(): Boolean =
    Build.VERSION.SDK_INT < Build.VERSION_CODES.CINNAMON_BUN ||
      activity.checkSelfPermission(Manifest.permission.ACCESS_LOCAL_NETWORK) ==
      PackageManager.PERMISSION_GRANTED

  private fun localNetworkObject() = JSObject().put("allowed", localNetworkAllowed())

  /**
   * `{allowed}`: whether the app may reach the local network. `ask`: after
   * the system's question, when it is not allowed (refused twice, the system
   * answers for the person).
   */
  @Command
  fun localNetwork(invoke: Invoke) {
    val args = invoke.parseArgs(LocalNetworkArgs::class.java)
    if (args.ask && !localNetworkAllowed()) {
      requestPermissionForAlias(LOCAL_NETWORK, invoke, "localNetworkAnswered")
    } else {
      invoke.resolve(localNetworkObject())
    }
  }

  @PermissionCallback
  fun localNetworkAnswered(invoke: Invoke) {
    invoke.resolve(localNetworkObject())
  }

  /** The app's Rust hears when the installation ID changes. */
  @Command
  fun setPushTokenHandler(invoke: Invoke) {
    val args = invoke.parseArgs(LinkHandlerArgs::class.java)
    PushState.tokenHandler = args.handler
    invoke.resolve()
  }

  /** The app's Rust takes the tapped notifications from now on, and one before. */
  @Command
  fun setPushOpenHandler(invoke: Invoke) {
    val args = invoke.parseArgs(LinkHandlerArgs::class.java)
    activity.runOnUiThread {
      pushOpenHandler = args.handler
      pendingOpen?.let { open ->
        pendingOpen = null
        args.handler.send(open)
      }
      invoke.resolve()
    }
  }

  /** The computer whose page is on screen (none: the launcher). */
  @Command
  fun setOpenHost(invoke: Invoke) {
    val args = invoke.parseArgs(OpenHostArgs::class.java)
    PushState.openHost = args.host
    invoke.resolve()
  }

  /** Hands a tapped notification in `intent` on (kept until there is a handler). */
  private fun deliverPushOpen(intent: Intent?): Boolean {
    val host = intent?.getStringExtra(EXTRA_PUSH_HOST) ?: return false
    val open = JSObject().put("host", host)
    if (intent.hasExtra(EXTRA_PUSH_CONVERSATION)) {
      open.put("conversationId", intent.getLongExtra(EXTRA_PUSH_CONVERSATION, 0))
    }
    // Read once.
    intent.removeExtra(EXTRA_PUSH_HOST)
    intent.removeExtra(EXTRA_PUSH_CONVERSATION)
    val handler = pushOpenHandler
    if (handler == null) {
      pendingOpen = open
    } else {
      handler.send(open)
    }
    return true
  }

  /**
   * SpaceRing's authorization page in a Custom Tab (the browser's own
   * cookies: someone signed in to SpaceRing there need not sign in again).
   * The page's answer goes to `https://codeg.app/srn/callback`, which
   * Android hands to this app as an App Link (`onNewIntent`). Answers
   * `{outcome: "callback", url}`, `{outcome: "cancelled"}` when the person
   * comes back without it, or `{outcome: "links_not_verified"}` — without
   * opening anything — when Android would not hand the answer to this app.
   */
  @Command
  fun authenticate(invoke: Invoke) {
    val args = invoke.parseArgs(UrlArgs::class.java)
    val uri = Uri.parse(args.url)
    if (uri.scheme != "https") {
      invoke.reject("not an https address")
      return
    }
    activity.runOnUiThread {
      if (!opensCallbackLinks()) {
        invoke.resolve(JSObject().put("outcome", "links_not_verified"))
        return@runOnUiThread
      }
      // One sign-in at a time: a new one ends the one before.
      pendingAuth?.resolve(JSObject().put("outcome", "cancelled"))
      pendingAuth = invoke
      authLeftApp = false
      try {
        CustomTabsIntent.Builder().setShowTitle(true).build().launchUrl(activity, uri)
      } catch (ex: ActivityNotFoundException) {
        pendingAuth = null
        Logger.error("no browser for the sign-in: ${ex.message}")
        invoke.reject("there is no browser to sign in with")
      }
    }
  }

  /**
   * Whether Android opens `https://codeg.app/srn/callback` in this app: the
   * domain verified for it, or chosen by the person under "Open by default".
   * Android 11 has no way to ask, and verifies App Links at install.
   */
  private fun opensCallbackLinks(): Boolean {
    if (Build.VERSION.SDK_INT < Build.VERSION_CODES.S) return true
    return try {
      val manager = activity.getSystemService(DomainVerificationManager::class.java)
        ?: return true
      val state = manager.getDomainVerificationUserState(activity.packageName) ?: return true
      if (!state.isLinkHandlingAllowed) return false
      when (state.hostToStateMap[CALLBACK_HOST]) {
        DomainVerificationUserState.DOMAIN_STATE_VERIFIED,
        DomainVerificationUserState.DOMAIN_STATE_SELECTED -> true
        else -> false
      }
    } catch (ex: Exception) {
      Logger.error("could not read the app's link settings: ${ex.message}")
      true
    }
  }

  /**
   * The app's "Open by default" settings, where the person lets it open
   * codeg.app links (the app's details on Android 11, which has none).
   */
  @Command
  fun openLinkSettings(invoke: Invoke) {
    val packageUri = Uri.parse("package:${activity.packageName}")
    val intent = if (Build.VERSION.SDK_INT >= Build.VERSION_CODES.S) {
      Intent(Settings.ACTION_APP_OPEN_BY_DEFAULT_SETTINGS, packageUri)
    } else {
      Intent(Settings.ACTION_APPLICATION_DETAILS_SETTINGS, packageUri)
    }
    try {
      activity.startActivity(intent)
    } catch (ex: ActivityNotFoundException) {
      activity.startActivity(Intent(Settings.ACTION_APPLICATION_DETAILS_SETTINGS, packageUri))
    }
    invoke.resolve()
  }

  /**
   * The app's Rust takes the links that open the app from now on, and the
   * one that started it. Not for pages: no permission names it.
   */
  @Command
  fun setLinkHandler(invoke: Invoke) {
    val args = invoke.parseArgs(LinkHandlerArgs::class.java)
    activity.runOnUiThread {
      linkHandler = args.handler
      deliverLink(activity.intent)
      pendingLink?.let { link ->
        pendingLink = null
        sendLink(link)
      }
      invoke.resolve()
    }
  }

  /**
   * An App Link to the running app: the answer of a sign-in, or an
   * invitation to add a computer (never both: their paths differ).
   */
  override fun onNewIntent(intent: Intent) {
    if (deliverPushOpen(intent)) return
    if (deliverCallback(intent)) return
    deliverLink(intent)
  }

  /**
   * Hands the invitation in `intent` to the app's link handler (kept until
   * there is one). Other addresses are not the handler's: the sign-in's
   * answer is `deliverCallback`'s.
   */
  private fun deliverLink(intent: Intent?): Boolean {
    val data = intent?.data ?: return false
    val isAdd = intent.action == Intent.ACTION_VIEW &&
      data.scheme == "https" && data.host == CALLBACK_HOST && data.path == ADD_PATH
    if (!isAdd) return false
    // The launch intent is read once.
    intent.data = null
    sendLink(data.toString())
    return true
  }

  private fun sendLink(link: String) {
    val handler = linkHandler
    if (handler == null) {
      pendingLink = link
      return
    }
    handler.send(JSObject().put("url", link))
  }

  /** Hands the callback in `intent` to the sign-in waiting for it. */
  private fun deliverCallback(intent: Intent?): Boolean {
    val data = intent?.data ?: return false
    val isCallback = intent.action == Intent.ACTION_VIEW &&
      data.scheme == "https" && data.host == CALLBACK_HOST && data.path == CALLBACK_PATH
    if (!isCallback) return false
    // The launch intent is read once.
    intent.data = null
    val pending = pendingAuth ?: return true
    pendingAuth = null
    pending.resolve(JSObject().put("outcome", "callback").put("url", data.toString()))
    return true
  }

  override fun onPause(activity: AppCompatActivity) {
    PushState.foreground = false
    if (pendingAuth != null) authLeftApp = true
  }

  /**
   * Out of sight: a page left behind may never say that it is done with the
   * screen. Not `onPause`: the system's question about the microphone pauses
   * the activity, with the page about to record.
   */
  override fun onStop(activity: AppCompatActivity) {
    keepAwake(false)
  }

  /**
   * Back in the app. With the answer, `onNewIntent` came first; without
   * it the person closed the tab (or switched back): the sign-in ends as
   * cancelled. An activity recreated meanwhile gets the answer as its
   * launch intent (and an invitation, likewise, goes to the link handler).
   */
  override fun onResume(activity: AppCompatActivity) {
    PushState.foreground = true
    if (deliverCallback(activity.intent)) return
    // An activity recreated with an invitation as its launch intent.
    deliverLink(activity.intent)
    val pending = pendingAuth ?: return
    if (!authLeftApp) return
    main.postDelayed({
      if (pendingAuth === pending) {
        pendingAuth = null
        pending.resolve(JSObject().put("outcome", "cancelled"))
      }
    }, CALLBACK_GRACE_MS)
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

  private fun keepAwake(on: Boolean) {
    val flag = WindowManager.LayoutParams.FLAG_KEEP_SCREEN_ON
    if (on) activity.window.addFlags(flag) else activity.window.clearFlags(flag)
  }

  /** Keeps the screen on, or lets it go off by itself again. */
  @Command
  fun setKeepAwake(invoke: Invoke) {
    val args = invoke.parseArgs(KeepAwakeArgs::class.java)
    activity.runOnUiThread {
      keepAwake(args.on)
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
