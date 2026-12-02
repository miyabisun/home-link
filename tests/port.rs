#[path = "support/scratch.rs"]
mod scratch;

use std::{
    io::{Read, Write},
    net::{TcpListener, TcpStream},
    process::{Child, Command, Stdio},
    thread,
    time::{Duration, Instant},
};

use scratch::Scratch;

struct Server(Child);

impl Drop for Server {
    fn drop(&mut self) {
        let _ = self.0.kill();
        let _ = self.0.wait();
    }
}

fn command() -> Command {
    let mut command = Command::new(env!("CARGO_BIN_EXE_home-link"));
    command
        .env_remove("PORT")
        .env("LOG_LEVEL", "off")
        .env("DATABASE_PATH", ":memory:");
    command
}

#[test]
fn port_selects_http_listener_and_legacy_address_is_ignored() {
    // An occupied legacy address makes accidental use of APP_BIND_ADDR observable.
    let legacy = TcpListener::bind("127.0.0.1:0").unwrap();
    for _ in 0..2 {
        let reservation = TcpListener::bind("127.0.0.1:0").unwrap();
        let address = reservation.local_addr().unwrap();
        drop(reservation);
        let mut command = command();

        let mut server = Server(
            command
                .env("PORT", address.port().to_string())
                .env("APP_BIND_ADDR", legacy.local_addr().unwrap().to_string())
                .stdout(Stdio::null())
                .spawn()
                .unwrap(),
        );
        let deadline = Instant::now() + Duration::from_secs(10);
        let mut stream = loop {
            assert!(
                server.0.try_wait().unwrap().is_none(),
                "server exited early"
            );
            if let Ok(stream) = TcpStream::connect(address) {
                break stream;
            }
            assert!(Instant::now() < deadline, "PORT listener did not start");
            thread::sleep(Duration::from_millis(20));
        };
        stream
            .set_read_timeout(Some(Duration::from_secs(2)))
            .unwrap();
        stream
            .write_all(b"GET /healthz HTTP/1.1\r\nHost: localhost\r\nConnection: close\r\n\r\n")
            .unwrap();
        let mut response = String::new();
        stream.read_to_string(&mut response).unwrap();
        assert!(response.starts_with("HTTP/1.1 200"), "{response}");
        assert!(response.ends_with("\r\n\r\nok\n"), "{response}");
    }
}

#[test]
fn invalid_port_fails_startup_with_an_explicit_error() {
    for port in [
        "",
        "0",
        "65536",
        "abc",
        "-1",
        "+3000",
        " 3000",
        "3000 ",
        "127.0.0.1:3000",
    ] {
        let mut command = command();

        let mut server = Server(
            command
                .env("PORT", port)
                .env("APP_BIND_ADDR", "invalid-legacy-address")
                .stdout(Stdio::null())
                .stderr(Stdio::piped())
                .spawn()
                .unwrap(),
        );
        let deadline = Instant::now() + Duration::from_secs(5);
        let status = loop {
            if let Some(status) = server.0.try_wait().unwrap() {
                break status;
            }
            assert!(
                Instant::now() < deadline,
                "invalid PORT {port:?} did not fail"
            );
            thread::sleep(Duration::from_millis(10));
        };
        assert!(!status.success(), "invalid PORT {port:?} succeeded");
        let mut error = String::new();
        server
            .0
            .stderr
            .take()
            .unwrap()
            .read_to_string(&mut error)
            .unwrap();
        assert!(error.contains("PORT"), "{port:?}: {error}");
    }
}

#[test]
fn startup_tells_the_meter_is_set_without_its_address() {
    let reservation = TcpListener::bind("127.0.0.1:0").unwrap();
    let port = reservation.local_addr().unwrap().port();
    drop(reservation);
    let mut server = Server(
        command()
            .env("PORT", port.to_string())
            .env("LOG_LEVEL", "info")
            .env("NO_COLOR", "1")
            .env("SWITCHBOT_METER_ADDRESS", "aa:bb:cc:dd:ee:01")
            .stdout(Stdio::piped())
            .spawn()
            .unwrap(),
    );
    let stdout = server.0.stdout.take().unwrap();
    let (lines, received) = std::sync::mpsc::channel();
    thread::spawn(move || {
        for line in std::io::BufRead::lines(std::io::BufReader::new(stdout)) {
            if lines.send(line.unwrap()).is_err() {
                break;
            }
        }
    });
    let mut logs = String::new();
    let deadline = Instant::now() + Duration::from_secs(10);
    while !logs.contains("SwitchBot meter") {
        let left = deadline.saturating_duration_since(Instant::now());
        let line = received.recv_timeout(left).expect("no meter line logged");
        logs.push_str(&line);
        logs.push('\n');
    }
    assert!(!logs.to_uppercase().contains("AA:BB:CC:DD:EE:01"), "{logs}");
}

