// Prints what macOS assistive technology receives from a running app.
//
//   swift scripts/accessibility-dump.swift <pid>             the whole tree
//   swift scripts/accessibility-dump.swift <pid> focus       the focused element
//   swift scripts/accessibility-dump.swift <pid> at <x> <y>  the element there
//   swift scripts/accessibility-dump.swift <pid> press <name>
//
// Coordinates are screen points from the top left. Asking connects the client,
// so the app starts building its tree. The terminal needs the Accessibility
// permission in System Settings.
import ApplicationServices
import Foundation

func attribute(_ element: AXUIElement, _ name: String) -> CFTypeRef? {
    var value: CFTypeRef?
    return AXUIElementCopyAttributeValue(element, name as CFString, &value) == .success ? value : nil
}

func children(_ element: AXUIElement) -> [AXUIElement] {
    attribute(element, kAXChildrenAttribute) as? [AXUIElement] ?? []
}

func names(_ element: AXUIElement) -> [String] {
    [kAXTitleAttribute, kAXDescriptionAttribute].compactMap {
        let text = attribute(element, $0) as? String ?? ""
        return text.isEmpty ? nil : text
    }
}

func line(_ element: AXUIElement) -> String {
    var parts = [attribute(element, kAXRoleAttribute) as? String ?? "?"]
    if let subrole = attribute(element, kAXSubroleAttribute) as? String, subrole != "AXUnknown" {
        parts.append("(\(subrole))")
    }
    parts += names(element).map { "\"\($0)\"" }
    if let value = attribute(element, kAXValueAttribute), CFGetTypeID(value) != AXUIElementGetTypeID() {
        let text = "\(value)".replacingOccurrences(of: "\n", with: "\\n")
        if !text.isEmpty { parts.append("= \(text.prefix(80))") }
    }
    var position = CGPoint.zero
    var size = CGSize.zero
    if let raw = attribute(element, kAXPositionAttribute), CFGetTypeID(raw) == AXValueGetTypeID(),
        let extent = attribute(element, kAXSizeAttribute), CFGetTypeID(extent) == AXValueGetTypeID()
    {
        AXValueGetValue(raw as! AXValue, .cgPoint, &position)
        AXValueGetValue(extent as! AXValue, .cgSize, &size)
        parts.append("@\(Int(position.x)),\(Int(position.y)) \(Int(size.width))x\(Int(size.height))")
    }
    return parts.joined(separator: " ")
}

func dump(_ element: AXUIElement, _ depth: Int) {
    print(String(repeating: "  ", count: depth) + line(element))
    guard depth < 40 else { return }
    for child in children(element) { dump(child, depth + 1) }
}

func find(_ element: AXUIElement, _ name: String) -> AXUIElement? {
    if names(element).contains(name) { return element }
    for child in children(element) {
        if let found = find(child, name) { return found }
    }
    return nil
}

let arguments = CommandLine.arguments
guard arguments.count > 1, let pid = pid_t(arguments[1]) else { fatalError("usage: <pid> [command]") }
guard AXIsProcessTrusted() else { fatalError("no Accessibility permission") }
let app = AXUIElementCreateApplication(pid)
AXUIElementSetMessagingTimeout(app, 5)
let windows = attribute(app, kAXWindowsAttribute) as? [AXUIElement] ?? []
// The first question only connects; the full tree arrives with the next frame.
for window in windows { children(window).forEach { _ = children($0) } }
Thread.sleep(forTimeInterval: 0.6)

switch arguments.count > 2 ? arguments[2] : "" {
case "focus":
    let focused = attribute(app, kAXFocusedUIElementAttribute)
    print(focused.map { line($0 as! AXUIElement) } ?? "nothing")
case "at":
    var found: AXUIElement?
    let error = AXUIElementCopyElementAtPosition(
        app, Float(arguments[3])!, Float(arguments[4])!, &found)
    print(found.map(line) ?? "nothing (\(error.rawValue))")
case "press":
    guard let target = windows.lazy.compactMap({ find($0, arguments[3]) }).first else {
        fatalError("no element named \(arguments[3])")
    }
    print(AXUIElementPerformAction(target, kAXPressAction as CFString) == .success ? "pressed" : "refused")
default:
    for window in windows { dump(window, 0) }
}
