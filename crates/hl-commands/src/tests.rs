use super::*;
use hl_resources::Platform;
use serde_json::{Value, json};
use std::cell::RefCell;
use std::rc::Rc;

type A = Vec<String>;
type W = Vec<String>;
type T = String;
type Reg = Registry<A, W, T>;

fn tag(scope: &'static str) -> Box<dyn Command<Vec<String>>> {
    Box::new(FnCommand(move |c: &mut Vec<String>, _a: &Value| {
        c.push(scope.into());
        CommandOutcome::Handled
    }))
}

fn text_insert() -> Box<dyn Command<String>> {
    Box::new(FnCommand(|t: &mut String, a: &Value| {
        t.push_str(a["characters"].as_str().unwrap_or(""));
        CommandOutcome::Handled
    }))
}

struct Fixture {
    app: A,
    win: W,
    view: T,
}
impl Fixture {
    fn new() -> Self {
        Fixture {
            app: vec![],
            win: vec![],
            view: String::new(),
        }
    }
    fn ctx(&mut self, with_view: bool) -> Ctx<'_, A, W, T> {
        Ctx {
            app: &mut self.app,
            window: &mut self.win,
            view: with_view.then_some(&mut self.view),
            window_id: 1,
            view_id: with_view.then_some(7),
        }
    }
}

#[test]
fn dispatch_order_text_window_app() {
    let mut r = Reg::new();
    r.register_application("a", tag("app"));
    r.register_window("a", tag("win"));
    r.register_window("w", tag("win"));
    r.register_text("a", text_insert());
    r.register_text("t", text_insert());
    let mut f = Fixture::new();
    // text shadows window shadows app
    let d = r.run(&mut f.ctx(true), "a", &json!({"characters": "x"}));
    assert!(matches!(
        d,
        Dispatch::Ran {
            scope: Scope::Text,
            ..
        }
    ));
    assert_eq!(f.view, "x");
    // without a view, window wins
    let d = r.run(&mut f.ctx(false), "a", &Value::Null);
    assert!(matches!(
        d,
        Dispatch::Ran {
            scope: Scope::Window,
            ..
        }
    ));
    assert_eq!(f.win, vec!["win"]);
    // text-only command without view is unknown
    assert_eq!(
        r.run(&mut f.ctx(false), "t", &Value::Null),
        Dispatch::Unknown
    );
    assert_eq!(
        r.run(&mut f.ctx(true), "nope", &Value::Null),
        Dispatch::Unknown
    );
    assert_eq!(r.names(Scope::Window), vec!["a", "w"]);
}

#[test]
fn falls_back_to_application() {
    let mut r = Reg::new();
    r.register_application("q", tag("app"));
    let mut f = Fixture::new();
    let d = r.run(&mut f.ctx(true), "q", &Value::Null);
    assert!(matches!(
        d,
        Dispatch::Ran {
            scope: Scope::Application,
            ..
        }
    ));
    assert_eq!(f.app, vec!["app"]);
}

struct Gate {
    enabled: bool,
    visible: bool,
    checked: bool,
}
impl Command<String> for Gate {
    fn run(&mut self, _c: &mut String, _a: &Value) -> CommandOutcome {
        CommandOutcome::Handled
    }
    fn is_enabled(&self, c: &String, _a: &Value) -> bool {
        self.enabled && c != "locked"
    }
    fn is_visible(&self, _c: &String, _a: &Value) -> bool {
        self.visible
    }
    fn is_checked(&self, _c: &String, a: &Value) -> bool {
        self.checked && a.get("on").is_some()
    }
    fn description(&self, _c: &String, a: &Value) -> Option<String> {
        a.get("d").and_then(Value::as_str).map(str::to_owned)
    }
}

