package app.codeg.nativeshell

import java.io.File
import org.json.JSONObject
import org.junit.Assert.assertArrayEquals
import org.junit.Assert.assertEquals
import org.junit.Assert.assertFalse
import org.junit.Assert.assertNotNull
import org.junit.Assert.assertNull
import org.junit.Assert.assertTrue
import org.junit.Test

/**
 * `apps/codeg-mobile/push-vectors.json`: the RFC 8291 example and bodies
 * sealed by the computer's own encryption, which the Rust and Swift tests
 * open too.
 */
private data class Vector(val name: String, val key: PushKey, val body: String, val plaintext: String)

private fun vectors(): List<Vector> {
  val path = System.getProperty("codeg.pushVectors") ?: "../../../push-vectors.json"
  val all = JSONObject(File(path).readText()).getJSONArray("vectors")
  return (0 until all.length()).map { i ->
    val vector = all.getJSONObject(i)
    val key = vector.getJSONObject("key")
    Vector(
      vector.getString("name"),
      PushKey("Mac", key.getString("d"), key.getString("p"), key.getString("auth")),
      vector.getString("body"),
      vector.getString("plaintext"),
    )
  }
}

class PushCryptoTest {
  @Test
  fun opensEveryVectorWithItsOwnKeyOnly() {
    val all = vectors()
    assertTrue(all.size >= 4)
    assertTrue(all.any { it.name.startsWith("rfc8291") })
    all.forEachIndexed { i, vector ->
      val body = PushCrypto.decodeBase64(vector.body)!!
      val opened = PushCrypto.open(body, vector.key)
      assertNotNull(vector.name, opened)
      assertEquals(vector.name, vector.plaintext, String(opened!!, Charsets.UTF_8))
      assertNull(vector.name, PushCrypto.open(body, all[(i + 1) % all.size].key))
    }
  }

  @Test
  fun aTamperedBodyDoesNotOpen() {
    val vector = vectors().first { it.name.startsWith("rfc8291") }
    val body = PushCrypto.decodeBase64(vector.body)!!
    val tampered = body.copyOf().also { it[it.size - 1] = (it[it.size - 1].toInt() xor 1).toByte() }
    assertNull(PushCrypto.open(tampered, vector.key))
    assertNull(PushCrypto.open(body.copyOf(40), vector.key))
    assertNull(PushCrypto.open(ByteArray(0), vector.key))
  }

  @Test
  fun findsTheComputerWhoseKeyOpensIt() {
    val pushes = vectors().filter { !it.name.startsWith("rfc8291") }
    val keys = pushes.mapIndexed { i, vector -> "host-$i" to vector.key.copy(name = "Computer $i") }
      .toMap()
    pushes.forEachIndexed { i, vector ->
      val opened = PushCrypto.openPush(PushCrypto.decodeBase64(vector.body)!!, keys)
      assertNotNull(vector.name, opened)
      assertEquals("host-$i", opened!!.hostId)
      assertEquals("Computer $i", opened.key.name)
    }
    val first = PushCrypto.decodeBase64(pushes[0].body)!!
    assertNull(PushCrypto.openPush(first, mapOf("other" to keys.getValue("host-1"))))
    // The RFC's message is no push.
    val rfc = vectors().first { it.name.startsWith("rfc8291") }
    assertNull(PushCrypto.openPush(PushCrypto.decodeBase64(rfc.body)!!, mapOf("rfc" to rfc.key)))
  }

  @Test
  fun readsWhatAPushSays() {
    val parse = { json: String -> PushCrypto.parsePayload(json.toByteArray()) }
    val full = parse(
      """{"v":1,"hostId":"h","kind":"turn_complete","conversationId":42,"title":" Fix it ","agent":"Codex","at":1}"""
    )!!
    assertEquals("turn_complete", full.kind)
    assertEquals(42L, full.conversationId)
    assertEquals("Fix it", full.title)
    assertEquals("Codex", full.agent)
    assertFalse(full.urgent)
    val hidden = parse("""{"v":1,"kind":"permission_request","conversationId":7,"at":1}""")!!
    assertNull(hidden.title)
    assertNull(hidden.agent)
    assertNull(hidden.reason)
    assertTrue(hidden.urgent)
    assertTrue(parse("""{"v":1,"kind":"question_request","conversationId":9}""")!!.urgent)
    val stop = parse(
      """{"v":1,"kind":"question_request","conversationId":9,"reason":"usage_limit","source":" Work "}"""
    )!!
    assertEquals("usage_limit", stop.reason)
    assertEquals("Work", stop.source)
    val big = parse("""{"v":1,"kind":"error","conversationId":9007199254740991}""")!!
    assertEquals(9007199254740991L, big.conversationId)
    val test = parse("""{"v":1,"kind":"test","at":1}""")!!
    assertNull(test.conversationId)
    for (bad in listOf(
      """{"v":2,"kind":"test"}""",
      """{"v":1,"kind":"other","conversationId":1}""",
      """{"v":1,"kind":"error"}""",
      """{"v":1,"kind":"error","conversationId":0}""",
      """{"v":1,"kind":"error","conversationId":"1"}""",
      """{"v":1,"kind":"error","conversationId":1.5}""",
      """{"v":1,"kind":"error","conversationId":true}""",
      "[]",
      "not json",
    )) {
      assertNull(bad, parse(bad))
    }
  }

  @Test
  fun readsTheKeyRing() {
    val ring = PushCrypto.parseKeyRing(
      """{"v":1,"hosts":{"a":{"name":"Mac","d":"x","p":"y","auth":"z"}}}"""
    )!!
    assertEquals(PushKey("Mac", "x", "y", "z"), ring["a"])
    assertNull(PushCrypto.parseKeyRing("""{"v":2,"hosts":{}}"""))
    assertNull(PushCrypto.parseKeyRing("{broken"))
  }

  @Test
  fun decodesBothBase64Alphabets() {
    assertArrayEquals(byteArrayOf(0xfb.toByte(), 0xff.toByte()), PushCrypto.decodeBase64("-_8"))
    assertArrayEquals(byteArrayOf(0xfb.toByte(), 0xff.toByte()), PushCrypto.decodeBase64("+/8="))
    assertNull(PushCrypto.decodeBase64("***"))
  }
}
