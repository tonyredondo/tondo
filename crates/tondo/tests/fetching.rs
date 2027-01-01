//! What a manifest, a script's header or a lock gives to the programs that
//! fetch a package, `git`, `curl`, `tar` and `unzip`, is held here to being
//! data: a value never reaches one of them where it reads its options, and
//! one that names nothing they reach by themselves is refused before any
//! starts. The sources that start them are held to one module,
//! `src/fetch.rs`, or to a reason.

mod common;

use std::path::{Path, PathBuf};

/// The programs that fetch a package.
const PROGRAMS: [&str; 4] = ["git", "curl", "tar", "unzip"];

/// A directory with what the tests fetch, a repository and archives of a
/// package `dep`, and one with stand-ins of the programs that write down
/// what each was given before it runs.
struct Place {
    root: PathBuf,
    /// The repository's address and the commit of its tag `v1`, which its
    /// branch `main` is at too.
    repository: String,
    commit: String,
}

fn write(path: PathBuf, text: &str) {
    std::fs::create_dir_all(path.parent().unwrap()).unwrap();
    std::fs::write(path, text).unwrap();
}

/// Runs a tool of the system in `dir`: what it printed.
fn tool(dir: &Path, program: &str, args: &[&str]) -> String {
    let output = common::command(program).args(args).current_dir(dir).output().unwrap();
    assert!(output.status.success(), "{program} {args:?}: {}", String::from_utf8_lossy(&output.stderr));
    String::from_utf8(output.stdout).unwrap().trim().to_string()
}

impl Place {
    fn new(name: &str) -> Place {
        let root = Path::new(env!("CARGO_TARGET_TMPDIR")).join("fetching").join(name);
        let _ = std::fs::remove_dir_all(&root);
        write(root.join("dep/tondo.toml"), "[package]\nname = \"dep\"\n");
        write(root.join("dep/src/dep.to"), "pub fn one(): Int {\n    1\n}\n");
        std::os::unix::fs::symlink(root.join("dep"), root.join("link")).unwrap();
        // Two that a pattern would match as one.
        for archive in ["dep.tar.gz", "dep[1].tar.gz", "contents"] {
            tool(&root, "tar", &["-czf", archive, "dep"]);
        }
        tool(&root, "tar", &["-czf", "link.tar.gz", "link"]);
        let repository = root.join("repository");
        write(repository.join("tondo.toml"), "[package]\nname = \"dep\"\n");
        write(repository.join("src/dep.to"), "pub fn one(): Int {\n    1\n}\n");
        for args in [
            &["init", "-q", "-b", "main"][..],
            &["add", "-A"],
            &["-c", "user.name=t", "-c", "user.email=t@t", "-c", "commit.gpgSign=false", "commit", "-qm", "one"],
            &["-c", "tag.gpgSign=false", "tag", "v1"],
        ] {
            tool(&repository, "git", args);
        }
        let commit = tool(&repository, "git", &["rev-parse", "HEAD"]);
        std::fs::create_dir(root.join("programs")).unwrap();
        for program in PROGRAMS {
            let path = root.join("programs").join(program);
            let real = tool(&root, "sh", &["-c", "command -v \"$0\" || echo /nowhere", program]);
            // Git writes an archive while tar reads it. Their shells can
            // write one argument at a time, so give each call its own file.
            common::script(
                &path,
                &format!(
                    "#!/bin/sh\nset -e\nlog=$(mktemp \"$STARTED/run.XXXXXX\")\nprintf '%s\\000' {program} \"$@\" > \"$log\"\nexec {real} \"$@\"\n"
                ),
            );
        }
        Place { repository: format!("file://{}", repository.display()), commit, root }
    }

    fn archive(&self, name: &str) -> String {
        format!("file://{}/{name}", self.root.display())
    }

    /// `tondo check` of the project, or the script, `run`, with a cache of
    /// its own: whether it passes, what it says, and what each program was
    /// given, the program first.
    fn check(&self, run: &Path) -> (bool, String, Vec<Vec<String>>) {
        self.command("check", run)
    }

