//! omarchy-hwdetect: detect hardware, then install the packages, enable the
//! services and write the files that the matching rules ask for.

mod actions;
mod hw;
mod pacman;
mod paths;
mod rules;

use std::fmt::Write as _;
use std::io::{IsTerminal, Write as _};
use std::os::unix::process::CommandExt;
use std::path::PathBuf;
use std::process::{Command, ExitCode};
use std::rc::Rc;

use actions::{FileState, PROG};
use hw::Hardware;
use pacman::Packages;
use paths::Paths;
use rules::{Engine, Verdict};

const VERSION: &str = env!("CARGO_PKG_VERSION");

const USAGE: &str = "\
Usage: omarchy-hwdetect [OPTIONS]

Detect hardware, then install the packages, enable the services and write the
files it needs. Rules are *.hw.lua files in /etc/omarchy/hwdetect.d,
/run/omarchy/hwdetect.d and /usr/lib/omarchy/hwdetect.d; a file in an earlier
directory overrides the same name in a later one, an empty one masks it.

  -n, --dry-run        Show what would be done; change nothing (-v adds diffs)
  -v, --verbose        Explain why each rule did or did not match
      --udev           udev IMPORT{program} mode: match $MODALIAS only and print
                       OMARCHY_HWDETECT_PENDING=1 when something is missing
      --root DIR       Operate on the system mounted at DIR (pacman --sysroot,
                       systemctl --root); rules are read from DIR too
      --rules DIR      Read rules from DIR (repeatable; replaces the defaults)
      --sysfs DIR      Read hardware from DIR instead of /sys (testing)
      --cat            Print the rule files in effect, like systemd-analyze cat-config
      --list-packages  Print every package any rule can install (ISO mirror)
  -h, --help           Show this help
      --version        Show version
";

#[derive(Default)]
struct Opts {
    dry_run: bool,
    verbose: bool,
    udev: bool,
    cat: bool,
    list_packages: bool,
    /// Set on the re-executed, elevated copy so it never elevates again.
    elevated: bool,
    root: Option<String>,
    sysfs: Option<String>,
    rules: Vec<PathBuf>,
}

enum Parsed {
    Run(Opts),
    Exit(u8),
}

fn parse_args(args: &[String]) -> Parsed {
    let usage_error = |msg: String| {
        eprintln!("{PROG}: {msg}");
        eprint!("{USAGE}");
        Parsed::Exit(2)
    };
    let mut o = Opts::default();
    let mut it = args.iter();
    while let Some(arg) = it.next() {
        let (name, inline) = match arg.split_once('=') {
            Some((n, v)) if n.starts_with("--") => (n, Some(v.to_string())),
            _ => (arg.as_str(), None),
        };
        let mut value = |o: &str| {
            inline
                .clone()
                .or_else(|| it.next().cloned())
                .ok_or(format!("option '{o}' needs an argument"))
        };
        match name {
            "--dry-run" => o.dry_run = true,
            "--verbose" => o.verbose = true,
            "--udev" => o.udev = true,
            "--cat" => o.cat = true,
            "--list-packages" => o.list_packages = true,
            "--elevated" => o.elevated = true,
            "--help" => {
                print!("{USAGE}");
                return Parsed::Exit(0);
            }
            "--version" => {
                println!("{PROG} {VERSION}");
                return Parsed::Exit(0);
            }
            "--root" | "--sysfs" | "--rules" => match value(name) {
                Ok(v) if name == "--root" => o.root = Some(v),
                Ok(v) if name == "--sysfs" => o.sysfs = Some(v),
                Ok(v) => o.rules.push(PathBuf::from(v)),
                Err(e) => return usage_error(e),
            },
            s if s.starts_with('-') && !s.starts_with("--") && s.len() > 1 => {
                for c in s[1..].chars() {
                    match c {
                        'n' => o.dry_run = true,
                        'v' => o.verbose = true,
                        'h' => {
                            print!("{USAGE}");
                            return Parsed::Exit(0);
                        }
                        _ => return usage_error(format!("unknown option '-{c}'")),
                    }
                }
            }
            s => return usage_error(format!("unknown argument '{s}'")),
        }
    }
    Parsed::Run(o)
}

