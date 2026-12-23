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
    assert_eq!(canonical, canonical_json(&reparsed));
    assert_eq!(checksum(&value, &["checksum"]), checksum(&reparsed, &["checksum"]));
    if validate(&value).is_ok() {
        assert!(validate(&reparsed).is_ok());
        assert_eq!(checksum(&value, &["checksum"]).len(), 7 + 64);
    }
});
