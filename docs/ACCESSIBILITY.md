# Accessibility in Glide

## Get the keyboard back during a session

When the session has focus, typing normally goes to the other computer.
Use the column for the computer where you're sitting.

| Action | Windows and Linux | Mac |
|---|---|---|
| Switch which computer gets the keyboard | Ctrl+Alt+Shift+K | Control+Option+Shift+K |
| Open session controls | Ctrl+Alt+Shift+Space | Control+Option+Shift+Space |
| Enter or leave full screen | Ctrl+Alt+Shift+F | Control+Option+Shift+F |

On Mac, clicking the picture or switching back to the session also resumes sending
keys to the other computer.

For more shortcuts on Windows or Linux, open **Settings → Keyboard and mouse** and
press **Ctrl+F** to search by action or key. In Settings, press **F6** to move between the sidebar
and the first setting on the page. On Mac, see **Settings → General → Session shortcuts**.
On iPhone or iPad, open **Session controls → More → Send keys** to send a shortcut.

## Find a computer

- **Windows and Linux:** use **Tab** and **Shift+Tab** to move between controls.
  A focus outline appears as you use the keyboard. Press **Ctrl+F** and type a name.
  With one match, press **Enter** to connect. With several, use **Up** or **Down**
  to move the selection first. **Esc** clears a nonempty search and keeps focus in
  the field.
- **Mac:** press **Command+F** to search, then **Down** to move focus into the list.
  **Return** connects to the selection. **Esc** clears the search and returns focus
  to the list. **Command+Shift+F** toggles the favorites filter.
- **iPhone and iPad:** with a hardware keyboard, press **Command+F** to search saved
  computers. **Command+Shift+F** toggles favorites in search. **Return** connects
  only when the text you typed matches one computer.

## Screen readers and larger text

Glide streams a picture of the remote desktop. Labels describe Glide's own controls.
A local screen reader doesn't receive the labels inside remote apps. To enlarge text
in those apps, adjust zoom or text size on the other computer.

- **Windows:** screen reader labels identify the computer, as in “Connect to MacBook Pro”.
  The computer list and settings follow Windows **Text size**, up to 225%.
- **Linux:** Glide reads GNOME's `text-scaling-factor` through `gsettings` when
  available, up to 200%. Glide doesn't expose the computer list or settings to
  Linux screen readers.
- **Mac:** computer rows include the name, computer type and status in their labels.
  Some list text uses fixed font sizes.
- **iPhone and iPad:** the remote screen has a single label and a value such as
  “Trackpad mode”. At Dynamic Type accessibility sizes, the list uses one column.
  The stats overlay limits text growth. To enlarge the picture here, use
  [Zoom in or Fill height](USER_GUIDE.md#see-the-whole-desktop-without-swiping).

Not every window has been tried with a screen reader or with the keyboard alone. If something can't be
reached or read out, [open an issue](https://github.com/sudoBrandino/glide/issues/new/choose).
