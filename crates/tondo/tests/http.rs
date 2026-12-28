//! `std.http` (14.24 of the standard library) against a small HTTP/1.1
//! server of the test's own, which answers by path.

mod common;

use std::io::{BufRead, BufReader, Read, Write};
use std::net::{TcpListener, TcpStream};
use std::path::Path;
use std::process::Stdio;
use std::time::Duration;

/// A request as the server read it: method, target, headers (lowercase
/// names) and body, without chunked framing.
struct Request {
    method: String,
    target: String,
    headers: Vec<(String, String)>,
    body: Vec<u8>,
}

fn read_request(stream: &mut BufReader<TcpStream>) -> Option<Request> {
    let mut line = String::new();
    stream.read_line(&mut line).ok()?;
    let mut parts = line.split_whitespace();
    let (method, target) = (parts.next()?.to_string(), parts.next()?.to_string());
    let mut headers = Vec::new();
    loop {
        let mut header = String::new();
        stream.read_line(&mut header).ok()?;
        let header = header.trim_end();
        if header.is_empty() {
            break;
        }
        let (name, value) = header.split_once(':')?;
        headers.push((name.trim().to_lowercase(), value.trim().to_string()));
    }
    let find = |name: &str| headers.iter().find(|(n, _)| n == name).map(|(_, v)| v.clone());
    let mut body = Vec::new();
    if let Some(length) = find("content-length") {
        body.resize(length.parse().ok()?, 0);
        stream.read_exact(&mut body).ok()?;
    } else if find("transfer-encoding").is_some_and(|t| t.contains("chunked")) {
        loop {
            let mut size = String::new();
            stream.read_line(&mut size).ok()?;
            let size = usize::from_str_radix(size.trim(), 16).ok()?;
            let mut chunk = vec![0; size + 2];
            stream.read_exact(&mut chunk).ok()?;
            if size == 0 {
                break;
            }
            body.extend_from_slice(&chunk[..size]);
        }
    }
    Some(Request { method, target, headers, body })
}

fn respond(stream: &mut TcpStream, status: &str, headers: &[(&str, String)], body: &[u8]) {
    let mut head = format!("HTTP/1.1 {status}\r\ncontent-length: {}\r\nconnection: close\r\n", body.len());
    for (name, value) in headers {
        head.push_str(&format!("{name}: {value}\r\n"));
    }
    head.push_str("\r\n");
    let _ = stream.write_all(head.as_bytes());
    let _ = stream.write_all(body);
}

fn serve(stream: TcpStream) {
    let mut reader = BufReader::new(stream.try_clone().unwrap());
    let Some(request) = read_request(&mut reader) else { return };
    let mut stream = stream;
    let header =
        |name: &str| request.headers.iter().find(|(n, _)| n == name).map(|(_, v)| v.clone()).unwrap_or_default();
    let path = request.target.split('?').next().unwrap_or_default();
    let query = request.target.split_once('?').map(|(_, q)| q.to_string()).unwrap_or_default();
    match path {
        "/hello" => respond(
            &mut stream,
            "200 OK",
            &[
                ("content-type", "text/plain".into()),
                ("x-echo", header("x-test")),
                ("set-cookie", "a=1".into()),
                ("set-cookie", "b=2".into()),
            ],
            format!("hello {} {query}", request.method).as_bytes(),
        ),
        "/json" => respond(
            &mut stream,
            "200 OK",
            &[("content-type", "application/json".into())],
            br#"{"name":"ada","age":36}"#,
        ),
        "/echo" => {
            let mut body = format!("{} {}\n", header("content-type"), request.body.len()).into_bytes();
            body.extend_from_slice(&request.body);
            respond(&mut stream, "200 OK", &[], &body)
        }
        "/missing" => respond(&mut stream, "404 Not Found", &[], b"nothing here"),
        // Encoded as the client asks, which it decodes.
        "/gzip" | "/deflate" => {
            let text = format!("decoded with {}", &path[1..]);
            let mut encoded = Vec::new();
            if path == "/gzip" {
                let mut encoder = flate2::write::GzEncoder::new(&mut encoded, flate2::Compression::default());
                encoder.write_all(text.as_bytes()).unwrap();
                encoder.finish().unwrap();
            } else {
                let mut encoder = flate2::write::ZlibEncoder::new(&mut encoded, flate2::Compression::default());
                encoder.write_all(text.as_bytes()).unwrap();
                encoder.finish().unwrap();
            }
            let accepted = header("accept-encoding");
            respond(
                &mut stream,
                "200 OK",
                &[("content-encoding", path[1..].into()), ("x-accepted", accepted)],
                &encoded,
            )
        }
        // `decoded with brotli`, as `brotli` writes it.
        "/brotli" => {
            let encoded = b"\x0f\x09\x80decoded with brotli\x03";
            respond(&mut stream, "200 OK", &[("content-encoding", "br".into())], encoded)
        }
        "/slow" => {
            // Time is what is under test: a server slower than the client's
            // timeout.
            std::thread::sleep(std::time::Duration::from_secs(3));
            respond(&mut stream, "200 OK", &[], b"late")
        }
        "/redirect" => respond(&mut stream, "302 Found", &[("location", "/hello?from=redirect".into())], b""),
        "/events" => respond(
            &mut stream,
            "200 OK",
            &[("content-type", "text/event-stream".into())],
            b": comment\nevent: greeting\ndata: hello\ndata: world\nid: 1\n\ndata: second\n\n",
        ),
        "/lines" => respond(&mut stream, "200 OK", &[], b"{\"n\":1}\n{\"n\":2}\n{\"n\":3}\n"),
        "/big" => respond(&mut stream, "200 OK", &[], &vec![b'x'; 1 << 20]),
        "/latin" => respond(
            &mut stream,
            "200 OK",
            &[("content-type", "text/plain; charset=ISO-8859-1".into())],
            b"a\xf1o \x80\nl\xednea\n",
        ),
        "/sjis" => {
            respond(&mut stream, "200 OK", &[("content-type", "text/plain; charset=Shift_JIS".into())], b"\x93\xfa")
        }
        _ => respond(&mut stream, "500 Internal Server Error", &[], b"unknown path"),
    }
}

fn server() -> String {
    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    let address = listener.local_addr().unwrap();
    std::thread::spawn(move || {
        for stream in listener.incoming().flatten() {
            std::thread::spawn(move || serve(stream));
        }
    });
    format!("http://{address}")
}

#[test]
fn client_against_a_local_server() {
    let base = server();
    let dir = Path::new(env!("CARGO_TARGET_TMPDIR")).join("http-client");
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir).unwrap();
    std::fs::write(dir.join("report.txt"), "the report").unwrap();
    let program = r#"
import std.console
import std.env
import std.fs
import std.http
import std.io
import std.time

pub type Person = { name: String, age: Int }

fn status(client: http.Client, index: Int): Int {
    match client.get("/hello", query: ["i": "{index}"]) {
        ok(response) => response.status()
        err(_) => 0
    }
}

fn main(): !(http.HttpError | fs.FsError) {
    let base = env.get("BASE") ?? ""
    let hello = http.get("{base}/hello", query: ["q": "a b"], headers: ["X-Test": "yes"])?
    console.println("{hello.status()} {hello.reason()} {hello.version()} {hello.header("X-ECHO")} {hello.headerValues("set-cookie")}")
    console.println(hello.text()?)
    for line in hello.lines() {
        console.println("{line.isErr()}")
    }
    console.print(http.get("{base}/latin")?.text()?)
    for line in http.get("{base}/latin")?.lines() {
        console.println(line?)
    }
    console.println("{http.get("{base}/sjis")?.text()}")

    let client = http.Client(baseUrl: base, headers: ["X-Test": "client"])
    let ada: Person = client.get("/json")?.json()?
    console.println("{ada.name} {ada.age}")
    console.println(client.post("/echo", body: http.Body.json(ada))?.text()?)
    console.println(client.post("/echo", body: http.Body.form(["a": "1", "b": "x y"]))?.text()?)
    let form = http.Body.multipart([
        http.Part.field("title", "Report"),
        http.Part.file("report", path: "report.txt"),
        http.Part.bytes("data", "abc".bytes(), fileName: "data.bin", contentType: "application/octet-stream"),
    ])
    let multipart = client.post("/echo", body: form)?.text()?
    console.println("{multipart.startsWith("multipart/form-data; boundary=")} {multipart.contains("the report")} {multipart.contains("filename=\"report.txt\"")} {multipart.contains("Report")}")
    let streamed = client.put("/echo", body: http.Body.stream(io.reader("streamed body"), contentType: "text/plain"))?.text()?
    console.println(streamed)

    match client.get("/missing") {
        err(http.HttpError.Status(response)) => console.println("{response.status()} {response.text()?}")
        _ => console.println("expected a status error")
    }
    console.println("{client.get("/missing")}")
    console.println("{client.get("/slow", timeout: time.milliseconds(200))}")
    console.println("{"{http.get("http://127.0.0.1:1/")}".startsWith("err(cannot connect")}")
    console.println("{"{http.get("not a url")}".startsWith("err(invalid URL")}")
    let redirected = client.get("/redirect")?
    console.println("{redirected.url().endsWith("/hello?from=redirect")} {redirected.text()?}")
    let gzipped = client.get("/gzip")?
    console.println("{gzipped.text()?} {gzipped.header("content-encoding")} {gzipped.header("x-accepted")}")
    console.println("{client.get("/deflate")?.text()?} {client.get("/brotli")?.text()?}")
    // Asked for by the program, the encoding is the program's to decode.
    console.println("{client.get("/gzip", headers: ["Accept-Encoding": "gzip"])?.header("content-encoding")}")

    for event in client.get("/events")?.events() {
        let e = event?
        console.println("{e.event}: {e.data} {e.id}")
    }
    var count = 0
    for line in client.get("/lines")?.lines() {
        count += line?.length()
    }
    console.println("{count}")
    let out = fs.open("big.bin", fs.OpenMode.Write)?.writer()
    console.println("{client.get("/big")?.copyTo(out)?}")
    out.close().expect("closes")
    console.println("{fs.metadata("big.bin")?.size}")

    // Tasks wait for their requests without holding a worker.
    var group = Group[Int]()
    for index in 0..64 {
        group.add(spawn status(client, index))
    }
    console.println("{group.wait().all((code) { code == 200 })}")
}
"#;
    std::fs::write(dir.join("main.to"), program).unwrap();
    let output = common::command(env!("CARGO_BIN_EXE_tondo"))
        .args(["run", "main.to"])
        .current_dir(&dir)
        .env("BASE", &base)
        .env("TONDO_RT_CHECK_LEAKS", "1")
        .output()
        .unwrap();
    let stdout = String::from_utf8_lossy(&output.stdout);
    let stderr = String::from_utf8_lossy(&output.stderr);
    let expected = "\
200 OK HTTP/1.1 some(yes) [a=1, b=2]
hello GET q=a%20b
true
año €
línea
año €
línea
err(the body: it is in `shift_jis`, a charset Tondo does not decode: read its bytes with `bytes()` instead)
ada 36
application/json 23
{\"name\":\"ada\",\"age\":36}
application/x-www-form-urlencoded 11
a=1&b=x%20y
true true true true
text/plain 13
streamed body
404 nothing here
err(GET BASE/missing answered 404 Not Found)
err(the request timed out)
true
true
true hello GET from=redirect
decoded with gzip none some(gzip, deflate, br)
decoded with deflate decoded with brotli
some(gzip)
greeting: hello
world some(1)
message: second none
21
1048576
1048576
true
"
    .replace("BASE", &base);
    assert_eq!(stdout, expected, "{stderr}");
    assert!(output.status.success(), "{stderr}");
}

/// A WebSocket server that echoes text, reverses bytes and closes after
/// `bye`.
fn websocket_server() -> String {
    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    let address = listener.local_addr().unwrap();
    std::thread::spawn(move || {
        for stream in listener.incoming().flatten() {
            std::thread::spawn(move || {
                use tungstenite::Message;
                let Ok(mut socket) = tungstenite::accept(stream) else { return };
                while let Ok(message) = socket.read() {
                    match message {
                        Message::Text(text) => {
                            let _ = socket.send(Message::Text(format!("echo: {text}").into()));
                            if text.as_str() == "bye" {
                                let _ = socket.close(None);
                            }
                        }
                        Message::Binary(data) => {
                            let reversed: Vec<u8> = data.iter().rev().copied().collect();
                            let _ = socket.send(Message::Binary(reversed.into()));
                        }
                        Message::Close(_) => break,
                        _ => {}
                    }
                }
            });
        }
    });
    format!("ws://{address}")
}

#[test]
fn websocket_against_a_local_server() {
    let url = websocket_server();
    let dir = Path::new(env!("CARGO_TARGET_TMPDIR")).join("http-websocket");
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir).unwrap();
    let program = r#"
import std.console
import std.env
import std.http

fn main(): !http.HttpError {
    let socket = http.WebSocket.connect("{env.get("WS") ?? ""}/chat", headers: ["X-Test": "yes"])?
    socket.sendText("hola")?
    socket.sendBytes([Byte(1u8), Byte(2u8), Byte(3u8)])?
    console.println("{socket.receive()?}")
    socket.sendText("bye")?
    for message in socket {
        match message? {
            http.Message.Text(text) => console.println(text)
            http.Message.Binary(bytes) => console.println("{bytes}")
        }
    }
    console.println("closed {socket.receive()?}")
    match http.WebSocket.connect("ws://127.0.0.1:1/") {
        err(error) => console.println("{"{error}".startsWith("cannot connect")}")
        ok(_) => console.println("connected")
    }
}
"#;
    std::fs::write(dir.join("main.to"), program).unwrap();
    let output = common::command(env!("CARGO_BIN_EXE_tondo"))
        .args(["run", "main.to"])
        .current_dir(&dir)
        .env("WS", &url)
        .env("TONDO_RT_CHECK_LEAKS", "1")
        .output()
        .unwrap();
    let stdout = String::from_utf8_lossy(&output.stdout);
    let stderr = String::from_utf8_lossy(&output.stderr);
    assert_eq!(stdout, "some(echo: hola)\n[3, 2, 1]\necho: bye\nclosed none\ntrue\n", "{stderr}");
    assert!(output.status.success(), "{stderr}");
}

