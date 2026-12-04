-- Intel CPU power management and audio.
-- Ported from install/hardware/intel/{thermald,lpmd,sof-firmware}.sh.

-- ThinkPads with DYTC lap mode manage thermals in firmware.
rule "thermald" {
  description = "Intel laptop, Sandy Bridge or newer",
  cpu = "intel",
  cpu_model = "42-255",
  battery = true,
  when = function(hw) return not hw.exists("/sys/devices/platform/thinkpad_acpi/dytc_lapmode") end,
  packages = { "thermald" },
  services = { "thermald.service" },
}

rule "intel-lpmd" {
  description = "Intel laptop with Low Power Mode Daemon support",
  cpu = "intel",
  cpu_model = { 151, 154, 170, 172, 181, 183, 186, 189, 191, 197, 204, 213 },
  battery = true,
  packages = { "intel-lpmd" },
  services = { "intel_lpmd.service" },
}

-- Meteor Lake gets Omarchy's tuned config (shipped by omarchy-settings).
rule "intel-lpmd-mtl" {
  description = "Meteor Lake, Omarchy lpmd config",
  cpu = "intel",
  cpu_model = 170,
  when = function(hw) return hw.matched("intel-lpmd") end,
  files = {
    {
      path = "/etc/systemd/system/intel_lpmd.service.d/10-omarchy-mtl.conf",
      content = [[
[Service]
ExecStart=
ExecStart=/usr/bin/intel_lpmd --systemd --dbus-enable -c /etc/intel_lpmd/omarchy-mtl.xml
]],
    },
  },
}

-- Multimedia audio (0401) and HD audio (0403) controllers.
rule "intel-sof" {
  description = "Intel audio DSP firmware",
  pci = { "8086:*/0401", "8086:*/0403" },
  packages = { "sof-firmware" },
}