#[test]
fn enabled_visible_checked_description() {
    let mut r = Reg::new();
    r.register_text(
        "g",
        Box::new(Gate {
            enabled: true,
            visible: true,
            checked: true,
        }),
    );
    r.register_text(
        "hidden",
        Box::new(Gate {
            enabled: true,
            visible: false,
            checked: false,
        }),
    );
    let (a, w, mut t) = (vec![], vec![], String::from("ok"));
    let env = Env {
        app: &a,
        window: &w,
        view: Some(&t),
    };
    assert!(r.is_enabled(&env, "g", &Value::Null));
    assert!(r.is_visible(&env, "g", &Value::Null));
    assert!(!r.is_checked(&env, "g", &Value::Null));
    assert!(r.is_checked(&env, "g", &json!({"on": 1})));
    assert!(!r.is_visible(&env, "hidden", &Value::Null));
    assert_eq!(
        r.description(&env, "g", &json!({"d": "Hi"})),
        Some("Hi".into())
    );
    assert!(!r.is_enabled(&env, "missing", &Value::Null));
    assert!(r.query(&env, "missing", &Value::Null).is_none());
    t = "locked".into();
    let env = Env {
        app: &a,
        window: &w,
        view: Some(&t),
    };
    assert!(!r.is_enabled(&env, "g", &Value::Null));
    // text commands are invisible to queries without a view
    let env = Env {
        app: &a,
        window: &w,
        view: None,
    };
    assert!(r.query(&env, "g", &Value::Null).is_none());
}

struct Rewriter {
    log: Rc<RefCell<Vec<String>>>,
}
impl CommandListener<W, T> for Rewriter {
    fn on_text_command(&mut self, _w: &W, _v: &T, name: &str, _a: &Value) -> Hook {
        match name {
            "old" => Hook::Replace {
                name: "new".into(),
                args: json!({"characters": "N"}),
            },
            "blocked" => Hook::Cancel,
            _ => Hook::Pass,
        }
    }
    fn on_window_command(&mut self, _w: &W, name: &str, _a: &Value) -> Hook {
        if name == "wblocked" {
            Hook::Cancel
        } else {
            Hook::Pass
        }
    }
    fn on_post_text_command(&mut self, _w: &W, _v: &T, name: &str, _a: &Value) {
        self.log.borrow_mut().push(format!("post_text:{name}"));
    }
    fn on_post_window_command(&mut self, _w: &W, name: &str, _a: &Value) {
        self.log.borrow_mut().push(format!("post_window:{name}"));
    }
}

#[test]
fn listeners_rewrite_cancel_and_post() {
    let log = Rc::new(RefCell::new(vec![]));
    let mut r = Reg::new();
    r.add_listener(Box::new(Rewriter { log: log.clone() }));
    // a second listener must not see an already-decided verdict's effect
    r.add_listener(Box::new(Rewriter { log: log.clone() }));
    for n in ["old", "new", "blocked", "plain"] {
        r.register_text(n, text_insert());
    }
    r.register_window("wblocked", tag("w"));
    r.register_window("wok", tag("w"));
    let mut f = Fixture::new();

    let d = r.run(&mut f.ctx(true), "old", &json!({"characters": "O"}));
    assert_eq!(f.view, "N");
    match d {
        Dispatch::Ran { name, .. } => assert_eq!(name, "new"),
        other => panic!("{other:?}"),
    }
    assert_eq!(r.last_command(7).map(|(n, _)| n), Some("new"));

    assert_eq!(
        r.run(&mut f.ctx(true), "blocked", &Value::Null),
        Dispatch::Cancelled
    );
    assert_eq!(f.view, "N");
    assert_eq!(
        r.run(&mut f.ctx(false), "wblocked", &Value::Null),
        Dispatch::Cancelled
    );
    assert!(f.win.is_empty());

    r.run(&mut f.ctx(false), "wok", &Value::Null);
    assert_eq!(
        *log.borrow(),
        vec![
            "post_text:new",
            "post_text:new",
            "post_window:wok",
            "post_window:wok"
        ]
    );
}

