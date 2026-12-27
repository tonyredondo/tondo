//! Tondo's own linker (toolchain, H12): executables and shared libraries
//! without a C toolchain. It finds the shared libraries the program needs
//! where the system keeps them to run programs, so it needs no development
//! packages either.

mod archive;
pub(crate) mod core;
mod elf;
pub(crate) mod macho;
pub mod patch;

pub use archive::archive;

/// The C library's functions that an executable that can record has wrappers of.
#[cfg(test)]
pub(crate) fn recorded() -> &'static [&'static str] {
    if cfg!(target_os = "macos") { macho::RECORDED } else { elf::RECORDED }
}

use std::path::{Path, PathBuf};

/// A file the linker reads, mapped rather than copied: the runtime's
/// archive alone is tens of megabytes, which every link would read again.
struct Mapped {
    address: *mut libc::c_void,
    length: usize,
}

impl Mapped {
    fn open(path: &Path) -> Result<Mapped, String> {
        use std::os::fd::AsRawFd;
        let cannot = |e: std::io::Error| format!("cannot read {}: {e}", path.display());
        let file = std::fs::File::open(path).map_err(cannot)?;
        let length = file.metadata().map_err(cannot)?.len() as usize;
        if length == 0 {
            return Ok(Mapped { address: std::ptr::null_mut(), length });
        }
        let address = unsafe {
            libc::mmap(std::ptr::null_mut(), length, libc::PROT_READ, libc::MAP_PRIVATE, file.as_raw_fd(), 0)
        };
        match address == libc::MAP_FAILED {
            true => Err(cannot(std::io::Error::last_os_error())),
            false => Ok(Mapped { address, length }),
        }
    }
}

impl std::ops::Deref for Mapped {
    type Target = [u8];
    fn deref(&self) -> &[u8] {
        match self.length {
            0 => &[],
            _ => unsafe { std::slice::from_raw_parts(self.address as *const u8, self.length) },
        }
    }
}

impl Drop for Mapped {
    fn drop(&mut self) {
        if self.length > 0 {
            unsafe { libc::munmap(self.address, self.length) };
        }
    }
}

/// What the linker makes.
pub enum Product<'a> {
    /// An executable: without its symbol table, or static, with the C
    /// library in it; for a target, a static Linux one for its
    /// architecture, whatever the machine; one whose runs can be recorded
    /// calls the runtime's wrappers of the C library's functions
    /// (`elf::RECORDED`).
    Executable { strip: bool, statically: bool, target: Option<crate::target::Target>, recordable: bool },
    /// A shared library that publishes `exports` (toolchain 7.7).
    Library { exports: &'a [String] },
}

/// Puts the elements of a list at the positions of each group in another
/// order among themselves, the same for the same seed (`TONDO_LAYOUT_SEED`),
/// by another stream of it than the one that orders the program's functions.
fn shuffle(seed: u64, groups: &[Vec<usize>], mut swap: impl FnMut(usize, usize)) {
    let mut state = (seed ^ 0x6c69_6e6b_6f72_6465).wrapping_mul(0x9e37_79b9_7f4a_7c15) | 1;
    for group in groups {
        for k in (1..group.len()).rev() {
            state ^= state << 13;
            state ^= state >> 7;
            state ^= state << 17;
            swap(group[k], group[(state % (k as u64 + 1)) as usize]);
        }
    }
}

