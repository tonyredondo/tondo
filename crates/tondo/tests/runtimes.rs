//! What `build.rs` builds the runtime by: the key a kept runtime has holds
//! everything that makes it, or a build would take another's; and the trees of
//! a user share the runtimes they build, each built once.

mod common;
#[path = "../build/runtimes.rs"]
#[allow(dead_code)]
mod runtimes;

use std::fs::File;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicUsize, Ordering};
use std::time::{Duration, SystemTime};

use runtimes::{ALLOCATOR, LIBRARY, LINK_ARGS, Shared, compiler, configurations, keep, shapes, users, whole};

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

const DAY: Duration = Duration::from_secs(24 * 60 * 60);
const NAME: &str = "aarch64-unknown-linux-gnu.runtime.0123456789abcdef";

/// Builds the runtime NAME in the tree at `tree`, as cargo leaves it, with
/// `bytes` in its archive, and gives where the tree keeps it.
fn built(tree: &Path, bytes: &str) -> PathBuf {
    let own = tree.join("outputs").join(NAME);
    let library = tree.join("built.a");
    std::fs::create_dir_all(tree).unwrap();
    std::fs::write(&library, bytes).unwrap();
    keep(&own, &library, b"its allocator", "-lm").unwrap();
    assert!(whole(&own));
    own
}

fn names(dir: &Path) -> Vec<String> {
    let entries = std::fs::read_dir(dir).unwrap().flatten();
    let mut names: Vec<String> = entries.map(|entry| entry.file_name().to_string_lossy().into_owned()).collect();
    names.sort();
    names
}

/// Makes `path`, a file or a directory, last changed `ago`.
fn age(path: &Path, ago: Duration) {
    File::open(path).unwrap().set_modified(SystemTime::now() - ago).unwrap();
}

/// A tree takes what another built, lets go of its own older one, and keeps
/// it when the other tree and the shared place are gone.
#[test]
fn a_tree_takes_the_runtime_another_built() {
    let dir = scratch("taken");
    let shared = Shared::at(&dir.join("shared")).unwrap();
    let own = dir.join("two/outputs").join(NAME);
    let older = own.with_file_name("aarch64-unknown-linux-gnu.runtime.ffffffffffffffff");
    let other = own.with_file_name("aarch64-unknown-linux-gnu.runtime-fast.ffffffffffffffff");
    for kept in [&older, &other] {
        std::fs::create_dir_all(kept).unwrap();
    }
    assert!(!shared.take(&own));
    let first = built(&dir.join("one"), "the runtime");
    shared.leave(&first, &[&dir.join("one")]);
    age(&dir.join("shared").join(NAME), 3 * DAY);
    assert!(shared.take(&own));
    assert!(!older.exists() && other.exists());
    let used = std::fs::metadata(dir.join("shared").join(NAME)).unwrap().modified().unwrap();
    assert!(used.elapsed().unwrap_or_default() < DAY, "a build that takes it counts as a use");
    // Cargo's next build in the first tree writes over what it built.
    std::fs::write(dir.join("one/built.a"), "another").unwrap();
    std::fs::remove_dir_all(dir.join("one/outputs")).unwrap();
    std::fs::remove_dir_all(dir.join("shared")).unwrap();
    assert_eq!(std::fs::read_to_string(own.join(LIBRARY)).unwrap(), "the runtime");
    assert_eq!(std::fs::read_to_string(own.join(ALLOCATOR)).unwrap(), "its allocator");
    assert_eq!(std::fs::read_to_string(own.join(LINK_ARGS)).unwrap(), "-lm");
}

/// Trees that want the same runtime at once build it once: the others wait.
#[test]
fn builds_at_once_build_it_once() {
    let dir = scratch("once");
    let builds = AtomicUsize::new(0);
    std::thread::scope(|scope| {
        for tree in 0..8 {
            let (dir, builds) = (&dir, &builds);
            scope.spawn(move || {
                let tree = dir.join(format!("tree-{tree}"));
                let shared = Shared::at(&dir.join("shared")).unwrap();
                let _building = shared.lock(NAME, common::CAP).unwrap();
                if !shared.take(&tree.join("outputs").join(NAME)) {
                    builds.fetch_add(1, Ordering::Relaxed);
                    shared.leave(&built(&tree, "the runtime"), &[&tree]);
                }
                assert_eq!(
                    std::fs::read_to_string(tree.join("outputs").join(NAME).join(LIBRARY)).unwrap(),
                    "the runtime"
                );
            });
        }
    });
    assert_eq!(builds.into_inner(), 1);
}

/// A build that is stopped holds up another only for a while, and one that
/// ended, not at all.
#[test]
fn a_build_does_not_wait_for_another_for_ever() {
    let shared = Shared::at(&scratch("patience")).unwrap();
    let building = shared.lock(NAME, Duration::ZERO).unwrap();
    assert!(shared.lock(NAME, Duration::ZERO).is_none());
    assert!(shared.lock("another", Duration::ZERO).is_some());
    drop(building);
    // A program that another test starts now holds the lock too, as a copy of
    // this process, until it runs its own.
    assert!(shared.lock(NAME, common::CAP).is_some());
}

