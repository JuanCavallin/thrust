//! `task note` appends under a header instead of replacing the note.

mod common;

use common::*;

fn running() -> (Fixture, String) {
    let f = setup();
    let tid = {
        let svc = f.svc();
        let id = create(&svc, "/r", "B", vec![planned("a", &[])], None)
            .board
            .id;
        svc.start(&id).unwrap();
        svc.claim(&id, "s1", None, None).unwrap().unwrap().id
    };
    (f, tid)
}

fn note_of(f: &Fixture, tid: &str) -> String {
    f.svc().get_task(tid).unwrap().unwrap().note.unwrap()
}

#[test]
fn two_notes_keep_both_texts_in_order() {
    let (f, tid) = running();
    let svc = f.svc();
    svc.note(&tid, "planner", "amendment").unwrap();
    f.advance(1000);
    svc.note(&tid, "s1", "ruling").unwrap();
    let n = note_of(&f, &tid);
    assert!(n.starts_with("amendment\n"), "{n}");
    assert!(
        n.ends_with("[note by s1 2026-01-01T00:00:01.000Z] ruling"),
        "{n}"
    );
}

#[test]
fn first_note_is_stored_plain() {
    let (f, tid) = running();
    f.svc().note(&tid, "s1", "halfway").unwrap();
    assert_eq!(note_of(&f, &tid), "halfway");
}

#[test]
fn overflow_drops_the_oldest_text_behind_a_marker() {
    let (f, tid) = running();
    let svc = f.svc();
    svc.note(&tid, "s1", &"o".repeat(3000)).unwrap();
    svc.note(&tid, "s1", &"n".repeat(3000)).unwrap();
    let n = note_of(&f, &tid);
    assert!(n.starts_with("[older notes truncated]\n"));
    assert_eq!(n.encode_utf16().count(), 4000);
    assert!(n.ends_with(&"n".repeat(3000)));
}
