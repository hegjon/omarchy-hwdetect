//! Rule discovery (systemd-style .d directories) and the Lua rule engine.
//!
//! A rule file is plain Lua that calls `rule "name" { ... }`:
//!
//! ```lua
//! rule "intel-sof" {
//!   description = "Intel audio DSP firmware",
//!   pci = { "8086:*/0401", "8086:*/0403" },
//!   packages = { "sof-firmware" },
//! }
//! ```
//!
//! `pci` and `modalias` are the rule's device triggers: they are checked
//! before anything else, and they are the only thing udev mode looks at.
//! `when` is an optional predicate that gets the `hw` table.

use std::cell::RefCell;
use std::collections::HashMap;
use std::fs;
use std::path::{Path, PathBuf};
use std::rc::Rc;

use mlua::{Function, Lua, LuaOptions, StdLib, Table, Value, Variadic};

use crate::hw::{self, Hardware};
use crate::pacman::Packages;
use crate::paths::RULE_SUFFIX;

// ------------------------------------------------------------------ discovery

#[derive(Debug)]
pub struct RuleFile {
    pub name: String,
    pub path: PathBuf,
    pub masked: bool,
    /// Same-named files in lower-priority directories.
    pub overridden: Vec<PathBuf>,
}

/// An empty file, a symlink to /dev/null or anything that is not a regular
/// file masks the same-named file in lower-priority directories.
fn is_masked(path: &Path) -> bool {
    if fs::read_link(path).is_ok_and(|t| t == Path::new("/dev/null")) {
        return true;
    }
    match fs::metadata(path) {
        Ok(m) => !m.is_file() || m.len() == 0,
        Err(_) => true,
    }
}

/// Merge `dirs` (highest priority first) by file name, sorted by name.
pub fn discover(dirs: &[PathBuf]) -> Vec<RuleFile> {
    let mut by_name: Vec<RuleFile> = Vec::new();
    for dir in dirs {
        let Ok(entries) = fs::read_dir(dir) else {
            continue;
        };
        let mut names: Vec<String> = entries
            .flatten()
            .filter_map(|e| e.file_name().into_string().ok())
            .filter(|n| n.ends_with(RULE_SUFFIX) && !n.starts_with('.'))
            .collect();
        names.sort();
        for name in names {
            let path = dir.join(&name);
            if let Some(existing) = by_name.iter_mut().find(|f| f.name == name) {
                existing.overridden.push(path);
                continue;
            }
            let masked = is_masked(&path);
            by_name.push(RuleFile {
                name,
                path,
                masked,
                overridden: Vec::new(),
            });
        }
    }
    by_name.sort_by(|a, b| a.name.cmp(&b.name));
    by_name
}

// ---------------------------------------------------------------------- rules

/// Directories rules may write to. Everything else is refused at load time.
pub const FILE_DIRS: [&str; 6] = [
    "/etc/systemd/system/",
    "/etc/udev/rules.d/",
    "/etc/modprobe.d/",
    "/etc/modules-load.d/",
    "/etc/intel_lpmd/",
    "/etc/X11/xorg.conf.d/",
];

#[derive(Debug, Clone)]
pub enum Content {
    Inline(String),
    /// Relative to $OMARCHY_PATH on the target.
    Source(String),
}

#[derive(Debug, Clone)]
pub struct FileSpec {
    pub path: String,
    pub mode: u32,
    pub content: Content,
}

