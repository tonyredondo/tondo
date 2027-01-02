//! How the code of a package is brought here, for `deps.rs` and `roots.rs`:
//! every start of `git`, `curl`, `tar` and `unzip` that takes something a
//! manifest, a script, a lock or an executable's table says.
//!
//! What they say may come from anywhere, and those programs read an argument
//! that starts with `-` as an option of theirs. Such a value reaches them
//! only as one of the types here, which only their checks make, and behind
//! the end of the options or as a part of an argument that cannot be one: a
//! reference below `refs/` or the whole name of a commit. Any other argument
//! is `tondo`'s own, a `&'static str` or a path of its cache.
//! `tests/fetching.rs` holds the sources to it.

use std::fmt;
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};

/// The address of a git repository.
#[derive(Clone, Debug, PartialEq)]
pub struct Repository(String);

/// The address of an archive.
#[derive(Clone, Debug, PartialEq)]
pub struct Archive(String);

/// A tag, a branch or a revision, as git names it.
#[derive(Clone, Debug, PartialEq)]
pub struct Revision(String);

/// The whole name of a commit.
#[derive(Clone, Debug, PartialEq)]
pub struct Commit(String);

/// The SHA-256 of an archive, in lower case.
#[derive(Clone, Debug, PartialEq)]
pub struct Sha256(String);

/// What a dependency asks of its repository.
#[derive(Clone, Debug, PartialEq)]
pub enum Reference {
    Tag(Revision),
    Branch(Revision),
    Rev(Revision),
    Default,
}

/// The schemes `git` reaches a repository by itself with; any other, as
/// `ext::` or `s3://`, it gives to a program the address names.
const REPOSITORIES: [&str; 5] = ["https", "http", "ssh", "git", "file"];

/// The schemes of an archive. A redirect may stay on authenticated HTTPS;
/// it may not introduce a plaintext network hop.
const ARCHIVES: [&str; 3] = ["https", "http", "file"];
const REDIRECTS: &str = "=https";

/// Git follows no HTTP redirect: unlike `curl`, it has no setting that
/// allows HTTPS redirects while refusing a downgrade to HTTP.
const NO_GIT_REDIRECTS: [&str; 2] = ["-c", "http.followRedirects=false"];

/// `text`, the value of `key`, when it can name something to a program; else
/// what to write, `instead`.
fn named(key: &str, text: &str, instead: &str) -> Result<String, String> {
    let wrong = match text {
        "" => "is empty",
        _ if text.starts_with('-') => "starts with `-`, as an option of a program does",
        _ if text.contains(char::is_control) => "has a control character",
        _ => return Ok(text.to_string()),
    };
    Err(refused(key, text, wrong, instead))
}

fn refused(key: &str, text: &str, wrong: &str, instead: &str) -> String {
    format!("`{key} = {}` {wrong}: {instead}", crate::toml::quote(text))
}

/// The scheme of an address, as `git` reads it, and what follows it.
fn scheme(text: &str) -> (&str, &str) {
    let end = text.find(|c: char| !(c.is_ascii_alphanumeric() || "+-.".contains(c))).unwrap_or(text.len());
    text.split_at(end)
}

impl Repository {
    pub fn new(text: &str) -> Result<Repository, String> {
        let instead = "write the repository's address, as `git = \"https://github.com/acme/http\"`, `git = \"git@github.com:acme/http.git\"` or `git = \"file:///home/me/http\"`";
        let address = named("git", text, instead)?;
        let (scheme, rest) = scheme(&address);
        if rest.starts_with("::") || rest.starts_with("://") && !REPOSITORIES.contains(&scheme) {
            let wrong = "is reached by a program of its own, not by git itself";
            return Err(refused("git", text, wrong, instead));
        }
        Ok(Repository(address))
    }

    /// Whether reaching this repository crosses a plaintext network.
    pub fn is_plaintext(&self) -> bool {
        let (scheme, rest) = scheme(&self.0);
        rest.starts_with("://") && matches!(scheme, "http" | "git")
    }
}

