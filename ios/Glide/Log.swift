import Foundation
import os

private let logger = Logger(subsystem: "dev.getglide.ios", category: "session")

/// Also what the Mac app's Decoder.swift and SoundPlayer.swift write to. Addresses and names stay private
/// in the system log; a debug build shows them.
func viewerLog(_ text: String) {
    #if DEBUG
    logger.log("\(text, privacy: .public)")
    #else
    logger.log("\(text, privacy: .private)")
    #endif
}
