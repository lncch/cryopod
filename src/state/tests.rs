use std::fs;
use std::io;
#[cfg(unix)]
use std::os::unix::fs::{FileTypeExt, PermissionsExt};
#[cfg(unix)]
use std::os::unix::net::UnixStream;
use std::path::{Path, PathBuf};
use std::process::Command;
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use std::sync::Arc;
use std::thread;
use std::time::{Duration, Instant};
#[cfg(windows)]
use uds_windows::UnixStream;

use time::OffsetDateTime;

#[cfg(unix)]
use super::control::ensure_dir;
use super::control::run_loop;
use super::gotime::parse;
use super::*;
use crate::testutil::TempDir;

fn store(d: &TempDir) -> Store {
    Store::new(d.path().join("state"), d.path().join("tmp"))
}

/// The pid of a process that has already exited.
fn dead_pid() -> i32 {
    let mut cmd = if cfg!(windows) {
        let mut c = Command::new("cmd");
        c.args(["/C", "exit 0"]);
        c
    } else {
        Command::new("true")
    };
    let mut c = cmd.spawn().expect("spawn a process that exits");
    let pid = i32::try_from(c.id()).expect("pid");
    c.wait().expect("wait");
    pid
}

fn me() -> i32 {
    i32::try_from(std::process::id()).expect("pid")
}

fn t(s: &str) -> OffsetDateTime {
    parse(s).expect(s)
}

#[test]
fn save_load_list() {
    let d = TempDir::new();
    let s = store(&d);
    let idle = OffsetDateTime::now_utc() - time::Duration::hours(1);
    let mine = Pod {
        id: me(),
        agent: "claude".into(),
        args: vec!["-x".into()],
        started: Some(OffsetDateTime::now_utc()),
        state: "running".into(),
        idle_since: Some(idle),
        ..Pod::default()
    };
    let dead = Pod {
        id: dead_pid(),
        agent: "codex".into(),
        ..Pod::default()
    };
    for p in [&mine, &dead] {
        s.save(p).expect("save");
    }
    let got = s.load(mine.id).expect("load");
    assert_eq!((got.agent.as_str(), got.args.len()), ("claude", 1));
    assert_eq!(got.idle_since, Some(idle));
    let ps = s.list().expect("list");
    assert_eq!(ps.iter().map(|p| p.id).collect::<Vec<_>>(), [mine.id]);
    assert!(!s.pod_file(dead.id).exists(), "dead pod file not removed");
    s.remove(mine.id);
    assert!(s.load(mine.id).is_err(), "load after remove");
}

#[test]
fn save_records_the_socket_path_and_keeps_a_given_one() {
    let d = TempDir::new();
    let s = store(&d);
    s.save(&Pod {
        id: 5,
        ..Pod::default()
    })
    .expect("save");
    assert_eq!(
        s.load(5).expect("load").socket,
        s.socket_path(5).to_str().expect("utf8")
    );
    s.save(&Pod {
        id: 6,
        socket: "/x/y.sock".into(),
        ..Pod::default()
    })
    .expect("save");
    assert_eq!(s.load(6).expect("load").socket, "/x/y.sock");
}

fn echo(r: Request) -> Reply {
    Reply {
        ok: (r.min_idle_seconds - 60.0).abs() < 1e-9,
        error: r.op,
        pod: Pod {
            id: r.caller,
            ..Pod::default()
        },
    }
}

#[test]
fn control_round_trip() {
    let d = TempDir::new();
    let s = store(&d);
    let id = me();
    s.save(&Pod {
        id,
        ..Pod::default()
    })
    .expect("save");
    let server = s.serve(id, echo).expect("serve");
    let req = Request {
        op: "freeze".into(),
        caller: 7,
        min_idle_seconds: 60.0,
        ..Request::default()
    };
    let r = s.call(id, &req, Duration::from_secs(2)).expect("call");
    assert!(r.ok && r.error == "freeze" && r.pod.id == 7, "{r:?}");
    let sock = s.socket_path(id);
    // Unix socket files carry a 0600 mode; Windows socket files have no mode to check.
    #[cfg(unix)]
    {
        let mode = fs::symlink_metadata(&sock).expect("socket exists");
        assert!(mode.file_type().is_socket());
        assert_eq!(mode.permissions().mode() & 0o777, 0o600);
    }
    server.stop();
    assert!(!sock.exists(), "socket not removed");
    let start = Instant::now();
    assert!(s
        .call(
            id,
            &Request {
                op: "status".into(),
                ..Request::default()
            },
            Duration::from_secs(1)
        )
        .is_err());
    assert!(start.elapsed() < Duration::from_secs(2), "call too slow");
}

