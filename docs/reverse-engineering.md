# How the unit was opened up

The record behind this client: how root was obtained, how a shell was put on a device with no
networking tools, and how the display was taken over from userspace. It is for anyone who wants to
know *how the pieces were found* rather than only how to install the result — and it is condensed
from the original analysis, so the vendor's own files stay the source of truth.

The short version: **nothing was soldered, and no flash was written.** The firmware's own SD-card
hooks hand out root at boot, and the panel turned out to be addressable from a normal userspace
process.

## The board

The silkscreen says **TF790-MAIN-V1.2**, dated 2023/07/05, and the parts that matter later are all
visible:

- the **XT25F128B** SPI-NOR on the front — the 16 MB chip the first dump came from, and what a
  CH341A clips;
- a Samsung **K4B2G1646F** DDR3 — the 256 MB of RAM;
- the **BL-M8733BS2** module — the Realtek WiFi/BT part that appears as `8733bs.ko` and `wlan0`;
- along the edges: the panel ribbon, the microSD slot, the AHD and AUX inputs, speaker and battery
  terminals, and the **TX/RX pads** of the UART console.

![PCB, front](../pictures/tf790-pcb-front.webp)

![PCB, back](../pictures/tf790-pcb-back.webp)

## Reading the firmware

| | |
|---|---|
| Flash | XTX **XT25F128B**, 16 MB SPI-NOR, 3.3 V (no level shifter) |
| First dump | CH341A + `flashrom -p ch341a_spi -r dump.bin`, about 2 minutes |
| Rootfs | **squashfs (xz), 12.4 MB on `mtd2`** — `unsquashfs` it, or `dd if=/dev/mtdblock2` once you are in |

Two things are worth knowing before you trust any offset:

- **The on-flash GPT is stale.** Every offset in it is exactly `0x80000` too low; the kernel
  cmdline's `mbr_offset=524288` explains it. `/proc/mtd` agrees with probing the dump for
  filesystem signatures — use that.
- **The init scripts are the map.** Everything below was found by reading
  `/etc/init.d/S01app` in the extracted rootfs, not by guessing.

## Root: the SD-card hooks

`S01app` mounts the SD card and executes files from it **as root**, and it is not the only hook:

| Path on the card | What it does |
|---|---|
| `/mnt/extsd/debug1` | **run as root at boot**, synchronously — a blocking script holds the whole boot |
| `/mnt/extsd/sdvcam` | replaces `/usr/bin/sdvcam` — your program *is* the UI |
| `/mnt/extsd/gocsdk` | replaces `/usr/bin/gocsdk` |
| `/mnt/extsd/zlink/lib/` | prepended to `LD_LIBRARY_PATH` — library interposition |
| `/mnt/extsd/core.exe*` | `core_pattern` target — crashes dump the card |

The card has to be a **FAT32 superfloppy**: no partition table. `mdev.conf` looks like it
automounts, but `/usr/bin/hotplug.sh` is a no-op (its whole body sits inside a heredoc comment), so
the only mount is `S01app`'s whole-disk one — and a card whose sector 0 is an MBR fails the kernel's
sanity check on that mount. The device mounts it with `fmask=0022,dmask=0022`, so a file lands as
mode 0755 and an extensionless script named `debug1` **is** executable.

That is the whole way in: one script on a spare card, root at boot, and pulling the card puts the
unit back exactly as it was. [device access](device-access.md) is the same mechanism written as a
supported install path.

## A shell on a device with no networking tools

Getting root was the easy half. The stock busybox has **no `telnetd`, `httpd`, `nc`, `wget`,
`base64`, `head` or `xxd`**, and the only network tools are `ping` and `traceroute6` — there is no
built-in way in at all.

**The link.** The kernel has only the `ncm` and `mass_storage` gadget functions — no `acm`, no
`ecm`, no `rndis` — so this is CDC-NCM Ethernet, not a serial port. The vendor's `S50usb` creates
the gadget **empty**, and an empty gadget can never bind, so the job is to *complete* it: create
`functions/ncm.usb0` in configfs, link it into `configs/c.1`, bind the UDC. The unit is then
`192.168.77.1` and the PC is `192.168.77.2`.

**The shell.** A statically linked musl Rust binary that turns TCP **2323** into `/bin/sh`. Files
go the other way through the shell itself — `printf` with POSIX octal escapes, md5-verified at both
ends — because there is no `nc`, no `/dev/tcp` and no `tftp`.

Two behaviours cost real time and are worth keeping:

- **`otg_role` flips under you.** The vendor UI sets it to `usb_host` for wired phone projection,
  which unbinds the gadget and takes the link down mid-session. A background loop that re-asserts
  `usb_device` and re-binds the UDC fixes it — that is why [device access](device-access.md) can
  tell you the USB link is normal to lose on a reboot.
- **`ping` is the only trustworthy liveness test.** The USB gadget is managed by the kernel's USB
  stack and the interface address lives on the PC side, so both survive the *guest kernel dying*.
  A hung device looks enumerated with a live address; the tell is an `INCOMPLETE` ARP entry.

Later, the same script was moved into the writable overlay as an init script, so the shell comes
back every boot with no card in the slot.

## Drawing on the panel

