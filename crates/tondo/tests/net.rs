//! `std.net` over TLS (14.4.6 of the standard library), with certificates
//! the test makes.

mod common;

use std::path::Path;

fn run(name: &str, program: &str, files: &[(&str, String)]) -> (String, String, bool) {
    let dir = Path::new(env!("CARGO_TARGET_TMPDIR")).join(name);
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir).unwrap();
    for (path, text) in files {
        std::fs::write(dir.join(path), text).unwrap();
    }
    std::fs::write(dir.join("main.to"), program).unwrap();
    let output = common::command(env!("CARGO_BIN_EXE_tondo"))
        .args(["run", "main.to"])
        .current_dir(&dir)
        .env("TONDO_RT_CHECK_LEAKS", "1")
        .output()
        .unwrap();
    let text = |bytes: &[u8]| String::from_utf8_lossy(bytes).into_owned();
    (text(&output.stdout), text(&output.stderr), output.status.success())
}

#[test]
fn connections_over_tls() {
    use rcgen::{BasicConstraints, CertificateParams, CertifiedIssuer, IsCa, KeyPair};
    let mut authority = CertificateParams::new(Vec::<String>::new()).unwrap();
    authority.is_ca = IsCa::Ca(BasicConstraints::Unconstrained);
    let authority = CertifiedIssuer::self_signed(authority, KeyPair::generate().unwrap()).unwrap();
    let key = KeyPair::generate().unwrap();
    let certificate =
        CertificateParams::new(vec!["localhost".to_string()]).unwrap().signed_by(&key, &authority).unwrap();
    let program = r#"
import std.console
import std.io
import std.net

/// Lines of up to 16 MiB, past the 1 MiB a line may have by default.
const Long: io.IoLimits = io.IoLimits { maxLineBytes: 16 * 1024 * 1024 }

fn echo(listener: net.Listener) {
    for connection in listener {
        match connection.readLine(limits: Long) {
            ok(some(line)) => _ = connection.write("secure {line}\n")
            ok(none) => {}
            err(error) => console.println("server: {error}")
        }
        _ = connection.close()
    }
}

fn main(): !net.NetError {
    let listener = net.listen("127.0.0.1", 0, tls: net.Tls.files("server.pem", "server.key"))?
    let port = listener.address().port
    spawn echo(listener)

    let stream = net.connectTls("localhost", port, trust: "authority.pem")?
    stream.write("hello\n")?
    console.println("{stream.readLine()?}")

    // More than the sockets take at once, both ways: the rest goes as they
    // take more.
    let long = net.connectTls("localhost", port, trust: "authority.pem")?
    long.write("{"x".repeat(8000000)}\n")?
    console.println("long {(long.readLine(limits: Long)? ?? "").length()}")

    // The system does not trust the authority, and the name must match.
    let attempts: Array[(String, String?)] = [("localhost", none), ("127.0.0.1", some("authority.pem"))]
    for (host, trust) in attempts {
        match net.connectTls(host, port, trust: trust) {
            ok(_) => console.println("unexpected connection")
            err(net.NetError.Tls(why)) => console.println("refused {host}: {why}")
            err(error) => console.println("{error}")
        }
    }

    // Plain text to a TLS listener fails its handshake on the server.
    let plain = net.connect("127.0.0.1", port)?
    plain.write("not a handshake\n")?
    _ = plain.readAll()

    match net.connectTls("localhost", port, trust: "missing.pem") {
        ok(_) => console.println("unexpected connection")
        err(error) => console.println("{"{error}".startsWith("TLS: the trusted certificates `missing.pem`")}")
    }
    match net.listen("127.0.0.1", 0, tls: net.Tls.files("missing.pem", "server.key")) {
        ok(_) => console.println("unexpected listener")
        err(error) => console.println("{"{error}".startsWith("TLS: the certificate `missing.pem`")}")
    }
    listener.close()
}
"#;
    let files =
        [("authority.pem", authority.pem()), ("server.pem", certificate.pem()), ("server.key", key.serialize_pem())];
    let (stdout, stderr, success) = run("net-tls", program, &files);
    let lines: Vec<&str> = stdout.lines().collect();
    assert_eq!(lines[0], "some(secure hello)", "{stdout}{stderr}");
    assert_eq!(lines[1], "long 8000007", "{stdout}{stderr}");
    assert!(lines.iter().filter(|l| l.starts_with("refused ")).count() == 2, "{stdout}{stderr}");
    assert!(lines.iter().filter(|l| l.starts_with("server: TLS: ")).count() >= 1, "{stdout}{stderr}");
    assert_eq!(lines.iter().filter(|l| **l == "true").count(), 2, "{stdout}{stderr}");
    assert!(success, "{stderr}");
}