    fn command(&self, command: &str, run: &Path) -> (bool, String, Vec<Vec<String>>) {
        let (dir, started) = match run.is_dir() {
            true => (run, run.join("started")),
            false => (run.parent().unwrap(), run.with_extension("started")),
        };
        std::fs::create_dir(&started).unwrap();
        let output = common::command(env!("CARGO_BIN_EXE_tondo"))
            .arg(command)
            .arg(run)
            .env("NO_PROXY", "*")
            .env("no_proxy", "*")
            .current_dir(dir)
            .env("PATH", format!("{}:{}", self.root.join("programs").display(), std::env::var("PATH").unwrap()))
            .env("STARTED", &started)
            .env("XDG_CACHE_HOME", dir.join("cache"))
            .output()
            .unwrap();
        let said = String::from_utf8_lossy(&output.stderr).into_owned() + &String::from_utf8_lossy(&output.stdout);
        let mut runs = Vec::new();
        for entry in std::fs::read_dir(&started).unwrap() {
            let text = std::fs::read_to_string(entry.unwrap().path()).unwrap();
            runs.push(text.split_terminator('\0').map(str::to_string).collect());
        }
        std::fs::remove_dir_all(&started).unwrap();
        (output.status.success(), said, runs)
    }

    /// A project `name` that depends on `dep`, with `lock` as its
    /// `tondo.lock` when it is not empty.
    fn project(&self, name: &str, dep: &str, lock: &str) -> PathBuf {
        let project = self.root.join(name);
        let manifest = format!("[package]\nname = \"app\"\n\n[dependencies]\ndep = {dep}\n");
        write(project.join("tondo.toml"), &manifest);
        write(project.join("src/main.to"), "import dep\nimport std.console\n\nconsole.println(\"{dep.one()}\")\n");
        if !lock.is_empty() {
            write(project.join("tondo.lock"), lock);
        }
        project
    }
}

fn quote(text: &str) -> String {
    tondo::toml::quote(text)
}

/// Whether the argument at `at` of what a program was given can only be
/// data to it: behind the end of its options, a reference below `refs/`, or
/// the whole name of a commit, with what git takes after it.
fn data(run: &[String], at: usize) -> bool {
    let argument = &run[at];
    let commit = argument.split(['^', ':']).next().unwrap();
    run[1..at].iter().any(|before| before == "--" || before == "--end-of-options")
        || argument.starts_with("refs/")
        || (matches!(commit.len(), 40 | 64) && commit.bytes().all(|b| b.is_ascii_hexdigit()))
}

/// Addresses that `git` gives to a program they name.
const HELPER: &str = "ext::helper argument";
const STORE: &str = "s3://bucket/dep";

/// Every key of a dependency with values that a program could take for one
/// of its options, or that name nothing: refused at the manifest's line or
/// the script's, with what to write, before any program starts.
#[test]
fn an_option_is_no_address_and_no_revision() {
    let place = Place::new("options");
    let planted = place.root.join("planted");
    let mut tried = 0;
    for value in [
        // curl's option for a file of options, which `write` below leaves there.
        "-Kcurl.conf".to_string(),
        format!("--output={}", planted.display()),
        format!("--upload-pack=touch {};", planted.display()),
        format!("--config=core.sshCommand=touch {}", planted.display()),
        "--help".to_string(),
        "-".to_string(),
        String::new(),
        "https://example.com/\u{1b}[2Jdep".to_string(),
        "main\n--help".to_string(),
        HELPER.to_string(),
        STORE.to_string(),
    ] {
        let repository = quote(&place.repository);
        for (key, dep) in [
            ("url", format!("{{ url = {} }}", quote(&value))),
            ("git", format!("{{ git = {} }}", quote(&value))),
            ("tag", format!("{{ git = {repository}, tag = {} }}", quote(&value))),
            ("branch", format!("{{ git = {repository}, branch = {} }}", quote(&value))),
            ("rev", format!("{{ git = {repository}, rev = {} }}", quote(&value))),
        ] {
            // An address of a program of its own, which is only text elsewhere.
            if !["git", "url"].contains(&key) && [HELPER, STORE].contains(&value.as_str()) {
                continue;
            }
            tried += 1;
            let project = place.project(&format!("project{tried}"), &dep, "");
            let script = place.root.join(format!("script{tried}/run.to"));
            write(
                script.clone(),
                &format!("// tondo: dependency dep = {dep}\n\nimport std.console\n\nconsole.println(\"\")\n"),
            );
            for (run, line) in [(project, "tondo.toml:5: "), (script, "run.to:1: ")] {
                let payload = format!("url = \"{}\"\noutput = \"{}\"\n", place.archive("contents"), planted.display());
                write(if run.is_dir() { run.join("curl.conf") } else { run.with_file_name("curl.conf") }, &payload);
                let (passed, said, started) = place.check(&run);
                let what = format!("{key} = {value:?} in {}", run.display());
                assert!(!passed && started.is_empty(), "{what}: started {started:?}, and said {said}");
                let refused = format!("{line}dependency `dep`: `{key} = {}`", quote(&value));
                assert!(said.contains(&refused) && said.contains(": write "), "{what}: {said}");
                assert!(!planted.exists(), "{what} wrote a file");
            }
        }
    }
}

