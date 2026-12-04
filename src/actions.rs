//! Everything that changes the system: files, packages, services.

use std::collections::BTreeSet;
use std::fs;
use std::io::Write;
use std::os::unix::fs::{MetadataExt, OpenOptionsExt, PermissionsExt};
use std::path::{Component, Path, PathBuf};
use std::process::Command;

use crate::hw;
use crate::paths::{Paths, STATE_FILE};
use crate::rules::{Content, FileSpec};

pub const PROG: &str = "omarchy-hwdetect";

/// Run a command; `-v` echoes it first.
pub fn run(argv: &[String], verbose: bool) -> bool {
    if verbose {
        eprintln!("+ {}", argv.join(" "));
    }
    match Command::new(&argv[0]).args(&argv[1..]).status() {
        Ok(s) => s.success(),
        Err(e) => {
            eprintln!("{PROG}: cannot run {}: {e}", argv[0]);
            false
        }
    }
}

/// Running on the booted system (not a chroot, not an image under --root)?
pub fn live_system(paths: &Paths) -> bool {
    if paths.is_alternate_root() || !Path::new("/run/systemd/system").is_dir() {
        return false;
    }
    match (fs::metadata("/"), fs::metadata("/proc/1/root")) {
        (Ok(a), Ok(b)) => a.dev() == b.dev() && a.ino() == b.ino(),
        _ => false,
    }
}

pub fn euid() -> Option<u32> {
    let status = fs::read_to_string("/proc/self/status").ok()?;
    let line = status.lines().find(|l| l.starts_with("Uid:"))?;
    line.split_whitespace().nth(2)?.parse().ok()
}

// ------------------------------------------------------------------ services

pub fn service_enabled(paths: &Paths, unit: &str) -> bool {
    let mut pattern = paths.root("/etc/systemd/system").into_os_string();
    pattern.push("/*.*/");
    pattern.push(unit);
    !hw::glob_paths(Path::new(&pattern)).is_empty()
}

pub fn pacman_argv(paths: &Paths, pkgs: &[String]) -> Vec<String> {
    let mut v = vec!["pacman".to_string()];
    if paths.is_alternate_root() {
        v.extend(["--sysroot".into(), paths.root_dir().into()]);
    }
    v.extend(["-S", "--noconfirm", "--needed", "--"].map(String::from));
    v.extend(pkgs.iter().cloned());
    v
}

pub fn systemctl_argv(paths: &Paths, live: bool, units: &[String]) -> Vec<String> {
    let mut v = vec!["systemctl".to_string()];
    if paths.is_alternate_root() {
        v.push(format!("--root={}", paths.root_dir()));
        v.push("enable".into());
    } else if live {
        v.extend(["enable", "--now", "--no-block"].map(String::from));
    } else {
        v.push("enable".into());
    }
    v.push("--".into());
    v.extend(units.iter().cloned());
    v
}

// --------------------------------------------------------------------- files

#[derive(Debug, PartialEq)]
pub enum FileState {
    UpToDate,
    Create,
    Update,
    /// Exists, differs, and was not written by us: never touched.
    Foreign,
}

#[derive(Debug)]
pub struct FilePlan {
    pub spec: FileSpec,
    pub target: PathBuf,
    pub content: Vec<u8>,
    pub old: Option<Vec<u8>>,
    pub state: FileState,
}

pub fn owned_files(paths: &Paths) -> BTreeSet<String> {
    fs::read_to_string(paths.root(STATE_FILE))
        .map(|s| {
            s.lines()
                .filter(|l| l.starts_with('/'))
                .map(String::from)
                .collect()
        })
        .unwrap_or_default()
}

/// Refuse to follow symlinks anywhere below the root: a rule must not be
/// tricked into writing outside the directories it may write to.
fn check_no_symlinks(paths: &Paths, rel: &str) -> Result<(), String> {
    let mut p = paths.root("/");
    for c in Path::new(rel).components() {
        match c {
            Component::RootDir => continue,
            Component::Normal(n) => p.push(n),
            _ => return Err(format!("refusing path '{rel}'")),
        }
        match fs::symlink_metadata(&p) {
            Ok(m) if m.file_type().is_symlink() => {
                return Err(format!("refusing to write through symlink {}", p.display()));
            }
            Ok(_) => {}
            Err(_) => break, // the rest does not exist yet
        }
    }
    Ok(())
}

pub fn plan_file(
    paths: &Paths,
    owned: &BTreeSet<String>,
    spec: &FileSpec,
) -> Result<FilePlan, String> {
    check_no_symlinks(paths, &spec.path)?;
    let content = match &spec.content {
        Content::Inline(s) => s.clone().into_bytes(),
        Content::Source(rel) => {
            let src = paths.omarchy(rel);
            fs::read(&src).map_err(|e| format!("{}: {e}", src.display()))?
        }
    };
    let target = paths.root(&spec.path);
    let old = match fs::symlink_metadata(&target) {
        Ok(m) if !m.is_file() => {
            return Err(format!(
                "{} exists and is not a regular file",
                target.display()
            ));
        }
        Ok(_) => Some(fs::read(&target).map_err(|e| format!("{}: {e}", target.display()))?),
        Err(_) => None,
    };
    let mode_ok = fs::metadata(&target).is_ok_and(|m| m.permissions().mode() & 0o7777 == spec.mode);
    let state = match &old {
        None => FileState::Create,
        Some(o) if *o == content && mode_ok => FileState::UpToDate,
        Some(_) if owned.contains(&spec.path) => FileState::Update,
        Some(_) => FileState::Foreign,
    };
    Ok(FilePlan {
        spec: spec.clone(),
        target,
        content,
        old,
        state,
    })
}

