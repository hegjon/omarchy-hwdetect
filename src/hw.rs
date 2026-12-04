//! Hardware facts read straight from sysfs.
//!
//! Nothing here runs lspci or touches PCI config space: reading a modalias
//! does not wake a runtime-suspended dGPU.

use std::cell::OnceCell;
use std::fs;
use std::path::{Path, PathBuf};

use crate::paths::Paths;

/// Case-insensitive fnmatch(3) without FNM_PATHNAME: `*`, `?` and `[...]`.
pub fn glob_match(pattern: &str, text: &str) -> bool {
    let p: Vec<char> = pattern.chars().flat_map(char::to_lowercase).collect();
    let t: Vec<char> = text.chars().flat_map(char::to_lowercase).collect();
    let (mut pi, mut ti) = (0, 0);
    let mut star: Option<(usize, usize)> = None;
    while ti < t.len() {
        if pi < p.len() {
            match p[pi] {
                '*' => {
                    star = Some((pi, ti));
                    pi += 1;
                    continue;
                }
                '?' => {
                    pi += 1;
                    ti += 1;
                    continue;
                }
                '[' => {
                    if let Some((hit, next)) = class_match(&p, pi, t[ti])
                        && hit
                    {
                        pi = next;
                        ti += 1;
                        continue;
                    }
                }
                c if c == t[ti] => {
                    pi += 1;
                    ti += 1;
                    continue;
                }
                _ => {}
            }
        }
        match star {
            Some((sp, st)) => {
                pi = sp + 1;
                ti = st + 1;
                star = Some((sp, st + 1));
            }
            None => return false,
        }
    }
    p[pi..].iter().all(|&c| c == '*')
}

/// Match `c` against the bracket expression at `p[start]`. Returns whether it
/// matched and the index after `]`, or None when the bracket is unterminated
/// (then `[` is literal).
fn class_match(p: &[char], start: usize, c: char) -> Option<(bool, usize)> {
    let mut i = start + 1;
    let negate = matches!(p.get(i), Some('!') | Some('^'));
    if negate {
        i += 1;
    }
    let mut hit = false;
    let mut first = true;
    while i < p.len() && (first || p[i] != ']') {
        first = false;
        if i + 2 < p.len() && p[i + 1] == '-' && p[i + 2] != ']' {
            hit |= p[i] <= c && c <= p[i + 2];
            i += 3;
        } else {
            hit |= p[i] == c;
            i += 1;
        }
    }
    if i >= p.len() {
        return if p[start] == c {
            Some((true, start + 1))
        } else {
            None
        };
    }
    Some((hit != negate, i + 1))
}

fn has_magic(s: &str) -> bool {
    s.contains(['*', '?', '['])
}

/// Expand a glob over a filesystem path, one component at a time.
pub fn glob_paths(pattern: &Path) -> Vec<PathBuf> {
    let mut out = vec![PathBuf::from("/")];
    for comp in pattern.components().skip(1) {
        let comp = comp.as_os_str().to_string_lossy();
        let mut next = Vec::new();
        for base in &out {
            if has_magic(&comp) {
                let Ok(rd) = fs::read_dir(base) else { continue };
                let mut names: Vec<_> = rd
                    .flatten()
                    .map(|e| e.file_name().to_string_lossy().into_owned())
                    .filter(|n| !n.starts_with('.') && glob_match(&comp, n))
                    .collect();
                names.sort();
                next.extend(names.into_iter().map(|n| base.join(n)));
            } else {
                let p = base.join(&*comp);
                if p.symlink_metadata().is_ok() {
                    next.push(p);
                }
            }
        }
        out = next;
    }
    out
}

pub fn read_trimmed(path: &Path) -> Option<String> {
    let s = fs::read_to_string(path).ok()?;
    Some(
        s.trim_end_matches(['\n', '\r', ' ', '\t'])
            .trim_start()
            .to_string(),
    )
}

#[derive(Debug, Clone, Copy, PartialEq)]
pub struct PciId {
    pub vendor: u32,
    pub device: u32,
    pub class: u32, // 0xCCSSPP
}

fn take_hex<'a>(s: &'a str, tag: &str, max: usize) -> Option<(u32, &'a str)> {
    let s = s.strip_prefix(tag)?;
    let n = s
        .bytes()
        .take(max)
        .take_while(u8::is_ascii_hexdigit)
        .count();
    if n == 0 {
        return None;
    }
    Some((u32::from_str_radix(&s[..n], 16).ok()?, &s[n..]))
}

