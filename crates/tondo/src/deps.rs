//! Packages and their dependencies: `tondo.toml`, fetching git repositories
//! and archives into the cache, and `tondo.lock`, which pins the exact
//! commit or content of each fetched dependency.

use crate::fetch::{self, Clone, Commit, Reference, Repository, Revision, Sha256};
use crate::project::{Arch, ProjectFile, System, is_identifier};
use crate::toml::{self, Value};
use std::collections::{BTreeMap, HashMap};
use std::path::{Path, PathBuf};

const MANIFEST: &str = "tondo.toml";
const LOCK: &str = "tondo.lock";

pub struct Package {
    /// The package name: the first segment of its module paths, unique in
    /// the graph.
    pub name: String,
    /// Its `[package] version`, or `0.0.0`.
    pub version: String,
    pub dir: PathBuf,
    /// The file of a script that declares dependencies (toolchain 2), the
    /// package's one source, in `dir`.
    pub script: Option<PathBuf>,
    /// The repository and commit it was fetched from, if it was.
    pub origin: Option<(String, String)>,
    /// `[source] url`: the page of a line at the project's own host.
    pub source_url: Option<String>,
    /// Its dependencies by alias, as indices into the graph.
    pub dependencies: Vec<(String, usize)>,
    /// The project's dependencies that only its tests import
    /// (`[dev-dependencies]`); a dependency's are not fetched.
    pub dev_dependencies: Vec<(String, usize)>,
    /// Reached only through dev-dependencies: a build of the program does
    /// not load it.
    pub tests_only: bool,
    /// What `[native] libraries` links: `-lname`, or a library file.
    pub libraries: Vec<String>,
    /// The provider of each trait it declares that `derive` can ask for
    /// (`[derive]`): the trait's name and the provider's file.
    pub providers: Vec<(String, PackageFile)>,
    /// The generators it declares (`[generators.<name>]`).
    pub generators: Vec<Generator>,
    /// The systems it runs on (`[package] systems`), all of them when it
    /// names none (language 6.8).
    pub systems: Vec<System>,
    /// The architectures it runs on (`[package] architectures`), both when
    /// it names none.
    pub architectures: Vec<Arch>,
    /// The level of processor its programs are built for (`[build] cpu`),
    /// and where its manifest says it, for an error about it.
    pub cpu: Option<(String, String)>,
    /// Whether its builds leave a place at each line for a logpoint
    /// (`[build] logpoints`).
    pub logpoints: bool,
    /// Whether its release builds put in regions what the program makes and
    /// lets go (`[build] lifetimes`).
    pub regions: bool,
}

impl Package {
    /// Its sources, as `project::sources` gives them: a script's one file, as
    /// the module of its name, or those of its directory.
    pub fn sources(&self, target: Option<crate::project::Target>) -> Result<(Vec<ProjectFile>, usize), String> {
        match &self.script {
            Some(file) => Ok((vec![ProjectFile::direct(file.clone(), vec![self.name.clone()])], 0)),
            None => crate::project::sources(&self.dir, &self.name, target),
        }
    }
}

/// A file a package's manifest names, as the provider of a trait or a
/// generator's program or input: the package's directory and the file's
/// name in it, which `roots::plain` holds to, read below the directory
/// through `confined.rs`, so that a link out of the package is not followed.
#[derive(Clone, Debug, PartialEq)]
pub struct PackageFile {
    pub dir: PathBuf,
    pub name: String,
}

impl PackageFile {
    /// Its bytes, read below the package: a link out of it, which says so,
    /// a directory or another kind of entry is an error, found without
    /// waiting on a pipe.
    pub fn read(&self) -> std::io::Result<Vec<u8>> {
        let read = || {
            let mut bytes = Vec::new();
            let mut file = crate::confined::Root::open(&self.dir)?.open_regular(&self.name)?;
            std::io::Read::read_to_end(&mut file, &mut bytes).map(|_| bytes)
        };
        read().map_err(|error| match crate::confined::left(&error) {
            true => std::io::Error::new(error.kind(), "it leads outside the package"),
            false => error,
        })
    }

    /// Where it is, for a message or to watch it, never to read it.
    pub fn path(&self) -> PathBuf {
        self.dir.join(&self.name)
    }
}

/// A package control file, reached from its directory held open. Its final
/// name must be a regular file rather than a link, and writes replace it
/// atomically without following a link planted at that name.
struct ControlFile {
    root: crate::confined::Root,
    name: PathBuf,
    path: PathBuf,
}

impl crate::confined::Root {
    /// The regular file at `relative`, open to read without following a
    /// link at its final name. Links in the directories before it remain
    /// confined to this root.
    pub(crate) fn open_regular_nofollow(&self, relative: impl AsRef<Path>) -> std::io::Result<std::fs::File> {
        use cap_fs_ext::{FollowSymlinks, OpenOptionsFollowExt as _};
        self.open_file(relative, cap_std::fs::OpenOptions::new().read(true).follow(FollowSymlinks::No))
    }
}

impl ControlFile {
    fn below(dir: &Path, name: &str) -> Result<ControlFile, String> {
        Self::at(&dir.join(name))
    }

    fn at(path: &Path) -> Result<ControlFile, String> {
        let parent = path.parent().filter(|parent| !parent.as_os_str().is_empty()).unwrap_or(Path::new("."));
        let name =
            path.file_name().ok_or_else(|| format!("cannot read {}: it has no file name", path.display()))?.into();
        let root = crate::confined::Root::open(parent)
            .map_err(|error| format!("cannot read {}: {error}", parent.display()))?;
        Ok(ControlFile { root, name, path: path.to_path_buf() })
    }

    /// Its text, or none when the name is missing or is not a regular file.
    /// A link is an error even when it points to a regular file inside the
    /// package, so project-controlled control names have one meaning.
    fn read(&self) -> Result<Option<String>, String> {
        let found = match self.root.entry(&self.name) {
            Ok(found) => found,
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => return Ok(None),
            Err(error) => return Err(format!("cannot read {}: {error}", self.path.display())),
        };
        if found.file_type().is_symlink() {
            return Err(format!("cannot read {}: it is a link", self.path.display()));
        }
        if !found.is_file() {
            return Ok(None);
        }
        let mut text = String::new();
        let mut file = self
            .root
            .open_regular_nofollow(&self.name)
            .map_err(|error| format!("cannot read {}: {error}", self.path.display()))?;
        std::io::Read::read_to_string(&mut file, &mut text)
            .map_err(|error| format!("cannot read {}: {error}", self.path.display()))?;
        Ok(Some(text))
    }

