use hl_style::Rgba;
use hl_ui::widgets::Container;
use hl_ui::widgets::find_panel::{FindMode, FindOption, FindPanel, FindPanelOptions};
use hl_ui::*;
use serde_json::{Value, json};

struct Style;
impl StyleResolver for Style {
    fn resolve(&self, _path: &[ElementRef<'_>]) -> ElementStyle {
        ElementStyle {
            fg: Some(Rgba::WHITE),
            ..ElementStyle::default()
        }
    }
}

fn relayout(ui: &mut Ui) {
    ui.set_viewport(Size::new(1000.0, 800.0), 1.0, 10.0);
    let mut text = MonoMeasure;
    ui.layout(&mut LayoutEnv {
        styles: &Style,
        text: &mut text,
    });
}

fn setup(mode: FindMode) -> (Ui, NodeId) {
    let mut ui = Ui::new("window", Container);
    let root = ui.root();
    let panel = FindPanel::build(&mut ui, root, mode);
    FindPanel::focus_find(&mut ui, panel);
    relayout(&mut ui);
    (ui, panel)
}

/// Actions from `take_actions` plus `sync`.
fn sync(ui: &mut Ui, panel: NodeId) -> Vec<Action> {
    let mut a = ui.take_actions();
    a.extend(FindPanel::sync(ui, panel));
    relayout(ui);
    a
}

fn key(ui: &mut Ui, panel: NodeId, code: KeyCode, mods: Mods) -> Vec<Action> {
    ui.dispatch(&Event::Key(KeyInput { code, mods }));
    sync(ui, panel)
}

fn plain(ui: &mut Ui, panel: NodeId, code: KeyCode) -> Vec<Action> {
    key(ui, panel, code, Mods::default())
}

fn alt() -> Mods {
    Mods {
        alt: true,
        ..Mods::default()
    }
}

fn typed(ui: &mut Ui, panel: NodeId, s: &str) -> Vec<Action> {
    ui.dispatch(&Event::Text(s.into()));
    sync(ui, panel)
}

fn click(ui: &mut Ui, id: NodeId) {
    let r = ui.rect(id).unwrap();
    let pos = Point::new(r.x + r.w / 2.0, r.y + r.h / 2.0);
    ui.dispatch(&Event::PointerDown {
        pos,
        button: MouseButton::Left,
        clicks: 1,
        mods: Mods::default(),
    });
    ui.dispatch(&Event::PointerUp {
        pos,
        button: MouseButton::Left,
        mods: Mods::default(),
    });
}

fn find_button(ui: &Ui, panel: NodeId, label: &str, nth: usize) -> NodeId {
    let mut all = Vec::new();
    fn walk(ui: &Ui, id: NodeId, label: &str, out: &mut Vec<NodeId>) {
        if let Some(b) = ui.widget::<hl_ui::widgets::Button>(id)
            && b.label == label
        {
            out.push(id);
        }
        for &c in ui.children(id) {
            walk(ui, c, label, out);
        }
    }
    walk(ui, panel, label, &mut all);
    all[nth]
}

fn hidden(ui: &mut Ui, id: NodeId) -> bool {
    ui.layout_mut(id).unwrap().hidden
}

fn names(a: &[Action]) -> Vec<&str> {
    a.iter().map(|a| a.command.as_str()).collect()
}

fn opts_json(o: FindPanelOptions) -> Value {
    json!({
        "regex": o.regex, "case_sensitive": o.case_sensitive, "whole_word": o.whole_word,
        "wrap": o.wrap, "in_selection": o.in_selection, "highlight_matches": o.highlight_matches,
        "preserve_case": o.preserve_case,
    })
}

fn with_opts(mut base: Value, o: FindPanelOptions) -> Value {
    let m = base.as_object_mut().unwrap();
    for (k, v) in opts_json(o).as_object().unwrap() {
        m.insert(k.clone(), v.clone());
    }
    base
}

#[test]
fn mode_switching_toggles_visibility() {
    let (mut ui, panel) = setup(FindMode::Find);
    let replace = FindPanel::replace_field(&ui, panel).unwrap();
    let where_ = FindPanel::where_field(&ui, panel).unwrap();
    let replace_row = ui.parent(replace).unwrap();
    let where_row = ui.parent(where_).unwrap();
    let replace_btn = find_button(&ui, panel, "Replace", 0);
    let find_files_btn = find_button(&ui, panel, "Find", 1);
    let find_btn = find_button(&ui, panel, "Find", 0);

    assert!(hidden(&mut ui, replace_row) && hidden(&mut ui, where_row));
    assert!(!hidden(&mut ui, find_btn) && hidden(&mut ui, find_files_btn));

    FindPanel::set_mode(&mut ui, panel, FindMode::Replace);
    assert_eq!(FindPanel::mode(&ui, panel), Some(FindMode::Replace));
    assert!(!hidden(&mut ui, replace_row) && hidden(&mut ui, where_row));
    assert!(!hidden(&mut ui, replace_btn) && hidden(&mut ui, find_files_btn));

    FindPanel::set_mode(&mut ui, panel, FindMode::FindInFiles);
    assert!(!hidden(&mut ui, replace_row) && !hidden(&mut ui, where_row));
    assert!(hidden(&mut ui, find_btn) && !hidden(&mut ui, find_files_btn));
    // Replace-mode only buttons ("Replace" of the replace row) are hidden.
    assert!(hidden(&mut ui, replace_btn));
}

#[test]
fn mode_switch_moves_focus_off_hidden_field() {
    let (mut ui, panel) = setup(FindMode::Replace);
    let replace = FindPanel::replace_field(&ui, panel).unwrap();
    ui.set_focus(Some(replace));
    FindPanel::set_mode(&mut ui, panel, FindMode::Find);
    assert_eq!(ui.focused(), FindPanel::find_field(&ui, panel));
}

#[test]
fn enter_find_next_with_options() {
    let (mut ui, panel) = setup(FindMode::Find);
    typed(&mut ui, panel, "foo");
    let acts = plain(&mut ui, panel, KeyCode::Enter);
    assert_eq!(names(&acts), ["find_next"]);
    assert_eq!(
        acts[0].args,
        with_opts(json!({"pattern": "foo"}), FindPanelOptions::default())
    );
}

#[test]
fn shift_enter_and_alt_enter() {
    let (mut ui, panel) = setup(FindMode::Find);
    typed(&mut ui, panel, "x");
    let acts = key(
        &mut ui,
        panel,
        KeyCode::Enter,
        Mods {
            shift: true,
            ..Mods::default()
        },
    );
    assert_eq!(names(&acts), ["find_prev"]);
    assert_eq!(acts[0].args["pattern"], "x");
    let acts = key(&mut ui, panel, KeyCode::Enter, alt());
    assert_eq!(names(&acts), ["find_all"]);
    assert_eq!(acts[0].args["pattern"], "x");
}

#[test]
fn escape_hides() {
    let (mut ui, panel) = setup(FindMode::Find);
    let acts = plain(&mut ui, panel, KeyCode::Escape);
    assert_eq!(names(&acts), ["hide_panel"]);
    assert_eq!(acts[0].args, json!({}));
}

#[test]
fn replace_enter_in_fields_and_replace_all() {
    let (mut ui, panel) = setup(FindMode::Replace);
    typed(&mut ui, panel, "a");
    let replace = FindPanel::replace_field(&ui, panel).unwrap();
    ui.set_focus(Some(replace));
    typed(&mut ui, panel, "b");
    let acts = plain(&mut ui, panel, KeyCode::Enter);
    assert_eq!(names(&acts), ["replace_next"]);
    assert_eq!(
        acts[0].args,
        with_opts(
            json!({"pattern": "a", "replacement": "b"}),
            FindPanelOptions::default()
        )
    );
    let acts = key(
        &mut ui,
        panel,
        KeyCode::Enter,
        Mods {
            alt: true,
            ctrl: true,
            super_: true,
            ..Mods::default()
        },
    );
    assert_eq!(names(&acts), ["replace_all"]);
    assert_eq!(acts[0].args["replacement"], "b");
    // Enter in the find field is a plain find.
    FindPanel::focus_find(&mut ui, panel);
    let acts = plain(&mut ui, panel, KeyCode::Enter);
    assert_eq!(names(&acts), ["find_next"]);
}

#[test]
fn buttons_carry_current_state() {
    let (mut ui, panel) = setup(FindMode::Replace);
    typed(&mut ui, panel, "pat");
    FindPanel::set_replacement(&mut ui, panel, "rep");
    sync(&mut ui, panel);
    let mut o = FindPanel::options(&ui, panel);
    o.regex = true;
    FindPanel::set_options(&mut ui, panel, o);

    for (label, nth, cmd) in [
        ("Find", 0, "find_next"),
        ("Find Prev", 0, "find_prev"),
        ("Find All", 0, "find_all"),
        ("Replace", 0, "replace_next"),
        ("Replace All", 0, "replace_all"),
    ] {
        let b = find_button(&ui, panel, label, nth);
        click(&mut ui, b);
        let acts = ui.take_actions();
        assert_eq!(names(&acts), [cmd], "{label}");
        assert_eq!(acts[0].args["pattern"], "pat");
        assert_eq!(acts[0].args["regex"], true);
        if cmd.starts_with("replace") {
            assert_eq!(acts[0].args["replacement"], "rep");
        }
    }
}

#[test]
fn find_in_files_actions() {
    let (mut ui, panel) = setup(FindMode::FindInFiles);
    typed(&mut ui, panel, "needle");
    FindPanel::set_replacement(&mut ui, panel, "hay");
    FindPanel::set_where(&mut ui, panel, "src, -*.log");
    sync(&mut ui, panel);
    assert_eq!(FindPanel::where_text(&ui, panel), "src, -*.log");

    let acts = plain(&mut ui, panel, KeyCode::Enter);
    assert_eq!(names(&acts), ["find_in_files"]);
    assert_eq!(
        acts[0].args,
        with_opts(
            json!({"pattern": "needle", "where": "src, -*.log"}),
            FindPanelOptions::default()
        )
    );

    let b = find_button(&ui, panel, "Find", 1);
    click(&mut ui, b);
    let acts = ui.take_actions();
    assert_eq!(names(&acts), ["find_in_files"]);
    assert!(acts[0].args.get("replacement").is_none());

    let b = find_button(&ui, panel, "Replace", 1);
    click(&mut ui, b);
    let acts = ui.take_actions();
    assert_eq!(names(&acts), ["find_in_files"]);
    assert_eq!(acts[0].args["replacement"], "hay");
    assert_eq!(acts[0].args["where"], "src, -*.log");
}

#[test]
fn option_toggles_by_click() {
    let (mut ui, panel) = setup(FindMode::Find);
    for opt in FindOption::ALL {
        let node = FindPanel::toggle_node(&ui, panel, opt).unwrap();
        let before = FindPanel::options(&ui, panel).get(opt);
        assert_eq!(ui.attrs(node).unwrap().has("selected"), before);
        click(&mut ui, node);
        sync(&mut ui, panel);
        assert_eq!(FindPanel::options(&ui, panel).get(opt), !before, "{opt:?}");
        assert_eq!(ui.attrs(node).unwrap().has("selected"), !before);
        click(&mut ui, node);
        sync(&mut ui, panel);
        assert_eq!(FindPanel::options(&ui, panel).get(opt), before);
    }
    // The option shows up in the action.
    let node = FindPanel::toggle_node(&ui, panel, FindOption::Regex).unwrap();
    click(&mut ui, node);
    sync(&mut ui, panel);
    FindPanel::focus_find(&mut ui, panel);
    let acts = plain(&mut ui, panel, KeyCode::Enter);
    assert_eq!(acts[0].args["regex"], true);
}

#[test]
fn option_toggles_by_key() {
    let (mut ui, panel) = setup(FindMode::Find);
    for opt in FindOption::ALL {
        let before = FindPanel::options(&ui, panel).get(opt);
        key(&mut ui, panel, KeyCode::Char(opt.key()), alt());
        assert_eq!(FindPanel::options(&ui, panel).get(opt), !before, "{opt:?}");
        let node = FindPanel::toggle_node(&ui, panel, opt).unwrap();
        assert_eq!(ui.attrs(node).unwrap().has("selected"), !before);
    }
    // Uppercase (shift not held) still works; shift+alt is ignored.
    let before = FindPanel::options(&ui, panel).regex;
    key(&mut ui, panel, KeyCode::Char('R'), alt());
    assert_eq!(FindPanel::options(&ui, panel).regex, !before);
    let mut m = alt();
    m.shift = true;
    key(&mut ui, panel, KeyCode::Char('r'), m);
    assert_eq!(FindPanel::options(&ui, panel).regex, !before);
}

#[test]
fn keyboard_activates_focused_toggle() {
    let (mut ui, panel) = setup(FindMode::Find);
    let node = FindPanel::toggle_node(&ui, panel, FindOption::CaseSensitive).unwrap();
    ui.set_focus(Some(node));
    plain(&mut ui, panel, KeyCode::Enter);
    assert!(FindPanel::options(&ui, panel).case_sensitive);
}

#[test]
fn incremental_emits_on_typing() {
    let (mut ui, panel) = setup(FindMode::Find);
    // Off by default.
    assert!(names(&typed(&mut ui, panel, "a")).is_empty());
    FindPanel::set_incremental(&mut ui, panel, true);
    let acts = typed(&mut ui, panel, "b");
    assert_eq!(names(&acts), ["find_incremental"]);
    assert_eq!(
        acts[0].args,
        with_opts(json!({"pattern": "ab"}), FindPanelOptions::default())
    );
    // No change, no emission.
    assert!(names(&sync(&mut ui, panel)).is_empty());
    // Backspace to empty still emits (clears the preview).
    plain(&mut ui, panel, KeyCode::Backspace);
    let acts = plain(&mut ui, panel, KeyCode::Backspace);
    assert_eq!(acts[0].args["pattern"], "");
    // Option toggle re-emits.
    let acts = key(&mut ui, panel, KeyCode::Char('c'), alt());
    assert_eq!(names(&acts), ["find_incremental"]);
    assert_eq!(acts[0].args["case_sensitive"], true);
    // Programmatic changes do not.
    FindPanel::set_pattern(&mut ui, panel, "zzz");
    assert!(names(&sync(&mut ui, panel)).is_empty());
    // Not in Replace mode.
    FindPanel::set_mode(&mut ui, panel, FindMode::Replace);
    assert!(names(&typed(&mut ui, panel, "q")).is_empty());
}

#[test]
fn history_navigation() {
    let (mut ui, panel) = setup(FindMode::Find);
    for p in ["one", "two", "three"] {
        FindPanel::push_history(&mut ui, panel, p);
    }
    FindPanel::push_history(&mut ui, panel, "");
    FindPanel::push_history(&mut ui, panel, "one"); // moves to newest
    assert_eq!(FindPanel::history(&ui, panel), ["two", "three", "one"]);

    typed(&mut ui, panel, "dra");
    plain(&mut ui, panel, KeyCode::Up);
    assert_eq!(FindPanel::pattern(&ui, panel), "one");
    plain(&mut ui, panel, KeyCode::Up);
    assert_eq!(FindPanel::pattern(&ui, panel), "three");
    plain(&mut ui, panel, KeyCode::Up);
    plain(&mut ui, panel, KeyCode::Up);
    assert_eq!(FindPanel::pattern(&ui, panel), "two");
    plain(&mut ui, panel, KeyCode::Down);
    assert_eq!(FindPanel::pattern(&ui, panel), "three");
    plain(&mut ui, panel, KeyCode::Down);
    plain(&mut ui, panel, KeyCode::Down);
    assert_eq!(FindPanel::pattern(&ui, panel), "dra");
    // Typing resets the walk.
    plain(&mut ui, panel, KeyCode::Up);
    typed(&mut ui, panel, "!");
    plain(&mut ui, panel, KeyCode::Up);
    assert_eq!(FindPanel::pattern(&ui, panel), "one");
}

#[test]
fn history_is_capped_and_incremental_sees_it() {
    let (mut ui, panel) = setup(FindMode::Find);
    for i in 0..30 {
        FindPanel::push_history(&mut ui, panel, &format!("p{i}"));
    }
    let h = FindPanel::history(&ui, panel);
    assert_eq!(h.len(), 20);
    assert_eq!(h[0], "p10");
    assert_eq!(h[19], "p29");
    FindPanel::set_incremental(&mut ui, panel, true);
    let acts = plain(&mut ui, panel, KeyCode::Up);
    assert_eq!(names(&acts), ["find_incremental"]);
    assert_eq!(acts[0].args["pattern"], "p29");
}

#[test]
fn set_pattern_and_focus_find() {
    let (mut ui, panel) = setup(FindMode::Replace);
    FindPanel::set_pattern(&mut ui, panel, "sel");
    assert_eq!(FindPanel::pattern(&ui, panel), "sel");
    let replace = FindPanel::replace_field(&ui, panel).unwrap();
    ui.set_focus(Some(replace));
    FindPanel::focus_find(&mut ui, panel);
    let find = FindPanel::find_field(&ui, panel).unwrap();
    assert_eq!(ui.focused(), Some(find));
    let tl = ui
        .widget::<hl_ui::widgets::text_line::TextLine>(find)
        .unwrap();
    assert_eq!(tl.selection(), Some((0, 3)));
    // Typing replaces the selection.
    typed(&mut ui, panel, "x");
    assert_eq!(FindPanel::pattern(&ui, panel), "x");
}

#[test]
fn set_options_updates_toggles_without_actions() {
    let (mut ui, panel) = setup(FindMode::Find);
    let o = FindPanelOptions {
        regex: true,
        wrap: false,
        ..FindPanelOptions::default()
    };
    FindPanel::set_options(&mut ui, panel, o);
    assert_eq!(FindPanel::options(&ui, panel), o);
    let regex = FindPanel::toggle_node(&ui, panel, FindOption::Regex).unwrap();
    let wrap = FindPanel::toggle_node(&ui, panel, FindOption::Wrap).unwrap();
    assert!(ui.attrs(regex).unwrap().has("selected"));
    assert!(!ui.attrs(wrap).unwrap().has("selected"));
    assert!(sync(&mut ui, panel).is_empty());
}

#[test]
fn panel_lays_out_rows() {
    let (ui, panel) = setup(FindMode::FindInFiles);
    let find = FindPanel::find_field(&ui, panel).unwrap();
    let where_ = FindPanel::where_field(&ui, panel).unwrap();
    let (rf, rw) = (ui.rect(find).unwrap(), ui.rect(where_).unwrap());
    assert!(rf.w > 100.0 && rf.h > 0.0);
    assert!(rw.y > rf.y);
}
