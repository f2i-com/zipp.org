//! End-to-end CLI and live HTTP/1.1 server tests for `zipp rs`: a program
//! serves by calling `Router::serve` itself.
#![cfg(feature = "plugin-tests")]

use std::io::{Read, Write};
use std::net::{TcpListener, TcpStream};
use std::process::{Command, Stdio};
use std::time::{Duration, Instant};

fn find_free_port() -> u16 {
    TcpListener::bind("127.0.0.1:0")
        .expect("bind ephemeral port")
        .local_addr()
        .unwrap()
        .port()
}

/// A server the test started, which ends with the test, also a failed one.
struct Server(std::process::Child);
impl Drop for Server {
    fn drop(&mut self) {
        let _ = self.0.kill();
        let _ = self.0.wait();
    }
}

fn http_send(port: u16, req: &str) -> String {
    let mut stream = TcpStream::connect(("127.0.0.1", port)).expect("connect to zipp rs server");
    stream.set_read_timeout(Some(Duration::from_secs(60))).unwrap();
    stream.write_all(req.as_bytes()).unwrap();
    stream.flush().unwrap();
    let mut resp = String::new();
    stream.read_to_string(&mut resp).unwrap();
    resp
}

#[test]
fn cli_runs_rust_script_autodetects_rs_and_runs_tests() {
    let exe = env!("CARGO_BIN_EXE_zipp");
    let repo_root = std::path::Path::new(env!("CARGO_MANIFEST_DIR"))
        .parent()
        .unwrap()
        .parent()
        .unwrap();
    let hello = repo_root.join("examples/rust/hello.rs");

    // 1. `zipp rs examples/rust/hello.rs foo bar`
    let out1 = Command::new(exe)
        .args(["rs", hello.to_str().unwrap(), "foo", "bar"])
        .output()
        .expect("run zipp rs");
    assert!(
        out1.status.success(),
        "stderr:\n{}",
        String::from_utf8_lossy(&out1.stderr)
    );
    let s1 = String::from_utf8_lossy(&out1.stdout);
    assert!(s1.contains("Completed 2/3 tasks"), "{s1}");
    assert!(s1.contains("'runs' count = 2"), "{s1}");
    assert!(s1.contains("fib(25) = 75025"), "{s1}");
    assert!(s1.contains("\"foo\", \"bar\""), "{s1}");

    // 2. Direct auto-detection: `zipp examples/rust/hello.rs`
    let out2 = Command::new(exe)
        .arg(hello.to_str().unwrap())
        .output()
        .expect("run zipp hello.rs");
    assert!(out2.status.success());
    assert!(String::from_utf8_lossy(&out2.stdout).contains("fib(25) = 75025"));

    // 3. Built-in Rust test runner: `zipp rs --test examples/rust/hello.rs`
    let out3 = Command::new(exe)
        .args(["rs", "--test", hello.to_str().unwrap()])
        .output()
        .expect("run zipp rs --test");
    assert!(
        out3.status.success(),
        "stdout:\n{}\nstderr:\n{}",
        String::from_utf8_lossy(&out3.stdout),
        String::from_utf8_lossy(&out3.stderr)
    );
    let s3 = String::from_utf8_lossy(&out3.stdout);
    assert!(s3.contains("test test_fib ... ok"), "{s3}");
    assert!(s3.contains("test result: ok. 1 passed; 0 failed"), "{s3}");

    // 4. Bytecode inspection: `zipp rs --bc examples/rust/hello.rs`
    let out4 = Command::new(exe)
        .args(["rs", "--bc", hello.to_str().unwrap()])
        .output()
        .expect("run zipp rs --bc");
    assert!(out4.status.success());
    assert!(String::from_utf8_lossy(&out4.stdout).contains("__rs_fn_fib"));
}

