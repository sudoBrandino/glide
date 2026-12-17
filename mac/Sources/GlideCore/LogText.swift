import Foundation

/// One log line from text that may come from a viewer, a server or a device: control and format
/// characters (newlines, the line and paragraph separators, carriage returns, escapes, bidi
/// overrides) become spaces, so the text can't fake an extra log line or reorder one, and a line
/// is at most `max` Unicode scalars (cut with "…"), so a peer can't fill the log with one message.
public enum LogText {
    public static let maxLine = 4096
    /// Control and format characters, and every newline (U+2028 and U+2029 are neither).
    static let replaced = CharacterSet.controlCharacters.union(.newlines)

    public static func oneLine(_ s: String, max: Int = maxLine) -> String {
        var out = String.UnicodeScalarView()
        var n = 0
        for u in s.unicodeScalars {
            if n == max { out.append("…"); break }
            out.append(replaced.contains(u) ? " " : u)
            n += 1
        }
        return String(out)
    }
}
