//! Exercise the binary's actual bind order without starting any background services.
use std::net::TcpListener;
use std::os::unix::net::{UnixListener, UnixStream};
use std::process::Command;

#[test]
fn alternate_port_cannot_steal_data_directory_or_touch_socket_path() {
    let root = std::env::temp_dir().join(format!("rf-owner-{}", uuid::Uuid::new_v4()));
    let data = root.join("runefin");
    std::fs::create_dir_all(&data).unwrap();
    let owner = std::fs::File::open(&data).unwrap();
    owner.try_lock().unwrap();
    let path = root.join("runefin.sock");
    std::fs::write(&path, b"untouched").unwrap();
    let loser = Command::new(env!("CARGO_BIN_EXE_runefind"))
        .env_clear()
        .env("HOME", &root)
        .env("XDG_DATA_HOME", &root)
        .env("XDG_RUNTIME_DIR", &root)
        .env("RUNEFIN_DAEMON_ADDR", "127.0.0.1:0")
        .env("RUNEFIN_JELLYFIN_URL", "http://127.0.0.1:0")
        .env("RUNEFIN_API_KEY", "isolated")
        .output()
        .unwrap();
    assert!(!loser.status.success());
    assert!(String::from_utf8_lossy(&loser.stderr).contains("lock runefind data directory"));
    assert!(!data.join("runefind.db").exists());
    assert_eq!(std::fs::read(path).unwrap(), b"untouched");
    std::fs::remove_dir_all(root).unwrap();
}

#[test]
fn failed_tcp_bind_leaves_existing_socket_and_data_untouched() {
    let root = std::env::temp_dir().join(format!("rf-bind-{}", uuid::Uuid::new_v4()));
    std::fs::create_dir(&root).unwrap();
    let path = root.join("runefin.sock");
    let owner = UnixListener::bind(&path).unwrap();
    owner.set_nonblocking(true).unwrap();
    let blocker = TcpListener::bind("127.0.0.1:0").unwrap();
    let addr = blocker.local_addr().unwrap().to_string();
    let loser = Command::new(env!("CARGO_BIN_EXE_runefind"))
        .env_clear()
        .env("HOME", &root)
        .env("XDG_RUNTIME_DIR", &root)
        .env("RUNEFIN_DAEMON_ADDR", &addr)
        .env("RUNEFIN_JELLYFIN_URL", format!("http://{addr}"))
        .env("RUNEFIN_API_KEY", "isolated")
        .output()
        .unwrap();
    assert!(!loser.status.success());
    assert!(!root.join(".local").exists());
    assert!(!root.join(".cache").exists());
    let _client = UnixStream::connect(&path).unwrap();
    owner.accept().unwrap();
    std::fs::remove_dir_all(root).unwrap();
}