    fn write(&self, text: &str) -> std::io::Result<()> {
        use std::{borrow::Borrow, io};
        // Self::at keeps only the last component. Place the new file beside
        // that name under the same open directory, never at a link's target.
        let name = self.name.as_os_str();
        let permissions = match self.root.entry(name) {
            Ok(found) if found.file_type().is_symlink() => {
                return Err(io::Error::new(io::ErrorKind::PermissionDenied, "it is a link"));
            }
            Ok(found) if !found.is_file() => {
                return Err(io::Error::new(io::ErrorKind::InvalidInput, "it is not a regular file"));
            }
            Ok(found) => Some(found.permissions()),
            Err(error) if error.kind() == io::ErrorKind::NotFound => None,
            Err(error) => return Err(error),
        };
        crate::confined::write_beside(self.root.borrow(), name, text.as_bytes(), permissions)
    }
}

/// The file `name` of the package in `dir`, as its manifest names `what`:
/// one that is not inside it, as an absolute path or one with `..`, says
/// what to write instead.
fn inside(dir: &Path, name: &str, what: &str) -> Result<PackageFile, String> {
    match crate::roots::plain(name) {
        true => Ok(PackageFile { dir: dir.to_path_buf(), name: name.to_string() }),
        false => Err(format!(
            "{what} `{name}` is not a file inside the package, named from the directory of tondo.toml with `/` and no `.` or `..`: move the file into the package, or make the directory it is in a package that declares it, and depend on it as `shared = {{ path = \"../shared\" }}` under `[dependencies]`"
        )),
    }
}

/// A generator (27.5 of the language): a program that writes modules of
/// the package from files it is given and declarations it may look at.
#[derive(Clone, Debug)]
pub struct Generator {
    pub name: String,
    pub program: PackageFile,
    /// Each input, by the name the manifest gives it.
    pub inputs: Vec<PackageFile>,
    /// The modules it writes, as paths inside the package: `proto.user`.
    pub outputs: Vec<String>,
    /// The public declarations it may look at, as `module.path.Type`.
    pub roots: Vec<String>,
    /// Its budgets of steps, memory and output, when it declares them.
    pub steps: Option<u64>,
    pub memory: Option<u64>,
    pub output: Option<u64>,
}

#[derive(Clone)]
enum Source {
    Path(PathBuf),
    Git { url: Repository, reference: Reference },
    Archive { url: fetch::Archive, sha256: Option<Sha256> },
}

impl Source {
    /// How the lockfile names the source.
    fn key(&self) -> String {
        match self {
            Source::Path(path) => path.display().to_string(),
            Source::Git { url, reference } => match reference {
                Reference::Tag(tag) => format!("git+{url}?tag={tag}"),
                Reference::Branch(branch) => format!("git+{url}?branch={branch}"),
                Reference::Rev(rev) => format!("git+{url}?rev={rev}"),
                Reference::Default => format!("git+{url}"),
            },
            Source::Archive { url, .. } => url.to_string(),
        }
    }
}

struct Manifest {
    source_url: Option<String>,
    name: Option<String>,
    version: Option<String>,
    dependencies: Vec<(String, Source)>,
    dev_dependencies: Vec<(String, Source)>,
    libraries: Vec<String>,
    providers: Vec<(String, PackageFile)>,
    generators: Vec<Generator>,
    systems: Vec<System>,
    architectures: Vec<Arch>,
    cpu: Option<(String, String)>,
    logpoints: bool,
    regions: bool,
}

impl Manifest {
    fn empty() -> Manifest {
        Manifest {
            source_url: None,
            name: None,
            version: None,
            dependencies: Vec::new(),
            dev_dependencies: Vec::new(),
            libraries: Vec::new(),
            providers: Vec::new(),
            generators: Vec::new(),
            systems: Vec::new(),
            architectures: Vec::new(),
            cpu: None,
            logpoints: true,
            regions: true,
        }
    }
}

/// The number of lines of a script's header (toolchain 2): those before
/// its first line of code, a shebang, comments and blank lines.
pub fn header_lines(text: &str) -> usize {
    let header = |(index, line): &(usize, &str)| {
        let line = line.trim();
        line.is_empty() || line.starts_with("//") || (*index == 0 && line.starts_with("#!"))
    };
    text.lines().enumerate().take_while(header).count()
}

/// The word after `// tondo:` in a line of comment, and what follows it.
pub fn directive(line: &str) -> Option<(&str, &str)> {
    let rest = line.trim().strip_prefix("//")?.trim_start().strip_prefix("tondo:")?.trim_start();
    let end = rest.find(char::is_whitespace).unwrap_or(rest.len());
    Some((&rest[..end], rest[end..].trim()))
}

/// The package of a file alone, which is called after it. One called `std.to`
/// is not called `std`, which is the standard library; nothing imports it.
pub fn named_after(file: &Path) -> String {
    match file.file_stem().unwrap_or_default().to_string_lossy() {
        name if name == "std" => "script".into(),
        name => name.into_owned(),
    }
}

/// Whether the file at `path` is a script that declares something with
/// `// tondo:` in its header, but `allow`: then it is a package of its own,
/// with its dependencies (toolchain 2).
pub fn is_script_package(path: &Path) -> bool {
    if path.is_dir() {
        return false;
    }
    let Ok(text) = std::fs::read_to_string(path) else { return false };
    text.lines().take(header_lines(&text)).filter_map(directive).any(|(word, _)| word != "allow")
}

/// Where the lockfile of a script is: beside it, its name and `.lock`.
pub fn script_lock(script: &Path) -> PathBuf {
    let mut name = script.file_name().unwrap_or_default().to_os_string();
    name.push(".lock");
    script.with_file_name(name)
}

