-- GPU drivers, video acceleration and Vulkan.
-- Ported from install/hardware/{nvidia,vulkan}.sh and intel/video-acceleration.sh.
-- N1x and GB10 keep their own scripts, so the NVIDIA rules are x86_64 only.

rule "nvidia-gsp" {
  description = "NVIDIA Turing or newer (GSP firmware)",
  arch = "x86_64",
  pci = { "10de:1e00-ffff/03" },
  packages = { "linux-omarchy-nvidia-open", "nvidia-utils", "libva-nvidia-driver", "nvidia-container-toolkit" },
}

-- Pre-Turing GPUs need the 580xx branch. Keep whichever flavour is installed.
local nvidia_580xx = { "10de:0000-1dff/03" }

rule "nvidia-580xx-kept" {
  description = "NVIDIA pre-Turing, 580xx driver already installed",
  arch = "x86_64",
  pci = nvidia_580xx,
  when = function(hw)
    return hw.installed("nvidia-580xx-dkms", "linux-omarchy-nvidia-580xx",
      "linux-omarchy-eevdf-nvidia-580xx", "linux-omarchy-muqss-nvidia-580xx")
  end,
  packages = { "nvidia-580xx-utils", "nvidia-container-toolkit" },
}

-- Prebuilt modules only when linux-omarchy is the sole kernel.
rule "nvidia-580xx-prebuilt" {
  description = "NVIDIA pre-Turing on linux-omarchy",
  arch = "x86_64",
  pci = nvidia_580xx,
  when = function(hw)
    return not hw.matched("nvidia-580xx-kept")
      and hw.installed("linux-omarchy")
      and not hw.installed("linux", "linux-lts", "linux-zen", "linux-hardened",
        "linux-omarchy-eevdf", "linux-omarchy-muqss")
  end,
  packages = { "linux-omarchy-nvidia-580xx", "nvidia-580xx-utils", "nvidia-container-toolkit" },
}

rule "nvidia-580xx-dkms" {
  description = "NVIDIA pre-Turing, DKMS driver",
  arch = "x86_64",
  pci = nvidia_580xx,
  when = function(hw)
    return not hw.matched("nvidia-580xx-kept") and not hw.matched("nvidia-580xx-prebuilt")
  end,
  packages = { "nvidia-580xx-dkms", "nvidia-580xx-utils", "nvidia-container-toolkit" },
}

-- GMA 900-4500 (0x2xxx) and Pineview GMA 3150 (0xa0xx) predate intel-media-driver.
rule "intel-gma" {
  description = "Intel GMA graphics, legacy VA-API driver",
  pci = { "8086:2000-2fff/03", "8086:a000-a0ff/03" },
  packages = { "libva-intel-driver" },
}

rule "intel-media" {
  description = "Intel HD/UHD/Iris/Xe/Arc graphics, VA-API and oneVPL",
  pci = { "8086:*/03" },
  when = function(hw) return not hw.matched("intel-gma") end,
  packages = { "intel-media-driver", "libvpl", "vpl-gpu-rt" },
}

rule "vulkan-intel" {
  pci = { "8086:*/03" },
  packages = { "vulkan-intel" },
}

rule "vulkan-radeon" {
  pci = { "1002:*/03" },
  packages = { "vulkan-radeon" },
}

rule "vulkan-asahi" {
  pci = { "106b:*/03" },
  packages = { "vulkan-asahi" },
}

rule "vulkan-freedreno" {
  description = "Qualcomm Snapdragon (Adreno)",
  arch = "aarch64",
  when = function(hw) return hw.compatible("qcom,*") and not hw.compatible("apple,*") end,
  packages = { "vulkan-freedreno" },
}
