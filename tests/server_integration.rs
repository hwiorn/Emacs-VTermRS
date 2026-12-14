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
