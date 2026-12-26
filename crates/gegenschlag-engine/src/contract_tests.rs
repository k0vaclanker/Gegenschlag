//! Cross-repo contract snapshot test: `contracts/demolab-contract.json` must match the engine's
//! compiled hello/version constants (the DemoLab cross-repo CI job validates the rest).

use crate::cli::{ENGINE_NAME, ENGINE_VERSION, PROTOCOL_VERSION};
use crate::engine::Engine;
use serde_json::Value;

#[test]
fn exported_demolab_contract_matches_engine_hello() {
    let contract: Value =
        serde_json::from_str(include_str!("../../../contracts/demolab-contract.json"))
            .expect("contracts/demolab-contract.json must be valid JSON");
    let hello = Engine::hello_result();

    assert_eq!(contract["schema"], 1);
    assert_eq!(contract["contract"], "demolab-gegenschlag-engine");
    assert_eq!(contract["engine"], ENGINE_NAME);
    assert_eq!(contract["version"], ENGINE_VERSION);
    assert_eq!(contract["protocol"], PROTOCOL_VERSION);
    assert_eq!(contract["license"], "MIT");
    assert_eq!(
        contract["repository"],
        "https://github.com/k0vaclanker/Gegenschlag"
    );

    assert_eq!(contract["engine"], hello["engine"]);
    assert_eq!(contract["version"], hello["engineVersion"]);
    assert_eq!(contract["protocol"], hello["protocol"]);
    assert_eq!(contract["rulesetVersion"], hello["rulesetVersion"]);
    assert_eq!(contract["features"], hello["features"]);
    assert_eq!(contract["modes"], hello["modes"]);

    let methods = contract["methods"]
        .as_array()
        .expect("contract methods array");
    for required in [
        "hello",
        "engine.status",
        "gsi.configure",
        "economy.getState",
        "session.replay",
        "vision.status",
        "shutdown",
    ] {
        assert!(
            methods.iter().any(|method| method == required),
            "contract methods missing {required}"
        );
    }
    let events = contract["events"]
        .as_array()
        .expect("contract events array");
    assert!(events.iter().any(|event| event == "economy.snapshot"));
    assert!(events.iter().any(|event| event == "capture.status"));
}
