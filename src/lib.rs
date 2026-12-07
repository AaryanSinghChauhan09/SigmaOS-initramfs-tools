// SPDX-License-Identifier: GPL-3.0-or-later
//! SigmaOS-initramfs-tools: initramfs tools component model.
//!
//! mkinitramfs-style initramfs builder: initramfs.conf/modules
//! file parsing, module resolution via modules.dep, staging,
//! hooks, and cpio+compression packing (see mkinitramfs.rs).

pub mod mkinitramfs;
pub use mkinitramfs::{
    parse_initramfs_conf, parse_modules_file, BuildReport, MkError, MkInitramfs,
};

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn conf_parse() {
        let (mode, comp) = parse_initramfs_conf("MODULES=most\nCOMPRESS=zstd\n");
        assert_eq!(mode, "most");
        assert_eq!(comp, "zstd");
    }
}
