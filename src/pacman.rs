//! The installed-package view of the target system, read straight from the
//! local pacman database (no libalpm, no pacman process).

use std::cell::OnceCell;
use std::collections::HashSet;
use std::fs;

use crate::paths::Paths;

const DB: &str = "/var/lib/pacman/local";

pub struct Packages {
    paths: Paths,
    names: OnceCell<HashSet<String>>,
    provides: OnceCell<HashSet<String>>,
}

impl Packages {
    pub fn new(paths: Paths) -> Self {
        Packages {
            paths,
            names: OnceCell::new(),
            provides: OnceCell::new(),
        }
    }

    fn entries(&self) -> Vec<String> {
        let Ok(dir) = fs::read_dir(self.paths.root(DB)) else {
            return Vec::new();
        };
        let mut v: Vec<String> = dir
            .flatten()
            .filter(|e| e.file_type().is_ok_and(|t| t.is_dir()))
            .filter_map(|e| e.file_name().into_string().ok())
            .filter(|n| !n.starts_with('.'))
            .collect();
        v.sort();
        v
    }

    fn names(&self) -> &HashSet<String> {
        self.names.get_or_init(|| {
            // name-pkgver-pkgrel: drop the last two dash-separated fields.
            self.entries()
                .into_iter()
                .filter_map(|e| {
                    let (rest, _rel) = e.rsplit_once('-')?;
                    let (name, _ver) = rest.rsplit_once('-')?;
                    Some(name.to_string())
                })
                .collect()
        })
    }

    // Only read when a name is not installed itself, which is rare: every
    // desc file has to be opened.
    fn provides(&self) -> &HashSet<String> {
        self.provides.get_or_init(|| {
            let mut set = HashSet::new();
            for e in self.entries() {
                let Ok(desc) = fs::read_to_string(self.paths.root(&format!("{DB}/{e}/desc")))
                else {
                    continue;
                };
                let mut inside = false;
                for line in desc.lines().map(str::trim) {
                    if line.starts_with('%') {
                        if inside {
                            break;
                        }
                        inside = line == "%PROVIDES%";
                    } else if inside && !line.is_empty() {
                        let end = line.find(['<', '>', '=']).unwrap_or(line.len());
                        set.insert(line[..end].to_string());
                    }
                }
            }
            set
        })
    }

    pub fn installed(&self, name: &str) -> bool {
        self.names().contains(name) || self.provides().contains(name)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn reads_local_db() {
        let dir = std::env::temp_dir().join(format!("hwdetect-pkg-{}", std::process::id()));
        let db = dir.join("var/lib/pacman/local");
        fs::create_dir_all(db.join("linux-omarchy-7.3.6-10")).unwrap();
        fs::create_dir_all(db.join("nvidia-580xx-dkms-580.95-1")).unwrap();
        fs::write(db.join("nvidia-580xx-dkms-580.95-1/desc"), "%NAME%\nnvidia-580xx-dkms\n\n%PROVIDES%\nNVIDIA-MODULE=580.95\nnvidia-dkms\n\n%DEPENDS%\ndkms\n").unwrap();
        fs::write(db.join("ALPM_DB_VERSION"), "9\n").unwrap();
        let p = Packages::new(Paths::new(dir.to_str().unwrap(), "/sys").unwrap());
        assert!(p.installed("linux-omarchy"));
        assert!(p.installed("nvidia-580xx-dkms"));
        assert!(p.installed("NVIDIA-MODULE"));
        assert!(p.installed("nvidia-dkms"));
        assert!(!p.installed("dkms"));
        assert!(!p.installed("linux"));
        fs::remove_dir_all(dir).unwrap();
    }
}
