//! SigmaOS-initramfs-tools — CLI over the persistent tools store.
//!
//! Commands:
//!   tool add <id> <name> [kind] [detail]
//!   tool list
//!   event add <id> <subject> [detail] [timestamp]
//!   event list
//!   stats
//!
//! Store location: `--store PATH`, `$SIGMAOS_INITRAMFS_TOOLS_STORE`, else
//! `$XDG_STATE_HOME/sigmaos/initramfs-tools.db` (default `~/.local/state/...`).

use std::path::PathBuf;
use std::process::ExitCode;
use std::time::{SystemTime, UNIX_EPOCH};

use initramfs_tools::mkinitramfs::{parse_initramfs_conf, parse_modules_file, MkInitramfs};
use initramfs_tools::{Event, InitramfsTools, Tools};
use sigmaos_initramfs::pack::Compression;

fn fail(msg: impl std::fmt::Display) -> ExitCode {
    eprintln!("initramfs-tools: {msg}");
    ExitCode::FAILURE
}

fn usage() -> ! {
    eprintln!(
        "usage: initramfs-tools [--store PATH] <command>\n\
         \n\
         commands:\n\
         \x20 tool add <id> <name> [kind] [detail]\n\
         \x20 tool list\n\
         \x20 event add <id> <subject> [detail] [timestamp]\n\
         \x20 event list\n\
         \x20 stats"
    );
    std::process::exit(2);
}

fn store_path(args: &[String]) -> Result<(PathBuf, Vec<String>), ExitCode> {
    let mut path = std::env::var("SIGMAOS_INITRAMFS_TOOLS_STORE")
        .map(PathBuf::from)
        .ok()
        .or_else(|| {
            std::env::var("XDG_STATE_HOME")
                .ok()
                .map(|d| PathBuf::from(d).join("sigmaos/initramfs-tools.db"))
        })
        .or_else(|| {
            std::env::var("HOME")
                .ok()
                .map(|h| PathBuf::from(h).join(".local/state/sigmaos/initramfs-tools.db"))
        })
        .unwrap_or_else(|| PathBuf::from("initramfs-tools.db"));
    let mut rest = Vec::new();
    let mut it = args.iter();
    while let Some(a) = it.next() {
        if a == "--store" {
            match it.next() {
                Some(p) => path = PathBuf::from(p),
                None => return Err(fail("--store requires a path")),
            }
        } else {
            rest.push(a.clone());
        }
    }
    Ok((path, rest))
}

fn now() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_secs())
        .unwrap_or(0)
}

fn main() -> ExitCode {
    let args: Vec<String> = std::env::args().skip(1).collect();
    if args.iter().any(|a| a == "--help" || a == "-h") {
        usage();
    }
    let (path, rest) = match store_path(&args) {
        Ok(v) => v,
        Err(code) => return code,
    };
    // mkinitramfs builds real images and doesn't touch the tools store.
    if rest.first().map(String::as_str) == Some("mkinitramfs") {
        return mkinitramfs_cmd(&rest[1..]);
    }
    let mut store = match InitramfsTools::load_from(&path) {
        Ok(s) => s,
        Err(e) => return fail(format!("cannot load {}: {e}", path.display())),
    };
    let (cmd, rest) = match rest.split_first() {
        Some((c, sub)) => (c.as_str(), sub),
        None => usage(),
    };

    let mut dirty = false;
    match cmd {
        "tool" => match rest.first().map(String::as_str) {
            Some("add") => {
                let (id, name) = match (rest.get(1), rest.get(2)) {
                    (Some(i), Some(n)) => (i.clone(), n.clone()),
                    _ => usage(),
                };
                let kind = rest.get(3).cloned().unwrap_or_else(|| "default".into());
                let detail = rest.get(4).cloned().unwrap_or_default();
                match store.add_tools(Tools {
                    id,
                    name,
                    kind,
                    detail,
                }) {
                    Ok(()) => dirty = true,
                    Err(e) => return fail(e),
                }
            }
            Some("list") => {
                for m in store.tools() {
                    println!("{}\t{}\t{}\t{}", m.id, m.name, m.kind, m.detail);
                }
            }
            _ => usage(),
        },
        "event" => match rest.first().map(String::as_str) {
            Some("add") => {
                let (id, subject) = match (rest.get(1), rest.get(2)) {
                    (Some(i), Some(s)) => (i.clone(), s.clone()),
                    _ => usage(),
                };
                let detail = rest.get(3).cloned().unwrap_or_default();
                let timestamp = match rest.get(4) {
                    Some(t) => match t.parse::<u64>() {
                        Ok(v) => v,
                        Err(_) => return fail(format!("invalid timestamp: {t}")),
                    },
                    None => now(),
                };
                match store.add_event(Event {
                    id,
                    subject,
                    detail,
                    timestamp,
                }) {
                    Ok(()) => dirty = true,
                    Err(e) => return fail(e),
                }
            }
            Some("list") => {
                for e in store.events() {
                    println!("{}\t{}\t{}\t{}", e.id, e.subject, e.timestamp, e.detail);
                }
            }
            _ => usage(),
        },
        "stats" => {
            println!("tools: {}", store.tools_count());
            println!("events: {}", store.event_count());
        }
        _ => usage(),
    }

    if dirty {
        if let Err(e) = store.save_to(&path) {
            return fail(format!("cannot save {}: {e}", path.display()));
        }
    }
    ExitCode::SUCCESS
}