/// A Tondo program in a directory of its own, run with `TONDO_RT_CHECK_LEAKS`.
fn run(name: &str, program: &str, files: &[(&str, String)]) -> (String, String, bool) {
    let dir = Path::new(env!("CARGO_TARGET_TMPDIR")).join(name);
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir).unwrap();
    for (path, text) in files {
        let path = dir.join(path);
        std::fs::create_dir_all(path.parent().unwrap()).unwrap();
        std::fs::write(path, text).unwrap();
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
fn server_routes_files_and_uploads() {
    let program = r#"import std.console
import std.embed
import std.encoding
import std.fs
import std.http
import std.io
import std.time

const Site: fs.FileSystem = embed.files("site")

pub type NewUser = { name: String, email: String }
pub type User = { id: Int, name: String, email: String }

fn main(): !(http.HttpError | fs.FsError) {
    var app = http.App()
    app.use((request, next) {
        let reply = next(request)?
        reply.header("x-served-by", "tondo").header("x-route", request.route() ?? "-")
    })
    app.get("/users/:id", (request) {
        let id = request.intParam("id")?
        if id == 7 {
            fail http.Problem.notFound("no user 7")
        }
        http.Reply.json(User { id, name: "ada", email: "ada@example.com" })
    })
    app.get("/users/me", (request) { http.Reply.text("me") })
    app.post("/text", (request) { http.Reply.text(request.text()?) })
    app.post("/users", (request) {
        let input: NewUser = request.json()?
        http.Reply.json(User { id: 1, name: input.name, email: input.email }, status: 201)
    })
    app.get("/search", (request) {
        http.Reply.text("{request.query("q")} {request.queryValues("tag")} {request.intQuery("page")?}")
    })
    app.get("/boom", (request) {
        fail http.Problem.from("the database is down")
    })
    app.get("/crash", (_) {
        let empty: Array[String] = []
        http.Reply.text(empty[0])
    })
    app.get("/events", (request) {
        let (sender, receiver) = channel[http.Event](4)
        spawn detached produce(sender)
        http.Reply.events(receiver)
    })
    app.websocket("/chat", (_, socket) {
        for message in socket {
            socket.sendText("echo: {message?}")?
        }
    })
    var admin = http.App()
    admin.use((request, next) {
        match request.header("authorization") {
            some(_) => next(request)?
            none => fail http.Problem.unauthorized()
        }
    })
    admin.get("/stats", (request) { http.Reply.text("stats") })
    app.mount("/admin", admin)
    app.files("/files", fs.disk("data"))
    app.uploads("/files", "data")
    app.files("/browse", fs.disk("data"), listing: true)
    app.files("/site", Site)

    let server = app.start()?
    let client = http.Client(baseUrl: server.url())
    console.println(server.url())

    let ada = client.get("/users/42")?
    console.println("{ada.status()} {ada.header("x-served-by")} {ada.text()?}")
    console.println("{ada.header("x-route")}")
    console.println(client.get("/users/me")?.text()?)
    console.println("{client.get("/users/x")}")
    match client.get("/users/7") {
        err(http.HttpError.Status(response)) => console.println("{response.status()} {response.header("content-type")} {response.text()?}")
        other => console.println("unexpected {other}")
    }
    let created = client.post("/users", body: http.Body.json(NewUser { name: "bo", email: "bo@example.com" }))?
    console.println("{created.status()} {created.text()?}")
    console.println("{client.post("/users", body: http.Body.text("nope"))}")
    console.println(client.get("/search", query: ["q": "a b", "page": "2"])?.text()?)
    console.println(client.get("/search?tag=x&tag=y")?.text()?)
    let latin = encoding.hexDecode("61f16f2080").expect("hexadecimal")
    console.println(client.post("/text", body: http.Body.bytes(latin, contentType: "text/plain; charset=latin1"))?.text()?)
    console.println("{client.get("/boom")}")
    console.println("{client.get("/nowhere")}")
    console.println("{client.delete("/users/1")}")
    console.println("{client.get("/admin/stats")}")
    console.println(client.get("/admin/stats", headers: ["Authorization": "Bearer x"])?.text()?)

    for event in client.get("/events")?.events() {
        let e = event?
        console.println("event {e.event} {e.data} {e.id}")
    }

    let socket = http.WebSocket.connect("{server.url().replace("http://", "ws://")}/chat")?
    socket.sendText("hi")?
    console.println("{socket.receive()?}")
    socket.close()?

    let whole = client.get("/files/letters.txt")?
    console.println("{whole.header("accept-ranges")} {whole.header("content-type")} {whole.text()?}")
    let part = client.get("/files/letters.txt", headers: ["Range": "bytes=10-"])?
    console.println("{part.status()} {part.header("content-range")} {part.text()?}")
    let tail = client.get("/files/letters.txt", headers: ["Range": "bytes=-3"])?
    console.println("{tail.status()} {tail.text()?}")
    let etag = whole.header("etag") ?? ""
    console.println("{client.get("/files/letters.txt", headers: ["If-None-Match": etag])?.status()}")
    console.println("{client.get("/files/letters.txt", headers: ["Range": "bytes=50-"])}")
    console.println("{client.get("/files/missing.txt")}")
    console.println("{client.get("/files/..%2Fsecret")}")
    let head = client.head("/files/letters.txt")?
    console.println("{head.header("content-length")}")

    let first = client.put("/files/up/notes.txt", body: http.Body.text("hello "))?
    console.println("{first.status()} {first.text()?}")
    let resumed = client.put("/files/up/notes.txt", body: http.Body.text("world"), headers: ["Content-Range": "bytes 6-10/11"])?
    console.println("{resumed.status()} {resumed.text()?}")
    console.println(client.get("/files/up/notes.txt")?.text()?)
    let form = http.Body.multipart([
        http.Part.field("note", "ignored"),
        http.Part.bytes("file", "abc".bytes(), fileName: "a.bin"),
        http.Part.bytes("file", "defg".bytes(), fileName: "b.bin"),
    ])
    // A client reads what an upload saved as `Saved` values.
    let saved = client.post("/files/batch", body: form)?.json[Array[http.Saved]]()?
    console.println("{saved.map((file) { "{file.path} {file.size}" })}")
    console.println(client.get("/files/batch/b.bin")?.text()?)
    // A directory, listed: folders first, each file with its size and a
    // link to download it; a parent but at the top; none without `listing`.
    let top = client.get("/browse/")?.text()?
    let up = top.find("<a href=\"/browse/up\">up/</a>") ?? -1
    let letters = top.find("<a href=\"/browse/letters.txt\">letters.txt</a></td><td class=\"size\">20 B</td>") ?? -1
    console.println("{up >= 0} {letters > up} {top.contains("download>download")} {top.contains("../")}")
    let folder = client.get("/browse/up")?.text()?
    console.println("{folder.contains("<a href=\"/browse/\">../</a>")} {folder.contains("/browse/up/notes.txt")}")
    console.println("{client.get("/files/up")}")
    // Embedded files, from memory: a folder's index, ranges and `ETag`s;
    // not the hidden ones.
    let index = client.get("/site/")?
    console.println("{index.header("content-type")} {index.text()?}")
    let style = client.get("/site/css/site.css", headers: ["Range": "bytes=2-"])?
    console.println("{style.status()} {style.header("content-type")} {style.text()?}")
    let tag = style.header("etag") ?? ""
    console.println("{client.get("/site/css/site.css", headers: ["If-None-Match": tag])?.status()}")
    console.println("{client.get("/site/.env")}")
    // A handler that panics answers 500, and the server goes on.
    console.println("{client.get("/crash")}")
    console.println(client.get("/users/me")?.text()?)
    server.stop()
}

fn produce(events: Sender[http.Event]) {
    events.send(http.Event { event: "tick", data: "one", id: some("1") })
    events.send(http.Event { event: "message", data: "two\nlines", id: none })
    events.close()
}
"#;
    let files = [
        ("data/letters.txt", "0123456789abcdefghij".into()),
        ("site/index.html", "<h1>home</h1>".into()),
        ("site/css/site.css", "body {}".into()),
        ("site/.env", "secret".into()),
    ];
    let (stdout, stderr, success) = run("http-server", program, &files);
    let base = stdout.lines().next().unwrap_or_default().to_string();
    let expected = "BASE\n200 some(tondo) {\"id\":42,\"name\":\"ada\",\"email\":\"ada@example.com\"}\nsome(/users/:id)\nme\nerr(GET BASE/users/x answered 400 Bad Request)\n404 some(application/problem+json) {\"status\":404,\"detail\":\"no user 7\"}\n201 {\"id\":1,\"name\":\"bo\",\"email\":\"bo@example.com\"}\nerr(POST BASE/users answered 400 Bad Request)\nsome(a b) [] some(2)\nnone [x, y] none\naño €\nerr(GET BASE/boom answered 500 Internal Server Error)\nerr(GET BASE/nowhere answered 404 Not Found)\nerr(DELETE BASE/users/1 answered 405 Method Not Allowed)\nerr(GET BASE/admin/stats answered 401 Unauthorized)\nstats\nevent tick one some(1)\nevent message two\nlines none\nsome(echo: hi)\nsome(bytes) some(text/plain) 0123456789abcdefghij\n206 some(bytes 10-19/20) abcdefghij\n206 hij\n304\nerr(GET BASE/files/letters.txt answered 416 Range Not Satisfiable)\nerr(GET BASE/files/missing.txt answered 404 Not Found)\nerr(GET BASE/files/..%2Fsecret answered 403 Forbidden)\nsome(20)\n201 [{\"path\":\"up/notes.txt\",\"size\":6}]\n200 [{\"path\":\"up/notes.txt\",\"size\":11}]\nhello world\n[batch/a.bin 3, batch/b.bin 4]\ndefg\ntrue true true false\ntrue true\nerr(GET BASE/files/up answered 404 Not Found)\nsome(text/html) <h1>home</h1>\n206 some(text/css) dy {}\n304\nerr(GET BASE/site/.env answered 404 Not Found)\nerr(GET BASE/crash answered 500 Internal Server Error)\nme\n".replace("BASE", &base);
    assert_eq!(stdout, expected, "{stderr}");
    assert!(success, "{stderr}");
    assert!(stderr.contains("http: 500 the database is down"), "{stderr}");
    assert!(stderr.contains("panic[P0001]: bounds: index 0 is out of bounds: the array is empty\n"), "{stderr}");
    assert!(stderr.contains("  method: GET\n  path: /crash\n"), "{stderr}");
}

/// What `App.files` serves of the places of `common::confinement`: a
/// disk's tree, the same through an overlay and as the `sub` of its parent,
/// and the trees below it of `SUBS`, each file with `GET`, `HEAD`, `304`,
/// `206` and `416`, each directory's index and listing, and a parent, or the
/// directory of a `sub`, replaced by a link that leaves between the
/// handler's reply and its sending, which a middleware does there.
/// Nothing outside the tree is served, listed or changed.
#[test]
fn files_stay_inside_their_tree() {
    use common::confinement::{self, Read};
    let program = r#"import std.console
import std.fs
import std.http

fn main() {
    var app = http.App()
    app.use((request, next) {
        let reply = next(request)?
        if request.path() == "/replaced/dir/nested.txt" {
            // The handler gave its reply: the server opens the file after this.
            fs.rename("tree/root/dir", "tree/root/dir-before").expect("the directory moves")
            fs.createSymlink("../outside", "tree/root/dir").expect("the link is made")
        }
        if request.path() == "/linked/nested.txt" {
            fs.remove("tree/root/link-dir").expect("the link goes")
            fs.createSymlink("../outside", "tree/root/link-dir").expect("the link is made")
        }
        reply
    })
    app.files("/files", fs.disk("tree/root"))
    app.files("/layer", fs.overlay(fs.memory(), fs.disk("tree/root")))
    app.files("/sub", fs.disk("tree").sub("root"))
    app.files("/browse", fs.disk("tree/root"), listing: true)
    app.files("/replaced", fs.disk("tree/root"))
    app.files("/left", fs.disk("tree/root").sub("../outside"))
    app.files("/left-layer", fs.overlay(fs.memory(), fs.disk("tree/root")).sub("../outside"))
    app.files("/left-browse", fs.disk("tree/root").sub("../outside"), listing: true)
    app.files("/linked", fs.disk("tree/root").sub("link-dir"))
    app.files("/linked-layer", fs.overlay(fs.memory(), fs.disk("tree/root")).sub("link-dir"))
    for (i, subs) in [SUBS].iter().enumerate() {
        let top = fs.disk("tree/root")
        let tree = subs.split(">").reduce(top, (tree, sub) => tree.sub(sub))
        app.files("/below{i}", tree)
        app.files("/below-layer{i}", fs.overlay(fs.memory(), tree))
        app.files("/below-browse{i}", tree, listing: true)
    }
    let client = app.client()
    for asked in [ASKED] {
        let (kind, path) = asked.splitOnce(" ").expect("a kind and a path")
        let answer = match kind {
            "HEAD" => client.head(path)
            "304" => {
                let tag = match client.get(path) {
                    ok(response) => response.header("etag") ?? ""
                    err(_) => ""
                }
                client.get(path, headers: ["If-None-Match": tag])
            }
            "206" => client.get(path, headers: ["Range": "bytes=0-1"])
            "416" => client.get(path, headers: ["Range": "bytes=100-"])
            _ => client.get(path)
        }
        console.println("{asked}\t{shown(answer)}")
    }
}

/// The status, the length and the body of an answer, on one line.
fn shown(answer: http.Response ! http.HttpError): String {
    let response = match answer {
        ok(response) => response
        err(http.HttpError.Status(response)) => response
        err(other) => return "failed {other}"
    }
    let body = match response.text() {
        ok(text) => text.replace("\n", "\\n")
        err(error) => "unreadable {error}"
    }
    "{response.status()}\t{response.header("content-length") ?? "-"}\t{body}"
}
"#;
    let dir = Path::new(env!("CARGO_TARGET_TMPDIR")).join("http-files-inside");
    let _ = std::fs::remove_dir_all(&dir);
    let layout = confinement::lay_out(&dir.join("tree"));
    let before = confinement::Outside::take(&layout);
    // Each request a line asks, with what it must answer: a status, and the
    // body of one that succeeds; a listing's names.
    let mut asked: Vec<(String, u16, Expected)> = Vec::new();
    let each_kind = |path: String, read: &Read, refused: u16| match read {
        Read::Gives(text) => vec![
            (format!("GET {path}"), 200, Expected::Body(text.to_string())),
            (format!("HEAD {path}"), 200, Expected::Length(text.len())),
            (format!("304 {path}"), 304, Expected::Body(String::new())),
            (format!("206 {path}"), 206, Expected::Body(text[..2].to_string())),
            (format!("416 {path}"), 416, Expected::Body(String::new())),
        ],
        Read::Refused | Read::Missing => {
            let status = if *read == Read::Refused { refused } else { 404 };
            ["GET", "HEAD", "304", "206", "416"].map(|kind| (format!("{kind} {path}"), status, Expected::Any)).into()
        }
    };
    for case in confinement::READS {
        // A `..` goes in one segment, as a client that does not clean it sends it.
        let (url, refused) = match case.path.contains("..") {
            true => (case.path.replace('/', "%2F"), 403),
            false => (case.path.to_string(), 404),
        };
        for prefix in ["files", "layer", "sub"] {
            asked.extend(each_kind(format!("/{prefix}/{url}"), &case.read, refused));
        }
    }
    for (i, case) in confinement::SUBS.iter().enumerate() {
        for prefix in ["below", "below-layer"] {
            for (path, _) in confinement::SUB_READS {
                asked.extend(each_kind(format!("/{prefix}{i}/{path}"), &case.read(path), 404));
            }
            // The index of the tree's own directory.
            let index = if case.stays { Read::Gives(confinement::INDEX.into()) } else { Read::Refused };
            asked.extend(each_kind(format!("/{prefix}{i}/"), &index, 404));
        }
    }
    for (i, case) in confinement::SUBS.iter().enumerate() {
        let (status, names) = match case.lists() {
            Read::Gives(names) => (200, Expected::Names(names.to_string())),
            _ => (404, Expected::Any),
        };
        asked.push((format!("GET /below-browse{i}/"), status, names));
    }
    // A `sub` that leaves by its name holds nothing.
    for path in ["left/secret.txt", "left-layer/secret.txt", "left/", "left-browse/", "left/file.txt"] {
        asked.extend(each_kind(format!("/{path}"), &Read::Missing, 404));
    }
    for case in confinement::LISTINGS {
        let listed = case.lists();
        let (status, names) = match &listed {
            Read::Gives(names) => (200, Expected::Names(names.to_string())),
            _ => (404, Expected::Any),
        };
        asked.push((format!("GET /browse/{}", case.path), status, names));
        let index = matches!(&listed, Read::Gives(names) if names.split(' ').any(|name| name == "index.html"));
        let (status, body) =
            if index { (200, Expected::Body(confinement::INDEX.into())) } else { (404, Expected::Any) };
        asked.push((format!("GET /files/{}", case.path), status, body));
    }
    // Last, as they change the tree.
    asked.push(("GET /linked/nested.txt".into(), 404, Expected::Any));
    asked.push(("GET /linked-layer/nested.txt".into(), 404, Expected::Any));
    asked.push(("GET /replaced/dir/nested.txt".into(), 404, Expected::Any));
    let list: Vec<String> = asked.iter().map(|(line, _, _)| format!("\"{line}\"")).collect();
    let subs: Vec<String> = confinement::SUBS.iter().map(|case| format!("\"{}\"", case.subs.join(">"))).collect();
    let program = program.replace("[ASKED]", &format!("[{}]", list.join(", ")));
    std::fs::write(dir.join("main.to"), program.replace("[SUBS]", &format!("[{}]", subs.join(", ")))).unwrap();
    let output = common::command(env!("CARGO_BIN_EXE_tondo"))
        .args(["run", "main.to"])
        .current_dir(&dir)
        .env("TONDO_RT_CHECK_LEAKS", "1")
        .output()
        .unwrap();
    let (stdout, stderr) = (String::from_utf8_lossy(&output.stdout), String::from_utf8_lossy(&output.stderr));
    assert!(output.status.success(), "{stderr}");
    let answers: Vec<&str> = stdout.lines().collect();
    assert_eq!(answers.len(), asked.len(), "{stdout}\n{stderr}");
    let mut wrong = Vec::new();
    for ((line, status, expected), answer) in asked.iter().zip(&answers) {
        let fields: Vec<&str> = answer.splitn(4, '\t').collect();
        let [said, got, length, body] = fields[..] else {
            wrong.push(format!("{line}: {answer}"));
            continue;
        };
        let leaked = [confinement::SECRET, confinement::OUTSIDE_NESTED, confinement::OUTSIDE_INDEX]
            .iter()
            .any(|text| body.contains(&text.replace('\n', "\\n")));
        let right = said == line
            && got == status.to_string()
            && !leaked
            && match expected {
                Expected::Any => true,
                Expected::Body(text) => body == text.replace('\n', "\\n"),
                Expected::Length(size) => length == size.to_string() && body.is_empty(),
                Expected::Names(names) => listed(body) == *names,
            };
        if !right {
            wrong.push(format!("{line}: expected {status} {expected:?}, answered {}", &answer[line.len()..]));
        }
    }
    assert!(wrong.is_empty(), "{} of {} answers are wrong:\n{}", wrong.len(), asked.len(), wrong.join("\n"));
    assert_eq!(confinement::Outside::take(&layout), before);
}

/// What an answer of `files_stay_inside_their_tree` must hold beside its
/// status.
#[derive(Debug)]
enum Expected {
    Any,
    Body(String),
    Length(usize),
    Names(String),
}

/// The names a listing page shows, sorted and joined by spaces.
fn listed(page: &str) -> String {
    let mut names: Vec<&str> = page
        .split("<tr><td><a href=\"")
        .skip(1)
        .filter_map(|row| row.split_once("\">")?.1.split_once("</a>").map(|(name, _)| name.trim_end_matches('/')))
        .filter(|name| *name != "..")
        .collect();
    names.sort();
    names.join(" ")
}

/// What `App.uploads` writes at the places of `common::confinement`: each
/// with a `PUT`, a `PUT` that resumes from the fifth byte and a multipart
/// `POST` of its file name to its folder, and a directory replaced by a link
/// that leaves before an upload to it, which a middleware does. What lands
/// lands where the table says, and nothing outside the directory changes.
#[test]
fn uploads_stay_inside_their_directory() {
    use common::confinement::{self, Write};
    let program = r#"import std.console
import std.fs
import std.http

fn main() {
    var app = http.App()
    app.use((request, next) {
        if request.path() == "/put/dir/after.txt" {
            fs.rename("tree/root/dir", "tree/root/dir-before").expect("the directory moves")
            fs.createSymlink("../outside", "tree/root/dir").expect("the link is made")
        }
        // What a middleware that reads the body gives on.
        if request.header("x-given").isSome() {
            return next(request.withBody(request.bytes()?))?
        }
        next(request)?
    })
    app.uploads("/put", "tree/root")
    let client = app.client()
    for asked in [ASKED] {
        let fields = asked.split(" ")
        let (kind, url, name, place) = (fields[0], fields[1], fields[2], fields[3])
        let given: Map[String, String] = if kind.startsWith("GIVEN-") { ["x-given": "yes"] } else { [:] }
        let answer = match kind.removePrefix("GIVEN-") {
            "PUT" => client.put(url, body: http.Body.text("put {url}\n"), headers: given)
            "RESUME" => client.put(
                url,
                body: http.Body.text("resumed\n"),
                headers: given.merge(["Content-Range": "bytes 4-11/12"]),
            )
            _ => {
                let part = http.Part.bytes("file", "posted {name}\n".bytes(), fileName: name, contentType: "text/plain")
                client.post(url, body: http.Body.multipart([part]))
            }
        }
        let landed = match place {
            "-" => "-"
            _ => match fs.readText("tree/root/{place}") {
                ok(text) => text.replace("\n", "\\n")
                err(error) => "unread {error}"
            }
        }
        console.println("{asked}\t{shown(answer)}\t{landed}")
    }
}

/// The status and the body of an answer.
fn shown(answer: http.Response ! http.HttpError): String {
    let response = match answer {
        ok(response) => response
        err(http.HttpError.Status(response)) => response
        err(other) => return "failed {other}"
    }
    match response.text() {
        ok(text) => "{response.status()}\t{text.replace("\n", "\\n")}"
        err(error) => "{response.status()}\tunreadable {error}"
    }
}
"#;
    let dir = Path::new(env!("CARGO_TARGET_TMPDIR")).join("http-uploads-inside");
    let _ = std::fs::remove_dir_all(&dir);
    let layout = confinement::lay_out(&dir.join("tree"));
    let before = confinement::Outside::take(&layout);
    // Each request, as `kind url file-name place`, with its status and, for
    // one that lands, the reply's body and what the place holds after it.
    let mut asked: Vec<(String, u16, Option<Landed>)> = Vec::new();
    for case in confinement::WRITES {
        // A `..` goes in one segment, as a client that does not clean it
        // sends it, and in a file name as a client gives one.
        let lexical = case.path.contains("..");
        let url = format!("/put/{}", case.path.replace('/', if lexical { "%2F" } else { "/" }));
        let (folder, name) = match case.path.rsplit_once('/') {
            _ if lexical => ("", case.path),
            Some((folder, name)) => (folder, name),
            None => ("", case.path),
        };
        let post = format!("/put/{folder}");
        match case.write {
            Write::Lands(place) => {
                let saved = |size: usize| format!(r#"[{{"path":"{}","size":{size}}}]"#, case.path);
                let put = format!("put {url}\n");
                let posted = format!("posted {name}\n");
                let lands = |reply: String, text: &str| Some(Landed { reply, text: text.replace('\n', "\\n") });
                // The body that arrives, and the same one given on.
                for given in ["", "GIVEN-"] {
                    asked.push((format!("{given}PUT {url} - {place}"), 201, lands(saved(put.len()), &put)));
                    asked.push((
                        format!("{given}RESUME {url} - {place}"),
                        200,
                        lands(saved(12), &format!("{}resumed\n", &put[..4])),
                    ));
                }
                asked.push((format!("POST {post} {name} {place}"), 201, lands(saved(posted.len()), &posted)));
            }
            Write::Refused => {
                let status = if lexical { 403 } else { 404 };
                for given in ["", "GIVEN-"] {
                    asked.push((format!("{given}PUT {url} - -"), status, None));
                    asked.push((format!("{given}RESUME {url} - -"), status, None));
                }
                asked.push((format!("POST {post} {name} -"), status, None));
            }
        }
    }
    // Last, as it changes the tree.
    asked.push(("PUT /put/dir/after.txt - -".into(), 404, None));
    asked.push(("GIVEN-PUT /put/dir/given.txt - -".into(), 404, None));
    let list: Vec<String> = asked.iter().map(|(line, _, _)| format!("\"{line}\"")).collect();
    std::fs::write(dir.join("main.to"), program.replace("ASKED", &list.join(", "))).unwrap();
    let output = common::command(env!("CARGO_BIN_EXE_tondo"))
        .args(["run", "main.to"])
        .current_dir(&dir)
        .env("TONDO_RT_CHECK_LEAKS", "1")
        .output()
        .unwrap();
    let (stdout, stderr) = (String::from_utf8_lossy(&output.stdout), String::from_utf8_lossy(&output.stderr));
    assert!(output.status.success(), "{stderr}");
    let answers: Vec<&str> = stdout.lines().collect();
    assert_eq!(answers.len(), asked.len(), "{stdout}\n{stderr}");
    println!("{} answers", answers.len());
    let mut wrong = Vec::new();
    for ((line, status, lands), answer) in asked.iter().zip(&answers) {
        let fields: Vec<&str> = answer.splitn(4, '\t').collect();
        let right = match (&fields[..], lands) {
            ([said, got, reply, landed], Some(Landed { reply: saved, text })) => {
                said == line && *got == status.to_string() && reply == saved && landed == text
            }
            ([said, got, _, landed], None) => said == line && *got == status.to_string() && *landed == "-",
            _ => false,
        };
        if !right {
            wrong.push(format!(
                "{line}: expected {status} {lands:?}, answered {}",
                &answer[line.len().min(answer.len())..]
            ));
        }
    }
    assert!(wrong.is_empty(), "{} of {} answers are wrong:\n{}", wrong.len(), asked.len(), wrong.join("\n"));
    assert_eq!(confinement::Outside::take(&layout), before);
}

/// What an upload of `uploads_stay_inside_their_directory` that lands
/// answers, and what its place holds after it, its newlines escaped.
#[derive(Debug)]
struct Landed {
    reply: String,
    text: String,
}

#[test]
fn server_limits_heads_and_cancels_handlers_whose_client_left() {
    let program = r#"import std.console
import std.http
import std.time

fn main(): !http.HttpError {
    var app = http.App()
    app.get("/slow", (_) {
        defer {
            console.eprintln("cancelled")
        }
        console.eprintln("started")
        time.sleep(time.hours(1))
        http.Reply.text("late")
    })
    let limits = http.ServerLimits.Default with { maxHeadBytes: 8192, headTimeout: time.milliseconds(100) }
    let server = app.start(limits: limits)?
    console.eprintln(server.address())
    _ = console.readLine()
    server.stop()
}
"#;
    let dir = Path::new(env!("CARGO_TARGET_TMPDIR")).join("http_limits");
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir).unwrap();
    std::fs::write(dir.join("main.to"), program).unwrap();
    let mut child = common::command(env!("CARGO_BIN_EXE_tondo"))
        .args(["run", "main.to"])
        .current_dir(&dir)
        .env("TONDO_RT_CHECK_LEAKS", "1")
        .stdin(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .unwrap();
    // Standard error is not buffered: each line arrives when it is written.
    // The timeouts only turn what never comes into a failure instead of a
    // hang.
    let (lines, received) = std::sync::mpsc::channel();
    let stderr = child.stderr.take().unwrap();
    std::thread::spawn(move || {
        for line in BufReader::new(stderr).lines().map_while(Result::ok) {
            let _ = lines.send(line);
        }
    });
    let line = || received.recv_timeout(Duration::from_secs(180)).unwrap();
    let address = line();
    // Everything the server sends until it closes.
    let answer = |head: &[u8]| {
        let mut stream = TcpStream::connect(&address).unwrap();
        stream.set_read_timeout(Some(Duration::from_secs(180))).unwrap();
        stream.write_all(head).unwrap();
        let mut answer = Vec::new();
        stream.read_to_end(&mut answer).unwrap();
        String::from_utf8_lossy(&answer).into_owned()
    };
    // A head as long as the limit, unfinished: the server reads all of it,
    // so it closes after its answer without the reset that unread bytes
    // cause, which on macOS discards the answer before the client reads it.
    let mut large = b"GET /slow HTTP/1.1\r\nhost: here\r\nx-large: ".to_vec();
    large.resize(8192, b'a');
    let refused = answer(&large);
    assert!(refused.starts_with("HTTP/1.1 431 "), "{refused}");
    // A head that never ends: the server closes after `headTimeout`.
    assert_eq!(answer(b"GET /slow HTTP/1.1\r\nhost: here\r\n"), "");
    let gone = TcpStream::connect(&address).unwrap();
    (&gone).write_all(b"GET /slow HTTP/1.1\r\nhost: here\r\n\r\n").unwrap();
    assert_eq!(line(), "started");
    drop(gone);
    assert_eq!(line(), "cancelled");
    drop(child.stdin.take());
    let rest: Vec<String> = received.iter().collect();
    assert!(child.wait().unwrap().success(), "{}", rest.join("\n"));
}

#[test]
fn server_over_tls_and_http2() {
    use rcgen::{BasicConstraints, CertificateParams, CertifiedIssuer, IsCa, KeyPair};
    let mut authority = CertificateParams::new(Vec::<String>::new()).unwrap();
    authority.is_ca = IsCa::Ca(BasicConstraints::Unconstrained);
    let authority = CertifiedIssuer::self_signed(authority, KeyPair::generate().unwrap()).unwrap();
    let key = KeyPair::generate().unwrap();
    let names = vec!["localhost".to_string(), "127.0.0.1".to_string()];
    let certificate = CertificateParams::new(names).unwrap().signed_by(&key, &authority).unwrap();
    let program = r#"
import std.console
import std.http

fn main(): !http.HttpError {
    var app = http.App()
    app.get("/", (request) { http.Reply.text("secure {request.version()}") })
    app.get("/as/:status", request => http.Reply.text("x", status: request.intParam("status")?))
    let server = app.start(tls: http.Tls.files("server.pem", "server.key"))?
    let client = http.Client(trust: "authority.pem")
    let response = client.get(server.url())?
    console.println("{server.url().startsWith("https://")} {response.version()} {response.text()?}")
    console.println("{"{http.get(server.url())}".startsWith("err(cannot connect")}")
    console.println("{"{http.Client(trust: "missing.pem").get(server.url())}".startsWith("err(cannot connect: the trusted certificates `missing.pem`")}")
    server.stop()
    // A request of HTTP/2 is answered by a task of its own, which logs it too.
    app.accessLog()
    let logged = app.start(tls: http.Tls.files("server.pem", "server.key"))?
    console.println(client.get("{logged.url()}/?page=2")?.text()?)
    // An interim status is no response's: the client gets the `500` that
    // the log says, and the stream ends well.
    for status in [100, 101, 103, 199, 1000] {
        match client.get("{logged.url()}/as/{status}") {
            err(http.HttpError.Status(refused)) => console.println("{refused.status()} {refused.text()?}")
            other => console.println("{status}: {other.isOk()}")
        }
    }
    logged.stop()
}
"#;
    let files =
        [("authority.pem", authority.pem()), ("server.pem", certificate.pem()), ("server.key", key.serialize_pem())];
    let (stdout, stderr, success) = run("http-tls", program, &files);
    let refused = [100, 101, 103, 199, 1000].map(|n| format!("500 a response's status is from 200 to 999, not {n}\n"));
    let expected = format!("true HTTP/2.0 secure HTTP/2.0\ntrue\ntrue\nsecure HTTP/2.0\n{}", refused.concat());
    assert_eq!(stdout, expected, "{stderr}");
    assert!(success, "{stderr}");
    let logged: Vec<&str> = stderr.lines().filter(|line| access_logged(line)).collect();
    let mut logged: Vec<&str> = logged.iter().map(|line| line.rsplit_once(' ').unwrap().0).collect();
    logged.sort_unstable();
    let statuses = ["GET / 200", "GET /as/100 500", "GET /as/1000 500", "GET /as/101 500", "GET /as/103 500"];
    assert_eq!(logged, [&statuses[..], &["GET /as/199 500"]].concat(), "{stderr}");
}

/// A request that an HTTP/2 server did not begin goes again, once and on
/// another connection: one that was never sent, as its connection was going
/// away, with any body, and one the server refused, or left out of what its
/// GOAWAY takes, with a body of bytes, also on a new connection, unless its task
/// was cancelled or its time is over. One the server may have taken does not,
/// whether a server that stops answers it or closes first. The server, in the
/// program, counts the streams that each connection opens.
#[test]
fn a_request_no_http2_server_began_goes_again() {
    use rcgen::{CertificateParams, KeyPair};
    let key = KeyPair::generate().unwrap();
    let certificate = CertificateParams::new(vec!["localhost".to_string()]).unwrap().self_signed(&key).unwrap();
    let program = r#"
import std.console
import std.fs
import std.http
import std.io
import std.net
import std.sync
import std.time

/// What a server does with the second request of its first connection, whose
/// first it answers, and with those of the others.
enum Does {
    // Answers the first with a GOAWAY before it, and its body stays open.
    Leaves
    // Takes one stream at a time, so that the next requests wait in the
    // client, and goes away when told, the body of the first still open.
    LeavesLate
    // Resets it as refused.
    Refuses
    // Refuses the first of each other connection too.
    AlwaysRefuses
    // Refuses its first request of all, on a connection just opened.
    RefusesNew
    // Refuses every request.
    RefusesAll
    // Goes away with a GOAWAY that leaves it out.
    LeavesItOut
    // Takes it and stops as a server with grace does: a GOAWAY that takes
    // every stream, and once the client has read it, the one that says the
    // last; then the answer.
    Answers
    // The same, and closes with no answer.
    Closes
}

fn bytes(values: ...Int): Array[Byte] {
    values.map(value => Byte(UInt8.wrapping(value)))
}

/// A frame of less than 256 bytes on a stream of less than that number.
fn frame(kind: Int, flags: Int, stream: Int, payload: Array[Byte]): Array[Byte] {
    bytes(0, 0, payload.length(), kind, flags, 0, 0, 0, stream).concat(payload)
}

/// The next `count` bytes, or none at the end.
fn take(stream: net.Stream, count: Int): Array[Byte]? {
    var out: Array[Byte] = []
    for out.length() < count {
        out.extend((stream.read(count - out.length()) ?? none)?)
    }
    out
}

fn goaway(last: Int): Array[Byte] {
    frame(7, 0, 0, bytes(0, 0, 0, last, 0, 0, 0, 0))
}

/// The first GOAWAY of a server that stops, whose last stream is the highest
/// there is, and a PING: its answer says that the client read both.
fn stops(): Array[Byte] {
    frame(7, 0, 0, bytes(0x7f, 0xff, 0xff, 0xff, 0, 0, 0, 0)).concat(frame(6, 0, 0, bytes(1, 2, 3, 4, 5, 6, 7, 8)))
}

/// `:status: 200`, of the static table, and the end of the stream when `ends`.
fn answered(stream: Int, ends: Bool): Array[Byte] {
    frame(1, if ends { 5 } else { 4 }, stream, bytes(0x88))
}

/// Serves connection `number`, and gives each stream it opens to `seen`.
fn serve(
    client: net.Stream,
    number: Int,
    does: Does,
    seen: sync.Mutex[Array[String]],
    told: Receiver[Unit],
) {
    _ = take(client, 24)
    let one = match does {
        Does.LeavesLate if number == 1 => bytes(0, 3, 0, 0, 0, 1)
        _ => []
    }
    _ = client.writeBytes(frame(4, 0, 0, one))
    var last = 0
    for {
        let head = match take(client, 9) {
            some(head) => head
            none => return
        }
        let length = Int(head[0]) * 65536 + Int(head[1]) * 256 + Int(head[2])
        if take(client, length).isNone() {
            return
        }
        let (kind, flags, stream) = (Int(head[3]), Int(head[4]), Int(head[8]))
        if kind == 4 and flags == 0 {
            _ = client.writeBytes(frame(4, 1, 0, []))
        }
        if kind == 6 and flags == 1 {
            match does {
                Does.Answers => _ = client.writeBytes(goaway(last).concat(answered(last, true)))
                _ => {
                    _ = client.writeBytes(goaway(last))
                    _ = client.close()
                    return
                }
            }
        }
        if kind != 1 {
            continue
        }
        last = stream
        seen.update(
            (all) {
                all.push("{number}/{stream}")
            },
        )
        let refused = frame(3, 0, stream, bytes(0, 0, 0, 7))
        let reply = match (does, number, stream) {
            (Does.Leaves, 1, _) => goaway(1).concat(answered(1, false))
            (Does.LeavesLate, 1, _) => {
                _ = client.writeBytes(answered(1, false))
                _ = told.receive()
                goaway(1)
            }
            (Does.RefusesNew, 1, _) => refused
            (Does.RefusesAll, _, _) => refused
            (_, 1, 1) => answered(1, true)
            (Does.Refuses, 1, _) => refused
            (Does.AlwaysRefuses, _, _) => refused
            (Does.LeavesItOut, 1, _) => goaway(1)
            (Does.Answers, 1, _) => stops()
            (Does.Closes, 1, _) => stops()
            _ => answered(stream, true)
        }
        _ = client.writeBytes(reply)
    }
}

fn accept(
    listener: net.Listener,
    does: Does,
    seen: sync.Mutex[Array[String]],
    told: Receiver[Unit],
) {
    var number = 0
    for client in listener {
        number += 1
        let this = number
        spawn detached serve(client, this, does, seen, told)
    }
}

/// What `body` gets of a server that `does`, and the streams it saw.
fn tried(certificates: net.Certificates, does: Does, body: http.Body?): !(http.HttpError | net.NetError) {
    let listener = net.listen("localhost", 0, tls: net.Tls.from(certificates))?
    let empty: Array[String] = []
    let seen = sync.Mutex(empty)
    let (_, told) = channel[Unit](1)
    spawn detached accept(listener, does, seen, told)
    let client = http.Client(baseUrl: "https://localhost:{listener.address().port}", trust: "server.pem")
    let first = client.get("/")?
    let second = match body {
        some(sent) => client.post("/", body: sent)
        none => client.get("/")
    }
    let said = match second {
        ok(response) => "{response.status()}"
        err(_) => "failed"
    }
    listener.close()
    console.println("{does}: {first.version()} {first.status()}, {said}, {seen.get().join(" ")}")
}

/// The same for a client's first request, whose connection is new.
fn fresh(certificates: net.Certificates, does: Does, body: http.Body): !net.NetError {
    let listener = net.listen("localhost", 0, tls: net.Tls.from(certificates))?
    let empty: Array[String] = []
    let seen = sync.Mutex(empty)
    let (_, told) = channel[Unit](1)
    spawn detached accept(listener, does, seen, told)
    let client = http.Client(baseUrl: "https://localhost:{listener.address().port}", trust: "server.pem")
    let said = match client.post("/", body: body) {
        ok(response) => "{response.status()}"
        err(_) => "failed"
    }
    listener.close()
    console.println("{does}: {said}, {seen.get().join(" ")}")
}

/// Passes on what comes from one to the other, until its end.
fn pass(from: net.Stream, to: net.Stream) {
    for {
        match from.read(4096) {
            ok(some(data)) => _ = to.writeBytes(data)
            _ => break
        }
    }
    _ = to.closeWrite()
}

/// Between a client and the server at `port`: the client's second connection
/// waits, once `came` says that it is there, until `goes`, and `ended` says that
/// the client sends nothing more on it.
fn relays(
    front: net.Listener,
    port: Int,
    came: Sender[Unit],
    goes: Receiver[Unit],
    ended: Sender[Unit],
): !net.NetError {
    var number = 0
    for client in front {
        number += 1
        if number == 2 {
            came.send(())
            _ = goes.receive()
        }
        let server = net.connect("localhost", port)?
        spawn detached pass(server, client)
        if number == 2 {
            pass(client, server)
            ended.send(())
        } else {
            spawn detached pass(client, server)
        }
    }
}

fn answerOf(client: http.Client): String {
    match client.post("/", body: http.Body.text("body")) {
        ok(response) => "{response.status()}"
        err(error) => "{error}"
    }
}

/// A request refused on a new connection, whose task is cancelled, or whose
/// time ends, as the second connection opens: the server sees one stream.
fn between(certificates: net.Certificates, cancels: Bool): !net.NetError {
    let listener = net.listen("localhost", 0, tls: net.Tls.from(certificates))?
    let empty: Array[String] = []
    let seen = sync.Mutex(empty)
    let (_, told) = channel[Unit](1)
    spawn detached accept(listener, Does.RefusesNew, seen, told)
    let front = net.listen("localhost", 0)?
    let (came, comes) = channel[Unit](1)
    let (go, goes) = channel[Unit](1)
    let (ended, ends) = channel[Unit](1)
    _ = spawn detached relays(front, listener.address().port, came, goes, ended)
    let url = "https://localhost:{front.address().port}"
    // Time is what is under test: the two tries have these seconds together.
    let limit: time.Duration? = if cancels { none } else { time.seconds(3) }
    let asked = spawn answerOf(http.Client(baseUrl: url, trust: "server.pem", timeout: limit))
    _ = comes.receive()
    if cancels {
        asked.cancel()
    } else {
        console.println("timed out: {asked.wait().contains("timed out")}")
    }
    go.send(())
    _ = ends.receive()
    console.println("nothing more was sent: {seen.get().join(" ")}")
}

fn post(client: http.Client, streams: Bool, asks: Sender[Unit]): http.Response ! http.HttpError {
    let body = if streams { http.Body.stream(io.reader("body")) } else { http.Body.text("body") }
    _ = asks.send(())
    client.post("/", body: body)?
}

/// Sends 32 requests at once, whose connection goes away as they wait in the
/// client: whether they are answered, and on how many connections. All but
/// one, the next to have a stream, which hyper drops without saying whether
/// it was sent.
fn together(certificates: net.Certificates, streams: Bool): !(http.HttpError | net.NetError) {
    let listener = net.listen("localhost", 0, tls: net.Tls.from(certificates))?
    let empty: Array[String] = []
    let seen = sync.Mutex(empty)
    let (tell, told) = channel[Unit](1)
    spawn detached accept(listener, Does.LeavesLate, seen, told)
    let client = http.Client(baseUrl: "https://localhost:{listener.address().port}", trust: "server.pem")
    let first = client.get("/")?
    let (asks, asking) = channel[Unit](32)
    let asked = for _ in 0..32 { spawn post(client, streams, asks.copy()) }
    for _ in 0..32 {
        _ = asking.receive()
    }
    _ = tell.send(())
    var good = 0
    for one in asked {
        good += if one.wait().isOk() { 1 } else { 0 }
    }
    listener.close()
    let connections = seen.get().map(stream => stream.split("/")[0]).toSet().length()
    console.println("together: {first.status()}, {good >= 31}, {connections} connections")
}

fn main(): !(http.HttpError | net.NetError | fs.FsError) {
    let certificates = net.Certificates(protocols: ["h2"])
    let (certificate, key) = (fs.readText("server.pem")?, fs.readText("server.key")?)
    certificates.set(certificate, key)?
    certificates.setForProtocol("h2", "localhost", certificate, key)?
    let text = http.Body.text("body")
    for does in [Does.Leaves, Does.Refuses, Does.LeavesItOut, Does.Answers, Does.Closes] {
        tried(certificates, does, none)?
        tried(certificates, does, text)?
        tried(certificates, does, http.Body.stream(io.reader("body")))?
    }
    tried(certificates, Does.AlwaysRefuses, text)?
    fresh(certificates, Does.RefusesNew, text)?
    fresh(certificates, Does.RefusesNew, http.Body.stream(io.reader("body")))?
    fresh(certificates, Does.RefusesAll, text)?
    between(certificates, true)?
    between(certificates, false)?
    together(certificates, false)?
    together(certificates, true)?
}
"#;
    let files = [("server.pem", certificate.pem()), ("server.key", key.serialize_pem())];
    let (stdout, stderr, success) = run("http-goes-again", program, &files);
    let expected = [
        "Leaves: HTTP/2.0 200, 200, 1/1 2/1",
        "Leaves: HTTP/2.0 200, 200, 1/1 2/1",
        "Leaves: HTTP/2.0 200, 200, 1/1 2/1",
        "Refuses: HTTP/2.0 200, 200, 1/1 1/3 2/1",
        "Refuses: HTTP/2.0 200, 200, 1/1 1/3 2/1",
        "Refuses: HTTP/2.0 200, failed, 1/1 1/3",
        "LeavesItOut: HTTP/2.0 200, 200, 1/1 1/3 2/1",
        "LeavesItOut: HTTP/2.0 200, 200, 1/1 1/3 2/1",
        "LeavesItOut: HTTP/2.0 200, failed, 1/1 1/3",
        "Answers: HTTP/2.0 200, 200, 1/1 1/3",
        "Answers: HTTP/2.0 200, 200, 1/1 1/3",
        "Answers: HTTP/2.0 200, 200, 1/1 1/3",
        "Closes: HTTP/2.0 200, failed, 1/1 1/3",
        "Closes: HTTP/2.0 200, failed, 1/1 1/3",
        "Closes: HTTP/2.0 200, failed, 1/1 1/3",
        "AlwaysRefuses: HTTP/2.0 200, failed, 1/1 1/3 2/1",
        "RefusesNew: 200, 1/1 2/1",
        "RefusesNew: failed, 1/1",
        "RefusesAll: failed, 1/1 2/1",
        "nothing more was sent: 1/1",
        "timed out: true",
        "nothing more was sent: 1/1",
        "together: 200, true, 2 connections",
        "together: 200, true, 2 connections",
    ];
    assert_eq!(stdout.lines().collect::<Vec<_>>(), expected, "{stderr}");
    assert!(success, "{stderr}");
}

/// Whether a line is one of `App.accessLog`: a method, a path, a status or
/// `-`, and a time.
fn access_logged(line: &str) -> bool {
    let fields: Vec<&str> = line.split(' ').collect();
    let status = |field: &str| field == "-" || (field.len() == 3 && field.bytes().all(|b| b.is_ascii_digit()));
    let time = |field: &str| field.starts_with(|c: char| c.is_ascii_digit()) && field.ends_with('s');
    matches!(fields[..], [method, path, code, took]
        if method.bytes().all(|b| b.is_ascii_uppercase()) && path.starts_with('/') && status(code) && time(took))
}

/// A program that runs, and the lines of its standard error, which is not
/// buffered, as they come.
fn started(name: &str, program: &str) -> (std::process::Child, std::sync::mpsc::Receiver<String>) {
    started_in(&emptied(name), program)
}

/// The directory `name` of the tests' own, with nothing in it.
fn emptied(name: &str) -> std::path::PathBuf {
    let dir = Path::new(env!("CARGO_TARGET_TMPDIR")).join(name);
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir).unwrap();
    dir
}

/// `started`, in a directory that holds the files it reads.
fn started_in(dir: &Path, program: &str) -> (std::process::Child, std::sync::mpsc::Receiver<String>) {
    std::fs::write(dir.join("main.to"), program).unwrap();
    let mut child = common::command(env!("CARGO_BIN_EXE_tondo"))
        .args(["run", "main.to"])
        .current_dir(dir)
        .env("TONDO_RT_CHECK_LEAKS", "1")
        .stdin(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .unwrap();
    // Whoever waits for a line gives up after a build's margin, so that
    // what never comes is a failure and not a hang.
    let (lines, received) = std::sync::mpsc::channel();
    let stderr = child.stderr.take().unwrap();
    std::thread::spawn(move || {
        for line in BufReader::new(stderr).lines().map_while(Result::ok) {
            let _ = lines.send(line);
        }
    });
    (child, received)
}

/// Whether the app answered a request with a `404`, sent as its bytes over
/// HTTP/1.1 or HTTP/2, and not the library of the protocol with a refusal.
fn answered_404(address: &str, method: &[u8], path: &[u8], http2: bool) -> bool {
    let mut stream = TcpStream::connect(address).unwrap();
    stream.set_read_timeout(Some(Duration::from_secs(180))).unwrap();
    if !http2 {
        stream
            .write_all(&[method, b" ", path, b" HTTP/1.1\r\nhost: here\r\nconnection: close\r\n\r\n"].concat())
            .unwrap();
        let mut answer = Vec::new();
        // One it refuses may end in a reset.
        let _ = stream.read_to_end(&mut answer);
        return answer.starts_with(b"HTTP/1.1 404 ");
    }
    // The client's preface, its empty SETTINGS and the request's HEADERS,
    // whose fields are literals without Huffman (RFC 7541, 6.2.2).
    let mut fields = Vec::new();
    for (name, value) in [(&b":method"[..], method), (b":scheme", b"http"), (b":authority", b"here"), (b":path", path)]
    {
        fields.extend([&[0, name.len() as u8], name, &[value.len() as u8], value].concat());
    }
    let headers = [&[0, 0, fields.len() as u8, 1, 5, 0, 0, 0, 1], &fields[..]].concat();
    stream.write_all(&[b"PRI * HTTP/2.0\r\n\r\nSM\r\n\r\n\0\0\0\x04\0\0\0\0\0", &headers[..]].concat()).unwrap();
    loop {
        let mut head = [0; 9];
        if stream.read_exact(&mut head).is_err() {
            return false;
        }
        let mut payload = vec![0; u32::from_be_bytes([0, head[0], head[1], head[2]]) as usize];
        if stream.read_exact(&mut payload).is_err() {
            return false;
        }
        match head[3] {
            // HEADERS, which start with `:status: 404` of the static table.
            1 => return payload[0] == 0x80 | 13,
            // RST_STREAM and GOAWAY.
            3 | 7 => return false,
            _ => {}
        }
    }
}

/// A line of `App.accessLog` is one line whatever a client sends: a byte of
/// the path that is not ASCII is written as `%XX`, and no control character
/// gets as far as the app, in the path or in the method, over HTTP/1.1 or
/// HTTP/2. Each byte is tried in both, and the characters whose UTF-8 a
/// terminal or a viewer may take for a control or for the end of a line.
#[test]
fn no_byte_a_client_sends_reaches_the_access_log_raw() {
    let program = r#"import std.console
import std.http

fn main(): !http.HttpError {
    var app = http.App()
    app.accessLog()
    let server = app.start()?
    console.eprintln(server.address())
    _ = console.readLine()
    server.stop()
}
"#;
    let (mut child, received) = started("http_access_log_bytes", program);
    let address = received.recv_timeout(Duration::from_secs(180)).unwrap();
    let c1 = (0x80..=0xbf).map(|byte| vec![0xc2, byte]);
    let marks = ["\u{e9}", "\u{2028}", "\u{202e}", "\u{1f600}"].map(|text| text.as_bytes().to_vec());
    let pieces: Vec<Vec<u8>> = (0..=255).map(|byte| vec![byte]).chain(c1).chain(marks).collect();
    let visible = |bytes: &[u8]| -> String {
        let one = |b: &u8| if (0x21..=0x7e).contains(b) { (*b as char).to_string() } else { format!("%{b:02X}") };
        bytes.iter().map(one).collect()
    };
    let mut expected = Vec::new();
    for http2 in [false, true] {
        for piece in &pieces {
            let path = [b"/a", &piece[..], b"z"].concat();
            if answered_404(&address, b"GET", &path, http2) {
                // The query is left out, and a fragment never counts.
                let end = path.iter().position(|b| matches!(b, b'?' | b'#')).unwrap_or(path.len());
                expected.push(format!("GET {} 404", visible(&path[..end])));
            }
            let method = [b"G", &piece[..], b"T"].concat();
            if answered_404(&address, &method, b"/method", http2) {
                assert!(method.iter().all(u8::is_ascii_graphic), "{method:?} got through");
                expected.push(format!("{} /method 404", visible(&method)));
            }
        }
        // What a client may send is answered: the letters, and UTF-8.
        for sent in
            ["GET /aez 404", "GET /a%C3%A9z 404", "GET /a%C2%9Bz 404", "GET /a%E2%80%A8z 404", "GET /method 404"]
        {
            assert!(expected.iter().any(|line| line == sent), "{sent} was refused");
        }
    }
    drop(child.stdin.take());
    let mut logged: Vec<String> =
        received.iter().map(|line| line.rsplit_once(' ').map_or(line.clone(), |(head, _)| head.to_string())).collect();
    assert!(child.wait().unwrap().success(), "{}", logged.join("\n"));
    logged.sort_unstable();
    expected.sort_unstable();
    let missing: Vec<&String> = expected.iter().filter(|line| !logged.contains(line)).take(5).collect();
    let others: Vec<&String> = logged.iter().filter(|line| !expected.contains(line)).take(5).collect();
    assert!(logged == expected, "not in the log: {missing:?}; not expected there: {others:?}");
}

/// `App.accessLog()` writes to standard error, and a request whose client
/// left before its response has its line, with `-` for the status, once
/// its handler is cancelled.
#[test]
fn access_log_on_standard_error_with_a_client_gone() {
    let program = r#"import std.console
import std.http
import std.time

fn main(): !http.HttpError {
    var app = http.App()
    app.get("/hello", _ => http.Reply.text("hello"))
    app.get("/slow", (_) {
        defer {
            console.eprintln("cancelled")
        }
        console.eprintln("started")
        time.sleep(time.hours(1))
        http.Reply.text("late")
    })
    app.accessLog()
    let server = app.start()?
    console.eprintln(server.address())
    _ = console.readLine()
    server.stop()
}
"#;
    let (mut child, received) = started("http_access_log", program);
    let line = || received.recv_timeout(Duration::from_secs(180)).unwrap();
    let address = line();
    let mut kept = TcpStream::connect(&address).unwrap();
    kept.write_all(b"GET /hello?name=ada HTTP/1.1\r\nhost: here\r\nconnection: close\r\n\r\n").unwrap();
    let mut answer = String::new();
    kept.read_to_string(&mut answer).unwrap();
    assert!(answer.starts_with("HTTP/1.1 200 "), "{answer}");
    let hello = line();
    assert!(access_logged(&hello) && hello.starts_with("GET /hello 200 "), "{hello}");
    let gone = TcpStream::connect(&address).unwrap();
    (&gone).write_all(b"GET /slow HTTP/1.1\r\nhost: here\r\n\r\n").unwrap();
    assert_eq!(line(), "started");
    drop(gone);
    assert_eq!(line(), "cancelled");
    let slow = line();
    assert!(access_logged(&slow) && slow.starts_with("GET /slow - "), "{slow}");
    drop(child.stdin.take());
    let rest: Vec<String> = received.iter().collect();
    assert!(child.wait().unwrap().success(), "{}", rest.join("\n"));
}

/// A server without `App.accessLog` answers its requests with the code it
/// had before the log, none of which the log's runs: counted by coverage,
/// the standard library's lines too, `answer` runs for each request and
/// the functions of the log are there and never run.
#[test]
fn a_server_without_access_log_runs_none_of_its_code() {
    let dir = Path::new(env!("CARGO_TARGET_TMPDIR")).join("http_access_log_off");
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(dir.join("src")).unwrap();
    std::fs::write(dir.join("tondo.toml"), "[package]\nname = \"app\"\n").unwrap();
    std::fs::write(dir.join("src/main.to"), "fn main() {}\n").unwrap();
    let tests = r#"import std.http

test served {
    var app = http.App()
    app.get("/hello", _ => http.Reply.text("hello"))
    let server = app.start()?
    for _ in 0..3 {
        assert(http.get("{server.url()}/hello")?.text()? == "hello")
    }
    server.stop()
}
"#;
    std::fs::write(dir.join("src/main_test.to"), tests).unwrap();
    let report = format!("coverage={}", dir.join("coverage.json").display());
    let output = common::command(env!("CARGO_BIN_EXE_tondo"))
        .args(["test", "--coverage", "--report", &report])
        .current_dir(&dir)
        .env("TONDO_COVERAGE_STD", "1")
        .output()
        .unwrap();
    assert!(output.status.success(), "{}", String::from_utf8_lossy(&output.stderr));
    let text = std::fs::read_to_string(dir.join("coverage.json")).unwrap();
    let covered: serde_json::Value = serde_json::from_str(&text).unwrap();
    let file = covered["files"]
        .as_array()
        .unwrap()
        .iter()
        .find(|file| file["file"].as_str().is_some_and(|name| name.ends_with("http/server.to")));
    let functions = &file.expect("the coverage of std/http/server.to")["functions"];
    let runs = |name: &str| {
        let function = functions.as_array().unwrap().iter().find(|f| f["name"] == name);
        function.unwrap_or_else(|| panic!("no function {name} in {functions}"))["count"].as_u64().unwrap()
    };
    assert_eq!(runs("http.answer"), 3, "{functions}");
    for logged in ["http.serveLogged", "http.converseLogged", "http.answerLogged", "defer in http.answerLogged"] {
        assert_eq!(runs(logged), 0, "{logged}: {functions}");
    }
}

/// `serveLogged` and `converseLogged` are `serve` and `converse` with the
/// log passed on, copies so that a server without one runs its own code: a
/// change to one is made to the other.
#[test]
fn the_servers_loops_and_their_logged_copies_are_alike() {
    let server = include_str!("../std/http/server.to");
    let function = |name: &str| {
        let from = server.find(&format!("\nfn {name}(")).unwrap_or_else(|| panic!("no function {name}"));
        let text = &server[from..];
        let whole = &text[..text.find("\n}\n").unwrap()];
        whole.split_whitespace().collect::<String>()
    };
    for name in ["serve", "converse"] {
        let logged = function(&format!("{name}Logged"));
        assert!(logged.contains("log:__io.Writer"), "{logged}");
        let same = logged.replace("log:__io.Writer", "").replace("Logged", "").replace(",log)", ")");
        assert_eq!(same.replace(",,", ",").replace(",)", ")"), function(name), "`{name}` and `{name}Logged` differ");
    }
}

/// A proxy that answers a request for a whole URL itself, with what it was
/// asked, and opens a tunnel for `CONNECT`; what it was asked to connect to
/// goes in `asked`.
fn proxy(asked: std::sync::Arc<std::sync::Mutex<Vec<String>>>) -> String {
    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    let address = listener.local_addr().unwrap();
    std::thread::spawn(move || {
        for stream in listener.incoming().flatten() {
            let asked = asked.clone();
            std::thread::spawn(move || {
                let mut reader = BufReader::new(stream.try_clone().unwrap());
                let Some(request) = read_request(&mut reader) else { return };
                let mut stream = stream;
                asked.lock().unwrap().push(format!("{} {}", request.method, request.target));
                if request.method != "CONNECT" {
                    let body = format!("proxied {}", request.target);
                    return respond(&mut stream, "200 OK", &[], body.as_bytes());
                }
                let Ok(target) = TcpStream::connect(&request.target) else { return };
                stream.write_all(b"HTTP/1.1 200 Connection Established\r\n\r\n").unwrap();
                let (mut up, mut down) = (target.try_clone().unwrap(), stream.try_clone().unwrap());
                std::thread::spawn(move || std::io::copy(&mut reader, &mut up));
                let _ = std::io::copy(&mut &target, &mut down);
            });
        }
    });
    format!("http://{address}")
}

/// The proxies of the environment: a URL of HTTP through `HTTP_PROXY`, one
/// of HTTPS through a tunnel of `HTTPS_PROXY`, and a host of `NO_PROXY`
/// straight.
#[test]
fn client_through_proxies() {
    use rcgen::{BasicConstraints, CertificateParams, CertifiedIssuer, IsCa, KeyPair};
    let mut authority = CertificateParams::new(Vec::<String>::new()).unwrap();
    authority.is_ca = IsCa::Ca(BasicConstraints::Unconstrained);
    let authority = CertifiedIssuer::self_signed(authority, KeyPair::generate().unwrap()).unwrap();
    let key = KeyPair::generate().unwrap();
    let certificate =
        CertificateParams::new(vec!["localhost".to_string()]).unwrap().signed_by(&key, &authority).unwrap();
    let asked = std::sync::Arc::new(std::sync::Mutex::new(Vec::new()));
    let through = proxy(asked.clone());
    let base = server();
    let program = r#"
import std.console
import std.env
import std.http

fn main(): !http.HttpError {
    var app = http.App()
    app.get("/", (request) { http.Reply.text("secure") })
    let server = app.start(tls: http.Tls.files("server.pem", "server.key"))?
    let secure = server.url().replace("127.0.0.1", "localhost")
    console.println(http.Client(trust: "authority.pem").get(secure)?.text()?)
    console.println(http.get("http://example.invalid/through?a=1")?.text()?)
    console.println(http.get("{env.get("BASE") ?? ""}/hello")?.text()?)
    console.println(server.url().replace("https://127.0.0.1", "localhost"))
    server.stop()
}
"#;
    let dir = Path::new(env!("CARGO_TARGET_TMPDIR")).join("http-proxies");
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir).unwrap();
    let files =
        [("authority.pem", authority.pem()), ("server.pem", certificate.pem()), ("server.key", key.serialize_pem())];
    for (name, text) in files {
        std::fs::write(dir.join(name), text).unwrap();
    }
    std::fs::write(dir.join("main.to"), program).unwrap();
    let output = common::command(env!("CARGO_BIN_EXE_tondo"))
        .args(["run", "main.to"])
        .current_dir(&dir)
        .env("BASE", &base)
        .env("HTTP_PROXY", &through)
        .env("HTTPS_PROXY", &through)
        .env("NO_PROXY", "127.0.0.1")
        .env("TONDO_RT_CHECK_LEAKS", "1")
        .output()
        .unwrap();
    let (stdout, stderr) = (String::from_utf8_lossy(&output.stdout), String::from_utf8_lossy(&output.stderr));
    let lines: Vec<&str> = stdout.lines().collect();
    assert_eq!(lines[..3], ["secure", "proxied http://example.invalid/through?a=1", "hello GET "], "{stderr}");
    assert!(output.status.success(), "{stderr}");
    // The tunnel, then the whole URL: the host of `NO_PROXY` went straight.
    let asked = asked.lock().unwrap().clone();
    assert_eq!(asked, [format!("CONNECT {}", lines[3]), "GET http://example.invalid/through?a=1".to_string()]);
}

#[test]
fn mutual_tls() {
    use rcgen::{BasicConstraints, CertificateParams, CertifiedIssuer, DistinguishedName, DnType, IsCa, KeyPair};
    let mut authority = CertificateParams::new(Vec::<String>::new()).unwrap();
    authority.is_ca = IsCa::Ca(BasicConstraints::Unconstrained);
    let authority = CertifiedIssuer::self_signed(authority, KeyPair::generate().unwrap()).unwrap();
    let key = KeyPair::generate().unwrap();
    let names = vec!["localhost".to_string(), "127.0.0.1".to_string()];
    let certificate = CertificateParams::new(names).unwrap().signed_by(&key, &authority).unwrap();
    let client_key = KeyPair::generate().unwrap();
    let mut client = CertificateParams::new(Vec::<String>::new()).unwrap();
    client.distinguished_name = DistinguishedName::new();
    client.distinguished_name.push(DnType::CommonName, "ada");
    let client = client.signed_by(&client_key, &authority).unwrap();
    let program = r#"
import std.console
import std.fs
import std.http

fn main(): !(http.HttpError | fs.FsError) {
    var app = http.App()
    app.get("/", (request) {
        match request.clientCertificate() {
            some(certificate) => http.Reply.text("hello {certificate.subject}")
            none => http.Reply.text("nobody")
        }
    })
    let authority = fs.readText("authority.pem")?
    let tls = http.Tls.pem(
        fs.readText("server.pem")?,
        fs.readText("server.key")?,
        clients: authority,
        minimumVersion: http.TlsVersion.Tls13,
    )
    let server = app.start(tls: tls)?
    let identity = http.Tls.files("client.pem", "client.key")
    let client = http.Client(trust: authority, identity: identity)
    console.println(client.get(server.url())?.text()?)
    // Without a certificate, the handshake fails.
    console.println("{http.Client(trust: authority).get(server.url()).isErr()}")
    server.stop()
}
"#;
    let files = [
        ("authority.pem", authority.pem()),
        ("server.pem", certificate.pem()),
        ("server.key", key.serialize_pem()),
        ("client.pem", client.pem()),
        ("client.key", client_key.serialize_pem()),
    ];
    let (stdout, stderr, success) = run("http-mtls", program, &files);
    assert_eq!(stdout, "hello CN=ada\ntrue\n", "{stderr}");
    assert!(success, "{stderr}");
}

/// A typed handler reads a `Bool` or a `Float` from the query, as an
/// `Int`: `true` or `false`, and a number, or a `400` that says why.
#[test]
fn typed_handlers_read_bools_and_floats() {
    let program = r##"import std.console
import std.http

fn main(): !http.HttpError {
    var app = http.App()
    app.get("/tasks", (done: Bool?, above: Float, all: Bool, ratio: Float?) { "{done} {above} {all} {ratio}" })
    app.openApi(title: "Tasks", version: "1.0")
    let server = app.start()?
    let client = http.Client(baseUrl: server.url())
    console.println(client.get("/tasks", query: ["done": "true", "above": "1.5", "all": "false"])?.text()?)
    console.println(client.get("/tasks", query: ["above": "2", "all": "true", "ratio": "0.25"])?.text()?)
    for query in [["done": "yes", "above": "1", "all": "true"], ["all": "true"], ["above": "x", "all": "true"]] {
        match client.get("/tasks", query: query) {
            ok(reply) => console.println("{reply.status()}")
            err(http.HttpError.Status(reply)) => console.println("{reply.status()} {reply.text()?}")
            err(error) => console.println("{error}")
        }
    }
    let api = client.get("/openapi.json")?.text()?
    console.println("{api.contains("\"name\":\"done\",\"in\":\"query\",\"required\":false,\"schema\":{{\"type\":\"boolean\"}}")}")
    console.println("{api.contains("\"name\":\"above\",\"in\":\"query\",\"required\":true,\"schema\":{{\"type\":\"number\"}}")}")
    server.stop()
}
"##;
    let (stdout, stderr, success) = run("http-typed-scalars", program, &[]);
    let lines: Vec<&str> = stdout.lines().collect();
    assert_eq!(lines[..2], ["some(true) 1.5 false none", "none 2.0 true some(0.25)"], "{stdout}{stderr}");
    assert!(
        lines[2].starts_with("400 ") && lines[2].contains("`done` must be `true` or `false`, not `yes`"),
        "{stdout}"
    );
    assert!(lines[3].starts_with("400 ") && lines[3].contains("`above` is missing"), "{stdout}");
    assert!(lines[4].starts_with("400 ") && lines[4].contains("`above` must be a number, not `x`"), "{stdout}");
    assert_eq!(lines[5..], ["true", "true"], "{stdout}");
    assert!(success, "{stderr}");
}

#[test]
fn typed_handlers_and_openapi() {
    let program = r##"import std.console
import std.http

pub type NewUser = { name: String, email: String? }
pub type User = { id: Int, name: String, email: String?, role: Role }
pub enum Role {
    Admin
    Member
}

pub enum StoreError {
    Down
}

impl Display for StoreError {
    fn display(self): String {
        "the store is down"
    }
}

fn find(id: Int): User? {
    if id == 7 { none } else { some(User { id, name: "ada", email: none, role: Role.Admin }) }
}

fn listUsers(page: Int?, search: String): Array[User] {
    [User { id: page ?? 1, name: search, email: none, role: Role.Member }]
}

fn main(): !http.HttpError {
    var app = http.App()
    app.get("/users/:id", (id: Int) { find(id) })
    app.get("/users", listUsers)
    app.post("/users", (input: NewUser, request: http.Request) {
        User { id: 2, name: input.name, email: input.email, role: Role.Member }
    })
    app.delete("/users/:id", (id: Int) {
        console.println("deleting {id}")
    })
    app.get("/hello/:name", (name: String) { "hello {name}" })
    app.get("/store", (): String ! StoreError {
        fail StoreError.Down
    })
    app.get("/raw", (request) { http.Reply.text("raw {request.path()}") })
    app.openApi(title: "Users", version: "2.0")
    let server = app.start()?
    let client = http.Client(baseUrl: server.url())
    console.println(server.url())
    console.println(client.get("/users/3")?.text()?)
    console.println("{client.get("/users/7")}")
    console.println("{client.get("/users/x")}")
    console.println(client.get("/users", query: ["page": "4", "search": "bo"])?.text()?)
    console.println("{client.get("/users")}")
    console.println(client.post("/users", body: http.Body.json(NewUser { name: "cy", email: some("cy@x") }))?.text()?)
    console.println("{client.delete("/users/9")?.status()}")
    console.println(client.get("/hello/world")?.text()?)
    console.println("{client.get("/store")}")
    console.println(client.get("/raw")?.text()?)
    console.println(client.get("/openapi.json")?.text()?)
    server.stop()
}
"##;
    let (stdout, stderr, success) = run("http-typed", program, &[]);
    let base = stdout.lines().next().unwrap_or_default().to_string();
    let expected = r##"BASE
{"id":3,"name":"ada","email":null,"role":"Admin"}
err(GET BASE/users/7 answered 404 Not Found)
err(GET BASE/users/x answered 400 Bad Request)
[{"id":4,"name":"bo","email":null,"role":"Member"}]
err(GET BASE/users answered 400 Bad Request)
{"id":2,"name":"cy","email":"cy@x","role":"Member"}
deleting 9
204
hello world
err(GET BASE/store answered 500 Internal Server Error)
raw /raw
{"openapi":"3.1.0","info":{"title":"Users","version":"2.0"},"paths":{"/users/{id}":{"get":{"parameters":[{"name":"id","in":"path","required":true,"schema":{"type":"integer"}}],"responses":{"400":{"description":"Bad Request","content":{"application/problem+json":{"schema":{}}}},"200":{"description":"OK","content":{"application/json":{"schema":{"$ref":"#/components/schemas/User"}}}},"404":{"description":"Not Found","content":{"application/problem+json":{"schema":{}}}}}},"delete":{"parameters":[{"name":"id","in":"path","required":true,"schema":{"type":"integer"}}],"responses":{"400":{"description":"Bad Request","content":{"application/problem+json":{"schema":{}}}},"204":{"description":"No Content"}}}},"/users":{"get":{"parameters":[{"name":"page","in":"query","required":false,"schema":{"type":"integer"}},{"name":"search","in":"query","required":true,"schema":{"type":"string"}}],"responses":{"400":{"description":"Bad Request","content":{"application/problem+json":{"schema":{}}}},"200":{"description":"OK","content":{"application/json":{"schema":{"type":"array","items":{"$ref":"#/components/schemas/User"}}}}}}},"post":{"requestBody":{"required":true,"content":{"application/json":{"schema":{"$ref":"#/components/schemas/NewUser"}}}},"responses":{"400":{"description":"Bad Request","content":{"application/problem+json":{"schema":{}}}},"200":{"description":"OK","content":{"application/json":{"schema":{"$ref":"#/components/schemas/User"}}}}}}},"/hello/{name}":{"get":{"parameters":[{"name":"name","in":"path","required":true,"schema":{"type":"string"}}],"responses":{"200":{"description":"OK","content":{"text/plain":{"schema":{"type":"string"}}}}}}},"/store":{"get":{"responses":{"default":{"description":"A problem (RFC 9457)","content":{"application/problem+json":{"schema":{}}}},"200":{"description":"OK","content":{"text/plain":{"schema":{"type":"string"}}}}}}},"/raw":{"get":{"responses":{"default":{"description":"The reply"}}}}},"components":{"schemas":{"Role":{"type":"string","enum":["Admin","Member"]},"User":{"type":"object","properties":{"id":{"type":"integer"},"name":{"type":"string"},"email":{"anyOf":[{"type":"string"},{"type":"null"}]},"role":{"$ref":"#/components/schemas/Role"}},"required":["id","name","role"]},"NewUser":{"type":"object","properties":{"name":{"type":"string"},"email":{"anyOf":[{"type":"string"},{"type":"null"}]}},"required":["name"]}}}}
"##.replace("BASE", &base);
    assert_eq!(stdout, expected, "{stderr}");
    assert!(success, "{stderr}");
}

#[cfg(target_os = "linux")]
const ALLOCATIONS: &str = r#"import std.console
import std.diagnostics
import std.http
import std.time

fn allocations(): Int {
    var count = 0
    for metric in diagnostics.metrics() {
        if metric.name == "memory.allocations" {
            count = metric.value
        }
    }
    count
}

/// What 200 exchanges allocate, without what reading the count allocates.
fn window(exchange: fn(): Int ! http.HttpError): Int ! http.HttpError {
    let idle = allocations()
    let before = allocations()
    for _ in 0..200 {
        _ = exchange()?
    }
    allocations() - before - (before - idle)
}

/// The least of three windows of 200 exchanges, after 50 that warm the
/// connection up: timing only adds allocations.
fn each(exchange: fn(): Int ! http.HttpError): Int ! http.HttpError {
    for _ in 0..50 {
        _ = exchange()?
    }
    var least = window(exchange)?
    for _ in 0..2 {
        let next = window(exchange)?
        if next < least {
            least = next
        }
    }
    least
}

/// A handler that waits 2 ms, which the request's timeline keeps as a step.
fn later(): String {
    time.sleep(time.milliseconds(2))
    "later"
}

fn main(): !http.HttpError {
    var app = http.App()
    app.get("/hello", () => "hello")
    app.post("/size", request => http.Reply.text("{request.bytes()?.length()}"))
    app.get(
        "/headed",
        _ => http.Reply.text("hello").header("X-Kind", "greeting").header("Cache-Control", "no-store"),
    )
    app.get("/later", later)
    let server = app.start()?
    let client = http.Client(baseUrl: server.url())
    let bytes = "x".repeat(64).bytes()
    let got = each(() => client.get("/hello")?.text()?.length())?
    let posted = each(() => client.post("/size", body: http.Body.bytes(bytes))?.text()?.length())?
    let headed = each(() => client.get("/headed")?.text()?.length())?
    let waited = each(() => client.get("/later")?.text()?.length())?
    console.println("a GET read whole: {got}")
    console.println("a POST of bytes: {posted}")
    console.println("a reply with headers: {headed}")
    console.println("a reply after a wait: {waited}")
    server.stop()
}
"#;

/// How far the total of 200 requests of a shape may be from 200 times its
/// count.
const ALLOCATIONS_BOUND: i64 = 50;

/// What the test of a request's allocations says of a shape: its total for
/// the 200, how far from 200 times its count, and whether that is within
/// the bound.
fn allocations_told(shape: &str, count: i64, total: i64) -> String {
    let off = total - 200 * count;
    let (by, way) = if off < 0 { (-off, "under") } else { (off, "over") };
    let bound = if off.abs() < ALLOCATIONS_BOUND { "within" } else { "past" };
    format!("{shape}: {total} in 200, {by} {way} 200 × {count}, {bound} the bound of {ALLOCATIONS_BOUND}")
}

/// A shape's line says how far its total is and from what, as one that
/// said only the count a request rounds to failed with "47 expected, 47
/// found".
#[test]
fn a_shape_of_request_says_how_far_its_allocations_are() {
    assert_eq!(
        allocations_told("a POST of bytes", 47, 9457),
        "a POST of bytes: 9457 in 200, 57 over 200 × 47, past the bound of 50"
    );
    assert_eq!(
        allocations_told("a GET read whole", 33, 6597),
        "a GET read whole: 6597 in 200, 3 under 200 × 33, within the bound of 50"
    );
}

/// What a request and its answer allocate, the client and the server both
/// in one program of a release build, a request at a time on one
/// connection, on one worker: 200 of them allocate 200 times as many. Each
/// shape counts three windows of 200 and keeps the least, and a total 50 or
/// more away from 200 times its count fails, so that an allocation every
/// few requests shows too, in every window. Up to 7da5355c a POST went past
/// 200 × 47 by up to 59 here and by 69 in the least of CI's three windows:
/// the server's wait for the next request made a new `Wait` whenever the
/// runtime's thread that ended the read of the body still held the last
/// one, as it often did on a few cores. A POST went past it again, by 51
/// on a loaded runner of CI: the program reads its metrics, so it is
/// watched and keeps each request's timeline, and a wait of a millisecond
/// or more, as the wait for the body became on a busy machine, was a step
/// that collected its stack in three allocations; the step now keeps the
/// stack in place. Each count holds what the commits of PR #51's HTTP part
/// took off it, from 52, 66 and 63 before them:
///
/// - a GET read whole with `text()`, 33: a body of no bytes sent without a
///   box (985eb4c3), the common header values as static texts (eb768afc),
///   a reply's headers read where its handler's array holds them
///   (f0610bd7), a request's method, URL and headers read where the
///   program holds them (a26f817b), whether its body passed its limit or
///   stalled kept with who answers it (dfe7ee1b), a response read whole in
///   one chunk as it came (edd10605), and one empty body for the requests
///   of a client that have none (61870763);
/// - a POST of 64 bytes, 47: the same but the last, as it has a body, sent
///   without a box too (985eb4c3);
/// - a reply with two headers of its own, 40: the same as the GET, the
///   headers read where the handler's array holds them taking off the most
///   (f0610bd7);
/// - a reply after its handler waits 2 ms, 33: the same as the GET, as the
///   step its wait leaves in the timeline allocates nothing, where it took
///   three on every request before.
///
/// The copy of a request's head out of hyper's buffer (0c9a1e56) takes off
/// bytes, some 8 KiB a request, and no allocation: without it the counts
/// are these.
///
/// On Linux, with glibc or musl. macOS allocates more, as there the first
/// lock of a mutex allocates the system's.
#[cfg(target_os = "linux")]
#[test]
fn a_request_allocates_what_it_did() {
    let dir = Path::new(env!("CARGO_TARGET_TMPDIR")).join("http-allocations");
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir).unwrap();
    std::fs::write(dir.join("main.to"), ALLOCATIONS).unwrap();
    let built = common::command(env!("CARGO_BIN_EXE_tondo"))
        .args(["build", "main.to", "--output", "counted"])
        .current_dir(&dir)
        .output()
        .unwrap();
    assert!(built.status.success(), "{}", String::from_utf8_lossy(&built.stderr));
    let output = common::command(dir.join("counted")).env("TONDO_WORKERS", "1").output().unwrap();
    assert!(output.status.success(), "{}", String::from_utf8_lossy(&output.stderr));
    let expected =
        [("a GET read whole", 33), ("a POST of bytes", 47), ("a reply with headers", 40), ("a reply after a wait", 33)];
    let stdout = String::from_utf8_lossy(&output.stdout);
    // Each shape's total for the 200.
    let found: Vec<(&str, i64)> = stdout
        .lines()
        .filter_map(|line| line.split_once(": "))
        .map(|(shape, total)| (shape, total.parse().unwrap_or(i64::MIN / 2)))
        .collect();
    let near = |shape: &str, count: i64| {
        found.iter().any(|&(seen, total)| seen == shape && (total - 200 * count).abs() < ALLOCATIONS_BOUND)
    };
    if found.len() != expected.len() || !expected.iter().all(|&(shape, count)| near(shape, count)) {
        let shapes: Vec<String> = expected
            .iter()
            .map(|&(shape, count)| match found.iter().find(|seen| seen.0 == shape) {
                Some(&(_, total)) => allocations_told(shape, count, total),
                None => format!("{shape}: {count} expected, none found"),
            })
            .collect();
        panic!(
            "the allocations of a request changed:\n{}\nA change that adds an allocation to a request says why in its own \
             diff; one that takes one off writes the new count here.",
            shapes.join("\n")
        );
    }
}

/// A body saved to `/dev/stdout`, one that arrives, one given on or one that
/// `App.uploads` takes, is written in the file the program's output goes to, by its name or by the
/// file's own, and what the program prints after goes there too: another file in its place would lose it. It waits
/// to be whole in the system's temporary directory, and where there is none,
/// the error names it, not the path of the program, whose file stays.
#[test]
fn a_body_saved_to_the_output_is_written_in_it() {
    let program = r#"import std.console
import std.env
import std.http

fn main(): !http.HttpError {
    var app = http.App()
    app.use((request, next) => if env.args()[1] == "given" {
        next(request.withBody(request.bytes()?))?
    } else {
        next(request)?
    })
    app.post("/", (request) {
        match request.saveTo(env.args()[0]) {
            ok(size) => http.Reply.text("saved {size}")
            err(problem) => http.Reply.text(problem.message)
        }
    })
    app.uploads("/files", ".")
    let server = app.start()?
    if env.args()[1] == "uploads" {
        let part = http.Part.bytes("f", "0123456789".bytes(), fileName: env.args()[0])
        let reply = http.post("{server.url()}/files/", body: http.Body.multipart([part]))?
        console.eprintln("saved {reply.status()}")
    } else {
        console.eprintln(http.post(server.url(), body: http.Body.text("0123456789"))?.text()?)
    }
    server.stop()
    console.println("printed after")
}
"#;
    let dir = Path::new(env!("CARGO_TARGET_TMPDIR")).join("http_save_output");
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir).unwrap();
    std::fs::write(dir.join("main.to"), program).unwrap();
    let build = common::command(env!("CARGO_BIN_EXE_tondo"))
        .args(["build", "main.to", "-o", "main"])
        .current_dir(&dir)
        .output()
        .unwrap();
    assert!(build.status.success(), "{}", String::from_utf8_lossy(&build.stderr));
    let (here, gone) = (std::env::temp_dir(), dir.join("gone"));
    for (way, name, temporary, says) in [
        ("arrives", "/dev/stdout", &here, "saved 10".to_string()),
        ("arrives", "output.txt", &here, "saved 10".to_string()),
        ("given", "/dev/stdout", &here, "saved 10".to_string()),
        ("given", "output.txt", &here, "saved 10".to_string()),
        ("uploads", "output.txt", &here, "saved 201".to_string()),
        ("arrives", "output.txt", &gone, format!("the temporary directory {}: ", gone.display())),
    ] {
        let output = std::fs::File::create(dir.join("output.txt")).unwrap();
        let ended = common::command(dir.join("main").to_str().unwrap())
            .args([name, way])
            .current_dir(&dir)
            .env("TMPDIR", temporary)
            .stdout(output)
            .output()
            .unwrap();
        let said = String::from_utf8_lossy(&ended.stderr).into_owned();
        let held = std::fs::read_to_string(dir.join("output.txt")).unwrap();
        assert!(ended.status.success() && said.starts_with(&says), "{way}, {name}, {temporary:?}: {said}");
        assert!(held.contains("printed after"), "{way}, {name}, {temporary:?}: the file has {held:?}");
    }
}

