// A computer's push, as the phone receives it: an RFC 8291 message
// (aes128gcm, RFC 8188) sealed to the key the phone gave that computer.
// The phone keeps one key per computer (`push.keys`, written by the app's
// Rust: `codeg_mobile_core::push::keys`) and tries each: the one that
// opens a push tells which computer sent it. Plain JVM (JCA, org.json), so
// its tests run off the phone.

package app.codeg.nativeshell

import java.math.BigInteger
import java.security.AlgorithmParameters
import java.security.KeyFactory
import java.security.spec.ECGenParameterSpec
import java.security.spec.ECParameterSpec
import java.security.spec.ECPoint
import java.security.spec.ECPrivateKeySpec
import java.security.spec.ECPublicKeySpec
import java.util.Base64
import javax.crypto.Cipher
import javax.crypto.KeyAgreement
import javax.crypto.Mac
import javax.crypto.spec.GCMParameterSpec
import javax.crypto.spec.SecretKeySpec
import org.json.JSONObject

/** One computer's key, as `push.keys` holds it (base64url, no padding). */
data class PushKey(val name: String, val d: String, val p: String, val auth: String)

/**
 * What a push says: `{v:1, hostId?, kind, conversationId?, title?, agent?,
 * reason?, source?, at}`. `title`, `agent` and `source` are left out when the
 * person hides the content.
 */
data class PushPayload(
  val kind: String,
  /** The conversation on the computer; null only for a test push. */
  val conversationId: Long?,
  val title: String?,
  val agent: String?,
  /** Set when the question is what a stopped conversation goes on with: why
   *  what it ran on can't be used. */
  val reason: String?,
  /** The name of what it ran on. */
  val source: String?,
) {
  /** Permission requests and questions wait for the person. */
  val urgent: Boolean
    get() = kind == "permission_request" || kind == "question_request"
}

/** A push opened: the computer that sent it (its record id), its key, what it says. */
data class OpenedPush(val hostId: String, val key: PushKey, val payload: PushPayload)

object PushCrypto {
  private const val SALT_LENGTH = 16
  private const val POINT_LENGTH = 65
  private const val TAG_LENGTH = 16
  private val KINDS =
    setOf("turn_complete", "permission_request", "question_request", "error", "test")

  private val p256: ECParameterSpec by lazy {
    val parameters = AlgorithmParameters.getInstance("EC")
    parameters.init(ECGenParameterSpec("secp256r1"))
    parameters.getParameterSpec(ECParameterSpec::class.java)
  }

  /** Base64url or base64, padded or not; null when it is neither. */
  fun decodeBase64(text: String): ByteArray? {
    val standard = text.trim().replace('-', '+').replace('_', '/').trimEnd('=')
    return try {
      Base64.getDecoder().decode(standard + "=".repeat((4 - standard.length % 4) % 4))
    } catch (ex: IllegalArgumentException) {
      null
    }
  }

  /** `push.keys`: `{"v":1,"hosts":{"<record id>":{name,d,p,auth}}}`. */
  fun parseKeyRing(json: String): Map<String, PushKey>? {
    return try {
      val ring = JSONObject(json)
      if (ring.optInt("v") != 1) return null
      val hosts = ring.getJSONObject("hosts")
      hosts.keys().asSequence().associateWith { id ->
        val key = hosts.getJSONObject(id)
        PushKey(
          key.getString("name"), key.getString("d"), key.getString("p"), key.getString("auth")
        )
      }
    } catch (ex: Exception) {
      null
    }
  }

  /**
   * The plaintext of [body] (salt ‖ rs ‖ idlen ‖ sender key ‖ one record),
   * when [key] opens it; null otherwise.
   */
  fun open(body: ByteArray, key: PushKey): ByteArray? {
    return try {
      openOrThrow(body, key)
    } catch (ex: Exception) {
      null
    }
  }