/// `mkinitramfs <kver> <out> [options]` — build a real initramfs image.
fn mkinitramfs_cmd(args: &[String]) -> ExitCode {
    let mut positional = Vec::new();
    let mut modules_dir = None;
    let mut modules = Vec::new();
    let mut all = false;
    let mut hook_dirs: Vec<PathBuf> = Vec::new();
    let mut init = None;
    let mut conf = None;
    let mut modules_file = None;
    let mut compress = None;

    let mut i = 0;
    while i < args.len() {
        let a = args[i].clone();
        macro_rules! take {
            () => {{
                i += 1;
                match args.get(i) {
                    Some(v) => v.clone(),
                    None => return fail(format!("{a} requires a value")),
                }
            }};
        }
        match a.as_str() {
            "--modules-dir" => modules_dir = Some(PathBuf::from(take!())),
            "--module" | "-m" => modules.push(take!()),
            "--all" => all = true,
            "--hook-dir" => hook_dirs.push(PathBuf::from(take!())),
            "--init" => init = Some(PathBuf::from(take!())),
            "--conf" => conf = Some(PathBuf::from(take!())),
            "--modules-file" => modules_file = Some(PathBuf::from(take!())),
            "--compress" => compress = Some(take!()),
            _ if a.starts_with('-') => return fail(format!("unknown option: {a}")),
            _ => positional.push(a),
        }
        i += 1;
    }

    let (kver, out) = match positional.as_slice() {
        [k, o] => (k.clone(), PathBuf::from(o)),
        _ => {
            eprintln!(
                "usage: initramfs-tools mkinitramfs <kver> <out> \
                 [--modules-dir DIR] [--module NAME]... [--all] \
                 [--hook-dir DIR]... [--init PATH] [--conf FILE] \
                 [--modules-file FILE] [--compress none|gzip|zstd]"
            );
            return ExitCode::from(2);
        }
    };

    // initramfs.conf supplies MODULES/COMPRESS defaults.
    let (mut mode, mut comp) = ("most".to_string(), "gzip".to_string());
    if let Some(c) = &conf {
        match std::fs::read_to_string(c) {
            Ok(t) => (mode, comp) = parse_initramfs_conf(&t),
            Err(e) => return fail(format!("cannot read {}: {e}", c.display())),
        }
    }
    if let Some(c) = &compress {
        comp = c.clone();
    }
    let compression: Compression = match comp.parse() {
        Ok(c) => c,
        Err(e) => return fail(e),
    };

    let modules_dir = modules_dir.unwrap_or_else(|| PathBuf::from("/lib/modules").join(&kver));
    if let Some(mf) = &modules_file {
        match std::fs::read_to_string(mf) {
            Ok(t) => modules.extend(parse_modules_file(&t)),
            Err(e) => return fail(format!("cannot read {}: {e}", mf.display())),
        }
    }
    // MODULES=most ships everything only when no explicit module list
    // was given; --module/--modules-file always select list mode.
    let all_modules = all || (mode == "most" && modules.is_empty());
    if hook_dirs.is_empty() {
        hook_dirs = vec![
            PathBuf::from("/etc/initramfs-tools/hooks"),
            PathBuf::from("/usr/share/initramfs-tools/hooks"),
        ];
    }

    let build = MkInitramfs {
        modules_dir,
        kver: Some(kver),
        modules,
        all_modules,
        hook_dirs,
        init,
        files: vec![],
        out: out.clone(),
        compression,
    };
    match build.build() {
        Ok(report) => {
            println!(
                "wrote {} ({} entries, {} modules, {} missing, {} hooks)",
                report.image.display(),
                report.entries,
                report.modules.len(),
                report.missing.len(),
                report.hooks.len()
            );
            for m in &report.missing {
                eprintln!("warning: module not found on disk: {m}");
            }
            ExitCode::SUCCESS
        }
        Err(e) => fail(e.to_string()),
    }
}
