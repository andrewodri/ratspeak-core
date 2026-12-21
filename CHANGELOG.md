# Changelog

This changelog records user-visible Ratspeak Core changes and release-engineering
changes that materially affect how an artifact is reproduced.

## [Unreleased]

### Added

- Benshi radios (Radtel RT-660, VGC VR-N76, BTech UV-PRO): Network › Radio › Add a radio now asks LoRa or Benshi. The Benshi picker scans for radios with the Bluetooth LE KISS TNC (name, identifier, nickname), and saves the one you pick with a nickname, your callsign and SSID, as the default if you like, and with a radio control choice for later. It connects right away and again whenever the network starts. Its row says what the link is doing (looking, connecting, connected, not transmitting, can't reach the radio) and what to do about it. Edit and Remove are in its details. Needs rsReticulum with `spawn_benshi_kiss_runtime` and `benshi_kiss::link::link_states`.
- Host commands `scan_benshi_radios`, `add_benshi_radio`, `update_benshi_radio`, `remove_benshi_radio` and `api_benshi_radio_states`, and a `benshi` group in `api_hub_interfaces`.

## [1.0.2]

### Added

- Quit Ratspeak Core from the app menu on Mac (⌘Q).

### Fixed and improved

- Moving from Ratspeak 1.1 is faster and more reliable, including identities with a PIN and Offline Inboxes you hosted.
- Offline Inboxes you host sync more smoothly with other inboxes, and Chosen peers gives you more control over who they sync with.
- Offline Inbox downloads are faster.
- Messages and attachments are more reliable on slow connections.

### Build and compatibility

- Built with rsReticulum 1.6.1 and rsLXMF 1.6.1.

## [1.0.1]

If you use Ratspeak for sensitive or vital information, please take the time to understand the new architecture: your network is now managed entirely in the Ratspeak Core app, and Ratspeak, the messenger, is a companion app alongside it. This is a huge change, but it allows a more expansive application layer in the long run. [How Ratspeak Core works](https://docs.ratspeak.org/docs/ratspeak-core/overview)

### Added

- Ratspeak Core is the network Ratspeak runs on, now its own app. It keeps your identities, connections, radios, and backups, and serves Ratspeak and other apps on your device.
- On a computer it lives in the menu bar or tray, starts when you sign in, and keeps you reachable while Ratspeak is closed.
- On Android it's an app beside Ratspeak, with its APK attached to each release here.
- On iPhone and iPad it runs as a VPN, so the network keeps going while both apps are in the background.
- Network shows your connections, radios, and nearby peers on one map, with what each one is doing.
- Identity holds your identities, PINs, recovery phrases, and hardware keys. Keys and phrases show only after the identity's PIN.
- After 10 wrong PINs an identity is erased, with a warning from 3 tries left.
- Hosting runs a server, a channel hub, or an Offline Inbox, and lets your phone reach this computer.
- Android backups include identities with a PIN. Identities without one go only into end-to-end encrypted backups or direct phone-to-phone transfers.
- Check for updates contacts GitHub only when you tap it.
- `ratspeakd` and `ratspeakctl` run the network without a window, on servers too. Their archives are attached to each release.
- Other apps can connect to Ratspeak Core through the `ratspeak-api`, `ratspeak-ipc`, and `ratspeak-ipc-client` crates.
- It takes over Ratspeak 1.x's data in place, once, after checking free space and saving a copy it keeps for 7 days. The move either finishes or changes nothing.

### Fixed and improved

- Moving your data from Ratspeak is more reliable, including profiles with several identities or years of history, and Ratspeak Core explains when a move can't finish.
- Saving a QR image, the first launch on macOS, and the program details on Windows work as expected.

### Build and compatibility

- Use with Ratspeak 2.0.1 or newer.
- Works with Reticulum 1.6.2 and LXMF 1.3.2.
- Android 9 or newer, iOS 17 or newer, macOS 13 or newer, and Windows 10 or 11.
- Linux: Ubuntu 22.04, Debian 12, a current Fedora, or newer. RHEL 9 and its rebuilds lack the WebKitGTK it needs. The AppImage needs FUSE 3 (`fusermount3`). The headless archives' README lists the system libraries they need.
- On Windows, SmartScreen may ask before the first run: choose More info, then Run anyway.

### Known issues

- On Android, an Offline Inbox you hosted in Ratspeak 1.x needs to be set up again after the move.
- With Ratspeak 1.1 still open, Ratspeak Core waits, then carries on once it quits.
- Ratspeak 1.x can't open the data afterwards, so don't reinstall it.

## [1.0.0]

If you use Ratspeak for sensitive or vital information, please take the time to understand the new architecture: your network is now managed entirely in the Ratspeak Core app, and Ratspeak, the messenger, is a companion app alongside it. This is a huge change, but it allows a more expansive application layer in the long run. [How Ratspeak Core works](https://docs.ratspeak.org/docs/ratspeak-core/overview)

### Added

- Ratspeak Core is the network Ratspeak runs on, now its own app. It keeps your identities, connections, radios, and backups, and serves Ratspeak and other apps on your device.
- On a computer it lives in the menu bar or tray, starts when you sign in, and keeps you reachable while Ratspeak is closed.
- On Android it's an app beside Ratspeak, with its APK attached to each release here.
- On iPhone and iPad it runs as a VPN, so the network keeps going while both apps are in the background.
- Network shows your connections, radios, and nearby peers on one map, with what each one is doing.
- Identity holds your identities, PINs, recovery phrases, and hardware keys. Keys and phrases show only after the identity's PIN.
- After 10 wrong PINs an identity is erased, with a warning from 3 tries left.
- Hosting runs a server, a channel hub, or an Offline Inbox, and lets your phone reach this computer.
- Android backups include identities with a PIN. Identities without one go only into end-to-end encrypted backups or direct phone-to-phone transfers.
- Check for updates contacts GitHub only when you tap it.
- `ratspeakd` and `ratspeakctl` run the network without a window, on servers too. Their archives are attached to each release.
- Other apps can connect to Ratspeak Core through the `ratspeak-api`, `ratspeak-ipc`, and `ratspeak-ipc-client` crates.
- It takes over Ratspeak 1.x's data in place, once, after checking free space and saving a copy it keeps for 7 days. The move either finishes or changes nothing.

### Build and compatibility

- Works with Reticulum 1.6.2 and LXMF 1.3.2.
- Android 9 or newer, iOS 17 or newer, macOS 13 or newer, and Windows 10 or 11.
- Linux: Ubuntu 22.04, Debian 12, a current Fedora, or newer. RHEL 9 and its rebuilds lack the WebKitGTK it needs. The AppImage needs FUSE 3 (`fusermount3`). The headless archives' README lists the system libraries they need.
- On Windows, SmartScreen may ask before the first run: choose More info, then Run anyway.

### Known issues

- With Ratspeak 1.1 still open, Ratspeak Core waits, then carries on once it quits.
- Ratspeak 1.x can't open the data afterwards, so don't reinstall it.
