// Writes `ios-codeg.servers.v1.json` with Foundation's JSONEncoder, as
// codeg-ios stores its `[ServerProfile]` under `codeg.servers.v1`. From this
// directory: swift gen-ios.swift ios-codeg.servers.v1.json
import Foundation
// The old app's ServerProfile, as `codeg-ios/CodegiOS/Persistence/ServerProfile.swift` encodes it.
struct ServerProfile: Codable {
    let id: UUID
    var name: String
    var urlString: String
    var createdAt: Date
}
let list = [
    ServerProfile(id: UUID(uuidString: "6F9619FF-8B86-D011-B42D-00C04FC964FF")!, name: "Studio Mac", urlString: "http://192.168.1.20:3080", createdAt: Date(timeIntervalSinceReferenceDate: 787_000_000.5)),
    ServerProfile(id: UUID(uuidString: "0E984725-C51C-4BF4-9960-E1C80E27ABA0")!, name: "Büro (HTTPS)", urlString: "https://codeg.example.com/codeg/", createdAt: Date(timeIntervalSinceReferenceDate: 787_100_000)),
    ServerProfile(id: UUID(uuidString: "A1B2C3D4-0000-4000-8000-000000000003")!, name: "", urlString: "10.0.0.7:3080", createdAt: Date(timeIntervalSinceReferenceDate: 787_200_000)),
]
let data = try! JSONEncoder().encode(list)
FileManager.default.createFile(atPath: CommandLine.arguments[1], contents: data)
