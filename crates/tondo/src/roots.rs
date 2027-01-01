//! Where a program's sources came from (toolchain 7.6): a table of the
//! repository and commit of the program and of each dependency, with a hash
//! of each file and how it was built, which the executable keeps and dumps
//! carry. With it a tool tells when the files at hand are not those of the
//! build, and gets those that were, from the place they came from.
//!
//! A table, and the names of files a program's lines give, come with a dump
//! or a recording from anywhere: a name is used only when it is one a build
//! gives its files (`clean`), and it is read below the directory it names a
//! file of, through `confined.rs`. What comes from a repository is kept in
//! the cache under the hash of where it came from, never under its name.

use crate::confined::Root as Below;
use crate::fetch::{Clone, Commit, Repository};
use crate::source::SourceMap;
use std::collections::BTreeMap;
use std::path::{Path, PathBuf};
use std::process::Command;

/// What starts the table in an executable, where a tool looks for it.
pub const MAGIC: &str = "TONDOROOTS1\n";

/// What ends it.
const END: &str = "END\n";

/// A repository at a commit: what its files are named from in the program,
/// and the directory of the package inside it.
#[derive(Clone, Debug, PartialEq)]
pub struct Root {
    pub prefix: String,
    pub repository: String,
    pub commit: String,
    pub directory: String,
}

#[derive(Clone, Debug, Default, PartialEq)]
pub struct Roots {
    pub roots: Vec<Root>,
    /// Each file of the program but the standard library's, by its hash.
    pub files: BTreeMap<String, String>,
    /// The project's `[source] url`.
    pub template: Option<String>,
    /// How it was built: `debug` or `release`, and the level of processor,
    /// as `--cpu` names it; empty in a table of before they were kept.
    pub build: Option<(String, String)>,
}

/// The repository of a directory: where its root is, its first remote
/// without credentials, and the commit it is at.
fn repository_of(dir: &Path) -> Option<(PathBuf, String, String)> {
    let git = crate::built::repository(dir)?;
    let commit = crate::built::commit(&git)?;
    let ask = |args: &[&str]| {
        let output = Command::new("git").arg("-C").arg(dir).args(args).output().ok()?;
        output.status.success().then(|| String::from_utf8_lossy(&output.stdout).trim().to_string())
    };
    let remote = ask(&["config", "--get", "remote.origin.url"])?;
    let top = ask(&["rev-parse", "--show-toplevel"])?;
    Some((PathBuf::from(top), without_credentials(&remote), commit))
}

/// A repository's address as it can be shown: a token in it never leaves
/// the machine that built the program.
pub fn without_credentials(url: &str) -> String {
    let Some((scheme, rest)) = url.split_once("://") else { return url.to_string() };
    let (authority, path) = rest.split_once('/').unwrap_or((rest, ""));
    let Some((user, host)) = authority.rsplit_once('@') else { return url.to_string() };
    match scheme {
        // A name that says who, as `git@`, and no more.
        "ssh" => format!("ssh://{}@{host}/{path}", user.split(':').next().unwrap_or(user)),
        _ => format!("{scheme}://{host}/{path}"),
    }
}

/// A dependency's name, directory, and the repository and commit it was
/// fetched from.
pub type Dependency = (String, PathBuf, Option<(String, String)>);

/// What a build says of where it comes from: the project's directory, its
/// dependencies, and `[source] url`.
#[derive(Clone, Debug, Default)]
pub struct Project {
    pub dir: PathBuf,
    pub dependencies: Vec<Dependency>,
    pub template: Option<String>,
}

/// The table of a build, as the executable keeps it: `debug` or not, for
/// the level of processor `cpu`.
pub fn table(project: &Project, sources: &SourceMap, debug: bool, cpu: &str) -> String {
    let mut roots = Vec::new();
    let mut root_of = |prefix: String, dir: &Path, pinned: Option<&(String, String)>| {
        let (repository, commit, directory) = match pinned {
            Some((url, commit)) => (without_credentials(url), commit.clone(), String::new()),
            None => {
                let Some((top, repository, commit)) = repository_of(dir) else { return };
                let inside = dir.canonicalize().ok().and_then(|d| Some(d.strip_prefix(&top).ok()?.to_path_buf()));
                (repository, commit, inside.unwrap_or_default().to_string_lossy().into_owned())
            }
        };
        roots.push(Root { prefix, repository, commit, directory });
    };
    root_of(String::new(), &project.dir, None);
    for (name, dir, origin) in &project.dependencies {
        root_of(format!("{name}/"), dir, origin.as_ref());
    }
    let build = Some((if debug { "debug" } else { "release" }.to_string(), cpu.to_string()));
    Roots { roots, files: hashes(sources), template: project.template.clone(), build }.text()
}