/// The exit status is the one `cargo run` and `cargo test` give.
#[test]
fn cli_rust_programs_set_the_exit_status() {
    let dir = std::env::temp_dir().join(format!("zipp-rs-exit-{}", std::process::id()));
    std::fs::create_dir_all(&dir).unwrap();
    let file = dir.join("exit.rs");
    let run = |args: &[&str], src: &str| {
        std::fs::write(&file, src).unwrap();
        let out = Command::new(env!("CARGO_BIN_EXE_zipp"))
            .args(args)
            .arg(&file)
            .output()
            .expect("run zipp rs");
        (
            out.status.code(),
            String::from_utf8_lossy(&out.stdout).into_owned(),
            String::from_utf8_lossy(&out.stderr).into_owned(),
        )
    };
    let (code, out, _) = run(&["rs"], "fn main() { println!(\"a\"); std::process::exit(3); }");
    assert_eq!((code, out.trim()), (Some(3), "a"));
    let (code, _, err) = run(
        &["rs"],
        "fn main() -> Result<(), String> { let n: i32 = \"x\".parse().map_err(|e| format!(\"{e}\"))?; println!(\"{n}\"); Ok(()) }",
    );
    assert_eq!(code, Some(1), "{err}");
    assert!(err.contains("invalid digit found in string"), "{err}");
    let (code, _, err) = run(&["rs"], "fn main() { let v = vec![1]; let i = v.len(); println!(\"{}\", v[i]); }");
    assert_eq!(code, Some(101), "{err}");
    let (code, _, _) = run(&["rs"], "fn main() { println!(\"a\"); }");
    assert_eq!(code, Some(0));
    let tests = "#[test] fn good() {} #[test] fn bad() { assert_eq!(1, 2); }";
    assert_eq!(run(&["rs", "--test"], tests).0, Some(101));
    assert_eq!(run(&["rs", "--test"], "#[test] fn good() {}").0, Some(0));
    std::fs::remove_dir_all(&dir).unwrap();
}

/// Run a Rust program with `input` as its standard input.
fn run_with_input(name: &str, src: &str, args: &[&str], input: &str) -> String {
    let file = std::env::temp_dir().join(format!("zipp-rs-{name}-{}.rs", std::process::id()));
    std::fs::write(&file, src).unwrap();
    let mut child = Command::new(env!("CARGO_BIN_EXE_zipp"))
        .arg("rs")
        .arg(&file)
        .args(args)
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .expect("run zipp rs");
    child.stdin.take().unwrap().write_all(input.as_bytes()).unwrap();
    let out = child.wait_with_output().unwrap();
    std::fs::remove_file(&file).unwrap();
    assert!(out.status.success(), "{}", String::from_utf8_lossy(&out.stderr));
    String::from_utf8_lossy(&out.stdout).replace("\r\n", "\n")
}

/// The expected output is that of the program compiled by rustc.
#[test]
fn cli_rust_sockets_read_write_and_close() {
    let src = r#"
use std::io::{self, BufRead, BufReader, BufWriter, Read, Write};
use std::net::{Shutdown, TcpListener, TcpStream};
use std::time::Duration;

fn answer(stream: TcpStream) -> io::Result<usize> {
    let mut reader = BufReader::new(stream.try_clone()?);
    let mut first = String::new();
    reader.read_line(&mut first)?;
    let mut size = 0;
    for line in reader.by_ref().lines() {
        let line = line?;
        if line.is_empty() {
            break;
        }
        if let Some(n) = line.strip_prefix("Size: ") {
            size = n.parse().unwrap();
        }
    }
    let mut body = vec![0u8; size];
    reader.read_exact(&mut body)?;
    let mut out = BufWriter::new(&stream);
    write!(out, "{} {:?}\n", first.trim_end(), body)?;
    out.write_all(&[0, 255, 10])?;
    out.flush()?;
    Ok(size)
    // Both handles are closed here, which ends the client's reading.
}

struct Client {
    stream: TcpStream,
    name: &'static str,
}

fn main() -> io::Result<()> {
    let listener = TcpListener::bind("127.0.0.1:0")?;
    let addr = listener.local_addr()?;
    let mut client = TcpStream::connect(addr)?;
    client.set_nodelay(true)?;
    client.write_all(b"GET /x\r\nHost: a\r\nSize: 3\r\n\r\n\x01\xfe\x00")?;
    let (stream, _) = listener.accept()?;
    println!("{}", answer(stream)?);
    let mut all = Vec::new();
    client.read_to_end(&mut all)?;
    println!("{:?} {:?}", String::from_utf8_lossy(&all[..all.len() - 3]), &all[all.len() - 3..]);

    // A socket in a struct closes with the struct, and by `drop`.
    let one = Client { stream: TcpStream::connect(addr)?, name: "one" };
    let (mut peer, _) = listener.accept()?;
    (&one.stream).write_all(one.name.as_bytes())?;
    drop(one);
    let mut text = String::new();
    println!("{} {text:?}", peer.read_to_string(&mut text)?);
    println!("{text}");

    let mut two = TcpStream::connect(addr)?;
    let (mut peer, _) = listener.accept()?;
    peer.set_read_timeout(Some(Duration::from_millis(50)))?;
    println!("{}", peer.read(&mut [0u8; 4]).is_err());
    two.write_all("é".as_bytes())?;
    two.shutdown(Shutdown::Write)?;
    let mut buf = [0u8; 8];
    println!("{} {}", peer.read(&mut buf)?, peer.read(&mut buf)?);
    peer.write_all(b"last")?;
    drop(peer);
    let mut text = String::new();
    two.read_to_string(&mut text)?;
    println!("{text}");
    drop(listener);
    println!("{}", TcpStream::connect(addr).is_err());
    Ok(())
}
"#;
    let expected = r#"3
"GET /x [1, 254, 0]\n" [0, 255, 10]
3 "one"
one
true
2 0
last
true
"#;
    assert_eq!(run_with_input("net", src, &[], ""), expected);
}