/// Links the program's object with archives (the runtime first), the
/// system libraries the runtime needs (`-lname` and files, as Rust lists
/// them) and the native libraries of `[native]`. A static executable
/// links archives alone, the C library among them.
pub fn link(
    object: &[u8],
    archives: &[PathBuf],
    runtime: &[String],
    native: &[String],
    output: &Path,
    product: Product,
) -> Result<(), String> {
    let (strip, statically, target, recordable) = match product {
        Product::Executable { strip, statically, target, recordable } => (strip, statically, target, recordable),
        Product::Library { .. } => (false, false, None, false),
    };
    let exports = match product {
        Product::Library { exports } => Some(exports.to_vec()),
        Product::Executable { .. } => None,
    };
    let name = output.file_name().map_or(String::new(), |n| n.to_string_lossy().into_owned());
    if cfg!(target_os = "macos") && target.is_none() {
        return link_macho(object, archives, runtime, native, output, &product);
    }
    let arch = match target {
        Some(crate::target::Target::Aarch64) => elf::Arch::Aarch64,
        Some(crate::target::Target::X86_64) => elf::Arch::X86_64,
        None if cfg!(target_arch = "aarch64") => elf::Arch::Aarch64,
        None => elf::Arch::X86_64,
    };
    let dirs = search_dirs(arch);
    let mut archive_paths: Vec<PathBuf> = archives.to_vec();
    let mut shared: Vec<PathBuf> = Vec::new();
    let mut runpath: Vec<String> = Vec::new();
    for library in native {
        if let Some(name) = library.strip_prefix("static:") {
            let file = format!("lib{name}.a");
            let found = dirs.iter().map(|d| d.join(&file)).find(|p| p.is_file());
            let Some(found) = found else {
                return Err(format!(
                    "no static library {file} in the system's library paths; give its file instead, as \"vendor/{file}\""
                ));
            };
            archive_paths.push(found);
            continue;
        }
        let path = Path::new(library);
        let archive = library.ends_with(".a");
        if statically && !archive {
            let name = path.file_name().map_or(library.clone(), |n| n.to_string_lossy().into_owned());
            return Err(format!(
                "a static executable cannot load the shared library `{name}`: give its static library, as \"static:{name}\" or a `.a` file, or build without --static"
            ));
        }
        if library.ends_with(".so") || library.contains(".so.") {
            if !path.is_file() {
                return Err(format!("the library {library} does not exist"));
            }
            let dir = path.parent().unwrap_or(Path::new("."));
            runpath.push(dir.display().to_string());
            shared.push(path.to_path_buf());
        } else if library.contains('/') || library.ends_with(".a") {
            if !path.is_file() {
                return Err(format!("the library {library} does not exist"));
            }
            archive_paths.push(path.to_path_buf());
        } else {
            shared.push(find_shared(arch, &dirs, library)?);
        }
    }
    // The C library first: the entry needs it.
    let mut system: Vec<PathBuf> = if statically { Vec::new() } else { vec![find_shared(arch, &dirs, "c")?] };
    // And what glibc's `libc.so` adds to it, as `atexit`, which its shared
    // library does not have: installed with C's development files, and only
    // C code that calls them needs it.
    if !statically
        && let Some(nonshared) = dirs.iter().map(|d| d.join("libc_nonshared.a")).find(|p| archive_of(p, arch))
    {
        archive_paths.push(nonshared);
    }
    let mut undefined = Vec::new();
    for argument in runtime {
        if let Some(name) = argument.strip_prefix("-l") {
            let found = find_shared(arch, &dirs, name)?;
            if !system.contains(&found) {
                system.push(found);
            }
        } else if let Some(symbol) = argument.strip_prefix("-Wl,-u,") {
            undefined.push(symbol.to_string());
        } else {
            archive_paths.push(PathBuf::from(argument));
        }
    }
    // glibc's dynamic loader defines some of what C code uses, such as
    // `__stack_chk_guard` on aarch64.
    let loader = PathBuf::from(interpreter(arch));
    if !statically && is_elf(&loader, arch) && !system.contains(&loader) {
        system.push(loader);
    }
    let files: Vec<(String, Mapped)> =
        archive_paths.iter().map(|p| Ok((p.display().to_string(), Mapped::open(p)?))).collect::<Result<_, String>>()?;
    // An object among them, as the start file of a static executable,
    // comes in whole.
    let (archive_data, object_data): (Vec<_>, Vec<_>) = files.into_iter().partition(|(_, d)| d.starts_with(b"!<arch>"));
    let indexes: Vec<Option<Mapped>> =
        archive_data.iter().map(|(name, data)| kept_index(Path::new(name), data)).collect();
    let shared_data: Vec<(String, Mapped)> = shared
        .iter()
        .chain(&system)
        .map(|p| Ok((p.display().to_string(), Mapped::open(p)?)))
        .collect::<Result<_, String>>()?;
    let inputs = elf::Inputs {
        arch,
        objects: std::iter::once(("the program".to_string(), object))
            .chain(object_data.iter().map(|(n, d)| (n.clone(), &d[..])))
            .collect(),
        archives: with_indexes(&archive_data, &indexes),
        shared: shared_data.iter().map(|(n, d)| (n.clone(), &d[..])).collect(),
        always_needed: shared.len(),
        runpath,
        interpreter: (!statically && exports.is_none()).then(|| interpreter(arch).into()),
        // musl's start file relocates a static executable before `main`.
        entry: if statically { "_start" } else { "tondo_rt_start" }.into(),
        undefined,
        library: exports.map(|exports| (name, exports)),
        strip,
        recordable,
        layout: crate::driver::layout_seed(),
    };
    let bytes = elf::link(inputs).map_err(|message| match message.strip_prefix("undefined: ") {
        Some(names) => undefined_functions(&names.split(' ').collect::<Vec<_>>()),
        None => message,
    })?;
    write_output(output, &bytes)?;
    Ok(())
}