/// A `chassis` entry: a systemd chassis name, or a raw SMBIOS enclosure type.
#[derive(Debug, Clone, Copy, PartialEq)]
pub enum Chassis {
    Name(&'static str),
    Type(u32),
}

pub struct Rule {
    pub name: String,
    pub description: Option<String>,
    pub origin: String,
    pub arch: Vec<String>,
    pub pci: Vec<String>,
    pub modalias: Vec<String>,
    /// DMI sys_vendor globs.
    pub vendor: Vec<String>,
    /// DMI product_name or product_family globs.
    pub product: Vec<String>,
    /// CPU vendor globs ("intel", "amd").
    pub cpu: Vec<String>,
    /// Inclusive CPU model ranges.
    pub cpu_model: Vec<(u32, u32)>,
    pub battery: Option<bool>,
    pub chassis: Vec<Chassis>,
    /// Devicetree compatible globs.
    pub compatible: Vec<String>,
    pub when: Option<Function>,
    pub packages: Vec<String>,
    pub services: Vec<String>,
    pub files: Vec<FileSpec>,
}

impl Rule {
    pub fn is_device_rule(&self) -> bool {
        !self.pci.is_empty() || !self.modalias.is_empty()
    }
}

// --------------------------------------------------------------- lua helpers

/// "file:line" of the Lua code that called the running Rust function.
fn caller(lua: &Lua) -> String {
    lua.inspect_stack(1, |d| {
        let src = d
            .source()
            .short_src
            .map(|s| s.into_owned())
            .unwrap_or_else(|| "?".into());
        match d.current_line() {
            Some(line) => format!("{src}:{line}"),
            None => src,
        }
    })
    .unwrap_or_else(|| "?".into())
}

fn err_at(lua: &Lua, msg: impl std::fmt::Display) -> mlua::Error {
    mlua::Error::runtime(format!("{}: {msg}", caller(lua)))
}

/// The message of the innermost error, without mlua's traceback noise.
pub fn describe(e: &mlua::Error) -> String {
    match e {
        mlua::Error::CallbackError { cause, .. } => describe(cause),
        mlua::Error::WithContext { cause, .. } => describe(cause),
        mlua::Error::RuntimeError(m) => m
            .split("\nstack traceback:")
            .next()
            .unwrap_or(m)
            .to_string(),
        mlua::Error::SyntaxError { message, .. } => message.clone(),
        other => other.to_string(),
    }
}

/// A string or a list of strings.
fn strings(lua: &Lua, key: &str, v: Value) -> mlua::Result<Vec<String>> {
    match v {
        Value::String(s) => Ok(vec![s.to_str()?.to_string()]),
        Value::Table(t) => {
            let mut out = Vec::new();
            for item in t.sequence_values::<Value>() {
                match item? {
                    Value::String(s) => out.push(s.to_str()?.to_string()),
                    other => {
                        return Err(err_at(
                            lua,
                            format!("'{key}' entries must be strings, not {}", other.type_name()),
                        ));
                    }
                }
            }
            Ok(out)
        }
        other => Err(err_at(
            lua,
            format!(
                "'{key}' must be a string or a list of strings, not {}",
                other.type_name()
            ),
        )),
    }
}

/// A model number, "lo-hi" range, or a list of them.
fn models(lua: &Lua, v: Value) -> mlua::Result<Vec<(u32, u32)>> {
    let one = |v: Value| -> mlua::Result<(u32, u32)> {
        let bad = |what: String| err_at(lua, format!("bad 'cpu_model' entry {what}"));
        match v {
            Value::Integer(n) => u32::try_from(n)
                .map(|n| (n, n))
                .map_err(|_| bad(n.to_string())),
            Value::String(s) => {
                let s = s.to_str()?.to_string();
                let num = |t: &str| t.trim().parse::<u32>().map_err(|_| bad(format!("'{s}'")));
                let (lo, hi) = match s.split_once('-') {
                    Some((lo, hi)) => (num(lo)?, num(hi)?),
                    None => (num(&s)?, num(&s)?),
                };
                if lo > hi {
                    return Err(bad(format!("'{s}'")));
                }
                Ok((lo, hi))
            }
            other => Err(bad(format!("of type {}", other.type_name()))),
        }
    };
    match v {
        Value::Table(t) => t.sequence_values::<Value>().map(|v| one(v?)).collect(),
        v => Ok(vec![one(v)?]),
    }
}

fn chassis(lua: &Lua, v: Value) -> mlua::Result<Vec<Chassis>> {
    let one = |v: Value| -> mlua::Result<Chassis> {
        match v {
            Value::String(s) => {
                let s = s.to_str()?.to_string();
                hw::CHASSIS
                    .iter()
                    .find(|c| **c == s)
                    .map(|c| Chassis::Name(c))
                    .ok_or_else(|| {
                        err_at(
                            lua,
                            format!(
                                "unknown chassis '{s}': use one of {}, or an SMBIOS type number",
                                hw::CHASSIS.join(", ")
                            ),
                        )
                    })
            }
            Value::Integer(n) if (1..=127).contains(&n) => Ok(Chassis::Type(n as u32)),
            Value::Integer(n) => Err(err_at(
                lua,
                format!("chassis type {n} is outside the SMBIOS range 1-127"),
            )),
            other => Err(err_at(
                lua,
                format!(
                    "'chassis' entries must be names or integers, not {}",
                    other.type_name()
                ),
            )),
        }
    };
    match v {
        Value::Table(t) => t.sequence_values::<Value>().map(|v| one(v?)).collect(),
        v => Ok(vec![one(v)?]),
    }
}

fn valid_target(path: &str) -> bool {
    path.starts_with('/')
        && !path.ends_with('/')
        && path[1..]
            .split('/')
            .all(|c| !c.is_empty() && c != "." && c != "..")
        && FILE_DIRS.iter().any(|d| path.starts_with(d))
}

fn file_specs(lua: &Lua, v: Value) -> mlua::Result<Vec<FileSpec>> {
    let Value::Table(list) = v else {
        return Err(err_at(
            lua,
            "'files' must be a list of { path = ..., content = ... } tables",
        ));
    };
    let mut out = Vec::new();
    for item in list.sequence_values::<Value>() {
        let Value::Table(t) = item? else {
            return Err(err_at(lua, "'files' entries must be tables"));
        };
        for pair in t.pairs::<Value, Value>() {
            let (k, _) = pair?;
            let k = match &k {
                Value::String(s) => s.to_str()?.to_string(),
                other => other.type_name().to_string(),
            };
            if !matches!(k.as_str(), "path" | "content" | "source" | "mode") {
                return Err(err_at(lua, format!("unknown file key '{k}'")));
            }
        }
        let path: String = t
            .get::<Option<String>>("path")?
            .ok_or_else(|| err_at(lua, "file without 'path'"))?;
        if !valid_target(&path) {
            return Err(err_at(
                lua,
                format!(
                    "refusing to write '{path}': files must live in {}",
                    FILE_DIRS.join(" ")
                ),
            ));
        }
        let content = match (
            t.get::<Option<String>>("content")?,
            t.get::<Option<String>>("source")?,
        ) {
            (Some(c), None) => Content::Inline(c),
            (None, Some(s)) if !s.split('/').any(|c| c == "..") => Content::Source(s),
            (None, Some(s)) => return Err(err_at(lua, format!("bad source '{s}'"))),
            _ => {
                return Err(err_at(
                    lua,
                    format!("'{path}' needs exactly one of 'content' or 'source'"),
                ));
            }
        };
        let mode = match t.get::<Value>("mode")? {
            Value::Nil => 0o644,
            Value::String(s) => u32::from_str_radix(&s.to_str()?, 8)
                .map_err(|_| err_at(lua, "'mode' must be octal, like \"0644\""))?,
            Value::Integer(i) if (0..=0o7777).contains(&i) => i as u32,
            _ => return Err(err_at(lua, "'mode' must be an octal string, like \"0644\"")),
        };
        if mode & 0o7022 != 0 {
            return Err(err_at(
                lua,
                format!("refusing mode {mode:04o} for '{path}'"),
            ));
        }
        out.push(FileSpec {
            path,
            mode,
            content,
        });
    }
    Ok(out)
}

fn parse_rule(lua: &Lua, name: String, spec: Table) -> mlua::Result<Rule> {
    let origin = caller(lua);
    let mut rule = Rule {
        name,
        description: None,
        origin,
        arch: Vec::new(),
        pci: Vec::new(),
        modalias: Vec::new(),
        vendor: Vec::new(),
        product: Vec::new(),
        cpu: Vec::new(),
        cpu_model: Vec::new(),
        battery: None,
        chassis: Vec::new(),
        compatible: Vec::new(),
        when: None,
        packages: Vec::new(),
        services: Vec::new(),
        files: Vec::new(),
    };
    for pair in spec.pairs::<Value, Value>() {
        let (k, v) = pair?;
        let Value::String(k) = k else {
            return Err(err_at(
                lua,
                format!("rule '{}': keys must be names", rule.name),
            ));
        };
        let k = k.to_str()?.to_string();
        match k.as_str() {
            "description" => match v {
                Value::String(s) => rule.description = Some(s.to_str()?.to_string()),
                _ => return Err(err_at(lua, "'description' must be a string")),
            },
            "arch" => rule.arch = strings(lua, &k, v)?,
            "pci" => rule.pci = strings(lua, &k, v)?,
            "modalias" => rule.modalias = strings(lua, &k, v)?,
            "vendor" => rule.vendor = strings(lua, &k, v)?,
            "product" => rule.product = strings(lua, &k, v)?,
            "cpu" => rule.cpu = strings(lua, &k, v)?,
            "cpu_model" => rule.cpu_model = models(lua, v)?,
            "battery" => match v {
                Value::Boolean(b) => rule.battery = Some(b),
                _ => return Err(err_at(lua, "'battery' must be true or false")),
            },
            "chassis" => rule.chassis = chassis(lua, v)?,
            "compatible" => rule.compatible = strings(lua, &k, v)?,
            "packages" => rule.packages = strings(lua, &k, v)?,
            "services" => rule.services = strings(lua, &k, v)?,
            "files" => rule.files = file_specs(lua, v)?,
            "when" => match v {
                Value::Function(f) => rule.when = Some(f),
                _ => return Err(err_at(lua, "'when' must be a function")),
            },
            _ => {
                return Err(err_at(
                    lua,
                    format!("rule '{}': unknown key '{k}'", rule.name),
                ));
            }
        }
    }
    // A typo in a PCI spec must fail loudly, not silently never match.
    let probe = hw::PciId {
        vendor: 0,
        device: 0,
        class: 0,
    };
    for spec in &rule.pci {
        hw::pci_spec_matches(spec, &probe).map_err(|e| err_at(lua, e))?;
    }
    // Model numbers mean nothing without the vendor they belong to.
    if !rule.cpu_model.is_empty() && rule.cpu.is_empty() {
        return Err(err_at(
            lua,
            format!("rule '{}': 'cpu_model' needs 'cpu'", rule.name),
        ));
    }
    if rule.packages.is_empty() && rule.services.is_empty() && rule.files.is_empty() {
        return Err(err_at(
            lua,
            format!("rule '{}' has no packages, services or files", rule.name),
        ));
    }
    for s in &rule.services {
        if !s.contains('.') || s.contains('/') {
            return Err(err_at(
                lua,
                format!("'{s}' is not a unit name (want e.g. foo.service)"),
            ));
        }
    }
    Ok(rule)
}

// --------------------------------------------------------------------- engine

#[derive(Debug, Clone, PartialEq)]
pub enum Verdict {
    Match,
    /// Which check failed, for --verbose.
    Skip(String),
    Error(String),
}

pub struct Engine {
    lua: Lua,
    pub rules: Vec<Rule>,
    hw: Rc<Hardware>,
    matched: Rc<RefCell<HashMap<String, bool>>>,
    hw_table: Option<Table>,
    packages: Rc<Packages>,
}

const ALLOWED_NAME: fn(char) -> bool =
    |c| c.is_ascii_alphanumeric() || matches!(c, '-' | '_' | '.');

impl Engine {
    pub fn new(hw: Rc<Hardware>, packages: Rc<Packages>) -> Result<Self, String> {
        // No io, os, package or debug: rules describe, Rust acts.
        let lua = Lua::new_with(StdLib::STRING | StdLib::TABLE, LuaOptions::default())
            .map_err(|e| e.to_string())?;
        let g = lua.globals();
        for unsafe_fn in ["dofile", "loadfile", "load", "collectgarbage"] {
            g.raw_set(unsafe_fn, Value::Nil)
                .map_err(|e| e.to_string())?;
        }
        Ok(Engine {
            lua,
            rules: Vec::new(),
            hw,
            matched: Rc::default(),
            hw_table: None,
            packages,
        })
    }

