# omarchy-hwdetect

Detects hardware from sysfs, then installs the packages, enables the services
and writes the config files it needs. Rust, with rules in Lua (system Lua 5.5
through mlua); the only runtime dependency is `liblua`. A full run takes a few
milliseconds and starts no processes until there is work to do. Targets Omarchy
4.6+ on Linux 7.3+.

```
omarchy-hwdetect -n                 # what would be installed/enabled/written
omarchy-hwdetect -n -v              # ... why each rule did not match, file diffs
omarchy-hwdetect                    # do it (sudo with a TTY, pkexec without)
omarchy-hwdetect --root /mnt        # installer: target mounted at /mnt
arch-chroot /mnt omarchy-hwdetect   # installer: inside the chroot
omarchy-hwdetect --cat              # rule files in effect, overrides and masks
omarchy-hwdetect --list-packages    # every package a rule can pull (ISO mirror)
```

## Rules

Rules are `*.hw.lua` files, laid out like systemd's config directories:

| Directory | Owner |
|---|---|
| `/etc/omarchy/hwdetect.d/` | sysadmin |
| `/run/omarchy/hwdetect.d/` | runtime |
| `/usr/lib/omarchy/hwdetect.d/` | Omarchy (package) |

A file overrides one of the same name in a later directory; an empty file or a
`/dev/null` symlink masks it. Files run in name order. With `--root`, they are
read from the target. `--rules DIR` (repeatable) replaces the search path.

```lua
rule "nvidia-gsp" {
  description = "NVIDIA Turing or newer (GSP firmware)",
  arch = "x86_64",
  pci = { "10de:1e00-ffff/03" },            -- vendor:device-range/class-prefix
  packages = { "linux-omarchy-nvidia-open", "nvidia-utils" },
}

rule "thermald" {
  cpu = "intel",
  cpu_model = "42-255",                      -- a number, "lo-hi", or a list
  battery = true,
  when = function(hw) return not hw.exists("/sys/devices/platform/thinkpad_acpi/dytc_lapmode") end,
  packages = { "thermald" },
  services = { "thermald.service" },
}

rule "framework16-qmk" {
  vendor = "Framework*",
  product = "*Laptop 16*",
  packages = { "qmk-hid" },
  files = {
    -- source is relative to $OMARCHY_PATH; use content = "..." for inline text
    { path = "/etc/udev/rules.d/50-framework16-qmk-hid.rules",
      source = "default/udev/framework16-qmk-hid.rules", mode = "0644" },
  },
}
```

A rule matches when every match key it sets matches, and then `when(hw)`, if
present, returns `true`. Within a key a list means "any of these"; across keys
all must hold. Globs use `*`, `?` and `[...]`.

| Key | Matches |
|---|---|
| `arch` | `x86_64`, `aarch64`, … (glob) |
| `pci` | a PCI device: `vvvv:dddd`, `vvvv:*` or `vvvv:lo-hi`, plus optional `/class` prefix |
| `modalias` | a device modalias (glob) |
| `cpu` | x86 CPU vendor: `intel`, `amd`, … (glob) |
| `cpu_model` | x86 CPU model number or `"lo-hi"` range; needs `cpu` |
| `battery` | `true`: a system battery is present; `false`: none is |
| `chassis` | a systemd chassis name, or a raw SMBIOS enclosure type number |
| `vendor` | DMI `sys_vendor` (glob) |
| `product` | DMI `product_name` or `product_family` (glob) |
| `compatible` | a devicetree `compatible` entry (glob) |

`chassis` names are systemd's: `desktop`, `laptop`, `convertible`, `server`,
`tablet`, `handset`, `watch`, `embedded`, `vm` and `container`. As in
`hostnamectl chassis`, `CHASSIS=` in the target's `/etc/machine-info` wins,
then udev's `ID_CHASSIS` from systemd's hwdb, then a VM is `vm`, then the DMI enclosure type, the ACPI PM profile and the
devicetree `chassis-type` decide. A number such as `10` or `0x0A` matches
`/sys/class/dmi/id/chassis_type` as-is (see `dmidecode -t chassis`), for when
the names are too coarse; it ignores the overrides and the VM check. Not every laptop has a
battery and not every one reports its chassis right, so the Intel power rules
take either, in `when`. Unknown
names and numbers outside 1-127 are errors.