#[test]
fn cli_rust_reads_standard_input_by_line_and_runs_commands() {
    let src = r#"
use std::io::{self, BufRead, BufWriter, Read, Write};
use std::process::Command;

fn main() {
    let args: Vec<String> = std::env::args().skip(1).collect();
    if args[0] == "child" {
        println!("{:?} {:?}", args, std::env::var("ZIPP_CHILD"));
        return;
    }
    let mut first = String::new();
    let size = io::stdin().read_line(&mut first).unwrap();
    let mut lines = io::stdin().lock().lines();
    let count: usize = lines.next().unwrap().unwrap().parse().unwrap();
    let mut sum = 0i64;
    for _ in 0..count {
        let line = lines.next().unwrap().unwrap();
        sum += line.split_whitespace().map(|x| x.parse::<i64>().unwrap()).sum::<i64>();
    }
    drop(lines);
    let mut rest = String::new();
    io::stdin().read_to_string(&mut rest).unwrap();
    let mut out = BufWriter::new(io::stdout().lock());
    writeln!(out, "{size} {first:?} {sum} {rest:?}").unwrap();
    out.flush().unwrap();
    drop(out);

    let child = Command::new(&args[0])
        .args(["rs", &args[1], "child", "a \"b\"", "\u{1}\u{c}é"])
        .env("ZIPP_CHILD", "x=1")
        .output()
        .unwrap();
    print!("{}", String::from_utf8_lossy(&child.stdout));
}
"#;
    let file = std::env::temp_dir().join(format!("zipp-rs-child-{}.rs", std::process::id()));
    std::fs::write(&file, src).unwrap();
    let args = [env!("CARGO_BIN_EXE_zipp"), file.to_str().unwrap()];
    let out = run_with_input("stdin", src, &args, "one\n2\n1 2\n-6\n\nend");
    std::fs::remove_file(&file).unwrap();
    assert_eq!(
        out,
        "4 \"one\\n\" -3 \"\\nend\"\n[\"child\", \"a \\\"b\\\"\", \"\\u{1}\\u{c}é\"] Ok(\"x=1\")\n"
    );
}

