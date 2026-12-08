#![forbid(unsafe_code)]
// SPDX-License-Identifier: GPL-3.0-or-later
//! SigmaOS-systemd-targets: systemd .target unit management.
//!
//! - `.target` unit parser: [Unit] Wants/Requires/BindsTo/PartOf/
//!   Conflicts/After/Before + negations, [Install] WantedBy/
//!   RequiredBy/UpheldBy/Also, AllowIsolate, DefaultDependencies.
//! - Target dependency resolution: static deps from unit files +
//!   `.wants/`/`.requires/` symlink dirs.
//! - systemctl backend: get-default, list-units --type=target,
//!   show properties.
//!
//! Env: `SIGMAOS_SYSTEMCTL`, `SIGMAOS_UNIT_DIRS`.

use std::collections::BTreeSet;
use std::io;
use std::path::PathBuf;
use std::process::Command;

fn systemctl_bin() -> String {
    std::env::var("SIGMAOS_SYSTEMCTL").unwrap_or_else(|_| "systemctl".into())
}

fn unit_dirs() -> Vec<PathBuf> {
    if let Ok(v) = std::env::var("SIGMAOS_UNIT_DIRS") {
        return v.split(':').map(PathBuf::from).collect();
    }
    [
        "/etc/systemd/system",
        "/run/systemd/system",
        "/usr/lib/systemd/system",
        "/lib/systemd/system",
    ]
    .iter()
    .map(PathBuf::from)
    .collect()
}

/// Dependency kinds that pull units INTO a target.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
pub enum DepKind {
    /// Wants= — weak dep.
    Wants,
    /// Requires= — strong dep.
    Requires,
    /// BindsTo= — bound lifecycle.
    BindsTo,
    /// PartOf= — stop/restart propagation.
    PartOf,
    /// Conflicts= — can't run together.
    Conflicts,
    /// After=/Before= — ordering only.
    After,
    /// Before= — ordering only.
    Before,
}

/// A dependency entry: unit name + optional negation.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Dep {
    /// Target unit name.
    pub unit: String,
    /// Kind of dependency.
    pub kind: DepKind,
    /// `!` negation prefix (ignore failures).
    pub negated: bool,
}

/// A parsed .target unit.
#[derive(Debug, Clone, Default)]
pub struct TargetUnit {
    /// Unit name (stem).
    pub name: String,
    /// Description=.
    pub description: String,
    /// Dependencies ([Unit] section).
    pub deps: Vec<Dep>,
    /// [Install] WantedBy= targets.
    pub wanted_by: Vec<String>,
    /// [Install] RequiredBy= targets.
    pub required_by: Vec<String>,
    /// [Install] UpheldBy= targets.
    pub upheld_by: Vec<String>,
    /// AllowIsolate=.
    pub allow_isolate: bool,
    /// DefaultDependencies= (default yes).
    pub default_dependencies: bool,
}

impl TargetUnit {
    /// Units this target wants/requires (pull-in deps only).
    pub fn pulls_in(&self) -> Vec<&Dep> {
        self.deps
            .iter()
            .filter(|d| {
                matches!(
                    d.kind,
                    DepKind::Wants | DepKind::Requires | DepKind::BindsTo
                )
            })
            .collect()
    }
    /// Whether isolatable.
    pub fn isolatable(&self) -> bool {
        self.allow_isolate
    }
}

/// Parse dep list value: space-separated units, `!` prefix = negation,
/// `.service` suffix optional (bare name → keep as-is; systemd defaults
/// to .service for non-suffixed in most contexts, but for targets the
/// dep is typically already suffixed).
pub fn parse_deps(kind: DepKind, value: &str) -> Vec<Dep> {
    let mut out = Vec::new();
    for tok in value.split_whitespace() {
        if tok.is_empty() {
            continue;
        }
        let (negated, unit) = if let Some(rest) = tok.strip_prefix('!') {
            (true, rest)
        } else {
            (false, tok)
        };
        if !unit.is_empty() {
            out.push(Dep {
                unit: unit.to_string(),
                kind,
                negated,
            });
        }
    }
    out
}

