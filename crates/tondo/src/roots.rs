//! Where a program's sources came from (toolchain 7.6): a table of the
//! repository and commit of the program and of each dependency, with a hash
//! of each file and how it was built, which the executable keeps and dumps
//! carry. With it a tool tells when the files at hand are not those of the
//! build, and gets those that were, from the place they came from.

use crate::source::SourceMap;
use std::collections::BTreeMap;
use std::io::Write;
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
            match line.split('\t').collect::<Vec<_>>().as_slice() {
                ["R", prefix, repository, commit, directory] if root_is_safe(prefix, commit, directory) => {
                    roots.roots.push(Root {
                        prefix: prefix.to_string(),
                        repository: repository.to_string(),
                        commit: commit.to_string(),
                        directory: directory.to_string(),
                    })
                }
                ["F", file, hash] if source_path_is_safe(file) => {
                    drop(roots.files.insert(file.to_string(), hash.to_string()))
                }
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
        if !source_path_is_safe(file) {
            return None;
        }
        let root = self
            .roots
            .iter()
            .filter(|r| root_is_safe(&r.prefix, &r.commit, &r.directory) && file.starts_with(&r.prefix))
            .max_by_key(|r| r.prefix.len())?;
        let inside = &file[root.prefix.len()..];
        let path = match root.directory.as_str() {
            "" => inside.to_string(),
            directory => format!("{directory}/{inside}"),
        };
        source_path_is_safe(&path).then_some((root, path))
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
    /// Where `file` is, for a tool that runs in `root`.
    pub fn find(&self, root: &Path, file: &str) -> Found {
        if !source_path_is_safe(file) {
            return Found::Lost;
        }
        // The standard library's comes with `tondo`.
        if file.starts_with("<std>/") {
            return Found::Elsewhere;
        }
        let here = root.join(file);
        let known = self.files.get(file);
        match (std::fs::read(&here), known, self.place(file)) {
            (Ok(text), Some(built), _) if hash(&text) == *built => Found::Same(here),
            (Ok(_), None, _) => Found::Same(here),
            (_, _, Some((root, _))) if !root.repository.is_empty() => Found::Elsewhere,
            (Ok(_), ..) => Found::Changed(here),
            _ => Found::Lost,
        }
    }

    /// The text of `file` at its commit, from what `tondo` has of its
    /// repository, or from there: only what that file needs, with the
    /// credentials `git` has. It stays in the cache, by its commit.
    pub fn fetch(&self, file: &str) -> Result<PathBuf, String> {
        if !source_path_is_safe(file) {
            return Err(format!("{file} is not a source path"));
        }
        if let Some(name) = file.strip_prefix("<std>/") {
            return standard(name);
        }
        let (root, path) = self.place(file).ok_or_else(|| format!("no repository is known for {file}"))?;
        let kept = source_cache(&[&root.repository, &root.commit, &path])?;
        if cached_source(&kept)? {
            return Ok(kept);
        }
        let bytes = match checkout_source(&root.commit, &path).and_then(|checkout| std::fs::read(checkout).ok()) {
            Some(bytes) => bytes,
            None => from_repository(&root.repository, &root.commit, &path)?,
        };
        keep_source(&kept, &bytes)?;
        Ok(kept)
    }
}

/// Whether a source-table path is relative and has no `.` or `..` part.
pub(crate) fn source_path_is_safe(path: &str) -> bool {
    !path.is_empty()
        && path.split(['/', '\\']).all(|part| !part.is_empty() && part != "." && part != "..")
        && Path::new(path).components().all(|part| matches!(part, std::path::Component::Normal(_)))
}

/// Whether the path-like fields of a repository root cannot leave a directory.
fn root_is_safe(prefix: &str, commit: &str, directory: &str) -> bool {
    let prefix_is_safe = prefix.is_empty() || prefix.strip_suffix('/').is_some_and(source_path_is_safe);
    prefix_is_safe
        && (directory.is_empty() || source_path_is_safe(directory))
        && !commit.is_empty()
        && commit.bytes().all(|byte| byte.is_ascii_hexdigit())
}

/// A fetched source's path, named only by the SHA-256 of its identity.
fn source_name(parts: &[&str]) -> String {
    let mut identity = Vec::new();
    for part in parts {
        identity.extend_from_slice(&(part.len() as u64).to_le_bytes());
        identity.extend_from_slice(part.as_bytes());
    }
    format!("{}.to", crate::hash::sha256_hex(&identity))
}

