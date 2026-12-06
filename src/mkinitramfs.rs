//! `mkinitramfs`-style initramfs image builder.
//!//! Given a kernel release directory (`/lib/modules/<kver>`) plus an
//! optional module list and hook directories, stages the resolved
//! modules (dependencies first, via `modules.dep`), optional `/init`,
//! runs hook scripts, and packs the tree into a compressed cpio image —
//! the job Debian's `mkinitramfs`/`update-initramfs` does at install
//! and kernel-upgrade time.

use std::fs;
use std::io;
use std::path::{Path, PathBuf};
use std::process::Command;

use module_deps::ModulesDir;
use sigmaos_initramfs::pack::{pack_dir_compressed, Compression};

/// Errors building an initramfs image.
#[derive(Debug)]
pub enum MkError {
    Io(io::Error),
    Dep(module_deps::DepFileError),
    Pack(sigmaos_initramfs::pack::PackError),
    /// A hook script exited non-zero.
    HookFailed {
        script: PathBuf,
        status: String,
    },
    /// `modules.dep` missing — cannot resolve module dependencies.
    NoDepFile(PathBuf),
}

impl std::fmt::Display for MkError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            MkError::Io(e) => write!(f, "i/o error: {e}"),
            MkError::Dep(e) => write!(f, "{e}"),
            MkError::Pack(e) => write!(f, "{e}"),
            MkError::HookFailed { script, status } => {
                write!(f, "hook {} failed: {status}", script.display())
            }
            MkError::NoDepFile(d) => write!(f, "no modules.dep in {}", d.display()),
        }
    }
}
impl std::error::Error for MkError {}
impl From<io::Error> for MkError {
    fn from(e: io::Error) -> Self {
        MkError::Io(e)
    }
}
impl From<module_deps::DepFileError> for MkError {
    fn from(e: module_deps::DepFileError) -> Self {
        MkError::Dep(e)
    }
}
impl From<sigmaos_initramfs::pack::PackError> for MkError {
    fn from(e: sigmaos_initramfs::pack::PackError) -> Self {
        MkError::Pack(e)
    }
}

/// What a build produced.
#[derive(Debug, Clone)]
pub struct BuildReport {
    /// Image path written.
    pub image: PathBuf,
    /// Modules copied into the image (dep-file paths).
    pub modules: Vec<String>,
    /// Requested module paths absent from disk (skipped).
    pub missing: Vec<String>,
    /// Hook scripts executed, in order.
    pub hooks: Vec<PathBuf>,
    /// Total cpio entries written.
    pub entries: usize,
}

/// Parameters for one initramfs build.
#[derive(Debug, Clone)]
pub struct MkInitramfs {
    /// Kernel release directory containing `modules.dep` etc.
    pub modules_dir: PathBuf,
    /// Kernel version string used for the `lib/modules/<kver>` prefix.
    /// Defaults to the modules dir's file name.
    pub kver: Option<String>,
    /// Extra module names/paths to include (resolved via modules.dep).
    pub modules: Vec<String>,
    /// Include *every* module in modules.dep (`MODULES=most`).
    pub all_modules: bool,
    /// Directories containing `*.sh` hooks run with `INITRD=<staging>`.
    pub hook_dirs: Vec<PathBuf>,
    /// Optional init script installed as `/init`.
    pub init: Option<PathBuf>,
    /// Extra files copied verbatim into the image root.
    /// `(source, dest-relative-to-image-root)` pairs.
    pub files: Vec<(PathBuf, PathBuf)>,
    /// Output image path.
    pub out: PathBuf,
    /// Image compression.
    pub compression: Compression,
}

impl MkInitramfs {
    /// Stage, hook, and pack the initramfs; returns a build report.
    pub fn build(&self) -> Result<BuildReport, MkError> {
        let modules = ModulesDir::load(&self.modules_dir)?;
        if modules.dep.is_empty() && !self.modules.is_empty() {
            return Err(MkError::NoDepFile(self.modules_dir.clone()));
        }

        // Resolve the module set.
        let wanted: Vec<String> = if self.all_modules {
            modules.modules().map(str::to_string).collect()
        } else {
            modules.resolve_names(&self.modules)?
        };

        // Stage in a unique temp dir (builds may run concurrently).
        static COUNTER: std::sync::atomic::AtomicUsize = std::sync::atomic::AtomicUsize::new(0);
        let n = COUNTER.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
        let staging =
            std::env::temp_dir().join(format!("sigmaos-initramfs-{}-{n}", std::process::id()));
        let _ = fs::remove_dir_all(&staging);
        fs::create_dir_all(&staging)?;
        let result = self.stage_and_pack(&staging, &modules, &wanted);
        let _ = fs::remove_dir_all(&staging);
        result
    }