    /// Load every unmasked file in order. Each file gets its own globals
    /// (falling back to the shared ones), so files cannot clobber each other.
    pub fn load(&mut self, files: &[RuleFile], lib_dirs: &[PathBuf]) -> Result<(), String> {
        let collected: Rc<RefCell<Vec<Rule>>> = Rc::default();
        let lua = &self.lua;
        let le = |e: mlua::Error| describe(&e);

        let sink = collected.clone();
        let rule_fn = lua
            .create_function(move |lua, name: Value| {
                let name = match name {
                    Value::String(s)
                        if !s.to_str()?.is_empty() && s.to_str()?.chars().all(ALLOWED_NAME) =>
                    {
                        s.to_str()?.to_string()
                    }
                    _ => {
                        return Err(err_at(
                            lua,
                            "usage: rule \"name\" { ... } (names: letters, digits, - _ .)",
                        ));
                    }
                };
                let sink = sink.clone();
                lua.create_function(move |lua, spec: Value| {
                    let Value::Table(spec) = spec else {
                        return Err(err_at(lua, format!("rule '{name}': expected a table")));
                    };
                    if sink.borrow().iter().any(|r| r.name == name) {
                        return Err(err_at(lua, format!("rule '{name}' is defined twice")));
                    }
                    let rule = parse_rule(lua, name.clone(), spec)?;
                    sink.borrow_mut().push(rule);
                    Ok(())
                })
            })
            .map_err(le)?;
        lua.globals().set("rule", rule_fn).map_err(le)?;

        // require("name") loads name.lua from the rule directories, highest
        // priority first, once.
        let dirs = lib_dirs.to_vec();
        let cache: Rc<RefCell<HashMap<String, Value>>> = Rc::default();
        let require = lua
            .create_function(move |lua, name: String| {
                if name.is_empty() || !name.chars().all(ALLOWED_NAME) || name.starts_with('.') {
                    return Err(err_at(lua, format!("bad module name '{name}'")));
                }
                if let Some(v) = cache.borrow().get(&name) {
                    return Ok(v.clone());
                }
                let file = format!("{name}.lua");
                let path = dirs
                    .iter()
                    .map(|d| d.join(&file))
                    .find(|p| p.is_file())
                    .ok_or_else(|| err_at(lua, format!("module '{name}' not found")))?;
                let code =
                    fs::read(&path).map_err(|e| err_at(lua, format!("{}: {e}", path.display())))?;
                let v: Value = lua
                    .load(code)
                    .set_name(format!("@{}", path.display()))
                    .eval()?;
                let v = if v.is_nil() { Value::Boolean(true) } else { v };
                cache.borrow_mut().insert(name, v.clone());
                Ok(v)
            })
            .map_err(le)?;
        lua.globals().set("require", require).map_err(le)?;

        let meta = lua.create_table().map_err(le)?;
        meta.set("__index", lua.globals()).map_err(le)?;
        // A broken file is reported and skipped as a whole; the others still
        // load, so one bad local rule cannot block GPU drivers in the installer.
        let mut errors = Vec::new();
        for f in files.iter().filter(|f| !f.masked) {
            let before = collected.borrow().len();
            let result = fs::read(&f.path)
                .map_err(|e| format!("{}: {e}", f.path.display()))
                .and_then(|code| {
                    let env = lua.create_table().map_err(le)?;
                    env.set_metatable(Some(meta.clone())).map_err(le)?;
                    lua.load(code)
                        .set_name(format!("@{}", f.path.display()))
                        .set_environment(env)
                        .exec()
                        .map_err(le)
                });
            if let Err(e) = result {
                collected.borrow_mut().truncate(before);
                errors.push(e);
            }
        }
        self.rules = collected.take();
        if errors.is_empty() {
            Ok(())
        } else {
            Err(errors.join("\n"))
        }
    }

