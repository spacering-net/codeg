import Foundation
import XCTest

@testable import PushCrypto

/// `apps/codeg-mobile/push-vectors.json`: the RFC 8291 example and bodies
/// sealed by the computer's own encryption, which the Rust and Kotlin tests
/// open too.
private struct Vectors: Decodable {
  struct Vector: Decodable {
    struct Key: Decodable {
      let d: String
      let p: String
      let auth: String
    }
    let name: String
    let key: Key
    let body: String
    let plaintext: String
  }
  let vectors: [Vector]
}

private func vectors() throws -> [Vectors.Vector] {
  // Tests/PushCryptoTests/ → PushCrypto/ → apple/ → gen/ → codeg-mobile/
  var url = URL(fileURLWithPath: #filePath)
  for _ in 0..<6 {
    url.deleteLastPathComponent()
  }
  let data = try Data(contentsOf: url.appendingPathComponent("push-vectors.json"))
  return try JSONDecoder().decode(Vectors.self, from: data).vectors
}

private func key(_ vector: Vectors.Vector, name: String = "Mac") -> PushKey {
  PushKey(name: name, d: vector.key.d, p: vector.key.p, auth: vector.key.auth)
}

final class PushCryptoTests: XCTestCase {
  func testOpensEveryVectorWithItsOwnKeyOnly() throws {
    let all = try vectors()
    XCTAssertGreaterThanOrEqual(all.count, 4)
    XCTAssertTrue(all.contains { $0.name.hasPrefix("rfc8291") })
    for (i, vector) in all.enumerated() {
      let body = try XCTUnwrap(Base64URL.decode(vector.body), vector.name)
      let opened = try XCTUnwrap(Aes128Gcm.open(body, with: key(vector)), vector.name)
      XCTAssertEqual(String(data: opened, encoding: .utf8), vector.plaintext, vector.name)
      let other = all[(i + 1) % all.count]
      XCTAssertNil(Aes128Gcm.open(body, with: key(other)), vector.name)
    }
  }

  func testATamperedBodyDoesNotOpen() throws {
    let vector = try XCTUnwrap(try vectors().first { $0.name.hasPrefix("rfc8291") })
    var body = try XCTUnwrap(Base64URL.decode(vector.body))
    body[body.count - 1] ^= 0x01
    XCTAssertNil(Aes128Gcm.open(body, with: key(vector)))
    XCTAssertNil(Aes128Gcm.open(Data(body.prefix(40)), with: key(vector)))
    XCTAssertNil(Aes128Gcm.open(Data(), with: key(vector)))
  }

  func testFindsTheComputerWhoseKeyOpensIt() throws {
    let all = try vectors().filter { !$0.name.hasPrefix("rfc8291") }
    var hosts: [String: PushKey] = [:]
    for (i, vector) in all.enumerated() {
      hosts["host-\(i)"] = key(vector, name: "Computer \(i)")
    }
    let ring = KeyRing(hosts: hosts)
    for (i, vector) in all.enumerated() {
      let body = try XCTUnwrap(Base64URL.decode(vector.body))
      let opened = try XCTUnwrap(openPush(body, ring: ring), vector.name)
      XCTAssertEqual(opened.hostId, "host-\(i)")
      XCTAssertEqual(opened.key.name, "Computer \(i)")
    }
    // A key ring without the computer's key: nothing.
    let body = try XCTUnwrap(Base64URL.decode(all[0].body))
    XCTAssertNil(openPush(body, ring: KeyRing(hosts: ["other": hosts["host-1"]!])))
    // The RFC's message is no push.
    let rfc = try XCTUnwrap(try vectors().first { $0.name.hasPrefix("rfc8291") })
    let rfcBody = try XCTUnwrap(Base64URL.decode(rfc.body))
    XCTAssertNil(openPush(rfcBody, ring: KeyRing(hosts: ["rfc": key(rfc)])))
  }

  func testReadsWhatAPushSays() throws {
    let parse = { (json: String) in PushPayload.parse(Data(json.utf8)) }
    let full = try XCTUnwrap(
      parse(
        #"{"v":1,"hostId":"h","kind":"turn_complete","conversationId":42,"title":" Fix it ","agent":"Codex","at":1}"#
      ))
    XCTAssertEqual(full.kind, .turnComplete)
    XCTAssertEqual(full.conversationId, 42)
    XCTAssertEqual(full.title, "Fix it")
    XCTAssertEqual(full.textKey.key, "PUSH_TURN_COMPLETE")
    XCTAssertEqual(full.textKey.name, "Codex")
    let hidden = try XCTUnwrap(
      parse(#"{"v":1,"kind":"permission_request","conversationId":7,"at":1}"#))
    XCTAssertNil(hidden.title)
    XCTAssertEqual(hidden.textKey.key, "PUSH_PERMISSION_REQUEST_GENERIC")
    XCTAssertNil(hidden.textKey.name)
    let test = try XCTUnwrap(parse(#"{"v":1,"kind":"test","at":1}"#))
    XCTAssertNil(test.conversationId)
    XCTAssertEqual(test.textKey.key, "PUSH_TEST")
    for bad in [
      #"{"v":2,"kind":"test"}"#,
      #"{"v":1,"kind":"other","conversationId":1}"#,
      #"{"v":1,"kind":"error"}"#,
      #"{"v":1,"kind":"error","conversationId":0}"#,
      #"{"v":1,"kind":"error","conversationId":"1"}"#,
      #"{"v":1,"kind":"error","conversationId":1.5}"#,
      #"{"v":1,"kind":"error","conversationId":true}"#,
      "[]",
      "not json",
    ] {
      XCTAssertNil(parse(bad), bad)
    }
  }

  func testSaysWhyAConversationStopped() throws {
    func key(_ fields: String) throws -> (key: String, name: String?) {
      let json = #"{"v":1,"kind":"question_request","conversationId":7,"agent":"Codex""# + fields
      return try XCTUnwrap(PushPayload.parse(Data((json + "}").utf8))).textKey
    }
    for (reason, expected) in [
      ("usage_limit", "PUSH_STOP_LIMIT"),
      ("no_balance", "PUSH_STOP_BALANCE"),
      ("signed_out", "PUSH_STOP_SIGN_IN"),
      ("service_down", "PUSH_STOP_UNUSABLE"),
      ("something_new", "PUSH_STOP_UNUSABLE"),
    ] {
      let text = try key(#","reason":"\#(reason)","source":"Work""#)
      XCTAssertEqual(text.key, expected)
      XCTAssertEqual(text.name, "Work")
    }
    // Hidden content leaves the name out.
    let hidden = try key(#","reason":"usage_limit""#)
    XCTAssertEqual(hidden.key, "PUSH_STOP_GENERIC")
    XCTAssertNil(hidden.name)
    // A question of the agent's stays one.
    let question = try key("")
    XCTAssertEqual(question.key, "PUSH_QUESTION_REQUEST")
    XCTAssertEqual(question.name, "Codex")
  }

  func testReadsTheKeyRing() throws {
    let ring = try XCTUnwrap(
      KeyRing.parse(Data(#"{"v":1,"hosts":{"a":{"name":"Mac","d":"x","p":"y","auth":"z"}}}"#.utf8)))
    XCTAssertEqual(ring.hosts["a"]?.name, "Mac")
    XCTAssertNil(KeyRing.parse(Data(#"{"v":2,"hosts":{}}"#.utf8)))
    XCTAssertNil(KeyRing.parse(Data("{broken".utf8)))
  }

  func testDecodesBothBase64Alphabets() {
    XCTAssertEqual(Base64URL.decode("-_8"), Data([0xfb, 0xff]))
    XCTAssertEqual(Base64URL.decode("+/8="), Data([0xfb, 0xff]))
    XCTAssertNil(Base64URL.decode("***"))
  }
}