#[test]
fn replacement_must_exist_in_same_scope() {
    struct ToApp;
    impl CommandListener<W, T> for ToApp {
        fn on_text_command(&mut self, _: &W, _: &T, _: &str, _: &Value) -> Hook {
            Hook::Replace {
                name: "only_app".into(),
                args: Value::Null,
            }
        }
    }
    let mut r = Reg::new();
    r.register_text("t", text_insert());
    r.register_application("only_app", tag("app"));
    r.add_listener(Box::new(ToApp));
    let mut f = Fixture::new();
    assert_eq!(
        r.run(&mut f.ctx(true), "t", &Value::Null),
        Dispatch::Unknown
    );
    assert!(f.app.is_empty());
}

#[test]
fn last_command_tracking() {
    let mut r = Reg::new();
    r.register_text("t", text_insert());
    r.register_window("w", tag("w"));
    r.register_application("a", tag("a"));
    r.register_text(
        "bad",
        Box::new(FnCommand(|_: &mut String, _: &Value| {
            CommandOutcome::Error("no".into())
        })),
    );
    let mut f = Fixture::new();
    assert!(r.last_command(7).is_none());
    r.run(&mut f.ctx(true), "t", &json!({"characters": "a"}));
    r.run(&mut f.ctx(true), "w", &Value::Null);
    r.run(&mut f.ctx(true), "a", &Value::Null);
    let d = r.run(&mut f.ctx(true), "bad", &Value::Null);
    assert!(matches!(
        d,
        Dispatch::Ran {
            outcome: CommandOutcome::Error(_),
            ..
        }
    ));
    assert_eq!(r.last_command(7), Some(("t", &json!({"characters": "a"}))));
    assert_eq!(r.last_command(8), None);
    assert_eq!(r.last_window_command(1).map(|x| x.0), Some("w"));
    assert_eq!(r.last_application_command().map(|x| x.0), Some("a"));
    r.forget_view(7);
    assert!(r.last_command(7).is_none());
    r.forget_window(1);
    assert!(r.last_window_command(1).is_none());
}

#[test]
fn macro_parse() {
    let m = Macro::parse(
        r#"[ // comment
        {"command": "move", "args": {"by": "lines", "forward": true}},
        {"command": "undo"},
    ]"#,
    )
    .unwrap();
    assert_eq!(m.steps.len(), 2);
    assert_eq!(m.steps[0].args["by"], "lines");
    assert!(m.steps[1].args.is_null());
    let round = Macro::parse(&m.to_json_string()).unwrap();
    assert_eq!(round, m);
    assert!(matches!(Macro::parse("{}"), Err(MacroError::Parse(_))));
    assert!(matches!(
        Macro::parse(r#"[{"args": {}}]"#),
        Err(MacroError::Parse(_))
    ));
    assert!(matches!(Macro::parse("[1"), Err(MacroError::Parse(_))));
    assert!(!MacroError::NoView.to_string().is_empty());
}

