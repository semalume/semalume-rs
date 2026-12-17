use std::io::Write;
use std::path::PathBuf;

use semalume::format::{
    apply_edits, format_document, format_on_type, format_range, FormattingModel,
};
use semalume::present::{
    render_docx, render_docx_xml, render_editor_tokens, render_latex, render_pdf,
    render_presentation_json, StyleContext,
};
use semalume::{
    serialize, AppearanceProfile, IncrementalEngine, Lexicon, PositionEncoding, TextChange,
    ThemeArtifact, Vocabulary,
};

fn usage() -> ! {
    eprintln!(
        "usage: semalume-rs <command> [options]\n\
         commands:\n\
           tokenize  --grammar G --classification C [--entry E] --input FILE\n\
           semantic-stream --grammar G --classification C [--entry E] --input FILE\n\
           render-html --grammar G --classification C --theme T --input FILE\n\
           css       --theme T --vocabulary V [--profile P]\n\
           ansi      --grammar G --classification C --theme T --vocabulary V --input FILE [--mode M] [--profile P]\n\
           present   --grammar G --classification C --theme T --vocabulary V --input FILE [--profile P]\n\
           latex     --grammar G --classification C --theme T --vocabulary V --input FILE [--profile P]\n\
           pdf       --grammar G --classification C --theme T --vocabulary V --input FILE [--profile P]\n\
           docx      --grammar G --classification C --theme T --vocabulary V --input FILE [--profile P] [--output FILE]\n\
           editor-tokens --grammar G --classification C --input FILE [--encoding utf-16]\n\
           format    --grammar G --classification C --input FILE [--model FILE] [--range START:END] [--on-type CHAR --offset N]\n\
           incremental --grammar G --classification C --input FILE --edits FILE [--entry E]\n\
           validate  --classification C --grammar G [--theme T]\n\
           lsp       --grammar G --classification C [--language L] [--entry E] [--model FILE]\n\
           smp       --grammar G --classification C [--language L] [--entry E] [--vocabulary V] [--theme T] [--profile P] [--model FILE]\n\
           version"
    );
    std::process::exit(64);
}

struct Args {
    values: std::collections::HashMap<String, String>,
}

impl Args {
    fn parse(rest: Vec<String>) -> Self {
        let mut values = std::collections::HashMap::new();
        let mut iter = rest.into_iter();
        while let Some(key) = iter.next() {
            if let Some(name) = key.strip_prefix("--") {
                let value = iter.next().unwrap_or_default();
                values.insert(name.to_string(), value);
            }
        }
        Self { values }
    }

    fn get(&self, name: &str) -> Option<&str> {
        self.values.get(name).map(String::as_str)
    }

    fn require(&self, name: &str) -> &str {
        match self.get(name) {
            Some(value) => value,
            None => {
                eprintln!("missing --{name}");
                usage();
            }
        }
    }
}

fn language_id(args: &Args) -> String {
    if let Some(value) = args.get("language") {
        return value.to_string();
    }
    let path = PathBuf::from(args.require("classification"));
    let name = path
        .file_name()
        .and_then(|value| value.to_str())
        .unwrap_or("language");
    name.strip_suffix(".smls.json")
        .or_else(|| name.strip_suffix(".smlc"))
        .or_else(|| name.strip_suffix(".smls"))
        .or_else(|| name.strip_suffix(".json"))
        .unwrap_or(name)
        .to_string()
}

fn load_profile(args: &Args) -> Result<Option<AppearanceProfile>, String> {
    match args.get("profile") {
        Some(path) => AppearanceProfile::load(&PathBuf::from(path))
            .map(Some)
            .map_err(|error| error.to_string()),
        None => Ok(None),
    }
}

fn load_language(args: &Args) -> Result<Lexicon, String> {
    let grammar_path = PathBuf::from(args.require("grammar"));
    let classification_path = PathBuf::from(args.require("classification"));
    let language_id = language_id(args);
    let mut lexicon = Lexicon::new();
    lexicon
        .load_language_with_embedded(&language_id, &grammar_path, &classification_path)
        .map_err(|error| error.to_string())?;
    Ok(lexicon)
}

fn read_input(args: &Args) -> Result<String, String> {
    let path = args.require("input");
    std::fs::read_to_string(path).map_err(|error| format!("cannot read input: {error}"))
}

fn load_theme(args: &Args) -> Result<ThemeArtifact, String> {
    ThemeArtifact::load(&PathBuf::from(args.require("theme"))).map_err(|error| error.to_string())
}