/// An alias and its source, from what follows `// tondo: dependency`.
fn declared(rest: &str) -> Result<(String, Source), String> {
    let usage = "write `// tondo: dependency name = { git = \"https://...\", tag = \"v1.0.0\" }`";
    let tables = toml::parse(rest).map_err(|e| format!("{}; {usage}", e.trim_start_matches("line 1: ")))?;
    match tables.first().map(|t| t.entries.as_slice()) {
        Some([(alias, value, _)]) if tables.len() == 1 => Ok((alias.clone(), dependency(alias, value)?)),
        _ => Err(usage.to_string()),
    }
}

/// The `tondo add` that writes the dependency of a `// tondo: dependency`
/// line into a project's tondo.toml, for a shell to be given.
pub fn add_command(rest: &str) -> Option<String> {
    let (alias, source) = declared(rest).ok()?;
    let mut words = vec!["tondo".to_string(), "add".into(), alias];
    let mut option = |name: &str, value: String| words.extend([name.to_string(), shell_word(&value)]);
    match source {
        Source::Path(path) => option("--path", path.display().to_string()),
        Source::Git { url, reference } => {
            option("--git", url.to_string());
            match reference {
                Reference::Tag(tag) => option("--tag", tag.to_string()),
                Reference::Branch(branch) => option("--branch", branch.to_string()),
                Reference::Rev(rev) => option("--rev", rev.to_string()),
                Reference::Default => {}
            }
        }
        Source::Archive { url, sha256 } => {
            option("--url", url.to_string());
            if let Some(hash) = sha256 {
                option("--sha256", hash.to_string());
            }
        }
    }
    Some(words.join(" "))
}

/// `text` as one word of a shell's command, in quotes when it has anything a
/// shell reads as more than itself.
fn shell_word(text: &str) -> String {
    let plain = |c: char| c.is_ascii_alphanumeric() || "_-./:@%+=,".contains(c);
    match !text.is_empty() && text.chars().all(plain) {
        true => text.to_string(),
        false => format!("'{}'", text.replace('\'', "'\\''")),
    }
}

/// What the header of a script declares: its dependencies (toolchain 2).
fn script_manifest(path: &Path) -> Result<Manifest, String> {
    let text = std::fs::read_to_string(path).map_err(|e| format!("cannot read {}: {e}", path.display()))?;
    let at = |line: usize, message: String| format!("{}:{line}: {message}", path.display());
    let mut manifest = Manifest::empty();
    let mut lines: Vec<(String, usize)> = Vec::new();
    for (index, line) in text.lines().take(header_lines(&text)).enumerate() {
        let Some((word, rest)) = directive(line) else { continue };
        match word {
            "allow" => {}
            "dependency" => {
                let (alias, source) = declared(rest).map_err(|e| at(index + 1, e))?;
                if let Some((_, first)) = lines.iter().find(|(a, _)| *a == alias) {
                    return Err(at(index + 1, format!("dependency `{alias}` is declared on line {first} too")));
                }
                lines.push((alias.clone(), index + 1));
                manifest.dependencies.push((alias, source));
            }
            other => {
                return Err(at(
                    index + 1,
                    format!(
                        "a script declares only its dependencies, `// tondo: dependency name = {{ ... }}`, not `{other}`: one that needs more is {}",
                        crate::manage::SCRIPT_AS_PROJECT
                    ),
                ));
            }
        }
    }
    Ok(manifest)
}

