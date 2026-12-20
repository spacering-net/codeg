package app.codeg.mobile.secrets

import android.app.Activity
import android.util.Base64
import app.tauri.Logger
import app.tauri.annotation.Command
import app.tauri.annotation.InvokeArg
import app.tauri.annotation.TauriPlugin
import app.tauri.plugin.Invoke
import app.tauri.plugin.JSObject
import app.tauri.plugin.Plugin
import java.io.File

@InvokeArg
class KeyArgs {
    var key: String = ""
}

@InvokeArg
class SetArgs {
    var key: String = ""
    var value: String = ""
}

@InvokeArg
class IdArgs {
    var id: String = ""
}

/**
 * The app's secrets ([SealedPreferences] under a key and file of its own),
 * and what the previous Android app (`codeg-android`, same application id
 * and signing key) kept:
 *
 * - its server list: the `server_profiles` key (JSON) of its Preferences
 *   DataStore `files/datastore/codeg_prefs.preferences_pb` (`StorageModule`,
 *   `ServerStore`), handed over as the file's bytes for the app to read;
 * - each server's token: sealed by Keystore key `codeg_secret_key` in
 *   preferences `codeg_secrets`, keyed by the server's id
 *   (`KeystoreSecretStore`);
 * - its language: preferences `codeg.locale` (`AppLocale`).
 */
@TauriPlugin
class SecretsPlugin(private val activity: Activity) : Plugin(activity) {
    private val secrets = SealedPreferences(activity, KEY_ALIAS, PREFS_NAME)
    private val previousSecrets =
        SealedPreferences(activity, PREVIOUS_KEY_ALIAS, PREVIOUS_PREFS_NAME)

    private fun previousDataStore(): File =
        File(activity.filesDir, "datastore/$PREVIOUS_DATASTORE.preferences_pb")

    private fun answer(value: String?): JSObject {
        val ret = JSObject()
        // `put` with null drops the key: no value then.
        if (value != null) ret.put("value", value)
        return ret
    }

    /** Runs [work], rejecting the call with code `storage` when it throws. */
    private fun guarded(invoke: Invoke, work: () -> Unit) {
        try {
            work()
        } catch (e: Exception) {
            Logger.error(Logger.tags("CodegSecrets"), "secure storage failed", e)
            invoke.reject(e.message ?: e.javaClass.simpleName, "storage")
        }
    }

    @Command
    fun getSecret(invoke: Invoke) = guarded(invoke) {
        val args = invoke.parseArgs(KeyArgs::class.java)
        invoke.resolve(answer(secrets.get(args.key)))
    }

    @Command
    fun setSecret(invoke: Invoke) = guarded(invoke) {
        val args = invoke.parseArgs(SetArgs::class.java)
        secrets.put(args.key, args.value)
        invoke.resolve()
    }

    @Command
    fun removeSecret(invoke: Invoke) = guarded(invoke) {
        val args = invoke.parseArgs(KeyArgs::class.java)
        secrets.remove(args.key)
        invoke.resolve()
    }

    @Command
    fun legacyList(invoke: Invoke) = guarded(invoke) {
        val file = previousDataStore()
        val ret = JSObject()
        ret.put("format", "android-datastore")
        if (file.isFile) {
            ret.put("data", Base64.encodeToString(file.readBytes(), Base64.NO_WRAP))
        }
        invoke.resolve(ret)
    }

    @Command
    fun legacyToken(invoke: Invoke) = guarded(invoke) {
        val args = invoke.parseArgs(IdArgs::class.java)
        invoke.resolve(answer(previousSecrets.get(args.id)))
    }

    @Command
    fun legacyErase(invoke: Invoke) = guarded(invoke) {
        previousSecrets.destroy()
        activity.deleteSharedPreferences(PREVIOUS_LOCALE_PREFS)
        val datastore = previousDataStore()
        // DataStore writes through a sibling `.tmp` file.
        for (file in listOf(datastore, File(datastore.path + ".tmp"))) {
            if (file.exists() && !file.delete()) error("could not delete ${file.name}")
        }
        invoke.resolve()
    }

    private companion object {
        const val KEY_ALIAS = "codeg_mobile_secrets"
        const val PREFS_NAME = "codeg_mobile_secrets"
        const val PREVIOUS_KEY_ALIAS = "codeg_secret_key"
        const val PREVIOUS_PREFS_NAME = "codeg_secrets"
        const val PREVIOUS_DATASTORE = "codeg_prefs"
        const val PREVIOUS_LOCALE_PREFS = "codeg.locale"
    }
}
