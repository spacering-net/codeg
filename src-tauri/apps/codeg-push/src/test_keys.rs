//! Throwaway keys for the unit tests.

/// A 2048-bit RSA key made for these tests only; it authorizes nothing.
pub(crate) const TEST_RSA_PEM: &str = include_str!("../tests/fixtures/test-rsa-key.pem");

/// A service-account JSON key around [`TEST_RSA_PEM`].
pub(crate) fn service_account_json(project_id: &str, token_uri: Option<&str>) -> String {
    let mut value = serde_json::json!({
        "type": "service_account",
        "project_id": project_id,
        "private_key_id": "test-key-id",
        "private_key": TEST_RSA_PEM,
        "client_email": format!("sender@{project_id}.iam.gserviceaccount.com"),
    });
    if let Some(uri) = token_uri {
        value["token_uri"] = serde_json::json!(uri);
    }
    value.to_string()
}