/// A pin of `tondo.lock` names a directory of the cache and what git is
/// asked for: only a whole commit, or a whole SHA-256, is one.
#[test]
fn a_pin_is_a_whole_commit_or_sha_256() {
    let place = Place::new("pins");
    let (commit, repository) = (&place.commit, &place.repository);
    let elsewhere = format!("{commit}/../../../../../dep");
    let git = format!("{{ git = {}, tag = \"v1\" }}", quote(repository));
    let url = place.archive("dep.tar.gz");
    let archive = format!("{{ url = {} }}", quote(&url));
    for (index, pin) in ["HEAD", "v1", &commit[..8], "--help", "--batch-check", "", &elsewhere].iter().enumerate() {
        for (kind, dep, source, field) in
            [("git", &git, format!("git+{repository}?tag=v1"), "commit"), ("archive", &archive, url.clone(), "sha256")]
        {
            let lock = format!("version = 1\n\n[[package]]\nsource = {}\n{field} = {}\n", quote(&source), quote(pin));
            let project = place.project(&format!("{kind}{index}"), dep, &lock);
            // What the pin would be joined to, for one that leaves it.
            std::fs::create_dir_all(project.join("cache/tondo/deps").join(format!("git-{commit}"))).unwrap();
            let (passed, said, started) = place.check(&project);
            assert!(!passed && started.is_empty(), "{field} = {pin:?}: started {started:?}, and said {said}");
            let advice =
                said.contains("tondo.lock: line 3: ") && said.contains("; delete it to fetch the dependencies");
            assert!(advice, "{field} = {pin:?}: {said}");
        }
    }
}

/// What dependencies of every kind give to each program is data there, and
/// they are fetched as before: also an address that curl would take for a
/// pattern, and one whose last part is a name `tondo` uses.
#[test]
fn every_value_reaches_its_program_as_data() {
    let place = Place::new("data");
    let repository = quote(&place.repository);
    let git = |rest: &str| format!("{{ git = {repository}{rest} }}");
    let url = |name: &str| format!("{{ url = {} }}", quote(&place.archive(name)));
    let short = &place.commit[..8];
    let deps = [
        git(""),
        git(", tag = \"v1\""),
        git(", branch = \"main\""),
        git(", rev = \"main\""),
        git(&format!(", rev = \"{short}\"")),
        git(&format!(", rev = \"{}\"", place.commit)),
        url("dep.tar.gz"),
        url("dep[1].tar.gz"),
        url("contents"),
    ];
    let mut programs = std::collections::BTreeSet::new();
    for (index, dep) in deps.iter().enumerate() {
        let project = place.project(&format!("project{index}"), dep, "");
        let mut fetched = Vec::new();
        // The second time from the lock it wrote, with nothing in the cache.
        for time in ["resolved", "pinned"] {
            let _ = std::fs::remove_dir_all(project.join("cache"));
            let (passed, said, started) = place.check(&project);
            assert!(passed && !started.is_empty(), "{dep}, {time}: {said}");
            fetched.extend(started);
        }
        let values = [place.repository.as_str(), "file://", "v1", "main", short];
        let mut given = 0;
        for run in &fetched {
            programs.insert(run[0].clone());
            if run[0] == "git" {
                assert_eq!(&run[1..3], ["-c", "http.followRedirects=false"], "git may follow a redirect: {run:?}");
            }
            if run[0] == "curl" {
                let redirects = run.iter().position(|argument| argument == "--proto-redir").unwrap();
                assert_eq!(run[redirects + 1], "=https", "curl may follow a plaintext redirect: {run:?}");
            }
            for (at, argument) in run.iter().enumerate().skip(1) {
                // The programs' own paths are below the cache.
                if values.iter().any(|value| argument.contains(value)) && !argument.contains("/cache/tondo/") {
                    given += 1;
                    assert!(data(run, at), "{dep}: `{argument}` is where {} reads its options: {run:?}", run[0]);
                }
            }
        }
        assert!(given >= 2, "{dep}: its values are in what the programs were given: {fetched:?}");
    }
    assert!(["git", "curl", "tar"].iter().all(|program| programs.contains(*program)), "{programs:?}");
}