/// What to do about the functions that no library defines: which file has
/// those of libgcc, the library of a C compiler, as no library's name says it.
pub(crate) fn undefined_functions(names: &[&str]) -> String {
    let (own, others): (Vec<&str>, Vec<&str>) = names.iter().partition(|name| of_libgcc(name));
    let listed = |names: &[&str]| names.iter().map(|name| format!("`{name}`")).collect::<Vec<_>>().join(", ");
    let mut said = Vec::new();
    if !others.is_empty() {
        said.push(format!(
            "no linked library defines the C function {}: add its library to `[native] libraries` in tondo.toml, or pass `--link <library>` to `tondo run` or `tondo build`",
            listed(&others)
        ));
    }
    if !own.is_empty() {
        said.push(format!(
            "no linked library defines the C function {}, of the C compiler's own library: pass `--link \"$(cc -print-libgcc-file-name)\"` to `tondo run` or `tondo build`, or add the file that command prints to `[native] libraries` in tondo.toml",
            listed(&own)
        ));
    }
    said.join("\n")
}

/// Whether a function is one of libgcc's that Tondo's runtime does not bring:
/// its arithmetic ends in the type it is of, as `__mulxc3`, on `long double _Complex`.
fn of_libgcc(name: &str) -> bool {
    const TYPES: [&str; 15] =
        ["hf", "bf", "sf", "df", "xf", "tf", "hc", "sc", "dc", "xc", "tc", "si", "di", "ti", "bitint"];
    let arithmetic = |name: &str| TYPES.iter().any(|ty| name.trim_end_matches(['2', '3', '4']).ends_with(ty));
    name.strip_prefix("__").is_some_and(|name| {
        ["clear_cache", "enable_execute_stack"].contains(&name)
            || ["aarch64_", "cpu_", "bid_"].iter().any(|start| name.starts_with(start))
            || arithmetic(name)
    })
}

/// Writes what a linker made, executable: aside and renamed into place, a
/// file of its own. macOS keeps the signature of a program it ran with its
/// file, and kills one written over it in place.
fn write_output(output: &Path, bytes: &[u8]) -> Result<(), String> {
    let aside = output.with_file_name(format!(
        ".{}.{}",
        output.file_name().map_or_else(Default::default, |name| name.to_string_lossy()),
        crate::driver::aside()
    ));
    let cannot = |e: std::io::Error| format!("cannot write {}: {e}", output.display());
    std::fs::write(&aside, bytes).map_err(cannot)?;
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        let _ = std::fs::set_permissions(&aside, std::fs::Permissions::from_mode(0o755));
    }
    std::fs::rename(&aside, output).map_err(|e| {
        let _ = std::fs::remove_file(&aside);
        cannot(e)
    })
}

/// The archives as the linkers read them, each with its index if it has one.
fn with_indexes<'a>(data: &'a [(String, Mapped)], indexes: &'a [Option<Mapped>]) -> Vec<core::Archive<'a>> {
    let archive = |((name, data), index): (&'a (String, Mapped), &'a Option<Mapped>)| core::Archive {
        name: name.clone(),
        data,
        index: index.as_deref(),
    };
    data.iter().zip(indexes).map(archive).collect()
}

