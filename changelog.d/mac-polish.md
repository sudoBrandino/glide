### Changed

- Mac: Settings says beside both clipboard switches when each one counts: the one under **General** while you control another computer from this Mac, the one under **Sharing** while this Mac is controlled. Turning off only one left the other on.

### Fixed

- Mac: when macOS 27.3 or later lets Glide use only some apps (**Choose Apps**), a session now says why ⌘Tab and other system shortcuts stay on this Mac, and how to change that. The log says it, too; before, it claimed that they go to the other computer.
- Mac: the list of computers follows a session that is open: a computer that was just paired or connected no longer shows "Not paired yet" or "Never connected" until you click on the list.
- Mac: VoiceOver says what kind of computer a saved one is before the first connection when Tailscale knows it, and an entry without a name in `viewer.json` is shown with the computer's name or its address.
- Mac: after a lost connection, the message in the session's window calls the other computer by the same name as the window's title.
- Mac: the message that a paste in Finder failed stays until you are back in the session. Finder's own message could cover it until it was gone.
- Mac: a very small picture no longer makes the session's window too small to read the messages in it.
