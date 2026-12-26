# App Store texts (draft)

Drafts for the listing. Signing, the account, the seller's contact data and the upload are not part of this
repository, and nothing personal belongs in this file.

**Name:** Glide: Remote Desktop ("Glide Remote Desktop" is taken). Under the icon it says "Glide".
**Subtitle (30):** Your computers, in your hand
**Category:** Productivity; second: Utilities
**Price:** free, no purchases
**Age rating:** no objectionable content; no web browsing by the app itself

**Promotional text (170):**
Use your Mac, Windows PC or Linux computer from your iPhone or iPad. Encrypted, free and open
source. No account.

**Description:**

> Glide shows the screen of your computer on your iPhone or iPad and lets you use it, with sound.
>
> TOUCH THAT FEELS RIGHT
> • Tap directly on the picture. On an iPhone one finger also moves the pointer; the whole screen can be a trackpad, too
> • Scroll with two fingers, pinch to zoom, hold for a right-click
> • Esc, Tab, Ctrl, Alt, Cmd or Windows, arrows and F keys above the keyboard
>
> MADE FOR THE IPAD
> • Keyboard, trackpad, mouse and Apple Pencil
> • Split View, several windows and external displays
>
> YOUR COMPUTERS AT A GLANCE
> • The list shows each computer's own screen as you left it, only on your device. You can turn that off
>
> YOURS ALONE
> • Your computer, your device. No account, and nobody in between can look in
> • Every connection is encrypted from end to end. You pair once with six digits
> • No tracking, no ads, no data collected
> • The clipboard is only used when you tap Paste or Copy
>
> You need Glide on the computer you want to control. It is free: getglide.dev. Both devices must be in the
> same network, or connected with a VPN.
>
> Glide is open source.

**Keywords (100):** remote,desktop,screen,mac,windows,linux,pc,control,trackpad,mouse,keyboard,open source,screen sharing

**Support URL:** https://getglide.dev
**Privacy policy URL:** https://github.com/sudoBrandino/glide/blob/main/docs/PRIVACY.md

**App privacy:** Data Not Collected. (The manifest is `Glide/PrivacyInfo.xcprivacy`.)

**Notes for the review:** Glide needs a computer to connect to. The review team can install the free
app from getglide.dev on a Mac, allow it to be controlled in Glide → Settings → This Computer, choose Pair New
Viewer… on the same page, and tap Pair in the app, or type the address shown there. A video of pairing and a session helps, because
the review may have no second computer at hand.

## Encryption

The answer to Apple's export question is "none of these algorithms", and `ITSAppUsesNonExemptEncryption` in Info.plist is
NO, so that Apple doesn't ask with every build. The reason: everything is encrypted with what the system brings
(CryptoKit: X25519, ChaCha20-Poly1305, SHA-256), put together by the published Noise protocol, and the source is public.
If the app ever gets encryption from anywhere else, the seller has to answer again. Look at the French rules before
the app is offered in the App Store in France.

## Open before the App Store

- **Bundle identifier:** `dev.getglide.ios`. After the first upload it can't be changed.
- **Screenshots** in the sizes Apple asks for; the walk (`UITests`) takes them at full size.