    fn hw_table(&mut self) -> mlua::Result<Table> {
        if let Some(t) = &self.hw_table {
            return Ok(t.clone());
        }
        let lua = &self.lua;
        let t = lua.create_table()?;
        let hw = &self.hw;

        t.set("arch", hw.arch())?;
        let cpu = hw.cpu();
        let c = lua.create_table()?;
        c.set("vendor", cpu.vendor)?;
        c.set("family", cpu.family)?;
        c.set("model", cpu.model)?;
        t.set("cpu", c)?;

        let h = hw.clone();
        t.set(
            "pci",
            lua.create_function(move |lua, specs: Variadic<String>| {
                for spec in specs.iter() {
                    for id in h.pci_devices() {
                        if hw::pci_spec_matches(spec, id).map_err(|e| err_at(lua, e))? {
                            return Ok(true);
                        }
                    }
                }
                Ok(false)
            })?,
        )?;
        let h = hw.clone();
        t.set(
            "modalias",
            lua.create_function(move |_, pats: Variadic<String>| {
                Ok(pats
                    .iter()
                    .any(|p| h.devices().iter().any(|d| hw::glob_match(p, d))))
            })?,
        )?;
        let h = hw.clone();
        t.set(
            "dmi",
            lua.create_function(move |_, field: String| Ok(h.dmi(&field)))?,
        )?;
        t.set(
            "glob",
            lua.create_function(|_, (value, pats): (Option<String>, Variadic<String>)| {
                Ok(value.is_some_and(|v| pats.iter().any(|p| hw::glob_match(p, &v))))
            })?,
        )?;
        let h = hw.clone();
        t.set(
            "battery",
            lua.create_function(move |_, ()| Ok(h.battery()))?,
        )?;
        let h = hw.clone();
        t.set(
            "chassis",
            lua.create_function(move |_, ()| Ok(h.chassis()))?,
        )?;
        let h = hw.clone();
        t.set(
            "compatible",
            lua.create_function(move |_, pats: Variadic<String>| {
                Ok(pats
                    .iter()
                    .any(|p| h.compatible().iter().any(|c| hw::glob_match(p, c))))
            })?,
        )?;
        let h = hw.clone();
        t.set(
            "exists",
            lua.create_function(move |lua, path: String| {
                if !path.starts_with('/') {
                    return Err(err_at(lua, format!("hw.exists: '{path}' is not absolute")));
                }
                Ok(h.exists(&path))
            })?,
        )?;
        let h = hw.clone();
        t.set(
            "read",
            lua.create_function(move |lua, path: String| {
                if !path.starts_with('/') {
                    return Err(err_at(lua, format!("hw.read: '{path}' is not absolute")));
                }
                Ok(hw::read_trimmed(&h.target_path(&path)))
            })?,
        )?;
        let p = self.packages.clone();
        t.set(
            "installed",
            lua.create_function(move |_, names: Variadic<String>| {
                Ok(names.iter().any(|n| p.installed(n)))
            })?,
        )?;
        let m = self.matched.clone();
        let names: Vec<String> = self.rules.iter().map(|r| r.name.clone()).collect();
        t.set(
            "matched",
            lua.create_function(move |lua, name: String| match m.borrow().get(&name) {
                Some(v) => Ok(*v),
                None if names.contains(&name) => Err(err_at(
                    lua,
                    format!("hw.matched: rule '{name}' is not defined before this one"),
                )),
                None => Err(err_at(lua, format!("hw.matched: no rule named '{name}'"))),
            })?,
        )?;
        self.hw_table = Some(t.clone());
        Ok(t)
    }