impl Archive {
    pub fn new(text: &str) -> Result<Archive, String> {
        let instead = "write the archive's address, as `url = \"https://example.com/zlib-1.0.tar.gz\"`";
        let address = named("url", text, instead)?;
        let (scheme, rest) = scheme(&address);
        if !rest.starts_with("://") || !ARCHIVES.contains(&scheme.to_ascii_lowercase().as_str()) {
            let wrong = "is not an `https://`, `http://` or `file://` address";
            return Err(refused("url", text, wrong, instead));
        }
        Ok(Archive(address))
    }

    /// Whether reaching this archive crosses a plaintext network.
    pub fn is_plaintext(&self) -> bool {
        let (scheme, rest) = scheme(&self.0);
        rest.starts_with("://") && scheme.eq_ignore_ascii_case("http")
    }

    /// The ending of its last part, as `.zip` or `.gz`, by which `tar` and
    /// `unzip` may know what it is.
    fn ending(&self) -> &str {
        let name = self.0.rsplit('/').next().unwrap_or_default().split(['?', '#']).next().unwrap_or_default();
        let ending = name.rfind('.').map_or("", |dot| &name[dot..]);
        if ending.len() > 1 && ending[1..].bytes().all(|b| b.is_ascii_alphanumeric()) { ending } else { "" }
    }
}

impl Revision {
    /// The value of `key`: `tag`, `branch` or `rev`.
    pub fn new(key: &str, text: &str) -> Result<Revision, String> {
        let instead =
            "write its name as git has it, as `tag = \"v1.0.0\"`, `branch = \"main\"` or `rev = \"<commit>\"`";
        named(key, text, instead).map(Revision)
    }
}

impl Reference {
    /// A full commit declared as `rev`, which authenticates a plaintext
    /// repository before it is fetched.
    pub fn commit(&self) -> Option<Commit> {
        match self {
            Reference::Rev(revision) => Commit::new(&revision.0).ok(),
            _ => None,
        }
    }
}

impl Commit {
    pub fn matches(&self, other: &Commit) -> bool {
        self.0.eq_ignore_ascii_case(&other.0)
    }

    pub fn new(text: &str) -> Result<Commit, String> {
        match matches!(text.len(), 40 | 64) && text.bytes().all(|b| b.is_ascii_hexdigit()) {
            true => Ok(Commit(text.to_string())),
            false => Err(format!("`{}` is not a commit, which is 40 or 64 hexadecimal digits", text.escape_debug())),
        }
    }
}

impl Sha256 {
    pub fn new(text: &str) -> Result<Sha256, String> {
        match text.len() == 64 && text.bytes().all(|b| b.is_ascii_hexdigit()) {
            true => Ok(Sha256(text.to_lowercase())),
            false => Err("`sha256` must be 64 hexadecimal digits".into()),
        }
    }

    pub fn of(bytes: &[u8]) -> Sha256 {
        Sha256(crate::hash::sha256_hex(bytes))
    }
}

impl fmt::Display for Repository {
    fn fmt(&self, f: &mut fmt::Formatter) -> fmt::Result {
        f.write_str(&self.0)
    }
}

impl fmt::Display for Archive {
    fn fmt(&self, f: &mut fmt::Formatter) -> fmt::Result {
        f.write_str(&self.0)
    }
}

impl fmt::Display for Revision {
    fn fmt(&self, f: &mut fmt::Formatter) -> fmt::Result {
        f.write_str(&self.0)
    }
}

impl fmt::Display for Commit {
    fn fmt(&self, f: &mut fmt::Formatter) -> fmt::Result {
        f.write_str(&self.0)
    }
}

impl fmt::Display for Sha256 {
    fn fmt(&self, f: &mut fmt::Formatter) -> fmt::Result {
        f.write_str(&self.0)
    }
}

/// What a program prints, or why it failed.
fn run(command: &mut Command) -> Result<Vec<u8>, String> {
    let program = command.get_program().to_string_lossy().into_owned();
    let output =
        command.output().map_err(|e| format!("cannot run `{program}`: {e}; install it to fetch dependencies"))?;
    match output.status.success() {
        true => Ok(output.stdout),
        false => Err(format!("`{program}` failed: {}", String::from_utf8_lossy(&output.stderr).trim())),
    }
}

/// A repository of the cache, cloned without a working tree.
pub struct Clone {
    dir: PathBuf,
}