/// pci:vVVVVVVVVdDDDDDDDDsvSSSSSSSSsdSSSSSSSSbcCCscSSiPP
pub fn parse_pci_alias(alias: &str) -> Option<PciId> {
    let (vendor, s) = take_hex(alias, "pci:v", 8)?;
    let (device, s) = take_hex(s, "d", 8)?;
    let (_, s) = take_hex(s, "sv", 8)?;
    let (_, s) = take_hex(s, "sd", 8)?;
    let (bc, s) = take_hex(s, "bc", 2)?;
    let (sc, s) = take_hex(s, "sc", 2)?;
    let (pi, _) = take_hex(s, "i", 2)?;
    Some(PciId {
        vendor,
        device,
        class: bc << 16 | sc << 8 | pi,
    })
}

/// "vvvv:dddd", "vvvv:*" or "vvvv:lo-hi", each optionally followed by "/cc",
/// "/ccss" or "/ccsspp" to require a class prefix. Invalid specs are errors so
/// a typo in a rule does not silently never match.
pub fn pci_spec_matches(spec: &str, id: &PciId) -> Result<bool, String> {
    let bad = || format!("bad PCI spec '{spec}'");
    let hex = |s: &str| u32::from_str_radix(s.trim(), 16).map_err(|_| bad());
    let (ids, class) = match spec.split_once('/') {
        Some((a, c)) => (a, Some(c.trim())),
        None => (spec, None),
    };
    let (vendor, device) = ids.split_once(':').ok_or_else(bad)?;
    let vendor = hex(vendor)?;
    let (lo, hi) = match device.trim() {
        "*" => (0, u32::MAX),
        d => match d.split_once('-') {
            Some((lo, hi)) => (hex(lo)?, hex(hi)?),
            None => (hex(d)?, hex(d)?),
        },
    };
    if let Some(c) = class {
        if c.is_empty() || c.len() > 6 || c.len() % 2 != 0 {
            return Err(bad());
        }
        let want = hex(c)?;
        if id.class >> ((6 - c.len()) * 4) != want {
            return Ok(false);
        }
    }
    Ok(id.vendor == vendor && (lo..=hi).contains(&id.device))
}

#[derive(Debug, Default, Clone)]
pub struct Cpu {
    pub vendor: Option<&'static str>,
    pub family: Option<u32>,
    pub model: Option<u32>,
}

/// x86 CPU modalias: cpu:type:x86,venVVVVfamFFFFmodMMMM:feature:...
pub fn parse_cpu_modalias(s: &str) -> Cpu {
    let parse = || -> Option<(u32, u32, u32)> {
        let (ven, s) = take_hex(s, "cpu:type:x86,ven", 4)?;
        let (fam, s) = take_hex(s, "fam", 4)?;
        let (model, _) = take_hex(s, "mod", 4)?;
        Some((ven, fam, model))
    };
    // X86_VENDOR_* from arch/x86/include/asm/processor.h
    const NAMES: [&str; 10] = [
        "intel",
        "cyrix",
        "amd",
        "umc",
        "centaur",
        "transmeta",
        "nsc",
        "hygon",
        "zhaoxin",
        "vortex",
    ];
    match parse() {
        Some((v, f, m)) => Cpu {
            vendor: NAMES.get(v as usize).copied(),
            family: Some(f),
            model: Some(m),
        },
        None => Cpu::default(),
    }
}

/// Lazily gathered facts about the machine (or the fake sysfs in tests).
pub struct Hardware {
    paths: Paths,
    /// --udev: the event's MODALIAS. Device fields of rules look only at it.
    pub event: Option<String>,
    devices: OnceCell<Vec<String>>,
    pci: OnceCell<Vec<PciId>>,
    cpu: OnceCell<Cpu>,
    battery: OnceCell<bool>,
    compatible: OnceCell<Vec<String>>,
}

impl Hardware {
    pub fn new(paths: Paths, event: Option<String>) -> Self {
        Hardware {
            paths,
            event,
            devices: OnceCell::new(),
            pci: OnceCell::new(),
            cpu: OnceCell::new(),
            battery: OnceCell::new(),
            compatible: OnceCell::new(),
        }
    }

    pub fn sys(&self, p: &str) -> PathBuf {
        self.paths.sys(p)
    }

    /// Every modalias on every bus, plus the DMI and CPU ones.
    pub fn devices(&self) -> &[String] {
        self.devices.get_or_init(|| {
            let mut v: Vec<String> = glob_paths(&self.sys("/sys/bus/*/devices/*/modalias"))
                .iter()
                .filter_map(|p| read_trimmed(p))
                .filter(|s| !s.is_empty())
                .collect();
            for extra in [
                "/sys/class/dmi/id/modalias",
                "/sys/devices/system/cpu/modalias",
            ] {
                if let Some(s) = read_trimmed(&self.sys(extra)).filter(|s| !s.is_empty()) {
                    v.push(s);
                }
            }
            v
        })
    }