fn load_vocabulary(args: &Args) -> Result<Vocabulary, String> {
    Vocabulary::load(&PathBuf::from(args.require("vocabulary"))).map_err(|error| error.to_string())
}

fn load_format_model(args: &Args, language: &str) -> Result<FormattingModel, String> {
    match args.get("model") {
        Some(path) => FormattingModel::load(&PathBuf::from(path)),
        None => Ok(FormattingModel::generic(language)),
    }
}

fn main() {
    let mut argv: Vec<String> = std::env::args().skip(1).collect();
    if argv.is_empty() {
        usage();
    }
    let command = argv.remove(0);
    if command == "version" {
        println!("semalume-rs {}", env!("CARGO_PKG_VERSION"));
        return;
    }
    let args = Args::parse(argv);
    let result = match command.as_str() {
        "tokenize" => cmd_tokenize(&args),
        "semantic-stream" => cmd_semantic_stream(&args),
        "render-html" => cmd_render_html(&args),
        "css" => cmd_css(&args),
        "ansi" => cmd_ansi(&args),
        "present" => cmd_present(&args),
        "latex" => cmd_latex(&args),
        "pdf" => cmd_pdf(&args),
        "docx" => cmd_docx(&args),
        "editor-tokens" => cmd_editor_tokens(&args),
        "format" => cmd_format(&args),
        "incremental" => cmd_incremental(&args),
        "validate" => cmd_validate(&args),
        "lsp" => cmd_lsp(&args),
        "smp" => cmd_smp(&args),
        other => Err(format!("unknown command: {other}")),
    };
    if let Err(error) = result {
        eprintln!("error: {error}");
        std::process::exit(1);
    }
}

fn cmd_tokenize(args: &Args) -> Result<(), String> {
    let lexicon = load_language(args)?;
    let language = language_id(args);
    let input = read_input(args)?;
    let stream = lexicon
        .tokenize(&language, args.get("entry"), &input)
        .map_err(|error| error.to_string())?;
    println!("{}", stream.canonical_json());
    Ok(())
}

fn cmd_semantic_stream(args: &Args) -> Result<(), String> {
    let lexicon = load_language(args)?;
    let language = language_id(args);
    let input = read_input(args)?;
    let stream = lexicon
        .tokenize(&language, args.get("entry"), &input)
        .map_err(|error| error.to_string())?;
    let loaded = lexicon
        .language(&language)
        .ok_or_else(|| format!("unknown language: {language}"))?;
    println!(
        "{}",
        semalume::semstream::semantic_stream_canonical_json(
            &stream,
            &input,
            &loaded.classification,
            &loaded.grammar,
        )
    );
    Ok(())
}

fn cmd_render_html(args: &Args) -> Result<(), String> {
    let lexicon = load_language(args)?;
    let language = language_id(args);
    let theme = load_theme(args)?;
    let input = read_input(args)?;
    let stream = lexicon
        .tokenize(&language, args.get("entry"), &input)
        .map_err(|error| error.to_string())?;
    print!("{}", serialize::render_html(&stream, &input, &theme));
    Ok(())
}

fn cmd_css(args: &Args) -> Result<(), String> {
    let theme = load_theme(args)?;
    let vocabulary = load_vocabulary(args)?;
    let profile = load_profile(args)?;
    print!("{}", serialize::render_css(&theme, &vocabulary, profile.as_ref()));
    Ok(())
}

fn cmd_ansi(args: &Args) -> Result<(), String> {
    let lexicon = load_language(args)?;
    let language = language_id(args);
    let theme = load_theme(args)?;
    let vocabulary = load_vocabulary(args)?;
    let profile = load_profile(args)?;
    let mode = args.get("mode").unwrap_or("truecolor");
    let input = read_input(args)?;
    let stream = lexicon
        .tokenize(&language, args.get("entry"), &input)
        .map_err(|error| error.to_string())?;
    print!(
        "{}",
        serialize::render_ansi(&stream, &input, &theme, mode, &vocabulary, profile.as_ref())
    );
    Ok(())
}

fn styled_input(args: &Args) -> Result<(semalume::TokenStream, String, ThemeArtifact, Vocabulary, Option<AppearanceProfile>), String> {
    let lexicon = load_language(args)?;
    let language = language_id(args);
    let theme = load_theme(args)?;
    let vocabulary = load_vocabulary(args)?;
    let profile = load_profile(args)?;
    let input = read_input(args)?;
    let stream = lexicon
        .tokenize(&language, args.get("entry"), &input)
        .map_err(|error| error.to_string())?;
    Ok((stream, input, theme, vocabulary, profile))
}