/// The program of `what_ends_a_program_waits_for_a_copy`: it saves over the
/// file of its first argument, and ends or becomes another as it is asked.
const COPIES: &str = r#"import std.console
import std.env
import std.http
import std.process
import std.time

fn main(): !http.HttpError {
    defer {
        console.println("cleaning")
        _ = console.flush()
    }
    var app = http.App()
    app.post("/save", request => http.Reply.text("{request.saveTo(env.args()[0])?}"))
    app.get(
        "/exit",
        (_) {
            console.println("leaving")
            _ = console.flush()
            process.exit(3)
        },
    )
    app.get("/exec", _ => http.Reply.text(replace()))
    app.get(
        "/say",
        (_) {
            console.println("said meanwhile")
            http.Reply.text("said")
        },
    )
    let server = app.start()?
    console.println(server.address())
    _ = console.flush()
    server.wait(grace: time.milliseconds(0))
}

fn replace(): String {
    match process.command("echo", "the other program").exec() {
        err(error) => "{error}"
    }
}
"#;

/// A body copied over a file that no other can take the place of, here the
/// one the program's errors go to, is held before its first byte
/// (`TONDO_RT_STALLS_HOLD`) while the program ends, by a signal with no
/// grace or by `process.exit`, or becomes another: each waits for the copy,
/// and the file has the new body, whole. What another task prints while
/// `exec` waits comes out before the other program's, and a signal
/// meanwhile ends that wait and the program, which becomes no other.
#[test]
fn what_ends_a_program_waits_for_a_copy() {
    let dir = Path::new(env!("CARGO_TARGET_TMPDIR")).join("http_copies");
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir).unwrap();
    std::fs::write(dir.join("main.to"), COPIES).unwrap();
    let tondo = env!("CARGO_BIN_EXE_tondo");
    let build = common::command(tondo).args(["build", "main.to", "-o", "main"]).current_dir(&dir).output().unwrap();
    assert!(build.status.success(), "{}", String::from_utf8_lossy(&build.stderr));
    let mut wrong = Vec::new();
    for (way, expected) in [
        ("signal", (Some(143), "cleaning\n")),
        ("exit", (Some(3), "leaving\n")),
        ("exec", (Some(0), "said meanwhile\nthe other program\n")),
        ("exec and a signal", (Some(143), "cleaning\n")),
    ] {
        let (notes, file) = (dir.join(format!("notes {way}")), dir.join(format!("{way}.txt")));
        std::fs::create_dir_all(&notes).unwrap();
        std::fs::write(&file, "the file there was").unwrap();
        let mut child = common::command(dir.join("main"))
            .arg(&file)
            .env("TONDO_CHECK_SCHEDULER", "1")
            .env("TONDO_RT_STALLS_HOLD", "copy 1")
            .env("TONDO_RT_STALLS_NOTE", &notes)
            .env("TONDO_DIAGNOSTICS", "1")
            .stdout(Stdio::piped())
            .stderr(std::fs::OpenOptions::new().write(true).open(&file).unwrap())
            .spawn()
            .unwrap();
        let pid = child.id().to_string();
        let mut output = BufReader::new(child.stdout.take().unwrap());
        let mut address = String::new();
        output.read_line(&mut address).unwrap();
        let ask = |request: &str| {
            let mut stream = TcpStream::connect(address.trim()).unwrap();
            stream.write_all(request.as_bytes()).unwrap();
            stream
        };
        let get = |path: &str| ask(&format!("GET {path} HTTP/1.1\r\nHost: a\r\nConnection: close\r\n\r\n"));
        let _saving = ask("POST /save HTTP/1.1\r\nHost: a\r\nContent-Length: 12\r\n\r\nthe new body");
        common::until("the copy, held", || notes.join("copy").exists().then_some(()));
        let terminate = || assert!(common::command("kill").args(["-TERM", &pid]).status().unwrap().success());
        let _asked = match way {
            "signal" => None,
            "exit" => Some(get("/exit")),
            _ => Some(get("/exec")),
        };
        if way.starts_with("exec") {
            common::until("exec's wait, or the program's end", || {
                let dump = notes.join("tasks.dump");
                let asked = common::command(tondo).args(["dump", &pid, "--output"]).arg(&dump).output().unwrap();
                let told = String::from_utf8_lossy(&asked.stdout).into_owned();
                let waits = told.lines().any(|line| line.contains(" waits main.to:") && line.ends_with(" in replace"));
                (waits || child.try_wait().unwrap().is_some()).then_some(())
            });
        }
        let mut printed = String::new();
        if way == "exec" {
            let mut said = String::new();
            get("/say").read_to_string(&mut said).unwrap();
            assert!(said.ends_with("said"), "{said}");
        } else {
            if way != "exit" {
                terminate();
            }
            // The program ends from here, and the copy is held still.
            output.read_line(&mut printed).unwrap();
        }
        let _ = std::fs::remove_file(notes.join("copy"));
        let ended = common::ended(child, way);
        output.read_to_string(&mut printed).unwrap();
        let found = (ended.status.code(), printed.as_str());
        let held = std::fs::read_to_string(&file).unwrap();
        if found != expected || held != "the new body" {
            wrong.push(format!("{way}: {found:?}, not {expected:?}, and the file has {held:?}"));
        }
    }
    assert!(wrong.is_empty(), "{}", wrong.join("\n"));
}

