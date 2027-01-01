# App Store texts (draft)

Drafts for the listing. Signing, the account, the seller's contact data and the upload are not part of this
repository, and nothing personal belongs in this file.

**Name:** Glide: Remote Desktop ("Glide Remote Desktop" is taken). Under the icon it says "Glide".
**Subtitle (30):** Your computers, in your hand
**Category:** Productivity; second: Utilities
**Price:** free, no purchases
**Age rating:** no objectionable content; no web browsing by the app itself

**Promotional text (170):**
Use your Mac, Windows PC or Linux computer from your iPhone or iPad. Needs Glide on the computer, and the same network, a VPN or your own server. Encrypted, no account.

**Description:**

> Glide shows the screen of your Mac, Windows PC or Linux computer on your iPhone or iPad, with sound, and lets you use it.
>
> WHAT YOU NEED
> • Glide on the computer you want to use. It is free at getglide.dev, for macOS 15 or later, 64-bit Windows 10 and 11, and as a preview for Linux.
> • Your iPhone or iPad in the same network as that computer, or connected to it with a VPN. Or a small Glide server that you run yourself; there is no public one.
>
> MADE FOR FINGERS
> • Tap to click, hold for a right-click, scroll, drag and pinch to zoom.
> • On an iPhone one finger moves the pointer. The whole screen can be a trackpad, too.
> • Esc, Tab, Ctrl, Alt, Cmd or Windows, arrows and F keys sit above the keyboard.
>
> AT HOME ON THE IPAD
> • Use a keyboard, trackpad or mouse. Apple Pencil works as a pointer.
> • Split View and several windows, each with a computer of its own.
> • See several displays of a computer at once, each in its own window, or one on a connected monitor and one on the iPad.
>
> YOUR COMPUTERS AT A GLANCE
> • The list shows each computer's screen as you left it. The picture stays on your device, is never one of a lock screen, and can be turned off.
>
> FILES AND PICTURES
> • Send files and photos, look through the other computer's folders and download from them.
> • Copy and paste text and pictures between the two.
>
> YOURS ALONE
> • No account, no ads, no tracking.
> • Every connection is encrypted from end to end. You pair a computer once, with six digits.
> • The app looks at your clipboard only when you tap Paste or Type the clipboard.
>
> Glide is open source.

**Keywords (100):** computer,mac,windows,linux,control,screen,access,trackpad,mouse,keyboard,touch,viewer,open source

**Support URL:** https://getglide.dev
**Privacy policy URL:** https://github.com/sudoBrandino/glide/blob/main/docs/PRIVACY.md

**App privacy:** Data Not Collected. (The manifest is `Glide/PrivacyInfo.xcprivacy`.)

**Notes for the review:** Glide needs a computer to connect to. The review team can install the free
app from getglide.dev on a Mac, allow it to be controlled in Glide → Settings → This Computer, choose Pair New
Viewer… on the same page, and tap Pair in the app, or type the address shown there. A video of pairing and a session helps, because
the review may have no second computer at hand.

## Encryption

**Hold uploads that include the bundled ML-KEM provider.** Before sending such a build
to TestFlight or App Review, the seller must reassess Apple's
[export compliance questions](https://developer.apple.com/help/app-store-connect/manage-app-information/overview-of-export-compliance/)
for the actual binary and its distribution territories. Record the determination and any
required documentation before setting `ITSAppUsesNonExemptEncryption`. The previous
answer relied on using only system cryptography. The app now bundles mlkem-native and
mldsa-native for ML-KEM-768 and ML-DSA-65 outside CryptoKit. Do not copy the earlier
answer to that build or change the existing submission.

## Open before the App Store

- **Bundle identifier:** `dev.getglide.ios`. After the first upload it can't be changed.
- **Screenshots** in the sizes Apple asks for; the walk (`UITests`) takes them at full size.
