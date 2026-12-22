//! When a text field commits, and what its button does, on a real `Ui`.

use morf::prelude::{El, Key, Ui, Vec2, col};
use morf_kit::testing::Host;
use morf_kit::{Symbol, Tokens};
use morf_kit_entry::{Commit, text_field};

const AWAY: Vec2 = Vec2 { x: 390.0, y: 290.0 };

fn page(el: El) -> El {
    col([el.w(200.0)]).pad(20.0)
}

/// What a field commits while `drive` uses it, and the text it ends with.
fn run(
    when: Commit,
    drive: impl FnOnce(&mut Host, &mut dyn FnMut(&mut Ui) -> El),
) -> (Vec<String>, String) {
    let t = Tokens::studio();
    let (mut text, mut commits) = ("old".to_owned(), Vec::new());
    let mut build = |ui: &mut Ui| {
        let el = text_field("name", &mut text)
            .placeholder("Name")
            .icon(Symbol::Sliders)
            .commit(when)
            .action(Symbol::Cross, "Clear", String::clear)
            .on_commit(|s| commits.push(s.to_owned()))
            .el(ui, &t);
        page(el)
    };
    let mut h = Host::new(&mut build);
    h.key(Key::Tab, "", &mut build);
    assert_eq!(h.bench.ui.focus_key(), Some("name"));
    drive(&mut h, &mut build);
    drop(build);
    (commits, text)
}

#[test]
fn immediate_commits_every_edit() {
    let (commits, text) = run(Commit::Immediate, |h, b| h.type_text("er", b));
    assert_eq!(commits, ["olde", "older"]);
    assert_eq!(text, "older");
}

#[test]
fn submit_waits_for_enter_or_leaving() {
    let (commits, _) = run(Commit::Submit, |h, b| {
        h.type_text("er", b);
        h.wait(3.0, b);
        h.key(Key::Enter, "", b);
        h.go(AWAY, b);
    });
    assert_eq!(
        commits,
        ["older"],
        "Enter commits once, leaving adds nothing"
    );
    let (commits, _) = run(Commit::Submit, |h, b| {
        h.type_text("er", b);
        h.click(AWAY, b);
        h.go(AWAY, b);
    });
    assert_eq!(commits, ["older"]);
}

#[test]
fn settled_commits_once_the_typing_rests() {
    let (commits, _) = run(Commit::Settled, |h, b| {
        h.type_text("er", b);
        h.wait(3.0, b);
        h.type_text("s", b);
        h.wait(3.0, b);
        h.click(AWAY, b);
        h.go(AWAY, b);
    });
    assert_eq!(commits, ["older", "olders"]);
}

#[test]
fn escape_restores_and_commits_only_what_it_has_to_undo() {
    for when in [Commit::Submit, Commit::Settled] {
        let (commits, text) = run(when, |h, b| {
            h.type_text("er", b);
            h.key(Key::Escape, "", b);
            h.wait(3.0, b);
        });
        assert_eq!((commits, text.as_str()), (vec![], "old"), "{when:?}");
    }
    // The app has already seen "older", so it must hear about "old" again.
    let (commits, _) = run(Commit::Settled, |h, b| {
        h.type_text("er", b);
        h.wait(3.0, b);
        h.key(Key::Escape, "", b);
    });
    assert_eq!(commits, ["older", "old"]);
}

#[test]
fn the_button_commits_what_it_did_and_only_then() {
    let (commits, text) = run(Commit::Submit, |h, b| {
        let p = h.centre("name::action");
        h.click(p, b);
        h.click(p, b);
        h.wait(1.0, b);
    });
    assert_eq!((commits, text.as_str()), (vec![String::new()], ""));
}

#[test]
fn the_parts_share_one_box_in_order() {
    let t = Tokens::studio();
    let mut text = String::new();
    let mut build = |ui: &mut Ui| {
        page(
            text_field("f", &mut text)
                .action(Symbol::Cross, "Clear", String::clear)
                .el(ui, &t)
                .id("box"),
        )
    };
    let h = Host::new(&mut build);
    let (all, field, button) = (
        h.bench.rect("box"),
        h.bench.rect("f"),
        h.bench.rect("f::action"),
    );
    assert!(all.x <= field.x && field.x + field.w <= button.x);
    assert!(button.x + button.w <= all.x + all.w);
    assert!(field.w > button.w);
}