#[test]
#[cfg(unix)]
fn long_socket_path_falls_back_to_tmpdir() {
    let d = TempDir::new();
    let long = d.path().join("a".repeat(90));
    let s = Store::new(long.clone(), d.path().join("t"));
    let id = me();
    let p = s.socket_path(id);
    assert!(
        !p.starts_with(&long) && p.as_os_str().len() <= 100,
        "no fallback: {p:?}"
    );
    assert!(p.starts_with(d.path().join("t")), "{p:?}");
    s.save(&Pod {
        id,
        ..Pod::default()
    })
    .expect("save");
    assert_eq!(s.load(id).expect("load").socket, p.to_str().expect("utf8"));
    let server = s.serve(id, echo).expect("serve");
    let dir = p.parent().expect("parent");
    assert_eq!(
        fs::metadata(dir).expect("dir").permissions().mode() & 0o777,
        0o700
    );
    let r = s
        .call(
            id,
            &Request {
                op: "status".into(),
                ..Request::default()
            },
            Duration::from_secs(1),
        )
        .expect("call");
    assert_eq!(r.error, "status");
    server.stop();
}

#[test]
fn slow_handler_still_replies() {
    let d = TempDir::new();
    let mut s = store(&d);
    s.read_deadline = Duration::from_millis(200);
    let id = me();
    s.save(&Pod {
        id,
        ..Pod::default()
    })
    .expect("save");
    let server = s
        .serve(id, |_| {
            std::thread::sleep(Duration::from_millis(500));
            Reply {
                ok: true,
                ..Reply::default()
            }
        })
        .expect("serve");
    let r = s
        .call(
            id,
            &Request {
                op: "freeze".into(),
                ..Request::default()
            },
            Duration::from_secs(2),
        )
        .expect("call");
    assert!(r.ok);
    server.stop();
}

#[test]
fn silent_client_is_dropped_after_the_read_deadline() {
    let d = TempDir::new();
    let mut s = store(&d);
    s.read_deadline = Duration::from_millis(200);
    let id = me();
    s.save(&Pod {
        id,
        ..Pod::default()
    })
    .expect("save");
    let server = s.serve(id, echo).expect("serve");
    let idle = UnixStream::connect(s.socket_path(id)).expect("connect");
    std::thread::sleep(Duration::from_millis(400));
    // the next client is served: the idle one did not hold the loop
    let r = s
        .call(
            id,
            &Request {
                op: "status".into(),
                ..Request::default()
            },
            Duration::from_secs(2),
        )
        .expect("call");
    assert_eq!(r.error, "status");
    drop(idle);
    server.stop();
}

/// The read deadline is absolute per connection, as in Go: a client that drips one byte every
/// 300 ms is cut off at the deadline, not kept alive by each byte.
#[test]
fn dripping_client_is_cut_off_at_the_read_deadline() {
    use std::io::{BufRead, BufReader, Write};
    let d = TempDir::new();
    let mut s = store(&d);
    s.read_deadline = Duration::from_secs(1);
    let id = me();
    s.save(&Pod {
        id,
        ..Pod::default()
    })
    .expect("save");
    let server = s.serve(id, echo).expect("serve");
    // The server's deadline starts when it accepts, so start the clock before connecting.
    let start = Instant::now();
    let client = UnixStream::connect(s.socket_path(id)).expect("connect");
    let mut drip = client.try_clone().expect("clone");
    let dripper = std::thread::spawn(move || {
        for _ in 0..20 {
            if drip.write_all(b" ").is_err() {
                break;
            }
            std::thread::sleep(Duration::from_millis(300));
        }
    });
    client
        .set_read_timeout(Some(Duration::from_secs(10)))
        .expect("timeout");
    let mut line = String::new();
    BufReader::new(&client)
        .read_line(&mut line)
        .expect("a reply");
    let took = start.elapsed();
    assert!(line.contains("bad request"), "reply: {line:?}");
    assert!(
        took >= Duration::from_secs(1) && took < Duration::from_millis(1700),
        "cut off after {took:?}, want about 1 s"
    );
    drop(client);
    dripper.join().expect("dripper");
    server.stop();
}

