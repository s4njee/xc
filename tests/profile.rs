#[path = "../src/profile.rs"]
mod profile;

use profile::*;

fn request(profile: Profile) -> ResolveRequest<'static> {
    ResolveRequest {
        profile,
        ..ResolveRequest::default()
    }
}

#[test]
fn all_stable_profiles_have_versioned_promises_and_deterministic_defaults() {
    for profile in Profile::ALL {
        let first = resolve(request(profile)).unwrap();
        let second = resolve(request(profile)).unwrap();
        assert_eq!(first, second);
        assert_eq!(first.explanation.schema_version, PROFILE_SCHEMA_VERSION);
        assert!(!first.explanation.promise.goal.is_empty());
        assert!(!first.explanation.promise.relative_time.is_empty());
        assert!(!first.explanation.promise.expected_size.is_empty());
        assert!(!first.explanation.promise.compatibility.is_empty());
        assert!(!first.explanation.promise.memory.is_empty());
        assert!(!first.explanation.promise.metadata.is_empty());
    }
}

#[test]
fn defaults_are_balanced_zstd_and_portable_gzip() {
    let balanced = resolve(request(Profile::Balanced)).unwrap();
    assert_eq!(balanced.format(), Format::TarZstd);
    assert_eq!(balanced.level(), Some(11));
    assert_eq!(balanced.threads(), 0);
    assert_eq!(balanced.explanation.metadata_policy, MetadataPolicy::Normal);

    let portable = resolve(request(Profile::Portable)).unwrap();
    assert_eq!(portable.format(), Format::TarGzip);
    assert_eq!(portable.level(), Some(6));
    assert_eq!(portable.threads(), 1);
    assert_eq!(
        portable.explanation.metadata_policy,
        MetadataPolicy::ConservativePortable
    );
}

#[test]
fn explicit_format_suffix_level_and_threads_override_predictably() {
    let resolved = resolve(ResolveRequest {
        profile: Profile::Fast,
        format: None,
        output_suffix: Some("tar.xz"),
        level: Some(9),
        threads: Some(1),
    })
    .unwrap();
    assert_eq!(resolved.format(), Format::TarXz);
    assert_eq!(resolved.level(), Some(9));
    assert_eq!(resolved.threads(), 1);
    assert!(
        resolved
            .explanation
            .decisions
            .iter()
            .any(|d| d.field == "level")
    );
    assert!(
        resolved
            .explanation
            .decisions
            .iter()
            .any(|d| d.field == "threads")
    );
    let json = serde_json::to_value(&resolved.explanation).unwrap();
    assert_eq!(json["schema_version"], PROFILE_SCHEMA_VERSION);
    assert_eq!(json["format"], "tar.xz");
}

#[test]
fn explicit_format_and_suffix_must_agree() {
    let error = resolve(ResolveRequest {
        profile: Profile::Balanced,
        format: Some(Format::TarZstd),
        output_suffix: Some("tar.gz"),
        ..ResolveRequest::default()
    })
    .unwrap_err();
    assert!(error.to_string().contains("conflicts"));
}

#[test]
fn impossible_combinations_explain_a_recovery_choice() {
    let cases = [
        ResolveRequest {
            profile: Profile::Fast,
            format: Some(Format::RawLz4),
            ..ResolveRequest::default()
        },
        ResolveRequest {
            profile: Profile::Balanced,
            format: Some(Format::Tar),
            level: Some(3),
            ..ResolveRequest::default()
        },
        ResolveRequest {
            profile: Profile::Small,
            format: Some(Format::TarGzip),
            threads: Some(4),
            ..ResolveRequest::default()
        },
        ResolveRequest {
            profile: Profile::Balanced,
            format: Some(Format::TarZstd),
            level: Some(23),
            ..ResolveRequest::default()
        },
    ];
    for case in cases {
        let error = resolve(case).unwrap_err();
        match error {
            ProfileError::ImpossibleCombination {
                message,
                alternative,
            } => {
                assert!(!message.is_empty());
                assert!(!alternative.is_empty());
            }
            other => panic!("expected an actionable impossible-combination error, got {other:?}"),
        }
    }
}

#[test]
fn parsing_accepts_stable_names_and_suffix_aliases() {
    assert_eq!(Profile::parse("small").unwrap(), Profile::Small);
    assert_eq!(Format::parse("tgz").unwrap(), Format::TarGzip);
    assert_eq!(Format::parse(".tar.zst").unwrap(), Format::TarZstd);
    assert!(
        Profile::parse("usual")
            .unwrap_err()
            .to_string()
            .contains("fast")
    );
}