#[test]
fn cli_rust_http_server_serves_multifile_api() {
    let port = find_free_port();
    let exe = env!("CARGO_BIN_EXE_zipp");
    let repo_root = std::path::Path::new(env!("CARGO_MANIFEST_DIR"))
        .parent()
        .unwrap()
        .parent()
        .unwrap();
    let server = repo_root.join("examples/rust/backend_api/server.rs");

    let child = Server(
        Command::new(exe)
            .args(["rs", server.to_str().unwrap(), &format!("127.0.0.1:{port}")])
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .spawn()
            .expect("spawn zipp rs server.rs"),
    );

    let deadline = Instant::now() + Duration::from_secs(60);
    while Instant::now() < deadline {
        if TcpStream::connect(("127.0.0.1", port)).is_ok() {
            break;
        }
        std::thread::sleep(Duration::from_millis(50));
    }

    // 1. GET / -> HTML
    let r1 = http_send(port, "GET / HTTP/1.1\r\nHost: localhost\r\nConnection: close\r\n\r\n");
    assert!(r1.starts_with("HTTP/1.1 200 OK"), "r1:\n{r1}");
    assert!(r1.contains("<h1>ZIPP Rust Backend API</h1>"), "r1:\n{r1}");
    assert!(r1.contains("X-Runtime: ZIPP-Rust"), "r1:\n{r1}");

    // 2. GET /health -> JSON state
    let r2 = http_send(port, "GET /health HTTP/1.1\r\nHost: localhost\r\nConnection: close\r\n\r\n");
    assert!(r2.starts_with("HTTP/1.1 200 OK"), "r2:\n{r2}");
    assert!(r2.contains("\"status\":\"ok\""), "r2:\n{r2}");
    assert!(r2.contains("\"item_count\":2"), "r2:\n{r2}");

    // 3. GET /api/items/item-1 -> path param lookup
    let r3 = http_send(
        port,
        "GET /api/items/item-1 HTTP/1.1\r\nHost: localhost\r\nConnection: close\r\n\r\n",
    );
    assert!(r3.starts_with("HTTP/1.1 200 OK"), "r3:\n{r3}");
    assert!(r3.contains("\"name\":\"Widget\""), "r3:\n{r3}");

    // 4. POST /api/items -> 201 Created + the state change persists between requests
    let payload = r#"{"name":"Bolt","quantity":99}"#;
    let r4 = http_send(
        port,
        &format!(
            "POST /api/items HTTP/1.1\r\nHost: localhost\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{}",
            payload.len(),
            payload
        ),
    );
    assert!(r4.starts_with("HTTP/1.1 201 Created"), "r4:\n{r4}");
    assert!(r4.contains("\"name\":\"Bolt\""), "r4:\n{r4}");
    assert!(r4.contains("\"quantity\":99"), "r4:\n{r4}");

    // 5. GET /api/items -> now has 3 items
    let r5 = http_send(
        port,
        "GET /api/items HTTP/1.1\r\nHost: localhost\r\nConnection: close\r\n\r\n",
    );
    assert!(r5.starts_with("HTTP/1.1 200 OK"), "r5:\n{r5}");
    assert!(r5.contains("\"Bolt\""), "r5:\n{r5}");

    // 6. GET /api/items/nonexistent -> 404 Not Found
    let r6 = http_send(
        port,
        "GET /api/items/nonexistent HTTP/1.1\r\nHost: localhost\r\nConnection: close\r\n\r\n",
    );
    assert!(r6.starts_with("HTTP/1.1 404 Not Found"), "r6:\n{r6}");

    drop(child);
}

#[test]
fn cli_in_script_router_serve_and_stdin_mode() {
    let exe = env!("CARGO_BIN_EXE_zipp");

    // 1. Stdin execution via `zipp --lang=rs -`
    let mut stdin_child = Command::new(exe)
        .args(["--lang=rs", "-"])
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .expect("spawn zipp --lang=rs -");
    stdin_child
        .stdin
        .as_mut()
        .unwrap()
        .write_all(b"fn main() { println!(\"from-stdin:{}\", 6 * 7); }\n")
        .unwrap();
    let stdin_out = stdin_child.wait_with_output().unwrap();
    assert!(
        stdin_out.status.success(),
        "stderr:\n{}",
        String::from_utf8_lossy(&stdin_out.stderr)
    );
    assert_eq!(String::from_utf8_lossy(&stdin_out.stdout), "from-stdin:42\n");

    // 2. Direct in-script `Router::serve()` via `zipp rs examples/rust/backend_api/server.rs 127.0.0.1:<port>`
    let port = find_free_port();
    let repo_root = std::path::Path::new(env!("CARGO_MANIFEST_DIR"))
        .parent()
        .unwrap()
        .parent()
        .unwrap();
    let server = repo_root.join("examples/rust/backend_api/server.rs");

    let child = Server(
        Command::new(exe)
            .args(["rs", server.to_str().unwrap(), &format!("127.0.0.1:{port}")])
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .spawn()
            .expect("spawn direct zipp rs server.rs"),
    );

    let deadline = Instant::now() + Duration::from_secs(60);
    while Instant::now() < deadline {
        if TcpStream::connect(("127.0.0.1", port)).is_ok() {
            break;
        }
        std::thread::sleep(Duration::from_millis(50));
    }

    let r = http_send(
        port,
        "GET /health HTTP/1.1\r\nHost: localhost\r\nConnection: close\r\n\r\n",
    );
    assert!(r.starts_with("HTTP/1.1 200 OK"), "direct serve resp:\n{r}");
    assert!(r.contains("\"runtime\":\"zipp-rust\""), "direct serve resp:\n{r}");

    drop(child);
}