    /// Evaluate rule `i`. Rules must be evaluated in order for hw.matched().
    pub fn evaluate(&mut self, i: usize) -> Verdict {
        let verdict = self.evaluate_inner(i);
        let name = self.rules[i].name.clone();
        self.matched
            .borrow_mut()
            .insert(name, verdict == Verdict::Match);
        verdict
    }

    fn evaluate_inner(&mut self, i: usize) -> Verdict {
        let hw = self.hw.clone();
        let rule = &self.rules[i];
        let udev = hw.event.is_some();
        if udev && !rule.is_device_rule() {
            return Verdict::Skip("(not a device rule)".into());
        }
        if !rule.arch.is_empty() && !rule.arch.iter().any(|a| hw::glob_match(a, hw.arch())) {
            return Verdict::Skip("arch".into());
        }
        let any_glob = |pats: &[String], value: Option<&str>| {
            value.is_some_and(|v| pats.iter().any(|p| hw::glob_match(p, v)))
        };
        let cpu = hw.cpu();
        if !rule.cpu.is_empty() && !any_glob(&rule.cpu, cpu.vendor) {
            return Verdict::Skip("cpu".into());
        }
        if !rule.cpu_model.is_empty()
            && !cpu.model.is_some_and(|m| {
                rule.cpu_model
                    .iter()
                    .any(|(lo, hi)| (*lo..=*hi).contains(&m))
            })
        {
            return Verdict::Skip("cpu_model".into());
        }
        if rule.battery.is_some_and(|b| b != hw.battery()) {
            return Verdict::Skip("battery".into());
        }
        if !rule.chassis.is_empty()
            && !rule.chassis.iter().any(|c| match c {
                Chassis::Name(n) => hw.chassis() == Some(*n),
                Chassis::Type(t) => hw.chassis_type() == Some(*t),
            })
        {
            return Verdict::Skip("chassis".into());
        }
        if !rule.vendor.is_empty() && !any_glob(&rule.vendor, hw.dmi("sys_vendor").as_deref()) {
            return Verdict::Skip("vendor".into());
        }
        if !rule.product.is_empty()
            && !any_glob(&rule.product, hw.dmi("product_name").as_deref())
            && !any_glob(&rule.product, hw.dmi("product_family").as_deref())
        {
            return Verdict::Skip("product".into());
        }
        if !rule.compatible.is_empty()
            && !hw
                .compatible()
                .iter()
                .any(|c| any_glob(&rule.compatible, Some(c)))
        {
            return Verdict::Skip("compatible".into());
        }
        // Device triggers: in udev mode only the event's device counts.
        let event: Vec<String> = hw.event.iter().cloned().collect();
        let devices: &[String] = if udev { &event } else { hw.devices() };
        if !rule.pci.is_empty() {
            let ids: Vec<hw::PciId> = devices
                .iter()
                .filter_map(|d| hw::parse_pci_alias(d))
                .collect();
            let hit = rule.pci.iter().any(|s| {
                ids.iter()
                    .any(|id| hw::pci_spec_matches(s, id).unwrap_or(false))
            });
            if !hit {
                return Verdict::Skip("pci".into());
            }
        }
        if !rule.modalias.is_empty()
            && !rule
                .modalias
                .iter()
                .any(|p| devices.iter().any(|d| hw::glob_match(p, d)))
        {
            return Verdict::Skip("modalias".into());
        }
        let Some(when) = rule.when.clone() else {
            return Verdict::Match;
        };
        let t = match self.hw_table() {
            Ok(t) => t,
            Err(e) => return Verdict::Error(describe(&e)),
        };
        match when.call::<Value>(t) {
            Ok(Value::Boolean(true)) => Verdict::Match,
            Ok(Value::Boolean(false) | Value::Nil) => Verdict::Skip("when".into()),
            Ok(other) => Verdict::Error(format!(
                "{}: 'when' returned {}, not a boolean",
                self.rules[i].origin,
                other.type_name()
            )),
            Err(e) => Verdict::Error(describe(&e)),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::paths::Paths;

    fn tmp(tag: &str) -> PathBuf {
        let d = std::env::temp_dir().join(format!("hwdetect-{tag}-{}", std::process::id()));
        let _ = fs::remove_dir_all(&d);
        fs::create_dir_all(&d).unwrap();
        d
    }

    fn engine(code: &str) -> Result<Engine, String> {
        let dir = tmp(&format!("eng{}", code.len()));
        fs::write(dir.join("10-t.hw.lua"), code).unwrap();
        let paths = Paths::new("/", dir.to_str().unwrap()).unwrap();
        let mut e = Engine::new(
            Rc::new(Hardware::new(paths.clone(), None)),
            Rc::new(Packages::new(paths)),
        )?;
        let r = e.load(
            &discover(std::slice::from_ref(&dir)),
            std::slice::from_ref(&dir),
        );
        fs::remove_dir_all(&dir).unwrap();
        r.map(|_| e)
    }

    #[test]
    fn discovery_overrides_and_masks() {
        let (a, b) = (tmp("etc"), tmp("usr"));
        fs::write(b.join("10-gpu.hw.lua"), "x").unwrap();
        fs::write(b.join("20-intel.hw.lua"), "x").unwrap();
        fs::write(b.join("helper.lua"), "x").unwrap();
        fs::write(a.join("05-local.hw.lua"), "x").unwrap();
        std::os::unix::fs::symlink("/dev/null", a.join("20-intel.hw.lua")).unwrap();
        fs::write(a.join("10-gpu.hw.lua"), "y").unwrap();
        let files = discover(&[a.clone(), b.clone()]);
        let names: Vec<_> = files.iter().map(|f| f.name.as_str()).collect();
        assert_eq!(
            names,
            ["05-local.hw.lua", "10-gpu.hw.lua", "20-intel.hw.lua"]
        );
        assert_eq!(files[1].path, a.join("10-gpu.hw.lua"));
        assert_eq!(files[1].overridden, [b.join("10-gpu.hw.lua")]);
        assert!(files[2].masked && !files[1].masked);
        fs::remove_dir_all(a).unwrap();
        fs::remove_dir_all(b).unwrap();
    }

    #[test]
    fn load_errors_carry_location() {
        let e =
            engine("rule 'a' { packages = {'x'} }\nrule 'b' {\n  bogus = 1, packages = {'y'} }\n")
                .err()
                .unwrap();
        assert!(
            e.contains("10-t.hw.lua:2:") && e.contains("unknown key 'bogus'"),
            "{e}"
        );
        let e = engine("rule 'a' { pci = '10de' , packages = 'x' }")
            .err()
            .unwrap();
        assert!(e.contains("bad PCI spec"), "{e}");
        let e = engine("rule 'a' { description = 'x' }").err().unwrap();
        assert!(e.contains("no packages"), "{e}");
        let e = engine("rule 'a' { files = {{ path = '/usr/bin/evil', content = '' }} }")
            .err()
            .unwrap();
        assert!(e.contains("refusing"), "{e}");
        let e = engine("rule 'a' { files = {{ path = '/etc/udev/rules.d/../x', content = '' }} }")
            .err()
            .unwrap();
        assert!(e.contains("refusing"), "{e}");
        let e = engine("rule 'a' { packages = 'x' }\nrule 'a' { packages = 'y' }")
            .err()
            .unwrap();
        assert!(e.contains("defined twice"), "{e}");
        let e = engine("io.open('/etc/passwd')").err().unwrap();
        assert!(e.contains("io"), "{e}");
    }

    #[test]
    fn evaluation_order_and_errors() {
        let mut e = engine(
            "rule 'a' { when = function(hw) return hw.matched('b') end, packages = 'x' }\n\
             rule 'b' { packages = 'y' }\n\
             rule 'c' { when = function(hw) return not hw.matched('b') end, packages = 'z' }\n\
             rule 'd' { when = function(hw) return 1 end, packages = 'z' }\n\
             rule 'e' { arch = 'sparc*', packages = 'z' }\n\
             rule 'f' { files = {{ path = '/etc/modprobe.d/x.conf', content = 'options x y=1\\n', mode = '0600' }} }",
        )
        .unwrap();
        assert!(matches!(e.evaluate(0), Verdict::Error(m) if m.contains("not defined before")));
        assert_eq!(e.evaluate(1), Verdict::Match);
        assert_eq!(e.evaluate(2), Verdict::Skip("when".into()));
        assert!(matches!(e.evaluate(3), Verdict::Error(m) if m.contains("not a boolean")));
        assert_eq!(e.evaluate(4), Verdict::Skip("arch".into()));
        assert_eq!(e.rules[5].files[0].mode, 0o600);
    }
}