`when` is for what the keys cannot say: negation, `hw.exists`, `hw.installed`
and `hw.matched` chains. Rules with a `pci` or `modalias` trigger are
device rules, and they are the only ones udev mode looks at. Unknown keys,
duplicate names and a `when` that returns something other than a boolean are
errors.

The `hw` table offers:

| Field / function | Meaning |
|---|---|
| `hw.arch` | `x86_64`, `aarch64`, … |
| `hw.cpu.vendor`, `.family`, `.model` | from the x86 CPU modalias (`intel`, `amd`) |
| `hw.pci(spec, …)` | a PCI device matches a `pci` spec |
| `hw.modalias(glob, …)` | a device modalias matches |
| `hw.dmi(field)` | `/sys/class/dmi/id/<field>`, or nil |
| `hw.compatible(glob, …)` | a devicetree `compatible` entry matches (aarch64) |
| `hw.battery()` | a present system battery (`scope=Device` peripherals ignored) |
| `hw.chassis()` | the systemd chassis name, or nil |
| `hw.exists(path)`, `hw.read(path)` | on the target (`/sys` and `/proc` from the host); `exists` takes globs |
| `hw.installed(pkg, …)` | installed on the target, `provides` included |
| `hw.matched(name)` | result of an earlier rule; gives first-match chains |
| `hw.glob(value, glob, …)` | case-insensitive glob match, nil-safe |

Rules run in a sandbox with only Lua's `string` and `table` libraries: no `io`,
`os` or `require`. A file that fails to load is reported and skipped (and the
exit status is 1), so one broken local rule cannot stop GPU drivers from
being installed.

## Files

`files` may only write below `/etc/systemd/system/`, `/etc/udev/rules.d/`,
`/etc/modprobe.d/`, `/etc/modules-load.d/`, `/etc/intel_lpmd/` and
`/etc/X11/xorg.conf.d/`. Paths with `..` or symlinked directories are refused.
Writes are atomic. The paths written are recorded in
`/var/lib/omarchy-hwdetect/files`. A file that already exists with different
content is updated only if it is listed there; otherwise it is left alone with
a warning, so local edits survive. On a booted system, `systemctl
daemon-reload` or `udevadm control --reload` plus a trigger runs after a
write.

Work runs in this order: files, then `pacman -S --needed`, then `systemctl
enable`. Drop-ins are in place before the package's first start, and units
exist before they are enabled.

## Detection

Only sysfs is read (`/sys/bus/*/devices/*/modalias`, `/sys/class/dmi/id`,
`/sys/class/power_supply`), never `lspci`, so runtime-suspended devices stay
asleep. Installed packages come straight from `/var/lib/pacman/local`, and
enabled units from `/etc/systemd/system/*.*/`. A machine that is already set
up costs no process spawns.

## udev

`90-omarchy-hwdetect.rules` runs `omarchy-hwdetect --udev` for added devices.
That mode only matches `$MODALIAS` against device rules and checks the pacman
database. When something is missing, it sets `OMARCHY_HWDETECT_PENDING=1` and
the device pulls in `omarchy-hwdetect.service`, which does the work outside
udev's worker timeout. `touch /etc/omarchy/hwdetect/disabled` turns this off.

## Chroot and services

With `--root DIR`, it uses `pacman --sysroot DIR` and `systemctl --root=DIR
enable`. Inside a chroot, or on any system where PID 1 does not share its
root, units are enabled but not started. On a booted system they are also
started.

## Not ported

The N1x, GB10 and Apple platform setup scripts stay as they are.

## Tests

`make check` runs the unit tests, then fixture tests against a fake sysfs and
pacman database with stub `pacman`/`systemctl`. The C implementation this
replaced is tagged `c-reference`.

## Development

```
bin/build     # cargo build --release
bin/test      # everything CI runs: fmt, clippy, unit tests, fixture tests
bin/release   # test, bump Cargo.toml, tag v*, push, create the GitHub release
```

`tests/run.sh` runs the binary against fake sysfs trees and a fake target root,
with stub `pacman` and `systemctl`, so it needs no root and touches nothing.

The package recipe lives in
[omarchy-pkgs](https://github.com/omacom/omarchy-pkgs), whose sync-upstream
job picks up each GitHub release and updates the version and checksum.

## License

MIT, see [LICENSE](LICENSE).