#[test]
fn macro_run() {
    let mut r = Reg::new();
    r.register_text("insert", text_insert());
    r.register_text(
        "fail",
        Box::new(FnCommand(|_: &mut String, _: &Value| {
            CommandOutcome::Error("boom".into())
        })),
    );
    r.register_window("win_only", tag("w"));
    let mut f = Fixture::new();
    let m = Macro::parse(
        r#"[{"command":"insert","args":{"characters":"ab"}},{"command":"insert","args":{"characters":"c"}}]"#,
    )
    .unwrap();
    assert_eq!(r.run_macro(&mut f.ctx(true), &m), Ok(2));
    assert_eq!(f.view, "abc");
    assert_eq!(r.run_macro(&mut f.ctx(false), &m), Err(MacroError::NoView));
    // window commands are not text commands
    let m = Macro::parse(r#"[{"command":"win_only"}]"#).unwrap();
    assert!(matches!(
        r.run_macro(&mut f.ctx(true), &m),
        Err(MacroError::Unknown { index: 0, .. })
    ));
    let m = Macro::parse(r#"[{"command":"insert","args":{"characters":"z"}},{"command":"fail"}]"#)
        .unwrap();
    assert_eq!(
        r.run_macro(&mut f.ctx(true), &m),
        Err(MacroError::Failed {
            index: 1,
            message: "boom".into()
        })
    );
    assert_eq!(f.view, "abcz");
    assert_eq!(r.run_recorded_macro(&mut f.ctx(true)), Ok(0));
}

#[test]
fn macro_recording_coalesces() {
    let mut r = Reg::new();
    r.register_text("insert", text_insert());
    r.register_text(
        "left_delete",
        Box::new(FnCommand(|_: &mut String, _: &Value| {
            CommandOutcome::Handled
        })),
    );
    r.register_text(
        "toggle_record_macro",
        Box::new(FnCommand(|_: &mut String, _: &Value| {
            CommandOutcome::Handled
        })),
    );
    let mut f = Fixture::new();
    let typed = |r: &mut Reg, f: &mut Fixture, s: &str| {
        r.run(&mut f.ctx(true), "insert", &json!({"characters": s}));
    };
    typed(&mut r, &mut f, "ignored");
    assert!(r.toggle_record_macro());
    assert!(r.is_recording());
    for c in ["h", "i", "!"] {
        typed(&mut r, &mut f, c);
    }
    r.run(&mut f.ctx(true), "left_delete", &Value::Null);
    r.run(&mut f.ctx(true), "toggle_record_macro", &Value::Null);
    typed(&mut r, &mut f, "x");
    typed(&mut r, &mut f, "y");
    typed(&mut r, &mut f, "paste");
    assert!(!r.toggle_record_macro());
    let m = r.recorded_macro().unwrap().clone();
    assert_eq!(m.steps.len(), 4, "{m:?}");
    assert_eq!(m.steps[0].args, json!({"characters": "hi!"}));
    assert_eq!(m.steps[1].command, "left_delete");
    assert_eq!(m.steps[2].args, json!({"characters": "xy"}));
    assert_eq!(m.steps[3].args, json!({"characters": "paste"}));
    // playback is not recorded while recording
    f.view.clear();
    r.toggle_record_macro();
    r.run_recorded_macro(&mut f.ctx(true)).unwrap();
    r.toggle_record_macro();
    assert_eq!(r.recorded_macro().unwrap().steps.len(), 0);
    r.set_macro(m);
    assert!(r.save_macro_json().unwrap().contains("hi!"));
}

#[test]
fn palette_platform_filter_and_merge() {
    let a = r#"[
        {"caption": "One", "command": "one"},
        {"caption": "Mac", "command": "mac", "platform": "OSX"},
        {"caption": "NotMac", "command": "nm", "platform": "!OSX"},
        {"caption": "Win", "command": "win", "platform": "Windows"},
        {"caption": "Multi", "command": "multi", "platform": ["Linux", "Windows"]},
        {"caption": "Bad"}
    ]"#;
    let b = r#"[{"caption": "Two", "command": "two", "args": {"k": 1}}]"#;
    let caps = |p: Platform| -> Vec<String> {
        Palette::from_sources([("a", a), ("b", b)], p)
            .entries
            .into_iter()
            .map(|e| e.caption)
            .collect()
    };
    assert_eq!(caps(Platform::Osx), ["One", "Mac", "Two"]);
    assert_eq!(
        caps(Platform::Windows),
        ["One", "NotMac", "Win", "Multi", "Two"]
    );
    assert_eq!(caps(Platform::Linux), ["One", "NotMac", "Multi", "Two"]);
    let p = Palette::from_sources([("a", a), ("broken", "[{"), ("b", b)], Platform::Osx);
    assert_eq!(p.errors.len(), 2);
    assert_eq!(p.entries.last().unwrap().args, json!({"k": 1}));
    assert_eq!(p.entries[0].args, json!({}));
}

#[test]
fn palette_visible_filters_and_describes() {
    let mut r = Reg::new();
    r.register_text(
        "g",
        Box::new(Gate {
            enabled: true,
            visible: true,
            checked: false,
        }),
    );
    r.register_text(
        "off",
        Box::new(Gate {
            enabled: false,
            visible: true,
            checked: false,
        }),
    );
    r.register_text(
        "hid",
        Box::new(Gate {
            enabled: true,
            visible: false,
            checked: false,
        }),
    );
    let p = Palette::from_sources(
        [(
            "x",
            r#"[
            {"caption":"G","command":"g"},
            {"caption":"G2","command":"g","args":{"d":"Described"}},
            {"caption":"Off","command":"off"},
            {"caption":"Hid","command":"hid"},
            {"caption":"Unknown","command":"zzz"}]"#,
        )],
        Platform::Osx,
    );
    let (a, w, t) = (vec![], vec![], String::new());
    let env = Env {
        app: &a,
        window: &w,
        view: Some(&t),
    };
    let caps: Vec<_> = p.visible(&r, &env).into_iter().map(|e| e.caption).collect();
    assert_eq!(caps, ["G", "Described"]);
}

