#![cfg(unix)]

use serde::{Deserialize, Serialize};
use std::collections::HashMap;
use std::io::{BufRead, BufReader, Write};
use std::os::unix::net::UnixStream;
use std::path::PathBuf;
use std::process::{Child, Command, Stdio};
use std::thread;
use std::time::Duration;

#[derive(Debug, Serialize, Deserialize)]
#[serde(tag = "type")]
enum ClientMessage {
    Create {
        name: Option<String>,
        shell: String,
        args: Vec<String>,
        cwd: String,
        env: HashMap<String, String>,
        rows: u16,
        cols: u16,
    },
    Attach {
        session_id: String,
        force: bool,
    },
    AttachBinary {
        session_id: String,
        force: bool,
    },
    Detach {
        session_id: String,
    },
    Input {
        session_id: String,
        data: Vec<u8>,
    },
    Resize {
        session_id: String,
        rows: u16,
        cols: u16,
    },
    List,
    Kill {
        session_id: String,
    },
    Ping,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
struct SessionInfo {
    id: String,
    name: Option<String>,
    shell: String,
    cwd: String,
    created: String,
    last_attached: Option<String>,
    attached_clients: usize,
    alive: bool,
}

#[derive(Debug, Serialize, Deserialize, Clone)]
#[serde(tag = "type")]
enum ServerMessage {
    Created {
        session_id: String,
    },
    Attached {
        session_id: String,
        rows: u16,
        cols: u16,
    },
    Output {
        data: Vec<u8>,
    },
    Frame {
        frame: serde_json::Value,
        events: Vec<serde_json::Value>,
    },
    SessionExit {
        session_id: String,
    },
    Sessions {
        sessions: Vec<SessionInfo>,
    },
    Error {
        code: String,
        message: String,
    },
    Ok,
    InputAck {
        #[serde(default)]
        seq: Option<u64>,
    },
    Pong,
}

struct TestServer {
    process: Child,
    socket_path: PathBuf,
    temp_dir: PathBuf,
}

impl TestServer {
    fn start() -> Self {
        static TEST_SEQ: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(1);
        let seq = TEST_SEQ.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
        let username = std::env::var("USER").unwrap_or_else(|_| "test".to_string());
        let temp_dir = std::env::temp_dir().join(format!(
            "vtermrs-itest-{}-{}",
            std::process::id(),
            seq
        ));
        std::fs::create_dir_all(&temp_dir).expect("Failed to create isolated test temp_dir");
        let socket_path = temp_dir.join(format!("vtermrs-{}.sock", username));

        let binary_path = PathBuf::from(env!("CARGO_BIN_EXE_vtermrs"));

        let process = Command::new(&binary_path)
            .arg("server")
            .env("TMPDIR", &temp_dir)
            .env("VTERMRS_SOCKET_DIR", &temp_dir)
            .stdout(Stdio::null())
            .stderr(Stdio::piped())
            .spawn()
            .expect("Failed to start vtermrs server");

        for _ in 0..50 {
            thread::sleep(Duration::from_millis(100));
            if socket_path.exists() {
                if let Ok(mut stream) = UnixStream::connect(&socket_path) {
                    stream.set_read_timeout(Some(Duration::from_secs(1))).ok();
                    stream.set_write_timeout(Some(Duration::from_secs(1))).ok();

                    let msg = serde_json::to_string(&ClientMessage::Ping).unwrap();
                    if stream.write_all(msg.as_bytes()).is_ok()
                        && stream.write_all(b"\n").is_ok()
                        && stream.flush().is_ok()
                    {
                        let mut reader = BufReader::new(stream);
                        let mut line = String::new();
                        if reader.read_line(&mut line).is_ok() {
                            if let Ok(ServerMessage::Pong) = serde_json::from_str(&line) {
                                return Self {
                                    process,
                                    socket_path,
                                    temp_dir,
                                };
                            }
                        }
                    }
                }
            }
        }

        panic!("Server failed to start within 5 seconds");
    }

    fn connect(&self) -> TestClient {
        TestClient::new(&self.socket_path)
    }
}

impl Drop for TestServer {
    fn drop(&mut self) {
        self.process.kill().ok();
        self.process.wait().ok();
        std::fs::remove_file(&self.socket_path).ok();
        std::fs::remove_dir_all(&self.temp_dir).ok();
    }
}

struct TestClient {
    stream: UnixStream,
    reader: BufReader<UnixStream>,
}

impl TestClient {
    fn new(socket_path: &PathBuf) -> Self {
        let stream = UnixStream::connect(socket_path).expect("Failed to connect to server");
        stream.set_read_timeout(Some(Duration::from_secs(5))).ok();
        stream.set_write_timeout(Some(Duration::from_secs(5))).ok();
        let reader = BufReader::new(stream.try_clone().unwrap());
        Self { stream, reader }
    }

