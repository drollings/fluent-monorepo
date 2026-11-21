use super::*;

#[test]
fn patterns_table_has_expected_shape() {
    // Membership and mapping, not position: no caller indexes into the
    // table, so the check is the name set plus per-name regex identity.
    let patterns = pii_patterns();
    let mut names: Vec<&str> = patterns.iter().map(|p| p.name.as_str()).collect();
    names.sort_unstable();
    assert_eq!(names, ["api_key", "card_number", "email", "phone", "ssn"]);
    let by_name = |name: &str| {
        patterns
            .iter()
            .find(|p| p.name.as_str() == name)
            .unwrap_or_else(|| panic!("pattern {name} present"))
    };
    assert_eq!(by_name("ssn").regex.as_str(), SSN_US_RE.as_str());
    assert_eq!(
        by_name("card_number").regex.as_str(),
        CREDIT_CARD_RE.as_str()
    );
    assert_eq!(by_name("email").regex.as_str(), EMAIL_RE.as_str());
    assert_eq!(by_name("phone").regex.as_str(), PHONE_US_RE.as_str());
    assert_eq!(by_name("api_key").regex.as_str(), API_KEY_RE.as_str());
    for p in patterns {
        assert!(!p.regex.as_str().is_empty(), "expected non-empty");
        let compiled = Regex::new(p.regex.as_str()).expect("table regex compiles");
        assert_eq!(compiled.as_str(), p.regex.as_str());
    }
}

#[test]
fn ssn_pattern_matches() {
    assert!(SSN_US_RE.is_match("123-45-6789"));
    assert!(!SSN_US_RE.is_match("1234-56-789"));
}

#[test]
fn twelve_vs_five_exposure_gap_is_deliberate() {
    // M6.2 lock: 12 compiled statics exist, exactly 5 are exposed via
    // `pii_patterns()`. The 7 anonymize-only statics must keep firing inside
    // `anonymize` (golden table) while staying out of this table (pre-filter
    // behavior unchanged). Any change to either side fails here first.
    assert_eq!(pii_patterns().len(), 5);
    let exposed: Vec<&str> = pii_patterns().iter().map(|p| p.name.as_str()).collect();
    for name in [
        "nino",
        "sin",
        "bearer",
        "aws_key",
        "generic_api_key",
        "ipv6",
        "ipv4",
    ] {
        assert!(!exposed.contains(&name), "{name} must stay unexposed");
    }
    // And the anonymize-only statics still match (they are load-bearing).
    assert!(NINO_UK_RE.is_match("AB123456C"));
    assert!(SIN_CA_RE.is_match("046-454-286"));
    assert!(BEARER_RE.is_match("Bearer abcdefgh"));
    assert!(AWS_KEY_RE.is_match("AKIAIOSFODNN7EXAMPLE"));
    assert!(GENERIC_API_KEY_RE.is_match("abcdef1234567890abcdef1234567890"));
    assert!(IPV6_RE.is_match("2001:0db8:85a3:0000:0000:8a2e:0370:7334"));
    assert!(IPV4_RE.is_match("192.168.1.1"));
}

#[test]
fn pattern_set_selection_is_explicit_and_additive() {
    use crate::pii_patterns::{pii_patterns_for, PatternSet};
    let locked = pii_patterns_for(PatternSet::Locked);
    assert_eq!(locked.len(), 5);
    assert!(locked.iter().all(|p| p.locked));
    let all = pii_patterns_for(PatternSet::All);
    assert_eq!(all.len(), 12);
    assert_eq!(all.iter().filter(|p| p.locked).count(), 5);
    // Default stays locked: existing detector behavior frozen.
    assert_eq!(pii_patterns_for(PatternSet::default()).len(), 5);
}

#[test]
fn scoped_detector_locked_matches_legacy_and_all_widens() {
    use crate::{PiiSpanDetector, RegexPiiDetector, ScopedRegexPiiDetector};
    let legacy = RegexPiiDetector
        .detect("contact test@example.com")
        .expect("detect");
    let locked = ScopedRegexPiiDetector::locked()
        .detect("contact test@example.com")
        .expect("detect");
    assert_eq!(legacy.len(), locked.len());
    // Wider net catches a bearer token the locked baseline ignores.
    let text = "auth Bearer abcdefgh1234 and test@example.com";
    let locked_spans = ScopedRegexPiiDetector::locked()
        .detect(text)
        .expect("detect");
    let all_spans = ScopedRegexPiiDetector::all().detect(text).expect("detect");
    assert!(all_spans.len() >= locked_spans.len());
    assert!(
        all_spans.len() > locked_spans.len(),
        "all-set must widen on bearer token"
    );
}
