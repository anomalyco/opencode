use super::*;
use crate::client::{Incoming, parse_sse_for_test};

fn item(id: &str, delivery: Delivery, created: i64) -> InboxItem {
    InboxItem {
        id: id.to_owned(),
        text: id.to_owned(),
        delivery,
        files: Vec::new(),
        created,
    }
}

fn sse_event(payload: &str) -> (String, Value) {
    let wire = format!("data: {payload}\n\n");
    let incoming = parse_sse_for_test(&wire)
        .expect("valid SSE frame")
        .expect("one event");
    match incoming {
        Incoming::Event { ty, data } => (ty, data),
        _ => panic!("expected an incoming event"),
    }
}

#[test]
fn sse_inbox_steer_echo_sets_admission_time_without_clobbering_optimistic_rows() {
    let mut inbox = Inbox::default();
    inbox.upsert(item("msg_steer", Delivery::Steer, i64::MAX));
    let (ty, data) = sse_event(
        r#"{"type":"session.inbox.enqueued","created":1700,"data":{"sessionID":"ses_1","inboxID":"msg_steer","item":{"type":"user","delivery":"steer","payload":{"text":"hello"}}}}"#,
    );
    assert_eq!(data["eventCreated"], 1700);
    assert_eq!(inbox.apply(&ty, &data), InboxChange::Changed);
    assert_eq!(inbox.items[0].created, 1700);

    // A missing/zero server time keeps the optimistic local time instead of writing 0.
    inbox.upsert(item("msg_optimistic", Delivery::Steer, i64::MAX));
    let (ty, data) = sse_event(
        r#"{"type":"session.inbox.enqueued","created":0,"data":{"sessionID":"ses_1","inboxID":"msg_optimistic","item":{"type":"user","delivery":"steer","payload":{"text":"hi"}}}}"#,
    );
    assert_eq!(data["eventCreated"], 0);
    assert_eq!(inbox.apply(&ty, &data), InboxChange::Changed);
    let optimistic = inbox
        .items
        .iter()
        .find(|i| i.id == "msg_optimistic")
        .unwrap();
    assert_eq!(optimistic.created, i64::MAX);
}

#[test]
fn sse_inbox_compaction_echo_sets_and_preserves_admission_time() {
    let mut inbox = Inbox::default();
    let (ty, data) = sse_event(
        r#"{"type":"session.inbox.enqueued","created":1700,"data":{"sessionID":"ses_1","inboxID":"cmp_1","item":{"type":"compaction","delivery":"steer","payload":{}}}}"#,
    );
    assert_eq!(data["eventCreated"], 1700);
    assert_eq!(inbox.apply(&ty, &data), InboxChange::Changed);
    assert_eq!(inbox.compaction.as_deref(), Some("cmp_1"));
    assert_eq!(inbox.compaction_created, 1700);

    let (ty, data) = sse_event(
        r#"{"type":"session.inbox.enqueued","created":0,"data":{"sessionID":"ses_1","inboxID":"cmp_1","item":{"type":"compaction","delivery":"steer","payload":{}}}}"#,
    );
    assert_eq!(data["eventCreated"], 0);
    let _ = inbox.apply(&ty, &data);
    assert_eq!(inbox.compaction_created, 1700);
}

#[test]
fn unknown_admission_time_stays_live() {
    for last_idle in [Some(100), Some(0), None] {
        let mut inbox = Inbox::default();
        inbox.upsert(item("msg_unknown", Delivery::Steer, 0));
        assert!(inbox_active_for(
            Some(&inbox),
            false,
            false,
            false,
            last_idle
        ));

        let mut compaction = Inbox::default();
        compaction.compaction = Some("cmp".to_owned());
        compaction.compaction_created = 0;
        assert!(inbox_active_for(
            Some(&compaction),
            false,
            false,
            false,
            last_idle
        ));
    }
}

#[test]
fn idle_boundary_classifies_stranded_and_starting_by_millisecond() {
    let mut inbox = Inbox::default();
    inbox.upsert(item("msg", Delivery::Steer, 100));
    assert!(!inbox_active_for(
        Some(&inbox),
        false,
        false,
        false,
        Some(100)
    ));

    inbox.upsert(item("msg", Delivery::Steer, 101));
    assert!(inbox_active_for(
        Some(&inbox),
        false,
        false,
        false,
        Some(100)
    ));
}

#[test]
fn promoting_parked_queue_to_steer_refreshes_admission_time() {
    let mut inbox = Inbox::default();
    inbox.upsert(item("msg_queue", Delivery::Queue, 50));
    assert!(!inbox_active_for(
        Some(&inbox),
        false,
        false,
        false,
        Some(100)
    ));

    let (ty, data) = sse_event(
        r#"{"type":"session.inbox.delivery.changed","created":101,"data":{"sessionID":"ses_1","inboxID":"msg_queue","delivery":"steer"}}"#,
    );
    assert_eq!(data["eventCreated"], 101);
    assert_eq!(inbox.apply(&ty, &data), InboxChange::Changed);
    assert_eq!(inbox.items[0].delivery, Delivery::Steer);
    assert_eq!(inbox.items[0].created, 101);
    assert!(inbox_active_for(
        Some(&inbox),
        false,
        false,
        false,
        Some(100)
    ));

    // Local optimistic promotion and unknown SSE times both keep the row fresh.
    inbox.upsert(item("msg_local", Delivery::Queue, 50));
    assert!(inbox.set_delivery_with_created("msg_local", Delivery::Steer, Some(i64::MAX)));
    assert!(inbox_active_for(
        Some(&inbox),
        false,
        false,
        false,
        Some(100)
    ));

    let (ty, data) = sse_event(
        r#"{"type":"session.inbox.delivery.changed","created":0,"data":{"sessionID":"ses_1","inboxID":"msg_local","delivery":"steer"}}"#,
    );
    let _ = inbox.apply(&ty, &data);
    assert_eq!(
        inbox
            .items
            .iter()
            .find(|i| i.id == "msg_local")
            .unwrap()
            .created,
        i64::MAX
    );
}
