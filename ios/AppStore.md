# App Store texts (draft)

Drafts for the listing. Signing, the account, the seller's contact data and the upload are not part of this
repository, and nothing personal belongs in this file.

**Name:** Glide Remote Desktop
**Subtitle (30):** Your computers, from anywhere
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
> • Tap directly on the picture, or use the whole screen as a trackpad
> • Scroll with two fingers, pinch to zoom, hold for a right-click
> • Esc, Tab, Ctrl, Alt, Cmd or Windows, arrows and F keys above the keyboard
>
> MADE FOR THE IPAD
> • Keyboard, trackpad, mouse and Apple Pencil
> • Split View, several windows and external displays
>
> YOURS ALONE
> • Your computer, your device. No account, and nobody in between can look in
> • Every connection is encrypted from end to end. You pair once by comparing six digits
> • No tracking, no ads, no data collected
> • The clipboard is only used when you tap Paste or Copy
>
> You need Glide on the computer you want to control. It is free: getglide.dev. Both devices must be in the
> same network, or connected with a VPN such as Tailscale.
>
> Glide is open source.

**Keywords (100):** remote,desktop,screen,mac,windows,linux,pc,control,trackpad,mouse,keyboard,open source,screen sharing

**Support URL:** https://getglide.dev
**Privacy policy URL:** https://github.com/sudoBrandino/glide/blob/main/docs/PRIVACY.md

**App privacy:** Data Not Collected. (The manifest is `Glide/PrivacyInfo.xcprivacy`.)

**Notes for the review:** Glide needs a computer to connect to. The review team can install the free
app from getglide.dev on a Mac, allow it to be controlled in Glide → Settings → This Computer, choose Glide →
Pair New Viewer…, and add the address shown there. A video of pairing and a session helps, because
the review may have no second computer at hand.

## Open before the first upload

- **Encryption:** Glide encrypts with published standard algorithms (X25519, ChaCha20-Poly1305, SHA-256
  through CryptoKit). Whoever uploads has to answer Apple's export questions; `ITSAppUsesNonExemptEncryption` is
  therefore not set in Info.plist.
- **Bundle identifier:** `dev.getglide.ios` is a placeholder until the account exists. Changing it later
  means a new app.
- **PRIVACY.md** must mention the app and the computers it can find while they wait to be paired.
- **Screenshots** in the sizes Apple asks for; the walk (`UITests`) takes them at full size.