/// A fetched source's path in its private cache.
fn source_cache(parts: &[&str]) -> Result<PathBuf, String> {
    let directory = crate::driver::cache_dir().join("sources");
    private_directory(&directory)?;
    Ok(directory.join(source_name(parts)))
}

/// Makes a private cache directory and refuses a symlink in its place.
fn private_directory(path: &Path) -> Result<(), String> {
    #[cfg(unix)]
    {
        use std::os::unix::fs::{DirBuilderExt, PermissionsExt};
        let mut builder = std::fs::DirBuilder::new();
        builder.recursive(true).mode(0o700);
        builder.create(path).map_err(|e| format!("cannot create {}: {e}", path.display()))?;
        let metadata = std::fs::symlink_metadata(path).map_err(|e| format!("cannot inspect {}: {e}", path.display()))?;
        if !metadata.file_type().is_dir() {
            return Err(format!("the source cache {} is not a directory", path.display()));
        }
        let permissions = std::fs::Permissions::from_mode(0o700);
        std::fs::set_permissions(path, permissions)
            .map_err(|e| format!("cannot make {} private: {e}", path.display()))?;
    }
    #[cfg(not(unix))]
    {
        std::fs::create_dir_all(path).map_err(|e| format!("cannot create {}: {e}", path.display()))?;
        let metadata = std::fs::symlink_metadata(path).map_err(|e| format!("cannot inspect {}: {e}", path.display()))?;
        if !metadata.file_type().is_dir() {
            return Err(format!("the source cache {} is not a directory", path.display()));
        }
    }
    Ok(())
}

/// Whether a cache entry is an ordinary file, never a followed symlink.
fn cached_source(path: &Path) -> Result<bool, String> {
    match std::fs::symlink_metadata(path) {
        Ok(metadata) if metadata.file_type().is_file() => Ok(true),
        Ok(_) => Err(format!("the source cache entry {} is not a file", path.display())),
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => Ok(false),
        Err(error) => Err(format!("cannot inspect {}: {error}", path.display())),
    }
}

/// Writes a fetched source through a new file and replaces no symlink target.
fn keep_source(path: &Path, bytes: &[u8]) -> Result<(), String> {
    let temporary = path.with_extension(format!("tmp{}", crate::driver::aside()));
    let mut options = std::fs::OpenOptions::new();
    options.write(true).create_new(true);
    #[cfg(unix)]
    {
        use std::os::unix::fs::OpenOptionsExt;
        options.mode(0o600).custom_flags(libc::O_NOFOLLOW);
    }
    let result = (|| {
        let mut file = options.open(&temporary).map_err(|e| format!("cannot write {}: {e}", temporary.display()))?;
        file.write_all(bytes).map_err(|e| format!("cannot write {}: {e}", temporary.display()))?;
        std::fs::rename(&temporary, path).map_err(|e| format!("cannot write {}: {e}", path.display()))
    })();
    if result.is_err() {
        let _ = std::fs::remove_file(&temporary);
    }
    result
}

/// A dependency checkout's source only when its resolved path remains inside it.
fn checkout_source(commit: &str, path: &str) -> Option<PathBuf> {
    let checkout = crate::driver::cache_dir().join("deps").join(format!("git-{commit}"));
    if !std::fs::symlink_metadata(&checkout).ok()?.file_type().is_dir() {
        return None;
    }
    let checkout = checkout.canonicalize().ok()?;
    let source = checkout.join(path).canonicalize().ok()?;
    (source.starts_with(&checkout) && source.is_file()).then_some(source)
}

/// A file of the standard library, as this `tondo` has it.
fn standard(name: &str) -> Result<PathBuf, String> {
    let path = name.strip_suffix(".to").unwrap_or(name);
    let text = crate::stdlib::file(path).ok_or_else(|| format!("the standard library has no {name}"))?;
    let kept = source_cache(&[crate::driver::VERSION, name])?;
    if !cached_source(&kept)? {
        keep_source(&kept, text.as_bytes())?;
    }
    Ok(kept)
}

