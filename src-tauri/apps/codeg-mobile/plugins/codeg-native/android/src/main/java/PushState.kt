// What the push pieces of the app share on Android: the computers' keys
// (read from the app's secure store), Firebase's installation ID, and what
// is on screen. The plugin (the app's activity) and the messaging service
// run in one process.

package app.codeg.nativeshell

import android.content.Context
import android.security.keystore.KeyProperties
import android.util.Base64
import app.tauri.plugin.Channel
import app.tauri.plugin.JSObject
import java.security.KeyStore
import javax.crypto.Cipher
import javax.crypto.SecretKey
import javax.crypto.spec.GCMParameterSpec

object PushState {
  /**
   * The app's secure store (`plugins/secrets`, `SealedPreferences`): values
   * sealed with an AES-256-GCM Keystore key, `base64(iv ‖ ciphertext+tag)`
   * in app-private preferences. Its key alias and file have one name.
   */
  private const val SECRETS = "codeg_mobile_secrets"
  private const val KEYS_SECRET = "push.keys"
  private const val GCM_IV_LENGTH = 12

  /** Where Firebase's installation ID is kept between launches. */
  private const val PREFS = "codeg_push"
  private const val FID = "fid"

  /** The computer whose page is on screen. */
  @Volatile var openHost: String? = null

  /** Whether the app's activity is in the foreground. */
  @Volatile var foreground = false

  /** Told when the installation ID changes (the app's Rust). */
  @Volatile var tokenHandler: Channel? = null

  /**
   * The computers' keys by record id, if the app has written them; read
   * only, never creating the store's key.
   */
  fun keys(context: Context): Map<String, PushKey> {
    val sealed = context.getSharedPreferences(SECRETS, Context.MODE_PRIVATE)
      .getString(KEYS_SECRET, null) ?: return emptyMap()
    return try {
      val keyStore = KeyStore.getInstance("AndroidKeyStore").apply { load(null) }
      val secret = (keyStore.getEntry(SECRETS, null) as? KeyStore.SecretKeyEntry)?.secretKey
        ?: return emptyMap()
      PushCrypto.parseKeyRing(open(sealed, secret)) ?: emptyMap()
    } catch (ex: Exception) {
      emptyMap()
    }
  }

  private fun open(sealed: String, secret: SecretKey): String {
    val blob = Base64.decode(sealed, Base64.NO_WRAP)
    val cipher = Cipher.getInstance("${KeyProperties.KEY_ALGORITHM_AES}/GCM/NoPadding")
    cipher.init(
      Cipher.DECRYPT_MODE, secret, GCMParameterSpec(128, blob.copyOfRange(0, GCM_IV_LENGTH))
    )
    return String(cipher.doFinal(blob.copyOfRange(GCM_IV_LENGTH, blob.size)), Charsets.UTF_8)
  }

  fun installationId(context: Context): String? =
    context.getSharedPreferences(PREFS, Context.MODE_PRIVATE).getString(FID, null)

  /** Keeps [fid]; the app's Rust hears of a new one. */
  fun setInstallationId(context: Context, fid: String) {
    val prefs = context.getSharedPreferences(PREFS, Context.MODE_PRIVATE)
    if (prefs.getString(FID, null) == fid) return
    prefs.edit().putString(FID, fid).apply()
    tokenHandler?.send(JSObject())
  }
}