/// `timeout` signals the program and then its group, a moment apart: a
/// server takes both for one request to end, wherever the second finds the
/// first, and no cleanup is lost in a hundred ends.
#[test]
fn two_signals_together_lose_no_cleanup() {
    // `listens` says so once every other task waits, which `main` does for
    // nothing before `wait`, and `wait` listens by then.
    let program = r#"
import std.console
import std.diagnostics
import std.http
import std.time

fn main(): !http.HttpError {
    defer {
        console.println("cleaning")
        _ = within time.minutes(5) { time.sleep(time.milliseconds(20)) }
        console.println("cleaned")
    }
    var app = http.App()
    app.get("/", _ => http.Reply.text("ready"))
    let server = app.start()?
    spawn detached listens()
    server.wait()
}

fn listens() {
    for not othersWait() {
        time.sleep(time.milliseconds(1))
    }
    console.eprintln("ready")
}

// Whether every other task waits: on one worker, none is ready to run. One
// that runs where the machine stopped it is not ready, but has a worker put
// beside its own.
fn othersWait(): Bool {
    var ready = 0
    var workers = 0
    for metric in diagnostics.metrics() {
        match metric.name {
            "tasks.ready" => ready = metric.value
            "workers.total" => workers = metric.value
            _ => {}
        }
    }
    ready == 0 and workers == 1
}
"#;
    let dir = Path::new(env!("CARGO_TARGET_TMPDIR")).join("http_signals_together");
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir).unwrap();
    std::fs::write(dir.join("main.to"), program).unwrap();
    let built = common::command(env!("CARGO_BIN_EXE_tondo"))
        .args(["build", "main.to", "--output", "server"])
        .current_dir(&dir)
        .output()
        .unwrap();
    assert!(built.status.success(), "{}", String::from_utf8_lossy(&built.stderr));
    let run = |round: u32| {
        let mut child = common::command(dir.join("server"))
            .env("TONDO_WORKERS", "1")
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
            .spawn()
            .unwrap();
        let mut line = String::new();
        BufReader::new(child.stderr.take().unwrap()).read_line(&mut line).unwrap();
        assert_eq!(line, "ready\n");
        let pid = child.id() as i32;
        unsafe { libc::kill(pid, libc::SIGTERM) };
        // From none to under a millisecond, so that the second comes before
        // the server heard the first, and after.
        let apart = std::time::Instant::now();
        while apart.elapsed() < Duration::from_micros(u64::from(round % 10) * 80) {
            std::hint::spin_loop();
        }
        unsafe { libc::kill(pid, libc::SIGTERM) };
        let ended = common::ended(child, "the server");
        (ended.status.code(), String::from_utf8_lossy(&ended.stdout).into_owned())
    };
    let whole = (Some(143), "cleaning\ncleaned\n".to_string());
    let lost: Vec<_> = (0..100).map(|round| (round, run(round))).filter(|(_, end)| *end != whole).collect();
    assert!(lost.is_empty(), "{} of 100 lost their cleanup: {lost:?}", lost.len());
}

