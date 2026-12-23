#![no_main]

use libfuzzer_sys::fuzz_target;
use semalume::Lexicon;

fuzz_target!(|data: &[u8]| {
    let split = data.len() / 2;
    let grammar = String::from_utf8_lossy(&data[..split]);
    let classification = String::from_utf8_lossy(&data[split..]);
    let mut lexicon = Lexicon::new();
    if lexicon
        .load_language_from_json("fuzz", &grammar, &classification)
        .is_ok()
    {
        let _ = lexicon.tokenize("fuzz", None, &grammar);
    }
});