/// What a removal cut short left, or a disk that lost its power, in the shared
/// place or in the tree's own, is not taken, and the next build mends it.
#[test]
fn half_a_runtime_is_built_again() {
    let dir = scratch("half");
    let shared = Shared::at(&dir.join("shared")).unwrap();
    let own = dir.join("two/outputs").join(NAME);
    let parts = [LIBRARY, ALLOCATOR, LINK_ARGS];
    for (lost, empty) in parts.into_iter().flat_map(|part| [(part, false), (part, true)]) {
        let halve = |entry: &Path| {
            // Its files may be the shared ones by another name.
            let _ = std::fs::remove_dir_all(entry);
            std::fs::create_dir_all(entry).unwrap();
            for part in parts {
                std::fs::write(entry.join(part), if part == lost { "" } else { "half" }).unwrap();
            }
            if !empty {
                std::fs::remove_file(entry.join(lost)).unwrap();
            }
            assert!(!whole(entry), "without {lost}");
        };
        let entry = dir.join("shared").join(NAME);
        halve(&entry);
        assert!(!shared.take(&own), "without {lost}");
        assert!(!own.exists());
        shared.leave(&built(&dir.join("one"), "the runtime"), &[&dir.join("one")]);
        assert!(shared.take(&own));
        assert_eq!(std::fs::read_to_string(own.join(LIBRARY)).unwrap(), "the runtime");
        // The tree's own, by what another tree built and by its own build.
        halve(&own);
        assert!(shared.take(&own) && whole(&own), "without {lost}");
        assert_eq!(std::fs::read_to_string(own.join(LIBRARY)).unwrap(), "the runtime");
        let first = dir.join("one/outputs").join(NAME);
        halve(&first);
        assert_eq!(built(&dir.join("one"), "the runtime"), first);
        assert_eq!(std::fs::read_to_string(first.join(LIBRARY)).unwrap(), "the runtime");
        std::fs::remove_dir_all(&own).unwrap();
        std::fs::remove_dir_all(&entry).unwrap();
    }
}

/// A runtime that names its tree, as the debugging data of a C compiler may,
/// is not the one another tree would build.
#[test]
fn a_runtime_that_names_its_tree_is_not_shared() {
    let dir = scratch("named");
    let shared = Shared::at(&dir.join("shared")).unwrap();
    let tree = dir.join("one");
    shared.leave(&built(&tree, &format!("in {}/vendor/static.c", tree.display())), &[&tree]);
    assert_eq!(names(&dir.join("shared")), Vec::<String>::new());
}

/// The 40 used last stay, and none unused for 14 days; nor what a build that
/// was ended left aside.
#[test]
fn the_shared_runtimes_are_bounded() {
    let dir = scratch("bounded");
    let place = dir.join("shared");
    let shared = Shared::at(&place).unwrap();
    let own = built(&dir.join("one"), "the runtime");
    let aside = [".runtime-half.12".to_string(), ".runtime-old.lock".to_string()];
    let fresh = ".runtime-building.13".to_string();
    let entry = |name: &str, ago| {
        std::fs::create_dir_all(place.join(name)).unwrap();
        age(&place.join(name), ago);
    };
    for unused in 1..45 {
        entry(&format!("runtime-{unused:02}"), Duration::from_secs(60) * unused);
    }
    entry(&aside[0], 15 * DAY);
    std::fs::write(place.join(&aside[1]), "").unwrap();
    age(&place.join(&aside[1]), 15 * DAY);
    entry(&fresh, DAY);
    // Nor does what another put there go, however old.
    entry("notes", 40 * DAY);
    shared.leave(&own, &[&dir.join("one")]);
    let mut expected = vec![fresh.clone(), NAME.to_string(), "notes".to_string()];
    expected.extend((1..40).map(|unused| format!("runtime-{unused:02}")));
    assert_eq!(names(&place), expected);

    for unused in 1..40 {
        age(&place.join(format!("runtime-{unused:02}")), if unused < 4 { 13 * DAY } else { 15 * DAY });
    }
    shared.leave(&own, &[&dir.join("one")]);
    assert_eq!(names(&place), [&fresh, NAME, "notes", "runtime-01", "runtime-02", "runtime-03"]);
}

/// In a home that cannot be written, as a container's, each tree builds its
/// own.
#[test]
fn without_a_place_nothing_is_shared() {
    let dir = scratch("nowhere");
    std::fs::write(dir.join("file"), "").unwrap();
    assert!(Shared::at(&dir.join("file/shared")).is_none());
}

/// Shared in the user's cache, by a variable that gives a whole path: another
/// would name a directory of each tree's.
#[test]
fn the_shared_runtimes_are_in_the_users_cache() {
    let of = |cache: &str, home: &str| {
        users(|name| Some(if name == "HOME" { home } else { cache }.into())).map(|path| path.display().to_string())
    };
    assert_eq!(of("/caches", "/home/ada").unwrap(), "/caches/tondo/runtime-builds");
    for cache in ["", "caches"] {
        assert_eq!(of(cache, "/home/ada").unwrap(), "/home/ada/.cache/tondo/runtime-builds");
        assert_eq!(of(cache, ""), None);
    }
}
