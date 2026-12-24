//! What makes a runtime, besides its source: a build of the runtime is kept
//! by a key of it (`build.rs`). In a module of its own, which the tests of
//! `tests/runtimes.rs` compile too, as nothing tests a build script.

use std::ffi::OsStr;
use std::path::{Path, PathBuf};
use std::process::Command;

/// The variables of the environment that change what the runtime's build
/// makes: the C compilers and their flags, which the `cc` crate reads,
/// Rust's flags and cargo's profiles, and Apple's deployment target and SDK.
pub fn shapes(name: &str) -> bool {
    let prefixes = [
        "CC",
        "CFLAGS",
        "CXX",
        "AR",
        "TARGET_",
        "HOST_",
        "RUSTFLAGS",
        "LIBSQLITE3",
        "MACOSX_",
        "SDKROOT",
        "CARGO_BUILD_RUSTFLAGS",
        "CARGO_PROFILE_RELEASE_",
        "CARGO_TARGET_",
    ];
    // Where cargo builds is each tree's.
    !matches!(name, "CARGO_TARGET_DIR" | "CARGO_TARGET_TMPDIR")
        && prefixes.iter().any(|prefix| name.starts_with(prefix))
}

/// The files that configure cargo for a build in `dir`: those of the
/// directories above it, and that of cargo's home. They may give flags,
/// profiles, a linker and other sources of the dependencies.
pub fn configurations(dir: &Path, cargo_home: &Path) -> Vec<PathBuf> {
    let mut places: Vec<PathBuf> = dir.ancestors().map(|dir| dir.join(".cargo")).collect();
    if !places.iter().any(|place| place == cargo_home) {
        places.push(cargo_home.to_path_buf());
    }
    let files = places.iter().flat_map(|place| ["config.toml", "config"].map(|name| place.join(name)));
    files.filter(|path| path.is_file()).collect()
}

/// Cargo's home, whose path the runtime holds: a panic in a dependency says
/// the file it is in.
pub fn cargo_home() -> PathBuf {
    let home = || PathBuf::from(std::env::var_os("HOME").unwrap_or_default()).join(".cargo");
    std::env::var_os("CARGO_HOME").map_or_else(home, PathBuf::from)
}

/// What tells a C compiler from another, given as the `cc` crate takes it, a
/// program with arguments perhaps: the version it says, and, of a script
/// that runs one, its text.
pub fn compiler(command: &str) -> Vec<u8> {
    let mut words = command.split_whitespace();
    let Some(program) = words.next() else { return Vec::new() };
    let said = Command::new(program).args(words).arg("--version").output();
    let mut told = said.map(|output| output.stdout).unwrap_or_default();
    let text = found(program).and_then(|path| std::fs::read(path).ok()).filter(|text| text.starts_with(b"#!"));
    told.extend(text.unwrap_or_default());
    told
}

/// The file of `program`: itself, or the first of that name on `PATH`.
pub fn found(program: impl AsRef<OsStr>) -> Option<PathBuf> {
    let program = Path::new(program.as_ref());
    if program.components().count() > 1 {
        return program.is_file().then(|| program.to_path_buf());
    }
    let path = std::env::var_os("PATH")?;
    std::env::split_paths(&path).map(|dir| dir.join(program)).find(|file| file.is_file())
}