fn http_req(port: u16, method: &str, path: &str, token: Option<&str>, body: Option<&str>) -> String {
    let mut req = format!("{method} {path} HTTP/1.1\r\nHost: localhost\r\n");
    if let Some(tok) = token {
        req.push_str(&format!("Authorization: Bearer {tok}\r\n"));
    }
    if let Some(b) = body {
        req.push_str("Content-Type: application/json\r\n");
        req.push_str(&format!("Content-Length: {}\r\n", b.len()));
        req.push_str("Connection: close\r\n\r\n");
        req.push_str(b);
    } else {
        req.push_str("Connection: close\r\n\r\n");
    }
    http_send(port, &req)
}

fn extract_json_str(body: &str, key: &str) -> String {
    let pat = format!("\"{key}\":\"");
    let start = body
        .find(&pat)
        .unwrap_or_else(|| panic!("missing key `{key}` in:\n{body}"))
        + pat.len();
    let end = body[start..]
        .find('"')
        .unwrap_or_else(|| panic!("unterminated string for `{key}` in:\n{body}"));
    body[start..start + end].to_owned()
}

fn wait_for_port(port: u16) {
    let deadline = Instant::now() + Duration::from_secs(60);
    while Instant::now() < deadline {
        if TcpStream::connect(("127.0.0.1", port)).is_ok() {
            return;
        }
        std::thread::sleep(Duration::from_millis(50));
    }
    panic!("server did not start on port {port} in time");
}

