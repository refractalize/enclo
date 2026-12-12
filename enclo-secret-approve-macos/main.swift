import AppKit
import LocalAuthentication

let argv = CommandLine.arguments
guard argv.count >= 3 else {
    fputs("usage: enclo-secret-approve-macos <app-name> <secret> [<secret>...]\n", stderr)
    exit(2)
}

// Text that could rearrange the dialog: control characters (newlines
// included) and invisible or bidirectional formatting characters.
func isUnsafe(_ text: String) -> Bool {
    text.unicodeScalars.contains { scalar in
        CharacterSet.controlCharacters.contains(scalar)
            || CharacterSet.newlines.contains(scalar)
            || (0x200B...0x200F).contains(scalar.value)
            || (0x2028...0x202E).contains(scalar.value)
            || (0x2060...0x2069).contains(scalar.value)
            || scalar.value == 0xFEFF
    }
}

func refuse(_ reason: String) -> Never {
    fputs("enclo-secret-approve-macos: \(reason)\n", stderr)
    exit(2)
}

let appName = argv[1]
let secretArgs = argv.dropFirst(2)

// The service rejects such names first; refuse rather than display them in
// case this helper is run some other way.
if isUnsafe(appName) { refuse("unsafe application name") }
for raw in secretArgs {
    if isUnsafe(raw) || isUnsafe(raw.removingPercentEncoding ?? "") {
        refuse("unsafe secret name")
    }
}

func formatSecret(_ raw: String) -> String {
    guard let qIdx = raw.firstIndex(of: "?") else { return "• \(raw)" }
    let name = String(raw[..<qIdx])
    let query = String(raw[raw.index(after: qIdx)...])
    var lines = "• \(name)"
    for pair in query.split(separator: "&") {
        let parts = pair.split(separator: "=", maxSplits: 1)
        let key = parts.first.map(String.init) ?? ""
        let encoded = parts.dropFirst().first.map(String.init) ?? ""
        // Decoded values never contain line breaks (checked above); keep the
        // encoded text if it does not decode.
        var val = encoded.removingPercentEncoding ?? encoded
        if isUnsafe(val) { val = encoded }
        lines += "\n    \(key): \(val)"
    }
    return lines
}

let body = secretArgs.map(formatSecret).joined(separator: "\n\n")

let app = NSApplication.shared
app.setActivationPolicy(.accessory)
app.activate(ignoringOtherApps: true)

let alert = NSAlert()
alert.messageText = "\(appName) wants to access secrets"
alert.informativeText = body
alert.addButton(withTitle: "Allow")
alert.addButton(withTitle: "Deny")
guard alert.runModal() == .alertFirstButtonReturn else { exit(1) }

let context = LAContext()
var nsError: NSError?
guard context.canEvaluatePolicy(.deviceOwnerAuthentication, error: &nsError) else {
    fputs("enclo-secret-approve-macos: LocalAuthentication unavailable: \(nsError?.localizedDescription ?? "unknown")\n", stderr)
    exit(2)
}

let semaphore = DispatchSemaphore(value: 0)
var approved = false
context.evaluatePolicy(.deviceOwnerAuthentication,
                        localizedReason: "\(appName) secret access") { success, _ in
    approved = success
    semaphore.signal()
}
semaphore.wait()
exit(approved ? 0 : 1)
