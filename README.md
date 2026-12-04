# omarchy-hwdetect

Detects hardware from sysfs and installs the packages and enables the services
it needs. A ~40 KB C binary that depends on libc only; a full run takes a few
milliseconds and spawns nothing until there is work to do (then one `pacman`
call and one `systemctl` call). Targets Omarchy 4.6+ on Linux 7.3+.

```
omarchy-hwdetect -n                 # what would be installed/enabled
omarchy-hwdetect -n -v              # ... and why each rule did not match
omarchy-hwdetect                    # do it (sudo when not root)
omarchy-hwdetect --root /mnt        # installer: target mounted at /mnt
arch-chroot /mnt omarchy-hwdetect   # installer: inside the chroot
omarchy-hwdetect --list-packages    # every package a rule can pull (ISO mirror)
```

## How it detects

- `modalias` / `pci`: every `/sys/bus/*/devices/*/modalias`, plus the DMI and
  CPU modaliases. Only sysfs is read, so runtime-suspended devices stay asleep
  (unlike `lspci`).
- `dmi.<attr>`: `/sys/class/dmi/id/<attr>`.
- `cpu.vendor`, `cpu.family`, `cpu.model`: decoded from the x86 CPU modalias.
- `compatible`: `/sys/firmware/devicetree/base/compatible` (aarch64).
- `battery`: a present system battery (`scope=Device` peripherals ignored).
- `exists`, `arch`, `installed`, `rule`.

Installed packages (including `provides`) are read from the pacman database
and enabled units from `/etc/systemd/system/*.wants`, so a machine that is
already set up costs no process spawns.

## Rules

`/usr/share/omarchy/hwdetect/rules.d/*.rules`, overridden per file name by
`/etc/omarchy/hwdetect/rules.d/` (an empty file or a `/dev/null` symlink masks
one). All conditions in a rule must hold; `a | b` within a value means either;
a leading `!` negates a condition. Values are globs (case-insensitive).

```ini
[nvidia-gsp]
description = NVIDIA Turing or newer (GSP firmware)
arch = x86_64
pci = 10de:1e00-ffff/03          # vendor:device-range/class-prefix
packages = linux-omarchy-nvidia-open nvidia-utils libva-nvidia-driver

[thermald]
cpu.vendor = intel
cpu.model = 42-
battery = yes
!exists = /sys/devices/platform/thinkpad_acpi/dytc_lapmode
packages = thermald
services = thermald.service
```

`rule = NAME` / `!rule = NAME` refers to an earlier rule's result, which gives
first-match-wins chains (see the NVIDIA 580xx rules).

## udev

`90-omarchy-hwdetect.rules` runs `omarchy-hwdetect --udev` for added devices.
That mode only matches `$MODALIAS` against device rules and checks the pacman
database; when something is missing it sets `OMARCHY_HWDETECT_PENDING=1`, and
the device pulls in `omarchy-hwdetect.service`, which does the install outside
udev's worker timeout. `touch /etc/omarchy/hwdetect/disabled` turns that off.

## Chroot and services

With `--root DIR` it uses `pacman --sysroot DIR` and `systemctl --root=DIR
enable`. Inside a chroot (or any system where PID 1 does not share our root)
units are enabled but not started; on a booted system they are also started.

## Not ported

Scripts that write files rather than install packages stay as they are:
the Meteor Lake `intel_lpmd` drop-in, the Framework 16 QMK udev rule, and the
N1x / GB10 / Apple platform setup.

## Tests

`make check` runs fixture tests against a fake sysfs and pacman database with
stub `pacman`/`systemctl`.
