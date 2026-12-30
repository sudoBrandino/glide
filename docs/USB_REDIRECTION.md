# USB redirection (design)

**Status: phase U1 built; U2's controller built and tested against a fake, not yet run.** Written
2026-12-16. U1 on Windows: the §8 codec and gate (`windows/src/usb/`), usbipd-win, the firewall rule
and the picker (`windows/src/win/usb.rs`, `win/usb_setup.rs`); not yet tried on real hardware. U2 on
the Mac: the virtual controller (`GlideCore/USBVirtualController.swift`, `glide-host/VirtualUSBController.swift`),
the session wiring, Settings and the signing plumbing, all off by default; without Apple's
entitlement the controller can't start, so no host sends `UsbCaps` yet ([§8](#8-phased-plan), U2). The wire format is specified in
[PROTOCOL.md §8](PROTOCOL.md#8-usb-redirection-v19), with reference vectors in
`docs/usb-vectors.json` (`tools/mock_host.py --usb-vectors`). The phased plan is [§8](#8-phased-plan).

The goal: a USB device plugged into the Windows PC (the viewer) appears on the Mac (the host) as a
real USB device for the length of a Glide session. The first target is the owner's YubiKey 5, so the
owner can sign in to websites with it in Brave on the Mac. The design is general: any device whose
transfers USB/IP can carry, within the limits in [§3.6](#36-device-classes-in-v1).

Two decisions are already made by the owner: general USB redirection (not a FIDO-only path), and
Apple Developer Program membership (Individual), which the owner takes out on Friday 2026-12-18.

Claims are cited inline. **UNCONFIRMED** marks anything not confirmed from a primary source, or
confirmed only by a third party, and "inference" marks a conclusion drawn from reading code. It
complements [SECURITY_KEYS.md](SECURITY_KEYS.md), which forwards a key's *uses* (SSH agent,
WebAuthn) with a confirmation on the PC for each request. This page forwards the *device*.

## Summary

| Question | Decision |
|---|---|
| PC side | [usbipd-win](https://github.com/dorssel/usbipd-win) (GPL-3.0, free), installed once with the official MSI or winget; Glide never bundles or downloads it itself ([§4.7](#47-usbipd-win-and-the-gpl)) |
| Binding a device | One UAC prompt the first time a device is used: Glide's own elevated step adds Glide's firewall rule, then runs `usbipd bind --busid` for that device. usbipd **policy rules** are left to organizations that pre-provision devices for standard users ([§5](#5-binding-bind-not-policy-rules)) |
| usbipd's open port | usbipd listens on TCP 3240 on every interface with no authentication, and its installer allows the local subnet in. Glide adds a block rule for usbipd's program before it binds anything (warning first if WSL uses usbipd), warns whenever a device is bound without it, and only ever connects to usbipd over loopback ([§4.2](#42-on-the-pc-usbipd-and-its-port)) |
| On the wire | A new device channel, `0xA0–0xA4`, caps bit 18, viewer-opened. It carries USB/IP's URB phase only; the PC does the import itself, so the Mac can't list or name the PC's devices. Each side checks the other's USB/IP stream; the PC limits what the Mac keeps pending, and the Mac checks every descriptor the device returns ([§3.2](#32-the-session-channel)) |
| Mac side | A user-space USB/IP client in Glide that presents each device on an `IOUSBHostControllerInterface` virtual host controller. Needs the managed entitlement `com.apple.developer.usb.host-controller-interface`, requested through Feedback Assistant ([§6](#6-mac-side-the-virtual-host-controller), [Appendix A](#appendix-a-feedback-assistant-request-usb-host-controller-interface)) |
| Before Apple answers | Build and test everything except the controller now (U1); prototype the controller in a macOS VM with SIP and AMFI off (U2); never on a real Mac's own OS ([§8](#8-phased-plan)) |
| If Apple refuses | SECURITY_KEYS.md design A (virtual FIDO HID device, `com.apple.developer.hid.virtual.device`) and design B (Chromium `webAuthenticationProxy`, which covers Brave and needs nothing from Apple). No kexts ([§7](#7-if-apple-refuses)) |
| v1 classes | HID without keyboard or pointer usages (security keys' FIDO) and smart card (CCID) by default; keyboards and pointers, a YubiKey's OTP interface included, only behind a separate Mac switch; other non-isochronous classes only when both users turn them on; no isochronous, hubs or SuperSpeed ([§3.6](#36-device-classes-in-v1)) |
| Effort | U1 ~4 weeks, U2 ~3 weeks, U3 ~1–1.5 weeks after the grant, signing ~2 days. Apple's wait is unknown |

---

## 1. Architecture

```
PC (viewer)                                              Mac (host)
 YubiKey ─USB─ usbipd-win service                         Glide.app
                (VBoxUSB stub driver,                       USB/IP client + reply check
                 TCP 3240, loopback only)                   IOUSBHostControllerInterface
                     ▲                                       (virtual host controller)
                     │ OP_REQ_IMPORT, then URBs                     │
                     ▼                                              ▼
 glide-client: import + command gate ◄── Glide session ──► macOS USB stack, IOHIDFamily,
                                  (Noise, PROTOCOL.md §8)     CCID driver ─► Brave, Safari, ssh, …
```

- **PC.** usbipd-win is a Windows service that shares a bound device over USB/IP: when a client
  imports the device, usbipd moves it to its own VirtualBox-derived stub driver and passes URBs
  through (inference from its source: `ConnectedClient.HandleRequestImportAsync`,
  `VBoxUsb.ClaimDevice`, v5.3.0). While the device is attached it is gone from Windows, and it comes
  back when the connection closes. Glide's viewer is usbipd's only client: it imports the device the
  user picked over `127.0.0.1:3240`, then relays the URB phase.
- **Session.** One device channel per attached device ([§3.2](#32-the-session-channel)), inside the
  existing Noise-encrypted session, on the LAN or through the Glide Cloud relay.
- **Mac.** Glide is the USB/IP client. It creates a virtual host controller with
  `IOUSBHostControllerInterface` (IOUSBHost;
  [Apple](https://developer.apple.com/documentation/iousbhost/iousbhostcontrollerinterface)) and
  turns the transfers macOS queues on its virtual endpoints into USB/IP commands. macOS's own
  drivers then drive the device: IOHIDFamily for the YubiKey's FIDO and OTP interfaces, the CCID
  driver and CryptoTokenKit for its smart card. Brave finds the FIDO interface through Chromium's
  own HID discovery (usage page `0xF1D0`, SECURITY_KEYS.md §2.1), so it should work like a local
  key (inference; checked in U2).

**Why USB/IP and usbipd-win.** USB/IP is the Linux kernel's protocol, documented and stable
([usbip_protocol.rst](https://github.com/torvalds/linux/blob/master/Documentation/usb/usbip_protocol.rst),
version 1.1.1). usbipd-win is the maintained Windows server for it (v5.3.0, 2025-10-11; signed MSI,
see [§4.7](#47-usbipd-win-and-the-gpl)), and the only free one found. Writing Glide's own Windows USB
filter driver would mean a signed kernel driver: months of work and an attestation-signing account,
for what usbipd already does.

**Prior art on the Mac.** [karstx/usbip-macos](https://github.com/karstx/usbip-macos) is a USB/IP
client for macOS built on the same API. Its README says attaching "needs one of" the entitlement
with a provisioning profile, SIP off and root, or SIP off with `amfi_get_out_of_my_way=1` and an
ad-hoc signature claiming the entitlement; and that isochronous devices and UAS bulk streams don't
work through `IOUSBHostControllerInterface`. Its repository has no license, so Glide writes its own
client and reads it only for behaviour. See [§6](#6-mac-side-the-virtual-host-controller) for what
its release tells us about the entitlement.

---

## 2. User experience

### 2.1 One-time setup on the PC

To start or stop sharing a device through Glide, install **Glide for all users** with the
Windows MSI in Program Files. This is separate from installing usbipd-win. If you use a
per-user or portable copy, it can use the installed MSI copy for this step. See [§5](#5-binding-bind-not-policy-rules).

1. **Turn it on.** Settings → *USB devices* → *Let the Mac use USB devices plugged into this PC*
   (config `"usb_redirection": true`, off by default).
2. **Install usbipd-win**, once. If the `usbipd` service isn't installed, the viewer explains what it
   is ("a free, open-source USB sharing service by Frans van Dorsselaer, GPL-3.0") and offers:
   - **Install** (when `winget` is present): Glide runs `winget install --exact --id
     dorssel.usbipd-win` with no console window. Windows shows the MSI's own UAC prompt. winget
     checks the installer's hash against its manifest.
   - **Open the download page** otherwise: the official release page; the user runs the MSI.

   Either way the user sees one ordinary installer and one UAC prompt, never a PowerShell window.
   The viewer notices the service when it appears.
3. **First use of a device: one UAC prompt naming Glide** ([§5](#5-binding-bind-not-policy-rules)).
   It adds Glide's firewall rule first, then binds that device
   ([§4.2](#42-on-the-pc-usbipd-and-its-port)); if the rule can't be added, nothing is bound. If
   WSL is installed, the viewer first says that the rule stops `usbipd attach --wsl` and asks how
   to proceed (§4.2). Binding persists, so the next session needs no prompt.

What the user doesn't do: open a terminal, type a bus id, or edit a firewall rule.

### 2.2 Attaching a device

- The session menu gets **Use USB devices on <host>…**, shown once the host has sent `UsbCaps`
  (its switch is on and its controller works). Without the Mac's support the item says why
  ("The Mac needs a newer Glide", "This Mac's Glide can't present USB devices yet").
- It opens a picker with the PC's devices, grouped by the default policy of
  [§4.3](#43-consent-and-the-default-device-policy):
  - **Security keys and smart cards** first, one click each: "YubiKey 5 (OTP + FIDO + CCID)". A
    key with a keyboard interface (a YubiKey's OTP) says so: "The Mac accepts this key only if
    *Keyboards and pointers* is on there. To share only FIDO and the smart card, turn OTP off on the
    key (`ykman config usb --disable otp`)." The viewer knows from `UsbCaps.categories` whether the
    Mac would accept it ([§4.3](#43-consent-and-the-default-device-policy)).
  - **Other devices** behind *Show all devices*, each with a plain warning, for example "This is a
    keyboard: while the Mac uses it, it won't type on this PC."
  - **Can't be shared** greyed out with the reason: webcams and audio (isochronous), hubs, the PC's
    only keyboard or mouse.
- Picking a device is the consent. The dialog says what it means, once per device and session:
  "**The Mac gets full control of this device** until you detach it or the session ends. It can send
  the device any command it could send if the device were plugged into the Mac, including ones that
  change or erase what the device stores. While it is attached, this PC can't use it." Then
  **Attach** or **Cancel**.
- On Attach the viewer imports the device from usbipd and sends `UsbAttach`. The menu shows
  "Connecting…" until the Mac's first USB request arrives, then a check mark. The connection bar
  shows a USB icon with the number of attached devices; each attach and detach makes a toast. If
  nothing comes back from the Mac within 10 seconds, the viewer detaches the device and says the Mac
  didn't answer (PROTOCOL.md §8.3).

### 2.3 On the Mac

- The device appears as a USB device on Glide's virtual bus: in System Information → USB, to
  browsers and apps, and to `ioreg`. Brave's security-key prompt sees the YubiKey as if it were
  plugged in; touch the key on the PC.
- Glide's menu-bar menu lists each attached device ("YubiKey OTP+FIDO+CCID, from <PC name>") with
  **Detach**. A notification announces each attach.
- Settings → Sharing gets **Let a connected PC attach USB devices** (host.json `"usb": {"enabled":
  true}`, off by default) and the classes it accepts: security keys and smart cards by default;
  **Keyboards and pointers** (`hid_input`) and **Other devices** are separate switches, both off.
- Expected first-time macOS prompts (UNCONFIRMED for a virtual controller, checked in U2): the
  Keyboard Setup Assistant for the YubiKey's OTP keyboard interface, only when *Keyboards and
  pointers* is on (close it), and on Apple
  silicon laptops the "Allow accessory to connect?" prompt.

### 2.4 Detaching

A device is detached, and returned to Windows, when any of these happens:

| Event | What happens |
|---|---|
| The PC's user chooses **Detach** in the session menu, or the Mac's user in the menu-bar menu | `UsbDetach` (reason 0). The Mac sees an unplug; the viewer closes its usbipd connection, and Windows gets the device back |
| The session ends, drops or is replaced | Every device detaches on both sides at once (no message needed) |
| The device is unplugged from the PC | usbipd closes the connection; the viewer sends `UsbDetach` (reason 4) |
| A policy or setting changes (host switch off, a new grant, MDM) | The side that changed detaches what is no longer allowed; on the Mac, a new `UsbCaps` and a `UsbDetach` for each device it no longer covers (PROTOCOL.md §8.1) |
| The Mac doesn't answer an attach within 10 s | The viewer detaches it (reason 3) |
| A stream check fails ([PROTOCOL.md §8.5](PROTOCOL.md#85-stream-checks-normative)) | That device only, with the reason; logged on both sides |

### 2.5 Reconnect

USB has no "pause": the Mac's drivers see an unplug when the session drops, and anything in flight
fails (a browser shows its usual "try again"). So the protocol carries nothing across sessions, and
the viewer decides:

- If the session comes back to the same host (same pinned key, or the same Glide Cloud host) within
  **2 minutes**, the viewer attaches again the devices that were attached when it dropped, without
  asking, and says so in a toast. That covers Wi-Fi blips and the Mac's sleep and wake.
- After that, or in a new session, the user picks again.
- **Attach automatically when connected to <host>** is an opt-in per device and per host,
  remembered on the PC, offered only for security keys and smart cards and only when no policy
  forbids it. Off by default.

---

## 3. Data path and the session channel

### 3.1 The path of one transfer

1. A Mac driver queues a transfer on the virtual controller (`IOUSBHostControllerInterface`'s
   doorbell for that endpoint).
2. Glide encodes it as `USBIP_CMD_SUBMIT` (48-byte big-endian header, then OUT data) and sends it
   in `UsbData`.
3. The viewer checks the header (the gate, [PROTOCOL.md §8.5](PROTOCOL.md#85-stream-checks-normative))
   and writes it to its usbipd connection.
4. usbipd performs the transfer on the real device and answers `USBIP_RET_SUBMIT` (IN data
   follows).
5. The viewer relays the reply; Glide checks it against the pending submit and completes the
   transfer on the virtual controller.

Cancellations go the same way as `USBIP_CMD_UNLINK` / `USBIP_RET_UNLINK`.

### 3.2 The session channel

PROTOCOL.md §8 defines it; the choices, and why:

- **A new message range (`0xA0–0xA4`, caps bit 18), not a fourth §7 kind.** §7's channels are
  opened by the host and carry requests the viewer confirms one by one. Here the viewer opens every
  channel, nothing inside is confirmed (the choice of the device is the consent), the limits are
  different (a 1 MiB transfer cap), and the permission is per device class rather than per use.
  Keeping them apart also keeps the security-key rules (confirm, filter, never manage the key)
  true without exceptions.
- **The viewer imports; only the URB phase crosses.** The viewer sends `OP_REQ_IMPORT` to usbipd
  itself, then `UsbAttach` with the device's fields. The Mac never sends `OP_REQ_DEVLIST` or
  `OP_REQ_IMPORT`, so it can't see which devices the PC has, and can't ask for one by bus id. A
  compromised Mac gets exactly the devices the PC's user attached.
- **Framing.** `UsbData` carries the USB/IP byte stream with no message boundaries, up to 16 KiB per
  message; `UsbAck` and a 256 KiB window per device and direction, exactly like §7.5. One `UsbData`
  never delays an input event by more than one message.
- **Both sides check what they receive.** The viewer's gate allows only submit and unlink commands
  for the attached device's `devid`, endpoints 0–15, no isochronous transfers, at most 1 MiB per
  transfer, no request number already in use and no unlink for a request that isn't pending. It
  also reads usbipd's replies to know what is pending, and keeps the Mac to **64 pending requests
  and 4 MiB of pending buffers** per device when it lets a submit through (unlinks can add up to
  128 more): usbipd-win queues every submit without a limit and
  allocates its whole buffer at once (`new byte[urb.len]` in `AttachedEndpoint.HandleSubmitAsync`,
  inference from the source), so a compromised Mac could otherwise make the SYSTEM service allocate
  gigabytes with IN requests, which carry no payload for the window to count. The Mac applies
  the same limits to its own tally. Repeated timeouts on an idle read can reach the limits,
  and the two tallies can differ (PROTOCOL.md §8.5 rule 7). The gate holds the next submit
  header back (the window does the rest) and detaches the device (reason 6) if the
  hold lasts 10 s with no reply from usbipd, since anything queued behind it, unlinks included,
  waits too. The Mac checks every
  reply against a pending request, and **every descriptor the device returns while attached**
  (device, every configuration and alternate setting, other-speed configurations, HID report
  descriptors) against `UsbAttach`, its allowed categories and the earlier reads, before macOS sees
  them. The checks are pure functions with shared vectors (`UsbGate`, `usb_replies`,
  `usb_check_device` and `UsbDescriptorStore` in `tools/mock_host.py`), and the vectors carry the
  kernel document's own USB/IP example (a CTAPHID `INIT` to a FIDO key), so all three
  implementations are tested against bytes Glide didn't write.
- **Priority by class.** Security keys and smart cards (every interface `hid` or `smart_card`) go
  with control messages, so a sign-in isn't stuck behind a file transfer; every other device goes
  with file chunks, so it can't crowd out input (PROTOCOL.md §8.4).
- **No control-request filter in v1.** USB has no general notion of a "safe" request; a filter by
  device would be a second, weaker policy. [§4.1](#41-what-the-mac-gets) says what that means.

### 3.3 Multiple devices

Up to **8** devices at once (`USB_MAX_DEVICES`, and never more than the host's `max_devices`). Each
has its own usbipd connection on the PC, its own port on the Mac's virtual controller, its own
device id, stream and window, so a busy device can't stall another. The host offers ports for low,
full and high speed (`UsbCaps.speeds`); the viewer doesn't attach a device the host can't present.
If the Mac sends `UsbCaps` again with less (its user turned a switch off, a grant changed), it
detaches the devices the new one doesn't cover: a speed it dropped (reason 1), a category it no
longer accepts (2), and past a smaller `max_devices` the most recently attached (5); `speeds` or
`max_devices` 0 withdraws everything (PROTOCOL.md §8.1).

### 3.4 Reconnect and the session

A disconnect detaches every device ([§2.5](#25-reconnect) has what the user sees). Device ids are
per session and never reused. A new session's attach is a new import on the PC.

### 3.5 Latency

Every USB transfer is one round trip between the Mac and the PC. The classes v1 targets move little
data, so latency, not bandwidth, is what matters:

| Operation | Transfers (round trips) | LAN (~1 ms RTT) | Glide Cloud relay (~30–80 ms) |
|---|---|---|---|
| Enumeration of a YubiKey (descriptors, configuration, HID report descriptors) | ~20–30 | ~30 ms | ~1–2.5 s, once per attach |
| FIDO2 sign-in (CTAPHID, 64-byte reports; a request of *n* bytes is 1 + ⌈(*n* − 57) / 59⌉ packets, CTAP 2.2 §11.2.4) | a typical 300–600-byte request and answer: ~10–25 | ~25 ms + the touch | ~0.5–2 s + the touch |
| The largest CTAP message (7609 bytes) | ~130 | ~0.15 s | ~4–10 s (rare: large blobs) |
| PIV signature over CCID (SELECT, VERIFY, GENERAL AUTHENTICATE, GET RESPONSE; a bulk OUT and a bulk IN each) | ~8–10 | ~10 ms | ~0.3–0.8 s |

The round-trip counts are estimates (inference from the protocols; measured in U1 and U2). An HID
interrupt IN the Mac leaves pending costs only the one-way delay when the device answers. While the
user touches the key, the key itself sends CTAPHID keepalives through the redirected device, so no
local keepalive is needed (unlike design A in SECURITY_KEYS.md §2.2, which isn't a real device).
Bandwidth for these classes stays far below 100 KB/s. A future bulk device (storage) would be
bounded by the window: 256 KiB per round trip, about 250 MB/s on a 1 ms LAN and 3–8 MB/s through
the relay.

### 3.6 Device classes in v1

| Class | v1 | Why |
|---|---|---|
| HID `0x03` with no keyboard, keypad, mouse, pointer, joystick, consumer-control or digitizer usages: security keys' FIDO interface (usage page 0xF1D0) | **Yes**, default on both sides | The first target. Interrupt transfers only. The Mac reads each HID interface's report descriptor to decide |
| Smart card / CCID `0x0B`: YubiKey PIV, OATH, OpenPGP; smart-card readers | **Yes**, default on both sides | Bulk and interrupt |
| HID keyboards and pointers (`hid_input`): keyboards, mice, game controllers, tablets, consumer-control keys, and a YubiKey's OTP interface (a boot keyboard) | Only when the Mac's **Keyboards and pointers** switch is on, and from *Show all devices* on the PC (a security key with OTP stays in its group, with a note) | Works the same way, but a keyboard or pointer on the Mac acts as hardware, outside Glide's input path and past macOS's limits on synthetic input ([§4.4](#44-on-the-mac-what-a-viewer-can-now-reach)), and the PC loses it |
| Vendor-specific `0xFF`, CDC serial, printers, other non-isochronous classes | Only if the Mac allows "other devices" and the PC user picks them | No class-specific reason to refuse; less tested; more of the Mac's kernel drivers exposed ([§4.4](#44-on-the-mac-what-a-viewer-can-now-reach)) |
| Mass storage `0x08` | Same as "other", and not a v1 target | Bulk-only storage should work; UAS bulk streams don't through `IOUSBHostControllerInterface` (karstx/usbip-macos README, UNCONFIRMED). A mounted file system is the largest kernel parsing surface a viewer could reach |
| Audio `0x01`, video `0x0E`, audio/video `0x10` | **No** | Isochronous: the gate refuses it (reason 8), and the controller interface doesn't support it properly (same source, UNCONFIRMED) |
| Hubs `0x09` | **No** | One device per channel. The Mac refuses a hub by its device class or by any interface (reason 8) |
| SuperSpeed (USB 3) devices | **No** in v1 | `UsbCaps` offers low, full and high speed only, until U2 shows the controller can present SuperSpeed ports (UNCONFIRMED) |

---

## 4. Security

### 4.1 What the Mac gets

**Raw USB access to the chosen device, and to nothing else.** That is the whole feature, and it is
a different promise from SECURITY_KEYS.md:

- The Mac sees every interface of the device and can send any request to it: every class request,
  every vendor command, configuration changes, a reset.
- **For a YubiKey this means management too.** SECURITY_KEYS.md §7.3's filters don't apply: a
  compromised Mac could reprogram the OTP slots (unless they have an access code), reset the OATH
  applet, block the PIV PIN and PUK and then reset PIV, or reset OpenPGP, and none of that needs a
  touch. A FIDO reset needs a touch shortly after the key powers up, and every FIDO sign-in or
  registration still needs a touch: user presence stays on the key. It can also sign in to any
  site the Mac's browser asks for while the user touches the key for another one, as in
  SECURITY_KEYS.md §7.1.
- **Firmware.** YubiKey firmware "cannot be updated to another version"
  ([Yubico](https://docs.yubico.com/hardware/yubikey/yk-tech-manual/yk5-intro.html)), so raw access
  can't plant anything in the key itself. Other devices may accept firmware updates over USB; for
  those, attaching one to a compromised Mac can change it for good. The consent dialog says "full
  control" for this reason.
- **Nothing else on the PC.** The Mac can't list the PC's devices, can't ask for one, can't reach
  usbipd's other connections, and loses the device the moment the session or the device goes. It
  can't exhaust the usbipd service either: the gate caps what it keeps pending (§3.2), and counts a
  submit an unlink cancelled until usbipd has really freed its buffer (PROTOCOL.md §8.5 rule 7:
  usbipd-win frees it only when the endpoint is aborted or the transfer completes). The abort is
  inferred, and a race inside usbipd can skip it, so this is a bound, not zero: per device, usbipd
  holds at most 16 MiB (1024 buffers) beyond what the gate counts, released by inferred aborts no
  completed transfer has confirmed yet, plus the 4 MiB the gate counts.
- **Port reset stays on the Mac.** usbipd-win has no port-reset path, and USB/IP carries no port
  operations, so the Mac's virtual controller completes port resets itself and never sends them;
  the device's address on the Mac is the one the controller gives in its answer to the kernel's
  DeviceCreate command, and a `SET_ADDRESS` request is completed locally (PROTOCOL.md §8.4).

So the advice in the UI and here: for SSH, use agent forwarding (SECURITY_KEYS.md §3.3), which
confirms each signature on the PC. Use USB redirection when you need the device itself, attach it
for as long as you need it, and only to a Mac you trust as much as the PC.

### 4.2 On the PC: usbipd and its port

usbipd has no authentication of its own, and the defaults are open:

- It listens on every interface: `TcpListener.Create(port)` with only the port configurable
  (`usbipd:Port`) (inference from `Usbipd/Server.cs`, v5.3.0).
- Its installer adds a firewall rule named `usbipd` that allows TCP 3240 from the local subnet, on
  every profile (`Installer/Server.wxs`; [README](https://github.com/dorssel/usbipd-win#how-to-install):
  "A firewall rule called `usbipd` to allow all local subnets to connect to the service").
- Any client that reaches it can list the bound devices and import one, with no password
  (`ConnectedClient`). Its policy code says "Firewalling is not supported yet" (`Policy.cs`).

So, by default, anyone on the PC's LAN could take a bound YubiKey. Glide's rules:

1. **A block rule of Glide's own, before any bind.** The elevated setup step adds an inbound
   **block** rule, "Glide: keep usbipd local", for usbipd's program (`usbipd.exe` at the path its service is registered
   with), any local port, any remote address, all profiles. Windows Firewall applies block rules
   ahead of allow rules, so it overrides the `usbipd` allow rule, and it survives usbipd upgrades
   that re-create theirs (UNCONFIRMED from Microsoft's documentation; U1 tests it from another LAN
   machine). Loopback traffic isn't filtered by these rules (UNCONFIRMED; U1 tests it). Glide
   doesn't edit or delete usbipd's rule. `--usb-setup` adds the rule first and binds only once the
   rule is in place, so a device is never bound on an open port by Glide.
   - **WSL.** With WSL 2's default NAT networking, `usbipd attach --wsl` makes the Linux VM connect
     to usbipd over the virtual switch from the WSL subnet, not over loopback (inference from
     usbipd's `attach --wsl` flow; Q3), so the block rule breaks it. Before adding the rule, the
     setup step looks for WSL (`wsl.exe --status`, the `vEthernet (WSL)` adapter). If it finds it,
     the viewer says so and offers: **Keep WSL working** (the rule blocks every remote address
     except the WSL adapter's current subnet; the attach check below re-reads the subnet, which can
     change at each boot, and offers **Repair** when WSL runs on another one; while WSL isn't
     running the exempt subnet stands, see below), or **Block everything** (the rule as
     above; `usbipd attach --wsl` stops working until the rule is removed). Nothing is added before
     the user chooses, and the answer is kept (config `usb_keep_wsl`). Chosen while WSL wasn't
     running, Keep WSL working makes a rule that blocks everything; once WSL runs, that rule still
     protects usbipd, so attaching goes on and nothing warns, and the menu shows "WSL can't reach
     usbipd until you Repair" with **Repair**. With WSL's mirrored networking mode the VM may reach
     usbipd over loopback instead (UNCONFIRMED; Q3).
   - **WSL stopped and live overlaps.** The exemption is an address range (at most a `/16`), not an
     adapter. While WSL runs, its virtual adapter owns that subnet; once WSL stops, nothing on the
     PC does, and a network numbered over it (a corporate or hotel LAN in 172.16.0.0/12, or a rogue
     DHCP server) puts other computers inside the hole: they pass Glide's block rule and usbipd's
     local-subnet allow rule, and could import a shared device. The same exposure exists while WSL
     runs on a subnet that overlaps another adapter. Glide checks every other active non-loopback
     adapter's IPv4 subnet against the exempt range: if any adapter overlaps it right now (whether
     WSL is running or stopped), Glide refuses to attach, warns on shared devices, and **Repair**
     replaces the rule with one that blocks everything until the overlap is gone. When no active
     adapter overlaps it and WSL is merely stopped, Glide doesn't refuse to attach (WSL would lose
     usbipd every time it stopped, and the exemption must be there the moment it starts), and while
     a device is shared the menu shows "WSL isn't running, but its network can still reach usbipd
     until you Repair" with **Repair**, whatever `usb_keep_wsl` says. Repair while WSL is stopped
     makes a rule that blocks everything; once WSL runs again (without overlapping another adapter)
     the menu offers Repair to let it back in ("WSL can't reach usbipd until you Repair").
     Narrowing the exemption to the WSL adapter itself isn't possible with one rule (a rule can
     name interfaces to apply to, not ones to skip), and the adapter is re-created when WSL starts,
     so a rule naming it would go stale at each start; Glide keeps the address-range rule, the live
     overlap check, and the latent hint. **Block everything** avoids the trade-off.
2. **Checked before every attach**, unelevated, through `INetFwPolicy2` (as the viewer's firewall
   check already does, `windows/src/win/firewall.rs`): the rule exists and is enabled, and Windows
   Firewall is on for the current network's profile. If not, the viewer refuses to attach and offers
   **Repair** (the same UAC step). With a third-party firewall in charge (a product registered for
   the firewall category) Glide can't check, so it refuses and says so; there, and with Windows
   Firewall off, Repair can't help, so only **Stop sharing** is offered.
3. **Checked while anything is bound**, not just at attach. A bound device can be imported by any
   client that reaches usbipd for as long as it stays bound, Glide running or not. So whenever the
   viewer starts, and whenever Settings → *USB devices* is open, it reads `usbipd state`
   (unelevated) and, if any device is bound and the rule isn't in effect (missing, disabled, the
   firewall off for the current profile, or a third-party firewall Glide can't check), shows a
   warning there and a notification once per launch, with **Repair** and **Stop sharing** (Stop
   sharing only when Repair can't help, as in 2).
4. **Loopback only, and only to usbipd.** The viewer connects only to `127.0.0.1`, never to
   another machine, on the port the usbipd service's own process listens on (its process id from
   the Service Control Manager, its listeners from `GetExtendedTcpTable`; 3240 unless
   `usbipd:Port` changed it). It refuses when another process listens on that port too, and after
   connecting it checks that the far end of its connection belongs to usbipd's process before it
   sends `OP_REQ_IMPORT`.
5. **Elevated code stays small.** Changing the rule alone (**Repair**) runs no Glide code elevated:
   Windows' own elevated firewall object does it, as for **Repair**
   ([THREAT_MODEL.md](THREAT_MODEL.md#administrator-approval-on-windows)). The elevated step
   (`Glide.exe --usb-setup`, for anything with bind or unbind in it) takes the
   libraries it is linked to or asks for from System32 only (what Windows' own libraries load while
   it starts isn't covered, and CI checks this on Windows Server only, see there), and runs `usbipd.exe` by an absolute path only an
   administrator can change
   (the installer's `APPLICATIONFOLDER` in HKLM, else the Program Files known folder; never an
   environment variable or `PATH`), with a fixed argument list, and changes nothing else. It
   refuses to run it when the file or the folders above it are owned by, or writable by, anyone
   but SYSTEM, Administrators and TrustedInstaller. It writes no log file (stderr only): as
   administrator, a file in the user's profile could be redirected by a link. The unelevated side reports the
   exit code.
6. **Group Policy.** When Group Policy keeps local firewall rules from applying
   (`LocalPolicyModifyState`), Glide's rule doesn't count: the check fails. IPv6 must be blocked
   as completely as IPv4.

**What remains:**

- **Other local users and processes on the PC** can connect to usbipd over loopback and import a
  bound device while Glide isn't using it (`usbipd attach --wsl` needs no admin either). A bound
  device is therefore available to every account on the PC, not just the user's. That is usbipd's
  model; a shared PC should not bind devices. Glide's Settings show the bound devices and offer
  **Stop sharing** (`usbipd unbind`, one UAC prompt).
- **While attached, the PC loses the device**: Windows Hello, the PC's browser and the Yubico
  Authenticator on the PC can't use the YubiKey until it is detached.
- **usbipd runs as a service with a kernel stub driver**, maintained outside this project. Glide
  relies on its updates (winget upgrades it).

### 4.3 Consent and the default device policy

- **Per device, per session, on the PC.** Nothing is attached unless the PC's user picks it in that
  session ([§2.2](#22-attaching-a-device)), except the short reconnect window
  ([§2.5](#25-reconnect)) and the opt-in "attach automatically" for security keys and smart cards.
- **The Mac can't ask.** There is no host-to-viewer request for a device.
- **Default policy on the PC** (the picker's groups):

  | Group | Rule | Shown |
  |---|---|---|
  | Security keys | Known vendor and product ids (Yubico `1050:*`, Google Titan, Feitian, SoloKeys, Nitrokey; the list lives in the viewer and is tested) whose interfaces are only HID and CCID | First, one click |
  | Smart cards | Every interface CCID (`0x0B`) | First, one click |
  | Other devices | Everything else non-isochronous | Behind *Show all devices*, with a warning per kind |
  | Never by default | Keyboards and mice (HID boot protocol 1 and 2, or keyboard and pointer usages when Windows shows them) and mass storage | Behind *Show all devices*, with a stronger warning, never auto-attached, never in "attach automatically"; keyboards and pointers also need the Mac's switch |
  | Can't be shared | Isochronous classes, hubs; the device the viewer itself is using for input when Windows can tell | Greyed out |

  Interface classes come from Windows (SetupAPI, unelevated) before the device is bound. These
  groups only order the picker: they rest on ids and classes a device reports about itself.
- **Default policy on the Mac:** host.json `"usb": {"allow": ["hid", "smart_card"]}`, where `hid`
  means HID interfaces with no keyboard, keypad, mouse, pointer, joystick, consumer-control or
  digitizer usages. Keyboards and pointers (`hid_input`) are a separate switch, **Keyboards and
  pointers**, off by default; "other" only when the Mac's user turns it on. Enforced on the
  descriptors the device returns, every time one is read
  ([PROTOCOL.md §8.5](PROTOCOL.md#85-stream-checks-normative)). A vendor and product list can't
  allow anything here: the viewer can fabricate any device with any ids, so the Mac decides by what
  the descriptors say the device does. Ids do matter on macOS for refusing, though: a kext or dext
  that matches by vendor and product, with no class, binds to any device with those ids, so the Mac
  refuses ids an installed driver matches that way, and detaches a device if a driver outside HID
  and CCID binds to it anyway ([PROTOCOL.md §8.6](PROTOCOL.md#86-receiver-rules-and-managed-sessions)).
- **A YubiKey with OTP is refused by default.** Its OTP interface is a boot keyboard (it types
  one-time codes), so a default Mac refuses the whole key (reason 2), and the PC's dialog says so
  before attaching. The owner has two ways in: turn on *Keyboards and pointers* on the Mac, which
  accepts every keyboard the viewer attaches; or turn OTP off on the key with `ykman config usb
  --disable otp` (Yubico's YubiKey Manager; the key then shows FIDO and CCID only, as `1050:0406`),
  which keeps the Mac's default. The second is the recommended one unless OTP codes are needed on
  the Mac, and it changes the key everywhere, the PC included, until `--enable otp`.

### 4.4 On the Mac: what a viewer can now reach

Today a paired viewer has the Mac user's own powers (THREAT_MODEL.md, *Paired viewer*): it can type
and click, inside what Glide's protocol lets it send. A USB device is different: its descriptors and
data are parsed by **macOS's kernel USB stack and class drivers**, so a malicious or compromised
viewer that attaches a crafted device reaches kernel code no Glide message reaches. A redirected
keyboard or pointer acts as hardware: it types and clicks outside Glide's input path, so Glide's
view-only mode doesn't stop it, and macOS treats it as the user at the machine, where it limits
synthetic input (posting events needs the Accessibility permission, and some security prompts
ignore synthetic clicks; UNCONFIRMED in detail). Since the viewer can fabricate any device, an
allowed vendor and product id would let it present a keyboard as a "security key"; so keyboards and
pointers are their own category, recognized by their descriptors, behind their own switch.

Controls:

- Off by default on the Mac, and only for a paired viewer or a Glide Cloud grant that allows it.
  View only (`control: false`) forces it off.
- Only allowed categories: HID without input usages and CCID by default. The Mac reads the device
  descriptor, every configuration and each HID report descriptor itself before presenting the
  device, checks every later read of them before its USB stack sees it (after a port reset, the
  full-length read after a short one, another configuration or alternate setting), and detaches the
  device if one is malformed, names a category it doesn't accept, or differs from an earlier read
  (reason 2), or is a hub or another class v1 never carries (reason 8). Mass storage, with a file
  system behind it, stays off unless the Mac's user turns "other devices" on.
- Bounded input: §8's limits (16 KiB messages, a 256 KiB window per device, 8 devices, 1 MiB per
  transfer, every reply matched to a request, an unlink reply ending its request whatever its
  status).
- Visible: a menu-bar entry and a notification per device; detaching is one click on either side.

- Ids that reach a driver: the Mac refuses a `UsbAttach` whose vendor and product an installed kext
  or dext matches without a class (it reads their personalities, the HID layer's `VendorID` ones
  too), and any with Apple's vendor id; while a device is presented it looks at what bound to it
  every 2 s and detaches it (reason 2) if a driver outside HID, CCID and the USB host family did
  (or any entry from a bundle that isn't Apple's), or if no look in 15 s finds it settled (fails
  closed). A vendor's own HID or CCID driver (a personality naming the vendor and only those
  classes) counts as matching by ids. The look finds a device by its vendor and product ids under
  Glide's controller, so two attached devices with the same ids share one verdict: a driver bound
  to either detaches both (right for this check), and both stay unsettled until both settle, so
  one that never settles detaches the other too at 15 s. Telling them apart needs the registry's
  port (`locationID`) mapped to the controller's port, which wants confirming on a VM with the
  entitlement (U3).

Residual: within the allowed classes, macOS's HID and CCID drivers parse what the viewer's device
sends, as they do for any device plugged into the Mac. The ids a device claims still select
drivers: one matching by vendor and product that was installed after the host last read the
drivers (it reads them again at most every 5 minutes), or that matches on keys the host doesn't
read, is caught only by the check after presenting, once it has bound (up to 2 s later). A Mac that doesn't trust
the PC that far should keep the switch off.

### 4.5 Organizations (Glide Cloud and MDM)

- **Grant permission** `usb` ([PROTOCOL.md §8.6](PROTOCOL.md#86-receiver-rules-and-managed-sessions)):
  `{"hid": false, "hid_input": false, "smart_card": false, "other": false, "devices": ["1050:*"]}`,
  default deny,
  forced off by view only, enforced by both apps on what they send and accept, like `clipboard`,
  `files` and `security_keys` ([ENTERPRISE.md §6.3](ENTERPRISE.md#63-session-grant-and-permissions)).
  When the apps implement it, ENTERPRISE.md §6.3 gets the field, and the cloud adds it to policies'
  permissions, the host offer and `POST /v1/sessions`.
- **Org setting** `usb_allowed` (default `false`) caps every rule, as `security_keys_allowed` does.
- **Local policy, stricter only:** `DisableUSBRedirection` (macOS preference domain
  `dev.brandino.glide`; Windows `HKLM`/`HKCU\SOFTWARE\Policies\Glide`) and, on Windows,
  `USBAllowedDevices` (REG_MULTI_SZ of `VVVV:PPPP`, `*` allowed for the product). ADMX/ADML and the
  MDM profile templates get both. Windows reads both (`usb::policy`; ADMX in
  `packaging/windows/admx`); the Mac's preference is a U2 follow-up.
- **Standard users.** An organization whose users can't pass UAC pre-provisions with usbipd's
  policy rules in its deployment script (`usbipd policy add --effect Allow --operation AutoBind
  --hardware-id 1050:0407`; [§5](#5-binding-bind-not-policy-rules)) and deploys Glide's firewall
  rule by Group Policy. The viewer then attaches those devices without a prompt.
- **Audit:** clients report `session.usb` events (ENTERPRISE.md §9): `op` (`attach`, `detach`,
  `refused`), `vid`, `pid`, the interface categories, `reason`, and on detach `duration_s`,
  `bytes_to_host` and `bytes_to_viewer`. The product name is reported unless a new org setting
  `audit_usb_names` (default `true`, like `audit_file_names`) is off. Serial numbers are never
  reported. The cloud never sees the USB traffic itself.

### 4.6 Glide Cloud relay

The device channels travel inside the end-to-end encrypted session, so the relay sees what it sees
of everything else: sizes and timing (THREAT_MODEL.md, *What leaks to the relay*). For USB that
means when a device is busy, and for a redirected keyboard, when its keys are pressed (as it
already sees for Glide's own key events). `UsbData` is at most 16 KiB, well inside the relay's
1 MiB frame (ENTERPRISE.md §12). USB through the relay is off unless the grant allows a category;
v1 sets no separate bandwidth limit, since the v1 classes are tiny and "other" is off by default.

### 4.7 usbipd-win and the GPL

usbipd-win is GPL-3.0 ([repository](https://github.com/dorssel/usbipd-win)). Glide doesn't link to
it or ship it:

- Glide talks to it over a TCP socket and runs its command line, which the GPL FAQ treats as
  communication between separate programs ([GPL FAQ: mere aggregation](https://www.gnu.org/licenses/gpl-faq.html#MereAggregation)).
  Glide's license is unaffected.
- **Bundling the MSI would be allowed** as an aggregate (GPLv3 §5), but Glide would then be
  conveying usbipd-win's object code, with §6's obligations to offer its source, and would have to
  re-release for every usbipd fix. It also can't chain an MSI from the Microsoft Store's MSIX.
  **Not done.** Glide points to winget or the official release page instead
  ([§2.1](#21-one-time-setup-on-the-pc)), and the user installs it from its author.
- The v5.3.0 x64 MSI carries an Authenticode signature by "Open Source Developer, Frans van
  Dorsselaer" (Certum Code Signing 2021 CA), with DigiCert certificates alongside, presumably a
  timestamp (read from the MSI's signature stream; not verified cryptographically here). Glide's Settings show the installed
  version and link to its license.

---

## 5. Binding: `bind`, not policy rules

A device must be *shared* (bound) before a client can import it, and binding needs administrator
rights (`CheckWriteAccess` in usbipd's `bind`, `unbind` and `policy` commands; README: "run the
following commands with administrator privileges"). usbipd offers two ways:

| | `usbipd bind --busid <id>` | `usbipd policy add --effect Allow --operation AutoBind --hardware-id VID:PID` |
|---|---|---|
| What it shares | That one device (stored by its Windows instance id) | Every device with that vendor and product id, in any port, bound automatically when a client first imports it (`ConnectedClient.HandleRequestImportAsync`) |
| Prompts | One UAC prompt per device, once; persists across reboots | One UAC prompt per rule, once |
| Visible | `usbipd list` shows it "Shared" | Shows up only when it is used |
| Undo | `usbipd unbind` | `usbipd policy remove` |

**Glide uses `bind` for the device the user picked, with one UAC prompt naming Glide.**
Only the protected MSI copy in Program Files runs as administrator. If Glide can't confirm
that installation, install Glide for all users with the
Windows MSI. For an [upgrade](INSTALL.md#5-update), run a newer MSI over the existing installation
to preserve Secure Screens grants. No administrator prompt opens for a refused USB request
and devices already shared stay shared. Attaching a device that
is already shared and repairing just the firewall rule don't require the Glide MSI.
The [Store package](#open-questions) still can't request administrator approval.

The prompt runs `Glide.exe --usb-setup --rule <choice> --bind <busid> <vid:pid>`, which adds or repairs the firewall rule of
[§4.2](#42-on-the-pc-usbipd-and-its-port) and then, only if the rule is in place, binds that device,
in the same step. Reasons:

- It is the narrowest grant: the one device the user chose, not every key of that model anyone
  plugs into the PC.
- The user sees the effect (Glide's Settings and `usbipd list` show it as shared) and can undo it
  (**Stop sharing**).
- One prompt covers both the bind and the firewall rule; running `usbipd.exe` elevated directly would
  need a second prompt for the rule.
- Binding doesn't take the device from Windows. Only an import does, and only while it lasts
  (inference from the source: the stub driver is installed at import time).

**Policy rules are for organizations** ([§4.5](#45-organizations-glide-cloud-and-mdm)): an admin
pre-provisions the allowed keys, and standard users never see a prompt. Glide reads usbipd's state
(`usbipd state`, JSON, no elevation needed; inference from the source) and treats a device a rule
allows like a bound one.

If a device's instance id changes in another port (UNCONFIRMED for a YubiKey, which may not expose a
USB serial number), the picker shows it as not shared yet and asks once more.

---

## 6. Mac side: the virtual host controller

### 6.1 The API and the entitlement

- **API:** `IOUSBHostControllerInterface` (IOUSBHost; an initializer that takes the controller's
  capabilities, a dispatch queue, an interrupt rate, and command, doorbell and interest handlers;
  the SDK header carries no availability annotation, and Glide's own minimum is macOS 15;
  [Apple](https://developer.apple.com/documentation/iousbhost/iousbhostcontrollerinterface)). Glide
  implements the controller, port, device and endpoint state machines it drives, in the host
  process. No DriverKit, no kext. Each session whose viewer set caps bit 18 creates its
  controller (8 empty ports) when it would offer USB, before `UsbCaps`, so that `UsbCaps` is sent
  only once a controller really works; it is destroyed when the session ends or USB is turned off.
  Without the entitlement in its own signature (`SecTaskCopyValueForEntitlement`) the host doesn't
  even try. A controller that fails later withdraws the offer (`UsbCaps` with zeros: every device
  detached, reason 1); a port that can't take a device refuses it with reason 3.
- **Entitlement:** `com.apple.developer.usb.host-controller-interface`. The SDK names it
  (`kIOUSBHostControllerInterfaceEntitlement` in IOUSBHostFamilyDefinitions.h, as the generated
  [objc2-io-kit](https://docs.rs/objc2-io-kit/) bindings show). Apple's entitlement reference has
  no page for it, and it isn't a self-service capability: per Apple DTS it is requested through
  **Feedback Assistant**, not the DriverKit form
  ([forum](https://developer.apple.com/forums/thread/802495), as cited in SECURITY_KEYS.md §3.4).
  A third party reports the same: Apple answered its DriverKit request with "Please request the
  `com.apple.developer.usb.host-controller-interface` instead of DriverKit", and requests go through
  Feedback Assistant because it isn't in the developer portal
  ([beriberikix/usbipd-mac](https://github.com/beriberikix/usbipd-mac/blob/main/Documentation/development/entitlement-validation.md),
  UNCONFIRMED).
- **It has been granted, for this exact use.** karstx/usbip-macos's v0.1.0 DMG (released
  2026-12-13) carries a provisioning profile named "usbip Developer ID CI", issued to an individual
  developer's team, with `ProvisionsAllDevices` (a Developer ID profile) and the entitlement
  `com.apple.developer.usb.host-controller-interface` set to true (read from the profile's plist in
  the DMG; its CMS signature wasn't verified here). So Apple has granted it to an individual
  developer, for a USB/IP client distributed outside the Mac App Store. Turnaround and Glide's
  odds are still UNCONFIRMED, but no longer "no public grants seen".
- **Root:** that project's CLI attaches with `sudo`, while its menu-bar app attaches without it
  (README). Whether a non-root process with the entitlement can create the controller is
  **UNCONFIRMED** (U2 answers it). If root is needed, the controller moves into a small
  privileged helper (`SMAppService` daemon) that the host talks to over XPC: about 1.5 weeks more.
  What U2 found without the grant (macOS 27.4, Apple silicon, an unentitled non-root process): the
  initializer fails with `kIOReturnNotOpen` (`0xE00002CD`), "Unable to connect to the kernel". The
  SDK headers (`IOUSBHostControllerInterface.h`, `IOUSBHostFamilyDefinitions.h`) name only the
  entitlement as a requirement and say nothing of root, and the kernel side
  (`AppleUSBUserHCI.kext`) gives nothing more on disk. So Q1 is still open: it needs the grant, or
  a VM with AMFI off.

### 6.2 Signing and builds

- A managed entitlement needs a provisioning profile. For Developer ID: register the App ID
  `dev.brandino.glide.host`, wait for Apple to enable the entitlement on it, create a **Developer ID**
  provisioning profile for it, embed it as `Glide.app/Contents/embedded.provisionprofile`, and sign
  with an entitlements file that has the key plus `com.apple.application-identifier` and
  `com.apple.developer.team-identifier`.
- macOS refuses to launch an app that claims a managed entitlement without a matching profile
  (inference; the standard AMFI behaviour). So the entitlement goes into the signature only when the
  release pipeline has the profile (the optional `release` secret `MACOS_PROVISIONING_PROFILE`,
  decoded to `GLIDE_PROVISIONING_PROFILE`), and `tools/mac-sign.sh` adds it only then. Built in U2:
  `glide_profile_entitlements` checks the profile (team, `com.apple.application-identifier` equal
  to `<team>.<bundle id>`, not expired, `ProvisionsAllDevices`, and that it grants every key of
  `packaging/macos/glide-host-usb.entitlements`), merges those keys and the two identifiers into
  the entitlements, and `make-host-app.sh` embeds the profile before signing.
  `glide_check_entitlements` then refuses a build that claims a restricted entitlement with no
  profile embedded. `tools/test-mac-sign.sh` covers both with fabricated profiles. Self-signed and
  development builds never claim it; Settings → Sharing says "needs Apple's approval", and the host
  never sends `UsbCaps`.
- `packaging/macos/glide-host.entitlements` stays empty for every build; the restricted key lives
  in `glide-host-usb.entitlements`, used only with a profile.

### 6.3 Developing before the grant

- **In a macOS VM only**, with SIP and AMFI off inside the guest: Apple's Virtualization framework
  through [tart](https://tart.run) or UTM on an Apple-silicon Mac. In the guest's recovery,
  `csrutil disable`; then `sudo nvram boot-args="amfi_get_out_of_my_way=1"`, and an ad-hoc signed
  Glide that claims the entitlement (the third route in karstx/usbip-macos's README). Whether the
  AMFI boot argument takes effect in a Virtualization-framework guest is UNCONFIRMED; the fallback
  is SIP off and running the prototype as root, the README's second route.
- **Never on a real Mac's own OS**, and never on the owner's Mac: SIP and AMFI are changed only
  inside the guest. The VM host can be any spare Apple-silicon Mac or a rented one.
- The PC side needs nothing special: the VM's Glide host connects to the PC's viewer over the
  network like any Mac, and the YubiKey stays plugged into the PC.

---

## 7. If Apple refuses

| Fallback | Covers | Needs from Apple | Notes |
|---|---|---|---|
| **Design B**, Chromium `webAuthenticationProxy` (SECURITY_KEYS.md §2.3) | WebAuthn in Chrome, Edge and **Brave** on the Mac, with any authenticator the PC has | Nothing | Covers the first target (websites in Brave) by itself. Blocked on spike S1 (does `webauthn.dll` accept a foreign origin from Glide) |
| **Design A**, virtual CTAPHID device (SECURITY_KEYS.md §2.2) | FIDO everywhere on the Mac: Safari, native apps, `ssh` `-sk` keys | `com.apple.developer.hid.virtual.device`, a Capability Request ([Appendix B](#appendix-b-capability-request-hid-virtual-device)) | Needs raw CTAP on the PC: YubiKey firmware 5.8+ (CCID) or an elevated helper |
| SSH agent forwarding (SECURITY_KEYS.md §3.3) | SSH and git signing | Nothing | Built, experimental |
| A kernel extension | — | — | **Rejected**: deprecated, needs reduced security on Apple silicon, and a kext signing grant |

The request in Appendix B can go in on the same day as Appendix A: they don't depend on each other,
and design A is useful even with USB redirection (it confirms each request on the PC).

---

## 8. Phased plan

Each phase is one or a few small PRs. Estimates are for one developer.

| Phase | What | Where it runs | Estimate |
|---|---|---|---|
| **S** | Developer ID signing, unlocked by the membership (owner, 2026-12-18 or after) | Owner's account; CI | ~½ day owner + ~2 days PR |
| **U1** | PC relay and Mac USB/IP codec against a mock controller | Now: CI (Linux, Windows, macOS) and the owner's PC | ~4 weeks |
| **U2** | Mac `IOUSBHostControllerInterface` controller in a SIP/AMFI-off VM | A macOS VM | ~3 weeks |
| **U3** | Real hardware, once Apple grants the entitlement | Owner's Mac and PC | ~1–1.5 weeks + Apple's wait (unknown) |

**S: signing** (independent of U1–U3; RELEASING.md "Apple (macOS)" has the steps):

1. The owner enrols, creates the Developer ID Application and Installer certificates and the App
   Store Connect API key, and stores the seven `MACOS_*`/`APPLE_*` secrets.
2. Register the explicit App ID `dev.brandino.glide.host` (profiles need it).
3. File [Appendix A](#appendix-a-feedback-assistant-request-usb-host-controller-interface) and
   [Appendix B](#appendix-b-capability-request-hid-virtual-device) the same day.
4. Verify Developer ID signing and notarization. Fill in the PPPC profile's team ID
   (`tools/fill-mdm-profiles.sh`).
5. Expect every Mac to ask for Screen Recording and Accessibility once more after the first Developer
   ID release: the signing identity, and so the designated requirement the grants are tied to,
   changes (inference).

**U1: PC relay and Mac codec** (buildable and testable now, no Apple dependency):

- Protocol §8 codecs in Rust and Swift, checked against `docs/usb-vectors.json` (both stream checks
  included), and fuzzed like the other messages: ~0.5 week.
- Windows viewer (`windows/src/usb/`, sans-IO where possible, and `win::usb`): usbipd detection and
  the install flow; `--usb-setup` (firewall block rule, then bind; repair; the WSL choice); the
  firewall check before attach and the bound-without-rule warning; the gate's pending-request
  limits; the 10 s attach timeout; the device list (`usbipd state` plus SetupAPI interface classes) and the picker with the
  default policy; the import over loopback; the relay with the gate; detach on unplug, user action
  and session end; the reconnect window; the menu, connection bar and toasts: ~2 weeks.
- Mac host (`GlideCore/USBIP.swift`, `GlideCore/USBRedirect.swift`): the USB/IP client codec, the
  reply check, the device-channel state machine, the descriptor checks (configurations, alternate
  settings, HID report descriptors, rereads), the `UsbCaps` re-send rules, all sans-IO, behind a
  `USBControllerBackend` protocol with a **mock controller** that plays a YubiKey's enumeration and
  a CTAPHID `INIT` against recorded traffic, run by `glide-selftest`: ~1.5 weeks.
- Ships off by default on both sides; the host never sends `UsbCaps` without a working controller,
  so nothing reaches users.

**U2: the controller in a VM** (after U1; [§6.3](#63-developing-before-the-grant)):

- `glide-host/VirtualUSBController.swift`: `IOUSBHostControllerInterface` with 8 ports (low, full,
  high speed), the controller, port, device and endpoint commands, doorbells to `USBIP_CMD_SUBMIT`,
  completions from the reply check, unlink on abort, port disconnect on detach: ~2 weeks.

  **Built (2026-12-16), without the grant.** The logic is sans-IO in
  `GlideCore/USBVirtualController.swift` behind a `USBCIDriver` seam; `VirtualUSBController` is the
  thin IOUSBHost adapter (state machines, rings, frame updates every 100 ms, interest
  notifications). `SessionUSB` creates `HostUSBDevices` only when host.json `usb` is on, the
  session is on the LAN, `DisableUSBRedirection` isn't set and the controller came up; then it
  sends `UsbCaps` after `SkCaps` and routes the §8 messages. Settings → Sharing has "Let the PC
  share USB devices" and "Keyboards and pointers" (both off by default) and the controller's
  status; both apply at once. What each part rests on:

  | | How it was checked |
  |---|---|
  | Command, port, device and endpoint handling, doorbells to submits, completions, SET_ADDRESS and port reset locally, pause → unlink, an abort completed at once with its seqnum kept as a tombstone, a paused endpoint submits nothing until it resumes (the harness delivers completions inside the command, as the session does), usbipd's whole-endpoint abort (collateral unlink of the other direction, which keeps its real result and goes again only if cancelled; a transfer cancelled unasked fails with an error), more aborts than `USB_MAX_PENDING` on one endpoint with a transfer held on another, NoResponse Setup and data stages, a refused completion blocks the endpoint (never a resubmit), a second data stage refused, isochronous endpoints refused, detach → port disconnect, controller failure → offer withdrawn | `glide-selftest` ("usb ci"): a fake driver with the rings in arrays, the real `HostUSBDevices` and the recorded YubiKey (enumeration, SET_CONFIGURATION, report descriptor, CTAPHID `INIT`, stall and reset). Mutating the collateral unlink, the sibling resubmit, completing the sibling at once, the paused flag, the submit's endpoint in rule 7's count (`pending.add` instead of `submit(ep:)`), the tombstone, the reset speed or the data-stage rule makes checks fail |
  | Idle reads at the cancellation limits (#122) | `USBIdleReadTests.swift` drives 2,200 more pauses of the same read at 64 B, 64 KiB and 1 MiB, then checks the first input. The Rust viewer's `idle_reads` test advances a simulated hour and separately checks the hold timeout for a host that keeps unlinking. |
  | The constants, message layout and capabilities against the SDK | `swift test` (`VirtualUSBControllerTests`) compares them with IOUSBHost's own definitions |
  | No entitlement → no controller, no `UsbCaps` | `swift test`: `start` returns `notEntitled` without trying; the real initializer, tried once by hand on macOS 27.4 unentitled, fails with `0xE00002CD` (§6.1) |
  | Settings, host.json `usb`, `DisableUSBRedirection` | `glide-selftest` |
  | Signing with a profile; refusing a restricted entitlement without one | `tools/test-mac-sign.sh` (fabricated profiles, ad hoc signatures, nothing launched) |
  | The adapter (`VirtualUSBController`), the session wiring, the Settings section | compiled only: nothing can run them without a controller |

  Still needs a VM with SIP and AMFI off, or the grant: that macOS accepts the capabilities and
  drives the ports as assumed (the "UNCONFIRMED" list at the top of `USBVirtualController.swift`:
  completing every message, the control-transfer stage rules, one transfer per endpoint, frame
  updates); enumeration of a real device through usbipd-win; the end-to-end checks below; Q1, Q5
  and Q6.
- End to end in the VM: the PC's YubiKey on webauthn.io in Brave and Safari (register and sign in),
  PIV through CryptoTokenKit (`security list-smartcards`), Yubico Authenticator: ~1 week.
- Answers: root or not ([§6.1](#61-the-api-and-the-entitlement)); which first-attach prompts macOS
  shows; latency on the LAN and through the relay against [§3.5](#35-latency); behaviour on the
  Mac's sleep and wake.

**U3: real hardware** (once Apple grants the entitlement):

- Add `MACOS_PROVISIONING_PROFILE` to the `release` environment (the pipeline and the Settings
  message for builds without it were built in U2): ~½ day.
- The owner's test: YubiKey on the PC, Brave on the Mac, a real site; then detach, unplug and
  reconnect cases. Glide Cloud stays off until the `session.usb` audit events exist (as security
  keys did): ~0.5–1 week with the audit events.
- THREAT_MODEL.md and this page move from "design" to what was built.
- Hardware checklist, what only a running controller shows (each was read from headers or
  disassembly, not seen working):
  - Before enabling transfers, trace idle HID interrupt IN and CryptoTokenKit CCID bulk IN
    through the first input after a long idle (#122). Record command kinds, transfer sizes and
    counts only. Check whether macOS leaves the read pending, pauses and resumes the same ring
    message, or replaces it on each timeout. The controller has no polling timer. It can keep
    the same read pending under cancellation pressure, but a reset or replacement still
    requires an unlink. Repeated mandatory aborts can exhaust rule 7's limits. Verify that
    the first input arrives once, with no stalled read, missing reply or detach. The fake
    driver cannot establish the actual command sequence or usbipd's abort behaviour.
  - NoResponse messages: `-[IOUSBHostCIEndpointStateMachine
    enqueueTransferCompletionForMessage:status:transferLength:error:]` passes over valid NoResponse
    messages before the one it completes and fails ("does not match the current transfer") for a
    message that isn't that one. Seen by the PR #119 review in an lldb disassembly of IOUSBHost on
    the owner's Mac (macOS 27.4, build 26D5036g, installed on 2026-12-16), not on a running controller: check which
    messages the kernel marks NoResponse in a control transfer, that the adapter's cursor walk
    completes the right one, and that no completion is refused in normal use (a refusal blocks
    the endpoint; the log says so).
  - Which refCon the interest callback receives for kUSBHostMessageControllerException and
    kIOMessageServiceIsTerminated: the adapter expects the interface object, and with one
    controller fails it whatever the refCon.
  - The registry entry that carries the controller's UUID (USBBoundDrivers' walk) and the classes
    bound under a YubiKey (hardening, PR #124). Seen on the owner's Mac (macOS 27.4) under real HID
    devices with `ioreg -r -c IOUSBHostDevice -l` (no smart-card reader was plugged in):
    AppleUSBHostCompositeDevice, IOUSBHostInterface, AppleUserHIDDevice (instance
    AppleUserUSBHostHIDDevice, bundle com.apple.AppleUserHIDDrivers), IOUSBHostHIDDevice,
    IOHIDInterface, AppleUserHIDEventService (instance AppleUserHIDEventDriver),
    IOHIDEventServiceUserClient, IOHIDLibUserClient and AppleUSBHostDeviceUserClient (named by
    process: airportd, SRRemoteUsbDaemon, browsers), plus hub classes. AppleUSBHostLegacyClient
    and AppleUSBHostFrameworkInterfaceClient (the review's suspects) weren't there; they are
    allowed by name. Check under a YubiKey: the CCID interface's entries (CryptoTokenKit's reader),
    that a CCID-only key settles (something bound to one interface), and that no entry carries a
    bundle id outside com.apple.
  - Whether IOUSBHost.framework makes a device-level client (an `IOUSBHostDevice` opened from user
    space) besides the interface one, `AppleUSBHostFrameworkInterfaceClient`. Its class would match
    no allowed prefix, suffix or name, so a process opening a presented device that way would get
    it detached: add it by name if it exists (issue #126).
  - Whether a presented device's registry entry carries a `locationID` (or another property) that
    names the controller's port, so two devices with the same ids get a settle verdict each
    (§4.4).

**Total:** about 8–9 weeks of work, U1 and S now, U2 next, U3 whenever Apple answers.

### Open questions

| # | Question | Answered in |
|---|---|---|
| Q1 | Does a non-root process with the entitlement get a working controller? | U2 in a VM, or the grant (unentitled: `0xE00002CD`; the headers mention no root requirement, §6.1) |
| Q2 | Does the Windows smart-card stack veto usbipd's import of a YubiKey whose CCID interface it holds (`ST_DEV_BUSY`, `CR_REMOVE_VETOED` in `ConnectedClient`)? | U1, owner's PC |
| Q3 | Does Glide's block rule stop LAN clients while loopback still works, with usbipd's allow rule present? Does it break `usbipd attach --wsl` under WSL 2's NAT networking, does excluding the WSL subnet fix that, and does mirrored networking go over loopback? | U1, owner's PC and another machine |
| Q4 | Can the Microsoft Store (MSIX) build run the elevated `--usb-setup` step and winget? | U1: not in the Store build (below) |
| Q5 | Which first-attach prompts (Keyboard Setup Assistant, "Allow accessory to connect?") does macOS show for a device on a virtual controller? | U2 in a VM, or the grant (needs a running controller) |
| Q6 | Can the controller present SuperSpeed ports? | U2 (not needed for v1) |

**Q4, what U1 found (documentation only, not tried).** Microsoft's packaging guidance says apps
that need elevation for any part of their functionality aren't accepted into the Store, and the
`allowElevation` capability is restricted (Windows 10 1809+) and approved only on strict criteria.
Store policy 10.2.4 also generally doesn't allow a dependence on non-Microsoft drivers or NT
services (usbipd-win is both). Glide's MSIX manifest declares no elevation, and its existing
firewall repair already refuses in the packaged build. So U1 makes the Store build refuse the
setup step (`--usb-setup` exits 5 with "use the installer (MSI) version") rather than ask. The
rest still works there when a device is already shared and the rule is in place, both done outside
Glide. Still UNCONFIRMED: whether a packaged app may start `ShellExecuteEx` `runas` at all, and
whether it can run winget through its app execution alias. **Q2** is unchanged: it needs the owner's PC. The viewer shows
usbipd's `ST_DEV_BUSY` refusal as "in use: another program attached it, or Windows wouldn't
release it", which is what a veto would look like.

### Open follow-ups

Not part of this design's checks yet; each becomes work in the phase named.

- **Vectors fed in chunks.** The shared vectors give each stream whole; `--selftest` already feeds
  them in pieces, but the Rust and Swift tests should too, so every implementation shows it holds
  incomplete headers the same way (U1).
- **usbipd's whole-endpoint abort.** Done in U2: usbipd-win aborts the whole endpoint once it has
  an unlink for every pending submit on it (`AttachedEndpoint.HandleUnlinkAsync`). When a pause
  unlinks one direction it also unlinks the other direction's transfer. That one keeps its real
  result (an OUT the device took completes, never written twice) and is submitted again only if it
  comes back cancelled. These unlinks also count under rule 7. A transfer that comes back cancelled without
  the Mac asking completes with an error: the endpoint halts and macOS resets it, never an endless
  resubmit.
- **Which direction usbipd-win aborts.** PROTOCOL.md §8.4 says usbipd-win aborts an endpoint
  number in both directions (so the host unlinks the other direction too and holds new submits on
  the number), while the gate's rule 7 (#120, `USBPending`) models one raw endpoint, `ep` with
  0x80 for IN, as `AttachedEndpoint` keys it. If the abort really takes both directions, rule 7
  under-counts what it frees for the other one (it would release less than usbipd does, which is
  safe); if it takes one, the collateral unlink is unneeded. Settle it from usbipd-win's source
  (`AttachedClient.HandleUnlinkAsync` and what `AbortPipe` is given) and make the two agree (U3).
  Meanwhile the host holds an endpoint number, in both directions, while any request on it has an
  unlink unanswered (the paused transfer's tombstone and its sibling's unlink alike), so a new
  submit can't be taken by an abort of the other direction.
- **Unbind when the feature is turned off.** Done in U1: Glide records the devices it shared
  (config `usb_shared`), and turning the switch off offers to stop sharing them (one UAC prompt).
- **usbipd-win's port.** Done in U1: the viewer finds the port usbipd's process listens on
  (see §4.2, 4) instead of assuming 3240.
- **Tie the WSL exemption to the vEthernet interface.** The rule's WSL exemption allows WSL's
  subnet as a remote address range on any interface; a LAN that happens to use the same range
  would be allowed too. Restricting the exemption to the `vEthernet (WSL…)` interface (an
  interface-scoped rule) would close that (U1 follow-up).
- **Fuzz the stream checks** (the gate, the reply check, the descriptor and report parsers) in U1,
  like the other messages.
- **usbipd-win's handling of submits and unlinks**, to check on the owner's PC (U1): whether it
  sizes a control transfer's buffer by `transfer_buffer_length` or by the setup packet's `wLength`.
  Answered from its source (v5.3.0, `AttachedClient.cs`, `AttachedEndpoint.cs`): it does **not**
  free a cancelled submit before it sends the `RET_UNLINK`. The buffer stays pinned until the
  transfer completes or the endpoint is aborted, which happens only once usbipd has had an unlink
  for every submit pending on that endpoint; the gate counts it until then (PROTOCOL.md §8.5
  rule 7). It never sends a `RET_SUBMIT` for a submit after the `RET_UNLINK` (−104) that ended it:
  its writer drops the reply of a submit an unlink won.
- **Read the managed `DisableUSBRedirection` preference** on the Mac. Done in U2: read when a session
  starts offering USB, on every Settings change and whenever it changes (a configuration profile
  change, or within 5 s for ordinary preferences); a value that isn't a boolean counts as set, and
  while it's set the Settings switches are disabled ("Turned off by your organization"). The MDM
  templates and `tools/fill-mdm-profiles.sh --disable-usb` set it.
- **Command timeouts share the session queue.** The controller answers commands on the session
  queue, and a `respondFrame` that sleeps on it (a slow send) delays them; macOS's command timeout
  (4 s for most) is fatal to the controller. A queue of its own for the controller would remove
  the coupling (U3).
- **Transfers over 1 MiB fail rather than split.** A Normal message longer than `USB_URB_MAX` is
  completed with an error; splitting it into several submits would carry it (U3, if a device
  needs it).
- **`remove()` leaves messages in the ring.** Destroying a device doesn't complete the transfer
  messages still queued on its endpoints; they are left for macOS to abort. The controller could
  complete them as offline first (U3).
- **BOS and string descriptors are passed through unchecked.** Only device, configuration and
  report descriptors are checked (PROTOCOL.md §8.5); a BOS descriptor's capabilities and string
  descriptors reach macOS as the device sent them. Checking their framing (lengths, types) would be
  cheap; what macOS does with their contents is the question (U3).
- **`mock_host.py --usb`**: play the host's side against the real viewer and a real usbipd on the
  PC (enumerate the YubiKey, send a CTAPHID `INIT`, detach), so the PC side is tested on hardware
  without a Mac. Not built (U3).
- **Strictly serial completions per endpoint.** The controller keeps one transfer on the wire per
  endpoint and completes in ring order; a device that answers out of order on one endpoint isn't
  possible over USB/IP's per-endpoint queue, but nothing checks it (U3).
- **Transfer lengths.** A completion's length is 28 bits in IOUSBHostCIMessage, so a transfer over
  256 MiB couldn't be reported; moot while `USB_URB_MAX` is 1 MiB, and to revisit if that grows.
- **A nonzero route in DeviceCreate** (a device behind a hub) is refused: v1 presents no hubs.
  Done in U2.
- **A failed completion halts the endpoint.** Every error completion halts it, as hardware would,
  and macOS resets it; a device that errors often costs a reset each time (by design).
- **Confirm on a VM with the entitlement**: the classes `USBBoundDrivers` expects under a
  presented YubiKey (FIDO and CCID, with Safari and a Chromium browser using it), and that the
  registry entry carrying the controller's UUID is where the adapter looks (if not, every device
  is detached after 15 s: the check fails closed); that a settled look comes within 15 s (the
  configuration's interfaces, IOKit not busy, something bound); and the HID allowlist
  (FIDO and vendor pages only) against real security keys' report descriptors (Yubico, Google
  Titan, Feitian, SoloKeys, Nitrokey), so none falls to `hid_input` by a usage the allowlist
  missed.
- **One transfer per endpoint.** The controller keeps one transfer on the wire per endpoint, so a
  bulk IN endpoint reads nothing ahead. Enough for HID and CCID; a mass-storage device would want
  several (U3, if measured too slow).
- **Pace `UsbData` behind video.** The session writes the device channels' messages as they come;
  bulk data isn't held back for video frames yet (U3, with the latency measurements).
- **A device-level IOUSBHost.framework client** (U3 checklist above): if macOS has one besides
  `AppleUSBHostFrameworkInterfaceClient`, `USBBoundDrivers` would see it as unexpected and detach
  the device; allow it by name once seen.
- **Log rate limits for port and "presented" lines.** Done (issue #126): the controller's port
  lines (a device on or off a port, its address) and the session's "presented" lines are capped at
  20 a second each, then one line for the rest, as the request and detach lines already were.
- **Per-device settle state** for two devices with the same ids (§4.4): they share one verdict
  until the registry's port can be mapped to the controller's (U3).
- **A device list and Detach on the Mac.** The menu bar doesn't list the PC's devices yet, and only
  the PC can detach one (U3).
- **Record what macOS does with a redirected device**: which configuration its stack selects, and
  whether its HID parser joins a usage to the page in effect where it is declared or at the next
  Main item (the host's classifier assumes either, §8.6) (U2).
- **Group Policy firewall rules**, to test on a domain-joined PC (U1 follow-up): the check reads
  rules through `INetFwPolicy2`, which lists the local store and may not show rules a GPO
  delivers, and with **Apply local firewall rules** set to *No* (local policy merge off) Windows
  ignores the rule the setup step adds while the check still sees it. Record what both show, and
  whether the check must read the effective policy (or treat merge-off as *can't check*).
- **Dual-stack listener rows**, to test on the owner's PC (U1 follow-up): `tcp_rows` reads a
  listener on `::` and IPv4-mapped rows from the IPv6 TCP table as IPv4. Confirm how usbipd's
  listener and the Mac's connection to it actually appear in both tables, so `usbipd_port` and
  `server_pid` match the real rows and never a row of another process.
- **Change the WSL answer later.** `usb_keep_wsl` is asked once and kept; there is no UI to change
  it afterwards (only editing config.json). Settings → *USB devices* should offer it, with Repair
  to rewrite the rule (U1 follow-up).
- **Live checks on a real PC** (U1, the owner's PC), none of which the tests here can do:
  `usbipd state` and `usbipd bind` as the elevated step runs them, under its cleared environment;
  `INetFwProducts` on a clean Windows install (expected: no firewall-category product) and with a
  third-party security suite installed (expected: *can't check*); `check_safe` against a real
  usbipd-win install (its folder, ancestors and DLLs pass); and a stress loop of submit/unlink
  against usbipd to see whether its reader/writer race (§8.5 rule 7, unconfirmed aborts) happens
  in practice, and how often.
- **A model-based gate test in the repo.** The gate's rule 7 was checked against a model of
  usbipd-win's `AttachedClient`/`AttachedEndpoint` (random scheduling, the reader/writer race, a
  lagging decrement) outside the repo. That model should live in `tools/` and run in
  `--selftest`, with the invariant that usbipd never holds more than the gate counts plus the
  unconfirmed cap.
- **Verify the karstx profile's CMS signature.** The claim that Apple granted the entitlement to an
  individual team ([§6.1](#61-the-api-and-the-entitlement)) rests on a provisioning profile whose
  signature wasn't checked (before Appendix A is filed).

---

## Appendix A: Feedback Assistant request (USB host controller interface)

**When:** as soon as the membership is active and the App ID `dev.brandino.glide.host` is
registered (phase S). **Who:** the Account Holder (the owner), signed in with the developer Apple
ID. The exact menu labels below are from Feedback Assistant's usual layout; follow what the app
shows if they differ.

1. On the Mac, open **Feedback Assistant** (Spotlight: "Feedback Assistant"; or
   [feedbackassistant.apple.com](https://feedbackassistant.apple.com) in a browser).
2. Sign in with the Apple ID of the developer account. Check that the account shows the developer
   team, not only the personal account.
3. Click **New Feedback** (the compose button).
4. Choose **macOS** as the platform, then the area **USB** (DTS's instruction; if there is no USB
   area, pick the closest: "IOKit" or "Developer Technologies & SDKs").
5. Type of feedback: **Suggestion** (or "Request" if offered).
6. Title and description: paste the text below, with the team ID filled in.
7. Attach a one-page PDF of §1, §4 and §6 of this page (optional, but it answers the obvious
   questions). Don't attach a sysdiagnose: it isn't needed for an entitlement request.
8. Submit, and write down the **FB number**. Add it to this page's status line, and reply in the
   same feedback if Apple asks questions.

**Title:**

```
Entitlement request: com.apple.developer.usb.host-controller-interface for Glide (dev.brandino.glide.host)
```

**Description:**

```
Hello,

I'm requesting the managed entitlement com.apple.developer.usb.host-controller-interface
(IOUSBHostControllerInterface), which Apple DTS said is requested through Feedback Assistant.

Team ID: <TEAM_ID>  (Apple Developer Program, Individual: Brandon Wilcox)
App: Glide, bundle ID dev.brandino.glide.host
Distribution: Developer ID, notarized, outside the Mac App Store (GitHub releases and a
Homebrew tap). Open source: https://github.com/sudoBrandino/glide

What Glide is
Glide is a remote-desktop app: a Windows PC (the viewer) controls a Mac (the host) over a
mutually authenticated, end-to-end encrypted session (Noise XX with pinned keys), on the LAN
or through our relay.

Why a virtual host controller
Users want to use a USB device that is plugged into the PC on the Mac they control. The first
case is a hardware security key (YubiKey 5) for passkeys and two-factor sign-in in browsers on
the Mac, and its smart card (CCID) for PIV. The PC shares the device with USB/IP (the open-source
usbipd-win). On the Mac, Glide is a user-space USB/IP client: it presents the device on an
IOUSBHostControllerInterface virtual controller, so macOS's own drivers (IOHIDFamily, the CCID
driver and CryptoTokenKit) and apps (Safari, Chromium browsers) use it as if it were plugged in.
No kernel extension and no DriverKit driver. A virtual HID device alone
(com.apple.developer.hid.virtual.device) would cover FIDO but not the smart card or the key's
other interfaces.

Device classes
HID (security keys) and smart card (CCID) by default. Keyboards and pointers are refused by
default (a separate switch, off). Other non-isochronous classes only if the Mac's user turns them
on. No isochronous transfers, no hubs. Glide requires macOS 15 or later.

Security controls
- Off by default on both computers. The PC's user picks each device for each session; the Mac
  cannot list or request the PC's devices.
- Only inside an authenticated session with a paired PC (or one an organization's policy
  allows). Devices detach when the session ends, the device is unplugged, or either user
  detaches it, and the controller exists only during a session that offers USB devices.
- The Mac checks each device's descriptors before macOS sees them and refuses classes its user
  hasn't allowed, and devices whose IDs a driver matches regardless of class. Both ends validate
  the USB/IP stream.
- Organizations can turn it off with a configuration profile (DisableUSBRedirection).
- Planned: a menu-bar entry and a notification for each attached device; limiting it to listed
  vendor and product IDs on the Mac, and auditing attaches, for organizations.

Design: https://github.com/sudoBrandino/glide/blob/main/docs/USB_REDIRECTION.md

I'd be glad to answer questions or give more detail.

Thank you,
Brandon Wilcox
```

## Appendix B: Capability Request (HID virtual device)

The fallback for FIDO ([§7](#7-if-apple-refuses), SECURITY_KEYS.md §2.2). Managed capabilities are
requested as a **Capability Request** on the App ID: Certificates, Identifiers & Profiles →
**Identifiers** → `dev.brandino.glide.host` → **Capability Requests** tab → **Request** next to the
capability → submit the form. Only the Account Holder can submit it, and its status shows on the
same tab ([Apple: Capability Requests](https://developer.apple.com/help/account/capabilities/capability-requests/)).
Whether HID Virtual Device is in that list is UNCONFIRMED until the account exists; if it isn't, use
the DriverKit request form DTS pointed to earlier (SECURITY_KEYS.md §2.2) or Feedback Assistant as
in Appendix A, with the same text.

```
App: Glide (dev.brandino.glide.host), Developer ID distribution, outside the Mac App Store.
Open source: https://github.com/sudoBrandino/glide

Glide is a remote-desktop app: a Windows PC controls a Mac over a mutually authenticated,
end-to-end encrypted session. We'd like the user's FIDO security key, plugged into the PC, to work
on the Mac. Glide would create a virtual HID device with the FIDO usage page (0xF1D0, CTAPHID,
64-byte reports) using CoreHID's HIDVirtualDevice, only while a session has the feature on, so
Safari, Chromium browsers and native apps can use the key through the standard
ASAuthorization and HID paths. Each CTAP request is relayed to the PC, where the user confirms the
relying party in a dialog before the key sees it, and touches the key; key management (reset,
PIN changes, credential management) is refused. The device is a FIDO authenticator only: no
keyboard, mouse or pointer usages. It is off by default and removed when the session ends.
```