/// The index of the symbols of an archive of the runtime in the cache,
/// kept beside it: made by the first link that needs it, read in place by
/// the others (`core::index_symbols`); none for any other archive.
fn kept_index(path: &Path, data: &[u8]) -> Option<Mapped> {
    if !path.starts_with(crate::driver::cache_dir().join("runtime")) {
        return None;
    }
    let mut kept = path.as_os_str().to_owned();
    kept.push(".index");
    let kept = PathBuf::from(kept);
    if !kept.is_file() {
        crate::driver::write_atomic(&kept, &core::index_symbols(data)?).ok()?;
    }
    Mapped::open(&kept).ok()
}

/// The dynamic loader this `tondo` would ask for on its own machine.
pub(crate) fn host_interpreter() -> &'static str {
    interpreter(if cfg!(target_arch = "aarch64") { elf::Arch::Aarch64 } else { elf::Arch::X86_64 })
}

/// The dynamic loader of the system's C library.
fn interpreter(arch: elf::Arch) -> &'static str {
    match (cfg!(target_env = "musl"), arch) {
        (false, elf::Arch::X86_64) => "/lib64/ld-linux-x86-64.so.2",
        (false, elf::Arch::Aarch64) => "/lib/ld-linux-aarch64.so.1",
        (true, elf::Arch::X86_64) => "/lib/ld-musl-x86_64.so.1",
        (true, elf::Arch::Aarch64) => "/lib/ld-musl-aarch64.so.1",
    }
}

/// Where the system keeps its libraries: what `/etc/ld.so.conf` lists, then
/// the usual places.
fn search_dirs(arch: elf::Arch) -> Vec<PathBuf> {
    let triplet = match arch {
        elf::Arch::X86_64 => "x86_64-linux-gnu",
        elf::Arch::Aarch64 => "aarch64-linux-gnu",
    };
    let mut dirs = Vec::new();
    read_conf(Path::new("/etc/ld.so.conf"), &mut dirs, 0);
    for dir in [
        format!("/lib/{triplet}"),
        format!("/usr/lib/{triplet}"),
        "/lib64".into(),
        "/usr/lib64".into(),
        "/lib".into(),
        "/usr/lib".into(),
        "/usr/local/lib".into(),
    ] {
        let dir = PathBuf::from(dir);
        if !dirs.contains(&dir) {
            dirs.push(dir);
        }
    }
    dirs
}

fn read_conf(path: &Path, dirs: &mut Vec<PathBuf>, depth: u32) {
    let Ok(text) = std::fs::read_to_string(path) else { return };
    for line in text.lines() {
        let line = line.split('#').next().unwrap_or_default().trim();
        if let Some(pattern) = line.strip_prefix("include") {
            let pattern = pattern.trim();
            let (dir, suffix) = match pattern.rsplit_once("/*") {
                Some((dir, suffix)) => (dir, suffix),
                None => (pattern, ""),
            };
            let Ok(entries) = std::fs::read_dir(dir) else { continue };
            let mut files: Vec<PathBuf> =
                entries.flatten().map(|e| e.path()).filter(|p| p.to_string_lossy().ends_with(suffix)).collect();
            files.sort();
            for file in files.into_iter().filter(|_| depth < 4) {
                read_conf(&file, dirs, depth + 1);
            }
        } else if line.starts_with('/') && !dirs.contains(&PathBuf::from(line)) {
            dirs.push(PathBuf::from(line));
        }
    }
}

