// Stands for another program with a window: what happens when it reads from the mounted folder?
import AppKit
let a = CommandLine.arguments
var s = "start \(Date())\n"
func say(_ t: String) { s += t + "\n"; try? s.write(toFile: a[2], atomically: true, encoding: .utf8) }
say("reading")
let t = Date()
do { say("read: \(try String(contentsOfFile: a[1], encoding: .utf8).debugDescription) after \(Date().timeIntervalSince(t)) s") } catch { say("failed: \(error)") }
say("list: \((try? FileManager.default.contentsOfDirectory(atPath: (a[1] as NSString).deletingLastPathComponent).count) ?? -1)")
