//! The program run as a command.

use super::*;

#[test]
fn command_line_adds_and_finds_a_local_video() {
    let dir = tempfile::tempdir().unwrap();
    let video = dir.path().join("clip.mp4");
    make_video(&video);
    let run = |args: &[&str]| {
        // An empty environment and directory, so no real settings can leak in.
        let out = Command::new(env!("CARGO_BIN_EXE_reel-watcher"))
            .args(args)
            .current_dir(dir.path())
            .env_clear()
            .env("PATH", std::env::var_os("PATH").unwrap())
            .output()
            .unwrap();
        let text = String::from_utf8_lossy(&out.stdout).into_owned();
        assert!(
            out.status.success(),
            "{args:?}: {text}{}",
            String::from_utf8_lossy(&out.stderr)
        );
        text
    };

    let added = run(&[
        "add",
        "clip.mp4",
        "--caption",
        "street chowmein",
        "--note",
        "near metro",
    ]);
    assert!(added.contains(", #1"), "{added}");
    assert!(run(&["add", "clip.mp4"]).contains("already added as #1"));
    assert!(run(&["search", "chowmein"]).contains(", #1"));
    assert!(run(&["list"]).contains(", #1"));
    assert!(run(&["show", "1"]).contains("\"status\": \"ready\""));
    assert!(run(&["delete", "1"]).contains("deleted #1"));
    assert!(!dir.path().join("data/media/1.mp4").exists());
    assert!(run(&["list"]).contains("nothing found"));
}

/// Runs the binary with nothing from the caller's environment.
fn cli(dir: &Path, envs: &[(&str, &str)], args: &[&str]) -> std::process::Output {
    Command::new(env!("CARGO_BIN_EXE_reel-watcher"))
        .args(args)
        .current_dir(dir)
        .env_clear()
        .env("PATH", std::env::var_os("PATH").unwrap())
        .envs(envs.iter().copied())
        .output()
        .unwrap()
}

fn said(out: &std::process::Output) -> String {
    format!(
        "{}{}",
        String::from_utf8_lossy(&out.stdout),
        String::from_utf8_lossy(&out.stderr)
    )
}

fn cli_store(dir: &Path) -> Db {
    files::prepare_data_dir(&dir.join("data")).unwrap();
    Db::open(&dir.join("data/reel-watcher.db")).unwrap()
}

fn file_key(path: &Path) -> String {
    use sha2::Digest;
    let digest = hex::encode(Sha256::digest(std::fs::read(path).unwrap()));
    format!("cli-{}", &digest[..32])
}

fn waiting_reel(message_id: &str, caption: &str) -> reel_watcher::types::NewReel {
    reel_watcher::types::NewReel {
        sender_id: "cli".into(),
        message_id: message_id.into(),
        caption: caption.into(),
        ..Default::default()
    }
}

#[test]
fn adding_again_repairs_a_reel_left_without_its_file() {
    let dir = tempfile::tempdir().unwrap();
    let video = dir.path().join("clip.mp4");
    make_video(&video);
    // What an `add` that stopped after inserting leaves behind.
    cli_store(dir.path())
        .insert_reel(&waiting_reel(&file_key(&video), "street chowmein"))
        .unwrap();
    let out = cli(dir.path(), &[], &["add", "clip.mp4"]);
    assert!(out.status.success(), "{}", said(&out));
    assert!(
        dir.path().join("data/media/1.mp4").is_file(),
        "{}",
        said(&out)
    );
    assert!(said(&cli(dir.path(), &[], &["add", "clip.mp4"])).contains("already added as #1"));
}

#[test]
fn doctor_refuses_what_serve_would() {
    let dir = tempfile::tempdir().unwrap();
    let instagram = [
        ("IG_APP_SECRET", "test-secret"),
        ("IG_VERIFY_TOKEN", "test-verify"),
        ("IG_ACCESS_TOKEN", "test-token"),
    ];
    let good = cli(dir.path(), &instagram, &["doctor"]);
    assert!(good.status.success(), "{}", said(&good));

    for bad in [
        [
            instagram.as_slice(),
            &[("IG_API_BASE", "http://graph.example")],
        ]
        .concat(),
        vec![("ANTHROPIC_API_KEY", "test-key"), ("LLM_EFFORT", "turbo")],
        vec![
            ("ZERNIO_API_KEY", "test-key"),
            ("ZERNIO_BASE_URL", "http://zernio.example"),
        ],
    ] {
        let out = cli(dir.path(), &bad, &["doctor"]);
        assert!(!out.status.success(), "{bad:?}: {}", said(&out));
    }
}