/// Reads `tondo.toml` in `dir`; a missing file declares nothing.
fn manifest(dir: &Path) -> Result<Manifest, String> {
    let file = ControlFile::below(dir, MANIFEST)?;
    let path = &file.path;
    let mut manifest = Manifest::empty();
    let Some(text) = file.read()? else { return Ok(manifest) };
    let at = |line: usize, message: String| format!("{}:{line}: {message}", path.display());
    for table in toml::parse(&text).map_err(|e| format!("{}: {e}", path.display()))? {
        match (table.name.as_str(), table.array) {
            ("", false) => {
                if let Some((key, _, line)) = table.entries.first() {
                    return Err(at(*line, format!("`{key}` must be inside a table such as `[package]`")));
                }
            }
            ("package", false) => {
                for (key, value, line) in table.entries {
                    if key == "systems" {
                        let usage = "`systems = [\"linux\"]` names the systems the package runs on: `linux`, `macos`";
                        let items = match &value {
                            Value::Array(items) if !items.is_empty() => items,
                            _ => return Err(at(line, usage.into())),
                        };
                        for item in items {
                            let system = item.as_str().and_then(System::parse).ok_or_else(|| at(line, usage.into()))?;
                            if !manifest.systems.contains(&system) {
                                manifest.systems.push(system);
                            }
                        }
                        continue;
                    }
                    if key == "architectures" {
                        let usage =
                            "`architectures = [\"x64\"]` names the architectures the package runs on: `x64`, `arm64`";
                        let items = match &value {
                            Value::Array(items) if !items.is_empty() => items,
                            _ => return Err(at(line, usage.into())),
                        };
                        for item in items {
                            let arch = item.as_str().and_then(Arch::parse).ok_or_else(|| at(line, usage.into()))?;
                            if !manifest.architectures.contains(&arch) {
                                manifest.architectures.push(arch);
                            }
                        }
                        continue;
                    }
                    match (key.as_str(), value.as_str()) {
                        ("name", Some(name)) if is_identifier(name) => manifest.name = Some(name.to_string()),
                        ("name", _) => return Err(at(line, "the package name must be an identifier".into())),
                        ("version", Some(version))
                            if !version.is_empty() && !version.chars().any(|c| c.is_whitespace() || c.is_control()) =>
                        {
                            manifest.version = Some(version.to_string())
                        }
                        ("version", _) => {
                            return Err(at(line, "the version is a string without spaces, as \"1.2.0\"".into()));
                        }
                        ("edition", Some("0.1")) => {}
                        ("edition", _) => return Err(at(line, "the only edition is \"0.1\"".into())),
                        _ => return Err(at(line, format!("unknown key `{key}` in `[package]`"))),
                    }
                }
            }
            (table_name @ ("dependencies" | "dev-dependencies"), false) => {
                for (alias, value, line) in table.entries {
                    let source = dependency(&alias, &value).map_err(|e| at(line, e))?;
                    let declared = manifest.dependencies.iter().chain(&manifest.dev_dependencies);
                    if declared.clone().any(|(other, _)| *other == alias) {
                        return Err(at(line, format!("`{alias}` is declared twice; a dependency has one alias")));
                    }
                    match table_name {
                        "dependencies" => manifest.dependencies.push((alias, source)),
                        _ => manifest.dev_dependencies.push((alias, source)),
                    }
                }
            }
            ("source", false) => {
                for (key, value, line) in table.entries {
                    match (key.as_str(), value.as_str()) {
                        ("url", Some(url)) if url.contains("{path}") => manifest.source_url = Some(url.to_string()),
                        ("url", _) => {
                            let usage = "`url` is the page of a line, as \"https://git.acme.com/{repo}/blob/{commit}/{path}#L{line}\"";
                            return Err(at(line, usage.into()));
                        }
                        _ => return Err(at(line, format!("unknown key `{key}` in `[source]`"))),
                    }
                }
            }
            ("build", false) => {
                for (key, value, line) in table.entries {
                    match (key.as_str(), value.as_str()) {
                        ("cpu", Some(level)) => {
                            manifest.cpu = Some((level.to_string(), format!("{}:{line}", path.display())));
                        }
                        ("cpu", _) => {
                            let usage = "`cpu = \"x86-64-v3\"` names the level of processor the program is built for";
                            return Err(at(line, usage.into()));
                        }
                        ("logpoints", _) => match &value {
                            crate::toml::Value::Boolean(on) => manifest.logpoints = *on,
                            _ => {
                                let usage = "`logpoints = false` builds the program without a place at each line \
                                             for a logpoint, which costs a `nop` each time the line runs";
                                return Err(at(line, usage.into()));
                            }
                        },
                        ("lifetimes", _) => match &value {
                            crate::toml::Value::Boolean(on) => manifest.regions = *on,
                            _ => {
                                let usage = "`lifetimes = false` builds the program without regions: what it makes \
                                             and lets go goes on the heap";
                                return Err(at(line, usage.into()));
                            }
                        },
                        _ => {
                            return Err(at(
                                line,
                                format!(
                                    "unknown key `{key}` in `[build]`, which has `cpu`, `logpoints` and `lifetimes`"
                                ),
                            ));
                        }
                    }
                }
            }
            ("native", false) => {
                for (key, value, line) in table.entries {
                    let usage = "`libraries = [\"sqlite3\", \"static:z\", \"vendor/libpng.a\"]` lists libraries by name or file";
                    let Value::Array(items) = value else { return Err(at(line, usage.into())) };
                    if key != "libraries" {
                        return Err(at(line, format!("unknown key `{key}` in `[native]`: {usage}")));
                    }
                    for item in items {
                        let Some(library) = item.as_str().filter(|l| !l.is_empty()) else {
                            return Err(at(line, usage.into()));
                        };
                        manifest.libraries.push(library_entry(library, dir));
                    }
                }
            }
            ("derive", false) => {
                for (key, value, line) in table.entries {
                    let usage = format!(
                        "`{key} = \"derive/{}.to\"` names the file of the trait's provider",
                        key.to_lowercase()
                    );
                    let Some(file) = value.as_str().filter(|f| f.ends_with(".to")) else {
                        return Err(at(line, usage));
                    };
                    if !is_identifier(&key) {
                        return Err(at(line, format!("`{key}` is not the name of a trait")));
                    }
                    let provider = inside(dir, file, "the provider").map_err(|e| at(line, e))?;
                    manifest.providers.push((key, provider));
                }
            }
            (name, false) if name.starts_with("generators.") => {
                let generator =
                    generator(&name["generators.".len()..], table.entries, dir).map_err(|(line, e)| at(line, e))?;
                manifest.generators.push(generator);
            }
            (name, _) => {
                let message = format!(
                    "unknown table `[{name}]`: tondo.toml has `[package]`, `[build]`, `[source]`, `[dependencies]`, `[dev-dependencies]`, `[native]`, `[derive]` and `[generators.<name>]`"
                );
                return Err(at(table.line, message));
            }
        }
    }
    Ok(manifest)
}

/// A `[generators.<name>]` table: `program`, `inputs`, `outputs`, and
/// optionally `roots` and `limits`.
fn generator(name: &str, entries: Vec<(String, Value, usize)>, dir: &Path) -> Result<Generator, (usize, String)> {
    let usage = "a generator has `program = \"gen/x.to\"`, `inputs = [\"file\", ...]`, `outputs = [\"module.path\", ...]`, and optionally `roots = [\"module.Type\", ...]` and `limits = { steps = \"...\", memory = \"...\", output = \"...\" }`";
    if !is_identifier(name) {
        return Err((0, format!("`{name}` is not a generator name: {usage}")));
    }
    let mut generator = Generator {
        name: name.to_string(),
        program: PackageFile { dir: dir.to_path_buf(), name: String::new() },
        inputs: Vec::new(),
        outputs: Vec::new(),
        roots: Vec::new(),
        steps: None,
        memory: None,
        output: None,
    };
    let strings = |value: &Value, line: usize| -> Result<Vec<String>, (usize, String)> {
        match value {
            Value::Array(items) => {
                items.iter().map(|i| i.as_str().map(String::from).ok_or((line, usage.to_string()))).collect()
            }
            _ => Err((line, usage.to_string())),
        }
    };
    for (key, value, line) in entries {
        match key.as_str() {
            "program" => {
                let file = value.as_str().filter(|f| f.ends_with(".to")).ok_or((line, usage.to_string()))?;
                generator.program = inside(dir, file, "the program").map_err(|e| (line, e))?;
            }
            "inputs" => {
                let inputs = strings(&value, line)?.into_iter().map(|input| inside(dir, &input, "the input"));
                generator.inputs = inputs.collect::<Result<_, _>>().map_err(|e| (line, e))?;
            }
            "outputs" => generator.outputs = strings(&value, line)?,
            "roots" => generator.roots = strings(&value, line)?,
            "limits" => {
                let Value::Table(limits) = value else { return Err((line, usage.to_string())) };
                for (limit, amount) in limits {
                    let amount = amount.as_str().and_then(|a| a.parse::<u64>().ok()).filter(|&a| a > 0);
                    let amount = amount.ok_or((line, format!("`{limit}` is a positive number in a string")))?;
                    match limit.as_str() {
                        "steps" => generator.steps = Some(amount),
                        "memory" => generator.memory = Some(amount),
                        "output" => generator.output = Some(amount),
                        _ => return Err((line, usage.to_string())),
                    }
                }
            }
            _ => return Err((line, format!("unknown key `{key}`: {usage}"))),
        }
    }
    if generator.program.name.is_empty() || generator.outputs.is_empty() {
        return Err((0, format!("the generator `{name}` needs `program` and `outputs`: {usage}")));
    }
    Ok(generator)
}