The framebuffer looks like the obvious way in, and it is — but only after you learn which buffer
the display engine is actually scanning.

**What the hardware does.** The display engine does not consume CPU physical addresses. It reads a
small set of windows the display driver has registered, and **`/dev/fb0`'s buffer is one of them,
registered at DE address `0`**. The layer, however, *boots* pointing at a different registered
window — `disp_reserve` at DE address `0x800000`, where the boot logo lives.

That is the trap: writing `fb0` changed nothing, because `disp_reserve` was what got scanned out,
and **`fb0` contained a copy of the logo**, so reading it back looked like proof that it was the
live buffer. The screen did not update until the layer was pointed at the window `fb0` maps:

```c
/* via libhwdisplay: layer_get_para / layer_set_para on a 184-byte struct
   +0x20 buffer address (low word)   +0xA8 enable
   +0xAC channel, +0xB0 layer        -> ch2 / lyr0 is the live one */
uint8_t param[184] = {0};
int chn = 2, lyl = 0;
memcpy(param + 0xAC, &chn, 4);
memcpy(param + 0xB0, &lyl, 4);
layer_get_para(param);
uint32_t addr = 0x00000000, en = 1;
memcpy(param + 0x20, &addr, 4);
memcpy(param + 0xA8, &en,   4);
layer_set_para(param);
```

The address persists in the driver, so the privileged step happens once (at boot, or just before
the app starts) and drawing afterwards is plain memory writes — which is what this client does, and
why it restores the saved parameters on shutdown instead of leaving the panel in its own state.

**You cannot draw *on top*.** The layer setter hard-caps zorder at **16**, and the boot logo
already sits at 16. The route is to render **into** the layer, not over it.

**The pixel layout is not what `fb0` advertises.** The engine reads the buffer transposed and
vertically flipped, at a stride of 2400 bytes, while `fb0` reports 6400:

```c
/* screen (x, y) -> buffer word; argb is 0xAARRGGBB */
fb[x * 600 + (599 - y)] = argb;
```

So drawing in the advertised landscape geometry gives thin, sheared lines. The experiment that
settled it was a **flat-colour fill**: a uniform colour cannot be misread by stride, orientation,
crop or scale, whereas a patterned image can look plausible while being wrong. The screenshots in
[development](development.md#screenshots) are reassembled as 600×1600 for the same reason — that is
the engine's view of the buffer, not a quirk of the capture.

**`dlopen` needs a dynamic binary.** `libhwdisplay.so` is the vendor's, and static musl cannot
`dlopen` — it fails at *runtime*, not at link time, and `-C target-feature=-crt-static` alone still
produces a static-pie on this target. That is why this client is built dynamically and ships its
own musl loader: the vendor's `/lib/ld-musl-armhf.so.1` is too old for `getrandom`, and the system
one must not be replaced ([what has to exist](installing.md#what-has-to-exist-on-the-device)).

**How the numbers were measured**, since none of this is documented by the vendor:

| Tool | What it gave |
|---|---|
| the DE's own error counter | a rejected address costs exactly one failed fetch per frame (~60/s) — that is how the registered windows were mapped |
| `/sys/class/sunxi_dump/` | physical memory read from userspace, bypassing `CONFIG_STRICT_DEVMEM` — this is how the display buffer was identified |
| `/proc/kallsyms` (readable as root, ~32k symbols) | `disp_*` driver internals, far faster than decompressing the kernel |
| `layerparam`-style dumps | the 184-byte layer struct, field by field |

## What else the firmware gives you

- **The rootfs is an overlayfs** whose upper layer is a **320 KB JFFS2 partition** (`mtd3`), so
  `/etc` is writable and edits persist across reboots — that is where this project's Wi-Fi
  credentials and launcher shadow live.
- **Nothing is signature-checked**: U-Boot reports `verify=N` and
  `sunxi_secure: normal`, so a modified rootfs boots.
- **There is a lot of unused silicon**: `/dev/cedar_dev` (hardware H.264), `/dev/g2d` (2D blit),
  a full V4L2 capture stack, and ION for physically contiguous memory (`libion.so`).
- **It is musl, not glibc** — which is what makes a `zig cc -target arm-linux-musleabihf` binary a
  usable development tool on this unit.

## Traps worth knowing

| Trap | Why it matters |
|---|---|
| Writing `fb1`–`fb7` | They report `smem_start = 0` while claiming a size; writing one hangs the kernel. Only `fb0` is the live buffer |
| `dispdbg switch` | Disables the display manager and hangs the kernel; only a power cycle recovers |
| A hung kernel looks alive | The USB gadget and the host-side IP survive it; `ping`/ARP is the truth |
| A PC USB port as the power supply | The stock boot's inrush browns it out: a ~0.5 s reset loop that looks like a brick |
| Filling the overlay | 320 KB total, ~152 KB free — scripts fit, binaries do not |
| The 1970 clock | Userspace sets the time late in the boot; anything TLS-related fails before that |

## Where this repository uses all of it

- [device access](device-access.md) — the SD-card hooks as a supported way in, and the USB link.
- [installing](installing.md) — what has to exist on the device, and the three install paths.
- [development](development.md) — the cross toolchain, previews, screenshots, the USB sandbox.
- [recovery](recovery.md) — the way back, and what not to touch.
