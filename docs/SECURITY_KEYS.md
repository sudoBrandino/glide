# Security keys over a Glide session (design)

**Status: SSH agent forwarding is built on both sides, experimental and off by default (phase
5); everything else is research and design.** Written 2026-12-14. The protocol and policy
groundwork (phase 3 of [§9](#9-phased-plan)) is in place: the wire format is
[PROTOCOL.md §7](PROTOCOL.md#7-security-keys-v18), and the Glide Cloud permission is honoured,
default deny. Both sides of SSH agent forwarding are in: the Windows viewer (phase 5a) and the
Mac host (5b: the channels and the agent socket, [§3.3](#using-ssh-agent-forwarding)). Nothing is
forwarded unless both sides' switches are on, and Glide Cloud sessions keep it off until the
`session.security_key` audit events exist.

The goal: plug a YubiKey into the Windows PC (the viewer) and use it on the Mac (the host) during
a Glide session, the way it would work if the key were plugged into the Mac. A YubiKey is several
devices in one, and each needs a different answer, so this page takes each use on its own:
what works today, what it would take, what only the owner can provide, and how much work it is.
The security model comes before any of it ships ([§7](#7-security-model)).

A YubiKey 5 presents three separate USB interfaces: a HID keyboard (OTP), a HID FIDO device
(U2F/FIDO2) and a CCID smart card (PIV, OATH, OpenPGP)
([Yubico: physical interfaces](https://docs.yubico.com/yesdk/users-manual/yubikey-reference/transports/overview.html)).

Claims are cited inline. **UNCONFIRMED** marks anything not confirmed from a primary source, or
confirmed only by a forum answer, and "inference" marks a conclusion drawn from reading code.

## Summary

| Use | Verdict | Blocker | Effort |
|---|---|---|---|
| [OTP / static password](#1-otp-and-static-password) | **Works today** | None; needs a test on real hardware | ½ day of testing |
| [FIDO2 in Chrome/Edge on the Mac](#23-design-b-chromium-webauthenticationproxy) (design B) | **Feasible, no Apple approval** | Whether webauthn.dll accepts a foreign origin from a non-browser app (spike S1) | ~3 weeks |
| [FIDO2 everywhere on the Mac](#22-design-a-raw-ctap-tunnel-and-a-virtual-ctaphid-device) (design A: Safari, native apps, `ssh` sk keys) | **Feasible, blocked on Apple** | `com.apple.developer.hid.virtual.device` entitlement (Apple Developer Program + request); raw CTAP on the PC needs YubiKey firmware ≥ 5.8 or an admin-installed helper | ~5 weeks + Apple's wait |
| [SSH and git signing](#33-ssh-and-git-signing-agent-forwarding-recommended) (agent forwarding) | **Feasible, nothing to request** | Windows agent support for the key type (spike S4) | ~1–2 weeks |
| [PIV for keychain apps](#32-option-p1-a-cryptotokenkit-persistent-token) (CryptoTokenKit token) | Feasible, partial | macOS login and `sudo` with a persistent token UNCONFIRMED; extension signing | ~4 weeks |
| [PIV as a real reader](#34-option-p3-a-virtual-usb-ccid-reader) (login window, `sudo`, any PC/SC app) | Feasible, blocked on Apple; now part of [USB redirection](USB_REDIRECTION.md) | `IOUSBHostControllerInterface` entitlement, granted case by case | ~5 weeks + Apple's wait |
| [OATH (Yubico Authenticator)](#41-oath-yubico-authenticator) | Use the PC app today | Native needs the reader above | — |
| [OpenPGP](#42-openpgp) | gpg-agent forwarding | Same as SSH | ~1 week after SSH |

**Recommended order** ([§9](#9-phased-plan)): test OTP; run four short spikes; ship SSH agent
forwarding and design B (no Apple dependency); ask Apple for the HID entitlement in parallel;
build design A once it is granted.

**What only the owner can provide:**

- **Apple Developer Program membership** (Developer ID). Glide.app is self-signed today
  ([RELEASING.md](RELEASING.md#releasing-without-production-signing)). Every
  Apple-gated option here needs a provisioning profile, and so a team ID.
- **The entitlement requests** to Apple, under that account:
  `com.apple.developer.hid.virtual.device` (design A) and
  `com.apple.developer.usb.host-controller-interface` (general USB redirection, which the owner
  chose on 2026-12-16; the owner enrols on 2026-12-18). The texts to submit, and how, are in
  [USB_REDIRECTION.md](USB_REDIRECTION.md#appendix-a-feedback-assistant-request-usb-host-controller-interface)
  (Appendix A, Feedback Assistant; Appendix B, the Capability Request).
- **The YubiKey's firmware version** (`ykman info`, or the Yubico Authenticator's About screen).
  5.8 or later lets the PC reach FIDO without admin rights ([§2.2](#windows-end-raw-ctap)).
- **Which browser the owner signs in with on the Mac.** Design B covers Chrome, Edge and Brave only.
- **Admin consent on the PC**, only if the key is older than 5.8 and design A is wanted.

---

## 1. OTP and static password

**Verdict: already works, nothing to build. It needs a test on real hardware.**

The OTP interface is a USB keyboard. When touched, the key types a Yubico OTP (44 modhex
characters), an OATH-HOTP code or a static password, then Enter: "OTP interface output is sent
as a series of keystrokes from a virtual HID keyboard", with no special driver
([Yubico: physical interfaces](https://docs.yubico.com/yesdk/users-manual/yubikey-reference/transports/overview.html),
[Touch triggered OTP](https://developers.yubico.com/Developer_Program/Guides/Touch_triggered_OTP.html)).
Windows merges every keyboard into one input stream, and the viewer doesn't filter by device:

- While the session window has focus, the viewer installs a `WH_KEYBOARD_LL` hook
  (`windows/src/win/app.rs`, `install_hook` / `ll_keyboard`). A low-level hook sees keyboard input
  from every device on the input desktop
  ([LowLevelKeyboardProc](https://learn.microsoft.com/en-us/windows/win32/winmsg/lowlevelkeyboardproc)).
  Keys don't go through raw input (raw input is registered only for the mouse in relative mode),
  so no device is checked or excluded.
- `handle_key` maps the set-1 scancode to a USB HID usage (`windows/src/hid.rs`,
  `scancode_to_hid`) and sends `Key {hid_usage, down}` (PROTOCOL.md §3). The hook returns 1, so
  the string doesn't also reach a Windows app.
- The Mac host posts a CGEvent with the Mac key code at the same position
  (`mac/Sources/glide-host/InputInjector.swift`, `key(usage:down:)`).

The path is positional from end to end, as if the key were plugged into the Mac: the key sends
HID usages, Windows turns them into scancodes, Glide turns them back into the same usages, and
the Mac's input source turns them into characters. Modhex (`cbdefghijklnrtuv`) exists "to achieve
a keyboard layout independent encoding"
([Yubico: Modhex](https://developers.yubico.com/OTP/Modhex_Converter.html),
[OTPs explained](https://developers.yubico.com/OTP/OTPs_Explained.html)). A static password with
symbols depends on the Mac's input source, as it would when the key is plugged into the Mac.

**What to test** (once, on the owner's PC and Mac):

1. Touch the key in TextEdit on the Mac: 44 lowercase modhex characters, then a new line.
2. Touch it in a Safari password field (Secure Event Input is on there) and, with a
   static-password slot, at the macOS lock screen. Glide types into both already, but nobody
   has tried a 44-key burst at the key's typing speed.
3. Caps Lock on. With lock-key sync (PROTOCOL.md §3.6 `LockState`) the Mac's Caps Lock follows
   the PC's, so an OTP comes out in uppercase and fails, exactly as it would on a local keyboard.
4. A long touch (slot 2), and a static password with Shift characters.

**Edges found in the code** (expected behavior, not bugs):

- In a managed view-only session (`control: false`) the hook lets keys through to Windows, so the
  OTP is typed on the PC.
- On the paused "Disconnected" screen a plain Enter connects (`handle_key`), so the OTP's
  trailing Enter starts a connection instead of being typed.
- If the viewer window doesn't have focus, the OTP goes to whichever PC app does. That is the
  same as any keyboard.
- **Not covered:** OTP *challenge-response* (HMAC-SHA1, used by KeePassXC and others) talks to
  the OTP interface with HID feature reports, not keystrokes, so it is not forwarded. Nothing
  in this design forwards it. It would need its own raw-HID path, and the same Windows HID
  limits as FIDO apply (UNCONFIRMED whether Windows restricts the OTP interface the same way).

Security: an OTP is a one-time bearer secret. It crosses the session like any typed password,
inside the Noise-encrypted record layer ([PROTOCOL.md](PROTOCOL.md) §2), so this adds no new
exposure.

---

## 2. FIDO2 / WebAuthn / passkeys on the Mac

### 2.1 The constraints

**On the PC (Windows):**

- Since Windows 10 1903, browsers and apps "don't have direct access to the FIDO2 transports"
  when Windows' WebAuthn APIs are in use
  ([Microsoft Learn: WebAuthn APIs](https://learn.microsoft.com/en-us/windows/security/identity-protection/hello-for-business/webauthn-apis)).
  Yubico puts it concretely: "Under Windows 10 (1903 or later) access to FIDO devices is
  restricted and requires running as Administrator"
  ([python-fido2 README](https://github.com/Yubico/python-fido2/blob/main/README.adoc)); the
  YubiKey manual says the same for FIDO management tools
  ([YubiKey 5 FIDO](https://docs.yubico.com/hardware/yubikey/yk-tech-manual/yk5-apps-fido.html)).
  So an **elevated** process can still open the FIDO HID interface and speak raw CTAPHID. That
  is Yubico's statement; Microsoft doesn't spell out the admin exception (UNCONFIRMED from
  Microsoft).
- The supported non-admin path is `webauthn.dll`. Its current header
  ([microsoft/webauthn `webauthn.h`](https://github.com/microsoft/webauthn/blob/master/webauthn.h),
  `WEBAUTHN_API_CURRENT_VERSION = WEBAUTHN_API_VERSION_9`) **takes the full clientDataJSON, never a
  raw clientDataHash, and exposes no raw CTAP**. The only client-data input is
  `WEBAUTHN_CLIENT_DATA { dwVersion; cbClientDataJSON; pbClientDataJSON; pwszHashAlgId }`, and
  Windows hashes it itself. Version 9 adds, to both the MakeCredential and GetAssertion options,
  `pwszRemoteWebOrigin` ("Web Origin. For Remote Web App scenario."), the options as WebAuthn
  JSON (`pbPublicKeyCredentialCreationOptionsJSON` / `…RequestOptionsJSON`) and an authenticator
  id from the new `WebAuthNGetAuthenticatorList`. The plugin APIs (`webauthnplugin.h`) go the
  other way (Windows calling a software passkey manager) and can't reach a hardware key.
- This is the central problem. **A CTAP authenticator only ever sees `clientDataHash`**
  ([CTAP 2.2 §6.1, §6.2](https://fidoalliance.org/specs/fido-v2.2-ps-20250714/fido-client-to-authenticator-protocol-v2.2-ps-20250714.html)),
  so a forwarder that receives raw CTAP on the Mac (as a USB key would) has only the hash, and
  `webauthn.dll` needs the JSON. The hash can't be inverted, so **raw CTAP from the Mac can't be
  translated into a `webauthn.dll` call**. A forwarder must do one of:
  1. get raw CTAP access on the PC (admin, or the CCID route below) and forward CTAP unchanged
     (design A);
  2. intercept WebAuthn *above* CTAP on the Mac, where clientDataJSON is still known (or still
     to be built), and call `webauthn.dll` on the PC with it (design B).
- Microsoft's own RDP WebAuthn redirection carries raw CTAP CBOR with a "Client data hash"
  ([MS-RDPEWA](https://learn.microsoft.com/en-us/openspecs/windows_protocols/ms-rdpewa/)), so the
  Windows RDP client has some hash-taking path. It isn't in the public header (how the client
  submits it is UNCONFIRMED), so Glide can't use it.
- **New with YubiKey firmware 5.8:** "YubiKey firmware v5.8 and later, supports FIDO over Chip Card
  Interface Device (CCID) and allows CTAP 2.x commands… FIDO operations can run through the
  operating system's smart card stack (PC/SC)"
  ([YubiKey 5 FIDO: FIDO over CCID](https://docs.yubico.com/hardware/yubikey/yk-tech-manual/yk5-apps-fido.html),
  [firmware 5.8](https://docs.yubico.com/hardware/yubikey/yk-tech-manual/yk5-firmware-5.8.html)).
  PC/SC (`WinSCard`) is open to normal users, so on a 5.8+ key the viewer can send raw CTAP
  (CTAP 2.2 §11.3, `NFCCTAP_MSG` `0x10` with `NFCCTAP_GETRESPONSE` `0x11` for status) **without
  admin rights**. That a non-admin process can actually do this on Windows hasn't been tested
  (UNCONFIRMED, spike S2). Keys before 5.8 don't have it (inference from the docs).

**On the Mac:**

- **Chrome** talks to keys itself: `HidServiceMac` enumerates IOKit HID devices and
  `FidoHidDiscovery` keeps those on usage page `0xF1D0`
  ([hid_service_mac.cc](https://chromium.googlesource.com/chromium/src/+/main/services/device/hid/hid_service_mac.cc),
  [fido_hid_discovery.cc](https://chromium.googlesource.com/chromium/src/+/main/device/fido/hid/fido_hid_discovery.cc)).
  A virtual `IOHIDUserDevice` is an `IOHIDDevice` in the kernel, so Chrome should find it
  (inference).
- **Safari** hands WebAuthn to the system with `ASAuthorizationController` and
  `ASAuthorizationSecurityKeyPublicKeyCredentialProvider` (`HAVE_WEB_AUTHN_AS_MODERN`,
  [WebAuthenticatorCoordinatorProxy.mm](https://github.com/WebKit/WebKit/blob/main/Source/WebKit/UIProcess/WebAuthentication/Cocoa/WebAuthenticatorCoordinatorProxy.mm)).
  The system's USB side is closed source: that it finds a virtual CTAPHID device is
  **UNCONFIRMED** (spike S3). **Firefox** also uses the system provider by default and falls back
  to its own IOHIDManager code for AppID and PRF on older macOS
  ([WebAuthnService.cpp](https://github.com/mozilla-firefox/firefox/blob/main/dom/webauthn/WebAuthnService.cpp),
  [authenticator-rs iokit.rs](https://github.com/mozilla/authenticator-rs/blob/master/src/transport/macos/iokit.rs)).
  Native apps use the same system provider
  ([ASAuthorizationSecurityKeyPublicKeyCredentialProvider](https://developer.apple.com/documentation/authenticationservices/asauthorizationsecuritykeypublickeycredentialprovider)).

### 2.2 Design A: raw CTAP tunnel and a virtual CTAPHID device

```
Mac: browser / system ──CTAPHID──► virtual HID device (0xF1D0) ─┐
                                                                │ CTAP CBOR message (not 64-byte packets)
PC:  confirm dialog ◄──── Glide session ◄──────────────────────┘
     └─► YubiKey: CCID (fw ≥ 5.8, no admin)  or  HID via elevated helper (any firmware)
```

The Mac sees a security key, and every client works the way it does with a local key: Safari,
Chrome, Firefox, native apps, `ssh` with `-sk` keys, and PIN entry (the CTAP PIN protocol runs
between the Mac and the key, encrypted under a key both derive, so Glide only relays bytes).

#### Mac end: the virtual device

- **API:** `IOHIDUserDeviceCreateWithProperties` (IOKit, C) or CoreHID's `HIDVirtualDevice`
  (Swift, macOS 15+, [Apple](https://developer.apple.com/documentation/corehid/hidvirtualdevice)),
  with the CTAPHID report descriptor (usage page `0xF1D0`, usage `0x01`, 64-byte input and output
  reports; CTAP 2.2 §11.2).
- **Entitlement: required, and root doesn't get around it.** The header says "the entitlement
  "com.apple.developer.hid.virtual.device" is required to validate the source of the device"
  ([IOHIDUserDevice.h](https://raw.githubusercontent.com/apple-oss-distributions/IOKitUser/main/hidsystem.subproj/IOHIDUserDevice.h)).
  The kernel checks only entitlements: the old administrator-privilege check has been commented
  out since 10.12
  ([IOHIDResourceUserClient.cpp](https://github.com/apple-oss-distributions/IOHIDFamily/blob/main/IOHIDFamily/IOHIDResourceUserClient.cpp)).
  The entitlement is documented for macOS 10.15+ as "whether the driver creates a virtual HID
  device" ([Apple](https://developer.apple.com/documentation/bundleresources/entitlements/com.apple.developer.hid.virtual.device)),
  and CoreHID's virtual device needs the same one.
- **How it is granted:** as a **Capability Request** on the App ID, in the developer account:
  Certificates, Identifiers & Profiles → Identifiers → the App ID → *Capability Requests* →
  *Request*, submitted by the Account Holder, with its status on the same tab
  ([Apple: Capability Requests](https://developer.apple.com/help/account/capabilities/capability-requests/)).
  That is where Apple takes requests for managed capabilities now. DTS's earlier answer pointed to
  the DriverKit entitlement request form ([forum](https://developer.apple.com/forums/thread/764540),
  [form](https://developer.apple.com/contact/request/system-extension/), which now asks for a
  sign-in), and DriverKit entitlements now appear as Capability Requests in the portal (one
  developer's account, [usbipd-mac](https://github.com/beriberikix/usbipd-mac/blob/main/Documentation/development/entitlement-validation.md),
  UNCONFIRMED). That HID Virtual Device is in the list is UNCONFIRMED until the account exists; if
  it isn't, use the form. The text to submit is in
  [USB_REDIRECTION.md Appendix B](USB_REDIRECTION.md#appendix-b-capability-request-hid-virtual-device).
  There is no development-only variant. Disabling AMFI works for local tests in a VM. Turnaround
  and the odds of approval are UNCONFIRMED. It needs a team ID and a provisioning profile, so
  Apple Developer Program membership comes first.
- **Prompts:** per DTS, the Accessibility prompt for virtual devices is tied to keyboards, mice
  and touchpads, so a FIDO device shouldn't trigger it
  ([forum](https://developer.apple.com/forums/thread/822647), UNCONFIRMED in Apple docs).
- **Alternative:** a HIDDriverKit system extension (`IOUserHIDDevice`, as
  [Karabiner-DriverKit-VirtualHIDDevice](https://github.com/pqrs-org/Karabiner-DriverKit-VirtualHIDDevice)
  does). It needs more entitlements from the same form
  ([`driverkit.family.hid.virtual.device`](https://developer.apple.com/documentation/bundleresources/entitlements/com.apple.developer.driverkit.family.hid.virtual.device),
  `driverkit.userclient-access`) and user approval in System Settings. Use it only if Apple
  grants DriverKit but not the plain entitlement.
- **Prior art:** GitHub's SoftU2F used a kext and is archived
  ([SoftU2F](https://github.com/github/SoftU2F)). No maintained macOS virtual-FIDO project was
  found (UNCONFIRMED that none exists).
- **What the device does:**
  - It implements CTAPHID itself: `INIT` channel allocation, `PING`, `MSG` (U2F), `CBOR`,
    `CANCEL` and `WINK`.
  - It reassembles each request into one CTAP message and forwards that, so a 1–7 KB message
    costs one round trip, not dozens of 64-byte packets.
  - While the PC waits for confirmation and a touch, it answers `CTAPHID_KEEPALIVE` with
    `STATUS_UPNEEDED` locally at least every 100 ms (CTAP 2.2 §11.2.9.1.7), so the browser
    doesn't time out on a relayed link.
  - It exists only while a session with the feature on is up, and goes away on disconnect.

#### Windows end: raw CTAP

The PC end must reach the key below `webauthn.dll`, so it can send CTAP exactly as received.
There are two routes:

- **(A1) CCID, firmware ≥ 5.8, no admin:** WinSCard `SCardConnect` (`SCARD_SHARE_SHARED`), SELECT
  the FIDO AID, then `NFCCTAP_MSG` and `NFCCTAP_GETRESPONSE`, with APDU chaining (CTAP 2.2 §11.3;
  [SCardConnect](https://learn.microsoft.com/en-us/windows/win32/api/winscard/nf-winscard-scardconnecta)).
  A transaction left idle for more than 5 s resets the card
  ([SCardBeginTransaction](https://learn.microsoft.com/en-us/windows/win32/api/winscard/nf-winscard-scardbegintransaction)),
  so don't hold a transaction across a user-presence wait. Poll with `NFCCTAP_GETRESPONSE`
  instead (to verify in S2).
- **(A2) HID through an elevated helper, any firmware:** a small Windows service, installed with
  admin consent (by the MSI), that opens the FIDO HID interface and serves exactly one client: the
  signed-in user's viewer, over a named pipe with an ACL for that user. It is a new privileged
  component, so it must stay tiny: a CTAPHID transport and the same command filter ([§7.3](#73-what-the-pc-allows)).
  It must never take requests from anything but the viewer.

#### Security and effort

Security: the PC's confirmation shows the CTAP2 `rp.id` / `rpId`, which are plain strings
(CTAP 2.2 §6.1, §6.2). It can't show the *origin*, because clientDataJSON never reaches the key.
U2F (CTAP1) requests carry only the SHA-256 of the AppID, so the PC can show only "a U2F site"
(and a name, if the hash is a known one). See [§7](#7-security-model).

Effort, about 5 weeks, plus Apple's wait:

- Mac CTAPHID device and transport: about 1.5 weeks.
- PC CCID transport: about 1 week.
- Elevated helper and its installer: about 1.5 weeks, and only if needed.
- Protocol, filter and confirmation UI: about 1 week.

### 2.3 Design B: Chromium `webAuthenticationProxy`

```
Mac: Chrome ─► Glide extension (webAuthenticationProxy) ─► native messaging ─► Glide.app ─┐
                                                                                          │ request JSON + origin
PC:  confirm dialog (origin) ─► webauthn.dll (Windows Security UI) ─► YubiKey ◄───────────┘
```

Chrome has an extension API made for exactly this: `chrome.webAuthenticationProxy` "lets remote
desktop software running on a remote host intercept WebAuthn requests"
([Chrome docs](https://developer.chrome.com/docs/extensions/reference/api/webAuthenticationProxy);
permission `webAuthenticationProxy`, Chrome 115+, Linux, macOS and Windows). Edge supports it too
([Edge API support](https://learn.microsoft.com/en-us/microsoft-edge/extensions/developer-guide/api-support)).

**How the proxy works:**

- The extension calls `attach()`, and only one extension can be attached at a time. It then
  receives `onCreateRequest` and `onGetRequest` with `requestDetailsJson`: the options in WebAuthn
  JSON form.
- Chrome injects the calling page's origin into the request as `remoteDesktopClientOverride
  {origin, sameOriginWithAncestors}`
  ([authenticator_common_impl.cc](https://source.chromium.org/chromium/chromium/src/+/main:content/browser/webauth/authenticator_common_impl.cc),
  [value_conversions.cc](https://source.chromium.org/chromium/chromium/src/+/main:components/webauthn/json/value_conversions.cc)).
- The extension answers with `completeCreateRequest` / `completeGetRequest`, whose `responseJson`
  is `PublicKeyCredential.toJSON()`. **The remote side supplies the clientDataJSON.**
- `onIsUvpaaRequest` answers "is a platform authenticator available".
- `onRemoteSessionStateChange` fires when a native app drops a file named after the extension id
  into `<UserDataDir>/WebAuthenticationProxyRemoteSessionStateChange`. Glide.app can use that to
  tell the extension when a session starts and ends.

**On the PC**, the viewer builds clientDataJSON (`type`, `challenge`, the Mac page's `origin`,
`crossOrigin`) and calls `WebAuthNAuthenticatorMakeCredential` / `GetAssertion`, with
`pwszRemoteWebOrigin` set where version 9 is available. Windows shows its own security-key UI on
the PC: PIN, touch, and Windows Hello or a phone, which comes for free.

**The open question (spike S1):** will `webauthn.dll` accept clientDataJSON with a foreign origin
from `glide-client.exe`?

- Evidence for: Chrome on Windows builds clientDataJSON itself and passes it in, including a
  foreign origin under its own remote-desktop override
  ([webauthn_api.cc](https://source.chromium.org/chromium/chromium/src/+/main:device/fido/win/webauthn_api.cc)).
  Version 9's `pwszRemoteWebOrigin` suggests Microsoft supports remote origins explicitly.
- Evidence against: none found, but no Microsoft statement either way. **UNCONFIRMED.**
- Not an option: Chrome Remote Desktop's own client goes through *Chrome* on the client, and
  Chrome allows the override only for origins in the `WebAuthenticationRemoteDesktopAllowedOrigins`
  policy on a managed, affiliated browser
  ([chrome_web_authentication_delegate_base.cc](https://source.chromium.org/chromium/chromium/src/+/main:chrome/browser/webauthn/chrome_web_authentication_delegate_base.cc),
  [Chrome policy](https://chromeenterprise.google/policies/#WebAuthenticationRemoteDesktopAllowedOrigins)).
  Glide calls `webauthn.dll` directly instead, so that gate doesn't apply.

**What it covers:** Chrome, Edge, Brave and other Chromium browsers on the Mac, with any
authenticator the PC has. It doesn't cover Safari, Firefox, native apps or `ssh`. Chrome's
passkey UI on the Mac is bypassed while the proxy is attached, so iCloud Keychain passkeys in
Chrome are unavailable for the session (inference from how the proxy intercepts; to verify).

**Install requirements (no Apple approval, no admin):**

- The extension. Off-store installs on macOS Chrome need developer mode (unpacked) or enterprise
  policy. A Chrome Web Store listing would need review of a sensitive permission (UNCONFIRMED
  whether the store accepts it).
- A native messaging host manifest in
  `~/Library/Application Support/Google/Chrome/NativeMessagingHosts/` that points at Glide.app
  ([native messaging](https://developer.chrome.com/docs/extensions/develop/concepts/native-messaging)).
- Glide.app can write both itself, per user.

**Security:** the best of the options. The PC sees the real **origin** (it builds clientDataJSON
itself), and the Windows Security dialog is trusted UI on the PC.

**Effort: about 3 weeks.**

- Extension and native host: about 1 week.
- PC `webauthn.dll` caller and JSON ⇄ struct conversion: about 1 week.
- Protocol, confirmation UI and settings: about 1 week.

### 2.4 Rejected or secondary options

- **A passkey provider extension (`ASCredentialProviderExtension`, macOS 14+).**
  - It gets `clientDataHash`, `relyingPartyIdentifier`, `allowedCredentials`, UV preference and
    extension inputs, **never clientDataJSON**
    ([ASPasskeyCredentialRequest](https://developer.apple.com/documentation/authenticationservices/aspasskeycredentialrequest),
    [ASPasskeyCredentialRequestParameters](https://developer.apple.com/documentation/authenticationservices/aspasskeycredentialrequestparameters)).
    So it has the same hash-only problem as design A, with fewer benefits.
  - It appears in the *passkey* (platform) path, not the security-key path. WebKit drops the
    platform request when `authenticatorAttachment` is `cross-platform` (inference from
    WebAuthenticatorCoordinatorProxy.mm), so requests for a security key only would never reach it.
  - Developers report that providers can return only `none` attestation with a zeroed AAGUID
    ([forum](https://developer.apple.com/forums/thread/761139), UNCONFIRMED by Apple), so an RP
    that requires YubiKey attestation (AAL3, enterprise policies) rejects it.
  - It needs the AutoFill credential provider entitlement (a provisioning profile), and the user
    must enable it in System Settings.
  - **Rejected:** it needs raw CTAP on the PC anyway, and design A does more with that.
- **A Safari web extension that replaces `navigator.credentials` in the page.** It runs in every
  page's main world. It is fragile, an obvious phishing and integrity risk, and breaks with
  WebKit changes. **Rejected.**
- **Whole-USB redirection** (the VirtualHere, Citrix and Jump approach).
  - It needs a kernel USB filter driver on the PC (signed, admin) and a virtual USB host
    controller on the Mac (`IOUSBHostControllerInterface`, whose
    `com.apple.developer.usb.host-controller-interface` entitlement is requested through Feedback
    Assistant, per DTS: [forum](https://developer.apple.com/forums/thread/802495)).
  - It hands the Mac the whole key, including reset and management, with nothing for the PC to
    inspect.
  - **Rejected for FIDO.** The same Mac API reappears for smart cards in
    [§3.4](#34-option-p3-a-virtual-usb-ccid-reader).
  - **Update (2026-12-16):** the owner chose general USB redirection as a feature of its own,
    [USB_REDIRECTION.md](USB_REDIRECTION.md). The PC side needs no driver of Glide's: usbipd-win
    provides it (admin once, to install and to bind a device). It gives the Mac the whole device
    with no per-request confirmation, so it doesn't replace designs A and B for FIDO; it adds
    whole-device use for whoever accepts that trade.

### 2.5 Recommendation for FIDO2

1. **Design B first.** It needs nothing from Apple, no admin and no new firmware, it has the
   strongest security properties (origin visible on the PC), and it covers the most common case
   (signing in to web apps in Chrome or Edge). The go/no-go is spike S1.
2. **Request the HID entitlement now**, in parallel, as soon as there is an Apple Developer Program
   membership. Approval is out of our hands and may take a while.
3. **Design A once it is granted**, for Safari, native apps and `ssh` sk keys. Use route A1 if the
   owner's key is 5.8+ (spike S2). Use route A2 (the admin helper) only if not, and only as an
   opt-in component.

---

## 3. PIV / smart card

PIV covers SSH keys, code signing, S/MIME, TLS client certificates, and macOS smart-card login,
screen unlock and `sudo` (macOS has built-in PIV support since 10.15 and needs certificates in
slots 9a and 9d: [Apple deployment guide](https://support.apple.com/guide/deployment/depc47f60521/web)).

### 3.1 Windows end (shared by every option)

WinSCard gives a normal user process APDU access to the YubiKey's CCID interface:
`SCardEstablishContext` (user scope), `SCardConnect` with `SCARD_SHARE_SHARED`, `SCardTransmit`,
and transactions to keep a multi-APDU operation (VERIFY then GENERAL AUTHENTICATE) atomic
([SCardEstablishContext](https://learn.microsoft.com/en-us/windows/win32/api/winscard/nf-winscard-scardestablishcontext),
[SCardConnect](https://learn.microsoft.com/en-us/windows/win32/api/winscard/nf-winscard-scardconnecta)).
Two details are UNCONFIRMED:

- No Microsoft page says in so many words that no admin is needed (it is the standard model, and
  Yubico's own tools run unelevated).
- How Windows' smart card service and the Yubico minidriver contend for the card while Glide
  holds a transaction.

The 5 s idle-transaction reset applies, so never hold a transaction across a PIN prompt.

### 3.2 Option P1: a CryptoTokenKit persistent token

A token extension in Glide.app publishes the PIV certificates read on the PC as a CryptoTokenKit
token. Private-key operations come back to the PC as "sign this digest with slot 9a" requests.

- **APIs:** `TKTokenDriver` with `TKTokenDriver.Configuration.addTokenConfiguration(for:)` (macOS
  10.15+) creates a persistent token that needs no reader
  ([Apple](https://developer.apple.com/documentation/cryptotokenkit/tktokendriver/configuration)).
  `tokenSession(_:sign:keyObjectID:algorithm:)` returns the signature
  ([Apple](https://developer.apple.com/documentation/cryptotokenkit/tktokensessiondelegate/tokensession(_:sign:keyobjectid:algorithm:))).
- **Covers:** keychain-aware apps.
  - TLS client certificates in Safari and Chrome, and S/MIME in Mail.
  - `ssh` through Apple's CryptoTokenKit PKCS#11 provider `ssh-keychain.dylib`
    ([Apple OpenSSH ssh.c](https://github.com/apple-oss-distributions/OpenSSH/blob/main/openssh/ssh.c)).
  - Code signing with a token identity (UNCONFIRMED).
- **Doesn't cover:** apps that want a PC/SC reader (Yubico Authenticator, `ykman`, YKCS11, which
  "use PCSC as a backend": [YKCS11](https://developers.yubico.com/yubico-piv-tool/YKCS11/)).
  Smart-card *login* and `sudo` via `pam_smartcard` look for "an appropriate smartcard in the
  reader attached to the local machine"
  ([pam_smartcard(8)](https://github.com/apple-oss-distributions/pam_modules/blob/main/modules/pam_smartcard/pam_smartcard.8)).
  Whether a persistent token qualifies is **UNCONFIRMED**, and probably not.
- **Security:** good. The PIN is typed on the PC (the viewer prompts for it before VERIFY), so a
  compromised Mac never sees it, and the PC knows which slot and which app is asking. It can't see
  what the digest is of.
- **Needs:** an app extension (sandboxed, signed with the app). Whether a self-signed app's
  extension loads, and which entitlements a non-smart-card persistent token needs, are
  UNCONFIRMED. Assume the Developer ID is needed.
- **Effort:** about 4 weeks.

### 3.3 SSH and git signing: agent forwarding (recommended)

For SSH, and for git commit signing with SSH keys, Glide doesn't need to forward the card at all.
It can forward the *agent* instead, the same idea as `ssh -A`:

- **Mac:** Glide.app listens on a Unix socket (0600, in a 0700 directory) while a session
  forwards the agent. It never sets `SSH_AUTH_SOCK` or `launchctl setenv` itself: an
  `IdentityAgent` block or an `export` line the user adds points `ssh` at it
  ([below](#using-ssh-agent-forwarding)).
- **Session:** every agent message crosses it.
- **PC:** the viewer connects to the Windows OpenSSH agent (`\\.\pipe\openssh-ssh-agent`), or to
  a PIV- or FIDO-aware agent the user runs.
- **Works with:**
  - PIV keys, through any PKCS#11-capable agent on the PC.
  - FIDO `-sk` keys, which Win32-OpenSSH signs through `webauthn.dll`, so without admin rights
    (UNCONFIRMED from official release notes; reported in
    [PowerShell/openssh-portable#541](https://github.com/PowerShell/openssh-portable/pull/541)
    and [Win32-OpenSSH issues](https://github.com/PowerShell/Win32-OpenSSH/issues/2408); spike
    S4). Signing with an `ecdsa-sk` key through Glide was confirmed on the owner's hardware on
    2026-12-15 ([§8](#s4-results-so-far-owners-pc-december-2026)).
- **Security:**
  - With OpenSSH's agent restriction, the client sends `session-bind@openssh.com`, which binds
    each agent connection to the destination server's host key
    ([OpenSSH agent restriction](https://www.openssh.com/agent-restrict.html)). So the PC can show
    "sign in to *host key SHA256:…* (github.com, from known_hosts)" before it signs.
  - Every signature still needs a touch when the key requires one.
- **Effort:** about 1–2 weeks. It is the cheapest high-value piece of this whole page, and it
  needs nothing from Apple.

#### Using SSH agent forwarding

Experimental, off by default on both sides. On the Mac:

1. **Settings → Sharing → Let a connected PC lend its security keys (SSH)** (host.json
   `"securityKeys": {"enabled": true}`). It applies at once: a connected PC is offered the agent
   (or loses it) without reconnecting.
2. On the PC, turn security keys on in the viewer (config.json `"security_keys": true`), then for
   the session in its menu. Every session starts with it off.
3. Point `ssh` at the socket. Glide **never changes `SSH_AUTH_SOCK`** or launchd's environment,
   so the agent you use today (1Password, `ssh-agent`) stays the default. **Copy Setup Lines** in
   Settings, or `glide-host --ssh-agent-setup`, gives both forms for this Mac:

   ```sh
   # One terminal: every key of the PC's agent, while a Glide session forwards it.
   export SSH_AUTH_SOCK="$HOME/Library/Application Support/Glide/agent/agent.sock"
   ```

   ```
   # ~/.ssh/config, at the top (ssh takes the first IdentityAgent it finds): the PC's agent while
   # a Glide session forwards it, your usual agent (a later `Host *` block) otherwise.
   Match exec "test -S '%d/Library/Application Support/Glide/agent/agent.sock' && kill -0 $(cat '%d/Library/Application Support/Glide/agent/agent.pid' 2>/dev/null) 2>/dev/null"
       IdentityAgent "~/Library/Application Support/Glide/agent/agent.sock"
   ```

   The `Match exec` test holds only while the socket exists and the Glide that wrote `agent.pid`
   next to it is still running (it doesn't connect, so no channel opens for every `ssh`): a socket
   a crashed Glide left behind doesn't count, and Glide removes such a leftover when it starts. For a path with a quote, a backslash or a line break, ssh_config
   can't quote it, and the setup lines give only the `export` line.

   To use it for some hosts only, put `Host github.com` (or a `Match host …`) in front of the
   `IdentityAgent` line instead of the `Match exec` line, and accept that `ssh` to those hosts
   finds no agent while no session forwards one.

The socket is `~/Library/Application Support/Glide/agent/agent.sock` (it moves with
`$GLIDE_HOST_CONFIG_DIR`; `glide-host --agent-socket-path` prints it). It exists only while a
session has the agent switched on, and goes when the PC switches it off, the session ends or Glide
quits (or, after a crash, when Glide starts again); a connection that arrives then is closed at
once, and `ssh` carries on without the agent. Glide Cloud sessions don't offer it yet (until the
`session.security_key` audit events exist), whatever the grant says.
Only processes of the same user can connect. Each connection is one channel (at most 8 at once);
the PC sees it labelled with the client's name and pid (`ssh (pid 4242)`), for its log only. A
client that shuts down its write side after its request (`socat`, `nc -N`) still gets the replies
it is waiting for; the channel closes once they are written, when a request times out, or when the
PC closes it. If the client closes its socket completely (Ctrl-C or exit), the channel closes at
once so the PC cancels any open confirmation dialog. The Mac's log (Glide → Open Log) has a line
per channel opened and closed, and one per agent request when the client is handed its reply, when
the channel closes first (a reply the PC sent along with its close counts as handed over), or when
the request times out:

```
session 3: ssh-agent: channel 2: EXTENSION session-bind@openssh.com: success (SUCCESS), 12 ms
session 3: ssh-agent: channel 2: SIGN_REQUEST sk-ecdsa-sha2-nistp256@openssh.com SHA256:… flags 0: success (SIGN_RESPONSE), 4.21 s
```

Each request line gives the request type (an extension by its name), the outcome and the time it
took; a `SIGN_REQUEST` also gives the key's type, the SHA256 of the key blob it names and the
signature flags. That hash is what the PC's dialog shows; for a plain key it is also the
fingerprint `ssh-keygen -l` prints, but for a certificate (`*-cert-v01@openssh.com`) it is the
hash of the whole certificate, not of its key. The outcomes:

- **success**, with the reply type.
- **agent failure**: the PC answered `SSH_AGENT_FAILURE` (or `EXTENSION_FAILURE`). The host can't
  tell why. For a signature: a denial in the dialog (or its 60 s timeout), a second request while
  a dialog is open, or the PC's agent refusing or dropping the request all look the same on the
  wire. Any other request was refused by the viewer's allowlist ([§7.3](#73-what-the-pc-allows))
  or by the PC's agent; the line words it by request type.
- **channel closed**, with who closed it and the §7.6 reason, before a reply: e.g. `by the viewer:
  rate limited` (the PC's rate limits close the channel with reason 8), `by the client`, `session
  ended`.
- **timeout**: no reply after 120 s. For an open client the channel stays open and a reply that
  comes later gets its own line, marked late; for a half-closed client the channel closes instead
  (`closed after timeout (client already stopped writing)`), freeing its channel slot.

The elapsed time and the timeout count only the time the Mac was awake. Each channel logs at most
20 request lines a second; the rest are counted and reported in one line (`N more request lines
not logged`) when the next second starts or the channel ends.

Never key material, data to be signed, signatures or the session-bind payload: the host reads
only those fields of a request, and of a reply only its type (`AgentRequestTracker`, tested in
`glide-selftest`).

Check it with `SSH_AUTH_SOCK=… ssh-add -l` (lists the PC agent's keys) or
`ssh -T git@github.com`. Key management from the Mac (`ssh-add`, `ssh-add -d`, `-x`) is refused
by the PC ([§7.3](#73-what-the-pc-allows)).

### 3.4 Option P3: a virtual USB CCID reader

The highest-fidelity option: the Mac sees a real USB smart card reader with the YubiKey in it, so
everything works, including login, `sudo`, Yubico Authenticator and gpg.

- **API:** `IOUSBHostControllerInterface` (IOUSBHost, macOS 10.15+) is a public user-space virtual
  USB host controller
  ([Apple](https://developer.apple.com/documentation/iousbhost/iousbhostcontrollerinterface)).
  Glide would present a USB CCID device, and macOS's built-in CCID driver would drive it.
- **Entitlement:** `com.apple.developer.usb.host-controller-interface`. Per DTS it is requested
  through Feedback Assistant, not the DriverKit form
  ([forum](https://developer.apple.com/forums/thread/802495)). Whether it gets approved is
  **UNCONFIRMED**: the forum thread shows requests, not grants.
- **APDU forwarding risk:** the Mac can send any APDU. A strict allowlist on the PC is mandatory
  ([§7.3](#73-what-the-pc-allows)). PIN VERIFY carries the PIN in the clear, so the Mac learns
  it, which it does anyway, since the user types it there.
- **Latency:** a PIV signature is about 3–5 APDUs (SELECT, VERIFY, GENERAL AUTHENTICATE, GET
  RESPONSE). On the LAN (~1 ms RTT) that is invisible. Over the Glide Cloud relay (~30–80 ms) it
  adds about 0.1–0.4 s, which is acceptable for a login or a signature.
- **Effort:** about 5 weeks, plus Apple's wait.
- **Now [USB_REDIRECTION.md](USB_REDIRECTION.md).** General USB redirection uses the same
  controller to present the *real* YubiKey, CCID interface included, so the Mac's CCID driver sees
  a real reader. It is not a filtered P3: the Mac gets raw access, with no APDU allowlist, and the
  consent is the PC user's choice of the device (USB_REDIRECTION.md §4.1). A filtered P3, Glide
  presenting its own CCID device and forwarding allowed APDUs, stays possible on the same
  controller if it is wanted later. Approval is less uncertain than written above: a USB/IP client
  for macOS ships a Developer ID provisioning profile with this entitlement
  (USB_REDIRECTION.md §6.1).

### 3.5 Rejected: a vpcd-style ifd-handler

vsmartcard's `vpcd` installs an ifd-handler bundle into
`/usr/local/libexec/SmartCardServices/drivers/` (admin)
([postinstall](https://github.com/frankmorgner/vsmartcard/blob/master/virtualsmartcard/MacOSX/MacOSX_install/postinstall)).
But macOS loads such a bundle **only as the driver of a USB reader that is plugged in**: you must
put a real USB device's VID/PID in its Info.plist, and the virtual reader exists only while that
device is attached ([vsmartcard README](https://frankmorgner.github.io/vsmartcard/virtualsmartcard/README.html);
the maintainer: "you always need an external trigger (i.e. USB device that is attached)",
[issue #275](https://github.com/frankmorgner/vsmartcard/issues/275)). It also needs an admin
install, and its macOS 26 status is UNCONFIRMED. **Rejected.**

### 3.6 Recommendation for PIV

1. Agent forwarding (§3.3) for SSH and git: soon.
2. P1 (token) if the owner wants client certificates or code signing on the Mac.
3. P3 (virtual reader) only if the owner needs smart-card login or `sudo` with the key, and only if Apple
   grants the entitlement.

---

## 4. OATH and OpenPGP

Both ride on the CCID interface, like PIV.

### 4.1 OATH (Yubico Authenticator)

- OATH is reachable only over CCID
  ([YubiKey 5 OATH](https://docs.yubico.com/hardware/yubikey/yk-tech-manual/yk5-apps-oath.html)),
  and the Mac Yubico Authenticator uses PC/SC
  ([yubioath-flutter](https://github.com/Yubico/yubioath-flutter/blob/main/helper/src/oath.rs)).
  So native use needs P3.
- Quirk: yubikit treats a reader as a USB YubiKey only if its name contains "yubico yubikey"
  ([pcsc.rs](https://github.com/Yubico/yubikey-manager/blob/main/crates/yubikit/src/platform/pcsc.rs)).
  A virtual reader would have to use that name.
- **What works today:** run Yubico Authenticator on the PC. Copy the code, and Glide's clipboard
  sync puts it on the Mac. Nothing needs to be built.

### 4.2 OpenPGP

- GnuPG's scdaemon on macOS uses PC/SC (`PCSC.framework`), or its internal CCID driver if it was
  built with libusb ([scdaemon.c](https://github.com/gpg/gnupg/blob/master/scd/scdaemon.c),
  [options](https://www.gnupg.org/documentation/manuals/gnupg/Scdaemon-Options.html)). Native
  use needs P3.
- **Better:** forward gpg-agent's *extra socket*, the restricted socket GnuPG provides for
  forwarding ([GnuPG: agent forwarding](https://wiki.gnupg.org/AgentForwarding)), from Gpg4win
  on the PC to the Mac, alongside the SSH agent.
- Gpg4win's Windows "socket" is an Assuan file holding a port and a nonce, not a Unix socket, so
  the viewer needs a small bridge (UNCONFIRMED details, spike S4).
- **Effort:** about 1 week on top of §3.3.

---

## 5. What other remote desktops do

No product was found that forwards a security key from a **Windows** client into a **macOS**
host. The products that reach a Mac host forward the whole USB device, and their Windows clients
hit the same `webauthn.dll` wall described in §2.1.

| Product | FIDO2 / WebAuthn | Smart card | Into a macOS host? |
|---|---|---|---|
| **Jump Desktop** | Mac viewer: USB-level ("Security keys that require a PIN are also supported"); Windows viewer: API-level, Windows hosts only, and "Hardware security key (FIDO) redirection is no longer offered on Windows viewers where the operating system does not allow it" ([USB docs](https://docs.jumpdesktop.com/viewer/session/usb/), [10.13.4 notes](https://changelog.jumpdesktop.com/jump-desktop-10-beta-8-26geOc)) | via USB (Enterprise, Fluid only) | Mac viewer → Mac host only (Mac hosts implied, UNCONFIRMED) |
| **Microsoft RDP / Windows App** | WebAuthn redirection: CTAP CBOR over the `WebAuthN_Channel` virtual channel ([MS-RDPEWA](https://learn.microsoft.com/en-us/openspecs/windows_protocols/ms-rdpewa/), [setup](https://learn.microsoft.com/en-us/azure/virtual-desktop/redirection-configure-webauthn)); the macOS client is in preview, Windows 365/AVD and Entra passkeys only ([feature matrix](https://learn.microsoft.com/en-us/windows-app/compare-platforms-features)) | SCard calls redirected over rdpdr ([MS-RDPESC](https://learn.microsoft.com/en-us/openspecs/windows_protocols/ms-rdpesc/)) | No: Windows hosts only |
| **Parsec** | Experimental YubiKey USB passthrough, Windows 11 on both ends ([KB](https://support.parsec.app/hc/en-us/articles/33164294687380-Yubikey-Passthrough), page not fetched; UNCONFIRMED details) | — | No |
| **Citrix** | HDX FIDO2 redirection to Windows VDAs (clients Windows, Linux, Mac 2307+), hooked into apps with `CtxWebAuthnHook`; fallback "USB based FIDO2 keys can be redirected using USB redirection" ([config](https://docs.citrix.com/en-us/citrix-virtual-apps-desktops/secure/fido2/configuration.html), [troubleshooting](https://docs.citrix.com/en-us/citrix-virtual-apps-desktops/secure/fido2/troubleshooting)) | macOS VDA: through USB redirection rules ([macOS VDA](https://docs.citrix.com/en-us/mac-vda/configure/general-content-redirection/smartcard-redirection)) | Yes, by USB redirection; Windows client → Mac VDA UNCONFIRMED |
| **Omnissa Horizon** | Native FIDO2 redirection from Windows and Linux clients; Mac clients via USB ([2309 docs](https://docs.vmware.com/en/VMware-Horizon/2309/horizon-remote-desktop-features/GUID-D2BACAFB-D791-4007-A335-6990C11A743B.html)) | Yes | macOS agent: UNCONFIRMED, probably no |
| **Chrome Remote Desktop** | `webAuthenticationProxy` extension plus native host; Mac host support landed in 2025 ([commit](https://github.com/chromium/chromium/commit/3b186f5d114081b6bddae5be2ce3d1cfd6a6495f)); the client path needs a policy-allowed origin | No | Code exists; public availability UNCONFIRMED (looks Google-internal) |
| **Amazon DCV** | WebAuthn redirection through a browser extension on the server, Windows and Linux servers ([docs](https://docs.aws.amazon.com/dcv/latest/adminguide/config-webauthn-redirect.html)) | not on macOS servers | No: the macOS server lists USB, smart card and WebAuthn as "No" ([servers](https://docs.aws.amazon.com/dcv/latest/adminguide/servers.html)) |
| **TeamViewer** | "Virtual Security Key Reader driver", Windows 10+ ([KB](https://www.teamviewer.com/en-us/global/support/knowledge-base/teamviewer-tensor/security/security-key-redirection/)) | Yes | No |
| **HP Anyware** | — | — | No: "Connecting USB devices to the Graphics Agent for macOS is not supported" ([guide](https://anyware.hp.com/components/software-client-for-macos/25.06/documentation/administrators-guide/usb-overview)) |
| **VirtualHere** | Generic USB-over-IP; Mac client driver needs user approval ([client](https://virtualhere.com/usb_client_software)) | via USB | Possible; YubiKey failures reported ([forum](https://www.virtualhere.com/node/1527)) |
| **Apple Screen Sharing, AnyDesk, RustDesk** | none found ([RustDesk #2027](https://github.com/rustdesk/rustdesk/issues/2027) is an open request) | — | No |

Glide's own USB-level path into a Mac host, from a Windows viewer through usbipd-win and a
virtual host controller on the Mac, is designed in [USB_REDIRECTION.md](USB_REDIRECTION.md).

There are two technical families:

- **API-level redirection** (RDP, Citrix, DCV, Chrome Remote Desktop, Jump's Windows viewer)
  intercepts WebAuthn on the host and runs the client's own WebAuthn stack. It covers browsers
  and hookable apps, and the client's trusted UI shows the request. This is design B.
- **USB-level forwarding** (Jump's Mac viewer, Parsec, Citrix and Horizon generic USB,
  VirtualHere) gives the host the whole device. A Windows client needs a kernel driver or admin
  rights for that. Design A is a narrower version of this: CTAP messages only, with a filter.

---

## 6. Protocol sketch (for the implementation PRs)

**Superseded by [PROTOCOL.md §7](PROTOCOL.md#7-security-keys-v18)**, which is normative. It keeps
the negotiation below (caps bit 17, `SkCaps`, `SkEnable`, types `0x90–0x95`) but carries each
client connection as an opaque byte-stream *channel* of one kind (`SkOpen`, `SkData`, `SkAck`,
`SkClose`, with a per-channel window like file transfer's) instead of request/response
messages: an agent connection is already a stream, and the confirmation, filtering and status a
kind needs are read from or added to its stream on the PC. Kinds: 1 ssh-agent; 2 webauthn-proxy
and 3 ctap reserved. The sketch as first written:

- **Negotiation:**
  - The viewer sets `ClientHello.codec_caps` bit **17** (`SECURITY_KEYS`).
  - A host that implements this, and whose policy allows it, answers once after `ServerHello`
    with `SkCaps` (`0x90`, H→C): `u32 kinds` (bit0 `webauthn-json` for design B, bit1 `ctap` for
    design A, bit2 `ssh-agent`, bit3 `gpg-agent`, bit4 `apdu` for P3, bit5 `token-sign` for P1).
  - The viewer answers with `SkEnable` (`0x91`, C→H, `u32 kinds`): the subset the user switched
    on for this session.
  - Neither side sends other `0x90–0x9F` messages for kinds that weren't enabled on both.
- **Requests:**
  - `SkRequest` (`0x92`, H→C): `u32 req_id`, `u8 kind`, `str display` (the origin or RP id the
    Mac claims, for logs only; the PC derives what it shows from the payload itself), then
    `bytes payload`. The payload is the CTAP CBOR message, the WebAuthn JSON plus origin, an agent
    message or an APDU.
  - `SkResponse` (`0x93`, C→H): `u32 req_id`, `u8 status` (ok, denied by user, denied by policy,
    timeout, device error, no device), `bytes payload`.
  - `SkCancel` (`0x94`, H→C): sent when the Mac side's client cancels (CTAPHID `CANCEL`,
    `onRequestCanceled`).
  - `SkStatus` (`0x95`, C→H): `u32 req_id`, `u8 state` (waiting for confirmation, waiting for
    touch, waiting for PIN), so the Mac side can drive keepalives and UI.
- **Limits:**
  - Payloads are capped at 64 KiB: CTAP needs ≤ 7609 bytes over CTAPHID (CTAP 2.2 §11.2.4), and
    WebAuthn JSON can be larger.
  - At most one CTAP or APDU request in flight, which matches a real key, and up to 4 agent
    requests.
  - Request ids are unique per session.
  - Malformed messages are dropped, and the session stays up (as for input, PROTOCOL.md §3).
- **Only inside an authenticated session**, over the existing record layer: end-to-end encrypted,
  so the Glide Cloud relay sees only sizes and timing (THREAT_MODEL.md, *What leaks to the
  relay*).

---

## 7. Security model

### 7.1 Threat model

Forwarding a hardware key turns a phishing-resistant, physically-present credential into one a
remote machine can ask to use. The key protects its secrets (no key material ever leaves it), but
**the Mac decides what gets signed**, and that is the new risk.

- **A compromised Mac host** (malware running as the user, or a Glide host process that has been
  replaced) can:
  - **Ask for an assertion for any RP while the user expects another one.** The user touches the
    key for "github.com" and authorizes a login to their bank. This is the main threat.
  - Register new credentials, probe which accounts exist (silent `up=false` requests), or reset or
    reconfigure the key (CTAP `authenticatorReset`, `authenticatorConfig`, PIV
    PUT DATA/GENERATE/RESET) if commands aren't filtered.
  - Learn a PIV PIN, in P3, since VERIFY carries it in the clear. In design A the CTAP PIN is
    encrypted under the Mac↔key shared secret, so the PC never sees it, but a compromised Mac sees
    the typed PIN either way.
  - Keep sessions alive to use the key later. Glide's existing session controls apply.
- **A compromised PC** already has the key in its USB port. Forwarding gives it nothing new on the
  key side. It is out of scope, as in THREAT_MODEL.md.
- **The network or relay** sees nothing but message sizes and timing (Noise and ChaCha20-Poly1305;
  the relay never has the keys).
- **A different paired viewer** can't use the key: requests go only to the viewer of the session
  that enabled forwarding, and the key is on that PC.

### 7.2 Requirements

These are binding for every implementation PR:

1. **Off by default; turned on per session, on the PC.** The viewer's session menu gets a
   "Security key" switch, off at every new session. A host setting controls whether the host
   offers it at all (off by default as well).
2. **The PC user sees and confirms what will be signed, before anything reaches the key.**
   - The confirmation is a viewer dialog *outside* the video surface (a window of its own, which
     nothing the Mac draws can answer).
   - It shows the host name, the operation (sign in, register, SSH signature, PIV slot 9a
     signature) and the relying party:
     - **Design B:** the full origin (`https://accounts.example.com`) and the RP id.
     - **Design A, CTAP2:** the `rp.id` / `rpId` string. It says that the origin can't be
       verified.
     - **U2F:** "a U2F site (AppID hash …)", or a name for known hashes, with a warning.
     - **SSH:** the destination host key from `session-bind@openssh.com` and its known_hosts
       name; "unknown destination" when there's no binding.
     - **PIV:** the slot, the certificate subject and the requesting app, where P1 knows it.
   - The user can **Allow once**, or **Allow for this site for 5 minutes**. The second covers the
     preflight probes and re-tries browsers make, scoped to that RP id and session. A deny is
     sent to the Mac as a clean CTAP/WebAuthn error.
3. **User presence stays physical.** The PC never synthesizes presence. The touch on the key is
   still required where the key requires it, and the dialog doesn't replace it.
4. **Silent requests** (`up=false`, used for credential probing) are answered only inside an
   allowed window for that RP. Otherwise they are refused as "no credentials", without a dialog,
   so a hostile Mac can't use them to fingerprint the key's accounts.
5. **No key management from the Mac.** See [§7.3](#73-what-the-pc-allows).
6. **Visible state.** While forwarding is on, the connection bar shows a key icon, and each
   request shows a toast. The Mac's virtual device or socket exists only while the session is on,
   and disconnecting cancels everything in flight.
7. **Rate limits:** at most 1 pending confirmation, 10 confirmations per minute and 3
   consecutive denials. Then forwarding turns itself off for the session, with a message.

### 7.3 What the PC allows

**CTAP (design A):**

- **Allowed:** `GetInfo` (`0x04`), `MakeCredential` (`0x01`), `GetAssertion` (`0x02`),
  `GetNextAssertion` (`0x08`), `Selection` (`0x0B`), and `ClientPIN` (`0x06`) for `getRetries`,
  `getKeyAgreement` and the token subcommands only.
- **Blocked:** `Reset` (`0x07`); `Config` (`0x0D`); `CredentialManagement` (`0x0A`, preview
  `0x41`); `BioEnrollment` (`0x09`, `0x40`); `LargeBlobs` writes (`0x0C`); `ClientPIN`
  `setPIN`/`changePIN`; and vendor commands.
- **CTAPHID:** `LOCK` is blocked. U2F `REGISTER` and `AUTHENTICATE` are allowed.
- Key management stays on the PC (Yubico Authenticator, Windows Settings).

**PIV APDUs (P3):**

- **Allowed:** SELECT of the PIV AID, GET DATA, VERIFY, GENERAL AUTHENTICATE and GET RESPONSE.
- **Blocked:** GENERATE, PUT DATA, CHANGE REFERENCE DATA, RESET RETRY COUNTER, and Yubico's
  RESET, SET MANAGEMENT KEY and IMPORT.
- **Other applets** (OATH, OpenPGP, FIDO over CCID) are selected only if that kind was enabled.

**Agents:**

- Sign requests and identity listing only.
- No `add`, `remove` or `lock` from the Mac.
- `session-bind` is passed through and used for the dialog.

### 7.4 Glide Cloud policy

Glide Cloud gets a new permission alongside the existing ones (ENTERPRISE.md §6.3), enforced on
both sides like `clipboard` and `files`:

```json
{ "control": true, "clipboard": "both", "files": "both", "audio": true,
  "security_keys": { "webauthn": false, "ctap": false, "agents": false, "smartcard": false } }
```

- Missing means `false`. `view_only` forces all of it to `false`, and a request can never raise
  it.
- The host sends no `SkCaps` kinds the grant doesn't allow, and the viewer refuses to enable them
  and refuses requests for them.
- **Org setting:** `security_keys_allowed` (default `false`) caps every rule.
- **Local override:** `DisableSecurityKeys` (MDM / registry) can only make it stricter, like
  `DisableLANMode` (§11).
- **Audit:**
  - `session.security_key` events record `kind`, `op` (register, sign in, sign), `outcome` and
    the RP id.
  - The RP id is browsing information, so a new org setting `audit_security_key_rp` (default
    `false`, like `audit_file_names`) decides whether it is reported.
- The cloud never sees requests or responses: they travel inside the end-to-end session.

THREAT_MODEL.md has the "Security keys" section. Implemented so far: the `security_keys`
permission on both apps, as PROTOCOL.md §7.7 describes, default deny. Not yet: the org setting
`security_keys_allowed` (the cloud should apply it when it builds a grant), `DisableSecurityKeys`
and the `session.security_key` audit events, which come with the first kind.

---

## 8. Spikes (answer before building)

| # | Question | How | Where |
|---|---|---|---|
| S1 | Does `webauthn.dll` accept a clientDataJSON with a foreign origin (and `pwszRemoteWebOrigin`) from an ordinary unelevated exe, and what does the Windows dialog show? | A 100-line Rust test binary: GetAssertion for `webauthn.io` with a self-built clientDataJSON; verify the assertion on webauthn.io's server side | Owner's PC |
| S2 | Does the owner's key have firmware ≥ 5.8, and can an unelevated process send CTAP `GetInfo` over WinSCard? | `ykman info`; a test binary: SELECT `A0000006472F0001`, `NFCCTAP_MSG` GetInfo | Owner's PC |
| S3 | Do Safari (system authenticator stack) and Chrome see a virtual `0xF1D0` HID device? | Test app with the entitlement on a VM with AMFI disabled, replaying a recorded CTAP exchange | Mac VM |
| S4 | Does Win32-OpenSSH's agent sign with the owner's PIV and/or `-sk` keys unelevated, and does `session-bind` reach it through a forwarded socket? Plus the Gpg4win Assuan socket format | Manual test with `ssh -o IdentityAgent=` through a socat stand-in | Owner's PC + Mac |

### S4 results so far (owner's PC, December 2026)

Measured against the Windows agent itself: **OpenSSH_for_Windows 10.4p1**, the "OpenSSH Authentication Agent" service running
`C:\Program Files\OpenSSH\ssh-agent.exe`, on `\\.\pipe\openssh-ssh-agent`.

- **It supports `session-bind@openssh.com` and verifies it.** A binding with a good host-key
  signature over the session id is accepted; one with an all-zero signature, or a signature over
  other data, is rejected. So a binding the agent accepted can be trusted for the dialog's
  destination, as on other platforms.
- **It doesn't answer what it rejects.** On a rejected binding, an extension it doesn't know, or
  `query`, it sends **no reply and closes the pipe connection**. Bindings recorded on that
  connection are gone with it.
- **Its SUCCESS for a binding is wrapped twice:** a frame of length 5 whose body is
  `00 00 00 01 06`, i.e. an `SSH_AGENT_SUCCESS` with an extra uint32 length in front
  (`00 00 00 05 00 00 00 01 06` on the pipe).

What the viewer does about it (`seckey::agent`, `seckey::driver`, with unit tests on these exact
bytes): the wrapped SUCCESS is accepted for a binding (and `query`) and passed to the host as a
plain `00 00 00 01 06`; when the agent closes the connection with a request in flight, the host
gets `SSH_AGENT_FAILURE`, no hop is recorded, the connection's earlier bindings are forgotten
(later logins on that channel show "unknown destination") and the next request goes to a fresh
pipe connection.

**Confirmed end to end on real hardware (2026-12-15):** a Mac `ssh-keygen -Y sign` through
Glide's agent socket → the PC's Windows OpenSSH agent 10.4 → a YubiKey 5 (firmware 5.7.4),
touched → `ssh-keygen -Y check-novalidate` on the Mac: "Good signature". The key was an
`ecdsa-sk` key, not resident. So `-sk` keys sign through the forwarded agent, with phases 5a and
5b as shipped in 0.8.5.

Still open in S4: PIV keys, and Gpg4win.

---

## 9. Phased plan

Each phase is one small PR unless noted. The OTP test and the spikes come first.

1. **OTP test** (no code): run §1's checklist on the owner's machines, and add the results and
   any troubleshooting notes to this page.
2. **Spikes S1–S4**: throwaway test binaries, results recorded here. The owner checks the
   firmware version and decides on Apple Developer Program membership.
3. **Protocol and policy groundwork** (done, except the Glide Cloud server side):
   - PROTOCOL.md §7 (caps bit 17, `0x90–0x95`) with vectors in `docs/sk-vectors.json` and
     `mock_host.py`.
   - The Glide Cloud `security_keys` permission and org setting, end to end, still with no
     feature behind them.
   - THREAT_MODEL.md section.
4. **Viewer confirmation UI and filter core** (Windows): the dialog, the per-RP allow window, rate
   limits, the CTAP/APDU/agent allowlists as pure, unit-tested Rust (`windows/src/seckey/`).
   Done for what phase 5 needs, not yet on the wire: the channel state machine of PROTOCOL.md
   §7.2–7.5 (`seckey::channel`), the agent allowlist and what the dialog shows, tested on captured
   OpenSSH traffic (`seckey::agent`), the allow window and rate limits (`seckey::confirm`), and
   the confirmation window (`win::seckey_prompt`). Rate limits as built: a second request while a dialog
   is open fails (`SSH_AGENT_FAILURE`; the channel stays open, phase 5 changed this from a reason 8
   close) without turning anything off; more than 10 dialogs a minute or 3
   denials in a row (a 60 s timeout counts as one) turn forwarding off for the session until the
   user turns it on again. An SSH request with no `session-bind` destination, or data that is
   neither a login nor `SSHSIG`, gets no 5-minute option. The CTAP and APDU allowlists come with
   their kinds (phases 7 and 9).
5. **SSH agent forwarding**: Mac socket + `SSH_AUTH_SOCK`, viewer ↔ OpenSSH agent pipe,
   `session-bind` display. *The first feature users get.* Two PRs:
   - **5a, the Windows viewer** (done, experimental; confirmed end to end on real hardware with
     5b on 2026-12-15, [§8](#s4-results-so-far-owners-pc-december-2026)):
     `seckey::IMPLEMENTED_KINDS` is ssh-agent, so with config `"security_keys": true` the viewer
     sets caps bit 17 (in a Glide Cloud session only if the grant allows `agents`).
     `seckey::driver` runs a session's channels, filters and confirmation policy, sans-IO and
     unit-tested; `win::seckey` connects each channel to `\\.\pipe\openssh-ssh-agent` (reason 3
     when there is none), writes §7 messages with the control messages (`SkData` only when no
     input or control waits), and shows the dialog on a thread of its own. The session menu gets
     *Use this PC's security keys on <host>*, off at the start of every session and shown only
     once the host offers ssh-agent; the connection bar and title show a key while it is on, and
     each allowed signature makes a toast. The dialog's "Requested by" is the viewer's own record
     of the host (saved name or address; Glide Cloud's name in a managed session), and its Allow
     buttons arm once it has been in the foreground for a second. The Windows agent's quirks
     (spike S4) are handled. Glide Cloud sessions keep it off (the viewer clears bit 17) until
     the `session.security_key` audit events exist.
   - **5b, the Mac host** (done, experimental; confirmed end to end with 5a, see above): the host's §7
     state machine (`HostSecurityKeyChannels`, unit-tested in `glide-selftest`), `SkCaps` and the
     channels, the Settings switch, and a fixed socket that exists only while a session forwards
     the agent. `SSH_AUTH_SOCK` is never set: the user points `ssh` at the socket with the lines
     from *Copy Setup Lines* or `--ssh-agent-setup` ([usage](#using-ssh-agent-forwarding)).
     Like the viewer, the host offers nothing in a Glide Cloud session until the audit events
     exist.
6. **Design B, Mac side**: the Chromium extension + native messaging host in Glide.app, installed
   per user from the Glide menu.
7. **Design B, PC side**: the `webauthn.dll` caller (JSON ⇄ structs, version 9 fields when
   present), wired to the confirmation UI. Ship once S1 passed and it is tested on the owner's
   Chrome.
8. **gpg-agent forwarding** (if wanted): the extra-socket bridge.
9. **Design A, PC side**: the CCID CTAP transport (A1), and the elevated helper (A2) only if S2
   says the key is older than 5.8 and the owner wants it. A2 is its own PR with its own
   threat-model review.
10. **Design A, Mac side** (once Apple grants the entitlement): the virtual CTAPHID device, local
    keepalives, and a provisioning profile in the release signing.
11. **P1 token extension** or **P3 virtual reader**: only if the owner needs PIV beyond SSH
    (client certificates and code signing → P1; login and `sudo` → P3, Apple permitting).

General USB redirection, chosen by the owner on 2026-12-16, has its own plan:
[USB_REDIRECTION.md §8](USB_REDIRECTION.md#8-phased-plan) (U1 the PC relay and the Mac codec, now;
U2 the virtual controller in a VM; U3 real hardware once Apple grants
`com.apple.developer.usb.host-controller-interface`). Once U3 ships it covers P3's uses (login,
`sudo`, PC/SC apps) and FIDO in every Mac app, without per-request confirmation; designs A and B
and agent forwarding stay the confirmed paths.