#[test]
fn bad_and_oversized_requests_get_bad_request() {
    use std::io::{Read, Write};
    let d = TempDir::new();
    let s = store(&d);
    let id = me();
    s.save(&Pod {
        id,
        ..Pod::default()
    })
    .expect("save");
    let server = s.serve(id, echo).expect("serve");
    // the oversized one is checked for liveness only: on Linux the unread rest may reset the reply
    for (body, check) in [
        (b"not json\n".to_vec(), true),
        (vec![b'x'; 70_000], false),
        (b"{\"op\":\"x\"}".to_vec(), true),
    ] {
        let mut c = UnixStream::connect(s.socket_path(id)).expect("connect");
        let _ = c.write_all(&body);
        let _ = c.shutdown(std::net::Shutdown::Write);
        let mut out = String::new();
        let _ = c.read_to_string(&mut out);
        assert!(!check || out.contains(r#""error":"bad request""#), "{out}");
    }
    let r = s
        .call(
            id,
            &Request {
                op: "status".into(),
                ..Request::default()
            },
            Duration::from_secs(2),
        )
        .expect("call");
    assert_eq!(r.error, "status");
    server.stop();
}

#[test]
fn accept_loop_survives_transient_errors() {
    let (a, b) = UnixStream::pair().expect("pair");
    let mut script = vec![
        Err(io::Error::other("transient")),
        Err(io::Error::other("transient")),
        Ok(b),
    ];
    script.reverse();
    let stopped = Arc::new(std::sync::atomic::AtomicBool::new(false));
    let seen = Arc::new(AtomicUsize::new(0));
    let (st, sn) = (Arc::clone(&stopped), Arc::clone(&seen));
    let h = std::thread::spawn(move || {
        run_loop(
            || {
                script.pop().unwrap_or_else(|| {
                    std::thread::sleep(Duration::from_millis(10));
                    Err(io::Error::other("idle"))
                })
            },
            &st,
            Duration::from_secs(1),
            &|r: Request| {
                sn.fetch_add(1, Ordering::SeqCst);
                echo(r)
            },
        );
    });
    let mut a = a;
    io::Write::write_all(&mut a, b"{\"op\":\"status\"}\n").expect("write");
    let mut line = String::new();
    io::BufRead::read_line(&mut io::BufReader::new(&a), &mut line).expect("reply");
    assert!(line.contains(r#""error":"status""#), "{line}");
    assert_eq!(seen.load(Ordering::SeqCst), 1);
    stopped.store(true, Ordering::SeqCst);
    h.join().expect("loop exits after stop");
}

#[test]
fn concurrent_save_leaves_no_temp_files() {
    let d = TempDir::new();
    let s = Arc::new(store(&d));
    let hs: Vec<_> = (0..20)
        .map(|i| {
            let s = Arc::clone(&s);
            std::thread::spawn(move || {
                s.save(&Pod {
                    id: me(),
                    mb: i,
                    ..Pod::default()
                })
                .expect("save");
            })
        })
        .collect();
    for h in hs {
        h.join().expect("join");
    }
    s.load(me()).expect("load");
    let names: Vec<_> = fs::read_dir(s.pods_dir())
        .expect("dir")
        .map(|e| e.expect("e").file_name())
        .collect();
    assert_eq!(names.len(), 1, "leftovers: {names:?}");
}

#[test]
fn save_removes_its_temp_file_when_the_rename_fails() {
    let d = TempDir::new();
    let s = store(&d);
    // a directory where the pod file should go makes the rename fail
    fs::create_dir_all(s.pod_file(9)).expect("mkdir");
    assert!(s
        .save(&Pod {
            id: 9,
            ..Pod::default()
        })
        .is_err());
    let names: Vec<_> = fs::read_dir(s.pods_dir())
        .expect("dir")
        .map(|e| e.expect("e").file_name())
        .collect();
    assert_eq!(names.len(), 1, "leftovers: {names:?}");
}

#[test]
#[cfg(unix)]
fn ensure_dir_tightens_and_rejects_symlinks() {
    let d = TempDir::new();
    let wide = d.path().join("wide");
    fs::create_dir(&wide).expect("mkdir");
    fs::set_permissions(&wide, fs::Permissions::from_mode(0o777)).expect("chmod");
    ensure_dir(&wide).expect("ensure");
    assert_eq!(
        fs::metadata(&wide).expect("meta").permissions().mode() & 0o777,
        0o700
    );
    let link = d.path().join("link");
    std::os::unix::fs::symlink(&wide, &link).expect("symlink");
    assert!(ensure_dir(&link).is_err(), "symlink should be rejected");
}

#[test]
fn list_skips_bad_ids() {
    let d = TempDir::new();
    let s = store(&d);
    fs::create_dir_all(s.pods_dir()).expect("mkdir");
    for n in ["0.json", "-3.json", "abc.json"] {
        fs::write(s.pods_dir().join(n), "{}").expect("write");
    }
    assert_eq!(s.list().expect("list"), Vec::new());
}

/// v0.1 pod files: unparseable or without "id". Dead ones are removed; a live one is not listed.
#[test]
fn list_cleans_v01_leftovers() {
    let d = TempDir::new();
    let s = store(&d);
    fs::create_dir_all(s.pods_dir()).expect("mkdir");
    let (dead, live) = (dead_pid(), me());
    fs::write(
        s.pod_file(dead),
        r#"{"pid": 1, "started": 1764500000.5, "frozen_at": 17645"#,
    )
    .expect("write");
    fs::write(
        s.pod_file(live),
        format!(r#"{{"pid": {live}, "agent": "claude"}}"#),
    )
    .expect("write");
    assert_eq!(s.list().expect("list"), Vec::new());
    assert!(!s.pod_file(dead).exists(), "dead v0.1 file not removed");
    assert!(
        s.pod_file(live).exists(),
        "a live process's file must be left alone"
    );
}

#[test]
#[cfg(unix)]
fn state_dir_rules() {
    let get = |pairs: &'static [(&'static str, &'static str)]| {
        move |k: &str| {
            pairs
                .iter()
                .find(|(n, _)| *n == k)
                .map(|(_, v)| std::ffi::OsString::from(v))
        }
    };
    let all = get(&[
        ("CRYOPOD_STATE", "/a"),
        ("XDG_STATE_HOME", "/b"),
        ("HOME", "/h"),
    ]);
    assert_eq!(state_dir_with(&all), Path::new("/a"));
    let xdg = get(&[
        ("CRYOPOD_STATE", ""),
        ("XDG_STATE_HOME", "/b"),
        ("HOME", "/h"),
    ]);
    assert_eq!(state_dir_with(&xdg), Path::new("/b/cryopod"));
    let home = get(&[("HOME", "/h")]);
    assert_eq!(state_dir_with(&home), Path::new("/h/.local/state/cryopod"));
}

// ---- Go compatibility (decision 4) ----

fn fixtures() -> Vec<PathBuf> {
    let dir = Path::new(env!("CARGO_MANIFEST_DIR")).join("tests/fixtures/pods");
    let mut v: Vec<_> = fs::read_dir(dir)
        .expect("fixtures")
        .map(|e| e.expect("e").path())
        .collect();
    v.sort();
    assert_eq!(v.len(), 4, "fixture count");
    v
}

#[test]
fn loads_go_written_pods() {
    for f in fixtures() {
        let name = f
            .file_name()
            .and_then(|n| n.to_str())
            .expect("name")
            .to_owned();
        let text = fs::read_to_string(&f).expect("read");
        let p: Pod = serde_json::from_str(&text).expect(&name);
        match name.as_str() {
            "args-null.json" => {
                assert_eq!(p.id, 4242);
                assert_eq!((p.args, p.resume), (Vec::<String>::new(), Vec::new()));
                assert_eq!(p.started, Some(t("2026-01-01T09:00:00.123456789+03:00")));
                assert_eq!(p.started.expect("set").nanosecond(), 123_456_789);
                assert_eq!((p.frozen_at, p.idle_since), (None, None));
                assert_eq!(p.socket, "/fixture/pods/4242.sock");
            }
            "awake.json" => {
                assert_eq!((p.id, p.child, p.state.as_str()), (62586, 62911, "awake"));
                assert_eq!(p.args, ["--model", "opus", "first prompt"]);
                assert_eq!(p.started, Some(t("2026-12-01T01:59:24.562094+03:00")));
                assert!(p.resume.is_empty() && p.frozen_at.is_none() && p.idle_since.is_none());
            }
            "frozen.json" => {
                assert_eq!(
                    (p.id, p.child, p.mb, p.state.as_str()),
                    (62935, 0, 5, "frozen")
                );
                assert_eq!(
                    (p.sid.as_str(), p.title.as_str()),
                    ("72203cc5-05f4-148d-4486-7669793139df", "fake chat")
                );
                assert_eq!(p.frozen_at, Some(t("2026-12-01T01:59:25.431583+03:00")));
                assert_eq!(p.idle_since, Some(t("2026-12-01T01:59:24.950945318+03:00")));
                assert_eq!(p.resume.len(), 5);
                assert_eq!(p.resume[3], "--resume");
            }
            "never-frozen-no-args.json" => {
                assert_eq!((p.id, p.child), (63144, 63190));
                assert_eq!(p.args, Vec::<String>::new());
                assert_eq!(p.started, Some(t("2026-12-01T01:59:25.65718+03:00")));
            }
            other => panic!("unexpected fixture {other}"),
        }
    }
}

/// What Rust writes is what Go wrote: byte for byte, except a nil Go slice that Rust reads as
/// empty and writes as `[]` (args) or `null` (resume).
#[test]
fn rust_writes_what_go_wrote() {
    for f in fixtures() {
        let text = fs::read_to_string(&f).expect("read");
        let p: Pod = serde_json::from_str(&text).expect("parse");
        let out = serde_json::to_string(&p).expect("json");
        if f.ends_with("args-null.json") {
            assert_eq!(
                out,
                text.trim_end().replace(r#""args":null"#, r#""args":[]"#)
            );
        } else {
            assert_eq!(out, text.trim_end(), "{f:?}");
        }
    }
}

#[test]
fn unknown_fields_are_ignored_and_missing_ones_default() {
    let p: Pod = serde_json::from_str(r#"{"id":3,"future":{"a":1},"args":["x"]}"#).expect("parse");
    assert_eq!((p.id, p.args.len(), p.state.as_str()), (3, 1, ""));
    let r: Reply = serde_json::from_str(r#"{"ok":true,"more":1}"#).expect("parse");
    assert!(r.ok && r.pod.id == 0);
}

#[test]
fn request_and_reply_json_names() {
    let r = serde_json::to_string(&Request {
        op: "freeze".into(),
        force: true,
        caller: 4,
        min_idle_seconds: 1.5,
    })
    .expect("json");
    assert_eq!(
        r,
        r#"{"op":"freeze","force":true,"caller":4,"min_idle_seconds":1.5}"#
    );
    let p = serde_json::to_string(&Reply::default()).expect("json");
    assert!(
        p.starts_with(r#"{"ok":false,"error":"","pod":{"id":0,"#),
        "{p}"
    );
}

/// A Go program (v0.2.1's `state.Pod`, copied) decodes a file Rust wrote and prints it back.
#[test]
fn go_reads_rust_pods() {
    if Command::new("go").arg("version").output().is_err() {
        assert!(
            std::env::var_os("CRYOPOD_SKIP_GO").is_some_and(|v| v == "1"),
            "go_reads_rust_pods needs `go` on PATH (it is the Go-compatibility check); \
             install Go, or set CRYOPOD_SKIP_GO=1 to skip on purpose"
        );
        eprintln!("SKIPPED go_reads_rust_pods: `go` is not on PATH and CRYOPOD_SKIP_GO=1");
        return;
    }
    let d = TempDir::new();
    let s = store(&d);
    let pod = Pod {
        id: me(),
        agent: "claude".into(),
        bin: "/b/claude".into(),
        name: "claude".into(),
        cwd: "/w".into(),
        home: "/h".into(),
        args: vec!["--model".into(), "opus".into()],
        child: 77,
        started: Some(t("2026-12-01T01:59:24.562094+03:00")),
        state: "frozen".into(),
        sid: "abc".into(),
        title: "t \"q\" \u{e9}".into(),
        mb: 12,
        frozen_at: Some(t("2026-12-01T02:00:00Z")),
        resume: vec!["claude".into(), "--resume".into(), "abc".into()],
        idle_since: Some(t("2026-12-01T01:59:24.950945318+03:00")),
        ..Pod::default()
    };
    // one with nothing set: zero times, empty slices
    let bare = Pod {
        id: me() + 1,
        ..Pod::default()
    };
    for p in [&pod, &bare] {
        s.save(p).expect("save");
        let out = Command::new("go")
            .args(["run", "./cmd/readpod"])
            .arg(s.pod_file(p.id))
            .current_dir(Path::new(env!("CARGO_MANIFEST_DIR")).join("tests/e2e"))
            .output()
            .expect("run go");
        assert!(
            out.status.success(),
            "go failed: {}",
            String::from_utf8_lossy(&out.stderr)
        );
        let back: Pod = serde_json::from_slice(&out.stdout).expect("Go output parses");
        let want = s.load(p.id).expect("load");
        assert_eq!(back, want);
        // and Go's own re-encoding equals the file Rust wrote
        let a: serde_json::Value = serde_json::from_slice(&out.stdout).expect("json");
        let b: serde_json::Value =
            serde_json::from_slice(&fs::read(s.pod_file(p.id)).expect("read")).expect("json");
        assert_eq!(a, b);
    }
}

/// The thin process-environment wrappers, over a scratch `CRYOPOD_STATE`. The one test that sets
/// an env var; no other test reads `CRYOPOD_STATE`, and everything else passes a `Store`.
#[test]
fn free_functions_use_the_process_env() {
    let _env = crate::testutil::env_lock();
    let d = TempDir::new();
    std::env::set_var("CRYOPOD_STATE", d.path());
    assert_eq!(pods_dir(), d.path().join("pods"));
    let id = me();
    save(&Pod {
        id,
        agent: "claude".into(),
        ..Pod::default()
    })
    .expect("save");
    let server = serve(id, echo).expect("serve");
    let r = call(
        id,
        &Request {
            op: "status".into(),
            ..Request::default()
        },
        Duration::from_secs(2),
    )
    .expect("call");
    assert_eq!(r.error, "status");
    server.stop();
    assert_eq!(load(id).expect("load").agent, "claude");
    assert_eq!(list().expect("list").len(), 1);
    remove(id);
    assert!(load(id).is_err());
    std::env::remove_var("CRYOPOD_STATE");
}

/// `cryopod close` makes the pod answer, then exit at once. `stop` must not return before the
/// answer being written has gone out: the process ends right after it.
#[test]
fn stop_waits_for_the_answer_in_flight() {
    let d = TempDir::new();
    let s = store(&d);
    let id = 4242;
    let server = s
        .serve(id, |r| {
            thread::sleep(Duration::from_millis(300));
            Reply {
                ok: true,
                error: r.op,
                ..Reply::default()
            }
        })
        .expect("serve");
    let got = Arc::new(AtomicBool::new(false));
    let (s2, got2) = (store(&d), Arc::clone(&got));
    let client = thread::spawn(move || {
        let req = Request {
            op: "close".into(),
            ..Request::default()
        };
        if s2
            .call(id, &req, Duration::from_secs(5))
            .is_ok_and(|r| r.ok)
        {
            got2.store(true, Ordering::SeqCst);
        }
    });
    thread::sleep(Duration::from_millis(50));
    server.stop();
    // the client needs a moment to read what was written before stop returned
    thread::sleep(Duration::from_millis(100));
    let answered = got.load(Ordering::SeqCst);
    let _ = client.join();
    assert!(answered, "stop returned before the answer went out");
}