#[test]
fn commands_process_only_their_own_reel() {
    let dir = tempfile::tempdir().unwrap();
    let video = dir.path().join("clip.mp4");
    make_video(&video);
    let server = cli_store(dir.path());
    server.insert_reel(&waiting_reel("other", "momos")).unwrap();

    let out = cli(
        dir.path(),
        &[],
        &["add", "clip.mp4", "--caption", "chowmein"],
    );
    assert!(out.status.success(), "{}", said(&out));
    assert_eq!(
        server.get_reel(1).unwrap().unwrap().status,
        ReelStatus::Pending,
        "somebody else's job was run"
    );
    let out = cli(dir.path(), &[], &["reprocess", "2"]);
    assert!(out.status.success(), "{}", said(&out));
    assert_eq!(
        server.get_reel(1).unwrap().unwrap().status,
        ReelStatus::Pending
    );

    // While another live process holds the job, it is left to that one.
    let held = server
        .claim_job(now(), 4200, &HashSet::new())
        .unwrap()
        .unwrap();
    assert_eq!(held.reel_id, 1);
    let out = cli(dir.path(), &[], &["reprocess", "1"]);
    assert!(!out.status.success());
    assert!(said(&out).contains("another process"), "{}", said(&out));
}

#[test]
fn a_second_interrupt_stops_at_once() {
    use std::io::{BufRead, BufReader, Write};
    let dir = tempfile::tempdir().unwrap();
    let address = {
        let listener = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
        listener.local_addr().unwrap()
    };
    let mut child = Command::new(env!("CARGO_BIN_EXE_reel-watcher"))
        .arg("serve")
        .current_dir(dir.path())
        .env_clear()
        .env("PATH", std::env::var_os("PATH").unwrap())
        .env("BIND_ADDR", address.to_string())
        .env("IG_APP_SECRET", "test-secret")
        .env("IG_VERIFY_TOKEN", "test-verify")
        .env("IG_ACCESS_TOKEN", "test-token")
        .env("IG_API_BASE", "http://127.0.0.1:9/v1")
        .stderr(std::process::Stdio::piped())
        .spawn()
        .unwrap();
    let mut log = BufReader::new(child.stderr.take().unwrap()).lines();
    assert!(log.any(|l| l.unwrap().contains("listening")));
    let drain = std::thread::spawn(move || log.for_each(drop));

    // A request still in flight makes the orderly stop wait.
    let mut held = std::net::TcpStream::connect(address).unwrap();
    let forged = "0".repeat(64);
    write!(
        held,
        "POST /webhook HTTP/1.1\r\nhost: x\r\nx-hub-signature-256: sha256={forged}\r\ncontent-length: 100\r\n\r\nx"
    )
    .unwrap();
    std::thread::sleep(std::time::Duration::from_millis(300));

    let interrupt = || {
        let status = Command::new("kill")
            .args(["-INT", &child.id().to_string()])
            .status()
            .unwrap();
        assert!(status.success());
    };
    let start = std::time::Instant::now();
    interrupt();
    std::thread::sleep(std::time::Duration::from_millis(500));
    interrupt();
    let status = child.wait().unwrap();
    assert!(
        start.elapsed() < std::time::Duration::from_secs(3),
        "{:?}",
        start.elapsed()
    );
    assert_eq!(status.code(), Some(130));
    drain.join().unwrap();
}

#[tokio::test(flavor = "multi_thread")]
async fn the_account_at_zernio_is_found_unless_there_are_several() {
    let dir = tempfile::tempdir().unwrap();
    let server = MockServer::start().await;
    let base = server.uri();
    let subscribe = || {
        let envs = [
            ("ZERNIO_API_KEY", ZERNIO_KEY),
            ("ZERNIO_BASE_URL", base.as_str()),
            ("PUBLIC_BASE_URL", "https://bot.example"),
        ];
        tokio::task::block_in_place(|| cli(dir.path(), &envs, &["subscribe"]))
    };
    let connected = async |accounts: Value| {
        server.reset().await;
        for (verb, at, body) in [
            ("GET", "/accounts", json!({ "data": accounts })),
            ("GET", "/webhooks", json!({ "data": [] })),
            ("POST", "/webhooks", json!({})),
        ] {
            Mock::given(method(verb))
                .and(path(at))
                .respond_with(ResponseTemplate::new(200).set_body_json(body))
                .mount(&server)
                .await;
        }
    };

    let mine = json!({ "id": "acc1", "username": "my.bot" });
    connected(json!([mine])).await;
    let out = subscribe();
    assert!(out.status.success(), "{}", said(&out));
    let asked = server.received_requests().await.unwrap();
    let hook: Value = asked.last().unwrap().body_json().unwrap();
    assert_eq!(hook["accountIds"], json!(["acc1"]));

    let other = json!({ "id": "acc2", "username": "shop" });
    connected(json!([mine, other])).await;
    let out = subscribe();
    assert!(!out.status.success());
    let told = said(&out);
    assert!(told.contains("ZERNIO_ACCOUNT_ID=acc2 (@shop)"), "{told}");
}
