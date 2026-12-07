//! `schema/mcp-relay.fixture.json` matches the code: the descriptor, the
//! handshake bytes the launcher sends, the 101 answer, and every rejection.
//! P1 (the relay) and C2 (the launcher) test against the same file.

use std::path::PathBuf;

use codeg_extension::mcp_launch::{
    response_head, McpLaunchDescriptor, McpLaunchError, McpLaunchIssuer, McpServerRef,
    RelayRequest, MCP_LAUNCH_ARGS, MCP_LAUNCH_ENV, RELAY_STATUS_SWITCHING,
};
use serde_json::Value;

fn fixture() -> Value {
    let path = PathBuf::from(env!("CARGO_MANIFEST_DIR"))
        .join("schema")
        .join("mcp-relay.fixture.json");
    let text = std::fs::read_to_string(&path)
        .unwrap_or_else(|error| panic!("read {}: {error}", path.display()));
    serde_json::from_str(&text).expect("valid JSON")
}

fn text<'a>(value: &'a Value, pointer: &str) -> &'a str {
    value
        .pointer(pointer)
        .and_then(Value::as_str)
        .unwrap_or_else(|| panic!("fixture lacks {pointer}"))
}

/// An issuer that knows exactly the fixture's descriptor, optionally revoked.
struct FixtureIssuer {
    descriptor: McpLaunchDescriptor,
    revoked: bool,
}

impl McpLaunchIssuer for FixtureIssuer {
    fn issue(&self, _server: &McpServerRef) -> Result<McpLaunchDescriptor, McpLaunchError> {
        Ok(self.descriptor.clone())
    }

    fn verify(&self, server_id: &str, credential: &str) -> Result<McpServerRef, McpLaunchError> {
        if credential != self.descriptor.credential {
            return Err(McpLaunchError::UnknownCredential);
        }
        if server_id != self.descriptor.server_id {
            return Err(McpLaunchError::ServerMismatch {
                expected: self.descriptor.server_id.clone(),
                requested: server_id.to_owned(),
            });
        }
        if self.revoked {
            return Err(McpLaunchError::Revoked {
                instance: self.descriptor.ext.clone(),
            });
        }
        Ok(self.descriptor.server())
    }
}

fn status_for(issuer: &FixtureIssuer, head: &str) -> u16 {
    match RelayRequest::parse(head) {
        Err(rejection) => rejection.status,
        Ok(request) => match issuer.verify(&request.server_id, &request.credential) {
            Ok(_) => RELAY_STATUS_SWITCHING,
            Err(error) => error.relay_status(),
        },
    }
}

#[test]
fn relay_fixture_launcher_and_descriptor() {
    let fixture = fixture();
    assert_eq!(text(&fixture, "/launcher/env"), MCP_LAUNCH_ENV);
    let args: Vec<&str> = fixture["launcher"]["args"]
        .as_array()
        .expect("args")
        .iter()
        .filter_map(Value::as_str)
        .collect();
    assert_eq!(args, MCP_LAUNCH_ARGS);

    let env_value = text(&fixture, "/env/CODEG_EXT_MCP_LAUNCH");
    let descriptor = McpLaunchDescriptor::from_env_value(env_value).expect("descriptor");
    assert_eq!(
        serde_json::to_value(&descriptor).expect("serialize"),
        fixture["descriptor"]
    );
    assert_eq!(descriptor.to_env_value(), env_value);
}

#[test]
fn relay_fixture_handshake_bytes() {
    let fixture = fixture();
    let descriptor: McpLaunchDescriptor =
        serde_json::from_value(fixture["descriptor"].clone()).expect("descriptor");
    let raw = text(&fixture, "/request/raw");
    assert_eq!(descriptor.request_head().expect("head"), raw);
    assert_eq!(descriptor.relay_path(), text(&fixture, "/request/path"));
    assert_eq!(text(&fixture, "/request/method"), "GET");

    let request = RelayRequest::parse(raw).expect("parse");
    assert_eq!(request.server_id, descriptor.server_id);
    assert_eq!(request.credential, descriptor.credential);

    assert_eq!(
        fixture["response"]["status"],
        Value::from(RELAY_STATUS_SWITCHING)
    );
    assert_eq!(
        response_head(RELAY_STATUS_SWITCHING),
        text(&fixture, "/response/raw")
    );

    let issuer = FixtureIssuer {
        descriptor,
        revoked: false,
    };
    assert_eq!(status_for(&issuer, raw), RELAY_STATUS_SWITCHING);
}

#[test]
fn relay_fixture_rejections() {
    let fixture = fixture();
    let descriptor: McpLaunchDescriptor =
        serde_json::from_value(fixture["descriptor"].clone()).expect("descriptor");
    let rejections = fixture["rejections"].as_array().expect("rejections");
    assert!(!rejections.is_empty());
    for case in rejections {
        let name = text(case, "/case");
        let issuer = FixtureIssuer {
            descriptor: descriptor.clone(),
            revoked: name == "revokedActivation",
        };
        let expected = case["status"]
            .as_u64()
            .and_then(|status| u16::try_from(status).ok())
            .unwrap_or_else(|| panic!("{name}: no status"));
        assert_eq!(status_for(&issuer, text(case, "/raw")), expected, "{name}");
        assert_eq!(
            response_head(expected),
            text(case, "/responseRaw"),
            "{name}"
        );
    }
}