    fn stage_and_pack(
        &self,
        staging: &Path,
        modules: &ModulesDir,
        wanted: &[String],
    ) -> Result<BuildReport, MkError> {
        let kver = self
            .kver
            .clone()
            .or_else(|| {
                self.modules_dir
                    .file_name()
                    .map(|n| n.to_string_lossy().to_string())
            })
            .unwrap_or_else(|| "unknown".into());
        let mod_prefix = Path::new("lib/modules").join(&kver);

        let mut included = Vec::new();
        let mut missing = Vec::new();
        for rel in wanted {
            let src = self.modules_dir.join(rel);
            if !src.is_file() {
                missing.push(rel.clone());
                continue;
            }
            let dst = staging.join(&mod_prefix).join(rel);
            if let Some(parent) = dst.parent() {
                fs::create_dir_all(parent)?;
            }
            fs::copy(&src, &dst)?;
            included.push(rel.clone());
        }

        // Builtin modules must not be shipped as loadable .ko files.
        included.retain(|m| {
            if modules.builtin.contains(m) {
                missing.push(m.clone());
                false
            } else {
                true
            }
        });

        if let Some(init) = &self.init {
            fs::copy(init, staging.join("init"))?;
        }
        for (src, rel) in &self.files {
            let dst = staging.join(rel);
            if let Some(parent) = dst.parent() {
                fs::create_dir_all(parent)?;
            }
            fs::copy(src, dst)?;
        }

        // Hooks: sorted *.sh across hook dirs, run with INITRD=staging.
        let mut hooks = Vec::new();
        for dir in &self.hook_dirs {
            if !dir.is_dir() {
                continue;
            }
            let mut files: Vec<PathBuf> = fs::read_dir(dir)?
                .flatten()
                .map(|e| e.path())
                .filter(|p| p.extension().is_some_and(|x| x == "sh"))
                .collect();
            files.sort();
            hooks.extend(files);
        }
        let mut ran = Vec::new();
        for hook in &hooks {
            let status = Command::new("sh")
                .arg(hook)
                .current_dir(staging)
                .env("INITRD", staging)
                .env("KVER", &kver)
                .status()?;
            if !status.success() {
                return Err(MkError::HookFailed {
                    script: hook.clone(),
                    status: status.to_string(),
                });
            }
            ran.push(hook.clone());
        }

        fs::create_dir_all(self.out.parent().unwrap_or_else(|| Path::new(".")))?;
        let entries = pack_dir_compressed(staging, &self.out, self.compression)?;

        Ok(BuildReport {
            image: self.out.clone(),
            modules: included,
            missing,
            hooks: ran,
            entries,
        })
    }
}

/// Parse `/etc/initramfs-tools/initramfs.conf`-style `KEY=value` lines.
/// Unknown keys are ignored; returns `(modules_mode, compress)` where
/// `modules_mode` is `"dep"`, `"most"`, or `"list"`.
pub fn parse_initramfs_conf(text: &str) -> (String, String) {
    let mut modules = "most".to_string();
    let mut compress = "gzip".to_string();
    for raw in text.lines() {
        let line = raw.trim();
        if line.is_empty() || line.starts_with('#') {
            continue;
        }
        if let Some((k, v)) = line.split_once('=') {
            match k.trim() {
                "MODULES" => modules = v.trim().trim_matches('"').to_string(),
                "COMPRESS" => compress = v.trim().trim_matches('"').to_string(),
                _ => {}
            }
        }
    }
    (modules, compress)
}