#[test]
fn cli_full_cargo_issue_tracker_app_end_to_end_and_persistence() {
    let exe = env!("CARGO_BIN_EXE_zipp");
    let repo_root = std::path::Path::new(env!("CARGO_MANIFEST_DIR"))
        .parent()
        .unwrap()
        .parent()
        .unwrap();
    let app_dir = repo_root.join("examples/rust/issue_tracker");

    // 1. Run Cargo project unit & async tests directly via `zipp rs --test <dir>`
    let test_out = Command::new(exe)
        .args(["rs", "--test", app_dir.to_str().unwrap()])
        .output()
        .expect("run zipp rs --test on issue_tracker");
    assert!(
        test_out.status.success(),
        "stdout:\n{}\nstderr:\n{}",
        String::from_utf8_lossy(&test_out.stdout),
        String::from_utf8_lossy(&test_out.stderr)
    );
    let ts = String::from_utf8_lossy(&test_out.stdout);
    assert!(ts.contains("test result: ok. 3 passed; 0 failed"), "{ts}");

    // 2. Launch the full-stack Rust app on a temp persistence file
    let tmp_dir = std::env::temp_dir().join(format!("zipp_issue_tracker_e2e_{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&tmp_dir);
    std::fs::create_dir_all(&tmp_dir).unwrap();
    let data_file = tmp_dir.join("issues.json");

    let port1 = find_free_port();
    let child1 = Server(
        Command::new(exe)
            .args(["rs", app_dir.to_str().unwrap()])
            .env("BIND_ADDR", format!("127.0.0.1:{port1}"))
            .env("ISSUE_DATA_FILE", data_file.to_str().unwrap())
            .env("JWT_SECRET", "e2e-test-jwt-secret")
            .stdout(Stdio::null())
            .stderr(Stdio::piped())
            .spawn()
            .expect("spawn issue_tracker server #1"),
    );
    wait_for_port(port1);

    // Static UI + CSS + Middleware headers
    let r_idx = http_req(port1, "GET", "/", None, None);
    assert!(r_idx.starts_with("HTTP/1.1 200 OK"), "{r_idx}");
    assert!(r_idx.contains("text/html"), "{r_idx}");
    assert!(r_idx.contains("ZIPP Rust Issue Tracker"), "{r_idx}");
    assert!(r_idx.contains("X-Runtime: ZIPP-Rust"), "{r_idx}");
    assert!(r_idx.contains("X-Request-Id:"), "{r_idx}");

    let r_css = http_req(port1, "GET", "/static/style.css", None, None);
    assert!(r_css.starts_with("HTTP/1.1 200 OK"), "{r_css}");
    assert!(r_css.contains("text/css"), "{r_css}");
    assert!(r_css.contains("--accent"), "{r_css}");

    // Health check validates Cargo.toml env!("CARGO_PKG_NAME") & env!("CARGO_PKG_VERSION")
    let r_health = http_req(port1, "GET", "/api/health", None, None);
    assert!(r_health.starts_with("HTTP/1.1 200 OK"), "{r_health}");
    assert!(r_health.contains("\"service\":\"issue-tracker\""), "{r_health}");
    assert!(r_health.contains("\"version\":\"0.1.0\""), "{r_health}");

    // Unauthenticated POST /api/issues -> 401 Unauthorized
    let r_unauth = http_req(
        port1,
        "POST",
        "/api/issues",
        None,
        Some(r#"{"title":"Blocked"}"#),
    );
    assert!(r_unauth.starts_with("HTTP/1.1 401 Unauthorized"), "{r_unauth}");

    // Register user -> 201 Created, no passwordHash leaked!
    let r_reg = http_req(
        port1,
        "POST",
        "/api/auth/register",
        None,
        Some(r#"{"username":"alice","password":"s3cr3tPass"}"#),
    );
    assert!(r_reg.starts_with("HTTP/1.1 201 Created"), "{r_reg}");
    assert!(!r_reg.contains("passwordHash"), "leaked passwordHash!\n{r_reg}");
    assert!(!r_reg.contains("$zsha256$"), "leaked hash!\n{r_reg}");
    assert!(r_reg.contains("\"createdAt\":"), "{r_reg}");
    assert!(r_reg.contains("\"role\":\"admin\""), "{r_reg}");

    // Duplicate registration -> 409 Conflict
    let r_dup = http_req(
        port1,
        "POST",
        "/api/auth/register",
        None,
        Some(r#"{"username":"ALICE","password":"anotherPass"}"#),
    );
    assert!(r_dup.starts_with("HTTP/1.1 409 Conflict"), "{r_dup}");

    // Login -> 200 OK + HS256 JWT
    let r_login = http_req(
        port1,
        "POST",
        "/api/auth/login",
        None,
        Some(r#"{"username":"alice","password":"s3cr3tPass"}"#),
    );
    assert!(r_login.starts_with("HTTP/1.1 200 OK"), "{r_login}");
    let token = extract_json_str(&r_login, "token");
    assert_eq!(token.split('.').count(), 3, "expected JWT with 3 parts: {token}");

    // GET /api/auth/me with Bearer token
    let r_me = http_req(port1, "GET", "/api/auth/me", Some(&token), None);
    assert!(r_me.starts_with("HTTP/1.1 200 OK"), "{r_me}");
    assert!(r_me.contains("\"username\":\"alice\""), "{r_me}");

    // Create two issues
    let r_i1 = http_req(
        port1,
        "POST",
        "/api/issues",
        Some(&token),
        Some(r#"{"title":"Verify JIT loop speed","description":"Check fib(25)","priority":"high","labels":["vm","rust"]}"#),
    );
    assert!(r_i1.starts_with("HTTP/1.1 201 Created"), "{r_i1}");
    assert!(r_i1.contains("\"status\":\"open\""), "{r_i1}");
    assert!(r_i1.contains("\"priority\":\"high\""), "{r_i1}");

    let r_i2 = http_req(
        port1,
        "POST",
        "/api/issues",
        Some(&token),
        Some(r#"{"title":"Polish docs","priority":"low"}"#),
    );
    assert!(r_i2.starts_with("HTTP/1.1 201 Created"), "{r_i2}");

    // Search & filter
    let r_q = http_req(port1, "GET", "/api/issues?status=open&q=jit", None, None);
    assert!(r_q.starts_with("HTTP/1.1 200 OK"), "{r_q}");
    assert!(r_q.contains("Verify JIT loop speed"), "{r_q}");
    assert!(!r_q.contains("Polish docs"), "{r_q}");

    // State transitions via PATCH (`open -> in_progress -> closed`, then reject `closed -> in_progress`)
    let r_p1 = http_req(
        port1,
        "PATCH",
        "/api/issues/1",
        Some(&token),
        Some(r#"{"status":"in_progress"}"#),
    );
    assert!(r_p1.starts_with("HTTP/1.1 200 OK"), "{r_p1}");
    assert!(r_p1.contains("\"status\":\"in_progress\""), "{r_p1}");

    let r_p2 = http_req(
        port1,
        "PATCH",
        "/api/issues/1",
        Some(&token),
        Some(r#"{"status":"closed"}"#),
    );
    assert!(r_p2.starts_with("HTTP/1.1 200 OK"), "{r_p2}");
    assert!(r_p2.contains("\"status\":\"closed\""), "{r_p2}");

    let r_p_bad = http_req(
        port1,
        "PATCH",
        "/api/issues/1",
        Some(&token),
        Some(r#"{"status":"in_progress"}"#),
    );
    assert!(r_p_bad.starts_with("HTTP/1.1 400 Bad Request"), "{r_p_bad}");

    // Add comment & check stats & delete #2
    let r_c = http_req(
        port1,
        "POST",
        "/api/issues/1/comments",
        Some(&token),
        Some(r#"{"body":"Ship it!"}"#),
    );
    assert!(r_c.starts_with("HTTP/1.1 201 Created"), "{r_c}");
    assert!(r_c.contains("\"author\":\"alice\""), "{r_c}");

    let r_stats = http_req(port1, "GET", "/api/issues/stats", None, None);
    assert!(r_stats.starts_with("HTTP/1.1 200 OK"), "{r_stats}");
    assert!(r_stats.contains("\"total\":2"), "{r_stats}");
    assert!(r_stats.contains("\"open\":1"), "{r_stats}");
    assert!(r_stats.contains("\"closed\":1"), "{r_stats}");

    let r_del = http_req(port1, "DELETE", "/api/issues/2", Some(&token), None);
    assert!(r_del.starts_with("HTTP/1.1 204 No Content"), "{r_del}");

    drop(child1);

    // 3. Restart server pointing at the SAME data file and verify full persistence!
    let port2 = find_free_port();
    let child2 = Server(
        Command::new(exe)
            .args(["rs", app_dir.to_str().unwrap()])
            .env("BIND_ADDR", format!("127.0.0.1:{port2}"))
            .env("ISSUE_DATA_FILE", data_file.to_str().unwrap())
            .env("JWT_SECRET", "e2e-test-jwt-secret")
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .spawn()
            .expect("spawn issue_tracker server #2"),
    );
    wait_for_port(port2);

    let r_persist_issue = http_req(port2, "GET", "/api/issues/1", None, None);
    assert!(r_persist_issue.starts_with("HTTP/1.1 200 OK"), "{r_persist_issue}");
    assert!(r_persist_issue.contains("\"status\":\"closed\""), "{r_persist_issue}");
    assert!(r_persist_issue.contains("\"body\":\"Ship it!\""), "{r_persist_issue}");

    let r_persist_del = http_req(port2, "GET", "/api/issues/2", None, None);
    assert!(r_persist_del.starts_with("HTTP/1.1 404 Not Found"), "{r_persist_del}");

    let r_persist_login = http_req(
        port2,
        "POST",
        "/api/auth/login",
        None,
        Some(r#"{"username":"alice","password":"s3cr3tPass"}"#),
    );
    assert!(r_persist_login.starts_with("HTTP/1.1 200 OK"), "{r_persist_login}");

    drop(child2);
    let _ = std::fs::remove_dir_all(&tmp_dir);
}

#[test]
#[ignore = "the Rust plugin has no --serve, --workers or --watch: docs/RUST.md"]
fn cli_rust_serve_watch_and_direct_watch_hot_reload_on_edit() {
    let exe = env!("CARGO_BIN_EXE_zipp");
    let unique = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .unwrap()
        .as_nanos();
    let tmp_dir = std::env::temp_dir().join(format!("zipp_rs_watch_{unique}"));
    std::fs::create_dir_all(&tmp_dir).unwrap();

    // 1. Worker server hot-reload: `zipp rs --serve HOST:PORT --watch --workers 1 app.rs`
    let app_rs = tmp_dir.join("app.rs");
    let v1 = r#"
use zipp_http::{Router, Response};
pub fn router() -> Router {
    Router::new().get("/version", |_req| Response::text("v1"))
}
"#;
    let v2 = r#"
use zipp_http::{Router, Response};
pub fn router() -> Router {
    Router::new().get("/version", |_req| Response::text("v2-reloaded"))
}
"#;
    std::fs::write(&app_rs, v1).unwrap();

    let port = find_free_port();
    let child = Server(
        Command::new(exe)
            .args([
                "rs",
                "--serve",
                &format!("127.0.0.1:{port}"),
                "--watch",
                "--workers",
                "1",
                app_rs.to_str().unwrap(),
            ])
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .spawn()
            .expect("spawn zipp rs --serve --watch"),
    );
    wait_for_port(port);

    let r1 = http_req(port, "GET", "/version", None, None);
    assert!(r1.starts_with("HTTP/1.1 200 OK"), "r1:\n{r1}");
    assert!(r1.ends_with("v1"), "r1:\n{r1}");

    // Edit the `.rs` file in-place without restarting `zipp` — ensure mtime advances.
    std::thread::sleep(Duration::from_millis(50));
    std::fs::write(&app_rs, v2).unwrap();

    let deadline = Instant::now() + Duration::from_secs(60);
    let mut saw_v2 = false;
    while Instant::now() < deadline {
        let r = http_req(port, "GET", "/version", None, None);
        if r.ends_with("v2-reloaded") {
            saw_v2 = true;
            break;
        }
        std::thread::sleep(Duration::from_millis(120));
    }
    drop(child);
    assert!(saw_v2, "zipp rs --serve --watch did not hot-reload on .rs edit");

    // 2. Direct script watch: `zipp rs --watch script.rs` writes marker file on every edit.
    let marker = tmp_dir.join("marker.txt");
    let script_rs = tmp_dir.join("script.rs");
    let s1 = format!(
        "fn main() {{ std::fs::write({:?}, \"run-v1\").unwrap(); }}\n",
        marker.to_str().unwrap()
    );
    let s2 = format!(
        "fn main() {{ std::fs::write({:?}, \"run-v2\").unwrap(); }}\n",
        marker.to_str().unwrap()
    );
    std::fs::write(&script_rs, &s1).unwrap();

    let watcher = Server(
        Command::new(exe)
            .args(["rs", "--watch", script_rs.to_str().unwrap()])
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .spawn()
            .expect("spawn zipp rs --watch"),
    );

    let deadline1 = Instant::now() + Duration::from_secs(60);
    while Instant::now() < deadline1 {
        if std::fs::read_to_string(&marker).ok().as_deref() == Some("run-v1") {
            break;
        }
        std::thread::sleep(Duration::from_millis(80));
    }
    assert_eq!(
        std::fs::read_to_string(&marker).ok().as_deref(),
        Some("run-v1"),
        "initial zipp rs --watch run did not execute"
    );

    std::thread::sleep(Duration::from_millis(100));
    std::fs::write(&script_rs, &s2).unwrap();

    let deadline2 = Instant::now() + Duration::from_secs(60);
    let mut reloaded = false;
    while Instant::now() < deadline2 {
        if std::fs::read_to_string(&marker).ok().as_deref() == Some("run-v2") {
            reloaded = true;
            break;
        }
        std::thread::sleep(Duration::from_millis(100));
    }
    drop(watcher);
    let _ = std::fs::remove_dir_all(&tmp_dir);
    assert!(reloaded, "zipp rs --watch did not re-run script after .rs edit");
}
