//! initramfs-tools — Debian mkinitramfs/update-initramfs model.
//!
//! Faithful to Debian initramfs-tools conventions:
//! - `/etc/initramfs-tools/initramfs.conf` + `conf.d/*.conf` fragments
//!   (sh-sourced KEY=value files, later files override)
//! - hook scripts under `/usr/share/initramfs-tools/hooks/*.hook`
//!   and `/etc/initramfs-tools/hooks/*.hook` (executable, sourced
//!   with $1=version $2=destdir $3=stubdir $4=trustlevel)
//! - MODULES=most depmod-based module selection vs `MODULES=dep`
//!   explicit list; output `/boot/initrd.img-<kver>`
//! - `update-initramfs -c|-u|-d -k <ver>` lifecycle
//!
//! Backend dispatch retained for mkinitramfs/update-initramfs calls.
#![forbid(unsafe_code)]
use std::collections::BTreeMap;
use std::ffi::OsString;
use std::path::{Path, PathBuf};
use std::process::{Command, ExitStatus};

/// Locate a backend binary on PATH or in sbin dirs.
pub fn find_backend(name: &str) -> Option<String> {
    let mut cands = vec![name.to_string()];
    for d in [
        "/usr/sbin",
        "/sbin",
        "/usr/bin",
        "/usr/local/sbin",
        "/usr/local/bin",
    ] {
        cands.push(format!("{d}/{name}"));
    }
    cands.into_iter().find(|c| PathBuf::from(c).exists())
}

/// Run backend with args.
pub fn run_backend(name: &str, args: &[OsString]) -> std::io::Result<Option<ExitStatus>> {
    match find_backend(name) {
        Some(b) => Ok(Some(Command::new(b).args(args).status()?)),
        None => Ok(None),
    }
}

// ---------- configuration model ----------

/// Parsed initramfs-tools.conf configuration.
///
/// Real keys: MODULES, BOOT, DEVICE, ROOT, RESUME, RESUME_AUTO,
/// RESUME_DELAY, NFSROOT, NETBOOT, MODULESDIR, BUSYBOX, KEYMAP,
/// COMPRESS, COMPRESSLEVEL, FSTYPE.
#[derive(Debug, Clone)]
pub struct InitramfsConfig {
    /// Raw KEY=value map (last-wins across conf.d).
    pub vars: BTreeMap<String, String>,
}

impl InitramfsConfig {
    pub fn get(&self, key: &str) -> Option<&str> {
        self.vars.get(key).map(String::as_str)
    }

    /// `MODULES=` value: `most` | `dep` | `netboot` | `list`.
    pub fn modules_mode(&self) -> &str {
        self.get("MODULES").unwrap_or("most")
    }

    /// Whether images should be compressed (`COMPRESS=` non-empty).
    pub fn compress_prog(&self) -> Option<&str> {
        self.get("COMPRESS").filter(|s| !s.is_empty())
    }

    /// `ROOT=` — the device to include (real initramfs-tools uses it
    /// to bake the root device path into the initramfs).
    pub fn root(&self) -> Option<&str> {
        self.get("ROOT").filter(|s| !s.is_empty() && *s != "auto")
    }

    /// `RESUME=` hibernation swap device, if configured.
    pub fn resume(&self) -> Option<&str> {
        self.get("RESUME")
            .filter(|s| !s.is_empty() && *s != "none" && *s != "auto")
    }

    /// `BOOT=` target dir (real default /boot).
    pub fn boot_dir(&self) -> &str {
        self.get("BOOT").unwrap_or("/boot")
    }

    /// `KEYMAP=` to bake in, if any.
    pub fn keymap(&self) -> Option<&str> {
        self.get("KEYMAP").filter(|s| !s.is_empty())
    }
}

