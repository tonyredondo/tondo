//! What `build.rs` builds the runtime by: the key a kept runtime has holds
//! everything that makes it, or a build would take another's.

mod common;
#[path = "../build/runtimes.rs"]
#[allow(dead_code)]
mod runtimes;

use std::path::{Path, PathBuf};

use runtimes::{compiler, configurations, shapes};

fn scratch(name: &str) -> PathBuf {
    let dir = Path::new(env!("CARGO_TARGET_TMPDIR")).join("runtimes").join(name);
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir).unwrap();
    dir
}

/// Cargo reads its configuration in every directory above the build's, and in
/// its home: flags given there change the runtime as those of the environment.
#[test]
fn every_configuration_cargo_reads_is_in_the_key() {
    let dir = scratch("configurations");
    let (tree, home) = (dir.join("trees/one"), dir.join("home/.cargo"));
    let files = [tree.join(".cargo/config.toml"), dir.join("trees/.cargo/config"), home.join("config.toml")];
    std::fs::create_dir_all(tree.join("crates/runtime")).unwrap();
    // Cargo reads those above the scratch too, as this machine's own.
    let read = |home: &Path| {
        let found = configurations(&tree.join("crates/runtime"), home);
        found.into_iter().filter(|file| file.starts_with(&dir)).collect::<Vec<_>>()
    };
    assert_eq!(read(&home), Vec::<PathBuf>::new());
    for file in &files {
        std::fs::create_dir_all(file.parent().unwrap()).unwrap();
        std::fs::write(file, "[build]\n").unwrap();
    }
    assert_eq!(read(&home), files);
    // A home above the tree is read once.
    assert_eq!(read(&dir.join("trees/.cargo")), files[..2]);
}

/// Two compilers that say the same version are told apart by the script that
/// runs them, as one that leaves a flag out.
#[test]
fn a_compiler_is_told_by_its_version_and_its_script() {
    let dir = scratch("compilers");
    let script = |name: &str, text: &str| {
        let path = dir.join(name);
        common::script(&path, text);
        path.to_string_lossy().into_owned()
    };
    let one = script("one", "#!/bin/sh\necho \"cc 1 $1\"\n");
    let same = script("same", "#!/bin/sh\necho \"cc 1 $1\"\n");
    let newer = script("newer", "#!/bin/sh\necho \"cc 2 $1\"\n");
    let flag = script("flag", "#!/bin/sh\n# with -g0\necho \"cc 1 $1\"\n");
    assert!(compiler(&one).starts_with(b"cc 1 --version\n"));
    assert_eq!(compiler(&one), compiler(&same));
    assert_ne!(compiler(&one), compiler(&newer));
    assert_ne!(compiler(&one), compiler(&flag));
    assert!(compiler(&format!("{one} -m32")).starts_with(b"cc 1 -m32\n"));
    assert_eq!(compiler("no-such-compiler-of-tondo"), b"");
}

#[test]
fn the_variables_that_shape_a_runtime_are_in_the_key() {
    let shaping = [
        "CC",
        "CC_aarch64_apple_darwin",
        "CFLAGS",
        "RUSTFLAGS",
        "SDKROOT",
        "CARGO_BUILD_RUSTFLAGS",
        "CARGO_PROFILE_RELEASE_LTO",
        "CARGO_TARGET_X86_64_UNKNOWN_LINUX_GNU_RUSTFLAGS",
    ];
    for name in shaping {
        assert!(shapes(name), "{name}");
    }
    // Each tree's own, or of what is not the runtime: two trees share a key.
    for name in ["CARGO_TARGET_DIR", "CARGO_TARGET_TMPDIR", "CARGO_PROFILE_DEV_DEBUG", "CARGO_MANIFEST_DIR", "PWD"] {
        assert!(!shapes(name), "{name}");
    }
}
