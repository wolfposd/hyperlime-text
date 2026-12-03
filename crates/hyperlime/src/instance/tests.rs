//! Tests of the instance protocol.

use std::time::Duration;

use super::*;

#[test]
fn file_positions() {
    let t = tempfile::tempdir().unwrap();
    let cwd = t.path();
    std::fs::write(cwd.join("a.rs"), "").unwrap();
    std::fs::write(cwd.join("odd:3"), "").unwrap();
    let f = |s: &str| parse_file_arg(s, cwd);
    assert_eq!(
        f("a.rs"),
        FileArg {
            path: cwd.join("a.rs"),
            line: None,
            col: None
        }
    );
    assert_eq!(
        f("a.rs:12"),
        FileArg {
            path: cwd.join("a.rs"),
            line: Some(12),
            col: None
        }
    );
    assert_eq!(
        f("a.rs:12:4"),
        FileArg {
            path: cwd.join("a.rs"),
            line: Some(12),
            col: Some(4)
        }
    );
    // An existing file whose name ends in :N stays whole.
    assert_eq!(f("odd:3").line, None);
    // Not numbers: a plain (new) file.
    assert_eq!(f("new:x").path, cwd.join("new:x"));
    // An absolute path (with its drive on Windows) is kept as is.
    let abs = cwd.join("abs").join("b.rs");
    let g = f(&format!("{}:7", abs.display()));
    assert_eq!((g.path, g.line), (abs, Some(7)));
    // Zero is not a position.
    assert_eq!(f("a.rs:0").path, cwd.join("a.rs:0"));
}

#[test]
fn requests_round_trip_with_and_without_waiting() {
    let t = tempfile::tempdir().unwrap();
    let local = t.path().join("Local");
    assert_eq!(send(&local, Request::default()), Sent::NoInstance);
    let (tx, rx) = std::sync::mpsc::channel::<Request>();
    let server = Server::start(&local, move |inc: Incoming| {
        let req = inc.request.clone();
        let _ = tx.send(req.clone());
        if req.command.as_deref() == Some("fail") {
            let _ = inc.reply.send(Answer::Error("nope".into()));
            return;
        }
        let _ = inc.reply.send(Answer::Opened);
        if req.wait {
            let reply = inc.reply;
            std::thread::spawn(move || {
                std::thread::sleep(Duration::from_millis(200));
                let _ = reply.send(Answer::Closed);
            });
        }
    })
    .expect("listening");
    // Only one instance per data folder.
    assert!(Server::start(&local, |_| {}).is_none());
    assert!(wait_for_instance(&local, Duration::from_secs(5)));

    let req = Request {
        files: vec![FileArg {
            path: "/x/a.rs".into(),
            line: Some(3),
            col: None,
        }],
        new_window: true,
        ..Request::default()
    };
    assert_eq!(send(&local, req.clone()), Sent::Done);
    let got = rx.recv_timeout(Duration::from_secs(5)).unwrap();
    assert_eq!(got.files, req.files);
    assert!(got.new_window);

    // --wait returns only after "closed".
    let start = std::time::Instant::now();
    let waiting = Request {
        wait: true,
        ..Request::default()
    };
    assert_eq!(send(&local, waiting), Sent::Done);
    assert!(
        start.elapsed() >= Duration::from_millis(150),
        "{:?}",
        start.elapsed()
    );

    // Errors come back.
    let bad = Request {
        command: Some("fail".into()),
        ..Request::default()
    };
    assert_eq!(send(&local, bad), Sent::Failed("nope".into()));

    // Stopping the server removes the endpoint.
    drop(server);
    assert_eq!(send(&local, Request::default()), Sent::NoInstance);
}

#[test]
fn waits_end_when_their_tabs_or_window_close() {
    let mut w = Waits::default();
    let (tx1, rx1) = std::sync::mpsc::channel();
    let (tx2, rx2) = std::sync::mpsc::channel();
    w.add(vec![(1, 10), (1, 11)], Some(1), tx1);
    w.add(Vec::new(), Some(2), tx2);
    let open_tabs = std::cell::RefCell::new(vec![(1u64, 10u64), (1, 11)]);
    let open_windows = std::cell::RefCell::new(vec![1u64, 2]);
    let check = |w: &mut Waits| {
        w.check(
            |a, b| open_tabs.borrow().contains(&(a, b)),
            |a| open_windows.borrow().contains(&a),
        )
    };
    check(&mut w);
    assert!(rx1.try_recv().is_err() && rx2.try_recv().is_err());
    open_tabs.borrow_mut().retain(|t| *t != (1, 10));
    check(&mut w);
    assert!(rx1.try_recv().is_err(), "one tab still open");
    open_tabs.borrow_mut().clear();
    check(&mut w);
    assert_eq!(rx1.try_recv(), Ok(Answer::Closed));
    open_windows.borrow_mut().retain(|x| *x != 2);
    check(&mut w);
    assert_eq!(rx2.try_recv(), Ok(Answer::Closed));
    assert!(w.is_empty());
}