/// Parse one `KEY=value` conf line. Handles `export KEY=value`,
/// quotes, and trailing comments (`#` outside quotes).
fn parse_conf_line(line: &str, vars: &mut BTreeMap<String, String>) {
    let line = line.trim();
    if line.is_empty() || line.starts_with('#') {
        return;
    }
    let line = line.strip_prefix("export ").unwrap_or(line).trim();
    let Some(eq) = find_eq(line) else {
        return;
    };
    let key = line[..eq].trim();
    if key.is_empty() || !key.chars().all(|c| c.is_ascii_alphanumeric() || c == '_') {
        return;
    }
    let mut val = line[eq + 1..].trim();
    // strip trailing comment outside quotes
    if let Some(pos) = val.find('#') {
        // only treat as comment if preceded by whitespace
        if pos > 0 && val.as_bytes()[pos - 1].is_ascii_whitespace() {
            val = val[..pos].trim_end();
        }
    }
    let val = unquote(val);
    vars.insert(key.to_string(), val);
}

fn find_eq(s: &str) -> Option<usize> {
    s.char_indices()
        .find(|(i, c)| *c == '=' && (*i == 0 || !s[..*i].ends_with("==")))
        .map(|(i, _)| i)
}

fn unquote(s: &str) -> String {
    let s = s.trim();
    if s.len() >= 2
        && ((s.starts_with('"') && s.ends_with('"')) || (s.starts_with('\'') && s.ends_with('\'')))
    {
        s[1..s.len() - 1].to_string()
    } else {
        s.to_string()
    }
}

/// Load initramfs-tools.conf + all conf.d fragments.
/// `conf.d` files load in lexical order after the main file —
/// Debian's `conf.d/*.conf` override semantics.
pub fn load_config(etc_dir: &Path) -> InitramfsConfig {
    let mut vars = BTreeMap::new();
    let main = etc_dir.join("initramfs-tools/initramfs.conf");
    if let Ok(text) = std::fs::read_to_string(&main) {
        for line in text.lines() {
            parse_conf_line(line, &mut vars);
        }
    }
    let confd = etc_dir.join("initramfs-tools/conf.d");
    if let Ok(entries) = std::fs::read_dir(&confd) {
        let mut files: Vec<PathBuf> = entries
            .flatten()
            .map(|e| e.path())
            .filter(|p| p.extension().and_then(|e| e.to_str()) == Some("conf"))
            .collect();
        files.sort();
        for f in files {
            if let Ok(text) = std::fs::read_to_string(&f) {
                for line in text.lines() {
                    parse_conf_line(line, &mut vars);
                }
            }
        }
    }
    InitramfsConfig { vars }
}

// ---------- hooks ----------