/// A native library as `[native] libraries` or `--link` names it: a name,
/// linked dynamically from the system's library paths; `static:name`,
/// linked statically from them; or a library file, whose path, relative to
/// `dir`, becomes absolute here.
pub fn library_entry(library: &str, dir: &Path) -> String {
    let file = library.contains('/') || [".a", ".so", ".dylib"].iter().any(|e| library.ends_with(e));
    if file { dir.join(library).display().to_string() } else { library.to_string() }
}

/// The source of a dependency: `{ path = ... }`, `{ git = ..., tag = ... }`
/// or `{ url = ... }`.
fn dependency(alias: &str, value: &Value) -> Result<Source, String> {
    if !is_identifier(alias) || alias == "std" {
        return Err(format!("`{alias}` cannot name a dependency: use an identifier other than `std`"));
    }
    let usage = "use `{ path = \"../dir\" }`, `{ git = \"https://...\", tag = \"v1.0.0\" }` or `{ url = \"https://.../package.tar.gz\" }`";
    let Value::Table(fields) = value else { return Err(format!("dependency `{alias}`: {usage}")) };
    let mut get = HashMap::new();
    for (key, value) in fields {
        let Some(text) = value.as_str() else { return Err(format!("dependency `{alias}`: `{key}` must be a string")) };
        get.insert(key.as_str(), text.to_string());
    }
    let allowed: &[&str] = match () {
        _ if get.contains_key("path") => &["path"],
        _ if get.contains_key("git") => &["git", "tag", "branch", "rev"],
        _ if get.contains_key("url") => &["url", "sha256"],
        _ => return Err(format!("dependency `{alias}`: {usage}")),
    };
    if let Some(key) = get.keys().find(|k| !allowed.contains(k)) {
        return Err(format!("dependency `{alias}`: `{key}` does not go with `{}`; {usage}", allowed[0]));
    }
    if let Some(path) = get.remove("path") {
        return Ok(Source::Path(PathBuf::from(path)));
    }
    let wrong = |e: String| format!("dependency `{alias}`: {e}");
    if let Some(url) = get.remove("git") {
        let mut references = Vec::new();
        for key in ["tag", "branch", "rev"] {
            let Some(text) = get.remove(key) else { continue };
            let revision = Revision::new(key, &text).map_err(wrong)?;
            references.push(match key {
                "tag" => Reference::Tag(revision),
                "branch" => Reference::Branch(revision),
                _ => Reference::Rev(revision),
            });
        }
        if references.len() > 1 {
            return Err(wrong("give one of `tag`, `branch` or `rev`".into()));
        }
        let url = Repository::new(&url).map_err(wrong)?;
        return Ok(Source::Git { url, reference: references.pop().unwrap_or(Reference::Default) });
    }
    let url = fetch::Archive::new(&get["url"]).map_err(wrong)?;
    let sha256 = get.get("sha256").map(|hash| Sha256::new(hash)).transpose().map_err(wrong)?;
    Ok(Source::Archive { url, sha256 })
}

/// Resolves the package graph of the project in `dir`, or of the script
/// that `dir` is, the root first. What `tondo.lock`, or the script's lock,
/// pins is used as is; other dependencies are fetched and pinned, and the
/// lockfile is rewritten when that changes it. `update` names
/// dependencies to resolve again, all of them when empty.
pub fn resolve(dir: &Path, update: Option<&[String]>) -> Result<Vec<Package>, String> {
    let script = !dir.is_dir();
    let lock_path = if script { script_lock(dir) } else { dir.join(LOCK) };
    let lock_file = ControlFile::at(&lock_path)?;
    let locked = lock_file.read()?;
    let mut pins = read_lock(&lock_path, locked.as_deref())?;
    // What this process resolved for a lock it could not write.
    if script && update.is_none() {
        let unwritten = UNWRITTEN.lock().unwrap_or_else(|e| e.into_inner());
        for (source, pin) in unwritten.get(&lock_path).into_iter().flatten() {
            pins.entry(source.clone()).or_insert_with(|| pin.clone());
        }
    }
    let mut resolver = Resolver {
        pins,
        update,
        used: BTreeMap::new(),
        packages: Vec::new(),
        origins: BTreeMap::new(),
        visiting: Vec::new(),
    };
    resolver.visit(dir, None)?;
    // What the program's dependencies do not reach only the tests use.
    let mut reached = vec![false; resolver.packages.len()];
    let mut pending = vec![0];
    while let Some(index) = pending.pop() {
        if !std::mem::replace(&mut reached[index], true) {
            pending.extend(resolver.packages[index].dependencies.iter().map(|&(_, d)| d));
        }
    }
    for (package, reached) in resolver.packages.iter_mut().zip(reached) {
        package.tests_only = !reached;
    }
    let text = write_lock(&resolver.used);
    let current = lock_file.read()?;
    if current.as_deref() != Some(text.as_str()) && (current.is_some() || !resolver.used.is_empty()) {
        match lock_file.write(&text) {
            Ok(()) => {}
            // A script runs where it was installed, which its user may not
            // be able to write: it goes on, and says so once.
            Err(e) if script => {
                let mut unwritten = UNWRITTEN.lock().unwrap_or_else(|e| e.into_inner());
                if unwritten.insert(lock_path.clone(), resolver.used.clone()).is_none() {
                    let reason = e.to_string();
                    let reason = reason.split(" (os error").next().unwrap_or_default();
                    eprintln!(
                        "warning: cannot write {} ({reason}): the dependencies were resolved for this run only; install the script with its lock beside it to fix them",
                        lock_path.display()
                    );
                }
            }
            Err(e) => return Err(format!("cannot write {}: {e}", lock_path.display())),
        }
    }
    // Packages that share a name stay distinct, and so does a dependency
    // called as a standard module, whose names are the library's: `json.Value`.
    // It is so whether the program imports that module or not: an import added
    // must not rename a type, and another module gives values of its types.
    let mut seen: HashMap<String, usize> = HashMap::new();
    for (index, package) in resolver.packages.iter_mut().enumerate() {
        let library = index > 0 && crate::api::of_library(&package.name);
        let count = seen.entry(package.name.clone()).or_insert(usize::from(library));
        *count += 1;
        if *count > 1 {
            package.name = format!("{}@{count}", package.name);
        }
    }
    Ok(resolver.packages)
}