    fn read_message(&mut self) -> ServerMessage {
        let mut line = String::new();
        self.reader.read_line(&mut line).unwrap();
        serde_json::from_str(&line).expect("Failed to parse server response")
    }

    fn send(&mut self, msg: &ClientMessage) -> ServerMessage {
        let json = serde_json::to_string(msg).unwrap();
        self.stream.write_all(json.as_bytes()).unwrap();
        self.stream.write_all(b"\n").unwrap();
        self.stream.flush().unwrap();

        loop {
            let mut line = String::new();
            self.reader.read_line(&mut line).unwrap();
            let parsed: ServerMessage =
                serde_json::from_str(&line).expect("Failed to parse server response");
            match parsed {
                ServerMessage::Frame { .. } | ServerMessage::Output { .. } => continue,
                other => return other,
            }
        }
    }
}

#[test]
fn test_server_ping_pong() {
    let server = TestServer::start();
    let mut client = server.connect();

    let response = client.send(&ClientMessage::Ping);
    assert!(matches!(response, ServerMessage::Pong));
}

#[test]
fn test_server_list_empty() {
    let server = TestServer::start();
    let mut client = server.connect();

    let response = client.send(&ClientMessage::List);
    match response {
        ServerMessage::Sessions { sessions } => {
            assert!(sessions.is_empty());
        }
        _ => panic!("Expected Sessions response"),
    }
}

#[test]
fn test_server_create_session() {
    let server = TestServer::start();
    let mut client = server.connect();

    let response = client.send(&ClientMessage::Create {
        name: Some("test-session".to_string()),
        shell: "/bin/sh".to_string(),
        args: vec![],
        cwd: "/tmp".to_string(),
        env: HashMap::new(),
        rows: 24,
        cols: 80,
    });

    match response {
        ServerMessage::Created { session_id } => {
            assert!(!session_id.is_empty());
        }
        ServerMessage::Error { code, message } => {
            panic!("Failed to create session: {} - {}", code, message);
        }
        _ => panic!("Expected Created response"),
    }
}

#[test]
fn test_server_create_and_list() {
    let server = TestServer::start();
    let mut client = server.connect();

    let create_response = client.send(&ClientMessage::Create {
        name: Some("list-test".to_string()),
        shell: "/bin/sh".to_string(),
        args: vec![],
        cwd: "/tmp".to_string(),
        env: HashMap::new(),
        rows: 24,
        cols: 80,
    });

    let session_id = match create_response {
        ServerMessage::Created { session_id } => session_id,
        _ => panic!("Expected Created response"),
    };

    thread::sleep(Duration::from_millis(100));

    let list_response = client.send(&ClientMessage::List);
    match list_response {
        ServerMessage::Sessions { sessions } => {
            assert_eq!(sessions.len(), 1);
            assert_eq!(sessions[0].id, session_id);
            assert_eq!(sessions[0].name, Some("list-test".to_string()));
            assert!(sessions[0].alive);
        }
        _ => panic!("Expected Sessions response"),
    }
}

#[test]
fn test_server_attach_detach() {
    let server = TestServer::start();
    let mut client = server.connect();

    let create_response = client.send(&ClientMessage::Create {
        name: None,
        shell: "/bin/sh".to_string(),
        args: vec![],
        cwd: "/tmp".to_string(),
        env: HashMap::new(),
        rows: 24,
        cols: 80,
    });

    let session_id = match create_response {
        ServerMessage::Created { session_id } => session_id,
        _ => panic!("Expected Created response"),
    };

    let attach_response = client.send(&ClientMessage::Attach {
        session_id: session_id.clone(),
        force: false,
    });

    match attach_response {
        ServerMessage::Attached {
            session_id: attached_id,
            rows,
            cols,
        } => {
            assert_eq!(attached_id, session_id);
            assert_eq!(rows, 24);
            assert_eq!(cols, 80);
        }
        _ => panic!("Expected Attached response"),
    }

    let detach_response = client.send(&ClientMessage::Detach {
        session_id: session_id.clone(),
    });

    assert!(matches!(detach_response, ServerMessage::Ok));
}

#[test]
fn test_server_kill_session() {
    let server = TestServer::start();
    let mut client = server.connect();

    let create_response = client.send(&ClientMessage::Create {
        name: Some("kill-test".to_string()),
        shell: "/bin/sh".to_string(),
        args: vec![],
        cwd: "/tmp".to_string(),
        env: HashMap::new(),
        rows: 24,
        cols: 80,
    });

    let session_id = match create_response {
        ServerMessage::Created { session_id } => session_id,
        _ => panic!("Expected Created response"),
    };

    let kill_response = client.send(&ClientMessage::Kill {
        session_id: session_id.clone(),
    });

    assert!(matches!(kill_response, ServerMessage::Ok));

    let list_response = client.send(&ClientMessage::List);
    match list_response {
        ServerMessage::Sessions { sessions } => {
            assert!(sessions.is_empty());
        }
        _ => panic!("Expected Sessions response"),
    }
}

#[test]
fn test_server_input() {
    let server = TestServer::start();
    let mut client = server.connect();

    let create_response = client.send(&ClientMessage::Create {
        name: None,
        shell: "/bin/sh".to_string(),
        args: vec![],
        cwd: "/tmp".to_string(),
        env: HashMap::new(),
        rows: 24,
        cols: 80,
    });

    let session_id = match create_response {
        ServerMessage::Created { session_id } => session_id,
        _ => panic!("Expected Created response"),
    };

    let input_response = client.send(&ClientMessage::Input {
        session_id: session_id.clone(),
        data: b"echo hello\n".to_vec(),
    });

    assert!(matches!(
        input_response,
        ServerMessage::Ok | ServerMessage::InputAck { .. }
    ));
}

#[test]
fn test_server_resize() {
    let server = TestServer::start();
    let mut client = server.connect();

    let create_response = client.send(&ClientMessage::Create {
        name: None,
        shell: "/bin/sh".to_string(),
        args: vec![],
        cwd: "/tmp".to_string(),
        env: HashMap::new(),
        rows: 24,
        cols: 80,
    });

    let session_id = match create_response {
        ServerMessage::Created { session_id } => session_id,
        _ => panic!("Expected Created response"),
    };

    let resize_response = client.send(&ClientMessage::Resize {
        session_id: session_id.clone(),
        rows: 40,
        cols: 120,
    });

    assert!(matches!(resize_response, ServerMessage::Ok));
}

#[test]
fn test_server_duplicate_name_error() {
    let server = TestServer::start();
    let mut client = server.connect();

    let _ = client.send(&ClientMessage::Create {
        name: Some("duplicate".to_string()),
        shell: "/bin/sh".to_string(),
        args: vec![],
        cwd: "/tmp".to_string(),
        env: HashMap::new(),
        rows: 24,
        cols: 80,
    });

    let response = client.send(&ClientMessage::Create {
        name: Some("duplicate".to_string()),
        shell: "/bin/sh".to_string(),
        args: vec![],
        cwd: "/tmp".to_string(),
        env: HashMap::new(),
        rows: 24,
        cols: 80,
    });

    match response {
        ServerMessage::Error { code, .. } => {
            assert_eq!(code, "NAME_EXISTS");
        }
        _ => panic!("Expected Error response"),
    }
}

#[test]
fn test_server_session_not_found() {
    let server = TestServer::start();
    let mut client = server.connect();

    let response = client.send(&ClientMessage::Kill {
        session_id: "nonexistent".to_string(),
    });

    match response {
        ServerMessage::Error { code, .. } => {
            assert_eq!(code, "SESSION_NOT_FOUND");
        }
        _ => panic!("Expected Error response"),
    }
}

#[test]
fn test_server_multiple_clients() {
    let server = TestServer::start();
    let mut client1 = server.connect();
    let mut client2 = server.connect();

    let create_response = client1.send(&ClientMessage::Create {
        name: Some("multi-client".to_string()),
        shell: "/bin/sh".to_string(),
        args: vec![],
        cwd: "/tmp".to_string(),
        env: HashMap::new(),
        rows: 24,
        cols: 80,
    });

    let session_id = match create_response {
        ServerMessage::Created { session_id } => session_id,
        _ => panic!("Expected Created response"),
    };

    let attach1 = client1.send(&ClientMessage::Attach {
        session_id: session_id.clone(),
        force: false,
    });
    assert!(matches!(attach1, ServerMessage::Attached { .. }));
    assert!(matches!(client1.read_message(), ServerMessage::Frame { .. }));

    let attach2 = client2.send(&ClientMessage::Attach {
        session_id: session_id.clone(),
        force: false,
    });
    assert!(matches!(attach2, ServerMessage::Attached { .. }));
    assert!(matches!(client2.read_message(), ServerMessage::Frame { .. }));

    let list_response = client1.send(&ClientMessage::List);
    match list_response {
        ServerMessage::Sessions { sessions } => {
            assert_eq!(sessions[0].attached_clients, 2);
        }
        _ => panic!("Expected Sessions response"),
    }
}

#[test]
fn test_server_attach_binary() {
    let server = TestServer::start();
    let mut client = server.connect();

    let create_response = client.send(&ClientMessage::Create {
        name: Some("binary-test".to_string()),
        shell: "/bin/sh".to_string(),
        args: vec![],
        cwd: "/tmp".to_string(),
        env: HashMap::new(),
        rows: 24,
        cols: 80,
    });

    let session_id = match create_response {
        ServerMessage::Created { session_id } => session_id,
        _ => panic!("Expected Created response"),
    };

    let attach_response = client.send(&ClientMessage::AttachBinary {
        session_id: session_id.clone(),
        force: false,
    });

    match attach_response {
        ServerMessage::Attached {
            session_id: attached_id,
            rows,
            cols,
        } => {
            assert_eq!(attached_id, session_id);
            assert_eq!(rows, 24);
            assert_eq!(cols, 80);
        }
        _ => panic!("Expected Attached response, got {:?}", attach_response),
    }
}

/// Update the row texts in SCREEN from a full or diff frame.
fn apply_frame(screen: &mut HashMap<u64, String>, frame: &serde_json::Value) {
    for row in frame["r"].as_array().expect("rows") {
        let text = row["c"]
            .as_array()
            .expect("cells")
            .iter()
            .filter_map(|cell| cell["c"].as_str())
            .collect();
        screen.insert(row["i"].as_u64().expect("row index"), text);
    }
}

fn attach_shell(server: &TestServer) -> (TestClient, String) {
    let mut client = server.connect();
    let created = client.send(&ClientMessage::Create {
        name: None,
        shell: "/bin/sh".to_string(),
        args: vec![],
        cwd: "/tmp".to_string(),
        env: HashMap::from([("PS1".to_string(), "$ ".to_string())]),
        rows: 24,
        cols: 80,
    });
    let ServerMessage::Created { session_id } = created else {
        panic!("Expected Created, got {created:?}");
    };
    let attached = client.send(&ClientMessage::Attach {
        session_id: session_id.clone(),
        force: false,
    });
    assert!(matches!(attached, ServerMessage::Attached { .. }), "{attached:?}");
    (client, session_id)
}

fn write_input(client: &mut TestClient, session_id: &str, text: &str) {
    let msg = serde_json::to_string(&ClientMessage::Input {
        session_id: session_id.to_string(),
        data: text.as_bytes().to_vec(),
    })
    .unwrap();
    client.stream.write_all(msg.as_bytes()).unwrap();
    client.stream.write_all(b"\n").unwrap();
}

/// Read frames until the screen contains `needle`; returns the frame count.
fn read_until(client: &mut TestClient, needle: &str) -> usize {
    let mut screen = HashMap::new();
    let mut frames = 0;
    loop {
        let mut line = String::new();
        let n = client
            .reader
            .read_line(&mut line)
            .unwrap_or_else(|e| panic!("no {needle:?} after {frames} frames: {e}"));
        assert!(n > 0, "server closed the connection after {frames} frames");
        if let ServerMessage::Frame { frame, .. } =
            serde_json::from_str(&line).expect("complete JSON line")
        {
            frames += 1;
            apply_frame(&mut screen, &frame);
            if screen.values().any(|row| row.contains(needle)) {
                return frames;
            }
        }
    }
}

#[test]
fn test_stalled_client_stays_connected_and_catches_up() {
    let server = TestServer::start();
    let (mut client, session_id) = attach_shell(&server);
    // Far more output than the socket holds, while the client reads nothing.
    write_input(&mut client, &session_id, "seq 1 20000; echo EN''D_MARK\n");
    thread::sleep(Duration::from_millis(2500));
    read_until(&mut client, "END_MARK");
    write_input(&mut client, &session_id, "echo STILL''_ALIVE\n");
    read_until(&mut client, "STILL_ALIVE");
}

#[test]
fn test_stalled_client_gets_final_screen_before_exit() {
    let server = TestServer::start();
    let (mut client, session_id) = attach_shell(&server);
    write_input(&mut client, &session_id, "seq 1 20000; echo LAST''_LINE; exit\n");
    thread::sleep(Duration::from_millis(2500));
    let mut screen = HashMap::new();
    loop {
        let mut line = String::new();
        assert!(client.reader.read_line(&mut line).unwrap() > 0, "closed without SessionExit");
        match serde_json::from_str(&line).unwrap() {
            ServerMessage::Frame { frame, .. } => apply_frame(&mut screen, &frame),
            ServerMessage::SessionExit { .. } => break,
            _ => {}
        }
    }
    assert!(screen.values().any(|row| row.contains("LAST_LINE")), "{screen:?}");
}

#[test]
fn test_stalled_client_does_not_block_others() {
    let server = TestServer::start();
    let (mut stalled, session_id) = attach_shell(&server);
    let mut other = server.connect();
    let attached = other.send(&ClientMessage::Attach {
        session_id: session_id.clone(),
        force: false,
    });
    assert!(matches!(attached, ServerMessage::Attached { .. }), "{attached:?}");
    write_input(&mut stalled, &session_id, "seq 1 3000; echo EN''D_MARK\n");
    let start = std::time::Instant::now();
    read_until(&mut other, "END_MARK");
    assert!(start.elapsed() < Duration::from_secs(4), "{:?}", start.elapsed());
    read_until(&mut stalled, "END_MARK");
}

#[test]
fn test_cli_detach_restores_host_terminal_modes() {
    use portable_pty::{native_pty_system, CommandBuilder, PtySize};
    use std::io::Read;

    let server = TestServer::start();
    let (mut client, session_id) = attach_shell(&server);
    let pty = native_pty_system()
        .openpty(PtySize { rows: 24, cols: 80, pixel_width: 0, pixel_height: 0 })
        .unwrap();
    let mut cmd = CommandBuilder::new(env!("CARGO_BIN_EXE_vtermrs"));
    cmd.args(["attach", &session_id]);
    cmd.env("TMPDIR", &server.temp_dir);
    cmd.env("VTERMRS_SOCKET_DIR", &server.temp_dir);
    let mut cli = pty.slave.spawn_command(cmd).unwrap();
    drop(pty.slave);

    let seen = std::sync::Arc::new(std::sync::Mutex::new(Vec::<u8>::new()));
    let sink = std::sync::Arc::clone(&seen);
    let mut reader = pty.master.try_clone_reader().unwrap();
    let pump = thread::spawn(move || {
        let mut buf = [0u8; 4096];
        while let Ok(n) = reader.read(&mut buf) {
            if n == 0 {
                break;
            }
            sink.lock().unwrap().extend_from_slice(&buf[..n]);
        }
    });
    let wait_for = |needle: &str| {
        for _ in 0..100 {
            if String::from_utf8_lossy(&seen.lock().unwrap()).contains(needle) {
                return;
            }
            thread::sleep(Duration::from_millis(50));
        }
        panic!("no {needle:?} in {:?}", String::from_utf8_lossy(&seen.lock().unwrap()));
    };

    wait_for("$ ");
    write_input(
        &mut client,
        &session_id,
        "printf '\\033[?1049h\\033[?1003h\\033[?1006h\\033[?2004h\\033[?25lIN''_TUI'\n",
    );
    wait_for("IN_TUI");
    let mut keys = pty.master.take_writer().unwrap();
    keys.write_all(b"\x02d").unwrap();
    keys.flush().unwrap();
    wait_for("Detached from session");
    cli.wait().unwrap();
    pump.join().unwrap();

    let output = String::from_utf8_lossy(&seen.lock().unwrap()).into_owned();
    let after = &output[output.rfind("IN_TUI").unwrap()..];
    let message = after.find("Detached from session").unwrap();
    for reset in ["\x1b[?1003l", "\x1b[?1006l", "\x1b[?2004l", "\x1b[?1047l", "\x1b[?25h"] {
        let at = after.find(reset).unwrap_or_else(|| panic!("no {reset:?} in {after:?}"));
        assert!(at < message, "{reset:?} must precede the detach message");
    }

    // Replayed on a terminal, the resets must not move the cursor: the message
    // belongs below the text that was on screen, not over its first row.
    use emacs_vtermrs::backend::{wezterm::WeztermBackend, VtBackend};
    let resets = &after[after.find("\x1b[?1000l").unwrap()..];
    let mut screen = WeztermBackend::new(24, 80).unwrap();
    screen.process_input(b"a\r\nb\r\nc").unwrap();
    screen.process_input(resets.as_bytes()).unwrap();
    let row = |r: u16| -> String {
        screen.get_screen_line(r).iter().map(|c| c.char()).collect()
    };
    assert!(row(0).starts_with('a') && row(2).starts_with('c'), "{:?}", row(0));
    assert!(row(3).starts_with("[vtermrs] Detached"), "{:?}", row(3));
}

/// Create a shell with an exit policy and attach to it.
fn start_shell(server: &TestServer, policy: &str) -> (TestClient, String) {
    let mut client = server.connect();
    let create = format!(
        r#"{{"type":"Create","shell":"/bin/sh","args":[],"cwd":"/tmp","env":{{}},"rows":24,"cols":80,{policy}}}"#
    );
    client.stream.write_all(create.as_bytes()).unwrap();
    client.stream.write_all(b"\n").unwrap();
    let ServerMessage::Created { session_id } = client.read_message() else {
        panic!("Expected Created");
    };
    client.send(&ClientMessage::Attach {
        session_id: session_id.clone(),
        force: false,
    });
    (client, session_id)
}

/// Like `start_shell`, but let the shell exit and read SessionExit.
fn exited_shell(server: &TestServer, policy: &str) -> (TestClient, String) {
    let (mut client, session_id) = start_shell(server, policy);
    write_input(&mut client, &session_id, "echo last-$((40+2)); exit\n");
    read_exit(&mut client);
    (client, session_id)
}

fn read_exit(client: &mut TestClient) {
    while !matches!(client.read_message(), ServerMessage::SessionExit { .. }) {}
}

fn session_listed(server: &TestServer, session_id: &str) -> bool {
    match server.connect().send(&ClientMessage::List) {
        ServerMessage::Sessions { sessions } => sessions.iter().any(|s| s.id == session_id),
        other => panic!("Expected Sessions, got {other:?}"),
    }
}

fn wait_until_gone(server: &TestServer, session_id: &str) {
    let deadline = std::time::Instant::now() + Duration::from_secs(20);
    while session_listed(server, session_id) {
        assert!(
            std::time::Instant::now() < deadline,
            "session was not removed"
        );
        std::thread::sleep(Duration::from_millis(100));
    }
}

#[test]
fn test_exit_policy_destroy_removes_session() {
    let server = TestServer::start();
    let (client, session_id) = exited_shell(&server, r#""on_exit":"destroy""#);
    drop(client);
    wait_until_gone(&server, &session_id);
}

#[test]
fn test_exit_policy_review_keeps_last_screen_until_timeout() {
    let server = TestServer::start();
    let started = std::time::Instant::now();
    let (client, session_id) = exited_shell(&server, r#""on_exit":"review","review_secs":4"#);
    drop(client);

    let mut late = server.connect();
    let attached = late.send(&ClientMessage::Attach {
        session_id: session_id.clone(),
        force: false,
    });
    assert!(
        matches!(attached, ServerMessage::Attached { .. }),
        "{attached:?}"
    );
    read_until(&mut late, "last-42");
    read_exit(&mut late);
    drop(late);

    wait_until_gone(&server, &session_id);
    assert!(started.elapsed() >= Duration::from_secs(3));
}

#[test]
fn test_exit_policy_until_detach_keeps_session_while_attached() {
    let server = TestServer::start();
    let (client, session_id) = exited_shell(&server, r#""on_exit":"until-detach""#);
    std::thread::sleep(Duration::from_millis(500));
    assert!(session_listed(&server, &session_id));
    drop(client);
    wait_until_gone(&server, &session_id);
}

#[test]
fn test_exit_policy_until_detach_waits_for_a_first_viewer() {
    let server = TestServer::start();
    let (mut client, session_id) = start_shell(&server, r#""on_exit":"until-detach""#);
    write_input(&mut client, &session_id, "sleep 1; echo last-$((40+2)); exit\n");
    drop(client);
    std::thread::sleep(Duration::from_millis(2500));
    assert!(session_listed(&server, &session_id));

    let mut late = server.connect();
    late.send(&ClientMessage::Attach {
        session_id: session_id.clone(),
        force: false,
    });
    read_until(&mut late, "last-42");
    read_exit(&mut late);
    assert!(session_listed(&server, &session_id));
    drop(late);
    wait_until_gone(&server, &session_id);
}
