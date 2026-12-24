use std::io::{BufRead, BufReader, Write};
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::{Arc, Mutex};
use std::thread;
use std::time::Duration;

use serde_json::{Value, json};

use super::*;

#[test]
fn messages_round_trip() {
    let ms = [
        Message::Request {
            id: 3,
            method: "view.size".into(),
            params: json!({"view_id": 1}),
        },
        Message::Response {
            id: 3,
            result: Ok(json!(42)),
        },
        Message::Response {
            id: 4,
            result: Err("no such view".into()),
        },
        Message::Notification {
            method: "event".into(),
            params: json!({"name": "on_modified", "text": "a\nb"}),
        },
    ];
    for m in ms {
        let line = m.to_line();
        assert!(!line.contains('\n'), "{line}");
        assert_eq!(Message::parse(&line).unwrap(), m);
    }
}

#[test]
fn null_result_and_missing_params_parse() {
    assert_eq!(
        Message::parse(r#"{"id": 1, "result": null}"#).unwrap(),
        Message::Response {
            id: 1,
            result: Ok(Value::Null)
        }
    );
    assert_eq!(
        Message::parse(r#"{"method": "log"}"#).unwrap(),
        Message::Notification {
            method: "log".into(),
            params: Value::Null
        }
    );
    assert!(Message::parse("[1]").is_err());
    assert!(Message::parse(r#"{"x": 1}"#).is_err());
    assert!(Message::parse(r#"{"id": -1, "result": 1}"#).is_err());
}

/// A fake host on the other end of two pipes. `script` gets each request
/// line from the editor and a writer to answer with.
fn fake_host(
    script: impl FnMut(Message, &mut dyn Write) + Send + 'static,
) -> (Peer, Arc<AtomicUsize>) {
    let (to_host_r, to_host_w) = std::io::pipe().unwrap();
    let (from_host_r, from_host_w) = std::io::pipe().unwrap();
    let mut script = script;
    thread::spawn(move || {
        let mut w = from_host_w;
        for line in BufReader::new(to_host_r).lines() {
            let Ok(line) = line else { break };
            script(Message::parse(&line).unwrap(), &mut w);
        }
    });
    let wakes = Arc::new(AtomicUsize::new(0));
    let w2 = wakes.clone();
    let peer = Peer::new(
        BufReader::new(from_host_r),
        to_host_w,
        Arc::new(move || {
            w2.fetch_add(1, Ordering::SeqCst);
        }),
    );
    (peer, wakes)
}

fn send(w: &mut dyn Write, m: Message) {
    writeln!(w, "{}", m.to_line()).unwrap();
    w.flush().unwrap();
}

fn no_serve(m: &str, _: Value) -> Result<Value, String> {
    panic!("unexpected request {m}")
}

#[test]
fn call_returns_the_matching_response() {
    let (mut peer, _) = fake_host(|m, w| {
        if let Message::Request { id, params, .. } = m {
            send(
                w,
                Message::Response {
                    id,
                    result: Ok(json!({"echo": params})),
                },
            );
        }
    });
    let r = peer
        .call("x", json!(1), Duration::from_secs(5), &mut no_serve)
        .unwrap();
    assert_eq!(r, json!({"echo": 1}));
    let r = peer
        .call("x", json!(2), Duration::from_secs(5), &mut no_serve)
        .unwrap();
    assert_eq!(r, json!({"echo": 2}));
}

#[test]
fn remote_errors_surface() {
    let (mut peer, _) = fake_host(|m, w| {
        if let Message::Request { id, .. } = m {
            send(
                w,
                Message::Response {
                    id,
                    result: Err("boom".into()),
                },
            );
        }
    });
    assert_eq!(
        peer.call("x", Value::Null, Duration::from_secs(5), &mut no_serve),
        Err(CallError::Remote("boom".into()))
    );
}

/// The host calls back into the editor (twice) before answering, like a
/// plugin command calling `view.insert`.
#[test]
fn nested_requests_are_served_during_a_call() {
    let (mut peer, _) = fake_host({
        let mut pending: Option<u64> = None;
        let mut asked = 0;
        move |m, w| match m {
            Message::Request { id, method, .. } => {
                assert_eq!(method, "command.run");
                pending = Some(id);
                asked = 1;
                send(
                    w,
                    Message::Request {
                        id: 1,
                        method: "view.size".into(),
                        params: json!({"view_id": 7}),
                    },
                );
            }
            Message::Response { id, result } => {
                assert_eq!(id, asked);
                if asked == 1 {
                    assert_eq!(result, Ok(json!(10)));
                    asked = 2;
                    send(
                        w,
                        Message::Request {
                            id: 2,
                            method: "view.insert".into(),
                            params: json!({"text": "hi"}),
                        },
                    );
                } else {
                    assert_eq!(result, Ok(json!(2)));
                    send(
                        w,
                        Message::Response {
                            id: pending.unwrap(),
                            result: Ok(json!({"ran": true})),
                        },
                    );
                }
            }
            Message::Notification { .. } => {}
        }
    });
    let mut served = Vec::new();
    let r = peer
        .call(
            "command.run",
            json!({}),
            Duration::from_secs(5),
            &mut |m, p| {
                served.push(m.to_owned());
                match m {
                    "view.size" => Ok(json!(10)),
                    "view.insert" => Ok(json!(p["text"].as_str().unwrap().len())),
                    _ => Err("unknown".into()),
                }
            },
        )
        .unwrap();
    assert_eq!(r, json!({"ran": true}));
    assert_eq!(served, ["view.size", "view.insert"]);
}

#[test]
fn time_spent_serving_the_peer_does_not_count_against_the_timeout() {
    // The peer asks the editor something that takes longer than the call's
    // timeout (a dialog waiting for a person), then answers at once.
    let mut pending = None;
    let (mut peer, _) = fake_host(move |m, w| match m {
        Message::Request { id, .. } => {
            pending = Some(id);
            send(
                w,
                Message::Request {
                    id: 1,
                    method: "app.ok_cancel_dialog".into(),
                    params: json!({}),
                },
            );
        }
        Message::Response { .. } => send(
            w,
            Message::Response {
                id: pending.unwrap(),
                result: Ok(json!("done")),
            },
        ),
        Message::Notification { .. } => {}
    });
    let r = peer.call(
        "command.run",
        json!({}),
        Duration::from_millis(100),
        &mut |_, _| {
            thread::sleep(Duration::from_millis(300));
            Ok(json!(true))
        },
    );
    assert_eq!(r, Ok(json!("done")));
}

#[test]
fn timeouts_drop_the_late_response_and_keep_going() {
    let (mut peer, _) = fake_host(|m, w| {
        if let Message::Request { id, method, .. } = m {
            if method == "slow" {
                thread::sleep(Duration::from_millis(300));
            }
            send(
                w,
                Message::Response {
                    id,
                    result: Ok(json!(method)),
                },
            );
        }
    });
    assert_eq!(
        peer.call(
            "slow",
            Value::Null,
            Duration::from_millis(50),
            &mut no_serve
        ),
        Err(CallError::Timeout)
    );
    // The next call skips the late "slow" response.
    assert_eq!(
        peer.call("fast", Value::Null, Duration::from_secs(5), &mut no_serve),
        Ok(json!("fast"))
    );
    assert!(peer.poll().is_empty());
}

#[test]
fn poll_returns_requests_and_notifications_and_calls_wake() {
    let (mut peer, wakes) = fake_host(|m, w| {
        if let Message::Notification { method, .. } = m {
            assert_eq!(method, "event");
            send(
                w,
                Message::Notification {
                    method: "commands.changed".into(),
                    params: json!({"text": ["hello"]}),
                },
            );
            send(
                w,
                Message::Request {
                    id: 9,
                    method: "app.status_message".into(),
                    params: json!({"message": "hi"}),
                },
            );
            writeln!(w, "not json").unwrap();
        }
    });
    peer.notify("event", json!({"name": "on_load"})).unwrap();
    let mut got = Vec::new();
    for _ in 0..200 {
        got.extend(peer.poll());
        if got.len() >= 2 && !peer.take_garbage().is_empty() {
            break;
        }
        thread::sleep(Duration::from_millis(5));
    }
    assert_eq!(
        got,
        [
            Incoming::Notification {
                method: "commands.changed".into(),
                params: json!({"text": ["hello"]})
            },
            Incoming::Request {
                id: 9,
                method: "app.status_message".into(),
                params: json!({"message": "hi"})
            },
        ]
    );
    assert!(wakes.load(Ordering::SeqCst) >= 2);
    peer.respond(9, Ok(Value::Null)).unwrap();
}

#[test]
fn notifications_during_a_call_wait_for_the_next_poll() {
    let (mut peer, _) = fake_host(|m, w| {
        if let Message::Request { id, .. } = m {
            send(
                w,
                Message::Notification {
                    method: "log".into(),
                    params: json!({"message": "x"}),
                },
            );
            send(
                w,
                Message::Response {
                    id,
                    result: Ok(Value::Null),
                },
            );
        }
    });
    peer.call("x", Value::Null, Duration::from_secs(5), &mut no_serve)
        .unwrap();
    assert_eq!(
        peer.poll(),
        [Incoming::Notification {
            method: "log".into(),
            params: json!({"message": "x"})
        }]
    );
}

#[test]
fn a_closed_peer_reports_closed() {
    let (r, w) = std::io::pipe().unwrap();
    let (_, sink) = std::io::pipe().unwrap();
    drop(w);
    let mut peer = Peer::new(BufReader::new(r), sink, Arc::new(|| {}));
    assert_eq!(
        peer.call("x", Value::Null, Duration::from_secs(5), &mut no_serve),
        Err(CallError::Closed)
    );
    assert!(peer.is_closed());
}

/// A real child process: a tiny Python echo host (skipped without python3).
#[test]
fn host_process_speaks_over_stdio() {
    let Ok(out) = std::process::Command::new("python3")
        .arg("--version")
        .output()
    else {
        eprintln!("python3 not found; skipping");
        return;
    };
    if !out.status.success() {
        return;
    }
    let script = r#"
import sys, json
sys.stderr.write("host up\n"); sys.stderr.flush()
for line in sys.stdin:
    m = json.loads(line)
    if m.get("method") == "add":
        sys.stdout.write(json.dumps({"id": 1, "method": "twice", "params": m["params"]}) + "\n")
        sys.stdout.flush()
        r = json.loads(sys.stdin.readline())
        sys.stdout.write(json.dumps({"id": m["id"], "result": r["result"] + 1}) + "\n")
        sys.stdout.flush()
    elif m.get("method") == "quit":
        break
"#;
    let mut cmd = std::process::Command::new("python3");
    cmd.arg("-u").arg("-c").arg(script);
    let logs = Arc::new(Mutex::new(Vec::<String>::new()));
    let l2 = logs.clone();
    let mut host = HostProcess::spawn(
        cmd,
        Arc::new(|| {}),
        Arc::new(move |l: &str| l2.lock().unwrap().push(l.to_owned())),
    )
    .unwrap();
    let r = host
        .peer
        // Generous: a cold Python start on a CI runner (Windows with virus
        // scanning) can take well over 10 s.
        .call("add", json!(20), Duration::from_secs(60), &mut |m, p| {
            assert_eq!(m, "twice");
            Ok(json!(p.as_i64().unwrap() * 2))
        })
        .unwrap();
    assert_eq!(r, json!(41));
    host.peer.notify("quit", Value::Null).unwrap();
    host.shutdown(Duration::from_secs(5));
    assert!(!host.is_running());
    assert_eq!(
        logs.lock().unwrap().first().map(String::as_str),
        Some("host up")
    );
}

/// While waiting in `call_nested_only`, a request the host marks as
/// independent (`_hl_top`) is left for `poll`; nested ones are served.
#[test]
fn independent_requests_wait_for_poll_in_a_restricted_call() {
    let (mut peer, _) = fake_host({
        let mut pending = None;
        move |m, w| match m {
            Message::Request { id, .. } => {
                pending = Some(id);
                send(
                    w,
                    Message::Request {
                        id: 1,
                        method: "window.find_output_panel".into(),
                        params: json!({"_hl_top": true}),
                    },
                );
                send(
                    w,
                    Message::Request {
                        id: 2,
                        method: "view.size".into(),
                        params: json!({}),
                    },
                );
            }
            Message::Response { id: 2, .. } => send(
                w,
                Message::Response {
                    id: pending.unwrap(),
                    result: Ok(json!(true)),
                },
            ),
            _ => {}
        }
    });
    let mut served = Vec::new();
    let r = peer.call_nested_only(
        "command.query",
        json!({}),
        Duration::from_secs(5),
        &mut |m, _| {
            served.push(m.to_owned());
            Ok(json!(1))
        },
    );
    assert_eq!(r, Ok(json!(true)));
    assert_eq!(served, vec!["view.size".to_owned()]);
    let later = peer.poll();
    assert!(matches!(
        later.as_slice(),
        [Incoming::Request { id: 1, method, .. }] if method == "window.find_output_panel"
    ));
}

/// What a restricted call left for later is answered by the next ordinary
/// call, before it waits: the host may need that answer to get to it.
#[test]
fn an_ordinary_call_answers_what_a_restricted_one_put_off() {
    let (mut peer, _) = fake_host({
        let mut waiting = None;
        let mut answer = None;
        move |m, w| match m {
            Message::Request { id, method, .. } if method == "query" => {
                send(
                    w,
                    Message::Notification {
                        method: "log".into(),
                        params: json!({}),
                    },
                );
                send(
                    w,
                    Message::Request {
                        id: 1,
                        method: "view.size".into(),
                        params: json!({"_hl_top": true}),
                    },
                );
                send(
                    w,
                    Message::Response {
                        id,
                        result: Ok(json!(true)),
                    },
                );
            }
            // Gets its turn only once request 1 is answered.
            Message::Request { id, .. } => match answer.take() {
                Some(result) => send(w, Message::Response { id, result }),
                None => waiting = Some(id),
            },
            Message::Response { id: 1, result } => match waiting.take() {
                Some(id) => send(w, Message::Response { id, result }),
                None => answer = Some(result),
            },
            _ => {}
        }
    });
    let wait = Duration::from_secs(5);
    let r = peer.call_nested_only("query", json!({}), wait, &mut |_, _| Ok(json!(0)));
    assert_eq!(r, Ok(json!(true)));
    let r = peer.call("completions", json!({}), wait, &mut |m, _| {
        assert_eq!(m, "view.size");
        Ok(json!(7))
    });
    assert_eq!(r, Ok(json!(7)));
    // Only the notification is left.
    assert!(matches!(
        peer.poll().as_slice(),
        [Incoming::Notification { method, .. }] if method == "log"
    ));
}
