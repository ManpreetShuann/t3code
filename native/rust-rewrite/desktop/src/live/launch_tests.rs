use super::{
    config::ConfigStore,
    store::{DEFAULT_ADDRESS, LaunchPlan, LaunchRequest, Mode},
};

fn store() -> ConfigStore {
    ConfigStore::at("/tmp/t3-native-desktop-plan-test")
}

#[test]
fn no_flags_means_the_default_loopback_server_and_no_pairing() {
    let plan = LaunchPlan::from_request(LaunchRequest::default(), store()).unwrap();
    assert!(plan.pairing_code.is_none());
    match plan.mode {
        Mode::Remote(endpoint) => assert_eq!(endpoint.origin(), "http://127.0.0.1:43831"),
        Mode::Spawn(_) => panic!("spawned without being asked"),
    }
}

#[test]
fn a_pairing_url_names_the_server_and_carries_the_code() {
    let plan = LaunchPlan::from_request(
        LaunchRequest {
            pairing_link: Some("http://127.0.0.1:5000/pair#token=ABCDEFGH2345".into()),
            ..LaunchRequest::default()
        },
        store(),
    )
    .unwrap();
    assert_eq!(plan.pairing_code.as_deref(), Some("ABCDEFGH2345"));
    match plan.mode {
        Mode::Remote(endpoint) => assert_eq!(endpoint.origin(), "http://127.0.0.1:5000"),
        Mode::Spawn(_) => panic!("spawned without being asked"),
    }
}

#[test]
fn spawning_keeps_its_state_beside_the_client_config_and_a_bad_link_is_refused() {
    let plan = LaunchPlan::from_request(
        LaunchRequest {
            spawn_binary: Some("/bin/t3-native-server".into()),
            workspace_dir: Some("/work".into()),
            ..LaunchRequest::default()
        },
        store(),
    )
    .unwrap();
    match plan.mode {
        Mode::Spawn(spec) => {
            assert_eq!(spec.state_dir, store().directory().join("server-state"));
            assert_eq!(spec.listen.to_string(), DEFAULT_ADDRESS);
        }
        Mode::Remote(_) => panic!("did not spawn"),
    }
    let refused = LaunchPlan::from_request(
        LaunchRequest {
            pairing_link: Some("not a link".into()),
            ..LaunchRequest::default()
        },
        store(),
    );
    assert!(refused.is_err());
}
