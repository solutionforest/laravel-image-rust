//! Conformance test for the shared `fm=auto` negotiation contract
//! (`contracts/format-negotiation.json`), identical to `solutionforest/laravel-image-go`.
//!
//! Rust and Go must select the same output format for the same `Accept` header so a signed URL
//! served by either backend returns the same bytes class.

use std::str::FromStr;

use laravel_image::{Format, OutputFormat};
use serde::Deserialize;

#[derive(Deserialize)]
struct NegotiationFile {
    version: u32,
    cases: Vec<NegotiationCase>,
}

#[derive(Deserialize)]
struct NegotiationCase {
    name: String,
    accept: String,
    fallback: String,
    expected: String,
}

#[test]
fn matches_shared_format_negotiation_vectors() {
    let raw = include_str!("../contracts/format-negotiation.json");
    let file: NegotiationFile = serde_json::from_str(raw).expect("valid format-negotiation.json");
    assert_eq!(file.version, 1);
    assert!(!file.cases.is_empty());

    for case in &file.cases {
        let fallback = Format::from_str(&case.fallback)
            .unwrap_or_else(|e| panic!("{}: bad fallback: {e}", case.name));
        let expected = Format::from_str(&case.expected)
            .unwrap_or_else(|e| panic!("{}: bad expected: {e}", case.name));

        assert_eq!(
            Format::negotiate_accept(Some(&case.accept), fallback),
            expected,
            "{}: negotiate_accept mismatch",
            case.name
        );
        assert_eq!(
            OutputFormat::Auto.resolve(Some(&case.accept), fallback),
            expected,
            "{}: OutputFormat::Auto.resolve mismatch",
            case.name
        );
    }
}
