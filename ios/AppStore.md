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

The seller's answers to Apple's
[export compliance questions](https://developer.apple.com/help/app-store-connect/manage-app-information/overview-of-export-compliance/),
given on January 1, 2027, for builds with session revision 3:

| Apple asks | Answer | Why |
|---|---|---|
| Does the app use encryption? | **Yes** | Everything between two paired computers is encrypted |
| Standard algorithms in addition to those in Apple's system? | **Yes** | ML-KEM-768 (FIPS 203) and ML-DSA-65 (FIPS 204) are compiled in, from mlkem-native and mldsa-native. X25519, ChaCha20-Poly1305, SHA-256 and HMAC come from CryptoKit |
| Proprietary or non-standard algorithms? | **No** | Every algorithm is a published standard. The session protocol is Glide's own profile of Noise. No standards body has adopted it, but its [description](../docs/PROTOCOL.md) and source are public, and Apple's definition covers only what hasn't "otherwise been published" |
| On the App Store in France? | **No** | France is not among the app's countries |

For these answers [Apple's table](https://developer.apple.com/help/app-store-connect/reference/app-information/export-compliance-documentation-for-encryption/)
asks for a document only in France. So `ITSAppUsesNonExemptEncryption` is `false`, which
[means](https://developer.apple.com/documentation/security/complying-with-encryption-export-regulations)
"exempt from export compliance documentation requirements", not "no encryption".

**Answer again, and take the key out of `Info.plist` until then,** before France is added, before an
algorithm is added that isn't a published standard, and before any build whose protocol or source isn't
public. Xcode Cloud makes no archive while the key is missing. Builds sent earlier keep their own answer.

## Open before the App Store

- **Bundle identifier:** `dev.getglide.ios`. After the first upload it can't be changed.
- **Screenshots** in the sizes Apple asks for; the walk (`UITests`) takes them at full size.