/// A plaintext source has an identity trusted before a fetching program
/// starts: a lock's pin, or a SHA/full commit declared in the manifest.
#[test]
fn plaintext_dependencies_need_a_preexisting_pin() {
    let place = Place::new("plaintext");
    let hash = "0".repeat(64);
    let commit = "0".repeat(40);
    let archive = "http://127.0.0.1:1/dep.tar.gz";
    let repository = "git://127.0.0.1:1/dep";
    for (name, dependency, pin, expected) in [
        ("archive", format!("{{ url = {} }}", quote(archive)), "", "needs a SHA-256 before it is fetched"),
        ("git", format!("{{ git = {} }}", quote(repository)), "", "needs a full commit before it is fetched"),
    ] {
        let project = place.project(name, &dependency, pin);
        let (passed, said, started) = place.check(&project);
        assert!(!passed && started.is_empty(), "{dependency}: started {started:?}, and said {said}");
        assert!(said.contains(expected), "{dependency}: {said}");
    }
    for (name, dependency, lock, cached) in [
        (
            "declared-archive",
            format!("{{ url = {}, sha256 = {hash:?} }}", quote(archive)),
            String::new(),
            format!("sha256-{hash}"),
        ),
        (
            "declared-git",
            format!("{{ git = {}, rev = {commit:?} }}", quote(repository)),
            String::new(),
            format!("git-{commit}"),
        ),
        (
            "locked-archive",
            format!("{{ url = {} }}", quote(archive)),
            format!("version = 1\n\n[[package]]\nsource = {}\nsha256 = {hash:?}\n", quote(archive)),
            format!("sha256-{hash}"),
        ),
        (
            "locked-git",
            format!("{{ git = {} }}", quote(repository)),
            format!(
                "version = 1\n\n[[package]]\nsource = {}\ncommit = {commit:?}\n",
                quote(&format!("git+{repository}"))
            ),
            format!("git-{commit}"),
        ),
    ] {
        let project = place.project(name, &dependency, &lock);
        let cached = project.join("cache/tondo/deps").join(cached);
        write(cached.join("tondo.toml"), "[package]\nname = \"dep\"\n");
        write(cached.join("src/dep.to"), "pub fn one(): Int {\n    1\n}\n");
        let (passed, said, started) = place.check(&project);
        assert!(passed && started.is_empty(), "{dependency}: started {started:?}, and said {said}");
        if !lock.is_empty() {
            let (passed, said, started) = place.command("update", &project);
            assert!(
                !passed && started.is_empty() && said.contains("before it is fetched"),
                "{dependency}: started {started:?}, and said {said}"
            );
        }
    }
}

