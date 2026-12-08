//! Conformance tests validating shared canonical URL + HMAC-SHA256 golden test vectors
//! (`contracts/golden-vectors.json`) shared identically with `solutionforest/laravel-image-go`.

use std::collections::HashMap;

use laravel_image::{Transform, sign, verify};
use serde::Deserialize;

#[derive(Deserialize)]
struct GoldenFile {
    version: u32,
    #[serde(default)]
    presets: HashMap<String, String>,
    vectors: Vec<GoldenVector>,
}

#[derive(Deserialize)]
struct GoldenVector {
    name: String,
    key: String,
    path: String,
    normalized_path: String,
    input_query: String,
    #[serde(default)]
    canonical_query: String,
    #[serde(default)]
    signature: String,
    #[serde(default)]
    presets_only: bool,
    #[serde(default)]
    expect_error: bool,
}

#[test]
fn matches_all_shared_golden_vectors() {
    let raw = include_str!("../contracts/golden-vectors.json");
    let file: GoldenFile = serde_json::from_str(raw).expect("valid golden-vectors.json");
    assert_eq!(file.version, 2);
    assert!(!file.vectors.is_empty());

    for v in &file.vectors {
        let parsed = Transform::parse_with_presets(&v.input_query, &file.presets, v.presets_only);
        if v.expect_error {
            assert!(parsed.is_err(), "{}: expected a parse error", v.name);
            continue;
        }
        let (transform, sig) = parsed.unwrap_or_else(|e| panic!("{}: {e}", v.name));
        assert!(
            sig.is_none(),
            "{}: input_query should not include s",
            v.name
        );
        assert_eq!(
            transform.query(),
            v.canonical_query,
            "{}: canonical query mismatch",
            v.name
        );

        let computed = sign(&v.key, &v.path, &transform);
        assert_eq!(computed, v.signature, "{}: signature mismatch", v.name);
        assert!(
            verify(&v.key, &v.normalized_path, &transform, &v.signature),
            "{}: verify failed",
            v.name
        );
        assert!(
            !verify("wrong-key", &v.normalized_path, &transform, &v.signature),
            "{}: wrong key should fail verification",
            v.name
        );
    }
}