/// A server whose task is held before its first turn, with twenty clients
/// connected by the time `main` returns and cancels it. They ask from the
/// cleanup of the task cancelled after the server's.
const DOOR: &str = r#"import std.console
import std.env
import std.ffi
import std.http
import std.net
import std.time

extern fn access(path: ffi.CString, mode: ffi.CInt): ffi.CInt

fn asks(clients: Array[net.Stream], began: Sender[Unit]) {
    defer {
        var answered = 0
        for client in clients {
            // A cleanup of a cancelled task waits only in a `within` of its own.
            let line = within time.minutes(10) {
                _ = client.write("GET / HTTP/1.1\r\nHost: here\r\n\r\n")
                client.readLine()
            }
            match line {
                ok(some(_)) => answered += 1
                _ => {}
            }
        }
        console.println("answered {answered} of {clients.length()}")
    }
    began.send(())
    time.sleep(time.hours(1))
}

fn main() {
    let (path, held) = (env.args()[0], ffi.toCString(env.args()[1]))
    var app = http.App()
    app.get("/", _ => http.Reply.text("hello"))
    _ = app.start(socket: path)?
    // It waits for nothing, so that no other task is taken before.
    for unsafe { access(held, 0) } != 0 {}
    var clients: Array[net.Stream] = []
    for _ in 0..20 {
        clients.push(net.connectUnix(path)?)
    }
    let (began, begins) = channel[Unit](1)
    spawn detached asks(clients, began)
    _ = begins.receive()
}
"#;

