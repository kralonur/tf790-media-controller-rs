# Start here

This puts this client on your TF790's panel: the screen becomes a media remote for your PC, and
you can undo it by pulling the card out.

**About 15 minutes.** Nothing is written to the unit unless you choose the optional last step, and
the very first thing the card does when you boot it is a backup — so there is a way back before
anything changes.

## What you need

| | |
|---|---|
| **The unit** | a TF790 / OBDPEAK K2 with its original firmware, working |
| **A microSD card** | 8 GB or more, and a card reader. **It gets erased**, and the dashcam records onto it — use a spare, or move your recordings off first |
| **A Linux PC** | x86_64 or aarch64. [Nix](https://nixos.org/download) is not required but is the easiest way to follow along: [building](development.md#building) |
| **Power** | external power is recommended. Running it from your PC's USB port works if you drop the panel brightness first: [power](recovery.md#power-prefer-a-charger-over-a-pc-port) |

## 1. Run the media host

The panel is only half the system: something on your PC has to know what is playing. That is the
media host, and it is in this repository:

```sh
git clone <this repository> && cd tf790-media-controller-rs
nix run .#media-host
```

Leave it running while you use the panel. It makes its own token and certificate on first run and
keeps them in `~/.config/tf790`. The next step reads them from there, so there is nothing to copy
between terminals.

It controls your players over **MPRIS**, so it has to run inside your desktop session, as your user,
not as a service; the player you want to control has to expose MPRIS; and volume needs PipeWire's
`wpctl`. Every setting it accepts: [configuration](configuration.md#host-settings).

## 2. Build the client and write the card

```sh
nix run                                  # builds the ARM client, ~2 minutes
nix run .#sd-card -- --device /dev/sdX --wifi wifi.txt
```

`wifi.txt` is your network: `ssid=` and `psk=`, one per line. `--wifi` copies it onto the card and
records this PC's LAN address as the panel's Wi-Fi endpoint, so the panel reaches the host over
either link.

It reads the media host's token and certificate by itself, so the host has to have started once
already — the step above. It says so when it finds none. `--host-config DIR` points it at a
different host, and `--token` / `--cert` set the values by hand.

`/dev/sdX` is your card reader — check it with `lsblk`, because it gets erased. No Nix? The helper
is plain shell: install `mtools`, `curl` and `tar`, then run `./dev/sd-card.sh --device /dev/sdX`
— [details](installing.md#without-nix).

This card does four jobs, in this order:

1. **Backs up your unit** — the firmware and the licensed projection libraries, onto the card,
   before anything else touches it. [What and why](recovery.md#back-up-first).
2. **Gives you a root shell** over the USB link, if you ever want to look inside.
   [How that works](device-access.md).
3. **Runs the client** in place of the vendor UI. [All the options](installing.md#a--run-from-the-sd-card).
4. **Joins your Wi-Fi** and remembers the network on the unit, so the panel keeps working without
   the card. [Both links](configuration.md#the-wi-fi-link).

## 3. Boot it, then take the backup off the card

Power the unit off, put the card in, power on, wait about 30 seconds.

The panel dials your PC over one of two links, and the settings panel switches between them:

- **USB** — the unit's cable creates a network interface when it is plugged in, and the panel dials
  `192.168.77.2`, so the PC needs that address:

  ```sh
  ip -br link                                            # enp…u… is the unit
  sudo ip addr add 192.168.77.2/24 dev <that interface>
  ```

- **Wi-Fi** — already done: the card put the panel on your network and the unit remembers it, so
  this link needs nothing on the PC beyond the host running.

Either way:

- The panel should show this client: a dark screen with an album-art placeholder, and whatever your
  PC is playing. That is the whole install — everything after this is optional.
- The card should now hold `stock-rootfs.bin` and `keep/`. **Put the card back in your PC and copy
  both somewhere permanent.** A backup that only lives on the card inside the unit is not a backup.
- Nothing on the panel? The card writes `debug1.log` for the boot hook and `client.log` for the
  client; between them they name the file or device that failed. Usual causes:
  [recovery → symptoms](recovery.md#symptoms-and-what-they-mean).
- A client that cannot start hands the panel back to the vendor UI rather than leaving it on the
  boot screen, so a broken card is a card to fix, not a unit that looks dead.
- `DISCONNECTED` with `timed out` means the link you are on cannot reach the host. Over USB that is
  the address above, lost on every device reboot — [the PC side](device-access.md#the-pc-side) has
  the `ping` test and the NetworkManager profile that keeps it. Over Wi-Fi it is the PC's firewall
  or an address that has moved — [the Wi-Fi link](configuration.md#the-wi-fi-link).

## 4. If you skipped the host

The panel still boots without it and shows its interface with `DISCONNECTED` — a fine way to check
the install worked. That card has to be asked for: `--unpaired`, because the card helper stops
without credentials rather than hand you a card that can never connect. To connect it later, fill in
`client.env` on the card (the token, the fingerprint, and where your host is listening), then
power-cycle the unit. Which variable is which:
[configuration](configuration.md#connection-settings).

A wrong value shows as `DISCONNECTED` with `timed out` — the interface keeps working, so a
connection problem never looks like a broken install.

## 5. Optional: make it permanent

Everything so far lives on the card. If you would rather not depend on it, the client can go into
the unit's flash instead. This is the only step that writes to the unit and the only one with real
risk — read [recovery](recovery.md) first.

The commands, what it costs you (the recorder and the projection stack), and how to undo it:
[installing → replace the firmware](installing.md#c--replace-the-firmware).

## Back to stock

Pull the card and reboot, and you are where you started. If you flashed the optional step above,
[recovery](recovery.md) covers writing your `stock-rootfs.bin` back.
