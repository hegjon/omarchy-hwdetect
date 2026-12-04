-- Vendor and model specific packages.
-- Ported from install/hardware/{asus-rog,surface,fix-bcm43xx,framework16}.sh.

rule "asus-rog" {
  description = "ASUS ROG",
  when = function(hw)
    return hw.dmi("sys_vendor") == "ASUSTeK COMPUTER INC." and hw.glob(hw.dmi("product_family"), "*ROG*")
  end,
  packages = { "asusctl" },
}

-- omarchy-hw-match looks for "Surface" in product_name or product_family.
rule "surface" {
  description = "Microsoft Surface, Marvell Wi-Fi firmware",
  arch = "x86_64",
  when = function(hw)
    return hw.dmi("sys_vendor") == "Microsoft Corporation"
      and (hw.glob(hw.dmi("product_name"), "*Surface*") or hw.glob(hw.dmi("product_family"), "*Surface*"))
  end,
  packages = { "linux-firmware-marvell" },
}

rule "broadcom-wl" {
  description = "Broadcom BCM4360 / BCM4331 Wi-Fi",
  pci = { "14e4:43a0", "14e4:4331" },
  packages = { "broadcom-wl-dkms" },
}

-- Lets qmk_hid and the Framework keyboard configurator reach the input modules.
rule "framework16-qmk" {
  description = "Framework Laptop 16 input modules",
  when = function(hw)
    return hw.glob(hw.dmi("sys_vendor"), "Framework*")
      and (hw.glob(hw.dmi("product_name"), "*Laptop 16*") or hw.glob(hw.dmi("product_family"), "*Laptop 16*"))
  end,
  packages = { "qmk-hid" },
  files = {
    { path = "/etc/udev/rules.d/50-framework16-qmk-hid.rules", source = "default/udev/framework16-qmk-hid.rules" },
  },
}
