#![no_main]

use std::path::Path;

use libfuzzer_sys::fuzz_target;
use semalume::Cache;

fuzz_target!(|data: &[u8]| {
    let Ok(text) = std::str::from_utf8(data) else {
        return;
    };
    let root = Path::new("/tmp/semalume-fuzz-cache");
    if let Ok(cache) = Cache::from_index_text(root, text) {
        let _ = cache.verify_all();
        let _ = cache.entries();
    }
});