fn main() -> ExitCode {
    let args: Vec<String> = std::env::args().skip(1).collect();
    let o = match parse_args(&args) {
        Parsed::Run(o) => o,
        Parsed::Exit(code) => return ExitCode::from(code),
    };
    match run(o, &args) {
        Ok(true) => ExitCode::SUCCESS,
        Ok(false) => ExitCode::FAILURE,
        Err(e) => {
            eprintln!("{PROG}: {e}");
            ExitCode::FAILURE
        }
    }
}

/// Re-run ourselves as root: sudo when someone can answer a prompt, polkit
/// otherwise (the repo-wide convention).
fn elevate(args: &[String]) -> String {
    let exe = std::env::current_exe()
        .map(|p| p.to_string_lossy().into_owned())
        .unwrap_or_else(|_| PROG.into());
    let tool = if std::io::stdin().is_terminal() {
        "sudo"
    } else {
        "pkexec"
    };
    let mut cmd = Command::new(tool);
    cmd.arg(exe).args(args).arg("--elevated");
    format!("cannot run {tool}: {}", cmd.exec())
}

fn run(o: Opts, args: &[String]) -> Result<bool, String> {
    let paths = Paths::new(
        o.root.as_deref().unwrap_or("/"),
        o.sysfs.as_deref().unwrap_or("/sys"),
    )?;

    // udev runs us for every device; bail out before touching any rule.
    let event = if o.udev {
        match std::env::var("MODALIAS") {
            Ok(m) if !m.is_empty() => Some(m),
            _ => return Ok(true),
        }
    } else {
        None
    };

    let dirs = if o.rules.is_empty() {
        paths.rule_dirs()
    } else {
        o.rules.clone()
    };
    let files = rules::discover(&dirs);

    if o.cat {
        let mut out = String::new();
        for f in &files {
            if !out.is_empty() {
                out.push('\n');
            }
            if f.masked {
                let _ = writeln!(out, "# {} (masked)", f.path.display());
            } else {
                let _ = writeln!(out, "# {}", f.path.display());
            }
            for p in &f.overridden {
                let _ = writeln!(out, "# overrides {}", p.display());
            }
            if !f.masked {
                let text = std::fs::read_to_string(&f.path)
                    .map_err(|e| format!("{}: {e}", f.path.display()))?;
                out.push_str(&text);
                if !text.ends_with('\n') {
                    out.push('\n');
                }
            }
        }
        print!("{out}");
        return Ok(true);
    }

    let hardware = Rc::new(Hardware::new(paths.clone(), event));
    let packages = Rc::new(Packages::new(paths.clone()));
    let mut engine = Engine::new(hardware, packages.clone())?;
    // A broken rule file is reported, but the rest still run: one bad local
    // file must not keep GPU drivers off a fresh install. We exit 1 later.
    let mut ok = true;
    if let Err(e) = engine.load(&files, &dirs) {
        eprintln!("{e}");
        ok = false;
    }

    if o.list_packages {
        let mut all: Vec<&str> = engine
            .rules
            .iter()
            .flat_map(|r| r.packages.iter().map(String::as_str))
            .collect();
        all.sort_unstable();
        all.dedup();
        for p in all {
            println!("{p}");
        }
        return Ok(ok);
    }

    // Evaluate in file order; collect what is missing.
    let owned = actions::owned_files(&paths);
    let (mut report, mut pkgs, mut units, mut plans) = (
        String::new(),
        Vec::<String>::new(),
        Vec::<String>::new(),
        Vec::new(),
    );
    for i in 0..engine.rules.len() {
        let verdict = engine.evaluate(i);
        let rule = &engine.rules[i];
        match verdict {
            Verdict::Error(e) => {
                eprintln!("{PROG}: rule '{}': {e}", rule.name);
                ok = false;
                continue;
            }
            Verdict::Skip(why) => {
                if o.verbose && !o.udev {
                    eprintln!("skip  {:<28} {why} did not match", rule.name);
                }
                continue;
            }
            Verdict::Match => {}
        }
        if !o.udev {
            match &rule.description {
                Some(d) => _ = writeln!(report, "match {:<28} {d}", rule.name),
                None => _ = writeln!(report, "match {}", rule.name),
            }
        }
        for p in &rule.packages {
            if !pkgs.contains(p) && !packages.installed(p) {
                pkgs.push(p.clone());
            }
        }
        for u in &rule.services {
            if !units.contains(u) && !actions::service_enabled(&paths, u) {
                units.push(u.clone());
            }
        }
        for spec in &rule.files {
            if plans
                .iter()
                .any(|p: &actions::FilePlan| p.spec.path == spec.path)
            {
                eprintln!(
                    "{PROG}: rule '{}': {} is already written by an earlier rule",
                    rule.name, spec.path
                );
                ok = false;
                continue;
            }
            match actions::plan_file(&paths, &owned, spec) {
                Ok(plan) => match plan.state {
                    FileState::UpToDate => {}
                    FileState::Foreign => {
                        if !o.udev {
                            eprintln!(
                                "{PROG}: leaving {} alone: it was not created by {PROG}",
                                spec.path
                            );
                        }
                    }
                    FileState::Create | FileState::Update => plans.push(plan),
                },
                Err(e) => {
                    eprintln!("{PROG}: rule '{}': {e}", rule.name);
                    ok = false;
                }
            }
        }
    }

    if o.udev {
        // Never act from udev: workers are short-lived and killed after a
        // timeout. Hand off to omarchy-hwdetect.service via SYSTEMD_WANTS.
        if !pkgs.is_empty() || !units.is_empty() || !plans.is_empty() {
            println!("OMARCHY_HWDETECT_PENDING=1");
        }
        return Ok(ok);
    }

    if pkgs.is_empty() && units.is_empty() && plans.is_empty() {
        print!("{report}");
        println!("nothing to do");
        return Ok(ok);
    }

    if !o.dry_run && !o.elevated && actions::euid() != Some(0) {
        return Err(elevate(args));
    }

    let verb = if o.dry_run { "would " } else { "" };
    for plan in &plans {
        let what = if plan.state == FileState::Create {
            "create"
        } else {
            "update"
        };
        let _ = writeln!(report, "{verb}{what}: {}", plan.spec.path);
        if o.dry_run && o.verbose {
            let old = plan
                .old
                .as_deref()
                .map(String::from_utf8_lossy)
                .unwrap_or_default();
            report.push_str(&actions::diff(
                &old,
                &String::from_utf8_lossy(&plan.content),
            ));
        }
    }
    if !pkgs.is_empty() {
        let _ = writeln!(report, "{verb}install: {}", pkgs.join(" "));
    }
    if !units.is_empty() {
        let _ = writeln!(report, "{verb}enable: {}", units.join(" "));
    }
    print!("{report}");
    if o.dry_run {
        return Ok(ok);
    }
    let _ = std::io::stdout().flush();

    let live = actions::live_system(&paths);

    // Files first: config such as a service drop-in must be in place before
    // the package's install hooks or the first start read it.
    let mut written = Vec::new();
    for plan in &plans {
        match actions::write_file(plan) {
            Ok(()) => written.push(plan),
            Err(e) => {
                eprintln!("{PROG}: {e}");
                ok = false;
            }
        }
    }
    actions::record_owned(&paths, owned, &written)?;
    if live {
        let touched = |dir: &str| written.iter().any(|p| p.spec.path.starts_with(dir));
        if touched("/etc/systemd/system/") {
            actions::run(&["systemctl".into(), "daemon-reload".into()], o.verbose);
        }
        if touched("/etc/udev/rules.d/") {
            actions::run(
                &["udevadm".into(), "control".into(), "--reload".into()],
                o.verbose,
            );
            actions::run(
                &["udevadm".into(), "trigger".into(), "--action=change".into()],
                o.verbose,
            );
        }
    }

    if !pkgs.is_empty() && !actions::run(&actions::pacman_argv(&paths, &pkgs), o.verbose) {
        return Err("pacman failed".into());
    }
    // A unit can only be enabled once its package put the unit file in place.
    if !units.is_empty() && !actions::run(&actions::systemctl_argv(&paths, live, &units), o.verbose)
    {
        return Err("systemctl enable failed".into());
    }
    Ok(ok)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn parse(a: &[&str]) -> Option<Opts> {
        match parse_args(&a.iter().map(|s| s.to_string()).collect::<Vec<_>>()) {
            Parsed::Run(o) => Some(o),
            Parsed::Exit(_) => None,
        }
    }

    #[test]
    fn args() {
        let o = parse(&["-nv", "--root=/mnt", "--rules", "a", "--rules=b"]).unwrap();
        assert!(o.dry_run && o.verbose);
        assert_eq!(o.root.as_deref(), Some("/mnt"));
        assert_eq!(o.rules, [PathBuf::from("a"), PathBuf::from("b")]);
        assert!(parse(&["--root"]).is_none());
        assert!(parse(&["-x"]).is_none());
        assert!(parse(&["stray"]).is_none());
    }
}