/// A lock cannot replace an explicit identity with a different one,
/// even if the package for its pin is already in the cache.
#[test]
fn a_lock_and_a_declared_pin_must_agree() {
    let place = Place::new("mismatched");
    let source = "http://127.0.0.1:1/dep";
    for (name, key, declared, locked, cache, size) in
        [("archive", "url", "sha256", "sha256", "sha256", 64), ("repository", "git", "rev", "commit", "git", 40)]
    {
        let id = "1".repeat(size);
        let pin = "2".repeat(size);
        let dep = format!("{{ {key} = {source:?}, {declared} = {id:?} }}");
        let from = if key == "git" { format!("git+{source}?rev={id}") } else { source.to_owned() };
        let lock = format!("version = 1\n\n[[package]]\nsource = {from:?}\n{locked} = {pin:?}\n");
        let project = place.project(name, &dep, &lock);
        for value in [&pin, &id] {
            let cached = project.join("cache/tondo/deps").join(format!("{cache}-{value}"));
            write(cached.join("tondo.toml"), "[package]\nname = \"dep\"\n");
            write(cached.join("src/dep.to"), "pub fn one(): Int {\n    1\n}\n");
        }
        let (passed, said, started) = place.check(&project);
        assert!(!passed && started.is_empty(), "{name}: {started:?} {said}");
        assert!(said.contains(&pin) && said.contains(&id), "{name}: {said}");
        let (passed, said, started) = place.command("update", &project);
        assert!(passed && started.is_empty(), "{name}: {started:?} {said}");
        let updated = std::fs::read_to_string(project.join("tondo.lock")).unwrap();
        assert!(updated.contains(&format!("{locked} = {id:?}")) && !updated.contains(&pin), "{updated}");
    }
}

/// Serve one response on loopback. Count any further request, including
/// one that follows a redirect. A connection with no request ends the test.
fn serve(reply: impl FnOnce(&str) -> Vec<u8>) -> (String, std::thread::JoinHandle<usize>) {
    use std::io::{BufRead, BufReader, Write};
    let listener = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
    let address = listener.local_addr().unwrap().to_string();
    let response = reply(&address);
    let server = std::thread::spawn(move || {
        let mut count = 0;
        for connection in listener.incoming() {
            let mut socket = connection.unwrap();
            socket.set_read_timeout(Some(common::CAP)).unwrap();
            let mut lines = BufReader::new(&socket).lines();
            if lines.next().is_none() {
                break;
            }
            for line in lines {
                if line.unwrap().is_empty() {
                    break;
                }
            }
            count += 1;
            let answer: &[u8] = if count == 1 {
                &response
            } else {
                b"HTTP/1.1 404 Not Found\r\nContent-Length: 0\r\nConnection: close\r\n\r\n"
            };
            let _ = socket.write_all(answer);
        }
        count
    });
    (address, server)
}

/// A real redirect must stop at the first response even with a pin.
#[test]
fn a_redirect_cannot_introduce_a_plaintext_download() {
    let place = Place::new("redirect");
    for (name, protocol, git) in [("archive", "http", false), ("ftp", "ftp", false), ("git", "http", true)] {
        let (address, server) = serve(|host| {
            format!("HTTP/1.1 302 Found\r\nLocation: {protocol}://{host}/next\r\nContent-Length: 0\r\nConnection: close\r\n\r\n").into_bytes()
        });
        let dep = if git {
            format!("{{ git = \"http://{address}/dep\", rev = {:?} }}", place.commit)
        } else {
            format!("{{ url = \"http://{address}/dep.tar.gz\", sha256 = {:?} }}", "0".repeat(64))
        };
        let (passed, said, _) = place.check(&place.project(name, &dep, ""));
        drop(std::net::TcpStream::connect(&address).unwrap());
        assert_eq!(server.join().unwrap(), 1, "{name}: {said}");
        let program = if git { "git" } else { "curl" };
        assert!(!passed && said.contains(&format!("`{program}` failed")), "{name}: {said}");
    }
}