/// The pins resolved by this process for each script's lock that could
/// not be written, so that it resolves them once.
static UNWRITTEN: std::sync::Mutex<BTreeMap<PathBuf, BTreeMap<String, String>>> =
    std::sync::Mutex::new(BTreeMap::new());

struct Resolver<'a> {
    pins: BTreeMap<String, String>,
    update: Option<&'a [String]>,
    /// The pins of the dependencies reached, which the lockfile keeps.
    used: BTreeMap<String, String>,
    packages: Vec<Package>,
    /// Where each directory of a repository's commit came from.
    origins: BTreeMap<PathBuf, (String, String)>,
    /// The directories being visited, to report cycles.
    visiting: Vec<PathBuf>,
}

impl Resolver<'_> {
    fn visit(&mut self, dir: &Path, alias: Option<&str>) -> Result<usize, String> {
        let dir = std::fs::canonicalize(dir).map_err(|e| format!("cannot read {}: {e}", dir.display()))?;
        // The root may be a script, a package of its one file.
        let (dir, script) = match dir.is_file() {
            true => (dir.parent().map(Path::to_path_buf).unwrap_or_default(), Some(dir)),
            false => (dir, None),
        };
        if let Some(index) = self.packages.iter().position(|p| p.dir == dir && p.script == script) {
            if self.visiting.contains(&dir) {
                return Err(format!("packages depend on each other in a cycle through {}", dir.display()));
            }
            return Ok(index);
        }
        let manifest = match &script {
            Some(file) => script_manifest(file)?,
            None => manifest(&dir)?,
        };
        let name = match (manifest.name, &script) {
            (Some(name), _) => name,
            (None, Some(file)) => named_after(file),
            (None, None) => {
                let name = dir.file_name().and_then(|n| n.to_str()).unwrap_or_default().to_string();
                if !is_identifier(&name) {
                    let what = alias.map_or("the project".to_string(), |a| format!("dependency `{a}`"));
                    return Err(format!(
                        "{what} in {} needs a package name: its directory name `{name}` is not an identifier; declare one in tondo.toml: [package] name = \"app\"",
                        dir.display()
                    ));
                }
                name
            }
        };
        if name == "std" {
            return Err(format!(
                "the package in {} is named `std`, which is the standard library's name: give it another, as `[package] name = \"app\"`",
                dir.display()
            ));
        }
        let index = self.packages.len();
        self.packages.push(Package {
            name: name.clone(),
            version: manifest.version.unwrap_or_else(|| "0.0.0".into()),
            origin: self.origins.get(&dir).cloned(),
            source_url: manifest.source_url,
            dir: dir.clone(),
            script,
            dependencies: Vec::new(),
            dev_dependencies: Vec::new(),
            tests_only: false,
            libraries: manifest.libraries,
            providers: manifest.providers,
            generators: manifest.generators,
            systems: manifest.systems,
            architectures: manifest.architectures,
            cpu: manifest.cpu,
            logpoints: manifest.logpoints,
            regions: manifest.regions,
        });
        self.visiting.push(dir.clone());
        for (dependency, source) in manifest.dependencies {
            if dependency == name {
                return Err(format!("dependency `{dependency}` has the name of its package `{name}`; rename one"));
            }
            let fetched = self.fetch(&dir, &dependency, &source)?;
            let target = self.visit(&fetched, Some(&dependency))?;
            self.packages[index].dependencies.push((dependency, target));
        }
        // Only the project's tests have dev-dependencies.
        if alias.is_none() {
            for (dependency, source) in manifest.dev_dependencies {
                if dependency == name {
                    return Err(format!("dependency `{dependency}` has the name of its package `{name}`; rename one"));
                }
                let fetched = self.fetch(&dir, &dependency, &source)?;
                let target = self.visit(&fetched, Some(&dependency))?;
                self.packages[index].dev_dependencies.push((dependency, target));
            }
        }
        self.visiting.pop();
        Ok(index)
    }

    /// Whether the pin of a dependency is to be ignored.
    fn refreshing(&self, alias: &str) -> bool {
        self.update.is_some_and(|names| names.is_empty() || names.iter().any(|n| n == alias))
    }

    /// The directory of a dependency, fetched into the cache if needed.
    fn fetch(&mut self, base: &Path, alias: &str, source: &Source) -> Result<PathBuf, String> {
        let key = source.key();
        let pinned = if self.refreshing(alias) { None } else { self.pins.get(&key).cloned() };
        let dir = match source {
            Source::Path(path) => {
                let dir = base.join(path);
                if !dir.is_dir() {
                    return Err(format!("dependency `{alias}`: {} is not a directory", dir.display()));
                }
                return Ok(dir);
            }
            Source::Git { url, reference } => {
                let pinned = pinned.map(|pin| Commit::new(&pin)).transpose()?;
                let declared = reference.commit();
                if let (Some(pin), Some(rev)) = (&pinned, &declared)
                    && !pin.matches(rev)
                {
                    return Err(format!(
                        "dependency `{alias}`: the lock pins commit {pin}, but the manifest declares {rev}. Run `tondo update {alias}` to use the declared commit"
                    ));
                }
                let expected = pinned.or(declared);
                if url.is_plaintext() && expected.is_none() {
                    return Err(format!(
                        "dependency `{alias}` ({url}): a plaintext `http://` or `git://` repository needs a full commit before it is fetched; write `rev = \"<40 or 64 hexadecimal digits>\"`, or use `https://` or SSH"
                    ));
                }
                let (commit, dir) = git_checkout(alias, url, reference, expected)
                    .map_err(|e| format!("dependency `{alias}` ({url}): {e}"))?;
                self.used.insert(key, commit.to_string());
                self.origins
                    .insert(std::fs::canonicalize(&dir).unwrap_or(dir.clone()), (url.to_string(), commit.to_string()));
                dir
            }
            Source::Archive { url, sha256 } => {
                let pinned = pinned.map(|pin| Sha256::new(&pin)).transpose()?;
                if let (Some(pin), Some(declared)) = (&pinned, sha256)
                    && pin != declared
                {
                    return Err(format!(
                        "dependency `{alias}`: the lock pins SHA-256 {pin}, but the manifest declares {declared}. Run `tondo update {alias}` to use the declared hash"
                    ));
                }
                let expected = pinned.as_ref().or(sha256.as_ref());
                if url.is_plaintext() && expected.is_none() {
                    return Err(format!(
                        "dependency `{alias}` ({url}): a plaintext `http://` archive needs a SHA-256 before it is fetched; write `sha256 = \"<64 hexadecimal digits>\"`, or use `https://`"
                    ));
                }
                let (hash, dir) =
                    archive(alias, url, expected).map_err(|e| format!("dependency `{alias}` ({url}): {e}"))?;
                self.used.insert(key, hash.to_string());
                dir
            }
        };
        Ok(dir)
    }
}