/// The task that accepts takes no client once it is cancelled, though some
/// wait at the door: a busy server always has one there, and a program that
/// ended would wait for its task without end. Its port closes with it.
#[test]
fn a_cancelled_server_takes_no_client_at_its_door() {
    let dir = Path::new(env!("CARGO_TARGET_TMPDIR")).join("http-door");
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir).unwrap();
    std::fs::write(dir.join("door.to"), DOOR).unwrap();
    let tondo = env!("CARGO_BIN_EXE_tondo");
    let built =
        common::command(tondo).args(["build", "door.to", "--output", "door"]).current_dir(&dir).output().unwrap();
    assert!(built.status.success(), "{}", String::from_utf8_lossy(&built.stderr));
    // The first task that a worker takes is the main one, the second the
    // server's (`stalls::Point::Take`).
    let held = dir.join("take");
    // Its path by the directory, as a socket's is short.
    let mut child = common::command("./door")
        .current_dir(&dir)
        .arg("door.sock")
        .arg(&held)
        .env("TONDO_CHECK_SCHEDULER", "1")
        .env("TONDO_RT_STALLS_HOLD", "take 2")
        .env("TONDO_RT_STALLS_NOTE", &dir)
        .env("TONDO_WORKERS", "2")
        .env("TONDO_DIAGNOSTICS", "1")
        .env("TONDO_DUMP", "off")
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .unwrap();
    let pid = child.id().to_string();
    // The program ends once the server's task does, which it has cancelled.
    let cancelled = common::until("the program's wait for the server's task", || {
        if child.try_wait().unwrap().is_some() {
            return Some(false);
        }
        let output = common::command(tondo).args(["blocked", &pid]).current_dir(&dir).output().unwrap();
        let blocked = String::from_utf8_lossy(&output.stdout).into_owned();
        blocked.lines().any(|line| line.contains(" has waited ") && line.ends_with(" to end")).then_some(true)
    });
    if cancelled {
        std::fs::remove_file(&held).unwrap();
    }
    let run = common::ended(child, "door");
    let stderr = String::from_utf8_lossy(&run.stderr);
    assert!(cancelled && run.status.success(), "{stderr}");
    assert_eq!(String::from_utf8_lossy(&run.stdout).trim(), "answered 0 of 20", "{stderr}");
}

