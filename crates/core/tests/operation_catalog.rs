use serde_json::{Value, json};
use shell_projection_core::{
    api::ApiError,
    custom_apps::parse_definition,
    operation_catalog::{self as catalog, SourceKind},
    operations::{ReadOperation, WriteOperation},
};

#[cfg(target_os = "macos")]
use shell_projection_core::{operation_catalog::Surface, target::Driver};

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
