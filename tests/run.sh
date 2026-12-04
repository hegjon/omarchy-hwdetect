#!/bin/bash
# Fixture tests: fake sysfs, fake target root, stub pacman and systemctl.
set -euo pipefail

cd "$(dirname "$0")/.."
BIN=$PWD/omarchy-hwdetect
RULES=$PWD/rules.d
WORK=$(mktemp -d)
trap 'rm -rf "$WORK"' EXIT

pass=0
fail=0

ok() { pass=$((pass + 1)); }
bad() { fail=$((fail + 1)); echo "FAIL: $*" >&2; }

expect() { # name, haystack, needle
  if grep -qF -- "$3" <<<"$2"; then ok; else bad "$1: expected '$3' in:"; echo "$2" | sed 's/^/    /' >&2; fi
}
reject() {
  if grep -qF -- "$3" <<<"$2"; then bad "$1: unexpected '$3' in:"; echo "$2" | sed 's/^/    /' >&2; else ok; fi
}

# new_sys NAME: empty fake sysfs
new_sys() {
  SYS=$WORK/$1/sys
  mkdir -p "$SYS/bus/pci/devices" "$SYS/class/dmi/id" "$SYS/class/power_supply" "$SYS/devices/system/cpu"
}
pci() { # vendor device class(6 hex)
  local d=$SYS/bus/pci/devices/0000:$1:$2
  mkdir -p "$d"
  printf 'pci:v0000%sd0000%ssv00000000sd00000000bc%ssc%si%s\n' "${1^^}" "${2^^}" "${3:0:2}" "${3:2:2}" "${3:4:2}" >"$d/modalias"
}
cpu() { printf 'cpu:type:x86,ven%04Xfam%04Xmod%04X:feature:,0000\n' "$1" "$2" "$3" >"$SYS/devices/system/cpu/modalias"; }
dmi() { printf '%s\n' "$2" >"$SYS/class/dmi/id/$1"; }
battery() { # name type present [scope]
  local d=$SYS/class/power_supply/$1
  mkdir -p "$d"
  echo "$2" >"$d/type"
  echo "$3" >"$d/present"
  [[ -z ${4:-} ]] || echo "$4" >"$d/scope"
}
# new_root NAME pkg...: fake target root with the given packages installed
new_root() {
  ROOT=$WORK/$1/root
  mkdir -p "$ROOT/var/lib/pacman/local"
  shift
  for p in "$@"; do
    mkdir -p "$ROOT/var/lib/pacman/local/$p-1.0-1"
    printf '%%NAME%%\n%s\n' "$p" >"$ROOT/var/lib/pacman/local/$p-1.0-1/desc"
  done
}
hw() { "$BIN" --rules "$RULES" --sysfs "$SYS" --root "$ROOT" "$@" 2>&1; }

# --- Intel laptop: Xe graphics, SOF audio, Meteor Lake, battery
new_sys intel; new_root intel linux-omarchy
pci 8086 7d55 030000
pci 8086 7e28 040100
cpu 0 6 170
battery BAT0 Battery 1
out=$(hw --dry-run)
expect intel "$out" "would install: intel-media-driver libvpl vpl-gpu-rt vulkan-intel thermald intel-lpmd sof-firmware"
expect intel "$out" "would enable: thermald.service intel_lpmd.service"
reject intel "$out" libva-intel-driver

# ThinkPad with DYTC: no thermald
mkdir -p "$SYS/devices/platform/thinkpad_acpi/dytc_lapmode"
out=$(hw --dry-run)
reject thinkpad "$out" thermald

# Desktop (no battery, peripheral battery only): no power daemons
rm -rf "$SYS/class/power_supply/BAT0" "$SYS/devices/platform"
battery hidpp_battery_3 Battery 1 Device
out=$(hw --dry-run)
reject desktop "$out" thermald
reject desktop "$out" intel-lpmd

# --- Intel GMA: legacy driver only
new_sys gma; new_root gma
pci 8086 2a42 030000
out=$(hw --dry-run)
expect gma "$out" libva-intel-driver
reject gma "$out" intel-media-driver

# --- NVIDIA Turing+ with AMD CPU
new_sys gsp; new_root gsp linux-omarchy
pci 10de 2684 030000
pci 1002 164e 038000
cpu 2 25 97
out=$(hw --dry-run)
expect gsp "$out" "linux-omarchy-nvidia-open nvidia-utils libva-nvidia-driver nvidia-container-toolkit vulkan-radeon"
reject gsp "$out" 580xx

# --- NVIDIA Pascal: prebuilt only when linux-omarchy is the sole kernel
new_sys pascal; new_root pascal linux-omarchy
pci 10de 1b80 030000
out=$(hw --dry-run)
expect pascal-prebuilt "$out" "linux-omarchy-nvidia-580xx nvidia-580xx-utils"
reject pascal-prebuilt "$out" dkms
new_root pascal linux-omarchy linux-lts
out=$(hw --dry-run)
expect pascal-dkms "$out" "nvidia-580xx-dkms nvidia-580xx-utils"
new_root pascal linux-omarchy linux-omarchy-nvidia-580xx
out=$(hw --dry-run)
expect pascal-kept "$out" "match nvidia-580xx-kept"
reject pascal-kept "$out" dkms