/// The hash of each file of a program but the standard library's, by its
/// name, as a table keeps them.
pub fn hashes(sources: &SourceMap) -> BTreeMap<String, String> {
    sources
        .files()
        .filter(|file| !file.logical.starts_with('<') && !file.logical.is_empty())
        .map(|file| (file.logical.clone(), hash(file.text.as_bytes())))
        .collect()
}

/// The hash a table keeps of a file.
pub fn hash(bytes: &[u8]) -> String {
    crate::driver::fingerprint(&[bytes])
}

impl Roots {
    fn text(&self) -> String {
        let mut text = MAGIC.to_string();
        for root in &self.roots {
            let Root { prefix, repository, commit, directory } = root;
            text.push_str(&format!("R\t{prefix}\t{repository}\t{commit}\t{directory}\n"));
        }
        for (file, hash) in &self.files {
            text.push_str(&format!("F\t{file}\t{hash}\n"));
        }
        if let Some(template) = &self.template {
            text.push_str(&format!("U\t{template}\n"));
        }
        if let Some((mode, cpu)) = &self.build {
            text.push_str(&format!("B\t{mode}\t{cpu}\n"));
        }
        text.push_str(END);
        text
    }

    pub fn parse(text: &str) -> Roots {
        let mut roots = Roots::default();
        for line in text.lines() {
            // A line whose names a build would not give is dropped: the
            // table may come from anywhere.
            match line.split('\t').collect::<Vec<_>>().as_slice() {
                ["R", prefix, repository, commit, directory]
                    if (prefix.is_empty() || prefix.strip_suffix('/').is_some_and(clean))
                        && (directory.is_empty() || clean(directory))
                        && Commit::new(commit).is_ok() =>
                {
                    roots.roots.push(Root {
                        prefix: prefix.to_string(),
                        repository: repository.to_string(),
                        commit: commit.to_string(),
                        directory: directory.to_string(),
                    })
                }
                ["F", file, hash] if clean(file) => drop(roots.files.insert(file.to_string(), hash.to_string())),
                ["U", template] => roots.template = Some(template.to_string()),
                ["B", mode, cpu] => roots.build = Some((mode.to_string(), cpu.to_string())),
                _ => {}
            }
        }
        roots
    }

    /// The table in an executable.
    pub fn of_executable(path: &Path) -> Result<Roots, String> {
        let bytes = std::fs::read(path).map_err(|e| format!("cannot read {}: {e}", path.display()))?;
        let text = Roots::text_in(&bytes).ok_or_else(|| format!("{} says nothing of its sources", path.display()))?;
        Ok(Roots::parse(&text))
    }

    /// The table's text in the bytes of an executable.
    pub fn text_in(bytes: &[u8]) -> Option<String> {
        let magic = MAGIC.as_bytes();
        let start = bytes.windows(magic.len()).position(|window| window == magic)?;
        let end = END.as_bytes();
        let length = bytes[start..].windows(end.len()).position(|window| window == end).unwrap_or(0);
        Some(String::from_utf8_lossy(&bytes[start..start + length]).into_owned())
    }

    /// The repository a file of the program is in, and its path there.
    pub fn place(&self, file: &str) -> Option<(&Root, String)> {
        if !clean(file) {
            return None;
        }
        let root = self.roots.iter().filter(|r| file.starts_with(&r.prefix)).max_by_key(|r| r.prefix.len())?;
        let inside = &file[root.prefix.len()..];
        let path = match root.directory.as_str() {
            "" => inside.to_string(),
            directory => format!("{directory}/{inside}"),
        };
        Some((root, path))
    }

    /// The page of a line of a file at its provider.
    pub fn link(&self, file: &str, line: u64) -> Option<String> {
        let (root, path) = self.place(file)?;
        let own = self.template.as_deref().filter(|_| root.prefix.is_empty());
        let (host, repository) = address(&root.repository)?;
        let template = own.map(str::to_string).or_else(|| provider(&host))?;
        Some(
            template
                .replace("{host}", &host)
                .replace("{repo}", &repository)
                .replace("{commit}", &root.commit)
                .replace("{path}", &path)
                .replace("{line}", &line.to_string()),
        )
    }