/// A server whose wait ends, as the program stops it or cancels the task in
/// it. Then it leaves the file of its second argument, and only a signal ends
/// it.
const OVER: &str = r#"import std.console
import std.diagnostics
import std.env
import std.fs
import std.http
import std.time

fn main(): !(http.HttpError | fs.FsError) {
    defer {
        console.println("cleaned")
    }
    let server = http.App().start()?
    let waiting = spawn server.wait()
    settle()
    match env.args()[0] {
        "stopped" => server.stop()
        _ => waiting.cancel()
    }
    settle()
    fs.writeText(env.args()[1], "")?
    time.sleep(time.minutes(10))
}

fn settle() {
    for not othersWait() {
        time.sleep(time.milliseconds(1))
    }
}

// Whether every other task waits: on one worker, none is ready to run. One
// that runs where the machine stopped it is not ready, but has a worker put
// beside its own.
fn othersWait(): Bool {
    var ready = 0
    var workers = 0
    for metric in diagnostics.metrics() {
        match metric.name {
            "tasks.ready" => ready = metric.value
            "workers.total" => workers = metric.value
            _ => {}
        }
    }
    ready == 0 and workers == 1
}
"#;

/// A signal ends the program wherever it comes as a server's wait ends: the
/// one that its channel took and that the wait had not heard too, once the
/// program stopped the server or cancelled the task in the wait. Each turn of
/// a recorded run is held in a run of its own (`stalls::Point::Turn`) while
/// the signal comes, up to the last before the program has only it to wait for.
/// The replay ends the same.
#[test]
fn a_signal_as_a_wait_ends_ends_the_program() {
    let dir = Path::new(env!("CARGO_TARGET_TMPDIR")).join("http_wait_over");
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir).unwrap();
    std::fs::write(dir.join("main.to"), OVER).unwrap();
    let built = common::command(env!("CARGO_BIN_EXE_tondo"))
        .args(["build", "--debug", "main.to", "--output", "server"])
        .current_dir(&dir)
        .output()
        .unwrap();
    assert!(built.status.success(), "{}", String::from_utf8_lossy(&built.stderr));
    for way in ["stopped", "cancelled"] {
        for pass in 1.. {
            let notes = dir.join(format!("{way}{pass}"));
            std::fs::create_dir_all(&notes).unwrap();
            let (held, over) = (notes.join("turn"), notes.join("over"));
            let start = |mode: &str| {
                let mut command = common::command(dir.join("server"));
                command.arg(way).arg(&over).env(mode, notes.join("calls")).env("TONDO_DUMP", "off");
                command.stdout(Stdio::piped()).stderr(Stdio::piped());
                command
            };
            let mut child = start("TONDO_RT_RECORD")
                .env("TONDO_RT_STALLS_HOLD", format!("turn {pass}"))
                .env("TONDO_RT_STALLS_NOTE", &notes)
                .spawn()
                .unwrap();
            let holds = common::until("the hold, or the end of the wait", || match held.exists() {
                true => Some(true),
                false => over.exists().then_some(false),
            });
            if !holds {
                child.kill().unwrap();
                child.wait().unwrap();
                assert!(pass > 2, "{way}: no turn was held before the wait ended");
                break;
            }
            unsafe { libc::kill(child.id() as i32, libc::SIGTERM) };
            common::until("the signal kept", || notes.join("kept").exists().then_some(()));
            std::fs::remove_file(&held).unwrap();
            let end = |run: std::process::Output| {
                let text = |bytes: &[u8]| String::from_utf8_lossy(bytes).into_owned();
                (run.status.code(), text(&run.stdout), text(&run.stderr))
            };
            let recorded = end(common::ended(child, "the server"));
            assert_eq!((recorded.0, &*recorded.1), (Some(143), "cleaned\n"), "{way}, turn {pass}: {}", recorded.2);
            let _ = std::fs::remove_file(&over);
            let replayed = end(common::ended(start("TONDO_RT_REPLAY").spawn().unwrap(), "the replay"));
            assert_eq!(replayed, recorded, "{way}, turn {pass}");
        }
    }
}

/// A connection as a client's, that its test reads to the end.
trait Wire: Read + Write + Send {}
impl<T: Read + Write + Send> Wire for T {}

/// The frames of HTTP/2 in `bytes`: the type of each, its flags, its stream and
/// what it carries.
fn frames(mut bytes: &[u8]) -> Vec<(u8, u8, u32, &[u8])> {
    let mut found = Vec::new();
    while let [a, b, c, kind, flags, s, t, u, v, rest @ ..] = bytes {
        let (carried, more) = rest.split_at(rest.len().min(u32::from_be_bytes([0, *a, *b, *c]) as usize));
        found.push((*kind, *flags, u32::from_be_bytes([*s, *t, *u, *v]), carried));
        bytes = more;
    }
    found
}

/// A connection closes once it has had no request in progress for
/// `ServerLimits.headTimeout`, whatever it sent and over TLS too: nothing, less
/// than tells HTTP/1.1 from HTTP/2, or HTTP/2 with no request, or with a head
/// that never ends, which gets a GOAWAY though it answers nothing. One with a
/// request in progress stays, beside such a head too, until its reply went out,
/// as does one whose handler ended and whose client has yet to give room for the
/// reply, and one whose request crossed the GOAWAY. None waits for the client to
/// answer the PING that comes with the GOAWAY.
#[test]
fn a_connection_with_no_request_in_progress_closes() {
    use rcgen::{CertificateParams, KeyPair};
    use std::io::ErrorKind;
    use std::sync::Arc;
    let program = r#"
import std.console
import std.http
import std.sync
import std.time

fn main(): !http.HttpError {
    let (begun, over) = (sync.Barrier(3), sync.Barrier(3))
    var app = http.App()
    app.get(
        "/held",
        (_) {
            _ = begun.wait()
            _ = over.wait()
            http.Reply.text("held")
        },
    )
    app.get("/large", _ => http.Reply.text("x".repeat(200_000)))
    app.get("/whole", _ => http.Reply.text("x".repeat(3_000_000)))
    app.get(
        "/late",
        (_) {
            time.sleep(time.seconds(4))
            http.Reply.text("late")
        },
    )
    let limits = http.ServerLimits.Default with { headTimeout: time.seconds(1), replyTimeout: time.seconds(2) }
    let plain = app.start(limits: limits)?
    let secure = app.start(tls: http.Tls.files("server.pem", "server.key"), limits: limits)?
    console.eprintln(plain.address())
    console.eprintln(secure.address())
    _ = begun.wait()
    console.eprintln("begun")
    _ = console.readLine()
    _ = over.wait()
    _ = console.readLine()
    plain.stop()
    secure.stop()
}
"#;
    let dir = &emptied("http_no_request");
    let key = KeyPair::generate().unwrap();
    let certificate = CertificateParams::new(vec!["localhost".to_string()]).unwrap().self_signed(&key).unwrap();
    std::fs::write(dir.join("server.pem"), certificate.pem()).unwrap();
    std::fs::write(dir.join("server.key"), key.serialize_pem()).unwrap();
    let (mut child, lines) = started_in(dir, program);
    let line = || lines.recv_timeout(Duration::from_secs(180)).unwrap();
    let mut roots = rustls::RootCertStore::empty();
    roots.add(certificate.der().clone()).unwrap();
    let provider = Arc::new(rustls::crypto::ring::default_provider());
    let config = rustls::ClientConfig::builder_with_provider(provider)
        .with_safe_default_protocol_versions()
        .unwrap()
        .with_root_certificates(roots)
        .with_no_client_auth();
    let (config, addresses) = (Arc::new(config), [line(), line()]);
    let connect = |secure: bool| -> Box<dyn Wire> {
        let stream = TcpStream::connect(&addresses[secure as usize]).unwrap();
        // Only a server that never closes it waits for this.
        stream.set_read_timeout(Some(Duration::from_secs(60))).unwrap();
        if !secure {
            return Box::new(stream);
        }
        let name = rustls_pki_types::ServerName::try_from("localhost").unwrap();
        Box::new(rustls::StreamOwned::new(rustls::ClientConnection::new(config.clone(), name).unwrap(), stream))
    };
    // What the server sends until it closes, or `None` when it does not.
    let rest = |stream: &mut Box<dyn Wire>| {
        let mut said = Vec::new();
        match stream.read_to_end(&mut said) {
            Err(error) if matches!(error.kind(), ErrorKind::WouldBlock | ErrorKind::TimedOut) => None,
            // Closed with a reset, or over TLS with no goodbye.
            _ => Some(said),
        }
    };
    // The same of a client that does not fall silent, whatever it has back.
    let pinged = |stream: &mut Box<dyn Wire>| {
        let (mut said, mut some) = (Vec::new(), [0; 1024]);
        for _ in 0..600 {
            // Time is what is under test.
            std::thread::sleep(Duration::from_millis(100));
            _ = stream.write_all(PING).and_then(|()| stream.flush());
            match stream.read(&mut some) {
                Ok(0) | Err(_) => return Some(said),
                Ok(count) => said.extend_from_slice(&some[..count]),
            }
        }
        None
    };
    let goes_away = |said: &[u8]| frames(said).iter().any(|frame| frame.0 == 7);
    const PREFACE: &[u8] = b"PRI * HTTP/2.0\r\n\r\nSM\r\n\r\n";
    const SETTINGS: &[u8] = b"\0\0\0\x04\0\0\0\0\0";
    const PING: &[u8] = b"\0\0\x08\x06\0\0\0\0\0-a-ping-";
    // HEADERS of a stream, with its fields as literals, and whether they end.
    let head = |stream: u8, path: &str, ends: bool| {
        let mut fields = Vec::new();
        for (name, value) in [(":method", "GET"), (":scheme", "http"), (":authority", "here"), (":path", path)] {
            fields.extend([&[0, name.len() as u8], name.as_bytes(), &[value.len() as u8], value.as_bytes()].concat());
        }
        [&[0, 0, fields.len() as u8, 1, if ends { 5 } else { 1 }, 0, 0, 0, stream], &fields[..]].concat()
    };
    let begins = [PREFACE, SETTINGS].concat();

    let mut held: Vec<Box<dyn Wire>> = [false, true].map(connect).into();
    for stream in &mut held {
        stream.write_all(&[&begins[..], &head(1, "/held", true), &head(3, "/held", false)].concat()).unwrap();
        stream.flush().unwrap();
    }
    assert_eq!(line(), "begun");
    let shapes = [
        ("nothing", Vec::new()),
        ("a byte", b"P".to_vec()),
        ("a preface with no end", PREFACE[..23].to_vec()),
        ("a head with no end", b"GET /held HTTP/1.1\r\nhost: here\r\n".to_vec()),
        ("HTTP/2 with no settings", PREFACE.to_vec()),
        ("HTTP/2 with no request", begins.clone()),
        ("HTTP/2 with a head with no end", [&begins[..], &head(1, "/held", false)].concat()),
        ("HTTP/2 that pings", [&begins[..], PING].concat()),
        ("HTTP/2 whose request ended", [&begins[..], &head(1, "/none", true)].concat()),
    ];
    let body = |said: &[u8]| -> Vec<u8> {
        frames(said).iter().filter(|frame| (frame.0, frame.2) == (0, 1)).flat_map(|frame| frame.3.to_vec()).collect()
    };
    std::thread::scope(|scope| {
        for secure in [false, true] {
            let (begins, large) = (&begins, head(1, "/large", true));
            scope.spawn(move || {
                let mut stream = connect(secure);
                stream.write_all(&[begins, &large[..]].concat()).unwrap();
                stream.flush().unwrap();
                // As much of the reply as its room holds, and then nothing for
                // longer than a connection at rest has in all, twice: a client
                // gives room again once it has worked through what it had.
                let (mut said, mut some) = (Vec::new(), [0; 16 * 1024]);
                let more = |of: u8| [0, 0, 4, 8, 0, 0, 0, 0, of, 0, 1, 0, 0];
                for room in [65_535, 65_535 + 65_536] {
                    while body(&said).len() < room {
                        let count = stream.read(&mut some).unwrap();
                        assert_ne!(count, 0, "over TLS {secure}: closed with {} bytes", body(&said).len());
                        said.extend_from_slice(&some[..count]);
                    }
                    // Time is what is under test.
                    std::thread::sleep(Duration::from_secs(4));
                    stream.write_all(&[more(0), more(1)].concat()).unwrap();
                    stream.flush().unwrap();
                }
                stream.write_all(&[more(0), more(1)].concat()).unwrap();
                stream.flush().unwrap();
                said.extend(rest(&mut stream).expect("still open after its reply"));
                assert!(goes_away(&said), "over TLS {secure}");
                assert_eq!(body(&said).len(), 200_000, "over TLS {secure}");
            });
        }
        for secure in [false, true] {
            scope.spawn(move || {
                let mut stream = connect(secure);
                // A head of HTTP/1.1 that ends after its connection was told to
                // close, and nothing read of its reply: what a client leaves so
                // is not held for it.
                let halves: [&[u8]; 2] = [b"GET /large HTTP/1.1\r\nhost: here\r\n", b"\r\n"];
                for half in halves {
                    // Time is what is under test.
                    std::thread::sleep(Duration::from_millis(700));
                    _ = stream.write_all(half).and_then(|()| stream.flush());
                }
                let closed = (0..300).any(|_| {
                    // Time is what is under test: how long the server holds it.
                    std::thread::sleep(Duration::from_millis(100));
                    stream.write_all(b"\n").and_then(|()| stream.flush()).is_err()
                });
                assert!(closed, "over TLS {secure}: held for a client that reads nothing");
            });
            for endless in [false, true] {
                scope.spawn(move || {
                    let mut stream = connect(secure);
                    stream.write_all(&[PREFACE, SETTINGS].concat()).unwrap();
                    stream.flush().unwrap();
                    // A client that answers the PING, and once the server shut its
                    // side never closes its own: it says nothing, or never stops.
                    let (mut said, mut some, mut seen) = (Vec::new(), [0; 1024], 0);
                    while let Ok(count) = stream.read(&mut some)
                        && count > 0
                    {
                        said.extend_from_slice(&some[..count]);
                        while let Some(ping) = said.get(seen..seen + 17) {
                            if ping[3] == 6 {
                                _ = stream.write_all(&[&[0, 0, 8, 6, 1, 0, 0, 0, 0], &ping[9..]].concat());
                                _ = stream.flush();
                            }
                            seen += 9 + ping[2] as usize;
                        }
                    }
                    assert!(goes_away(&said), "over TLS {secure}: {said:?}");
                    let pings = PING.repeat(1024);
                    let from = std::time::Instant::now();
                    while from.elapsed() < Duration::from_secs(60) {
                        if !endless {
                            // Time is what is under test: twice what it has to close.
                            std::thread::sleep(Duration::from_secs(4));
                        }
                        if stream.write_all(&pings).and_then(|()| stream.flush()).is_err() {
                            return;
                        }
                    }
                    panic!("over TLS {secure}, without end {endless}: still held");
                });
            }
            let whole = head(1, "/whole", true);
            scope.spawn(move || {
                let mut stream = connect(secure);
                // Its settings give each stream room for all of the reply.
                let room = [0, 0, 6, 4, 0, 0, 0, 0, 0, 0, 4, 0, 0x7f, 0, 0];
                stream.write_all(&[PREFACE, &room, &[0, 0, 4, 8, 0, 0, 0, 0, 0, 0x3f, 0, 0, 0]].concat()).unwrap();
                stream.flush().unwrap();
                // A request that crosses the GOAWAY, of a client that answers
                // the PING and gives more room as it reads: the end of the reply
                // is still on its way as the server is done with it.
                let (mut said, mut some, mut seen, mut taken, mut told) = (Vec::new(), [0; 16 * 1024], 0, 0, 0);
                loop {
                    match stream.read(&mut some) {
                        Ok(0) => break,
                        Ok(count) => said.extend_from_slice(&some[..count]),
                        Err(error) if matches!(error.kind(), ErrorKind::WouldBlock | ErrorKind::TimedOut) => {
                            panic!("over TLS {secure}: still open with {taken} bytes")
                        }
                        // Closed with a reset, or over TLS with no goodbye.
                        Err(_) => break,
                    }
                    while let Some(head) = said.get(seen..seen + 9) {
                        let count = u32::from_be_bytes([0, head[0], head[1], head[2]]) as usize;
                        let (kind, flags) = (head[3], head[4]);
                        let Some(carried) = said.get(seen + 9..seen + 9 + count) else { break };
                        let answer = match kind {
                            0 => {
                                taken += count;
                                let more = taken - told >= 64 * 1024;
                                more.then(|| {
                                    let [a, b, c, d] = ((taken - told) as u32).to_be_bytes();
                                    told = taken;
                                    vec![0, 0, 4, 8, 0, 0, 0, 0, 0, a, b, c, d]
                                })
                            }
                            6 if flags == 0 => Some([&[0, 0, 8, 6, 1, 0, 0, 0, 0], carried].concat()),
                            7 if !goes_away(&said[..seen]) => Some(whole.clone()),
                            _ => None,
                        };
                        if let Some(answer) = answer {
                            _ = stream.write_all(&answer).and_then(|()| stream.flush());
                        }
                        seen += 9 + count;
                    }
                }
                assert_eq!(taken, 3_000_000, "over TLS {secure}");
            });
            let (begins, late) = (&begins, head(1, "/late", true));
            scope.spawn(move || {
                let mut stream = connect(secure);
                stream.write_all(begins).unwrap();
                stream.flush().unwrap();
                // A request that crosses the GOAWAY, whose reply takes longer
                // than its connection had left to close.
                let (mut said, mut some) = (Vec::new(), [0; 1024]);
                while !goes_away(&said) {
                    let count = stream.read(&mut some).unwrap();
                    assert_ne!(count, 0, "over TLS {secure}: closed without a GOAWAY");
                    said.extend_from_slice(&some[..count]);
                }
                stream.write_all(&late).unwrap();
                stream.flush().unwrap();
                said.extend(rest(&mut stream).expect("still open after its late reply"));
                assert_eq!(String::from_utf8_lossy(&body(&said)), "late", "over TLS {secure}: {said:?}");
            });
        }
        for (what, sent) in &shapes {
            for secure in [false, true] {
                scope.spawn(move || {
                    let mut stream = connect(secure);
                    _ = stream.write_all(sent);
                    // Over TLS its handshake too, which sending nothing does not begin.
                    _ = stream.flush();
                    let said = if sent.ends_with(PING) { pinged(&mut stream) } else { rest(&mut stream) };
                    let said = said.unwrap_or_else(|| panic!("{what}, over TLS {secure}: still open"));
                    let two = sent.starts_with(PREFACE);
                    assert_eq!(goes_away(&said), two, "{what}, over TLS {secure}: {said:?}");
                });
            }
        }
    });
    let mut input = child.stdin.take().unwrap();
    input.write_all(b"go\n").unwrap();
    for (stream, secure) in held.iter_mut().zip([false, true]) {
        let said = rest(stream).unwrap_or_else(|| panic!("over TLS {secure}: still open after its reply"));
        assert_eq!(String::from_utf8_lossy(&body(&said)), "held", "over TLS {secure}: {said:?}");
        assert!(goes_away(&said), "over TLS {secure}: {said:?}");
    }
    drop(input);
    let said: Vec<String> = lines.iter().collect();
    assert!(child.wait().unwrap().success(), "{}", said.join("\n"));
}