fn cmd_present(args: &Args) -> Result<(), String> {
    let (stream, input, theme, vocabulary, profile) = styled_input(args)?;
    let context = StyleContext {
        theme: &theme,
        vocabulary: &vocabulary,
        profile: profile.as_ref(),
    };
    print!("{}", render_presentation_json(&stream, &input, &context));
    Ok(())
}

fn cmd_latex(args: &Args) -> Result<(), String> {
    let (stream, input, theme, vocabulary, profile) = styled_input(args)?;
    let context = StyleContext {
        theme: &theme,
        vocabulary: &vocabulary,
        profile: profile.as_ref(),
    };
    println!("{}", render_latex(&stream, &input, &context));
    Ok(())
}

fn cmd_pdf(args: &Args) -> Result<(), String> {
    let (stream, input, theme, vocabulary, profile) = styled_input(args)?;
    let context = StyleContext {
        theme: &theme,
        vocabulary: &vocabulary,
        profile: profile.as_ref(),
    };
    let bytes = render_pdf(&stream, &input, &context);
    std::io::stdout()
        .write_all(&bytes)
        .map_err(|error| error.to_string())
}

fn cmd_docx(args: &Args) -> Result<(), String> {
    let (stream, input, theme, vocabulary, profile) = styled_input(args)?;
    let context = StyleContext {
        theme: &theme,
        vocabulary: &vocabulary,
        profile: profile.as_ref(),
    };
    match args.get("output") {
        Some(path) => {
            let bytes = render_docx(&stream, &input, &context);
            std::fs::write(path, bytes).map_err(|error| error.to_string())
        }
        None => {
            println!("{}", render_docx_xml(&stream, &input, &context));
            Ok(())
        }
    }
}

fn cmd_editor_tokens(args: &Args) -> Result<(), String> {
    let lexicon = load_language(args)?;
    let language = language_id(args);
    let input = read_input(args)?;
    let encoding = PositionEncoding::parse(args.get("encoding").unwrap_or("utf-16"))
        .ok_or_else(|| "unsupported encoding".to_string())?;
    let stream = lexicon
        .tokenize(&language, args.get("entry"), &input)
        .map_err(|error| error.to_string())?;
    let value = render_editor_tokens(&stream, &input, encoding);
    println!("{}", serde_json::to_string(&value).map_err(|error| error.to_string())?);
    Ok(())
}

fn cmd_format(args: &Args) -> Result<(), String> {
    let lexicon = load_language(args)?;
    let language = language_id(args);
    let input = read_input(args)?;
    let stream = lexicon
        .tokenize(&language, args.get("entry"), &input)
        .map_err(|error| error.to_string())?;
    let model = load_format_model(args, &language)?;
    let edits = if let Some(range) = args.get("range") {
        let (start, end) = range
            .split_once(':')
            .ok_or_else(|| "range must be START:END".to_string())?;
        let start: usize = start.parse().map_err(|_| "bad range start".to_string())?;
        let end: usize = end.parse().map_err(|_| "bad range end".to_string())?;
        format_range(&stream, &input, &model, start, end)?
    } else if let Some(typed) = args.get("on-type") {
        let offset: usize = args
            .get("offset")
            .unwrap_or("0")
            .parse()
            .map_err(|_| "bad offset".to_string())?;
        format_on_type(&stream, &input, &model, offset, typed)?
    } else {
        format_document(&stream, &input, &model)?
    };
    let formatted = apply_edits(&input, &edits);
    let value = serde_json::json!({
        "kind": "semalume.format-edits",
        "schema_version": "1.0.0",
        "language": language,
        "edits": edits,
        "formatted": formatted,
    });
    println!("{}", serde_json::to_string(&value).map_err(|error| error.to_string())?);
    Ok(())
}

