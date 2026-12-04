//! Where things live: the target root, sysfs, and the rule search path.

use std::path::{Path, PathBuf};

/// Rule directories, highest priority first (like systemd's .d directories):
/// the admin's /etc beats runtime /run beats Omarchy's /usr/lib.
pub const RULE_DIRS: [&str; 3] = [
    "/etc/omarchy/hwdetect.d",
    "/run/omarchy/hwdetect.d",
    "/usr/lib/omarchy/hwdetect.d",
];

pub const RULE_SUFFIX: &str = ".hw.lua";

/// Files written by rules are recorded here, so the tool only ever updates
/// files it created itself.
pub const STATE_FILE: &str = "/var/lib/omarchy-hwdetect/files";

#[derive(Debug, Clone)]
pub struct Paths {
    /// Target root without a trailing slash; empty for "/".
    prefix: String,
    sysfs: PathBuf,
}

impl Paths {
    pub fn new(root: &str, sysfs: &str) -> Result<Self, String> {
        if !root.starts_with('/') {
            return Err("--root must be an absolute path".into());
        }
        let prefix = root.trim_end_matches('/').to_string();
        Ok(Paths {
            prefix,
            sysfs: PathBuf::from(sysfs),
        })
    }

    /// True when operating on another root (installer chroot, image).
    pub fn is_alternate_root(&self) -> bool {
        !self.prefix.is_empty()
    }

    /// The --root argument as given to pacman --sysroot / systemctl --root.
    pub fn root_dir(&self) -> &str {
        if self.prefix.is_empty() {
            "/"
        } else {
            &self.prefix
        }
    }

    /// An absolute path on the target system.
    pub fn root(&self, p: &str) -> PathBuf {
        debug_assert!(p.starts_with('/'));
        PathBuf::from(format!("{}{}", self.prefix, p))
    }

    /// A /sys path, redirected to --sysfs.
    pub fn sys(&self, p: &str) -> PathBuf {
        match p.strip_prefix("/sys") {
            Some(rest) if rest.is_empty() || rest.starts_with('/') => {
                let mut s = self.sysfs.clone().into_os_string();
                s.push(rest);
                PathBuf::from(s)
            }
            _ => PathBuf::from(p),
        }
    }

    /// A udev database entry of the running host, e.g. "+dmi:id". With a fake
    /// --sysfs DIR it is DIR/../run/udev/data/<id>, so fixtures can provide it.
    pub fn udev_db(&self, id: &str) -> PathBuf {
        if self.sysfs == Path::new("/sys") {
            PathBuf::from(format!("/run/udev/data/{id}"))
        } else {
            self.sysfs.join("../run/udev/data").join(id)
        }
    }

    /// The default rule search path under the target root.
    pub fn rule_dirs(&self) -> Vec<PathBuf> {
        RULE_DIRS.iter().map(|d| self.root(d)).collect()
    }

    /// $OMARCHY_PATH on the target, where `source =` files are read from.
    pub fn omarchy(&self, rel: &str) -> PathBuf {
        let base = std::env::var("OMARCHY_PATH").unwrap_or_else(|_| "/usr/share/omarchy".into());
        let mut p = self.root(&base);
        p.push(rel.trim_start_matches('/'));
        p
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn mapping() {
        let p = Paths::new("/", "/sys").unwrap();
        assert_eq!(p.root("/etc/x"), PathBuf::from("/etc/x"));
        assert!(!p.is_alternate_root());
        let p = Paths::new("/mnt/", "/tmp/s").unwrap();
        assert_eq!(p.root("/etc/x"), PathBuf::from("/mnt/etc/x"));
        assert_eq!(p.root_dir(), "/mnt");
        assert_eq!(p.sys("/sys/class/dmi"), PathBuf::from("/tmp/s/class/dmi"));
        assert_eq!(p.sys("/sysfoo"), PathBuf::from("/sysfoo"));
        assert!(Paths::new("mnt", "/sys").is_err());
    }
}