/// Parse a .target unit file.
pub fn parse_target_unit(name: &str, text: &str) -> TargetUnit {
    let mut t = TargetUnit {
        name: name.to_string(),
        default_dependencies: true,
        ..Default::default()
    };
    let mut section = String::new();
    let mut pending_key = String::new();
    let mut pending_val = String::new();

    let apply = |t: &mut TargetUnit, key: &str, val: &str, section: &str| match (section, key) {
        ("Unit", "Description") => t.description = val.to_string(),
        ("Unit", "Wants") => t.deps.extend(parse_deps(DepKind::Wants, val)),
        ("Unit", "Requires") => t.deps.extend(parse_deps(DepKind::Requires, val)),
        ("Unit", "BindsTo") => t.deps.extend(parse_deps(DepKind::BindsTo, val)),
        ("Unit", "PartOf") => t.deps.extend(parse_deps(DepKind::PartOf, val)),
        ("Unit", "Conflicts") => t.deps.extend(parse_deps(DepKind::Conflicts, val)),
        ("Unit", "After") => t.deps.extend(parse_deps(DepKind::After, val)),
        ("Unit", "Before") => t.deps.extend(parse_deps(DepKind::Before, val)),
        ("Install", "WantedBy") => t.wanted_by.extend(val.split_whitespace().map(String::from)),
        ("Install", "RequiredBy") => t
            .required_by
            .extend(val.split_whitespace().map(String::from)),
        ("Install", "UpheldBy") => t.upheld_by.extend(val.split_whitespace().map(String::from)),
        ("Unit", "AllowIsolate") => t.allow_isolate = matches!(val, "yes" | "true" | "1"),
        (_, "DefaultDependencies") => t.default_dependencies = !matches!(val, "no" | "false" | "0"),
        _ => {}
    };

    for raw in text.lines() {
        let line = raw.trim_end();
        let s = line.trim();
        if s.starts_with('[') {
            section = s.trim_matches(|c| c == '[' || c == ']').to_string();
            pending_key.clear();
            pending_val.clear();
            continue;
        }
        if s.starts_with('#') || s.starts_with(';') || s.is_empty() {
            continue;
        }
        // continuation
        if !pending_key.is_empty() {
            let cont = s.trim_end_matches('\\').trim();
            if s.ends_with('\\') {
                pending_val.push(' ');
                pending_val.push_str(cont);
                continue;
            } else {
                pending_val.push(' ');
                pending_val.push_str(cont);
                apply(&mut t, &pending_key, &pending_val, &section);
                pending_key.clear();
                pending_val.clear();
                continue;
            }
        }
        let Some(eq) = s.find('=') else { continue };
        let k = s[..eq].trim().to_string();
        let v = s[eq + 1..].trim().to_string();
        if v.ends_with('\\') && !v.ends_with("\\\\") {
            pending_key = k;
            pending_val = v.trim_end_matches('\\').trim().to_string();
        } else {
            apply(&mut t, &k, &v, &section);
        }
    }
    if !pending_key.is_empty() {
        apply(&mut t, &pending_key, &pending_val, &section);
    }
    t
}

/// Find unit file by name across dirs (first wins).
pub fn find_unit_file(name: &str) -> Option<PathBuf> {
    let fname = if name.contains('.') {
        name.to_string()
    } else {
        format!("{name}.target")
    };
    for dir in unit_dirs() {
        let p = dir.join(&fname);
        if p.exists() {
            return Some(p);
        }
    }
    None
}

/// Load a .target unit (or any unit — parser is generic).
pub fn load_target(name_or_path: &str) -> io::Result<TargetUnit> {
    let text = if PathBuf::from(name_or_path).exists() {
        std::fs::read_to_string(name_or_path)?
    } else {
        let p = find_unit_file(name_or_path).ok_or_else(|| {
            io::Error::new(
                io::ErrorKind::NotFound,
                format!("unit {name_or_path} not found"),
            )
        })?;
        std::fs::read_to_string(p)?
    };
    let stem = PathBuf::from(name_or_path)
        .file_stem()
        .and_then(|s| s.to_str())
        .unwrap_or(name_or_path)
        .trim_end_matches(".target")
        .to_string();
    Ok(parse_target_unit(&stem, &text))
}

/// Units pulled in via .wants/.requires symlink dirs for a target.
/// e.g. multi-user.target.wants/foo.service → dep.
pub fn symlink_deps(target_name: &str) -> Vec<(String, DepKind)> {
    let stem = target_name.trim_end_matches(".target");
    let mut out = Vec::new();
    for dir in unit_dirs() {
        for (suffix, kind) in [(".wants", DepKind::Wants), (".requires", DepKind::Requires)] {
            let d = dir.join(format!("{stem}.target{suffix}"));
            if let Ok(rd) = std::fs::read_dir(&d) {
                for e in rd.flatten() {
                    let n = e.file_name().to_string_lossy().to_string();
                    out.push((n, kind));
                }
            }
        }
    }
    out.sort();
    out.dedup();
    out
}