fn read_lock(path: &Path, text: Option<&str>) -> Result<BTreeMap<String, String>, String> {
    let mut pins = BTreeMap::new();
    let Some(text) = text else { return Ok(pins) };
    let invalid = |e: String| format!("{}: {e}; delete it to fetch the dependencies again", path.display());
    for table in toml::parse(text).map_err(invalid)? {
        if table.name != "package" {
            continue;
        }
        let field = |name: &str| table.entries.iter().find(|(k, _, _)| k == name).and_then(|(_, v, _)| v.as_str());
        let (Some(source), Some(pin)) = (field("source"), field("commit").or(field("sha256"))) else {
            return Err(invalid(format!("line {}: a package needs `source` and `commit` or `sha256`", table.line)));
        };
        // The pin names a directory of the cache, and what git is asked for.
        let whole = match source.starts_with("git+") {
            true => Commit::new(pin).map(|_| ()),
            false => Sha256::new(pin).map(|_| ()),
        };
        whole.map_err(|e| invalid(format!("line {}: {e}", table.line)))?;
        pins.insert(source.to_string(), pin.to_string());
    }
    Ok(pins)
}

fn write_lock(pins: &BTreeMap<String, String>) -> String {
    let mut text = String::from(
        "# Generated by tondo: the exact version of each fetched dependency.\n# Commit it; `tondo update` changes it.\nversion = 1\n",
    );
    for (source, pin) in pins {
        let kind = if source.starts_with("git+") { "commit" } else { "sha256" };
        text.push_str(&format!("\n[[package]]\nsource = {}\n{kind} = {}\n", toml::quote(source), toml::quote(pin)));
    }
    text
}

fn cache(kind: &str) -> Result<PathBuf, String> {
    let dir = crate::driver::cache_dir().join(kind);
    std::fs::create_dir_all(&dir).map_err(|e| format!("cannot create {}: {e}", dir.display()))?;
    Ok(dir)
}

/// Says on stderr that a package is being downloaded (toolchain 6).
fn fetching(alias: &str, what: &str) {
    eprintln!("fetching {alias}: {what}");
}

/// The commit of a repository and a directory with its files at that
/// commit; with `pinned`, that commit.
fn git_checkout(
    alias: &str,
    url: &Repository,
    reference: &Reference,
    pinned: Option<Commit>,
) -> Result<(Commit, PathBuf), String> {
    let deps = cache("deps")?;
    if let Some(commit) = &pinned {
        let dir = deps.join(format!("git-{commit}"));
        if dir.is_dir() {
            return Ok((commit.clone(), dir));
        }
    }
    let repository = cache("git")?.join(crate::driver::fingerprint(&[url.to_string().as_bytes()]));
    let what = match reference {
        Reference::Tag(tag) => format!("git {url}, tag {tag}"),
        Reference::Branch(branch) => format!("git {url}, branch {branch}"),
        Reference::Rev(rev) => format!("git {url}, rev {rev}"),
        Reference::Default => format!("git {url}"),
    };
    let there = repository.is_dir();
    if !there {
        fetching(alias, &what);
    }
    let repository = Clone::of(url, &[], repository)?;
    if pinned.as_ref().is_none_or(|commit| !repository.has(commit)) {
        if there {
            fetching(alias, &what);
        }
        repository.run(&[
            "fetch",
            "--quiet",
            "--force",
            "origin",
            "+refs/heads/*:refs/heads/*",
            "+refs/tags/*:refs/tags/*",
        ])?;
    }
    let commit = match pinned {
        Some(commit) => commit,
        None => repository.commit(reference)?,
    };
    if !repository.has(&commit) {
        return Err(format!("the repository has no commit {commit}; `tondo update` resolves it again"));
    }
    let dir = deps.join(format!("git-{commit}"));
    if !dir.is_dir() {
        let partial = deps.join(format!(".partial-{}", std::process::id()));
        std::fs::create_dir_all(&partial).map_err(|e| e.to_string())?;
        if let Err(message) = repository.extract(&commit, &partial) {
            let _ = std::fs::remove_dir_all(&partial);
            return Err(message);
        }
        std::fs::rename(&partial, &dir).map_err(|e| e.to_string())?;
    }
    Ok((commit, dir))
}