impl Clone {
    /// The clone of `address` in `dir`, made when it is not there, with the
    /// `options` of `git clone`.
    pub fn of(address: &Repository, options: &[&'static str], dir: PathBuf) -> Result<Clone, String> {
        if !dir.is_dir() {
            let partial = dir.with_extension(format!("partial{}", std::process::id()));
            let mut clone = Command::new("git");
            clone.args(NO_GIT_REDIRECTS).args(["clone", "--quiet", "--bare"]).args(options);
            run(clone.arg("--").arg(&address.0).arg(&partial))?;
            std::fs::rename(&partial, &dir).map_err(|e| e.to_string())?;
        }
        Ok(Clone { dir })
    }

    fn git(&self, args: &[&'static str]) -> Command {
        let mut command = Command::new("git");
        command.args(NO_GIT_REDIRECTS).arg("-C").arg(&self.dir).args(args);
        command
    }

    /// `git` with arguments of `tondo`'s own.
    pub fn run(&self, args: &[&'static str]) -> Result<(), String> {
        run(&mut self.git(args)).map(|_| ())
    }

    pub fn has(&self, commit: &Commit) -> bool {
        // Git can resolve an abbreviation or peel a tag. A pin must
        // name the entire commit that will be extracted.
        run(self.git(&["rev-parse", "--verify", "--quiet"]).arg(format!("{commit}^{{commit}}")))
            .is_ok_and(|id| id.trim_ascii().eq_ignore_ascii_case(commit.0.as_bytes()))
    }

    /// The commit `reference` is at.
    pub fn commit(&self, reference: &Reference) -> Result<Commit, String> {
        let (named, missing) = match reference {
            Reference::Tag(tag) => (format!("refs/tags/{tag}"), format!("the repository has no tag `{tag}`")),
            Reference::Branch(branch) => {
                (format!("refs/heads/{branch}"), format!("the repository has no branch `{branch}`"))
            }
            Reference::Rev(rev) => (rev.to_string(), format!("the repository has no commit `{rev}`")),
            Reference::Default => ("HEAD".to_string(), "the repository has no commit at its HEAD".to_string()),
        };
        let mut asked = self.git(&["rev-parse", "--verify", "--quiet"]);
        // Only a `rev` stands at the start of the argument, and git knows
        // this end of the options since 2.30.
        if let Reference::Rev(_) = reference {
            asked.arg("--end-of-options");
        }
        let said = run(asked.arg(format!("{named}^{{commit}}"))).map_err(|_| missing.clone())?;
        Commit::new(String::from_utf8_lossy(&said).trim()).map_err(|_| missing)
    }

    /// Writes the files of `commit` in the directory `into`.
    pub fn extract(&self, commit: &Commit, into: &Path) -> Result<(), String> {
        let mut archive = self
            .git(&["archive", "--format=tar"])
            .arg(&commit.0)
            .stdout(Stdio::piped())
            .spawn()
            .map_err(|e| format!("cannot run `git`: {e}"))?;
        let stdout = archive.stdout.take().expect("piped");
        let extracted = Command::new("tar").arg("-x").arg("-C").arg(into).stdin(stdout).status();
        let archived = archive.wait().map_err(|e| e.to_string())?;
        match archived.success() && extracted.is_ok_and(|s| s.success()) {
            true => Ok(()),
            false => Err(format!("cannot extract commit {commit}")),
        }
    }

    /// Brings `commit` with the `options` of `git fetch`, by its name, which
    /// most servers take; else all there is.
    pub fn bring(&self, commit: &Commit, options: &[&'static str]) -> Result<(), String> {
        let fetch = || {
            let mut fetch = self.git(&["fetch", "--quiet"]);
            fetch.args(options).arg("origin");
            fetch
        };
        run(fetch().arg(&commit.0)).or_else(|_| run(fetch().arg("+refs/*:refs/*"))).map(|_| ())
    }

    /// The file at `path` of `commit`.
    pub fn file(&self, commit: &Commit, path: &str) -> Result<Vec<u8>, String> {
        run(self.git(&["show"]).arg(format!("{commit}:{path}")))
    }
}

/// Downloads `address` into the directory `within`, under a name of
/// `tondo`'s own: the file.
pub fn download(address: &Archive, within: &Path) -> Result<PathBuf, String> {
    let file = within.join(format!("archive{}", address.ending()));
    let mut curl = Command::new("curl");
    curl.args(["--fail", "--silent", "--show-error", "--location"]);
    curl.arg("--proto").arg(format!("={}", ARCHIVES.join(","))).args(["--proto-redir", REDIRECTS]);
    // The address is one, not a pattern of several.
    curl.args(["--globoff", "--output"]).arg(&file);
    run(curl.arg("--").arg(&address.0))?;
    Ok(file)
}

/// Extracts what `download` gave in the directory `into`: the directory of
/// the package, the one an archive usually holds, such as `zlib-1.0/`, or
/// `into`. A link is not that directory, as it may lead anywhere.
pub fn extract(file: &Path, into: &Path) -> Result<PathBuf, String> {
    if file.extension().is_some_and(|e| e == "zip") {
        run(Command::new("unzip").arg("-q").arg(file).arg("-d").arg(into))?;
    } else {
        run(Command::new("tar").arg("-xf").arg(file).arg("-C").arg(into))?;
    }
    let entries: Vec<std::fs::DirEntry> =
        std::fs::read_dir(into).map_err(|e| e.to_string())?.filter_map(|e| e.ok()).collect();
    match entries.as_slice() {
        [single] if single.file_type().is_ok_and(|kind| kind.is_dir()) => Ok(single.path()),
        [single] if single.file_type().is_ok_and(|kind| kind.is_symlink()) => Err(format!(
            "the archive holds only a link, `{}`: it must hold the package's files, or a directory with them",
            single.file_name().display()
        )),
        _ => Ok(into.to_path_buf()),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn git_reaches_a_repository_by_itself() {
        for address in [
            "https://github.com/acme/http",
            "http://localhost:8080/http.git",
            "ssh://git@github.com:22/acme/http",
            "git://example.com/http",
            "file:///home/me/http",
            "git@github.com:acme/http.git",
            "host:http",
            "[::1]:http",
            "/home/me/http",
            "../http",
            "./a::b",
        ] {
            assert!(Repository::new(address).is_ok(), "{address}");
        }
        for address in
            ["ext::helper argument", "codecommit::eu-west-1://http", "s3://bucket/http", "HTTPS://x/y", "ftp://x/y"]
        {
            assert!(Repository::new(address).unwrap_err().contains("a program of its own"), "{address}");
        }
    }

    #[test]
    fn plaintext_network_addresses_are_distinguished() {
        for address in ["http://example.com/http", "git://example.com/http"] {
            assert!(Repository::new(address).unwrap().is_plaintext(), "{address}");
        }
        for address in [
            "https://example.com/http",
            "ssh://git@example.com/http",
            "file:///home/me/http",
            "git@example.com:http",
            "/home/me/http",
        ] {
            assert!(!Repository::new(address).unwrap().is_plaintext(), "{address}");
        }
        for address in ["http://example.com/a.tar.gz", "HTTP://example.com/a.tar.gz"] {
            assert!(Archive::new(address).unwrap().is_plaintext(), "{address}");
        }
        for address in ["https://example.com/a.tar.gz", "file:///tmp/a.tar.gz"] {
            assert!(!Archive::new(address).unwrap().is_plaintext(), "{address}");
        }
    }

    #[test]
    fn only_a_full_revision_is_a_commit_pin() {
        let full = "0123456789abcdef0123456789abcdef01234567";
        assert!(Reference::Rev(Revision::new("rev", full).unwrap()).commit().is_some());
        assert!(Reference::Rev(Revision::new("rev", &full[..8]).unwrap()).commit().is_none());
        assert!(Reference::Tag(Revision::new("tag", full).unwrap()).commit().is_none());
    }

    #[test]
    fn an_archive_is_at_an_address_curl_may_read() {
        for address in ["https://example.com/a.zip?token=x", "HTTP://example.com/a.tar.gz", "file:///tmp/a[1].tar.xz"] {
            assert!(Archive::new(address).is_ok(), "{address}");
        }
        for address in ["example.com/a.zip", "ftp://example.com/a.zip", "scp://example.com/a.zip", "/tmp/a.zip"] {
            assert!(Archive::new(address).unwrap_err().contains("is not an `https://`"), "{address}");
        }
    }
}
