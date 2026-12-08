#![forbid(unsafe_code)]
//! SigmaOS-systemd-targets — target unit CLI.
//!
//! Commands:
//!   default               systemctl get-default
//!   list                  live target units
//!   files                 .target unit files found
//!   show <target>         parsed deps + install info
//!   pulls <target>        units pulled in (static + .wants/.requires)
//!   deps <target>         all dep kinds
//!   isolate <target>      check AllowIsolate
//!   parse <file>          parse a unit file
//!
//! Env: SIGMAOS_SYSTEMCTL, SIGMAOS_UNIT_DIRS.

use std::process::ExitCode;

use systemd_targets::{
    all_targets, get_default, list_targets_live, load_target, parse_target_unit, resolve_pulls,
    symlink_deps, DepKind,
};

fn fail(msg: impl std::fmt::Display) -> ExitCode {
    eprintln!("sigmaos-systemd-targets: {msg}");
    ExitCode::from(1)
}

fn usage() -> ExitCode {
    eprintln!(
        "usage: sigmaos-systemd-targets <default|list|files|show|pulls|deps|isolate|parse> ..."
    );
    ExitCode::from(2)
}

fn kind_name(k: DepKind) -> &'static str {
    match k {
        DepKind::Wants => "wants",
        DepKind::Requires => "requires",
        DepKind::BindsTo => "bindsto",
        DepKind::PartOf => "partof",
        DepKind::Conflicts => "conflicts",
        DepKind::After => "after",
        DepKind::Before => "before",
    }
}

fn main() -> ExitCode {
    let args: Vec<String> = std::env::args().skip(1).collect();
    let Some(cmd) = args.first() else {
        return usage();
    };
    match cmd.as_str() {
        "default" => match get_default() {
            Ok(d) => {
                println!("{d}");
                ExitCode::SUCCESS
            }
            Err(e) => fail(e),
        },
        "list" => match list_targets_live() {
            Ok(v) => {
                for (u, s, d) in v {
                    println!("{u}\t{s}\t{d}");
                }
                ExitCode::SUCCESS
            }
            Err(e) => fail(e),
        },
        "files" => {
            for (n, t) in all_targets() {
                println!(
                    "{n}\t{}\tpulls={} isolate={}",
                    t.description,
                    t.pulls_in().len(),
                    t.isolatable()
                );
            }
            ExitCode::SUCCESS
        }
        "show" => {
            let Some(n) = args.get(1) else { return usage() };
            match load_target(n) {
                Ok(t) => {
                    println!("name: {}", t.name);
                    println!("description: {}", t.description);
                    println!("allow_isolate: {}", t.isolatable());
                    println!("default_dependencies: {}", t.default_dependencies);
                    println!("wanted_by: {:?}", t.wanted_by);
                    println!("required_by: {:?}", t.required_by);
                    println!("upheld_by: {:?}", t.upheld_by);
                    for d in &t.deps {
                        println!(
                            "  {} {}{}",
                            kind_name(d.kind),
                            if d.negated { "!" } else { "" },
                            d.unit
                        );
                    }
                    ExitCode::SUCCESS
                }
                Err(e) => fail(e),
            }
        }
        "pulls" => {
            let Some(n) = args.get(1) else { return usage() };
            match resolve_pulls(n) {
                Ok(v) => {
                    for u in v {
                        println!("{u}");
                    }
                    ExitCode::SUCCESS
                }
                Err(e) => fail(e),
            }
        }
        "deps" => {
            let Some(n) = args.get(1) else { return usage() };
            match load_target(n) {
                Ok(t) => {
                    for d in &t.deps {
                        println!(
                            "{}\t{}{}",
                            kind_name(d.kind),
                            if d.negated { "!" } else { "" },
                            d.unit
                        );
                    }
                    for (u, k) in symlink_deps(n) {
                        println!("{}\tsymlink:{}", kind_name(k), u);
                    }
                    ExitCode::SUCCESS
                }
                Err(e) => fail(e),
            }
        }
        "isolate" => {
            let Some(n) = args.get(1) else { return usage() };
            match load_target(n) {
                Ok(t) => {
                    println!("{}", t.isolatable());
                    ExitCode::SUCCESS
                }
                Err(e) => fail(e),
            }
        }
        "parse" => {
            let Some(f) = args.get(1) else { return usage() };
            match std::fs::read_to_string(f) {
                Ok(text) => {
                    let name = std::path::Path::new(f)
                        .file_stem()
                        .and_then(|s| s.to_str())
                        .unwrap_or("target");
                    let t = parse_target_unit(name, &text);
                    println!(
                        "{} pulls={} isolate={}",
                        t.name,
                        t.pulls_in().len(),
                        t.isolatable()
                    );
                    ExitCode::SUCCESS
                }
                Err(e) => fail(e),
            }
        }
        _ => usage(),
    }
}
