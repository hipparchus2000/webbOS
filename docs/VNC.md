# VNC remote desktop (VeNCrypt / TLS only)

LenaOS can serve its desktop over VNC on TCP port 5900, encrypted
with TLS 1.3 via the VeNCrypt security type. There is **no
unencrypted mode**: plain RFB security types (None, classic VNC
Authentication in clear) are never offered, and a viewer that
asks for one is disconnected. If a viewer cannot do VeNCrypt, it
cannot connect — that is deliberate.

**Viewer that works: [TigerVNC Viewer](https://tigervnc.org/)**
(Windows, macOS and Linux; downloads via tigervnc.org or the
[TigerVNC GitHub releases](https://github.com/TigerVNC/tigervnc/releases)).
RealVNC Viewer and TightVNC Viewer do **not** speak VeNCrypt
(RealVNC uses its own proprietary encryption) and will not
connect to LenaOS. On Windows, install the TigerVNC viewer
(the `tigervnc64-…` installer; you only need the viewer, not
the server).

## Turn it on (LenaOS side)

At the serial/console prompt:

```
vnc password <password>    # up to 8 characters are used
vnc enable
vnc status                 # shows the address and pin-sha256
```

`vnc enable` prints the address to connect to and, on first
use, generates a self-signed TLS certificate and prints its
SHA-256 fingerprint and its `pin-sha256` value, for example:

```
[vnc] certificate fingerprint (SHA-256): 3A:9F:…:C1
[vnc] pin-sha256="UuyJZ9vVRnMxHKzfHYFeZvKHBM9684cJvnmOG6g08A4="
[vnc] remote desktop on: connect TigerVNC Viewer to 192.168.1.50:5900
```

Note the `pin-sha256` value down: that is what TigerVNC's
certificate prompt actually shows (verified against Viewer
1.13.1 — it does not show the certificate fingerprint).
The server is off by default and
refuses to enable until a password is set (or you explicitly
run `vnc none on` for encrypted-but-unauthenticated access,
which anyone on the LAN can then use — the password is the
recommended setup). The setting persists across reboots in
`/VNC.TXT` on the boot disk; `vnc disable` turns it off,
`vnc kick` disconnects the current viewer, `vnc gencert`
generates a fresh certificate (viewers will prompt again),
and `vnc fingerprint` re-prints the fingerprint and pin.

Make sure the desktop is actually up (logged in) — the viewer
shows whatever is on the LenaOS screen, including the login
screen.

## Connect (Windows, TigerVNC Viewer)

1. Recommended first: add a hosts entry mapping the name
   `lenaos` to the LenaOS address (the certificate is issued
   for that name). On Windows, edit
   `C:\Windows\System32\drivers\etc\hosts` as Administrator
   and add a line like `192.168.1.50 lenaos`, using the
   address `vnc status` printed. Connecting by raw IP address
   works too, but then TigerVNC's prompt only says the
   hostname does not match the certificate and shows no
   `pin-sha256` to compare — you would be accepting blind.
2. Start **TigerVNC Viewer**. In the **VNC server** box enter
   `lenaos::5900` (double colon for an explicit port; or
   `lenaos:0`, display 0 = port 5900).
3. Click **Options… → Security** and make sure encryption is
   enabled (the X509/VeNCrypt options). Leave any "None" /
   unencrypted options off — LenaOS refuses them anyway.
4. Click **Connect**. Windows Defender Firewall may ask
   whether to allow TigerVNC on your network; allow it on
   **Private** networks.
5. **Certificate prompt:** the first time, TigerVNC says the
   certificate has been signed by an unknown authority and
   shows its details, including a `pin-sha256="…"` value.
   Compare that with the `pin-sha256` from `vnc fingerprint`
   on LenaOS — they must match exactly. Only then accept
   ("make an exception") and let TigerVNC remember it. If
   the pin ever changes unexpectedly (you did not run
   `vnc gencert`), do not connect: something else is
   answering on that address.
6. Enter the VNC password you set with `vnc password`
   (first 8 characters). Three wrong attempts lock new logins
   out for 30 seconds.

You should see the LenaOS desktop and be able to drive it with
mouse and keyboard, including the scroll wheel and clipboard
copy/paste of plain text (Latin-1 characters).

## Security notes

- **LAN only.** The connection is encrypted and
  password-authenticated, but do not port-forward 5900 from
  the internet. For access away from home, come in over a VPN
  (LenaOS has a WireGuard inbound VPN, `wg` command) and then
  connect to the LAN address.
- The VNC password is at most 8 characters (a protocol limit)
  and is checked inside the TLS tunnel. Use all 8 characters
  and do not reuse an important password.
- `/VNC.TXT` on the boot disk holds the TLS private key and
  the derived password key. Anyone who can read that file can
  impersonate the server (the fingerprint would still match)
  and brute-force the password offline. Treat the boot disk
  accordingly.
- One viewer at a time: a second viewer connecting
  (non-shared, the TigerVNC default) disconnects the first,
  after authenticating.

## Quirks and troubleshooting

- **Two mouse cursors:** LenaOS draws its cursor into the
  screen, and TigerVNC draws a local one too. In
  **Options… → Input** (or the viewer's cursor settings) set
  the local cursor to a small dot or none.
- **Esc exits the desktop** to the console prompt, exactly
  like pressing Esc on a local keyboard. Reconnecting shows
  whatever is on screen then; relaunch with the `show`
  command at the prompt.
- **Connection refused:** the server is off (`vnc enable`),
  or the address is wrong — check `vnc status` for the
  current DHCP address.
- **"No matching security types" / encryption errors:** the
  viewer is not offering VeNCrypt, or encryption is disabled
  in its options. Use TigerVNC with encryption on; LenaOS
  will not fall back to plaintext.
- **Certificate changed warning:** expected after
  `vnc gencert`; verify the new `pin-sha256` with
  `vnc fingerprint` before accepting. Not expected otherwise.
- **Slow screen updates:** only Raw encoding is implemented
  (with changed-tile detection), so a full-screen change is a
  few megabytes even on a LAN. Fine for desktop use, not for
  video.
- **Resolution:** the viewer gets the current framebuffer
  size (typically 1280×800). If the resolution changes, the
  viewer is disconnected and reconnects at the new size.

Implementation: `kernel/src/common/bundle2/vnc.rs` (RFB +
VeNCrypt), `kernel/src/common/tls/server.rs` (TLS 1.3 server
and certificate generation). Tested by `tests/vnc_qemu.py`
(Python VeNCrypt/TLS client against QEMU),
`tests/drive_vnc_client.py` (real TigerVNC Viewer 1.13.1
under Xvfb against QEMU: plain types refused, wrong password
+ lockout, unknown-certificate prompt, X509Vnc/X509None
connect, mouse/keyboard/clipboard, reboot persistence) and
the `vnc` legs of the in-guest `bundle2test`. The Windows
viewer itself has not been run against LenaOS yet.
