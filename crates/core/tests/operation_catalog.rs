use serde_json::{Value, json};
use shell_projection_core::{
    api::ApiError,
    custom_apps::parse_definition,
    operation_catalog::{self as catalog, SourceKind, Surface},
    operations::{ReadOperation, WriteOperation},
    target::Driver,
};

#[test]
fn catalog_operations_match_runtime_dispatch_and_separate_sources() {
    let catalog = catalog::builtins();
    let mut names = std::collections::HashSet::new();
    for operation in &catalog {
        assert!(names.insert(&operation.operation), "Duplicate operation");
        assert!(!operation.description.is_empty());
        assert!(!operation.retry_guidance.is_empty());
        let encoded = json!(operation.operation);
        match operation.source {
            SourceKind::Read => {
                serde_json::from_value::<ReadOperation>(encoded).unwrap();
            }
            SourceKind::Write => {
                serde_json::from_value::<WriteOperation>(encoded).unwrap();
            }
            SourceKind::Session => {
                assert!(shell_projection_core::api::command(&operation.operation).is_some());
            }
        }
    }
    let read = catalog::request_schema(SourceKind::Read);
    let write = catalog::request_schema(SourceKind::Write);
    assert!(
        read["properties"]["operation"]["enum"]
            .as_array()
            .unwrap()
            .contains(&json!("files.read"))
    );
    assert!(
        !read["properties"]["operation"]["enum"]
            .as_array()
            .unwrap()
            .contains(&json!("files.create"))
    );
    assert!(
        !read["properties"]["operation"]["enum"]
            .as_array()
            .unwrap()
            .contains(&json!("files.download"))
    );
    assert!(
        write["properties"]["operation"]["enum"]
            .as_array()
            .unwrap()
            .contains(&json!("files.write"))
    );
}

#[test]
fn custom_apps_share_descriptors_without_disclosing_parameter_defaults() {
    let mut definition: Value =
        serde_json::from_slice(include_bytes!("../../../examples/custom-apps/notes.json")).unwrap();
    definition["inputs"].as_array_mut().unwrap().push(json!({"id":"api_token","label":"API token","kind":"password","default":"","required":false}));
    let app = parse_definition(&serde_json::to_vec(&definition).unwrap()).unwrap();
    let described = app.describe_operations();
    let operations = described["operations"].as_array().unwrap();
    assert!(
        operations
            .iter()
            .any(|op| op["descriptor"]["source"] == "read")
    );
    assert!(
        operations
            .iter()
            .any(|op| op["descriptor"]["source"] == "write")
    );
    for operation in operations {
        let descriptor: &Value = &operation["descriptor"];
        serde_json::from_value::<catalog::OperationDescriptor>(descriptor.clone()).unwrap();
        assert!(operation["targetAlias"].is_string());
        assert_eq!(
            descriptor["inputSchema"]["properties"]["api_token"]["writeOnly"],
            true
        );
        assert!(
            descriptor["inputSchema"]["properties"]["api_token"]
                .get("default")
                .is_none()
        );
    }
}

#[test]
fn errors_have_machine_codes_and_recovery_without_implying_safe_replay() {
    let error = ApiError::from("STALE_SESSION: disconnected");
    assert_eq!(error.code, "STALE_SESSION");
    assert!(error.recovery.contains("Do not retarget"));
    let error = ApiError::from("legacy failure");
    assert_eq!(error.code, "OPERATION_FAILED");
    assert!(error.recovery.contains("partially completed"));
}

#[test]
fn desktop_discovery_hides_internal_transfer_operations() {
    // Non-null device info models an active session. Null now represents an
    // unprobed device, which hides all file operations independently of the adapter.
    let driver = Driver::macos().unwrap();
    let info = json!({});
    let available = catalog::discover(&driver, &info, Surface::Desktop, false);
    let advertised = available["operations"].as_array().unwrap();
    for operation in advertised {
        let name = operation["descriptor"]["operation"].as_str().unwrap();
        assert!(
            shell_projection_core::api::command(name).is_some(),
            "{name}"
        );
    }
    let all = catalog::discover(&driver, &info, Surface::Desktop, true);
    let internal = driver.capabilities(&info);
    for name in [
        "files.download",
        "files.chunk",
        "files.append",
        "files.install",
    ] {
        assert_eq!(internal["operations"][name]["supported"], true, "{name}");
        let operation = all["operations"]
            .as_array()
            .unwrap()
            .iter()
            .find(|op| op["descriptor"]["operation"] == name)
            .unwrap();
        assert_eq!(operation["capability"]["supported"], false, "{name}");
        assert!(
            operation["capability"]["reason"]
                .as_str()
                .unwrap()
                .contains("device-job-start"),
            "{name}"
        );
    }
}