/// A discovered initramfs-tools hook.
#[derive(Debug, Clone, PartialEq)]
pub struct Hook {
    /// Path to the `.hook` file.
    pub path: PathBuf,
    /// Source directory class: `etc` (/etc override) or `usr` (/usr/share).
    pub origin: HookOrigin,
    /// Whether the file is executable (required to run).
    pub executable: bool,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum HookOrigin {
    /// `/etc/initramfs-tools/hooks` — local admin hooks.
    Etc,
    /// `/usr/share/initramfs-tools/hooks` — package hooks.
    UsrShare,
}

/// Collect hooks from both dirs. `/etc` hooks run after `/usr/share`
/// hooks in real initramfs-tools (local overrides last).
pub fn scan_hooks(root: &Path) -> Vec<Hook> {
    let mut out = Vec::new();
    for (sub, origin) in [
        ("usr/share/initramfs-tools/hooks", HookOrigin::UsrShare),
        ("etc/initramfs-tools/hooks", HookOrigin::Etc),
    ] {
        let dir = root.join(sub);
        let Ok(entries) = std::fs::read_dir(&dir) else {
            continue;
        };
        let mut paths: Vec<PathBuf> = entries.flatten().map(|e| e.path()).collect();
        paths.sort();
        for p in paths {
            if p.extension().and_then(|e| e.to_str()) != Some("hook") {
                continue;
            }
            let executable = std::fs::metadata(&p)
                .map(|m| {
                    #[cfg(unix)]
                    {
                        use std::os::unix::fs::PermissionsExt;
                        m.permissions().mode() & 0o111 != 0
                    }
                    #[cfg(not(unix))]
                    {
                        true
                    }
                })
                .unwrap_or(false);
            out.push(Hook {
                path: p,
                origin,
                executable,
            });
        }
    }
    out
}

// ---------- plan ----------

/// Kernel version string for initrd naming.
/// Real default: `uname -r` output.
pub fn default_kernel_version() -> String {
    std::process::Command::new("uname")
        .arg("-r")
        .output()
        .ok()
        .and_then(|o| String::from_utf8(o.stdout).ok())
        .map(|s| s.trim().to_string())
        .unwrap_or_else(|| "unknown".to_string())
}

/// Output initrd path: `<boot>/initrd.img-<kver>`.
pub fn initrd_path(boot_dir: &str, kver: &str) -> PathBuf {
    Path::new(boot_dir).join(format!("initrd.img-{kver}"))
}

/// What update-initramfs would do for a kernel version.
#[derive(Debug, Clone, PartialEq)]
pub struct InitramfsPlan {
    /// Kernel version.
    pub kernel_version: String,
    /// Output image path.
    pub output: PathBuf,
    /// Compression program (COMPRESS=).
    pub compressor: Option<String>,
    /// Module selection mode.
    pub modules_mode: String,
    /// Number of executable hooks that will run.
    pub hooks: usize,
    /// Non-executable hooks skipped (warning-worthy).
    pub skipped_hooks: usize,
    /// Create (true) vs update-in-place (false).
    pub create: bool,
}

/// Build a plan without executing anything.
pub fn plan(cfg: &InitramfsConfig, kver: &str, hooks: &[Hook], create: bool) -> InitramfsPlan {
    let exec = hooks.iter().filter(|h| h.executable).count();
    InitramfsPlan {
        kernel_version: kver.to_string(),
        output: initrd_path(cfg.boot_dir(), kver),
        compressor: cfg.compress_prog().map(String::from),
        modules_mode: cfg.modules_mode().to_string(),
        hooks: exec,
        skipped_hooks: hooks.len() - exec,
        create,
    }
}

/// `update-initramfs` argv equivalent for `-c` (create) or `-u` (update).
pub fn update_argv(cfg: &InitramfsConfig, kver: &str, create: bool) -> Vec<String> {
    let mut v = vec!["update-initramfs".to_string()];
    v.push(if create { "-c".into() } else { "-u".into() });
    v.push("-k".into());
    v.push(kver.to_string());
    let _ = cfg;
    v
}

/// Parse `update-initramfs` style args: `-c|-u|-d`, `-k <ver>|all`,
/// `--keep-old`, `-h`.
#[derive(Debug, Clone, PartialEq)]
pub enum UpdateAction {
    /// -c create
    Create(String),
    /// -u update
    Update(String),
    /// -d delete
    Delete(String),
    Help,
}

pub fn parse_update_args(args: &[String]) -> Result<UpdateAction, String> {
    let mut mode: Option<char> = None;
    let mut kver: Option<String> = None;
    let mut i = 0;
    while i < args.len() {
        let a = &args[i];
        match a.as_str() {
            "-c" => mode = Some('c'),
            "-u" => mode = Some('u'),
            "-d" => mode = Some('d'),
            "-k" => {
                i += 1;
                kver = args.get(i).cloned();
            }
            "-h" | "--help" => return Ok(UpdateAction::Help),
            "--keep-old" => {}
            other if other.starts_with("-k") && other.len() > 2 => {
                kver = Some(other[2..].to_string());
            }
            other => return Err(format!("unknown argument: {other}")),
        }
        i += 1;
    }
    let Some(m) = mode else {
        return Err("one of -c, -u, -d required".to_string());
    };
    let Some(k) = kver else {
        return Err("-k <kernel version|all> required".to_string());
    };
    Ok(match m {
        'c' => UpdateAction::Create(k),
        'u' => UpdateAction::Update(k),
        'd' => UpdateAction::Delete(k),
        _ => unreachable!(),
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::fs;

    fn write(p: &Path, s: &str) {
        fs::create_dir_all(p.parent().unwrap()).unwrap();
        fs::write(p, s).unwrap();
    }

    #[test]
    fn parses_conf_with_comments_and_quotes() {
        let mut v = BTreeMap::new();
        parse_conf_line("MODULES=most", &mut v);
        parse_conf_line("# comment", &mut v);
        parse_conf_line("COMPRESS=\"gzip -9\"  # fast", &mut v);
        parse_conf_line("export KEYMAP=us", &mut v);
        parse_conf_line("RESUME=none", &mut v);
        assert_eq!(v.get("MODULES").unwrap(), "most");
        assert_eq!(v.get("COMPRESS").unwrap(), "gzip -9");
        assert_eq!(v.get("KEYMAP").unwrap(), "us");
    }

    #[test]
    fn confd_overrides_main() {
        let dir = std::env::temp_dir().join(format!("irt-{}", std::process::id()));
        write(
            &dir.join("initramfs-tools/initramfs.conf"),
            "MODULES=dep\nRESUME=auto\n",
        );
        write(
            &dir.join("initramfs-tools/conf.d/zz-local.conf"),
            "MODULES=most\n",
        );
        write(
            &dir.join("initramfs-tools/conf.d/aa-first.conf"),
            "KEYMAP=de\n",
        );
        let cfg = load_config(&dir);
        assert_eq!(cfg.modules_mode(), "most"); // conf.d wins
        assert_eq!(cfg.get("KEYMAP"), Some("de"));
        assert_eq!(cfg.resume(), None); // "auto" filtered
        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn hooks_sorted_usr_then_etc() {
        let dir = std::env::temp_dir().join(format!("irth-{}", std::process::id()));
        write(
            &dir.join("usr/share/initramfs-tools/hooks/bbb.hook"),
            "#!/bin/sh\n",
        );
        write(
            &dir.join("usr/share/initramfs-tools/hooks/aaa.hook"),
            "#!/bin/sh\n",
        );
        write(
            &dir.join("usr/share/initramfs-tools/hooks/notahook.txt"),
            "x",
        );
        write(
            &dir.join("etc/initramfs-tools/hooks/local.hook"),
            "#!/bin/sh\n",
        );
        // make executable
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            for h in [
                "usr/share/initramfs-tools/hooks/bbb.hook",
                "usr/share/initramfs-tools/hooks/aaa.hook",
                "etc/initramfs-tools/hooks/local.hook",
            ] {
                let p = dir.join(h);
                let mut perm = fs::metadata(&p).unwrap().permissions();
                perm.set_mode(0o755);
                fs::set_permissions(&p, perm).unwrap();
            }
        }
        let hooks = scan_hooks(&dir);
        assert_eq!(hooks.len(), 3);
        assert_eq!(hooks[0].path.file_name().unwrap(), "aaa.hook");
        assert_eq!(hooks[0].origin, HookOrigin::UsrShare);
        assert_eq!(hooks[2].origin, HookOrigin::Etc);
        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn plan_and_naming() {
        let cfg = InitramfsConfig {
            vars: BTreeMap::from([
                ("BOOT".into(), "/boot".into()),
                ("COMPRESS".into(), "gzip".into()),
            ]),
        };
        let p = plan(&cfg, "6.1.0-15-amd64", &[], true);
        assert_eq!(p.output, PathBuf::from("/boot/initrd.img-6.1.0-15-amd64"));
        assert_eq!(p.compressor.as_deref(), Some("gzip"));
        assert!(p.create);
    }

    #[test]
    fn update_args_parse() {
        assert_eq!(
            parse_update_args(&["-c".into(), "-k".into(), "all".into()]).unwrap(),
            UpdateAction::Create("all".into())
        );
        assert_eq!(
            parse_update_args(&["-u".into(), "-k6.1.0-15".into()]).unwrap(),
            UpdateAction::Update("6.1.0-15".into())
        );
        assert!(parse_update_args(&["-k".into(), "all".into()]).is_err());
        assert!(parse_update_args(&["--bogus".into()]).is_err());
    }
}