/// `Stream.startTls` against a server that starts plain and answers a
/// `STARTTLS` line with TLS, as SMTP, PostgreSQL and MySQL do.
#[test]
fn starting_tls_on_a_plain_connection() {
    use rcgen::{CertificateParams, KeyPair};
    use std::io::{BufRead, BufReader, Write};
    use std::sync::Arc;
    let key = KeyPair::generate().unwrap();
    let certificate = CertificateParams::new(vec!["localhost".to_string()]).unwrap().self_signed(&key).unwrap();
    let listener = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
    let port = listener.local_addr().unwrap().port();
    let (der, key_der) = (certificate.der().clone(), key.serialize_der());
    let server = std::thread::spawn(move || {
        let (mut stream, _) = listener.accept().unwrap();
        let mut line = String::new();
        BufReader::new(&mut stream).read_line(&mut line).unwrap();
        assert_eq!(line, "STARTTLS\n");
        stream.write_all(b"GO\n").unwrap();
        let key = rustls_pki_types::PrivateKeyDer::Pkcs8(key_der.into());
        let provider = Arc::new(rustls::crypto::ring::default_provider());
        let config = rustls::ServerConfig::builder_with_provider(provider)
            .with_safe_default_protocol_versions()
            .unwrap()
            .with_no_client_auth()
            .with_single_cert(vec![der], key)
            .unwrap();
        let connection = rustls::ServerConnection::new(Arc::new(config)).unwrap();
        let mut tls = rustls::StreamOwned::new(connection, stream);
        let mut line = String::new();
        BufReader::new(&mut tls).read_line(&mut line).unwrap();
        tls.write_all(format!("secure {line}").as_bytes()).unwrap();
        tls.flush().unwrap();
    });
    let program = format!(
        r#"
import std.console
import std.net

fn main(): !net.NetError {{
    let plain = net.connect("127.0.0.1", {port})?
    plain.write("STARTTLS\n")?
    console.println("{{plain.readLine()?}}")
    let secure = plain.startTls("localhost", trust: "server.pem")?
    secure.write("hello\n")?
    console.println("{{secure.readLine()?}}")
    console.println("{{plain.readLine().isErr()}}")
}}
"#
    );
    let (stdout, stderr, success) = run("net-starttls", &program, &[("server.pem", certificate.pem())]);
    server.join().unwrap();
    assert_eq!(stdout, "some(GO)\nsome(secure hello)\ntrue\n", "{stderr}");
    assert!(success, "{stderr}");
}