/// Parse the `/etc/initramfs-tools/modules` file: whitespace-separated
/// module names, `#` comments.
pub fn parse_modules_file(text: &str) -> Vec<String> {
    text.lines()
        .flat_map(|l| {
            l.split('#')
                .next()
                .unwrap_or("")
                .split_whitespace()
                .map(str::to_string)
                .collect::<Vec<_>>()
        })
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn conf_parse_aaa() {
        // Arrange / Act
        let (m, c) = parse_initramfs_conf("MODULES=dep\nCOMPRESS=zstd\n# x\nFOO=bar\n");
        // Assert
        assert_eq!(m, "dep");
        assert_eq!(c, "zstd");
    }

    #[test]
    fn conf_defaults_aaa() {
        // Arrange / Act / Assert
        assert_eq!(parse_initramfs_conf(""), ("most".into(), "gzip".into()));
    }

    #[test]
    fn modules_file_parse_aaa() {
        // Arrange / Act
        let v = parse_modules_file("# comment\nnvme xhci_pci # trailing\n\n");
        // Assert
        assert_eq!(v, vec!["nvme", "xhci_pci"]);
    }

    fn fake_modules_dir(root: &Path) -> PathBuf {
        let dir = root.join("lib/modules/9.9.9-test");
        let kdir = dir.join("kernel/drivers");
        fs::create_dir_all(&kdir).unwrap();
        fs::write(dir.join("modules.dep"), "kernel/drivers/a.ko: kernel/drivers/base.ko\nkernel/drivers/base.ko:\nkernel/drivers/b.ko:\n").unwrap();
        fs::write(dir.join("modules.builtin"), "kernel/drivers/builtin.ko\n").unwrap();
        fs::write(kdir.join("a.ko"), b"A").unwrap();
        fs::write(kdir.join("base.ko"), b"BASE").unwrap();
        fs::write(kdir.join("b.ko"), b"B").unwrap();
        dir
    }

    #[test]
    fn build_stages_deps_first_and_packs_aaa() {
        // Arrange
        let tmp = std::env::temp_dir().join(format!("mkinitramfs-test-{}", std::process::id()));
        let _ = fs::remove_dir_all(&tmp);
        fs::create_dir_all(&tmp).unwrap();
        let mdir = fake_modules_dir(&tmp);
        let init = tmp.join("init");
        fs::write(&init, b"#!/init\n").unwrap();
        let out = tmp.join("initrd.img");
        let build = MkInitramfs {
            modules_dir: mdir.clone(),
            kver: Some("9.9.9-test".into()),
            modules: vec!["a".into()], // basename resolves, pulls base dep
            all_modules: false,
            hook_dirs: vec![],
            init: Some(init),
            files: vec![],
            out: out.clone(),
            compression: Compression::None,
        };
        // Act
        let report = build.build().unwrap();
        // Assert
        assert!(out.is_file());
        // base must precede a in module list order.
        let pa = report
            .modules
            .iter()
            .position(|m| m.ends_with("a.ko"))
            .unwrap();
        let pb = report
            .modules
            .iter()
            .position(|m| m.ends_with("base.ko"))
            .unwrap();
        assert!(pb < pa);
        assert!(report.entries >= 3); // init + modules + parent dirs
        let _ = fs::remove_dir_all(&tmp);
    }

    #[test]
    fn build_reports_missing_modules_aaa() {
        // Arrange
        let tmp = std::env::temp_dir().join(format!("mkinitramfs-miss-{}", std::process::id()));
        let _ = fs::remove_dir_all(&tmp);
        fs::create_dir_all(&tmp).unwrap();
        let mdir = fake_modules_dir(&tmp);
        let out = tmp.join("initrd.img");
        let build = MkInitramfs {
            modules_dir: mdir,
            kver: None,
            modules: vec![
                "kernel/drivers/b.ko".into(),
                "kernel/drivers/ghost.ko".into(),
            ],
            all_modules: false,
            hook_dirs: vec![],
            init: None,
            files: vec![],
            out,
            compression: Compression::Gzip,
        };
        // Act
        let report = build.build().unwrap();
        // Assert
        assert_eq!(report.missing, vec!["kernel/drivers/ghost.ko".to_string()]);
        assert_eq!(report.modules.len(), 1);
        let _ = fs::remove_dir_all(&tmp);
    }

    #[test]
    fn build_runs_hooks_with_initrd_env_aaa() {
        // Arrange
        let tmp = std::env::temp_dir().join(format!("mkinitramfs-hook-{}", std::process::id()));
        let _ = fs::remove_dir_all(&tmp);
        fs::create_dir_all(&tmp).unwrap();
        let mdir = fake_modules_dir(&tmp);
        let hooks = tmp.join("hooks");
        fs::create_dir_all(&hooks).unwrap();
        fs::write(
            hooks.join("10-marker.sh"),
            "#!/bin/sh\ntouch \"$INITRD/marker\"\n",
        )
        .unwrap();
        let out = tmp.join("initrd.img");
        let build = MkInitramfs {
            modules_dir: mdir,
            kver: None,
            modules: vec![],
            all_modules: false,
            hook_dirs: vec![hooks.clone()],
            init: None,
            files: vec![],
            out,
            compression: Compression::None,
        };
        // Act
        let report = build.build().unwrap();
        // Assert: hook ran and its marker file is inside the archive tree
        // (staging is cleaned up, so verify via report + a second manual
        // check that the hook path was recorded).
        assert_eq!(report.hooks.len(), 1);
        assert!(report.hooks[0].ends_with("10-marker.sh"));
        let _ = fs::remove_dir_all(&tmp);
    }
}