/// Check the bytes of a cold download before starting the extractor.
#[test]
fn an_http_archive_must_match_its_pin_before_extraction() {
    let place = Place::new("download");
    let bytes = std::fs::read(place.root.join("dep.tar.gz")).unwrap();
    let hash = tondo::hash::sha256_hex(&bytes);
    for (name, pin) in [("matches", hash), ("differs", "0".repeat(64))] {
        let (address, server) = serve(|_| {
            let mut answer =
                format!("HTTP/1.1 200 OK\r\nContent-Length: {}\r\nConnection: close\r\n\r\n", bytes.len()).into_bytes();
            answer.extend_from_slice(&bytes);
            answer
        });
        let dep = format!("{{ url = \"http://{address}/dep.tar.gz\", sha256 = {pin:?} }}");
        let (passed, said, tools) = place.check(&place.project(name, &dep, ""));
        drop(std::net::TcpStream::connect(&address).unwrap());
        assert_eq!(server.join().unwrap(), 1, "{said}");
        assert_eq!(passed, name == "matches", "{said}");
        assert_eq!(tools.iter().any(|args| args[0] == "tar"), passed, "{tools:?}");
        if !passed {
            assert!(said.contains("SHA-256") && said.contains("was expected"), "{said}");
        }
    }
}

/// An archive whose one entry is a link holds no package: the link may lead
/// to any directory here.
#[test]
fn a_link_is_no_package() {
    let place = Place::new("link");
    let project = place.project("project", &format!("{{ url = {} }}", quote(&place.archive("link.tar.gz"))), "");
    let (passed, said, _) = place.check(&project);
    assert!(!passed && said.contains("the archive holds only a link, `link`"), "{said}");
    let kept = std::fs::read_dir(project.join("cache/tondo/deps")).unwrap();
    let kept: Vec<_> = kept.map(|entry| entry.unwrap().file_name()).collect();
    assert!(!kept.iter().any(|name| name.to_string_lossy().starts_with("sha256-")), "{kept:?}");
}

/// Only `src/fetch.rs`, whose types say what an address, a revision and a
/// pin may be, starts these programs with what a manifest, a script, a lock
/// or a table of sources gives. Each other start of one is here with what
/// it gives, and a new one fails until its reason is written.
#[test]
fn only_one_module_fetches_packages() {
    // Each source, how many starts it has, and where its values come from.
    let reasons: &[(&str, usize, &str)] = &[
        ("affected.rs", 1, "`git diff` against the revision of the command line"),
        ("bisect.rs", 1, "`git` over the commits between the revisions of the command line"),
        ("built.rs", 1, "`git status`, with nothing given"),
        ("driver.rs", 4, "the revision of the command line, and the commit git gave for it"),
        ("observe.rs", 1, "`git merge-base` of commits of a table, whole ones by `Roots::parse`"),
        ("roots.rs", 1, "`git` asked for the address and the root of the project, with nothing given"),
        ("runner/series.rs", 2, "the revisions of the command line, and the commits git gave for them"),
    ];
    let sources = Path::new(env!("CARGO_MANIFEST_DIR")).join("src");
    let (mut found, mut pending) = (Vec::new(), vec![sources.clone()]);
    while let Some(dir) = pending.pop() {
        for entry in std::fs::read_dir(dir).unwrap() {
            let path = entry.unwrap().path();
            if path.is_dir() {
                pending.push(path);
                continue;
            }
            let name = path.strip_prefix(&sources).unwrap().display().to_string();
            if name == "fetch.rs" || path.extension().is_none_or(|extension| extension != "rs") {
                continue;
            }
            let text = std::fs::read_to_string(&path).unwrap();
            // Its own tests make the repositories they read.
            let code = text.split("\n#[cfg(test)]\nmod ").next().unwrap();
            // Spelled in two, so that this line is not a start in a test.
            let starts = |program| code.matches(&format!(concat!("Command::", "new(\"{}\")"), program)).count();
            match PROGRAMS.iter().map(starts).sum() {
                0 => {}
                count => found.push((name, count)),
            }
        }
    }
    found.sort();
    let listed: Vec<(String, usize)> = reasons.iter().map(|(name, count, _)| (name.to_string(), *count)).collect();
    assert_eq!(
        found, listed,
        "what starts {PROGRAMS:?} with what a package says goes through `fetch.rs`; anything else is listed here with where its values come from"
    );
}
