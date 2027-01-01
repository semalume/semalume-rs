#![no_main]

use libfuzzer_sys::fuzz_target;
use semalume::canonical::{canonical_json, checksum, validate};

fuzz_target!(|data: &[u8]| {
    let Ok(text) = std::str::from_utf8(data) else {
        return;
    };
    let Ok(value) = serde_json::from_str::<serde_json::Value>(text) else {
        return;
    };
    let canonical = canonical_json(&value);
    let reparsed: serde_json::Value =
        serde_json::from_str(&canonical).expect("canonical JSON must reparse");
    // Canonical JSON forbids floating-point numbers and out-of-range
    // integers. serde_json can parse arbitrary JSON into such values, and its
    // default float parser is not required to reproduce the exact same float
    // on reparse, so idempotence and checksum stability are normative only for
    // values accepted by the canonical profile.
    if validate(&value).is_ok() {
        assert_eq!(canonical, canonical_json(&reparsed));
        assert_eq!(checksum(&value, &["checksum"]), checksum(&reparsed, &["checksum"]));
        assert!(validate(&reparsed).is_ok());
        assert_eq!(checksum(&value, &["checksum"]).len(), 7 + 64);
    }
});
