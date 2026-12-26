# Start here

Start with a **test card**, without `--firmware`. It runs the client in place of the recorder
but leaves the vendor root filesystem intact. Power off and remove the card to return to the
stock UI. Pairing, Wi-Fi and display settings can persist on the unit's writable overlay.

The card backs up the current root filesystem on first boot. Keep a separate copy on your PC
before trying a permanent install. Treat the card, `client.env`, `wifi.txt` and images as private.

## What you need

| | |
|---|---|
| **The unit** | a TF790 / OBDPEAK K2 with its original firmware, working |
| **A microSD card** | A spare card and reader. **The entire card gets erased**, including any recordings |
| **A Linux PC** | x86_64 or aarch64. [Nix](https://nixos.org/download) is not required but is the easiest way to follow along: [building](development.md#building) |
| **Power** | external power is recommended. Running it from your PC's USB port works if you drop the panel brightness first: [power](recovery.md#power-prefer-a-charger-over-a-pc-port) |

## 1. Run the media host

The panel is only half the system: something on your PC has to know what is playing. That is the
media host, and it is in this repository:

```sh
git clone https://github.com/kralonur/tf790-media-controller-rs.git
cd tf790-media-controller-rs
nix run .#media-host
```

Leave it running while you use the panel. It makes its own token and certificate on first run and
keeps them in `~/.config/tf790`. The next step reads them from there, so there is nothing to copy
between terminals.

It controls your players over **MPRIS**, so it has to run as your user, with access to your session,
not as a system service. The player you want to control has to expose MPRIS, and volume needs PipeWire's
`wpctl`. Every setting it accepts: [configuration](configuration.md#host-settings).

### Start it at login

Optional, once it works: stop the foreground host with Ctrl+C before starting the user service.
Both use the same port.

```sh
mkdir -p ~/.local/share/tf790
nix build .#media-host -o ~/.local/share/tf790/media-host
mkdir -p ~/.config/systemd/user && cp dev/media-host.service ~/.config/systemd/user/
systemctl --user daemon-reload && systemctl --user enable --now media-host
```

Without Nix, replace the `nix build` command with
`cargo install --locked --path media-host --root ~/.local/share/tf790/media-host`. Repeat it after an
update and run `systemctl --user restart media-host`. `journalctl --user -u media-host` shows the
log, and `systemctl --user edit media-host` is the place for
[settings](configuration.md#host-settings).

## 2. Build the client and write the card

In a second terminal in the repository, build the ARM client and identify the card:

```sh
nix run .#build-arm
lsblk -o NAME,SIZE,MODEL,TRAN,MOUNTPOINTS
```

For Wi-Fi, make a private [`wifi.txt`](configuration.md#the-wi-fi-link) outside the repository
with `ssid=` and `psk=`, one per line. The helper copies it onto the card and records this PC's
LAN address. Omit `--wifi` and its path for USB only on a stock unit.

**The next command erases the whole card.** Unmount its partitions and replace `/dev/sdX`
with the card device, not a partition such as `/dev/sdX1`. Check the model and size first.

```sh
nix run .#sd-card -- --device /dev/sdX --wifi "$HOME/wifi.txt"
```

The helper reads the media host's token and certificate by itself, so the host has to have started once
already, as in step 1. It says so when it finds none. `--host-config DIR` points it at a
different host, and `--token` / `--cert` set the values by hand.

The helper [preserves an earlier firmware backup](recovery.md#back-up-first), not arbitrary
files on the card. [Without Nix](installing.md#without-nix) the same helpers are shell scripts.

At boot the card backs up the current firmware and available projection files, sets up USB
Ethernet and runs the client instead of the vendor UI. It does **not** start a remote shell.
Wi-Fi joins in the background. The network is remembered, but the client still needs the card
until you [install it permanently](installing.md#c--replace-the-firmware).

## 3. Boot it, then take the backup off the card

Power the unit off, put the card in, power on, wait about 30 seconds.

With both links configured, the generated card tries USB first and switches to Wi-Fi if USB
doesn't answer. Settings shows which link is in use:

- **USB:** The unit's cable creates a network interface when it is plugged in, and the panel dials
  `192.168.77.2`, so the PC needs that address:

  ```sh
  ip -br link
  # Replace the example with the interface that appeared when you connected the unit.
  sudo ip addr add 192.168.77.2/24 dev enp0s20f0u2
  sudo ip link set enp0s20f0u2 up
  ```

- **Wi-Fi:** The unit remembers the network. Run the updated host on the same LAN. Allow UDP 8765
  for media and mDNS (UDP 5353) on your trusted network for [automatic discovery](configuration.md#when-the-pcs-address-changes).

Either way:

- The panel should show this client: a dark screen with an album-art placeholder, and whatever your
  PC is playing. That is the whole install. Everything after this is optional.
- Look for a fresh `client authenticated` in the host log. **Power off before moving the card**
  to your PC. Copy `stock-rootfs.bin` and `keep/` somewhere permanent. Also keep `client.env` if you
  plan to build firmware. Put the card back in the powered-off unit to continue using card mode.
- Nothing on the panel? The card writes `debug1.log` for the boot hook and `client.log` for the
  client; between them they name the file or device that failed. Usual causes:
  [recovery → symptoms](recovery.md#symptoms-and-what-they-mean).
- A client that cannot start hands the panel back to the vendor UI rather than leaving it on the
  boot screen, so a broken card is a card to fix, not a unit that looks dead.
- `DISCONNECTED` with `no answer from the PC` means the link you are on cannot reach the host. Over
  USB check the PC's address above; it can be lost after a reboot. [The PC
  side](device-access.md#the-pc-side) has the `ping` test. Check the PC firewall on either link.
  Over Wi-Fi, also check for stale address rules ([the Wi-Fi link](configuration.md#the-wi-fi-link)), or a
  network that keeps its devices apart ([when the PC's address
  changes](configuration.md#when-the-pcs-address-changes)).

## 4. If you skipped the host

The panel still boots without it and shows its interface with `DISCONNECTED`, so you can check
that the install worked. That card has to be asked for: `--unpaired`, because the card helper stops
without credentials rather than hand you a card that can never connect. To connect it later, fill in
`client.env` on the card (the token, the fingerprint, and where your host is listening), then
power-cycle the unit. Which variable is which:
[configuration](configuration.md#connection-settings).

A wrong value shows as `DISCONNECTED` with the reason below it. The interface keeps working, so a
connection problem never looks like a broken install.

## 5. Optional: make it permanent

To boot without the card, replace the unit's **only** root filesystem. Read
[recovery](recovery.md) first. A card built with `--firmware` flashes automatically on boot;
it is not a test card. Add `--ota` when building the image if you want to
[update over USB or Wi-Fi](installing.md#updates-over-usb-or-wi-fi) later.

The commands, what the usual build removes (the recorder and projection stack), and how to undo it:
[installing → replace the firmware](installing.md#c--replace-the-firmware).

## Back to stock

For the test card, power off, remove it and reboot. This restores the stock UI but leaves saved
settings in place. After a permanent install, [recovery](recovery.md) covers restoring the original image.
