//! Where the user's cache of Tondo is, and the directories that are one user's
//! alone. The compiler reads this file too, by `#[path]`: both find one cache.

use std::ffi::OsString;
use std::os::unix::fs::{DirBuilderExt, MetadataExt};
use std::path::{Path, PathBuf};

/// Makes `dir`, which only its user may read and write.
pub fn make(dir: &Path) -> std::io::Result<()> {
    std::fs::DirBuilder::new().mode(0o700).create(dir)
}

/// Whether `dir` is a directory, and no link to one, of this user's, that nobody
/// else may read or write.
pub fn alone(dir: &Path) -> bool {
    std::fs::symlink_metadata(dir)
        .is_ok_and(|m| m.is_dir() && m.uid() == unsafe { libc::geteuid() } && m.mode() & 0o077 == 0)
}

/// Where the user's caches are.
#[derive(Debug, PartialEq)]
pub enum Place {
    /// Where a variable that gives a whole path says, as another names a
    /// directory of wherever the command runs.
    Said(PathBuf),
    /// In the temporary directory, which other users write in too.
    Temporary(PathBuf),
}

impl Place {
    /// By what `XDG_CACHE_HOME` and `HOME` say, and the temporary directory.
    pub fn of(said: Option<OsString>, home: Option<OsString>, temporary: PathBuf) -> Place {
        let places = [said.map(PathBuf::from), home.map(|home| PathBuf::from(home).join(".cache"))];
        match places.into_iter().flatten().find(|place| place.is_absolute()) {
            Some(place) => Place::Said(place),
            None if temporary.is_absolute() => Place::Temporary(temporary),
            None => Place::Temporary("/tmp".into()),
        }
    }

    /// The cache of Tondo there. In the temporary directory it is one of the
    /// user's alone, made here, as what is in it runs: one that another made, or
    /// may write in, is passed over for the next name. Or why there is none.
    pub fn cache(&self) -> Result<PathBuf, String> {
        let temporary = match self {
            Place::Said(place) => return Ok(place.join("tondo")),
            Place::Temporary(temporary) => temporary,
        };
        let name = format!("tondo-cache-{}", unsafe { libc::geteuid() });
        let none = |why: String| format!("no cache in {}: {why}; set XDG_CACHE_HOME or HOME", temporary.display());
        for next in 0..NAMES {
            let dir = temporary.join(if next == 0 { name.clone() } else { format!("{name}-{next}") });
            let made = make(&dir);
            // It was there, or this process made it, or another of the user's.
            if alone(&dir) {
                return Ok(dir);
            }
            match made {
                Ok(()) => {
                    let _ = std::fs::remove_dir(&dir);
                    return Err(none("the disk does not keep a directory to its user".into()));
                }
                Err(e) if e.kind() == std::io::ErrorKind::AlreadyExists => {}
                Err(e) => return Err(none(format!("{name} cannot be made ({e})"))),
            }
        }
        Err(none(format!("{name} and the {} names after it are not this user's alone", NAMES - 1)))
    }
}

/// How many names are tried in the temporary directory.
const NAMES: usize = 100;

#[test]
fn the_cache_is_where_a_whole_path_says() {
    let found =
        |said: &str, home: &str, temporary: &str| Place::of(Some(said.into()), Some(home.into()), temporary.into());
    assert_eq!(found("/caches", "/home/ada", "/var/tmp").cache().unwrap(), Path::new("/caches/tondo"));
    for said in ["", "caches", "./caches"] {
        assert_eq!(found(said, "/home/ada", "/var/tmp").cache().unwrap(), Path::new("/home/ada/.cache/tondo"));
        assert_eq!(found(said, "", "/var/tmp"), Place::Temporary("/var/tmp".into()));
        assert_eq!(found(said, "home", ""), Place::Temporary("/tmp".into()));
    }
}

/// In the temporary directory the cache is a directory of the user's alone: no
/// link, nor one that others may read or write. Where there is none, it says so.
#[test]
fn a_cache_in_the_temporary_directory_is_the_users_alone() {
    use std::os::unix::fs::PermissionsExt;
    let base = std::env::temp_dir().join(format!("tondo-user-cache-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&base);
    std::fs::create_dir_all(&base).unwrap();
    let place = Place::Temporary(base.clone());
    let open = |dir: &Path| std::fs::set_permissions(dir, std::fs::Permissions::from_mode(0o777)).unwrap();
    let first = place.cache().unwrap();
    assert!(alone(&first) && place.cache().unwrap() == first);
    open(&first);
    let second = place.cache().unwrap();
    assert!(alone(&second) && second != first && place.cache().unwrap() == second);
    std::fs::rename(&second, base.join("elsewhere")).unwrap();
    std::os::unix::fs::symlink(base.join("elsewhere"), &second).unwrap();
    let third = place.cache().unwrap();
    assert!(alone(&third) && third != second && place.cache().unwrap() == third);
    // A file, and every name after it.
    std::fs::remove_dir(&third).unwrap();
    std::fs::write(&third, "").unwrap();
    for _ in 3..NAMES {
        open(&place.cache().unwrap());
    }
    let why = place.cache().unwrap_err();
    assert!(why.contains("the 99 names after it are not this user's alone; set XDG_CACHE_HOME or HOME"), "{why}");
    std::fs::remove_dir_all(&base).unwrap();
    let why = place.cache().unwrap_err();
    assert!(why.contains("cannot be made (") && !base.exists(), "{why}");
}