/// The SHA-256 of an archive and the directory of its contents; with
/// `expected`, a cached copy is used and a download must match it.
fn archive(alias: &str, url: &fetch::Archive, expected: Option<&Sha256>) -> Result<(Sha256, PathBuf), String> {
    let deps = cache("deps")?;
    if let Some(hash) = expected {
        let dir = deps.join(format!("sha256-{hash}"));
        if dir.is_dir() {
            return Ok((hash.clone(), dir));
        }
    }
    fetching(alias, &url.to_string());
    let partial = deps.join(format!(".partial-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&partial);
    std::fs::create_dir_all(&partial).map_err(|e| e.to_string())?;
    let file = fetch::download(url, &partial)?;
    let hash = Sha256::of(&std::fs::read(&file).map_err(|e| e.to_string())?);
    if let Some(expected) = expected
        && *expected != hash
    {
        let _ = std::fs::remove_dir_all(&partial);
        return Err(format!("the archive has SHA-256 {hash}, but {expected} was expected"));
    }
    let contents = partial.join("contents");
    std::fs::create_dir_all(&contents).map_err(|e| e.to_string())?;
    let root = fetch::extract(&file, &contents)?;
    let dir = deps.join(format!("sha256-{hash}"));
    if !dir.is_dir() {
        std::fs::rename(&root, &dir).map_err(|e| e.to_string())?;
    }
    let _ = std::fs::remove_dir_all(&partial);
    Ok((hash, dir))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn nofollow_control_files_refuse_links_and_write_regular_files() {
        use crate::confined::{
            Root,
            confinement::{self, Outside},
        };
        let base = std::env::temp_dir().join(format!("tondo-nofollow-control-{}", std::process::id()));
        std::fs::create_dir(&base).unwrap();
        let layout = confinement::lay_out(&base);
        let target = layout.outside.join("control.txt");
        let name = layout.root.join("control.txt");
        std::fs::write(&target, "outside\n").unwrap();
        std::os::unix::fs::symlink(&target, &name).unwrap();
        let before = Outside::take(&layout);
        let root = Root::open(&layout.root).unwrap();
        let file = ControlFile::at(&name).unwrap();
        assert!(root.open_regular_nofollow("control.txt").is_err());
        assert!(file.write("changed\n").is_err());
        assert_eq!(Outside::take(&layout), before);

        std::fs::remove_file(&name).unwrap();
        file.write("inside\n").unwrap();
        assert_eq!(std::fs::read_to_string(&name).unwrap(), "inside\n");
        // A target outside the root would fail even on a following open.
        // An internal link distinguishes the two operations.
        std::os::unix::fs::symlink("control.txt", layout.root.join("alias")).unwrap();
        assert!(root.open_regular("alias").is_ok());
        assert!(root.open_regular_nofollow("alias").is_err());
        assert!(ControlFile::below(&layout.root, "alias").unwrap().write("changed\n").is_err());
        assert_eq!(std::fs::read_to_string(name).unwrap(), "inside\n");
        assert!(confinement::no_temporary_files(&layout.root), "a write left its temporary file");
        std::fs::remove_dir_all(&base).unwrap();
    }

    #[test]
    fn package_control_files_refuse_links_and_keep_regular_files() {
        if !cfg!(any(target_os = "linux", target_os = "macos")) {
            return;
        }
        let base = std::env::temp_dir().join(format!("tondo-control-files-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&base);
        let (project, outside) = (base.join("project"), base.join("outside"));
        std::fs::create_dir_all(&project).unwrap();
        std::fs::create_dir_all(&outside).unwrap();
        // The script itself can be a link. Its lock and the project's
        // control files must be direct even when their target is local.
        std::fs::write(project.join("tool.to"), "fn main() {}\n").unwrap();
        let script = project.join("alias.to");
        std::os::unix::fs::symlink("tool.to", &script).unwrap();
        assert!(resolve(&script, None).is_ok());
        let local = project.join("local");
        std::fs::write(&local, "").unwrap();
        for path in [project.join(MANIFEST), project.join(LOCK), script_lock(&script)] {
            std::os::unix::fs::symlink("local", &path).unwrap();
            let control = ControlFile::at(&path).unwrap();
            assert!(control.read().unwrap_err().contains("it is a link"));
            assert!(control.write("changed").is_err());
            if path == script_lock(&script) {
                assert!(resolve(&script, None).err().unwrap().contains("it is a link"));
            }
            std::fs::remove_file(path).unwrap();
            assert_eq!(std::fs::read(&local).unwrap(), b"");
        }
        let secret = "outside manifest text";
        std::fs::write(outside.join(MANIFEST), secret).unwrap();
        std::os::unix::fs::symlink(outside.join(MANIFEST), project.join(MANIFEST)).unwrap();
        let error = manifest(&project).err().unwrap();
        assert!(error.contains("it is a link"), "{error}");
        assert!(!error.contains(secret), "{error}");

        std::fs::remove_file(project.join(MANIFEST)).unwrap();
        std::fs::write(project.join(MANIFEST), "[package]\nname = \"inside\"\n").unwrap();
        assert_eq!(manifest(&project).unwrap().name.as_deref(), Some("inside"));

        let lock = ControlFile::below(&project, LOCK).unwrap();
        let target = outside.join(LOCK);
        std::os::unix::fs::symlink(&target, project.join(LOCK)).unwrap();
        assert!(lock.read().unwrap_err().contains("it is a link"));
        assert!(lock.write("changed\n").is_err());
        assert!(!target.exists());

        std::fs::remove_file(project.join(LOCK)).unwrap();
        let text = write_lock(&BTreeMap::new());
        lock.write(&text).unwrap();
        assert_eq!(std::fs::read_to_string(project.join(LOCK)).unwrap(), text);
        std::fs::remove_dir_all(base).unwrap();
    }

    /// The command a message suggests is pasted in a shell: each value of
    /// the line it comes from is one word there.
    #[test]
    fn a_suggested_command_keeps_each_value_in_one_word() {
        let suggested = |line: &str| add_command(line).unwrap();
        let usual = r#"http = { git = "https://github.com/acme/http", tag = "v1.2.0" }"#;
        assert_eq!(suggested(usual), "tondo add http --git https://github.com/acme/http --tag v1.2.0");
        for value in ["https://x/a.zip?a=1&b=2", "https://x/$(id)", "a; id", "it's", "`id`"] {
            let command = suggested(&format!("dep = {{ git = \"file:///r\", branch = {} }}", toml::quote(value)));
            let printed = std::process::Command::new("sh")
                .args(["-c", &command.replacen("tondo", "printf '%s\\n'", 1)])
                .output()
                .unwrap();
            let words = format!("add\ndep\n--git\nfile:///r\n--branch\n{value}\n");
            assert_eq!(String::from_utf8(printed.stdout).unwrap(), words, "{command}");
        }
    }
}
