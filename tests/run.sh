#!/bin/bash
# Fixture tests: fake sysfs, fake target root, stub pacman and systemctl.
set -euo pipefail

cd "$(dirname "$0")/.."
BIN=${BIN:-$PWD/target/release/omarchy-hwdetect}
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
expect intel "$out" "would create: /etc/systemd/system/intel_lpmd.service.d/10-omarchy-mtl.conf"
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

# Laptop chassis without a battery still gets them
dmi chassis_type 10
out=$(hw --dry-run)
expect no-battery "$out" "thermald intel-lpmd"

# A VM with a (passed-through) battery does not
rm -f "$SYS/class/dmi/id/chassis_type"
battery BAT0 Battery 1
dmi sys_vendor "innotek GmbH"
out=$(hw --dry-run)
reject vm-battery "$out" thermald
reject vm-battery "$out" intel-lpmd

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
for c in pacman systemctl udevadm sudo pkexec; do
  printf '#!/bin/sh\necho "%s $*" >>"%s/calls"\ncase %s in sudo|pkexec) exec "$@";; esac\nexit 0\n' "$c" "$WORK" "$c" >"$STUBS/$c"
  chmod +x "$STUBS/$c"
done
PATH=$STUBS:$PATH hw >/dev/null
calls=$(cat "$WORK/calls")
expect real "$calls" "pacman --sysroot $ROOT -S --noconfirm --needed -- intel-media-driver"
expect real "$calls" "systemctl --root=$ROOT enable -- thermald.service intel_lpmd.service"
reject real "$calls" "daemon-reload" # not on a --root target
dropin=$ROOT/etc/systemd/system/intel_lpmd.service.d/10-omarchy-mtl.conf
expect real "$(cat "$dropin" 2>&1)" "omarchy-mtl.xml"
expect real "$(stat -c %a "$dropin" 2>&1)" 644
expect real "$(cat "$ROOT/var/lib/omarchy-hwdetect/files" 2>&1)" /etc/systemd/system/intel_lpmd.service.d/10-omarchy-mtl.conf
rm -f "$WORK/calls"
PATH=$STUBS:$PATH hw --dry-run >/dev/null
[[ ! -e $WORK/calls ]] && ok || bad "dry-run ran: $(cat "$WORK/calls")"

# Our own file drifted: update it, -v shows the diff
echo stale >"$dropin"
out=$(hw -nv)
expect owned-update "$out" "would update: /etc/systemd/system/intel_lpmd.service.d/10-omarchy-mtl.conf"
expect owned-update "$out" "  -stale"
# A file we did not write is left alone
rm "$ROOT/var/lib/omarchy-hwdetect/files"
out=$(hw -n)
expect foreign "$out" "leaving /etc/systemd/system/intel_lpmd.service.d/10-omarchy-mtl.conf alone"
reject foreign "$out" "would update"
# A symlink must not redirect a write out of the root
rm -rf "$ROOT/etc/systemd/system/intel_lpmd.service.d"
ln -s /tmp "$ROOT/etc/systemd/system/intel_lpmd.service.d"
if out=$(hw -n); then bad "symlinked dir accepted"; else expect symlink "$out" symlink; fi
rm "$ROOT/etc/systemd/system/intel_lpmd.service.d"

# --- Framework 16: package plus a udev rule copied from $OMARCHY_PATH
new_sys fw16; new_root fw16
dmi sys_vendor "Framework"
dmi product_name "Laptop 16 (AMD Ryzen 7040 Series)"
mkdir -p "$ROOT/usr/share/omarchy/default/udev"
echo 'SUBSYSTEM=="hidraw", TAG+="uaccess"' >"$ROOT/usr/share/omarchy/default/udev/framework16-qmk-hid.rules"
out=$(OMARCHY_PATH=/usr/share/omarchy hw -n)
expect fw16 "$out" "would create: /etc/udev/rules.d/50-framework16-qmk-hid.rules"
expect fw16 "$out" "would install: qmk-hid"

# --- Chassis: systemd names from machine-info, VM, DMI, ACPI, devicetree; raw types
mkdir -p "$WORK/chassis.d"
cat >"$WORK/chassis.d/50-chassis.hw.lua" <<'EOF'
for _, n in ipairs({ "desktop", "laptop", "convertible", "server", "tablet",
                     "handset", "watch", "embedded", "vm", "container" }) do
  rule("is-" .. n) { chassis = n, packages = { "is-" .. n } }