/// The shared library `-lname` links: by the name the system's own
/// libraries run with, then `libname.so`, then the newest `libname.so.N`.
fn find_shared(arch: elf::Arch, dirs: &[PathBuf], name: &str) -> Result<PathBuf, String> {
    let musl = cfg!(target_env = "musl");
    let known: &[&str] = match name {
        // musl keeps all of these in its C library.
        "c" | "m" | "pthread" | "dl" | "rt" | "util" if musl => {
            &["libc.so", "ld-musl-x86_64.so.1", "ld-musl-aarch64.so.1"]
        }
        "c" => &["libc.so.6"],
        "m" => &["libm.so.6"],
        "pthread" => &["libpthread.so.0", "libc.so.6"],
        "dl" => &["libdl.so.2", "libc.so.6"],
        "rt" => &["librt.so.1", "libc.so.6"],
        "util" => &["libutil.so.1", "libc.so.6"],
        "gcc_s" => &["libgcc_s.so.1"],
        _ => &[],
    };
    let fits = |path: &Path| is_elf(path, arch);
    for file in known {
        if let Some(found) = dirs.iter().map(|d| d.join(file)).find(|p| fits(p)) {
            return Ok(found);
        }
    }
    let plain = format!("lib{name}.so");
    if let Some(found) = dirs.iter().map(|d| d.join(&plain)).find(|p| fits(p)) {
        return Ok(found);
    }
    for dir in dirs {
        let Ok(entries) = std::fs::read_dir(dir) else { continue };
        let mut versioned: Vec<PathBuf> = entries
            .flatten()
            .map(|e| e.path())
            .filter(|p| p.file_name().is_some_and(|n| n.to_string_lossy().starts_with(&format!("{plain}."))))
            .filter(|p| fits(p))
            .collect();
        versioned.sort_by_key(|p| version_key(p));
        if let Some(found) = versioned.pop() {
            return Ok(found);
        }
    }
    Err(format!(
        "the library `{name}` is not installed: no {plain} in {}",
        dirs.iter().map(|d| d.display().to_string()).collect::<Vec<_>>().join(", ")
    ))
}

/// The numbers after `.so.`, to find the newest.
fn version_key(path: &Path) -> Vec<u64> {
    let name = path.file_name().unwrap_or_default().to_string_lossy();
    let after = name.split(".so.").nth(1).unwrap_or_default();
    after.split('.').map(|n| n.parse().unwrap_or(0)).collect()
}

/// Whether a file is a 64-bit ELF file for `arch`, not a linker script or
/// a library of another word size.
fn is_elf(path: &Path, arch: elf::Arch) -> bool {
    use std::io::Read;
    let mut header = [0u8; 20];
    let Ok(mut file) = std::fs::File::open(path) else { return false };
    file.read_exact(&mut header).is_ok() && elf_of(&header, arch)
}

/// Whether an archive's objects are of `arch`, as its first says.
fn archive_of(path: &Path, arch: elf::Arch) -> bool {
    let Ok(data) = std::fs::read(path) else { return false };
    let Ok(archive) = object::read::archive::ArchiveFile::parse(&*data) else { return false };
    let first = archive.members().flatten().next().and_then(|member| member.data(&*data).ok());
    first.is_some_and(|object| elf_of(object, arch))
}

fn elf_of(header: &[u8], arch: elf::Arch) -> bool {
    let wanted = match arch {
        elf::Arch::X86_64 => object::elf::EM_X86_64,
        elf::Arch::Aarch64 => object::elf::EM_AARCH64,
    };
    header.len() >= 20
        && header.starts_with(b"\x7fELF")
        && header[4] == 2
        && u16::from_le_bytes([header[18], header[19]]) == wanted.0
}