# --- Surface (product_family only), ROG, Broadcom
new_sys vendors; new_root vendors
dmi sys_vendor "Microsoft Corporation"
dmi product_name "Laptop 7"
dmi product_family "Surface"
pci 14e4 43a0 028000
out=$(hw --dry-run)
expect surface "$out" "linux-firmware-marvell broadcom-wl-dkms"
dmi sys_vendor "ASUSTeK COMPUTER INC."
dmi product_family "ROG Zephyrus G14"
out=$(hw --dry-run)
expect rog "$out" asusctl
reject rog "$out" marvell

# --- Already installed and enabled: nothing to do
new_sys done; new_root done thermald
pci 8086 a7a0 030000
cpu 0 6 186
battery BAT0 Battery 1
new_root done thermald intel-lpmd intel-media-driver libvpl vpl-gpu-rt vulkan-intel
mkdir -p "$ROOT/etc/systemd/system/multi-user.target.wants"
touch "$ROOT/etc/systemd/system/multi-user.target.wants/"{thermald,intel_lpmd}.service
out=$(hw --dry-run)
expect done "$out" "nothing to do"

# Provides satisfy a package (e.g. a -git build)
new_root done thermald intel-lpmd libvpl vpl-gpu-rt vulkan-intel intel-media-driver-git
printf '%%NAME%%\nintel-media-driver-git\n\n%%PROVIDES%%\nintel-media-driver=26.1\n' \
  >"$ROOT/var/lib/pacman/local/intel-media-driver-git-1.0-1/desc"
mkdir -p "$ROOT/etc/systemd/system/multi-user.target.wants"
touch "$ROOT/etc/systemd/system/multi-user.target.wants/"{thermald,intel_lpmd}.service
out=$(hw --dry-run)
expect provides "$out" "nothing to do"

# --- udev mode: only the event's device counts
new_sys udev; new_root udev
pci 8086 7d55 030000
cpu 0 6 170
battery BAT0 Battery 1
out=$(MODALIAS=usb:v046DpC52Bd1211dc00dsc00dp00ic03isc01ip02in02 hw --udev)
[[ -z $out ]] && ok || bad "udev unrelated device printed: $out"
out=$(MODALIAS=pci:v000014E4d000043A0sv00000000sd00000000bc02sc80i00 hw --udev)
expect udev "$out" OMARCHY_HWDETECT_PENDING=1
new_root udev broadcom-wl-dkms
out=$(MODALIAS=pci:v000014E4d000043A0sv00000000sd00000000bc02sc80i00 hw --udev)
[[ -z $out ]] && ok || bad "udev installed device printed: $out"

# --- Real run against the root: stub pacman and systemctl record their argv
new_sys real; new_root real
pci 8086 7d55 030000
cpu 0 6 170
battery BAT0 Battery 1
STUBS=$WORK/stubs; mkdir -p "$STUBS"
for c in pacman systemctl sudo; do
  printf '#!/bin/sh\necho "%s $*" >>"%s/calls"\n[ %s = sudo ] && exec "$@"\nexit 0\n' "$c" "$WORK" "$c" >"$STUBS/$c"
  chmod +x "$STUBS/$c"
done
PATH=$STUBS:$PATH hw >/dev/null
calls=$(cat "$WORK/calls")
expect real "$calls" "pacman --sysroot $ROOT -S --noconfirm --needed -- intel-media-driver"
expect real "$calls" "systemctl --root=$ROOT enable -- thermald.service intel_lpmd.service"
rm -f "$WORK/calls"
PATH=$STUBS:$PATH hw --dry-run >/dev/null
[[ ! -e $WORK/calls ]] && ok || bad "dry-run ran: $(cat "$WORK/calls")"

# --- Rule loading: /etc masks /usr/share, bad rules are rejected
mkdir -p "$WORK/etc.d" "$WORK/usr.d"
cp "$RULES"/*.rules "$WORK/usr.d/"
ln -s /dev/null "$WORK/etc.d/20-intel.rules"
new_sys mask; new_root mask
cpu 0 6 170
battery BAT0 Battery 1
out=$("$BIN" --rules "$WORK/etc.d" --rules "$WORK/usr.d" --sysfs "$SYS" --root "$ROOT" --dry-run 2>&1)
reject mask "$out" thermald
printf '[x]\nbogus = 1\npackages = a\n' >"$WORK/etc.d/99-bad.rules"
if "$BIN" --rules "$WORK/etc.d" --sysfs "$SYS" --root "$ROOT" -n >/dev/null 2>&1; then bad "unknown key accepted"; else ok; fi
printf '[x]\n!rule = later\npackages = a\n[later]\npci = 1:*\npackages = b\n' >"$WORK/etc.d/99-bad.rules"
if "$BIN" --rules "$WORK/etc.d" --sysfs "$SYS" --root "$ROOT" -n >/dev/null 2>&1; then bad "forward rule ref accepted"; else ok; fi

out=$("$BIN" --rules "$RULES" --list-packages)
expect list "$out" nvidia-580xx-dkms
[[ $(sort -u <<<"$out" | wc -l) == $(wc -l <<<"$out") ]] && ok || bad "list has duplicates"

echo "$pass passed, $fail failed"
((fail == 0))