#[test]
#[cfg(target_os = "macos")]
fn discovery_honors_adapter_boundaries_and_missing_driver_capabilities() {
    let driver = Driver::macos().unwrap();
    let info = driver
        .read
        .invoke(ReadOperation::Info, Value::Null)
        .unwrap()
        .json()
        .unwrap();
    let visible = catalog::discover(&driver, &info, Surface::Mcp, false);
    assert!(
        visible["operations"]
            .as_array()
            .unwrap()
            .iter()
            .all(|op| op["capability"]["supported"] == true)
    );
    assert!(
        !visible["operations"]
            .as_array()
            .unwrap()
            .iter()
            .any(|op| op["descriptor"]["operation"] == "files.download")
    );
    let all = catalog::discover(&driver, &info, Surface::Mcp, true);
    let binary = all["operations"]
        .as_array()
        .unwrap()
        .iter()
        .find(|op| op["descriptor"]["operation"] == "files.download")
        .unwrap();
    assert_eq!(binary["capability"]["supported"], false);
    assert!(
        binary["capability"]["reason"]
            .as_str()
            .unwrap()
            .contains("files_transfer")
    );
}

/// Inputs only history restores may give (`parents`: ancestors re-tested in
/// the writing command; `expectedSha256`: lets files.install take a
/// metadata-only signature after a PC-side content check) are not part of any
/// published schema, so a public caller's request carrying them is refused
/// before it reaches the driver. Published fields, and every descriptor's own
/// example, pass.
#[test]
fn public_inputs_cannot_carry_restore_only_fields() {
    let sha = "0".repeat(64);
    let refused = [
        (
            "files.write",
            json!({"path":"/tmp/a","content":"x","version":sha,"parents":[]}),
            "parents",
        ),
        (
            "files.create",
            json!({"path":"/tmp/a","content":"x","parents":[{"path":"/tmp","type":"directory"}]}),
            "parents",
        ),
        (
            "files.chmod",
            json!({"path":"/tmp/a","mode":"600","signature":"file:x","parents":[]}),
            "parents",
        ),
        (
            "files.remove",
            json!({"path":"/tmp/a","directory":false,"parents":[]}),
            "parents",
        ),
        (
            "files.append",
            json!({"path":"/tmp/a","offset":0,"data":"","parents":[]}),
            "parents",
        ),
        (
            "files.install",
            json!({"from":"/tmp/s","to":"/tmp/a","expected":"file:x","expectedSha256":sha}),
            "expectedSha256",
        ),
        (
            "files.install",
            json!({"from":"/tmp/s","to":"/tmp/a","expected":null,"parents":[]}),
            "parents",
        ),
        (
            "files.stat",
            json!({"path":"/tmp/a","parents":[]}),
            "parents",
        ),
    ];
    for (operation, input, field) in refused {
        let error = catalog::check_public_input(operation, &input).unwrap_err();
        assert_eq!(
            error,
            format!("INVALID_REQUEST: {operation} 不接受欄位 {field}"),
            "{operation}"
        );
        assert_eq!(ApiError::from(error).code, "INVALID_REQUEST");
    }
    for (operation, input) in [
        (
            "files.remove",
            json!({"path":"/tmp/a","directory":false,"expected":"file:x"}),
        ),
        ("files.stat", json!({"path":"/tmp/a","strong":true})),
        ("files.stat", json!("/tmp/a")),
        (
            "files.search",
            json!({"root":"/tmp","query":"q","mode":"content","recursive":false,"budget":10}),
        ),
        ("terminal.resize", json!({"cols":80,"rows":24})),
        ("serial.probe", json!(false)),
    ] {
        catalog::check_public_input(operation, &input)
            .unwrap_or_else(|error| panic!("{operation}: {error}"));
    }
    for op in catalog::builtins() {
        for example in &op.examples {
            catalog::check_public_input(&op.operation, example)
                .unwrap_or_else(|error| panic!("{} example: {error}", op.operation));
        }
    }
}

/// The catalog states the modes files.chmod accepts: three octal digits, or
/// four with setuid/setgid/sticky.
#[test]
fn chmod_descriptor_admits_four_digit_modes() {
    let catalog = catalog::builtins();
    let chmod = catalog
        .iter()
        .find(|op| op.operation == "files.chmod")
        .unwrap();
    assert_eq!(
        chmod.input_schema["properties"]["mode"]["pattern"],
        "^[0-7]{3,4}$"
    );
    assert!(chmod.description.contains("four"), "{}", chmod.description);
}