    /// One line of what a build came from, for a person.
    pub fn summary(&self) -> Option<String> {
        let root = self.roots.first().filter(|root| root.prefix.is_empty())?;
        let (host, repository) = address(&root.repository).unwrap_or((String::new(), root.repository.clone()));
        let short = &root.commit[..root.commit.len().min(10)];
        let place = if host.is_empty() { repository } else { format!("{host}/{repository}") };
        Some(format!("built from {place} at {short}"))
    }
}

/// The host of a repository and its path there, without `.git`.
fn address(url: &str) -> Option<(String, String)> {
    let (host, path) = match url.split_once("://") {
        Some(("file", _)) => return None,
        Some((_, rest)) => rest.split_once('/')?,
        None => url.split_once(':')?,
    };
    let host = host.rsplit('@').next()?.split(':').next()?;
    let path = path.trim_matches('/').trim_end_matches(".git");
    // Azure's SSH address, as its web pages have it.
    if let Some(rest) = path.strip_prefix("v3/").filter(|_| host == "ssh.dev.azure.com") {
        let (project, name) = rest.rsplit_once('/')?;
        return Some(("dev.azure.com".into(), format!("{project}/_git/{name}")));
    }
    Some((host.to_string(), path.to_string()))
}

/// How the known providers write the page of a line of a file.
fn provider(host: &str) -> Option<String> {
    let page = if host.contains("github") {
        "https://{host}/{repo}/blob/{commit}/{path}#L{line}"
    } else if host.contains("gitlab") {
        "https://{host}/{repo}/-/blob/{commit}/{path}#L{line}"
    } else if host.contains("bitbucket") {
        "https://{host}/{repo}/src/{commit}/{path}#lines-{line}"
    } else if host.contains("codeberg") || host.contains("gitea") || host.contains("forgejo") {
        "https://{host}/{repo}/src/commit/{commit}/{path}#L{line}"
    } else if host == "dev.azure.com" {
        "https://{host}/{repo}?path=/{path}&version=GC{commit}&line={line}"
    } else {
        return None;
    };
    Some(page.to_string())
}

/// Where a file of a build is for a tool that shows it.
#[derive(Clone, Debug, PartialEq)]
pub enum Found {
    /// Here, as it was built.
    Same(PathBuf),
    /// Here, but it changed since the build, and nothing else has it: with
    /// the build's hash and the file's.
    Changed(PathBuf),
    /// Not here, or not as it was: at a commit of a repository.
    Elsewhere,
    /// Neither here nor anywhere the table knows.
    Lost,
}

impl Roots {
    /// Where a file recorded by the build is, for a tool that runs in
    /// `root`. A program that runs here, `live`, gives its local names as
    /// they are, while this lookup still uses the build's file table to
    /// decide what may come from a repository. A dump's or a recording's may
    /// come from anywhere: a file outside that table is `Lost`, and one in it
    /// is read below `root`, so that a link that leaves it is nothing there.
    pub fn find(&self, root: &Path, file: &str, live: bool) -> Found {
        if !clean(file) {
            return Found::Lost;
        }
        // The standard library's comes with `tondo`.
        if file.starts_with("<std>/") {
            return Found::Elsewhere;
        }
        let Some(known) = self.files.get(file) else {
            return Found::Lost;
        };
        let here = root.join(file);
        let read = match live {
            true => std::fs::read(&here),
            false => read_below(root, file),
        };
        match (read, self.place(file)) {
            (Ok(text), _) if hash(&text) == *known => Found::Same(here),
            (_, Some((root, _))) if !root.repository.is_empty() => Found::Elsewhere,
            (Ok(_), _) => Found::Changed(here),
            _ => Found::Lost,
        }
    }

