use super::testing::TestInstance;
use super::*;

#[test]
fn a_tab_is_counted_in_until_its_lease_is_dropped() {
    let instance = TestInstance::signed_in();
    let project = Uuid::new_v4();
    let mut events = subscribe();

    let (found, lease) = begin_launch(&instance.id, project, 7).unwrap();
    assert_eq!(found, instance.paths);
    assert_eq!(paths(&instance.id), Some(found));
    assert!(is_usable(&instance.id));
    // The same tab's next process while the first one still ends.
    let (_, second) = begin_launch(&instance.id, project, 7).unwrap();
    assert_eq!(instance.running_tabs(), 1);
    drop(lease);
    assert_eq!(instance.running_tabs(), 1);
    let (_, other_tab) = begin_launch(&instance.id, project, 8).unwrap();
    assert_eq!(instance.running_tabs(), 2);
    drop((second, other_tab));
    assert_eq!(instance.running_tabs(), 0);

    instance.sign_out();
    let ended = std::iter::from_fn(|| events.try_recv().ok())
        .find(|InstanceEvent::Ended { instance_id, .. }| *instance_id == instance.id);
    assert_eq!(
        ended,
        Some(InstanceEvent::Ended {
            instance_id: instance.id.clone(),
            status: SIGNED_OUT_STATUS,
        })
    );
    assert!(!is_usable(&instance.id));
    assert_eq!(
        begin_launch(&instance.id, project, 7).unwrap_err(),
        SIGNED_OUT_STATUS
    );
    // Its conversations can still be looked up.
    assert!(paths(&instance.id).is_some());

    instance.sign_in();
    assert!(is_usable(&instance.id));
    instance.delete();
    assert_eq!(
        begin_launch(&instance.id, project, 7).unwrap_err(),
        MISSING_STATUS
    );
    assert_eq!(paths(&instance.id), None);
}

#[test]
fn an_unknown_or_malformed_id_is_a_missing_instance() {
    for id in ["0123456789ab", "", "../../.codex", "0123456789AB"] {
        assert_eq!(
            begin_launch(id, Uuid::new_v4(), 1).unwrap_err(),
            MISSING_STATUS,
            "{id}"
        );
        assert_eq!(paths(id), None);
        assert!(!is_usable(id));
    }
}