    pub fn pci_devices(&self) -> &[PciId] {
        self.pci.get_or_init(|| {
            self.devices()
                .iter()
                .filter_map(|a| parse_pci_alias(a))
                .collect()
        })
    }

    pub fn cpu(&self) -> &Cpu {
        self.cpu.get_or_init(|| {
            read_trimmed(&self.sys("/sys/devices/system/cpu/modalias"))
                .map(|s| parse_cpu_modalias(&s))
                .unwrap_or_default()
        })
    }

    pub fn dmi(&self, field: &str) -> Option<String> {
        if field.is_empty() || field.contains('/') || field.starts_with('.') {
            return None;
        }
        read_trimmed(&self.sys(&format!("/sys/class/dmi/id/{field}")))
    }

    /// A system battery: present, and not a peripheral (scope=Device).
    pub fn battery(&self) -> bool {
        *self.battery.get_or_init(|| {
            let Ok(rd) = fs::read_dir(self.sys("/sys/class/power_supply")) else {
                return false;
            };
            rd.flatten().any(|e| {
                let p = e.path();
                let get = |f: &str| read_trimmed(&p.join(f));
                get("type").as_deref() == Some("Battery")
                    && get("present").as_deref() == Some("1")
                    && get("scope").as_deref() != Some("Device")
            })
        })
    }

    pub fn compatible(&self) -> &[String] {
        self.compatible.get_or_init(|| {
            fs::read(self.sys("/sys/firmware/devicetree/base/compatible"))
                .map(|b| {
                    b.split(|&c| c == 0)
                        .filter(|s| !s.is_empty())
                        .map(|s| String::from_utf8_lossy(s).into_owned())
                        .collect()
                })
                .unwrap_or_default()
        })
    }

    pub fn arch(&self) -> &'static str {
        std::env::consts::ARCH
    }

    /// Path under the target: /sys goes to --sysfs, /proc and /dev stay on the
    /// host, everything else is under --root.
    pub fn target_path(&self, p: &str) -> PathBuf {
        if p == "/sys" || p.starts_with("/sys/") {
            self.sys(p)
        } else if ["/proc", "/dev"]
            .iter()
            .any(|d| p == *d || p.starts_with(&format!("{d}/")))
        {
            PathBuf::from(p)
        } else {
            self.paths.root(p)
        }
    }

    pub fn exists(&self, pattern: &str) -> bool {
        let p = self.target_path(pattern);
        if has_magic(pattern) {
            !glob_paths(&p).is_empty()
        } else {
            p.symlink_metadata().is_ok()
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn globbing() {
        assert!(glob_match("*ROG*", "ROG Zephyrus G14"));
        assert!(glob_match("*rog*", "ROG Zephyrus"));
        assert!(glob_match("qcom,*", "qcom,x1e80100"));
        assert!(!glob_match("apple,*", "qcom,x1e80100"));
        assert!(glob_match(
            "pci:v000010DEd*",
            "pci:v000010DEd00002684sv0bc03"
        ));
        assert!(glob_match("a?c", "abc"));
        assert!(glob_match("[a-c]x", "Bx"));
        assert!(!glob_match("[!a-c]x", "bx"));
        assert!(glob_match("", ""));
        assert!(!glob_match("", "a"));
        assert!(glob_match("*", ""));
        assert!(glob_match("[x", "[x"));
    }

    #[test]
    fn pci() {
        let id = parse_pci_alias("pci:v000010DEd00001B80sv00001043sd000085AAbc03sc00i00").unwrap();
        assert_eq!(
            id,
            PciId {
                vendor: 0x10de,
                device: 0x1b80,
                class: 0x030000
            }
        );
        assert!(pci_spec_matches("10de:0000-1dff/03", &id).unwrap());
        assert!(!pci_spec_matches("10de:1e00-ffff/03", &id).unwrap());
        assert!(pci_spec_matches("10de:*", &id).unwrap());
        assert!(pci_spec_matches("10de:1b80/030000", &id).unwrap());
        assert!(!pci_spec_matches("10de:*/0401", &id).unwrap());
        assert!(pci_spec_matches("10de", &id).is_err());
        assert!(pci_spec_matches("10de:*/3", &id).is_err());
        assert!(parse_pci_alias("usb:v046Dp1234").is_none());
    }

    #[test]
    fn cpu() {
        let c = parse_cpu_modalias("cpu:type:x86,ven0000fam0006mod00AA:feature:,0000");
        assert_eq!(
            (c.vendor, c.family, c.model),
            (Some("intel"), Some(6), Some(170))
        );
        assert!(
            parse_cpu_modalias("cpu:type:aarch64:feature:,0000")
                .vendor
                .is_none()
        );
    }
}
