-- Intel CPU power management and audio.
-- Ported from install/hardware/intel/{thermald,lpmd,sof-firmware}.sh.

-- ThinkPads with DYTC lap mode manage thermals in firmware.
rule "thermald" {
  description = "Intel laptop, Sandy Bridge or newer",
  when = function(hw)
    return hw.cpu.vendor == "intel" and (hw.cpu.model or 0) >= 42
      and hw.battery()
      and not hw.exists("/sys/devices/platform/thinkpad_acpi/dytc_lapmode")
  end,
  packages = { "thermald" },
  services = { "thermald.service" },
}

local lpmd_models = {}
for _, m in ipairs { 151, 154, 170, 172, 181, 183, 186, 189, 191, 197, 204, 213 } do
  lpmd_models[m] = true
end

rule "intel-lpmd" {
  description = "Intel laptop with Low Power Mode Daemon support",
  when = function(hw)
    return hw.cpu.vendor == "intel" and lpmd_models[hw.cpu.model] == true and hw.battery()
  end,
  packages = { "intel-lpmd" },
  services = { "intel_lpmd.service" },
}

-- Meteor Lake gets Omarchy's tuned config (shipped by omarchy-settings).
rule "intel-lpmd-mtl" {
  description = "Meteor Lake, Omarchy lpmd config",
  when = function(hw) return hw.matched("intel-lpmd") and hw.cpu.model == 170 end,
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