fn cmd_incremental(args: &Args) -> Result<(), String> {
    let lexicon = load_language(args)?;
    let language = language_id(args);
    let input = read_input(args)?;
    let edits_text = std::fs::read_to_string(args.require("edits"))
        .map_err(|error| format!("cannot read edits: {error}"))?;
    let steps: Vec<serde_json::Value> =
        serde_json::from_str(&edits_text).map_err(|error| error.to_string())?;
    let mut engine = IncrementalEngine::new(lexicon, &language, args.get("entry"));
    let uri = format!("file:///input.{}", language);
    let opened = engine
        .open(&uri, 1, &input)
        .map_err(|error| error.to_string())?;
    let mut receipt_steps = Vec::new();
    let mut previous_semantic = engine
        .semantic_tokens_full(&uri, PositionEncoding::Utf16)
        .map_err(|error| error.to_string())?;
    let _ = opened;
    for (index, step) in steps.iter().enumerate() {
        let change_values = step
            .get("changes")
            .and_then(serde_json::Value::as_array)
            .or_else(|| step.as_array())
            .ok_or_else(|| "each edit step must be a changes array or {changes:[...]}".to_string())?;
        let changes: Vec<TextChange> = change_values
            .iter()
            .map(|value| serde_json::from_value(value.clone()))
            .collect::<Result<_, _>>()
            .map_err(|error| error.to_string())?;
        let snapshot = engine
            .change(&uri, index as i64 + 2, &changes)
            .map_err(|error| error.to_string())?;
        let full = engine
            .lexicon()
            .tokenize(&language, args.get("entry"), &snapshot.text)
            .map_err(|error| error.to_string())?;
        let matches_full = snapshot.stream.canonical_json() == full.canonical_json();
        let semantic = engine
            .semantic_tokens_full(&uri, PositionEncoding::Utf16)
            .map_err(|error| error.to_string())?;
        let delta = semalume::semtokens::delta(&previous_semantic, &semantic);
        previous_semantic = semantic;
        receipt_steps.push(serde_json::json!({
            "step": index + 1,
            "version": index as i64 + 2,
            "textHash": snapshot.text_hash,
            "mode": snapshot.last_update,
            "reconstructs": snapshot.stream.reconstructs(&snapshot.text),
            "matchesFull": matches_full,
            "tokens": snapshot.stream.tokens.len(),
            "diagnostics": snapshot.stream.diagnostics.len(),
            "semanticTokenEdits": delta.len(),
            "semanticTokenEditSize": delta.iter().map(|edit| edit.delete_count as usize + edit.data.len()).sum::<usize>(),
        }));
    }
    let _ = engine.ensure_cst(&uri);
    let receipt = serde_json::json!({
        "kind": "semalume.incremental-receipt",
        "schema_version": "1.0.0",
        "language": language,
        "steps": receipt_steps,
        "stats": engine.stats(),
        "revision": engine.revision(),
        "memoEntries": engine.memo_size(),
    });
    println!("{}", serde_json::to_string_pretty(&receipt).map_err(|error| error.to_string())?);
    Ok(())
}

fn cmd_lsp(args: &Args) -> Result<(), String> {
    let lexicon = load_language(args)?;
    let language = language_id(args);
    let model = load_format_model(args, &language).ok();
    let vocabulary = match args.get("vocabulary") {
        Some(_) => Some(load_vocabulary(args)?),
        None => None,
    };
    semalume::lsp::serve(lexicon, &language, args.get("entry"), model, vocabulary)
        .map_err(|error| error.to_string())
}

fn cmd_smp(args: &Args) -> Result<(), String> {
    let lexicon = load_language(args)?;
    let language = language_id(args);
    let vocabulary = match args.get("vocabulary") {
        Some(_) => Some(load_vocabulary(args)?),
        None => None,
    };
    let theme = match args.get("theme") {
        Some(_) => Some(load_theme(args)?),
        None => None,
    };
    let profile = load_profile(args)?;
    let model = load_format_model(args, &language).ok();
    semalume::smp::serve(
        lexicon,
        &language,
        args.get("entry"),
        vocabulary,
        theme,
        profile,
        model,
    )
    .map_err(|error| error.to_string())
}

fn cmd_validate(args: &Args) -> Result<(), String> {
    let classification_path = PathBuf::from(args.require("classification"));
    let grammar_path = PathBuf::from(args.require("grammar"));
    let classification = semalume::ClassificationArtifact::load(&classification_path)
        .map_err(|error| error.to_string())?;
    let grammar = semalume::LoadedGrammar::load(&grammar_path)
        .map_err(|error| error.to_string())?;
    semalume::artifact::verify_pairing(&classification, &grammar)
        .map_err(|error| error.to_string())?;
    if let Some(theme_path) = args.get("theme") {
        ThemeArtifact::load(&PathBuf::from(theme_path))
            .map_err(|error| error.to_string())?;
    }
    println!("valid: {} ({})", classification.language, classification.checksum);
    Ok(())
}