end
rule "type-hex" { chassis = 0x0A, packages = { "type-hex" } }
rule "type-dec" { chassis = { 9, 31 }, packages = { "type-dec" } }
rule "portable" { chassis = { "laptop", "convertible", "tablet" }, packages = { "portable" } }
rule "lua" { when = function(hw) return hw.chassis() == "laptop" end, packages = { "lua-laptop" } }
EOF
ch() { "$BIN" --rules "$WORK/chassis.d" --sysfs "$SYS" --root "$ROOT" -n 2>&1; }
chassis_is() { # name, expected chassis package, output
  expect "$1" "$3" "$2"
  local n
  for n in desktop laptop convertible server tablet handset watch embedded vm container; do
    [[ is-$n == "$2" ]] || reject "$1" "$3" "is-$n"
  done
}
new_sys ch-laptop; new_root ch-laptop
dmi chassis_type 10
out=$(ch)
chassis_is ch-laptop is-laptop "$out"
expect ch-hex "$out" type-hex
reject ch-dec "$out" type-dec
expect ch-list "$out" portable
expect ch-lua "$out" lua-laptop
new_sys ch-detachable; new_root ch-detachable
dmi chassis_type 32
out=$(ch)
chassis_is ch-detachable is-convertible "$out"
expect ch-detachable "$out" portable
reject ch-detachable "$out" type-
# Desktop boards that claim "Main Server Chassis"; machine-info overrides it
new_sys ch-server; new_root ch-server
dmi chassis_type 17
chassis_is ch-server is-server "$(ch)"
mkdir -p "$ROOT/etc"
printf 'PRETTY_HOSTNAME=x\nCHASSIS="desktop"\n' >"$ROOT/etc/machine-info"
chassis_is ch-machine-info is-desktop "$(ch)"
# VMs: by DMI vendor or the CPUID hypervisor bit, before the DMI type
new_sys ch-qemu; new_root ch-qemu
dmi sys_vendor QEMU
dmi chassis_type 1
chassis_is ch-qemu is-vm "$(ch)"
new_sys ch-cpuid; new_root ch-cpuid
dmi chassis_type 9
printf 'cpu:type:x86,ven0000fam0006mod00AA:feature:,0000,009F\n' >"$SYS/devices/system/cpu/modalias"
out=$(ch)
chassis_is ch-cpuid is-vm "$out"
expect ch-cpuid-type "$out" type-dec
# No DMI: ACPI PM profile, then devicetree
new_sys ch-acpi; new_root ch-acpi
mkdir -p "$SYS/firmware/acpi"
echo 8 >"$SYS/firmware/acpi/pm_profile"
chassis_is ch-acpi is-tablet "$(ch)"
new_sys ch-dt; new_root ch-dt
mkdir -p "$SYS/firmware/devicetree/base"
printf 'handset\0' >"$SYS/firmware/devicetree/base/chassis-type"
chassis_is ch-dt is-handset "$(ch)"
# hwdb ID_CHASSIS in the udev db beats DMI (Pixelbook: type 3, convertible)
new_sys ch-hwdb; new_root ch-hwdb
dmi chassis_type 3
mkdir -p "$SYS/../run/udev/data"
printf 'I:1\nE:ID_VENDOR=Google\nE:ID_CHASSIS=convertible\n' >"$SYS/../run/udev/data/+dmi:id"
out=$(ch)
chassis_is ch-hwdb is-convertible "$out"
reject ch-hwdb-type "$out" type-
new_sys ch-none; new_root ch-none
out=$(ch)
reject ch-none "$out" "is-"
reject ch-none "$out" portable

# --- Rule loading: /etc overrides and masks /usr/lib, bad rules are rejected
mkdir -p "$WORK/etc.d" "$WORK/usr.d"
cp "$RULES"/*.hw.lua "$WORK/usr.d/"
ln -s /dev/null "$WORK/etc.d/20-intel.hw.lua"
echo '-- not a rule file' >"$WORK/etc.d/20-intel.rules"
new_sys mask; new_root mask
cpu 0 6 170
battery BAT0 Battery 1
mixed() { "$BIN" --rules "$WORK/etc.d" --rules "$WORK/usr.d" --sysfs "$SYS" --root "$ROOT" "$@" 2>&1; }
out=$(mixed --dry-run)
reject mask "$out" thermald
out=$(mixed --cat)
expect cat "$out" "# $WORK/etc.d/20-intel.hw.lua (masked)"
expect cat "$out" "# overrides $WORK/usr.d/20-intel.hw.lua"
expect cat "$out" 'rule "nvidia-gsp"'
rm "$WORK/etc.d/20-intel.hw.lua"
printf 'rule "thermald" { packages = { "my-thermald" } }\n' >"$WORK/etc.d/20-intel.hw.lua"
out=$(mixed --dry-run)
expect override "$out" "would install: my-thermald"
reject override "$out" intel-lpmd
rm "$WORK/etc.d/20-intel.hw.lua"

pci 14e4 43a0 028000
badrule() { # name, lua: a broken file must fail the run but not block other rules
  printf '%s\n' "$2" >"$WORK/etc.d/99-bad.hw.lua"
  if out=$(mixed -n); then bad "$1 accepted"; else
    expect "$1" "$out" "99-bad.hw.lua"
    expect "$1-others-run" "$out" broadcom-wl-dkms
  fi
}
badrule unknown-key 'rule "x" { bogus = 1, packages = { "a" } }'
badrule forward-ref 'rule "x" { when = function(hw) return hw.matched("later") end, packages = { "a" } }
rule "later" { pci = { "1:*" }, packages = { "b" } }'
badrule syntax 'rule "x" {'
badrule sandbox 'io.open("/etc/passwd")'
badrule duplicate 'rule "broadcom-wl" { packages = { "a" } }'
badrule model-no-cpu 'rule "x" { cpu_model = 170, packages = { "a" } }'
badrule bad-model 'rule "x" { cpu = "intel", cpu_model = "9-1", packages = { "a" } }'
badrule bad-battery 'rule "x" { battery = "yes", packages = { "a" } }'
badrule bad-chassis 'rule "x" { chassis = "notebook", packages = { "a" } }'
badrule chassis-range 'rule "x" { chassis = 0x80, packages = { "a" } }'
badrule chassis-float 'rule "x" { chassis = 9.5, packages = { "a" } }'
badrule not-boolean 'rule "x" { when = function(hw) return 1 end, packages = { "a" } }'
badrule outside-etc 'rule "x" { files = { { path = "/usr/bin/evil", content = "" } } }'
badrule dotdot 'rule "x" { files = { { path = "/etc/udev/rules.d/../../shadow", content = "" } } }'
rm "$WORK/etc.d/99-bad.hw.lua"

out=$("$BIN" --rules "$RULES" --list-packages)
expect list "$out" nvidia-580xx-dkms
[[ $(sort -u <<<"$out" | wc -l) == $(wc -l <<<"$out") ]] && ok || bad "list has duplicates"

echo "$pass passed, $fail failed"
((fail == 0))