const MENU_A: &str = r#"[
    {"id": "file", "caption": "&File", "children": [
        {"id": "new", "caption": "&New", "command": "new_file"},
        {"caption": "-"},
        {"id": "save", "caption": "&Save", "command": "save"}
    ]},
    {"id": "edit", "caption": "&Edit", "children": []}
]"#;
const MENU_B: &str = r#"[
    {"id": "edit", "children": [{"id": "undo", "caption": "Undo", "command": "undo"}]},
    {"id": "file", "caption": "Ignored", "children": [
        {"id": "save", "caption": "Dup", "children": [{"caption": "Deep", "command": "deep"}]},
        {"id": "quit", "caption": "Quit", "command": "exit", "platform": "!OSX"},
        {"caption": "No id", "command": "x"}
    ]},
    {"caption": "Free", "command": "free"}
]"#;

#[test]
fn menu_id_merge() {
    let m = Menu::from_sources([("a", MENU_A), ("b", MENU_B)], Platform::Osx);
    assert_eq!(m.items.len(), 3);
    let file = &m.items[0];
    assert_eq!(file.caption.as_deref(), Some("File"), "earlier scalar wins");
    assert_eq!(file.mnemonic, Some('F'));
    let ids: Vec<_> = file
        .children
        .iter()
        .map(|c| c.id.as_deref().or(Some("-")))
        .collect();
    assert_eq!(ids, [Some("new"), Some("-"), Some("save"), Some("-")]);
    let save = &file.children[2];
    assert_eq!(save.caption.as_deref(), Some("Save"));
    assert_eq!(save.command.as_deref(), Some("save"));
    assert_eq!(save.children.len(), 1);
    assert_eq!(m.items[1].children[0].id.as_deref(), Some("undo"));
    assert_eq!(m.items[2].caption.as_deref(), Some("Free"));
    // platform filter
    let w = Menu::from_sources([("a", MENU_A), ("b", MENU_B)], Platform::Windows);
    assert!(
        w.items[0]
            .children
            .iter()
            .any(|c| c.id.as_deref() == Some("quit"))
    );
}

