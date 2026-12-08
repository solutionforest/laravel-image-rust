//! Conformance test for the shared `fm=auto` negotiation contract
//! (`contracts/format-negotiation.json`), identical to `solutionforest/laravel-image-go`.
//!
//! Rust and Go must select the same output format for the same `Accept` header and source ICC
//! profile so a signed URL served by either backend returns the same bytes class.

use std::str::FromStr;

use laravel_image::{Format, OutputFormat, SourceIcc};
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
    source_icc: String,
    #[serde(default)]
    strip_icc: bool,
    expected: String,
}

fn parse_source_icc(value: &str) -> SourceIcc {
    match value {
        "none" => SourceIcc::None,
        "srgb" => SourceIcc::Srgb,
        "non_srgb" => SourceIcc::NonSrgb,
        other => unreachable!("unknown source_icc {other:?}"),
    }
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
        let source_icc = parse_source_icc(&case.source_icc);

        assert_eq!(
            Format::negotiate_accept_with_icc(
                Some(&case.accept),
                fallback,
                source_icc,
                !case.strip_icc
            ),
            expected,
            "{}: negotiate_accept_with_icc mismatch",
            case.name
        );

        // Plain negotiation stays the source of truth when no ICC fallback applies.
        if source_icc == SourceIcc::None && !case.strip_icc {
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
}
