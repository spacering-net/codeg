//! The schema files committed under `schema/` are exactly what the code
//! generates. The SDK, the frontend's generated types and the method
//! reference are made from those files, so a type change must come with
//! regenerated schemas.

use codeg_extension::schema::{committed_schema_dir, render_schema_files, SCHEMA_FILES};

#[test]
fn schema_committed_files_match_the_code() {
    let dir = committed_schema_dir();
    let generated = render_schema_files().expect("render the schemas");
    assert_eq!(generated.len(), SCHEMA_FILES.len());
    let mut problems = Vec::new();
    for (name, text) in generated {
        let path = dir.join(name);
        match std::fs::read_to_string(&path) {
            Err(error) => problems.push(format!("{} cannot be read ({error})", path.display())),
            // A checkout may have turned the line ends into CRLF.
            Ok(committed) if committed.replace("\r\n", "\n") != text => {
                problems.push(format!("{} is out of date", path.display()));
            }
            Ok(_) => {}
        }
    }
    assert!(
        problems.is_empty(),
        "{}\nRegenerate them with `cargo run -p codeg-extension --example export_schema` \
         (it writes into {}) and commit the result.",
        problems.join("\n"),
        dir.display()
    );
}