  private fun openOrThrow(body: ByteArray, key: PushKey): ByteArray? {
    val d = decodeBase64(key.d) ?: return null
    val receiverPoint = decodeBase64(key.p) ?: return null
    val auth = decodeBase64(key.auth) ?: return null
    if (d.size != 32 || receiverPoint.size != POINT_LENGTH || auth.size != 16) return null
    val header = SALT_LENGTH + 4 + 1
    if (body.size < header + POINT_LENGTH + TAG_LENGTH + 1) return null
    val salt = body.copyOfRange(0, SALT_LENGTH)
    val recordSize = ((body[16].toInt() and 0xff) shl 24) or
      ((body[17].toInt() and 0xff) shl 16) or
      ((body[18].toInt() and 0xff) shl 8) or
      (body[19].toInt() and 0xff)
    if ((body[20].toInt() and 0xff) != POINT_LENGTH) return null
    val senderPoint = body.copyOfRange(header, header + POINT_LENGTH)
    val sealed = body.copyOfRange(header + POINT_LENGTH, body.size)
    // One record, as a push is: it must fit the record size.
    if (sealed.size <= TAG_LENGTH || recordSize < 0 || sealed.size > recordSize) return null

    val factory = KeyFactory.getInstance("EC")
    val receiver = factory.generatePrivate(ECPrivateKeySpec(BigInteger(1, d), p256))
    val sender = factory.generatePublic(ECPublicKeySpec(point(senderPoint) ?: return null, p256))
    val agreement = KeyAgreement.getInstance("ECDH")
    agreement.init(receiver)
    agreement.doPhase(sender, true)
    val shared = agreement.generateSecret()

    val keyInfo = "WebPush: info\u0000".toByteArray() + receiverPoint + senderPoint
    val ikm = hkdf(auth, shared, keyInfo, 32)
    val cek = hkdf(salt, ikm, "Content-Encoding: aes128gcm\u0000".toByteArray(), 16)
    val nonce = hkdf(salt, ikm, "Content-Encoding: nonce\u0000".toByteArray(), 12)
    val cipher = Cipher.getInstance("AES/GCM/NoPadding")
    cipher.init(Cipher.DECRYPT_MODE, SecretKeySpec(cek, "AES"), GCMParameterSpec(128, nonce))
    val record = cipher.doFinal(sealed)
    // The last record: the plaintext, 0x02, then zeros.
    var end = record.size - 1
    while (end >= 0 && record[end] == 0.toByte()) end--
    if (end < 0 || record[end] != 2.toByte()) return null
    return record.copyOfRange(0, end)
  }

  /** An uncompressed P-256 point (`0x04 ‖ x ‖ y`). */
  private fun point(bytes: ByteArray): ECPoint? {
    if (bytes.size != POINT_LENGTH || bytes[0] != 4.toByte()) return null
    return ECPoint(
      BigInteger(1, bytes.copyOfRange(1, 33)), BigInteger(1, bytes.copyOfRange(33, 65))
    )
  }

  /** HKDF-SHA-256 (RFC 5869), at most one block of output. */
  private fun hkdf(salt: ByteArray, ikm: ByteArray, info: ByteArray, length: Int): ByteArray {
    val extract = Mac.getInstance("HmacSHA256")
    extract.init(SecretKeySpec(salt, "HmacSHA256"))
    val prk = extract.doFinal(ikm)
    val expand = Mac.getInstance("HmacSHA256")
    expand.init(SecretKeySpec(prk, "HmacSHA256"))
    expand.update(info)
    expand.update(1.toByte())
    return expand.doFinal().copyOf(length)
  }

  /** Null for anything else: another version, a field of the wrong shape. */
  fun parsePayload(plaintext: ByteArray): PushPayload? {
    return try {
      val json = JSONObject(String(plaintext, Charsets.UTF_8))
      if (json.opt("v") != 1) return null
      val kind = json.optString("kind")
      if (kind !in KINDS) return null
      val id = json.opt("conversationId")
      val conversationId = when {
        (id is Int || id is Long) && (id as Number).toLong() > 0 -> id.toLong()
        kind == "test" -> null
        else -> return null
      }
      PushPayload(
        kind, conversationId, text(json, "title"), text(json, "agent"), text(json, "reason"),
        text(json, "source")
      )
    } catch (ex: Exception) {
      null
    }
  }

  private fun text(json: JSONObject, name: String): String? {
    val value = json.opt(name) as? String ?: return null
    return value.trim().ifEmpty { null }
  }

  /**
   * Tries every computer's key on [body]. Null when none opens it, or what
   * it opens is not a push the phone can read.
   */
  fun openPush(body: ByteArray, keys: Map<String, PushKey>): OpenedPush? {
    for ((hostId, key) in keys.toSortedMap()) {
      val plaintext = open(body, key) ?: continue
      val payload = parsePayload(plaintext) ?: return null
      return OpenedPush(hostId, key, payload)
    }
    return null
  }
}