/// A file at a commit: a repository without its files is cloned once, and
/// git brings each file as it is asked for.
fn from_repository(url: &str, commit: &str, path: &str) -> Result<Vec<u8>, String> {
    let cache = crate::driver::cache_dir().join("git");
    private_directory(&cache)?;
    let repository = cache.join(crate::driver::fingerprint(&[url.as_bytes()]));
    let ran = |command: &mut Command| -> Result<Vec<u8>, String> {
        let output = command.output().map_err(|e| format!("cannot run `git`: {e}"))?;
        match output.status.success() {
            true => Ok(output.stdout),
            false => Err(String::from_utf8_lossy(&output.stderr).trim().to_string()),
        }
    };
    match std::fs::symlink_metadata(&repository) {
        Ok(metadata) if metadata.file_type().is_dir() => {}
        Ok(_) => return Err(format!("the repository cache {} is not a directory", repository.display())),
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => {
            let partial = repository.with_extension(format!("partial{}", std::process::id()));
            let mut clone = Command::new("git");
            clone.args(["clone", "--quiet", "--bare", "--filter=blob:none", "--", url]).arg(&partial);
            ran(&mut clone).map_err(|e| format!("cannot reach {url}: {e}"))?;
            std::fs::rename(&partial, &repository).map_err(|e| e.to_string())?;
        }
        Err(error) => return Err(format!("cannot inspect {}: {error}", repository.display())),
    }
    let git = |args: &[&str]| {
        let mut command = Command::new("git");
        command.arg("-C").arg(&repository).args(args);
        ran(&mut command)
    };
    if git(&["cat-file", "-e", &format!("{commit}^{{commit}}")]).is_err() {
        // By its name, which most servers take; else all there is.
        git(&["fetch", "--quiet", "--filter=blob:none", "origin", commit])
            .or_else(|_| git(&["fetch", "--quiet", "--filter=blob:none", "origin", "+refs/*:refs/*"]))
            .map_err(|e| format!("cannot reach {url}: {e}"))?;
    }
    git(&["show", &format!("{commit}:{path}")]).map_err(|_| format!("{url} has no {path} at {commit}"))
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
        let mut written = roots("https://github.com/a/b", "api");
        written.roots.push(Root {
            prefix: "greet/".into(),
            repository: "https://github.com/c/greet".into(),
            commit: "def".into(),
            directory: String::new(),
        });
        written.files.insert("src/main.to".into(), "1234".into());
        assert_eq!(Roots::parse(&written.text()), written);
        // The file of a dependency is in its repository, from its root.
        let (root, path) = written.place("greet/src/greet.to").unwrap();
        assert_eq!((root.commit.as_str(), path.as_str()), ("def", "src/greet.to"));
        assert_eq!(written.place("src/main.to").unwrap().1, "api/src/main.to");
    }

    #[test]
    fn unsafe_source_metadata_is_discarded() {
        let root = |prefix: &str, commit: &str, directory: &str| {
            Roots::parse(&format!("R\t{prefix}\thttps://github.com/a/b\t{commit}\t{directory}\n"))
        };
        for parsed in [
            root("../", "abc123", ""),
            root("/absolute/", "abc123", ""),
            root("./", "abc123", ""),
            root("src", "abc123", ""),
            root("", "../abc123", ""),
            root("", "abc123", "../outside"),
            root("", "abc123", "/outside"),
            root("", "abc123", "."),
        ] {
            assert!(parsed.roots.is_empty(), "{parsed:?}");
        }
        for file in [
            "../outside.to",
            "/outside.to",
            "src/../../outside.to",
            "src/./main.to",
            "src//main.to",
            r"src\..\outside.to",
        ] {
            let parsed = Roots::parse(&format!("F\t{file}\t1234\n"));
            assert!(parsed.files.is_empty(), "{parsed:?}");
        }
    }

    #[test]
    fn unsafe_frame_paths_reach_no_filesystem_path() {
        let roots = roots("https://github.com/a/b", "api");
        for file in ["../outside.to", "/outside.to", "src/../../outside.to", r"src\..\outside.to"] {
            assert_eq!(roots.place(file), None);
            assert_eq!(roots.find(Path::new("project"), file), Found::Lost);
            assert!(roots.fetch(file).is_err());
        }
    }

    #[test]
    fn fetched_sources_have_hash_encoded_names() {
        let name = source_name(&["https://github.com/a/b", "abc123", "src/main.to"]);
        assert_eq!(name.len(), 67);
        assert!(name.ends_with(".to"));
        assert!(name[..64].bytes().all(|byte| byte.is_ascii_hexdigit()));
    }
}
