-- Vendor and model specific packages.
-- Ported from install/hardware/{asus-rog,surface,fix-bcm43xx,framework16}.sh.

rule "asus-rog" {
  description = "ASUS ROG",
  vendor = "ASUSTeK COMPUTER INC.",
  product = "*ROG*",
  packages = { "asusctl" },
}

rule "surface" {
  description = "Microsoft Surface, Marvell Wi-Fi firmware",
  arch = "x86_64",
  vendor = "Microsoft Corporation",
  product = "*Surface*",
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
  vendor = "Framework*",
  product = "*Laptop 16*",
  packages = { "qmk-hid" },
  files = {
    { path = "/etc/udev/rules.d/50-framework16-qmk-hid.rules", source = "default/udev/framework16-qmk-hid.rules" },
  },
}