/// All units a target pulls in: static Wants/Requires/BindsTo deps
/// (from unit file) + .wants/.requires symlinks.
pub fn resolve_pulls(target_name: &str) -> io::Result<Vec<String>> {
    let mut units: BTreeSet<String> = BTreeSet::new();
    if let Ok(t) = load_target(target_name) {
        for d in t.pulls_in() {
            units.insert(d.unit.clone());
        }
    }
    for (n, _) in symlink_deps(target_name) {
        units.insert(n);
    }
    Ok(units.into_iter().collect())
}

/// `systemctl get-default` → default target name.
pub fn get_default() -> io::Result<String> {
    let out = Command::new(systemctl_bin())
        .args(["get-default", "--no-pager"])
        .output()?;
    if !out.status.success() {
        return Err(io::Error::other("systemctl get-default failed"));
    }
    Ok(String::from_utf8_lossy(&out.stdout).trim().to_string())
}

/// `systemctl list-units --type=target` rows.
pub fn list_targets_live() -> io::Result<Vec<(String, String, String)>> {
    let out = Command::new(systemctl_bin())
        .args([
            "list-units",
            "--type=target",
            "--all",
            "--no-pager",
            "--no-legend",
            "--plain",
        ])
        .output()?;
    if !out.status.success() {
        return Ok(Vec::new());
    }
    let mut v = Vec::new();
    for line in String::from_utf8_lossy(&out.stdout).lines() {
        let t = line.trim().trim_start_matches('●').trim_start();
        let parts: Vec<&str> = t.split_whitespace().collect();
        if parts.len() >= 4 {
            v.push((
                parts[0].to_string(),
                parts[2].to_string(),
                parts[3..].join(" "),
            ));
        }
    }
    Ok(v)
}

/// All .target unit files found.
pub fn all_targets() -> Vec<(String, TargetUnit)> {
    let mut out = Vec::new();
    for dir in unit_dirs() {
        if let Ok(rd) = std::fs::read_dir(&dir) {
            for e in rd.flatten() {
                let p = e.path();
                if p.extension().and_then(|s| s.to_str()) == Some("target") {
                    let stem = p
                        .file_stem()
                        .and_then(|s| s.to_str())
                        .unwrap_or("")
                        .to_string();
                    if let Ok(t) = load_target(&p.to_string_lossy()) {
                        out.push((stem, t));
                    }
                }
            }
        }
    }
    let mut seen = BTreeSet::new();
    out.retain(|(n, _)| seen.insert(n.clone()));
    out.sort_by(|a, b| a.0.cmp(&b.0));
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parse_deps_negation() {
        let d = parse_deps(DepKind::Wants, "foo.service !bar.service baz.timer");
        assert_eq!(d.len(), 3);
        assert!(!d[0].negated);
        assert!(d[1].negated);
        assert_eq!(d[1].unit, "bar.service");
    }

    #[test]
    fn parse_target() {
        let text = "[Unit]\nDescription=Multi-User\nWants=foo.service\nRequires=dbus.service\nAfter=network.target\nConflicts=single.target\nAllowIsolate=yes\n[Install]\nWantedBy=multi-user.target\n";
        let t = parse_target_unit("multi-user", text);
        assert_eq!(t.description, "Multi-User");
        assert_eq!(t.pulls_in().len(), 2);
        assert!(t.isolatable());
        assert_eq!(t.wanted_by, vec!["multi-user.target"]);
        assert!(t.default_dependencies);
    }

    #[test]
    fn continuation() {
        let text = "[Unit]\nWants=foo.service \\\n  bar.service\n";
        let t = parse_target_unit("x", text);
        assert_eq!(t.pulls_in().len(), 2);
    }

    #[test]
    fn live_default() {
        if Command::new("systemctl").arg("--version").output().is_err() {
            return;
        }
        if let Ok(d) = get_default() {
            eprintln!("default target: {d}");
        }
        let targets = list_targets_live().unwrap();
        eprintln!("{} live targets", targets.len());
        let files = all_targets();
        eprintln!("{} .target files", files.len());
        for (n, t) in files.iter().take(5) {
            eprintln!(
                "  {n}: {} pulls, isolate={}",
                t.pulls_in().len(),
                t.isolatable()
            );
        }
        if let Ok(pulls) = resolve_pulls("multi-user.target") {
            eprintln!("multi-user pulls {} units", pulls.len());
        }
    }
}