fn write_atomic(target: &Path, content: &[u8], mode: u32) -> std::io::Result<()> {
    let dir = target.parent().expect("absolute path");
    fs::create_dir_all(dir)?;
    let name = target.file_name().expect("file name").to_string_lossy();
    let tmp = dir.join(format!(".{name}.{PROG}~"));
    let _ = fs::remove_file(&tmp);
    let mut f = fs::OpenOptions::new()
        .write(true)
        .create_new(true)
        .mode(mode)
        .open(&tmp)?;
    let result = (|| {
        f.write_all(content)?;
        f.set_permissions(fs::Permissions::from_mode(mode))?; // umask
        f.sync_all()?;
        fs::rename(&tmp, target)?;
        fs::File::open(dir)?.sync_all()
    })();
    if result.is_err() {
        let _ = fs::remove_file(&tmp);
    }
    result
}

pub fn write_file(plan: &FilePlan) -> Result<(), String> {
    write_atomic(&plan.target, &plan.content, plan.spec.mode)
        .map_err(|e| format!("{}: {e}", plan.target.display()))
}

pub fn record_owned(
    paths: &Paths,
    mut owned: BTreeSet<String>,
    written: &[&FilePlan],
) -> Result<(), String> {
    let before = owned.len();
    owned.extend(written.iter().map(|p| p.spec.path.clone()));
    if owned.len() == before {
        return Ok(());
    }
    let mut s = format!("# Files created by {PROG}; it only ever updates files listed here.\n");
    for p in &owned {
        s.push_str(p);
        s.push('\n');
    }
    let state = paths.root(STATE_FILE);
    write_atomic(&state, s.as_bytes(), 0o644).map_err(|e| format!("{}: {e}", state.display()))
}

/// A minimal line diff (LCS), for `--dry-run --verbose`. Rule files are
/// small, so quadratic is fine.
pub fn diff(old: &str, new: &str) -> String {
    let a: Vec<&str> = old.lines().collect();
    let b: Vec<&str> = new.lines().collect();
    let mut l = vec![vec![0usize; b.len() + 1]; a.len() + 1];
    for i in (0..a.len()).rev() {
        for j in (0..b.len()).rev() {
            l[i][j] = if a[i] == b[j] {
                l[i + 1][j + 1] + 1
            } else {
                l[i + 1][j].max(l[i][j + 1])
            };
        }
    }
    let (mut i, mut j, mut out) = (0, 0, String::new());
    while i < a.len() || j < b.len() {
        if i < a.len() && j < b.len() && a[i] == b[j] {
            out += &format!("   {}\n", a[i]);
            i += 1;
            j += 1;
        } else if i < a.len() && (j == b.len() || l[i + 1][j] >= l[i][j + 1]) {
            out += &format!("  -{}\n", a[i]);
            i += 1;
        } else {
            out += &format!("  +{}\n", b[j]);
            j += 1;
        }
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn line_diff() {
        assert_eq!(diff("a\nb\nc\n", "a\nx\nc\n"), "   a\n  -b\n  +x\n   c\n");
        assert_eq!(diff("", "new\n"), "  +new\n");
    }

    #[test]
    fn plans_and_writes() {
        let root = std::env::temp_dir().join(format!("hwdetect-files-{}", std::process::id()));
        let _ = fs::remove_dir_all(&root);
        fs::create_dir_all(&root).unwrap();
        let paths = Paths::new(root.to_str().unwrap(), "/sys").unwrap();
        let spec = FileSpec {
            path: "/etc/modprobe.d/x.conf".into(),
            mode: 0o644,
            content: Content::Inline("a\n".into()),
        };

        let plan = plan_file(&paths, &BTreeSet::new(), &spec).unwrap();
        assert_eq!(plan.state, FileState::Create);
        write_file(&plan).unwrap();
        record_owned(&paths, BTreeSet::new(), &[&plan]).unwrap();
        let owned = owned_files(&paths);
        assert!(owned.contains("/etc/modprobe.d/x.conf"));
        assert_eq!(
            plan_file(&paths, &owned, &spec).unwrap().state,
            FileState::UpToDate
        );

        let changed = FileSpec {
            content: Content::Inline("b\n".into()),
            ..spec.clone()
        };
        assert_eq!(
            plan_file(&paths, &owned, &changed).unwrap().state,
            FileState::Update
        );
        assert_eq!(
            plan_file(&paths, &BTreeSet::new(), &changed).unwrap().state,
            FileState::Foreign
        );

        fs::create_dir_all(root.join("etc/udev")).unwrap();
        std::os::unix::fs::symlink("/tmp", root.join("etc/udev/rules.d")).unwrap();
        let evil = FileSpec {
            path: "/etc/udev/rules.d/x.rules".into(),
            ..spec
        };
        assert!(
            plan_file(&paths, &owned, &evil)
                .unwrap_err()
                .contains("symlink")
        );
        fs::remove_dir_all(&root).unwrap();
    }
}