/// A reply whose request crossed the GOAWAY of a connection at rest is whole for a
/// client that reads it late, giving room as it goes, and leaves the rest where it
/// cannot give it: the connection waits until its client closes.
#[test]
fn a_reply_after_the_goaway_waits_for_a_client_that_reads_it_late() {
    let program = r#"
import std.console
import std.http
import std.time

fn main(): !http.HttpError {
    var app = http.App()
    app.get("/late", _ => http.Reply.text("x".repeat(48_000)))
    let limits = http.ServerLimits.Default with { headTimeout: time.seconds(1), replyTimeout: time.seconds(20) }
    let server = app.start(limits: limits)?
    console.eprintln(server.address())
    _ = console.readLine()
    server.stop()
}
"#;
    let (mut child, lines) = started("http_reply_read_late", program);
    let mut stream = TcpStream::connect(lines.recv_timeout(Duration::from_secs(180)).unwrap()).unwrap();
    // Only a server that says nothing more waits for this.
    stream.set_read_timeout(Some(Duration::from_secs(60))).unwrap();
    stream.write_all(b"PRI * HTTP/2.0\r\n\r\nSM\r\n\r\n\0\0\0\x04\0\0\0\0\0").unwrap();
    let (mut said, answer) = pinged(&mut stream);
    let asked = b"\0\0\x20\x01\x05\0\0\0\x01\x82\x86\0\x0a:authority\x04here\0\x05:path\x05/late";
    stream.write_all(&[&asked[..], &answer].concat()).unwrap();
    assert_eq!(read_late(&mut stream, &mut said), 48_000);
    drop((stream, child.stdin.take()));
    let said: Vec<String> = lines.iter().collect();
    assert!(child.wait().unwrap().success(), "{}", said.join("\n"));
}

/// What a client of HTTP/2 reads up to the PING of its server's GOAWAY, and its
/// answer.
fn pinged(stream: &mut TcpStream) -> (Vec<u8>, Vec<u8>) {
    let (mut said, mut some) = (Vec::new(), [0; 2048]);
    loop {
        let count = stream.read(&mut some).unwrap();
        assert_ne!(count, 0, "closed without a PING");
        said.extend_from_slice(&some[..count]);
        if let Some(ping) = frames(&said).iter().find(|frame| (frame.0, frame.1, frame.3.len()) == (6, 0, 8)) {
            let answer = [&[0, 0, 8, 6, 1, 0, 0, 0, 0], ping.3].concat();
            return (said, answer);
        }
    }
}

/// The bytes of its reply that a client has after what it `said`, which reads them
/// once its system has all of it, gives room as it goes, and leaves the rest where
/// it cannot.
fn read_late(stream: &mut TcpStream, said: &mut Vec<u8>) -> usize {
    // Time is what is under test: its system has all of the reply by then.
    std::thread::sleep(Duration::from_secs(3));
    let mut some = [0; 2048];
    loop {
        let count = stream.read(&mut some).unwrap();
        said.extend_from_slice(&some[..count]);
        if count == 0 || stream.write_all(&[0, 0, 4, 8, 0, 0, 0, 0, 0, 0, 0, 8, 0]).is_err() {
            break;
        }
    }
    frames(said).iter().filter(|frame| (frame.0, frame.2) == (0, 1)).map(|frame| frame.3.len()).sum()
}

/// A server that stops waits, within its grace, until a client has the reply that
/// was in progress. One that has all it asked for does not hold it, though it never
/// closes, nor for long one that reads nothing.
#[test]
fn a_server_that_stops_waits_for_its_last_reply_to_arrive() {
    let program = r#"
import std.console
import std.http
import std.time

fn main(): !http.HttpError {
    var app = http.App()
    app.get("/late", (_) {
        time.sleep(time.seconds(1))
        http.Reply.text("x".repeat(48_000))
    })
    app.get("/held", _ => http.Reply.text("x".repeat(48_000)))
    app.get("/tiny", _ => http.Reply.text("x"))
    let late = app.start()?
    let rests = app.start(limits: http.ServerLimits.Default with { replyTimeout: time.minutes(10) })?
    let held = app.start(limits: http.ServerLimits.Default with { replyTimeout: time.seconds(1) })?
    for server in [late, rests, held] {
        console.eprintln(server.address())
    }
    for server in [late, rests, held] {
        _ = console.readLine()
        server.stop(grace: time.minutes(10))
        console.eprintln("stopped")
    }
}
"#;
    let (mut child, lines) = started("http_stop_beside_a_reply", program);
    let ports: Vec<String> = (0..3).map(|_| lines.recv_timeout(Duration::from_secs(180)).unwrap()).collect();
    let asks = |port: usize, path: &[u8; 5]| {
        let mut stream = TcpStream::connect(&ports[port]).unwrap();
        // Only a server that says nothing more waits for this.
        stream.set_read_timeout(Some(Duration::from_secs(60))).unwrap();
        let begins = b"PRI * HTTP/2.0\r\n\r\nSM\r\n\r\n\0\0\0\x04\0\0\0\0\0";
        let asked = b"\0\0\x20\x01\x05\0\0\0\x01\x82\x86\0\x0a:authority\x04here\0\x05:path\x05";
        stream.write_all(&[&begins[..], asked, path].concat()).unwrap();
        // Its first bytes say that the server took the connection.
        stream.peek(&mut [0]).unwrap();
        stream
    };
    let mut stdin = child.stdin.take().unwrap();
    // Each `stop` has ten minutes.
    let stopped = |how: &str| {
        let said = lines.recv_timeout(Duration::from_secs(60));
        assert_eq!(said.as_deref(), Ok("stopped"), "beside a client that {how}");
    };
    // Its reply left long before its server stops.
    let (mut rests, mut some) = (asks(1, b"/tiny"), [0; 2048]);
    loop {
        let count = rests.peek(&mut some).unwrap();
        if frames(&some[..count]).iter().any(|frame| (frame.0, frame.1) == (0, 1)) {
            break;
        }
        std::thread::yield_now();
    }
    let mut late = asks(0, b"/late");
    stdin.write_all(b"stop\n").unwrap();
    let (mut said, answer) = pinged(&mut late);
    late.write_all(&answer).unwrap();
    assert_eq!(read_late(&mut late, &mut said), 48_000);
    drop(late);
    stopped("reads its reply late");
    stdin.write_all(b"stop\n").unwrap();
    let (_, answer) = pinged(&mut rests);
    rests.write_all(&answer).unwrap();
    stopped("rests, and never closes");
    let held = asks(2, b"/held");
    stdin.write_all(b"stop\n").unwrap();
    stopped("reads nothing");
    drop((rests, held));
    let said: Vec<String> = lines.iter().collect();
    assert!(child.wait().unwrap().success(), "{}", said.join("\n"));
}

/// A connection closed at rest, whose client keeps its side open, does not hold a
/// server that stops. Until then it reads on, so what its client asks late finds no
/// closed socket.
#[test]
fn a_server_that_stops_lets_go_of_a_connection_that_rested() {
    let program = r#"
import std.console
import std.http
import std.time

fn main(): !http.HttpError {
    var app = http.App()
    let limits = http.ServerLimits.Default with { headTimeout: time.seconds(1), replyTimeout: time.minutes(10) }
    let server = app.start(limits: limits)?
    console.eprintln(server.address())
    _ = console.readLine()
    server.stop(grace: time.minutes(10))
    console.eprintln("stopped")
}
"#;
    let (mut child, lines) = started("http_stop_after_a_rest", program);
    let mut stream = TcpStream::connect(lines.recv_timeout(Duration::from_secs(180)).unwrap()).unwrap();
    // Only a server that says nothing more waits for this.
    stream.set_read_timeout(Some(Duration::from_secs(60))).unwrap();
    stream.write_all(b"PRI * HTTP/2.0\r\n\r\nSM\r\n\r\n\0\0\0\x04\0\0\0\0\0").unwrap();
    let (_, answer) = pinged(&mut stream);
    stream.write_all(&answer).unwrap();
    let mut some = [0; 2048];
    while stream.read(&mut some).unwrap() > 0 {}
    for _ in 0..2 {
        // Time is what is under test: a closed socket answers with a reset by then.
        std::thread::sleep(Duration::from_millis(500));
        let said = stream.write_all(b"\0\0\x08\x06\0\0\0\0\0late one");
        assert!(said.is_ok() && stream.take_error().unwrap().is_none(), "closed with a reset");
    }
    child.stdin.take().unwrap().write_all(b"stop\n").unwrap();
    // The `stop` has ten minutes.
    assert_eq!(lines.recv_timeout(Duration::from_secs(60)).as_deref(), Ok("stopped"));
    drop(stream);
    assert!(child.wait().unwrap().success());
}

/// The end of a reply over HTTP/2 that the system holds reaches a client that
/// takes none of it for longer than a connection has at rest and to close, and
/// that never answers the PING of the GOAWAY.
#[test]
fn the_end_of_a_reply_waits_for_a_client_that_takes_it_late() {
    let program = r#"
import std.console
import std.http
import std.time

fn main(): !http.HttpError {
    var app = http.App()
    app.get("/long", _ => http.Reply.text("x".repeat(100_000)))
    let limits = http.ServerLimits.Default with {
        headTimeout: time.seconds(1)
        replyTimeout: time.milliseconds(500)
    }
    let server = app.start(limits: limits)?
    console.eprintln(server.address())
    _ = console.readLine()
    server.stop()
}
"#;
    let (mut child, lines) = started("http_late_end", program);
    let mut stream = TcpStream::connect(lines.recv_timeout(Duration::from_secs(180)).unwrap()).unwrap();
    let small: libc::c_int = 4096;
    let set = unsafe {
        let size = size_of_val(&small) as libc::socklen_t;
        libc::setsockopt(
            std::os::fd::AsRawFd::as_raw_fd(&stream),
            libc::SOL_SOCKET,
            libc::SO_RCVBUF,
            (&raw const small).cast(),
            size,
        )
    };
    assert_eq!(set, 0);
    // Only a server that says nothing more waits for this.
    stream.set_read_timeout(Some(Duration::from_secs(60))).unwrap();
    // Its settings give each stream room for all of the reply.
    let room = |of: u8, count: u32| {
        let [a, b, c, d] = count.to_be_bytes();
        [0, 0, 4, 8, 0, 0, 0, 0, of, a, b, c, d]
    };
    let settings = [0, 0, 6, 4, 0, 0, 0, 0, 0, 0, 4, 0, 0x7f, 0, 0];
    let asked = b"\0\0\x20\x01\x05\0\0\0\x01\x82\x86\0\x0a:authority\x04here\0\x05:path\x05/long";
    stream.write_all(&[b"PRI * HTTP/2.0\r\n\r\nSM\r\n\r\n", &settings[..], &room(0, 1 << 30), asked].concat()).unwrap();
    // Time is what is under test: its system holds a little of the reply, and
    // the server's the rest.
    std::thread::sleep(Duration::from_millis(3500));
    // A client gives room as it reads. Where the connection closed before, that
    // drops what the server's system still held.
    _ = stream.write_all(&room(0, 1000));
    let mut said = Vec::new();
    // It closes once it had its time, or before.
    match stream.read_to_end(&mut said) {
        Err(error) if error.kind() != std::io::ErrorKind::ConnectionReset => {
            panic!("after {} bytes: {error}", said.len())
        }
        _ => {}
    }
    let taken: usize =
        frames(&said).iter().filter(|frame| (frame.0, frame.2) == (0, 1)).map(|frame| frame.3.len()).sum();
    assert_eq!(taken, 100_000);
    drop((stream, child.stdin.take()));
    let said: Vec<String> = lines.iter().collect();
    assert!(child.wait().unwrap().success(), "{}", said.join("\n"));
}

/// A server with no descriptors left waits a little before it accepts again,
/// rather than ask without rest: it answers those it has, and the next once it
/// may open them.
#[cfg(target_os = "linux")]
#[test]
fn a_server_with_no_descriptors_left_rests_between_its_tries() {
    let program = r#"
import std.console
import std.http

fn main(): !http.HttpError {
    var app = http.App()
    app.get("/", _ => http.Reply.text("hello"))
    let server = app.start()?
    console.eprintln(server.address())
    _ = console.readLine()
    server.stop()
}
"#;
    let dir = emptied("http_no_descriptors");
    std::fs::write(dir.join("main.to"), program).unwrap();
    let built =
        common::command(env!("CARGO_BIN_EXE_tondo")).args(["build", "main.to"]).current_dir(&dir).output().unwrap();
    assert!(built.status.success(), "{}", String::from_utf8_lossy(&built.stderr));
    let mut child = common::command("sh")
        .args(["-c", "ulimit -n 64 && exec ./main"])
        .current_dir(&dir)
        .stdin(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .unwrap();
    let mut address = String::new();
    BufReader::new(child.stderr.take().unwrap()).read_line(&mut address).unwrap();
    let connect = || {
        let stream = TcpStream::connect(address.trim()).unwrap();
        // Only a server that does not answer waits for this.
        stream.set_read_timeout(Some(Duration::from_secs(60))).unwrap();
        stream
    };
    let answers = |mut stream: &TcpStream| {
        stream.write_all(b"GET / HTTP/1.1\r\nhost: here\r\n\r\n").unwrap();
        let mut said = [0; 15];
        stream.read_exact(&mut said).unwrap();
        assert_eq!(&said, b"HTTP/1.1 200 OK");
    };
    // More than it may have open: the rest wait to be accepted.
    let held: Vec<TcpStream> = (0..80).map(|_| connect()).collect();
    answers(&held[0]);
    // Those under its limit: it may have others from who runs this test, as in CI.
    let descriptors = || {
        let all = std::fs::read_dir(format!("/proc/{}/fd", child.id())).unwrap();
        all.filter(|fd| fd.as_ref().unwrap().file_name().to_string_lossy().parse::<u32>().unwrap() < 64).count()
    };
    common::until("the server has no descriptors left", || (descriptors() == 64).then_some(()));
    // Its processor time, in hundredths of a second.
    let worked = || {
        let stat = std::fs::read_to_string(format!("/proc/{}/stat", child.id())).unwrap();
        let fields: Vec<&str> = stat.rsplit(')').next().unwrap().split_whitespace().collect();
        fields[11].parse::<u64>().unwrap() + fields[12].parse::<u64>().unwrap()
    };
    // The end of its start falls in the first second on a busy machine. One that asked
    // without rest would be over in each.
    let mut spent = 0;
    let rests = || {
        let before = worked();
        // Time is what is under test: what it works while it has nothing to do.
        std::thread::sleep(Duration::from_secs(1));
        spent = worked() - before;
        spent < 30
    };
    let seconds = std::iter::repeat_with(rests).take(10).position(|rests| rests);
    assert!(seconds.is_some(), "{spent} hundredths of a second of processor in one, and as many in nine before");
    answers(&held[1]);
    drop(held);
    answers(&connect());
    drop(child.stdin.take());
    assert!(child.wait().unwrap().success());
}
