package app.codeg.mobile.secrets

import android.content.Context
import android.content.SharedPreferences
import android.security.keystore.KeyGenParameterSpec
import android.security.keystore.KeyProperties
import android.util.Base64
import java.security.KeyStore
import javax.crypto.Cipher
import javax.crypto.KeyGenerator
import javax.crypto.SecretKey
import javax.crypto.spec.GCMParameterSpec

/**
 * Values sealed with an AES-256-GCM key that lives in the Android Keystore
 * (hardware-backed where the phone has it) and never leaves it. Only the
 * sealed values are kept: `base64(iv || ciphertext+tag)` in the app-private
 * preferences file [prefsName].
 *
 * The same scheme as the previous Android app's `KeystoreSecretStore`, so
 * its values read with the same code under its own key alias and file.
 * No `androidx.security:security-crypto` (deprecated).
 */
class SealedPreferences(
    context: Context,
    private val keyAlias: String,
    private val prefsName: String,
) {
    private val context = context.applicationContext
    private val prefs: SharedPreferences =
        this.context.getSharedPreferences(prefsName, Context.MODE_PRIVATE)

    /** Null when missing, or when it can no longer be opened (its key is gone). */
    fun get(key: String): String? {
        val encoded = prefs.getString(key, null) ?: return null
        val secret = existingKey() ?: return null
        return runCatching {
            val blob = Base64.decode(encoded, Base64.NO_WRAP)
            val iv = blob.copyOfRange(0, GCM_IV_LENGTH)
            val ciphertext = blob.copyOfRange(GCM_IV_LENGTH, blob.size)
            val cipher = Cipher.getInstance(TRANSFORMATION)
            cipher.init(Cipher.DECRYPT_MODE, secret, GCMParameterSpec(GCM_TAG_BITS, iv))
            String(cipher.doFinal(ciphertext), Charsets.UTF_8)
        }.getOrNull()
    }

    /** Written through (`commit`) before answering: the caller relies on it. */
    fun put(key: String, value: String) {
        val cipher = Cipher.getInstance(TRANSFORMATION)
        cipher.init(Cipher.ENCRYPT_MODE, keyForWriting())
        val blob = cipher.iv + cipher.doFinal(value.toByteArray(Charsets.UTF_8))
        val written = prefs.edit()
            .putString(key, Base64.encodeToString(blob, Base64.NO_WRAP))
            .commit()
        check(written) { "could not write $prefsName" }
    }

    fun remove(key: String) {
        check(prefs.edit().remove(key).commit()) { "could not write $prefsName" }
    }

    /** Deletes the file and the key: nothing of it can be read afterwards. */
    fun destroy() {
        prefs.edit().clear().commit()
        context.deleteSharedPreferences(prefsName)
        val keyStore = KeyStore.getInstance(ANDROID_KEYSTORE).apply { load(null) }
        if (keyStore.containsAlias(keyAlias)) keyStore.deleteEntry(keyAlias)
    }

    private fun existingKey(): SecretKey? {
        val keyStore = KeyStore.getInstance(ANDROID_KEYSTORE).apply { load(null) }
        return (keyStore.getEntry(keyAlias, null) as? KeyStore.SecretKeyEntry)?.secretKey
    }

    private fun keyForWriting(): SecretKey {
        synchronized(LOCK) {
            existingKey()?.let { return it }
            val generator = KeyGenerator.getInstance(KeyProperties.KEY_ALGORITHM_AES, ANDROID_KEYSTORE)
            generator.init(
                KeyGenParameterSpec.Builder(
                    keyAlias,
                    KeyProperties.PURPOSE_ENCRYPT or KeyProperties.PURPOSE_DECRYPT,
                )
                    .setBlockModes(KeyProperties.BLOCK_MODE_GCM)
                    .setEncryptionPaddings(KeyProperties.ENCRYPTION_PADDING_NONE)
                    .setKeySize(256)
                    .build(),
            )
            return generator.generateKey()
        }
    }

    private companion object {
        const val ANDROID_KEYSTORE = "AndroidKeyStore"
        const val TRANSFORMATION = "AES/GCM/NoPadding"
        const val GCM_IV_LENGTH = 12
        const val GCM_TAG_BITS = 128
        val LOCK = Any()
    }
}