/// A client that has gone before it is accepted, as one that resets its
/// connection, is a connection whose reads say so, or none at all where the
/// system keeps no address of it: never a failure to accept, which would end a
/// server, whether it calls `accept` or iterates. Each has the address of its
/// own client, and one that wrote and closed is heard.
#[test]
fn a_client_gone_before_it_is_accepted_ends_no_server() {
    use rcgen::{CertificateParams, KeyPair};
    use std::io::{BufRead, BufReader, Write};
    use std::os::fd::AsRawFd;
    let program = r#"
import std.console
import std.env
import std.net

/// What each connection says and where it is from, until one says "hello".
fn accepts(listener: net.Listener): Array[String] ! net.NetError {
    var heard: Array[String] = []
    for {
        if said(listener.accept()?, var heard) {
            return heard
        }
    }
}

fn iterates(listener: net.Listener): Array[String] {
    var heard: Array[String] = []
    for connection in listener {
        if said(connection, var heard) {
            return heard
        }
    }
    ["the iteration ended"]
}

fn said(connection: net.Stream, heard: var Array[String]): Bool {
    let line =
        match connection.readLine() {
            ok(line) => line ?? ""
            err(_) => ""
        }
    heard.push("{line}@{connection.remoteAddress()}")
    line == "hello"
}

/// Says "hello", and gives what the server hears.
fn says(way: String, address: net.Address): String ! net.NetError {
    let to =
        match way {
            "tcp" => net.connect("127.0.0.1", address.port)?
            "tls" => net.connectTls("localhost", address.port, trust: "server.pem")?
            _ => net.connectUnix(address.path)?
        }
    let heard = "hello@{to.localAddress()}"
    to.write("hello\n")?
    // Until the server lets go of it.
    _ = to.readAll()
    heard
}

fn serves(way: String, iterating: Bool): !net.NetError {
    let listener =
        match way {
            "tcp" => net.listen("127.0.0.1", 0)?
            "tls" => net.listen("127.0.0.1", 0, tls: net.Tls.files("server.pem", "server.key"))?
            _ => net.listenUnix("s")?
        }
    console.println("{listener.address()}")
    _ = console.readLine()
    let client = spawn says(way, listener.address())
    let heard: Array[String] ! net.NetError =
        if iterating { ok(iterates(listener)) } else { accepts(listener) }
    // The client waits no more, whatever was heard.
    listener.close()
    console.println(heard?.join(" "))
    console.println(client.wait()?)
}

fn main(): !net.NetError {
    let way = env.get("PROBE_WAY") ?? ""
    serves(way, iterating: false)?
    serves(way, iterating: true)?
}
"#;
    let dir = Path::new(env!("CARGO_TARGET_TMPDIR")).join("net-gone");
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir).unwrap();
    let key = KeyPair::generate().unwrap();
    let certificate = CertificateParams::new(vec!["localhost".to_string()]).unwrap().self_signed(&key).unwrap();
    std::fs::write(dir.join("server.pem"), certificate.pem()).unwrap();
    std::fs::write(dir.join("server.key"), key.serialize_pem()).unwrap();
    std::fs::write(dir.join("main.to"), program).unwrap();
    let built = common::command(env!("CARGO_BIN_EXE_tondo"))
        .args(["build", "main.to", "--output", "main"])
        .current_dir(&dir)
        .output()
        .unwrap();
    assert!(built.status.success(), "{}", String::from_utf8_lossy(&built.stderr));
    for way in ["tcp", "tls", "unix"] {
        let mut child = common::command(dir.join("main"))
            .current_dir(&dir)
            .env("PROBE_WAY", way)
            .env("TONDO_RT_CHECK_LEAKS", "1")
            .stdin(std::process::Stdio::piped())
            .stdout(std::process::Stdio::piped())
            .stderr(std::process::Stdio::piped())
            .spawn()
            .unwrap();
        let mut input = child.stdin.take().unwrap();
        let mut output = BufReader::new(child.stdout.take().unwrap());
        let mut line = || {
            let mut line = String::new();
            output.read_line(&mut line).unwrap();
            line.trim_end().to_string()
        };
        let mut wrong = Vec::new();
        for how in ["accept", "iteration"] {
            let address = line();
            let mut gone = Vec::new();
            // Several: a reset that has not arrived yet tests nothing.
            for turn in 0..6 {
                // One in the middle that writes and closes, which over TLS is
                // no handshake, and so says nothing.
                let writes = turn == 3;
                if way == "unix" {
                    let client = std::os::unix::net::UnixStream::connect(dir.join("s"));
                    if writes {
                        let _ = client.unwrap().write_all(b"bye\n");
                    }
                    continue;
                }
                let Ok(mut client) = std::net::TcpStream::connect(&address) else { continue };
                let from = client.local_addr().unwrap();
                if writes && way == "tcp" {
                    let _ = client.write_all(b"bye\n");
                    gone.push(format!("bye@{from}"));
                    continue;
                }
                gone.push(format!("@{from}"));
                // Closed with no time to linger, it resets.
                let now = libc::linger { l_onoff: 1, l_linger: 0 };
                let size = std::mem::size_of_val(&now) as libc::socklen_t;
                let (level, option) = (libc::SOL_SOCKET, libc::SO_LINGER);
                let set = unsafe { libc::setsockopt(client.as_raw_fd(), level, option, (&raw const now).cast(), size) };
                assert_eq!(set, 0);
            }
            let _ = input.write_all(b"go\n");
            let (heard, hello) = (line(), line());
            let mut heard: Vec<&str> = heard.split(' ').collect();
            let last = heard.pop();
            // Over a Unix socket a client has no address.
            let known = |one: &&str| way == "unix" && ["@", "bye@"].contains(one) || gone.iter().any(|g| g == one);
            let bye = heard.iter().filter(|one| one.starts_with("bye@")).count();
            if hello.is_empty() || last != Some(&hello) || !heard.iter().all(known) || bye != (way != "tls") as usize {
                wrong.push(format!("{way}, {how}: {heard:?} {last:?}, not {hello:?} after some of {gone:?}"));
            }
        }
        let ended = common::ended(child, "the server");
        let stderr = String::from_utf8_lossy(&ended.stderr);
        assert!(wrong.is_empty() && ended.status.success(), "{}\n{stderr}", wrong.join("\n"));
    }
}