/// Links a Mach-O executable. The system's libraries are not on disk, so
/// they are named by the paths they load from, and what they define is
/// bound by name when the program starts.
fn link_macho(
    object: &[u8],
    archives: &[PathBuf],
    runtime: &[String],
    native: &[String],
    output: &Path,
    product: &Product,
) -> Result<(), String> {
    let (strip, exports, recordable) = match product {
        Product::Executable { strip, recordable, .. } => (*strip, None, *recordable),
        Product::Library { exports } => (false, Some(exports.to_vec()), false),
    };
    let arch = if cfg!(target_arch = "aarch64") { macho::Arch::Arm64 } else { macho::Arch::X86_64 };
    let mut archive_paths: Vec<PathBuf> = archives.to_vec();
    let mut dylibs: Vec<String> = vec!["/usr/lib/libSystem.B.dylib".into()];
    let mut rpaths: Vec<String> = Vec::new();
    let add = |dylib: String, dylibs: &mut Vec<String>| {
        if !dylibs.contains(&dylib) {
            dylibs.push(dylib);
        }
    };
    let dirs = ["/opt/homebrew/lib", "/usr/local/lib", "/usr/lib"];
    // `-lname` as the system and package managers install it.
    let library = |name: &str| -> String {
        match name {
            "System" | "c" | "m" | "pthread" | "dl" => "/usr/lib/libSystem.B.dylib".into(),
            "iconv" => "/usr/lib/libiconv.2.dylib".into(),
            _ => dirs
                .iter()
                .map(|d| Path::new(d).join(format!("lib{name}.dylib")))
                .find(|p| p.is_file())
                .map_or(format!("/usr/lib/lib{name}.dylib"), |p| p.display().to_string()),
        }
    };
    let mut arguments = runtime.iter();
    while let Some(argument) = arguments.next() {
        if argument == "-framework" {
            if let Some(name) = arguments.next() {
                add(format!("/System/Library/Frameworks/{name}.framework/Versions/A/{name}"), &mut dylibs);
            }
        } else if let Some(name) = argument.strip_prefix("-l") {
            add(library(name), &mut dylibs);
        } else {
            archive_paths.push(PathBuf::from(argument));
        }
    }
    for entry in native {
        let path = Path::new(entry);
        if let Some(name) = entry.strip_prefix("static:") {
            let file = format!("lib{name}.a");
            let found = dirs.iter().map(|d| Path::new(d).join(&file)).find(|p| p.is_file());
            archive_paths.push(found.ok_or_else(|| {
                format!("no static library {file} in the system's library paths; give its file instead, as \"vendor/{file}\"")
            })?);
        } else if entry.ends_with(".dylib") {
            if !path.is_file() {
                return Err(format!("the library {entry} does not exist"));
            }
            let dir = path.parent().unwrap_or(Path::new(".")).display().to_string();
            if !rpaths.contains(&dir) {
                rpaths.push(dir);
            }
            add(path.display().to_string(), &mut dylibs);
        } else if entry.contains('/') || entry.ends_with(".a") {
            if !path.is_file() {
                return Err(format!("the library {entry} does not exist"));
            }
            archive_paths.push(path.to_path_buf());
        } else {
            add(library(entry), &mut dylibs);
        }
    }
    let archive_data: Vec<(String, Mapped)> =
        archive_paths.iter().map(|p| Ok((p.display().to_string(), Mapped::open(p)?))).collect::<Result<_, String>>()?;
    let indexes: Vec<Option<Mapped>> =
        archive_paths.iter().zip(&archive_data).map(|(p, (_, d))| kept_index(p, d)).collect();
    let identifier = output.file_name().map_or("a.out".into(), |n| n.to_string_lossy().into_owned());
    let inputs = macho::Inputs {
        arch,
        objects: vec![("the program".into(), object)],
        archives: with_indexes(&archive_data, &indexes),
        dylibs,
        rpaths,
        entry: "_main".into(),
        // Mach-O names C's symbols with a leading underscore.
        library: exports
            .map(|exports| (format!("@rpath/{identifier}"), exports.iter().map(|e| format!("_{e}")).collect())),
        strip,
        identifier,
        recordable,
        layout: crate::driver::layout_seed(),
    };
    let bytes = macho::link(inputs)?;
    write_output(output, &bytes)?;
    Ok(())
}

#[cfg(test)]
mod tests {
    /// `driver`'s test asks the runtime that is built, which is this system's. What only the
    /// other has is held here, by the text.
    #[test]
    fn no_linker_takes_a_function_that_only_the_other_system_wraps() {
        let calls = include_str!("../../../tondo-runtime/src/replay/calls.rs");
        for (system, taken) in [("linux", super::macho::RECORDED), ("macos", super::elf::RECORDED)] {
            let group = format!("#[cfg(target_os = \"{system}\")]\nleft_out! {{");
            let (_, names) = calls.split_once(&group).expect("the group of what only that system has");
            let names = names.split('}').next().unwrap_or_default().split_whitespace();
            // One may be left out there and wrapped here, as `sendfile`.
            let apart = |name: &str| calls.contains(&format!("{name}("));
            let wrong: Vec<_> = names.filter(|name| taken.contains(name) && !apart(name)).collect();
            assert!(wrong.is_empty(), "only {system} has a wrapper of {wrong:?}, which the other's linker takes");
        }
    }
}