    /// Look up the build's copy locally. Only the caller may allow Git to
    /// use its credentials with the repository named by the build.
    /// The file stays in the cache, under the hash of its
    /// repository, commit and path.
    pub fn fetch(&self, file: &str, fetch_sources: bool) -> Result<(PathBuf, Vec<u8>), String> {
        if !clean(file) {
            return Err(format!("`{file}` is not a name a build gives its files"));
        }
        if let Some(name) = file.strip_prefix("<std>/") {
            return standard(name);
        }
        let built = self.files.get(file).ok_or_else(|| format!("`{file}` is not a file of the build"))?;
        let (root, path) = self.place(file).ok_or_else(|| format!("no repository is known for {file}"))?;
        kept(&[&root.repository, &root.commit, &path], file, built, || {
            // What fetching the dependency left in the cache, read below it.
            let checkout = crate::driver::cache_dir().join("deps").join(format!("git-{}", root.commit));
            match read_below(&checkout, &path) {
                Ok(bytes) => Ok(bytes),
                Err(_) if fetch_sources => from_repository(&root.repository, &root.commit, &path),
                Err(_) => Err(format!(
                    "{file} is not cached. If you trust the build's repository, pass --fetch-sources to allow Git to use your credentials"
                )),
            }
        })
    }
}

/// Whether `name` is one a build gives its files, which a table or a
/// program's lines may hold: `plain`, or a file of the standard library's
/// whose name after its `<std>/` is.
pub fn clean(name: &str) -> bool {
    plain(name.strip_prefix("<std>/").unwrap_or(name))
}

/// Whether `name` names a file below a directory, as a build and a
/// manifest name their files: relative, its parts separated by `/`, none
/// of them empty, `.` or `..`, and no `\` or NUL in it.
pub fn plain(name: &str) -> bool {
    !name.contains(['\\', '\0']) && name.split('/').all(|part| !part.is_empty() && part != "." && part != "..")
}

/// The bytes of the regular file `name` below `dir`, reached without
/// leaving it; an empty `dir` is the directory here, as `dir.join(name)`
/// takes it.
fn read_below(dir: &Path, name: &str) -> std::io::Result<Vec<u8>> {
    let dir = if dir.as_os_str().is_empty() { Path::new(".") } else { dir };
    let mut bytes = Vec::new();
    std::io::Read::read_to_end(&mut Below::open(dir)?.open_regular(name)?, &mut bytes)?;
    Ok(bytes)
}

/// A repository or cache may provide only the bytes the build recorded for
/// `file`; its root and commit alone do not authorize different contents.
fn verify_hash(file: &str, built: &str, bytes: &[u8]) -> Result<(), String> {
    match hash(bytes) == built {
        true => Ok(()),
        false => Err(format!("{file} does not match the file recorded by the build")),
    }
}

/// The cache's copy of `file`, what `identity` names, as `bring` gives it
/// the first time: in `sources`, a directory only its user reads, under the
/// SHA-256 of `identity` and by the file's own name, as an editor shows it.
/// A copy there is read without following a link, and one written goes
/// through a file of its own and a rename, which replaces a link at its
/// name rather than write through it.
/// Return the checked bytes alongside the path so the editor never has
/// to reopen a name after checking what was there.
fn kept(
    identity: &[&str],
    file: &str,
    built: &str,
    bring: impl FnOnce() -> Result<Vec<u8>, String>,
) -> Result<(PathBuf, Vec<u8>), String> {
    use cap_fs_ext::{FollowSymlinks, OpenOptionsFollowExt};
    use std::io::Read;
    let sources = crate::driver::cache_dir().join("sources");
    let cannot = |what: &str, error: &dyn std::fmt::Display| format!("cannot {what} {}: {error}", sources.display());
    private(&sources).map_err(|e| cannot("make", &e))?;
    let below = Below::open(&sources).map_err(|e| cannot("open", &e))?;
    let mut named = Vec::new();
    for part in identity {
        named.extend_from_slice(&(part.len() as u64).to_le_bytes());
        named.extend_from_slice(part.as_bytes());
    }
    let key = crate::hash::sha256_hex(&named);
    let name = file.rsplit('/').next().unwrap_or(file);
    let copy = format!("{key}/{name}");
    let mut options = cap_std::fs::OpenOptions::new();
    options.read(true).follow(FollowSymlinks::No);
    let cached = below.open_file(&copy, &options);
    let missing = cached.is_err();
    let bytes = match cached {
        Ok(mut input) => {
            let mut bytes = Vec::new();
            input.read_to_end(&mut bytes).map_err(|e| cannot("read in", &e))?;
            bytes
        }
        Err(_) => bring()?,
    };
    verify_hash(file, built, &bytes)?;
    if missing {
        let directory = match below.unlinked(&key) {
            Ok(directory) => directory,
            Err(crate::confined::Unlinked::Link(_)) => return Err(cannot("use a link in", &key)),
            Err(crate::confined::Unlinked::Failed(error)) => return Err(cannot("make a directory in", &error)),
        };
        crate::confined::write_beside(&directory, name.as_ref(), &bytes, None).map_err(|e| cannot("write in", &e))?;
    }
    Ok((sources.join(copy), bytes))
}

