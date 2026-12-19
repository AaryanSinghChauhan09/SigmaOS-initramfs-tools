// SPDX-License-Identifier: GPL-3.0-or-later
#![forbid(unsafe_code)]

use initramfs_tools::{initrd_path, load_config, scan_hooks};

#[test]
fn initrd_path_and_hook_scan_work_on_isolated_root() {
    // Arrange
    let root = std::env::temp_dir().join(format!(
        "sigmaos-initramfs-tools-it-{}-{}",
        std::process::id(),
        std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .unwrap()
            .as_nanos()
    ));
    let etc_dir = root.join("etc/initramfs-tools");
    let etc_hooks = etc_dir.join("hooks");
    std::fs::create_dir_all(&etc_hooks).unwrap();
    std::fs::write(etc_dir.join("initramfs.conf"), "COMPRESS=zstd\n").unwrap();
    std::fs::write(etc_hooks.join("sigma.hook"), "#!/bin/sh\n").unwrap();

    // Act
    let cfg = load_config(&root.join("etc"));
    let hooks = scan_hooks(&root);
    let path = initrd_path("/boot", "6.12.0-sigmaos-amd64");

    // Assert
    assert_eq!(cfg.get("COMPRESS"), Some("zstd"));
    assert_eq!(hooks.len(), 1);
    assert!(path.to_string_lossy().contains("6.12.0-sigmaos-amd64"));
    let _ = std::fs::remove_dir_all(&root);
}
