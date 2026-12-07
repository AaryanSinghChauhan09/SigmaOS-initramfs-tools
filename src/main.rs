//! SigmaOS-initramfs-tools — mkinitramfs CLI.
//!
//! Commands:
//!   mkinitramfs <kver> <out> [options]   build initramfs image
//!   conf <file>                           parse initramfs.conf
//!   modules <file>                        parse modules file list
//!
//! mkinitramfs options: --modules-dir DIR --module NAME... --all
//! --hook-dir DIR... --init PATH --conf FILE --modules-file FILE
//! --compress none|gzip|zstd

use std::path::PathBuf;
use std::process::ExitCode;

use initramfs_tools::mkinitramfs::{parse_initramfs_conf, parse_modules_file, MkInitramfs};
use sigmaos_initramfs::pack::Compression;

fn fail(msg: impl std::fmt::Display) -> ExitCode {
    eprintln!("initramfs-tools: {msg}");
    ExitCode::FAILURE
}

fn usage() -> ! {
    eprintln!(
        "usage: initramfs-tools <command>\n\
         \n\
         commands:\n\
         \x20 mkinitramfs <kver> <out> [options]\n\
         \x20 conf <file>                           parse initramfs.conf\n\
         \x20 modules <file>                        parse modules list"
    );
    std::process::exit(2);
}

fn main() -> ExitCode {
    let args: Vec<String> = std::env::args().skip(1).collect();
    if args.iter().any(|a| a == "--help" || a == "-h") {
        usage();
    }
    let Some(cmd) = args.first().map(String::as_str) else {
        usage()
    };
    match cmd {
        "mkinitramfs" => mkinitramfs_cmd(&args[1..]),
        "conf" => {
            let Some(f) = args.get(1) else { usage() };
            match std::fs::read_to_string(f) {
                Ok(t) => {
                    let (mode, comp) = parse_initramfs_conf(&t);
                    println!("MODULES={mode}");
                    println!("COMPRESS={comp}");
                    ExitCode::SUCCESS
                }
                Err(e) => fail(format!("cannot read {f}: {e}")),
            }
        }
        "modules" => {
            let Some(f) = args.get(1) else { usage() };
            match std::fs::read_to_string(f) {
                Ok(t) => {
                    for m in parse_modules_file(&t) {
                        println!("{m}");
                    }
                    ExitCode::SUCCESS
                }
                Err(e) => fail(format!("cannot read {f}: {e}")),
            }
        }
        _ => usage(),
    }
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