#[test]
fn version_and_check_cli_flags_work_without_starting_server() {
    let version = command().arg("--version").output().unwrap();
    assert!(version.status.success(), "{version:?}");
    let out = String::from_utf8_lossy(&version.stdout);
    assert_eq!(
        out.trim(),
        format!("home-link {}", env!("CARGO_PKG_VERSION"))
    );

    let scratch = Scratch::new("cli-check");
    let valid = scratch.path().join("valid.yaml");
    std::fs::write(
        &valid,
        "aircon:\n  default:\n    cool_above: 25\n    cool_to: 25\n",
    )
    .unwrap();
    let ok = command().arg("--check").arg(&valid).output().unwrap();
    assert!(
        ok.status.success(),
        "{}",
        String::from_utf8_lossy(&ok.stderr)
    );

    let invalid = scratch.path().join("invalid.yaml");
    std::fs::write(&invalid, "unknown_key: 1\n").unwrap();
    let bad = command().arg("--check").arg(&invalid).output().unwrap();
    assert!(!bad.status.success(), "invalid config must fail --check");
    let err = String::from_utf8_lossy(&bad.stderr);
    assert!(err.contains("unknown_key"), "{err}");

    let missing = command()
        .arg("--check")
        .arg(scratch.path().join("does-not-exist.yaml"))
        .output()
        .unwrap();
    assert!(!missing.status.success(), "missing file must fail --check");
}

#[cfg(unix)]
#[test]
fn positional_config_file_loads_and_reloads_on_sighup() {
    let scratch = Scratch::new("sighup");
    let cfg_path = scratch.path().join("home-link.yaml");
    std::fs::write(&cfg_path, "scenes:\n  朝:\n    - door: unlock\n").unwrap();

    let reservation = TcpListener::bind("127.0.0.1:0").unwrap();
    let address = reservation.local_addr().unwrap();
    drop(reservation);

    let mut server = Server(
        command()
            .env("PORT", address.port().to_string())
            .arg(&cfg_path)
            .stdout(Stdio::null())
            .stderr(Stdio::piped())
            .spawn()
            .unwrap(),
    );

    let get_scenes = || -> Option<String> {
        let mut stream = TcpStream::connect(address).ok()?;
        stream.set_read_timeout(Some(Duration::from_secs(2))).ok()?;
        stream
            .write_all(b"GET /api/scenes HTTP/1.1\r\nHost: localhost\r\nConnection: close\r\n\r\n")
            .ok()?;
        let mut response = String::new();
        stream.read_to_string(&mut response).ok()?;
        Some(response)
    };

    let deadline = Instant::now() + Duration::from_secs(10);
    let initial = loop {
        assert!(
            server.0.try_wait().unwrap().is_none(),
            "server exited early"
        );
        if let Some(body) = get_scenes() {
            break body;
        }
        assert!(Instant::now() < deadline, "server did not start");
        thread::sleep(Duration::from_millis(20));
    };
    assert!(initial.contains("朝"), "{initial}");

    std::fs::write(&cfg_path, "scenes:\n  夜:\n    - door: lock\n").unwrap();
    let hup = Command::new("kill")
        .args(["-HUP", &server.0.id().to_string()])
        .status()
        .unwrap();
    assert!(hup.success(), "kill -HUP failed");

    let deadline = Instant::now() + Duration::from_secs(5);
    loop {
        if let Some(body) = get_scenes()
            && body.contains("夜")
        {
            break;
        }
        assert!(Instant::now() < deadline, "SIGHUP did not reload config");
        thread::sleep(Duration::from_millis(50));
    }
}