#[test]
fn mnemonic_parsing() {
    assert_eq!(parse_caption_pub("&File"), ("File".into(), Some('F')));
    assert_eq!(
        parse_caption_pub("Save &As…"),
        ("Save As…".into(), Some('A'))
    );
    assert_eq!(
        parse_caption_pub("Tom && Jerry"),
        ("Tom & Jerry".into(), None)
    );
    assert_eq!(parse_caption_pub("&&&Go"), ("&Go".into(), Some('G')));
    assert_eq!(parse_caption_pub("End&"), ("End".into(), None));
    assert_eq!(parse_caption_pub("A&b&c"), ("Abc".into(), Some('b')));
    let m = Menu::from_sources(
        [("a", r#"[{"caption":"Plain","mnemonic":"P","command":"x"}]"#)],
        Platform::Osx,
    );
    assert_eq!(m.items[0].mnemonic, Some('P'));
}

fn parse_caption_pub(s: &str) -> (String, Option<char>) {
    menu::parse_caption(s)
}

#[test]
fn menu_resolve_states() {
    let mut r = Reg::new();
    r.register_text(
        "on",
        Box::new(Gate {
            enabled: true,
            visible: true,
            checked: true,
        }),
    );
    r.register_text(
        "off",
        Box::new(Gate {
            enabled: false,
            visible: true,
            checked: false,
        }),
    );
    r.register_text(
        "hid",
        Box::new(Gate {
            enabled: true,
            visible: false,
            checked: false,
        }),
    );
    let m = Menu::from_sources(
        [(
            "m",
            r#"[{"id":"top","caption":"&Top","children":[
                {"caption":"-"},
                {"caption":"On","command":"on","args":{"on":1},"checkbox":true},
                {"caption":"-"},
                {"caption":"-"},
                {"caption":"Hid","command":"hid"},
                {"caption":"-"},
                {"caption":"Off","command":"off"},
                {"caption":"Desc","command":"on","args":{"d":"&Renamed"}},
                {"caption":"Missing","command":"nope"},
                {"caption":"-"}
            ]},
            {"caption":"Empty","children":[{"caption":"H","command":"hid"}]}]"#,
        )],
        Platform::Osx,
    );
    let (a, w, t) = (vec![], vec![], String::new());
    let env = Env {
        app: &a,
        window: &w,
        view: Some(&t),
    };
    let items = m.resolve(&r, &env);
    let top = &items[0];
    assert!(top.visible && top.enabled);
    let vis: Vec<_> = top.children.iter().map(|c| c.visible).collect();
    // sep(lead) on sep sep hid sep off desc missing sep(trail)
    assert_eq!(
        vis,
        [
            false, true, true, false, false, false, true, true, true, false
        ]
    );
    let on = &top.children[1];
    assert!(on.enabled && on.checked);
    assert!(!top.children[6].enabled);
    assert_eq!(top.children[7].caption, "Renamed");
    let missing = &top.children[8];
    assert!(missing.visible && !missing.enabled);
    assert!(
        !items[1].visible,
        "submenu with no visible children is hidden"
    );
}

#[test]
fn embedded_defaults_parse() {
    for p in [Platform::Osx, Platform::Windows, Platform::Linux] {
        let pal = Palette::builtin(p);
        assert!(pal.errors.is_empty(), "{:?}", pal.errors);
        assert!(pal.entries.len() > 30);
        let main = Menu::builtin_main(p);
        assert!(main.errors.is_empty(), "{:?}", main.errors);
        let ids: Vec<_> = main.items.iter().filter_map(|i| i.id.as_deref()).collect();
        assert_eq!(
            ids,
            [
                "file",
                "edit",
                "selection",
                "find",
                "view",
                "goto",
                "tools",
                "project",
                "debug",
                "preferences",
                "help"
            ]
        );
        let ctx = Menu::builtin_context(p);
        assert!(ctx.errors.is_empty());
        assert_eq!(ctx.items.len(), 5);
    }
    // exit is non-OSX only
    let has_exit = |p| {
        Palette::builtin(p)
            .entries
            .iter()
            .any(|e| e.command == "exit")
    };
    assert!(!has_exit(Platform::Osx) && has_exit(Platform::Linux));
    // word wrap is a checkbox
    let main = Menu::builtin_main(Platform::Osx);
    let view = main
        .items
        .iter()
        .find(|i| i.id.as_deref() == Some("view"))
        .unwrap();
    assert!(
        view.children
            .iter()
            .any(|c| c.id.as_deref() == Some("word_wrap") && c.checkbox)
    );
}
