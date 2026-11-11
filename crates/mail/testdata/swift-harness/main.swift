import Foundation
let dir = CommandLine.arguments[1]
let files = try FileManager.default.contentsOfDirectory(atPath: dir).sorted()
var out: [[String: Any]] = []
for f in files {
    let data = try Data(contentsOf: URL(fileURLWithPath: dir + "/" + f))
    let e = MIMEParser.parse(data)
    out.append(["file": f, "threadKey": MIMEParser.threadKey(for: e), "messageID": e.messageID ?? NSNull(),
                "text": e.text, "attachments": e.attachments.map { "\($0.filename)|\($0.mimeType)|\($0.size)" }])
}
let json = try JSONSerialization.data(withJSONObject: out, options: [.prettyPrinted, .sortedKeys])
FileHandle.standardOutput.write(json)