/// Makes `dir`, readable by its user alone.
fn private(dir: &Path) -> std::io::Result<()> {
    use std::os::unix::fs::{DirBuilderExt, PermissionsExt};
    std::fs::DirBuilder::new().recursive(true).mode(0o700).create(dir)?;
    std::fs::set_permissions(dir, std::fs::Permissions::from_mode(0o700))
}

/// A file of the standard library, as this `tondo` has it, kept under the
/// hash of its text.
fn standard(name: &str) -> Result<(PathBuf, Vec<u8>), String> {
    let path = name.strip_suffix(".to").unwrap_or(name);
    let text = crate::stdlib::file(path).ok_or_else(|| format!("the standard library has no {name}"))?;
    kept(&["<std>", text, name], name, &hash(text.as_bytes()), || Ok(text.as_bytes().to_vec()))
}

/// A file at a commit: a repository without its files is cloned once, and
/// git brings each file as it is asked for.
fn from_repository(url: &str, commit: &str, path: &str) -> Result<Vec<u8>, String> {
    let cache = crate::driver::cache_dir().join("git");
    std::fs::create_dir_all(&cache).map_err(|e| format!("cannot create {}: {e}", cache.display()))?;
    let repository = cache.join(crate::driver::fingerprint(&[url.as_bytes()]));
    let (address, id) = (Repository::new(url)?, Commit::new(commit)?);
    let unreachable = |e: String| format!("cannot reach {url}: {e}");
    let repository = Clone::of(&address, &["--filter=blob:none"], repository).map_err(unreachable)?;
    if !repository.has(&id) {
        repository.bring(&id, &["--filter=blob:none"]).map_err(unreachable)?;
    }
    repository.file(&id, path).map_err(|_| format!("{url} has no {path} at {commit}"))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn roots(repository: &str, directory: &str) -> Roots {
        let root = Root {
            prefix: String::new(),
            repository: repository.into(),
            commit: "abc123".into(),
            directory: directory.into(),
        };
        Roots { roots: vec![root], ..Roots::default() }
    }

    #[test]
    fn no_credential_is_kept() {
        assert_eq!(without_credentials("https://user:token@github.com/a/b.git"), "https://github.com/a/b.git");
        assert_eq!(without_credentials("https://token@gitlab.com/a/b"), "https://gitlab.com/a/b");
        assert_eq!(without_credentials("ssh://git:secret@host.com/a/b.git"), "ssh://git@host.com/a/b.git");
        assert_eq!(without_credentials("git@github.com:a/b.git"), "git@github.com:a/b.git");
        assert_eq!(without_credentials("https://github.com/a/b"), "https://github.com/a/b");
    }

    #[test]
    fn links_are_those_of_each_provider() {
        let link = |url: &str| roots(url, "services/api").link("src/main.to", 12);
        let expected = "https://github.com/a/b/blob/abc123/services/api/src/main.to#L12";
        assert_eq!(link("git@github.com:a/b.git").unwrap(), expected);
        assert_eq!(link("https://github.com/a/b.git").unwrap(), expected);
        assert_eq!(
            link("https://gitlab.com/g/s/b.git").unwrap(),
            "https://gitlab.com/g/s/b/-/blob/abc123/services/api/src/main.to#L12"
        );
        assert_eq!(
            link("git@bitbucket.org:a/b.git").unwrap(),
            "https://bitbucket.org/a/b/src/abc123/services/api/src/main.to#lines-12"
        );
        assert_eq!(
            link("https://codeberg.org/a/b").unwrap(),
            "https://codeberg.org/a/b/src/commit/abc123/services/api/src/main.to#L12"
        );
        let azure = "https://dev.azure.com/o/p/_git/b?path=/services/api/src/main.to&version=GCabc123&line=12";
        assert_eq!(link("git@ssh.dev.azure.com:v3/o/p/b").unwrap(), azure);
        assert_eq!(link("https://dev.azure.com/o/p/_git/b").unwrap(), azure);
        assert_eq!(link("https://git.acme.com/a/b.git"), None);
        assert_eq!(link("file:///repos/b"), None);
    }

    #[test]
    fn a_project_writes_how_its_own_host_links() {
        let mut roots = roots("https://git.acme.com/a/b.git", "");
        roots.template = Some("https://git.acme.com/{repo}/blob/{commit}/{path}#L{line}".into());
        let expected = "https://git.acme.com/a/b/blob/abc123/src/main.to#L3";
        assert_eq!(roots.link("src/main.to", 3).unwrap(), expected);
    }

    #[test]
    fn the_table_reads_as_it_was_written() {
        let (program, greet) = ("a".repeat(40), "d".repeat(64));
        let mut written = roots("https://github.com/a/b", "api");
        written.roots[0].commit = program.clone();
        written.roots.push(Root {
            prefix: "greet/".into(),
            repository: "https://github.com/c/greet".into(),
            commit: greet.clone(),
            directory: String::new(),
        });
        written.files.insert("src/main.to".into(), "1234".into());
        assert_eq!(Roots::parse(&written.text()), written);
        // The file of a dependency is in its repository, from its root.
        let (root, path) = written.place("greet/src/greet.to").unwrap();
        assert_eq!((root.commit.as_str(), path.as_str()), (greet.as_str(), "src/greet.to"));
        assert_eq!(written.place("src/main.to").unwrap().1, "api/src/main.to");
    }

    #[test]
    fn only_files_recorded_by_the_build_are_sources() {
        let here = Path::new(env!("CARGO_MANIFEST_DIR"));
        let file = "Cargo.toml";
        let mut recorded = roots("https://github.com/a/b", "");

        for live in [false, true] {
            assert_eq!(recorded.find(here, file, live), Found::Lost);
        }
        assert_eq!(recorded.fetch(file, true), Err(format!("`{file}` is not a file of the build")));

        let bytes = std::fs::read(here.join(file)).unwrap();
        recorded.files.insert(file.into(), hash(&bytes));
        assert_eq!(recorded.find(here, file, false), Found::Same(here.join(file)));
        assert_eq!(recorded.find(here, "<std>/http/server.to", false), Found::Elsewhere);
    }

    #[test]
    fn a_fetched_file_must_have_the_recorded_hash() {
        let bytes = b"fn main() {}\n";
        let built = hash(bytes);
        assert_eq!(verify_hash("src/main.to", &built, bytes), Ok(()));
        assert_eq!(
            verify_hash("src/main.to", &built, b"a different file\n"),
            Err("src/main.to does not match the file recorded by the build".into())
        );
    }

    /// A name a build would not give, in a table or as a frame names a
    /// file, reaches no file: the table drops it, and a tool neither places,
    /// finds nor fetches it.
    #[test]
    fn names_a_build_would_not_give_reach_no_file() {
        use crate::confined::confinement::{COMMITS, NAMES};
        let commit = "c".repeat(40);
        let mut wrong = Vec::new();
        for case in NAMES {
            let (name, why) = (case.name, case.why);
            let mut check = |what: &str, kept: bool| {
                if kept != case.clean {
                    wrong.push(format!("`{}` {what}: {kept}, not {}: {why}", name.escape_debug(), case.clean));
                }
            };
            let table = Roots::parse(&format!("R\t\thttps://github.com/a/b\t{commit}\t\nF\t{name}\t1234\n"));
            check("is kept as a file", table.files.contains_key(name));
            let prefix = Roots::parse(&format!("R\t{name}/\thttps://github.com/a/b\t{commit}\t\n"));
            check("is kept as a prefix", prefix.roots.len() == 1);
            // No directory is the package at the top of its repository.
            if !name.is_empty() {
                let directory = Roots::parse(&format!("R\t\thttps://github.com/a/b\t{commit}\t{name}\n"));
                check("is kept as a directory", directory.roots.len() == 1);
            }
            if !case.clean {
                check("is placed", table.place(name).is_some());
                check("is found", table.find(Path::new("."), name, false) != Found::Lost);
                check("is fetched", table.fetch(name, true).is_ok());
            }
        }
        for (commit, whole, why) in COMMITS {
            let table = Roots::parse(&format!("R\t\thttps://github.com/a/b\t{commit}\t\n"));
            if (table.roots.len() == 1) != *whole {
                wrong.push(format!("the commit `{commit}` is kept: {}, not {whole}: {why}", !whole));
            }
        }
        assert!(wrong.is_empty(), "{}", wrong.join("\n"));
    }
}
