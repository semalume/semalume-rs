use std::io::Write;
use std::path::PathBuf;

use semalume::bundle::{Bundle, CollectionManifest, Lockfile};
use semalume::cache::Cache;
use semalume::format::{
    apply_edits, format_document, format_on_type, format_range, FormattingModel,
};
use semalume::present::{
    render_docx, render_docx_xml, render_editor_tokens, render_latex, render_pdf,
    render_presentation_json, StyleContext,
};
use semalume::{
    cst, semtokens, serialize, AppearanceProfile, IncrementalEngine, Lexicon, PositionEncoding,
    TextChange, ThemeArtifact, Vocabulary,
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
           semantic-tokens --grammar G --classification C --input FILE [--encoding utf-16] [--entry E]\n\
           cst       --grammar G --classification C --input FILE [--entry E]\n\
           explain   --grammar G --classification C --input FILE --offset N [--entry E] [--theme T --vocabulary V [--profile P]]\n\
           format    --grammar G --classification C --input FILE [--model FILE] [--range START:END] [--on-type CHAR --offset N]\n\
           incremental --grammar G --classification C --input FILE --edits FILE [--entry E]\n\
           stream    --grammar G --classification C --input FILE [--entry E] [--chunk-size N]\n\
           index     --grammar G --classification C [--language L] (--file URI=FILE ... | --input FILE ... | --dir DIR) [--output FILE] [--format scip|lsif]\n\
           validate  --language-dir DIR --vocabulary V [--build-dir D]\n\
                     | --classification C --grammar G [--vocabulary V] [--theme T] [--lint L] [--overlay O]\n\
                     [--format text|json|sarif]  (json: semalume.validation-report; sarif: SARIF 2.1.0)\n\
           lint      --grammar G --classification C --lint L [--entry E] --input FILE\n\
           lsp       --grammar G --classification C [--language L] [--entry E] [--lint L] [--overlay O] [--vocabulary V] [--model FILE] [--index-cache FILE]\n\
                     | --workspace FILE [--vocabulary V] [--model FILE]\n\
           mcp       --grammar G --classification C [--language L] [--entry E] [--lint L] [--overlay O] [--model FILE]\n\
           smp       --grammar G --classification C [--language L] [--entry E] [--lint L] [--overlay O] [--vocabulary V] [--theme T] [--profile P] [--model FILE]\n\
           tailor    --language ID --deep-grammar FILE --smls FILE [--out-dir DIR] [--grammar-name NAME]\n\
           version\n\
         artifact resolution (instead of explicit --grammar/--classification):\n\
           --bundle <semalume.bundle.json> --language <id>\n\
           --cache <cache-dir> --language <id> [--collection <file> [--lockfile <file>]]\n\
         compiled plan override (any artifact-resolution mode):\n\
           --compiled-plan FILE"
    );
    std::process::exit(64);
}

struct Args {
    values: std::collections::HashMap<String, String>,
    lists: std::collections::HashMap<String, Vec<String>>,
}

/// Every value-taking option the CLI understands; anything else is rejected.
const KNOWN_OPTIONS: &[&str] = &[
    "bindings",
    "build-dir",
    "bundle",
    "cache",
    "changes",
    "classification",
    "collection",
    "chunk-size",
    "compiled-plan",
    "deep-grammar",
    "dir",
    "edits",
    "encoding",
    "entry",
    "file",
    "format",
    "grammar",
    "grammar-name",
    "index-cache",
    "input",
    "language",
    "language-dir",
    "lint",
    "lockfile",
    "mode",
    "model",
    "offset",
    "on-type",
    "out-dir",
    "overlay",
    "output",
    "profile",
    "range",
    "smls",
    "theme",
    "vocabulary",
    "workspace",
];

impl Args {
    fn parse(rest: Vec<String>) -> Self {
        let mut values = std::collections::HashMap::new();
        let mut lists: std::collections::HashMap<String, Vec<String>> =
            std::collections::HashMap::new();
        let mut iter = rest.into_iter();
        while let Some(key) = iter.next() {
            let Some(name) = key.strip_prefix("--") else {
                eprintln!("error: unexpected argument: {key}");
                usage();
            };
            if !KNOWN_OPTIONS.contains(&name) {
                eprintln!("error: unknown option: --{name}");
                usage();
            }
            let value = match iter.next() {
                Some(value) if !value.starts_with("--") => value,
                Some(next) => {
                    eprintln!("error: missing value for --{name} (found {next})");
                    usage();
                }
                None => {
                    eprintln!("error: missing value for --{name}");
                    usage();
                }
            };
            lists
                .entry(name.to_string())
                .or_default()
                .push(value.clone());
            values.insert(name.to_string(), value);
        }
        Self { values, lists }
    }

    fn get(&self, name: &str) -> Option<&str> {
        self.values.get(name).map(String::as_str)
    }

    fn all(&self, name: &str) -> Vec<&str> {
        self.lists
            .get(name)
            .map(|values| values.iter().map(String::as_str).collect())
            .unwrap_or_default()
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

fn apply_compiled_plan(args: &Args, lexicon: &mut Lexicon) -> Result<(), String> {
    if let Some(plan_path) = args.get("compiled-plan") {
        lexicon
            .load_compiled_plan(&PathBuf::from(plan_path))
            .map_err(|error| error.to_string())?;
    }
    Ok(())
}

fn load_language(args: &Args) -> Result<Lexicon, String> {
    if args.get("grammar").is_some() || args.get("classification").is_some() {
        let grammar_path = PathBuf::from(args.require("grammar"));
        let classification_path = PathBuf::from(args.require("classification"));
        let language_id = language_id(args);
        let mut lexicon = Lexicon::new();
        lexicon
            .load_language_with_embedded(&language_id, &grammar_path, &classification_path)
            .map_err(|error| error.to_string())?;
        apply_compiled_plan(args, &mut lexicon)?;
        apply_semantic_lint(args, &mut lexicon, &language_id)?;
        apply_semantic_overlay(args, &mut lexicon, &language_id)?;
        return Ok(lexicon);
    }
    if args.get("bundle").is_some() {
        let mut lexicon = load_language_from_bundle(args)?;
        apply_compiled_plan(args, &mut lexicon)?;
        apply_semantic_lint(args, &mut lexicon, &required_language(args))?;
        apply_semantic_overlay(args, &mut lexicon, &required_language(args))?;
        return Ok(lexicon);
    }
    if args.get("cache").is_some()
        || args.get("collection").is_some()
        || args.get("lockfile").is_some()
    {
        let mut lexicon = load_language_from_cache(args)?;
        apply_compiled_plan(args, &mut lexicon)?;
        apply_semantic_lint(args, &mut lexicon, &required_language(args))?;
        apply_semantic_overlay(args, &mut lexicon, &required_language(args))?;
        return Ok(lexicon);
    }
    eprintln!("missing --grammar");
    usage();
}

fn apply_semantic_lint(args: &Args, lexicon: &mut Lexicon, language: &str) -> Result<(), String> {
    if let Some(lint_path) = args.get("lint") {
        lexicon
            .load_semantic_lint(language, &PathBuf::from(lint_path))
            .map_err(|error| error.to_string())?;
    }
    Ok(())
}

fn apply_semantic_overlay(
    args: &Args,
    lexicon: &mut Lexicon,
    language: &str,
) -> Result<(), String> {
    if let Some(overlay_path) = args.get("overlay") {
        lexicon
            .load_semantic_overlay(language, &PathBuf::from(overlay_path))
            .map_err(|error| error.to_string())?;
    }
    Ok(())
}

fn required_language(args: &Args) -> String {
    match args.get("language") {
        Some(value) => value.to_string(),
        None => {
            eprintln!("missing --language <id> (required with --bundle/--cache resolution)");
            usage();
        }
    }
}

fn open_bundle(args: &Args) -> Result<Bundle, String> {
    let path = PathBuf::from(args.require("bundle"));
    Bundle::load(&path).map_err(|error| error.to_string())
}

fn load_lockfile(args: &Args) -> Result<Option<Lockfile>, String> {
    match args.get("lockfile") {
        Some(path) => Lockfile::load(std::path::Path::new(path))
            .map(Some)
            .map_err(|error| error.to_string()),
        None => Ok(None),
    }
}

fn load_bundle_closure(
    bundle: &Bundle,
    lexicon: &mut Lexicon,
    seeds: &[String],
) -> Result<(), String> {
    let mut queue: Vec<String> = seeds.to_vec();
    let mut visited = std::collections::HashSet::new();
    while let Some(current) = queue.pop() {
        if !visited.insert(current.clone()) {
            continue;
        }
        if lexicon.language(&current).is_none() {
            let resolved = bundle
                .resolve_language(&current, None)
                .map_err(|error| error.to_string())?;
            let (grammar, semantics) = resolved
                .language_paths()
                .map_err(|error| error.to_string())?;
            lexicon
                .load_language(&current, grammar, semantics)
                .map_err(|error| error.to_string())?;
            if let Some(plan_path) = resolved.compiled_plan_path() {
                lexicon
                    .load_compiled_plan(plan_path)
                    .map_err(|error| error.to_string())?;
            }
        }
        if let Some(loaded) = lexicon.language(&current) {
            for dependency in loaded.classification.dependency_languages() {
                queue.push(dependency);
            }
        }
    }
    Ok(())
}

fn load_language_from_bundle(args: &Args) -> Result<Lexicon, String> {
    let bundle = open_bundle(args)?;
    let requested = required_language(args);
    let mut lexicon = Lexicon::new();
    if let Some(collection_path) = args.get("collection") {
        let collection = CollectionManifest::load(std::path::Path::new(collection_path))
            .map_err(|error| error.to_string())?;
        let lock = load_lockfile(args)?;
        let resolved = bundle
            .resolve_collection(&collection, lock.as_ref())
            .map_err(|error| error.to_string())?;
        if !resolved.languages.contains_key(&requested) {
            return Err(format!(
                "language `{requested}` is not part of collection `{}` version {}",
                collection.id, collection.version
            ));
        }
        for (id, paths) in &resolved.languages {
            lexicon
                .load_language(id, &paths.grammar, &paths.semantics)
                .map_err(|error| error.to_string())?;
            if let Some(plan_path) = &paths.compiled {
                lexicon
                    .load_compiled_plan(plan_path)
                    .map_err(|error| error.to_string())?;
            }
        }
        let seeds: Vec<String> = resolved.languages.keys().cloned().collect();
        load_bundle_closure(&bundle, &mut lexicon, &seeds)?;
    } else {
        load_bundle_closure(&bundle, &mut lexicon, std::slice::from_ref(&requested))?;
    }
    Ok(lexicon)
}

fn open_cache(args: &Args) -> Result<Cache, String> {
    match args.get("cache") {
        Some(path) => Cache::open(path).map_err(|error| error.to_string()),
        None => Cache::discover().map_err(|error| error.to_string()),
    }
}

fn load_cache_closure(
    cache: &Cache,
    lexicon: &mut Lexicon,
    seeds: &[String],
) -> Result<(), String> {
    let mut queue: Vec<String> = seeds.to_vec();
    let mut visited = std::collections::HashSet::new();
    while let Some(current) = queue.pop() {
        if !visited.insert(current.clone()) {
            continue;
        }
        if lexicon.language(&current).is_none() {
            let resolved = cache
                .resolve_language(&current, None)
                .map_err(|error| error.to_string())?;
            let (grammar, semantics) = resolved
                .language_paths()
                .map_err(|error| error.to_string())?;
            lexicon
                .load_language(&current, grammar, semantics)
                .map_err(|error| error.to_string())?;
            if let Some(plan_path) = &resolved.compiled {
                lexicon
                    .load_compiled_plan(plan_path)
                    .map_err(|error| error.to_string())?;
            }
        }
        if let Some(loaded) = lexicon.language(&current) {
            for dependency in loaded.classification.dependency_languages() {
                queue.push(dependency);
            }
        }
    }
    Ok(())
}

fn load_language_from_cache(args: &Args) -> Result<Lexicon, String> {
    let cache = open_cache(args)?;
    let requested = required_language(args);
    let mut lexicon = Lexicon::new();
    if let Some(collection_path) = args.get("collection") {
        let collection = CollectionManifest::load(std::path::Path::new(collection_path))
            .map_err(|error| error.to_string())?;
        let lock = load_lockfile(args)?;
        let resolved = cache
            .resolve_collection(&collection, lock.as_ref())
            .map_err(|error| error.to_string())?;
        if !resolved.languages.contains_key(&requested) {
            return Err(format!(
                "language `{requested}` is not part of collection `{}` version {}",
                collection.id, collection.version
            ));
        }
        for (id, paths) in &resolved.languages {
            lexicon
                .load_language(id, &paths.grammar, &paths.semantics)
                .map_err(|error| error.to_string())?;
            if let Some(plan_path) = &paths.compiled {
                lexicon
                    .load_compiled_plan(plan_path)
                    .map_err(|error| error.to_string())?;
            }
        }
        let seeds: Vec<String> = resolved.languages.keys().cloned().collect();
        load_cache_closure(&cache, &mut lexicon, &seeds)?;
    } else {
        load_cache_closure(&cache, &mut lexicon, std::slice::from_ref(&requested))?;
    }
    Ok(lexicon)
}

fn read_input(args: &Args) -> Result<String, String> {
    let path = args.require("input");
    std::fs::read_to_string(path).map_err(|error| format!("cannot read input: {error}"))
}

fn load_theme(args: &Args) -> Result<ThemeArtifact, String> {
    let requested = args.require("theme");
    let path = PathBuf::from(requested);
    if path.is_file() {
        return ThemeArtifact::load(&path).map_err(|error| error.to_string());
    }
    if args.get("bundle").is_some() {
        let bundle = open_bundle(args)?;
        let resolved = bundle
            .resolve_theme(requested, None)
            .map_err(|error| error.to_string())?;
        let theme_path = resolved
            .theme_path()
            .ok_or_else(|| format!("theme `{requested}` has no theme file in the bundle"))?;
        return ThemeArtifact::load(theme_path).map_err(|error| error.to_string());
    }
    if args.get("cache").is_some() {
        let cache = open_cache(args)?;
        let resolved = cache
            .resolve_theme(requested, None)
            .map_err(|error| error.to_string())?;
        let theme_path = resolved
            .theme
            .as_deref()
            .ok_or_else(|| format!("theme `{requested}` has no theme file in the cache"))?;
        return ThemeArtifact::load(theme_path).map_err(|error| error.to_string());
    }
    ThemeArtifact::load(&path).map_err(|error| error.to_string())
}

fn load_vocabulary(args: &Args) -> Result<Vocabulary, String> {
    if let Some(path) = args.get("vocabulary") {
        let vocabulary =
            Vocabulary::load(&PathBuf::from(path)).map_err(|error| error.to_string())?;
        if args.get("bundle").is_some() {
            let bundle = open_bundle(args)?;
            bundle
                .check_vocabulary_version(&vocabulary.version)
                .map_err(|error| error.to_string())?;
        }
        return Ok(vocabulary);
    }
    if args.get("bundle").is_some() {
        let bundle = open_bundle(args)?;
        let path = bundle
            .vocabulary_path()
            .ok_or_else(|| "bundle has no vocabulary".to_string())?;
        return Vocabulary::load(path).map_err(|error| error.to_string());
    }
    if args.get("cache").is_some() {
        let cache = open_cache(args)?;
        let path = cache.vocabulary_path().map_err(|error| error.to_string())?;
        return Vocabulary::load(&path).map_err(|error| error.to_string());
    }
    Vocabulary::load(&PathBuf::from(args.require("vocabulary"))).map_err(|error| error.to_string())
}

fn load_format_model(args: &Args, language: &str) -> Result<FormattingModel, String> {
    match args.get("model") {
        Some(path) => FormattingModel::load(&PathBuf::from(path)),
        None => Ok(FormattingModel::generic(language)),
    }
}

fn sha256_file(path: &str) -> Result<String, String> {
    let bytes = std::fs::read(path).map_err(|error| format!("cannot read {path}: {error}"))?;
    use sha2::{Digest, Sha256};
    let digest = Sha256::digest(&bytes);
    let hex: String = digest.iter().map(|byte| format!("{byte:02x}")).collect();
    Ok(format!("sha256:{hex}"))
}

fn cmd_tailor(args: &Args) -> Result<(), String> {
    let language = args
        .get("language")
        .ok_or_else(|| "missing --language".to_string())?
        .to_string();
    let deep_grammar_path = args
        .get("deep-grammar")
        .ok_or_else(|| "missing --deep-grammar".to_string())?
        .to_string();
    let smls_path = args
        .get("smls")
        .or_else(|| args.get("bindings"))
        .ok_or_else(|| "missing --smls".to_string())?
        .to_string();
    let deep_source = std::fs::read_to_string(&deep_grammar_path)
        .map_err(|error| format!("cannot read deep grammar: {error}"))?;
    let smls_source = std::fs::read_to_string(&smls_path)
        .map_err(|error| format!("cannot read appearance bindings: {error}"))?;
    let selectors = semalume::tailor::parse_smls_selectors(&smls_source)?;
    let extracted = semalume::tailor::extract_tokenizer_grammar(&deep_source, &selectors)?;
    semalume::tailor::compile_tailored(&extracted.source)
        .map_err(|error| format!("extracted grammar does not compile: {error}"))?;

    let out_dir = PathBuf::from(
        args.get("out-dir")
            .map(str::to_string)
            .unwrap_or_else(|| format!("extracted/{language}")),
    );
    std::fs::create_dir_all(&out_dir).map_err(|error| format!("cannot create out-dir: {error}"))?;
    let grammar_name = args
        .get("grammar-name")
        .map(str::to_string)
        .unwrap_or_else(|| format!("{language}.parg"));
    let grammar_path = out_dir.join(&grammar_name);
    std::fs::write(&grammar_path, &extracted.source)
        .map_err(|error| format!("cannot write extracted grammar: {error}"))?;

    let report_json = serde_json::json!({
        "kind": "semalume.lite-extraction-report",
        "schema_version": "1.0.0",
        "language": language,
        "deep_grammar": {
            "path": deep_grammar_path,
            "sha256": sha256_file(&deep_grammar_path)?,
        },
        "bindings": {
            "path": smls_path,
            "sha256": sha256_file(&smls_path)?,
            "selectors": extracted.selectors,
        },
        "selected_captures": extracted.selected_captures,
        "kept_captures": extracted.kept_captures,
        "grammar": {
            "path": grammar_path.display().to_string(),
            "grammar_name": extracted.grammar_name,
            "entry": extracted.entry,
            "sha256": sha256_file(grammar_path.to_str().unwrap_or_default())?,
        },
    });
    let report_path = out_dir.join("extraction-report.json");
    std::fs::write(
        &report_path,
        serde_json::to_string_pretty(&report_json).map_err(|error| error.to_string())? + "\n",
    )
    .map_err(|error| format!("cannot write extraction report: {error}"))?;
    println!(
        "extracted {language}: grammar={} selectors={} kept_captures={} report={}",
        grammar_path.display(),
        extracted.selectors.len(),
        extracted.kept_captures.len(),
        report_path.display()
    );
    Ok(())
}

#[cfg(feature = "memory-stats")]
#[global_allocator]
static MEMORY_ALLOCATOR: semalume::CountingAllocator = semalume::CountingAllocator;

fn main() {
    let mut argv: Vec<String> = std::env::args().skip(1).collect();
    if argv.is_empty() {
        usage();
    }
    let command = argv.remove(0);
    if command == "version" {
        println!("semalume-rs {}", semalume::VERSION);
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
        "semantic-tokens" => cmd_semantic_tokens(&args),
        "cst" => cmd_cst(&args),
        "explain" => cmd_explain(&args),
        "format" => cmd_format(&args),
        "incremental" => cmd_incremental(&args),
        "stream" => cmd_stream(&args),
        "index" => cmd_index(&args),
        "validate" => cmd_validate(&args),
        "lint" => cmd_lint(&args),
        "lsp" => cmd_lsp(&args),
        "mcp" => cmd_mcp(&args),
        "smp" => cmd_smp(&args),
        "tailor" | "extract" => cmd_tailor(&args),
        other => {
            eprintln!("error: unknown command: {other}");
            usage();
        }
    };
    #[cfg(feature = "memory-stats")]
    if std::env::var_os("SEMALUME_MEMORY_STATS").is_some() {
        let mut stats = semalume::memory::snapshot().to_value();
        if let Some(object) = stats.as_object_mut() {
            object.insert("kind".to_string(), serde_json::Value::String("semalume.memory-stats".to_string()));
            object.insert("schema_version".to_string(), serde_json::Value::String("1.0.0".to_string()));
        }
        eprintln!("{stats}");
    }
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
    let stdout = std::io::stdout();
    let mut out = stdout.lock();
    stream
        .write_canonical_json(&mut out)
        .and_then(|()| out.write_all(b"\n"))
        .map_err(|error| error.to_string())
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

fn cmd_stream(args: &Args) -> Result<(), String> {
    let lexicon = load_language(args)?;
    let language = language_id(args);
    let input = read_input(args)?;
    let chunk_size: usize = match args.get("chunk-size") {
        Some(value) => value
            .parse()
            .map_err(|_| format!("invalid --chunk-size: {value}"))?,
        None => 64,
    };
    if chunk_size == 0 {
        return Err("--chunk-size must be greater than zero".to_string());
    }
    let mut session =
        semalume::StreamingTokenizer::new(lexicon, &language, args.get("entry"));
    let mut updates = Vec::new();
    let mut start = 0usize;
    let mut chunks = 0usize;
    for (offset, character) in input.char_indices() {
        if offset > start && offset - start >= chunk_size {
            updates.push(
                session
                    .append(&input[start..offset])
                    .map_err(|error| error.to_string())?
                    .to_value(),
            );
            chunks += 1;
            start = offset;
        }
        let _ = character;
    }
    if start < input.len() || chunks == 0 {
        updates.push(
            session
                .append(&input[start..])
                .map_err(|error| error.to_string())?
                .to_value(),
        );
        chunks += 1;
    }
    let tokens = session
        .tokens()
        .map(|stream| stream.to_value())
        .unwrap_or(serde_json::Value::Null);
    let output = serde_json::json!({
        "kind": "semalume.stream-result",
        "schema_version": "1.0.0",
        "language": language,
        "entry": args.get("entry"),
        "chunks": chunks,
        "updates": updates,
        "state": session.state_value(),
        "checkpoint": session.checkpoint(),
        "tokens": tokens,
    });
    println!(
        "{}",
        serde_json::to_string(&output).map_err(|error| error.to_string())?
    );
    Ok(())
}

fn cmd_semantic_tokens(args: &Args) -> Result<(), String> {
    let lexicon = load_language(args)?;
    let language = language_id(args);
    let input = read_input(args)?;
    let encoding = args.get("encoding").unwrap_or("utf-16");
    let encoding = PositionEncoding::parse(encoding)
        .ok_or_else(|| format!("unsupported encoding: {encoding}"))?;
    let stream = lexicon
        .tokenize(&language, args.get("entry"), &input)
        .map_err(|error| error.to_string())?;
    let data = semtokens::encode_full(&stream.tokens, &input, encoding);
    let value = serde_json::json!({
        "kind": "semalume.semantic-tokens",
        "encoding": encoding.name(),
        "resultId": semtokens::result_id(&cst::text_hash(&input), encoding),
        "legend": {
            "tokenTypes": semtokens::TOKEN_TYPES,
            "tokenModifiers": semtokens::TOKEN_MODIFIERS,
        },
        "data": data,
    });
    println!("{value}");
    Ok(())
}

fn cmd_cst(args: &Args) -> Result<(), String> {
    let lexicon = load_language(args)?;
    let language = language_id(args);
    let input = read_input(args)?;
    let stream = lexicon
        .tokenize(&language, args.get("entry"), &input)
        .map_err(|error| error.to_string())?;
    let loaded = lexicon
        .language(&language)
        .ok_or_else(|| format!("unknown language: {language}"))?;
    let entry_name = stream.entry.clone();
    let (shape, complete) = match loaded.grammar.artifact.parse_shape(&entry_name, &input) {
        Ok(shape) => (Some(shape), true),
        Err(_) => match loaded
            .grammar
            .artifact
            .parse_shape_recovering(&entry_name, &input)
        {
            Ok(envelope) => {
                if envelope.get("ok").and_then(serde_json::Value::as_bool) == Some(true) {
                    (envelope.get("shape").cloned(), true)
                } else {
                    (
                        envelope
                            .get("shape")
                            .cloned()
                            .or_else(|| envelope.get("partial").cloned()),
                        false,
                    )
                }
            }
            Err(_) => (None, false),
        },
    };
    let tree = cst::build(
        &stream,
        &input,
        shape.as_ref(),
        complete,
        Some(&loaded.classification),
    );
    println!("{}", tree.to_value());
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
    print!(
        "{}",
        serialize::render_css(&theme, &vocabulary, profile.as_ref())
    );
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

fn styled_input(
    args: &Args,
) -> Result<
    (
        semalume::TokenStream,
        String,
        ThemeArtifact,
        Vocabulary,
        Option<AppearanceProfile>,
    ),
    String,
> {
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
    println!(
        "{}",
        serde_json::to_string(&value).map_err(|error| error.to_string())?
    );
    Ok(())
}

fn cmd_explain(args: &Args) -> Result<(), String> {
    let lexicon = load_language(args)?;
    let language = language_id(args);
    let input = read_input(args)?;
    let offset: usize = args
        .get("offset")
        .ok_or_else(|| "missing --offset".to_string())?
        .parse()
        .map_err(|_| "offset must be a byte index".to_string())?;
    let mut value = lexicon
        .explain(&language, args.get("entry"), &input, offset)
        .map_err(|error| error.to_string())?;
    if args.get("theme").is_some() && args.get("vocabulary").is_some() {
        let theme = load_theme(args)?;
        let vocabulary = load_vocabulary(args)?;
        let profile = load_profile(args)?;
        let context = StyleContext {
            theme: &theme,
            vocabulary: &vocabulary,
            profile: profile.as_ref(),
        };
        if let Some(token) = value.get("token").filter(|token| !token.is_null()) {
            let role = token
                .get("role")
                .and_then(serde_json::Value::as_str)
                .unwrap_or("");
            let modifiers: Vec<String> = token
                .get("modifiers")
                .and_then(serde_json::Value::as_array)
                .map(|items| {
                    items
                        .iter()
                        .filter_map(|item| item.as_str().map(str::to_string))
                        .collect()
                })
                .unwrap_or_default();
            let style = context.resolve(role, &modifiers);
            if let Some(object) = value.as_object_mut() {
                object.insert(
                    "style".to_string(),
                    semalume::present::resolved_style_value(&style),
                );
            }
        }
    }
    println!(
        "{}",
        serde_json::to_string_pretty(&value).map_err(|error| error.to_string())?
    );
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
    let mode = if args.get("range").is_some() {
        "range"
    } else if args.get("on-type").is_some() {
        "on-type"
    } else {
        "full"
    };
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
        "mode": mode,
        "edits": edits,
        "formatted": formatted,
    });
    println!(
        "{}",
        serde_json::to_string(&value).map_err(|error| error.to_string())?
    );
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
            .ok_or_else(|| {
                "each edit step must be a changes array or {changes:[...]}".to_string()
            })?;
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
    println!(
        "{}",
        serde_json::to_string_pretty(&receipt).map_err(|error| error.to_string())?
    );
    Ok(())
}

fn collect_dir_files(dir: &std::path::Path, out: &mut Vec<PathBuf>) -> Result<(), String> {
    let mut entries: Vec<PathBuf> = std::fs::read_dir(dir)
        .map_err(|error| format!("cannot read directory {}: {error}", dir.display()))?
        .filter_map(|entry| entry.ok())
        .map(|entry| entry.path())
        .collect();
    entries.sort();
    for path in entries {
        if path.is_dir() {
            collect_dir_files(&path, out)?;
        } else if path.is_file() {
            out.push(path);
        }
    }
    Ok(())
}

fn cmd_index(args: &Args) -> Result<(), String> {
    let lexicon = load_language(args)?;
    let language = language_id(args);
    let mut docs: std::collections::BTreeMap<String, (String, String)> =
        std::collections::BTreeMap::new();
    for spec in args.all("file") {
        let (uri, path) = match spec.split_once('=') {
            Some((uri, path)) => (uri.to_string(), path.to_string()),
            None => (format!("file://{spec}"), spec.to_string()),
        };
        let text = std::fs::read_to_string(&path)
            .map_err(|error| format!("cannot read {path}: {error}"))?;
        docs.insert(uri, (language.clone(), text));
    }
    for path in args.all("input") {
        let text = std::fs::read_to_string(path)
            .map_err(|error| format!("cannot read {path}: {error}"))?;
        let uri = format!("file://{path}");
        docs.insert(uri, (language.clone(), text));
    }
    for directory in args.all("dir") {
        let mut files = Vec::new();
        collect_dir_files(std::path::Path::new(directory), &mut files)?;
        for path in files {
            let text = std::fs::read_to_string(&path)
                .map_err(|error| format!("cannot read {}: {error}", path.display()))?;
            let uri = format!("file://{}", path.display());
            docs.insert(uri, (language.clone(), text));
        }
    }
    if docs.is_empty() {
        return Err("missing --file URI=FILE, --input FILE, or --dir DIR".to_string());
    }
    let mut index = semalume::SemanticIndex::new(&lexicon);
    index.rebuild(&docs).map_err(|error| error.to_string())?;
    let value = match args.get("format").unwrap_or("scip") {
        "scip" => index.export_scip(),
        "lsif" => index.export_lsif(),
        other => {
            return Err(format!(
                "unknown index format: {other} (expected scip or lsif)"
            ))
        }
    };
    let rendered = serde_json::to_string_pretty(&value).map_err(|error| error.to_string())?;
    match args.get("output") {
        Some(path) => {
            std::fs::write(path, format!("{rendered}\n")).map_err(|error| error.to_string())
        }
        None => {
            println!("{rendered}");
            Ok(())
        }
    }
}

fn cmd_lsp(args: &Args) -> Result<(), String> {
    let vocabulary = match args.get("vocabulary") {
        Some(_) => Some(load_vocabulary(args)?),
        None => None,
    };
    if let Some(workspace) = args.get("workspace") {
        let manifest = semalume::WorkspaceManifest::load(&PathBuf::from(workspace))
            .map_err(|error| error.to_string())?;
        let model = match args.get("model") {
            Some(path) => Some(
                semalume::format::FormattingModel::load(&PathBuf::from(path))
                    .map_err(|error| error.to_string())?,
            ),
            None => None,
        };
        return semalume::lsp::serve_workspace(manifest, model, vocabulary)
            .map_err(|error| error.to_string());
    }
    let lexicon = load_language(args)?;
    let language = language_id(args);
    let model = load_format_model(args, &language).ok();
    let index_cache = args.get("index-cache").map(PathBuf::from);
    semalume::lsp::serve_with_index_cache(
        lexicon,
        &language,
        args.get("entry"),
        model,
        vocabulary,
        index_cache,
    )
    .map_err(|error| error.to_string())
}

fn cmd_mcp(args: &Args) -> Result<(), String> {
    let lexicon = load_language(args)?;
    let language = language_id(args);
    let model = load_format_model(args, &language).ok();
    semalume::mcp::serve(lexicon, &language, args.get("entry"), model)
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

fn print_validation_report(report: &semalume::validate::ValidationReport) {
    for diagnostic in &report.diagnostics {
        eprintln!("{}", diagnostic.render());
    }
}

fn validation_sarif(report: &semalume::validate::ValidationReport) -> serde_json::Value {
    let results: Vec<serde_json::Value> = report
        .diagnostics
        .iter()
        .map(|diagnostic| {
            let level = match diagnostic.severity.as_str() {
                "error" => "error",
                "warning" => "warning",
                _ => "note",
            };
            let mut result = serde_json::json!({
                "ruleId": diagnostic.code,
                "level": level,
                "message": { "text": diagnostic.message },
            });
            if let Some(file) = &diagnostic.file {
                result["locations"] = serde_json::json!([{
                    "physicalLocation": { "artifactLocation": { "uri": file } }
                }]);
            }
            result
        })
        .collect();
    serde_json::json!({
        "$schema": "https://json.schemastore.org/sarif-2.1.0.json",
        "version": "2.1.0",
        "runs": [{
            "tool": {
                "driver": { "name": "semalume", "version": semalume::VERSION }
            },
            "results": results,
        }]
    })
}

/// Emits the validation report in the requested format. Text keeps the
/// existing stderr rendering; json/sarif print one machine-readable
/// document on stdout (stable codes, severity, message, optional file).
fn emit_validation_report(
    report: &semalume::validate::ValidationReport,
    format: &str,
) -> Result<(), String> {
    match format {
        "json" => {
            let value = serde_json::json!({
                "kind": "semalume.validation-report",
                "schema_version": "1.0.0",
                "ok": report.ok,
                "diagnostics": report.diagnostics,
            });
            println!(
                "{}",
                serde_json::to_string_pretty(&value).map_err(|error| error.to_string())?
            );
        }
        "sarif" => {
            println!(
                "{}",
                serde_json::to_string_pretty(&validation_sarif(report))
                    .map_err(|error| error.to_string())?
            );
        }
        _ => print_validation_report(report),
    }
    Ok(())
}

fn cmd_validate(args: &Args) -> Result<(), String> {
    let format = args.get("format").unwrap_or("text");
    if !matches!(format, "text" | "json" | "sarif") {
        return Err(format!(
            "unsupported validate format {format:?} (use text, json or sarif)"
        ));
    }
    let text = format == "text";
    if let Some(language_dir) = args.get("language-dir") {
        let vocabulary = args.require("vocabulary");
        let report = semalume::validate::validate_language_dir(
            &PathBuf::from(language_dir),
            &PathBuf::from(vocabulary),
            args.get("build-dir").map(PathBuf::from).as_deref(),
        );
        emit_validation_report(&report, format)?;
        if report.ok {
            if text {
                println!("language valid");
            }
            return Ok(());
        }
        if text {
            println!("language invalid");
        }
        std::process::exit(1);
    }
    let classification_path = PathBuf::from(args.require("classification"));
    let grammar_path = PathBuf::from(args.require("grammar"));
    let vocabulary = args
        .get("vocabulary")
        .map(|path| Vocabulary::load(&PathBuf::from(path)).map_err(|error| error.to_string()))
        .transpose()?;
    let mut report = semalume::validate::validate_compiled_pair(
        &classification_path,
        &grammar_path,
        vocabulary.as_ref(),
    );
    if let Some(theme_path) = args.get("theme") {
        if let Err(error) = ThemeArtifact::load(&PathBuf::from(theme_path)) {
            report
                .diagnostics
                .push(semalume::validate::ValidationDiagnostic {
                    severity: "error".to_string(),
                    code: "theme-artifact".to_string(),
                    message: error.to_string(),
                    file: Some(theme_path.to_string()),
                });
            report.ok = false;
        }
    }
    if let Some(lint_path) = args.get("lint") {
        if let Err(error) = semalume::SemanticLintArtifact::load(&PathBuf::from(lint_path)) {
            report
                .diagnostics
                .push(semalume::validate::ValidationDiagnostic {
                    severity: "error".to_string(),
                    code: "lint-artifact".to_string(),
                    message: error.to_string(),
                    file: Some(lint_path.to_string()),
                });
            report.ok = false;
        }
    }
    if let Some(overlay_path) = args.get("overlay") {
        if let Err(error) = semalume::SemanticOverlayArtifact::load(&PathBuf::from(overlay_path)) {
            report
                .diagnostics
                .push(semalume::validate::ValidationDiagnostic {
                    severity: "error".to_string(),
                    code: "overlay-artifact".to_string(),
                    message: error.to_string(),
                    file: Some(overlay_path.to_string()),
                });
            report.ok = false;
        }
    }
    emit_validation_report(&report, format)?;
    if report.ok {
        if text {
            println!("artifact valid");
        }
        Ok(())
    } else {
        if text {
            println!("artifact invalid");
        }
        std::process::exit(1);
    }
}

fn cmd_lint(args: &Args) -> Result<(), String> {
    if args.get("lint").is_none() {
        return Err("missing --lint".to_string());
    }
    let lexicon = load_language(args)?;
    let language = language_id(args);
    let input = read_input(args)?;
    let mut engine = IncrementalEngine::new(lexicon, &language, args.get("entry"));
    let uri = format!("file:///input.{}", language);
    engine
        .open(&uri, 1, &input)
        .map_err(|error| error.to_string())?;
    let diagnostics: Vec<serde_json::Value> = engine
        .diagnostics(&uri)
        .iter()
        .map(|diagnostic| diagnostic.to_value())
        .collect();
    let value = serde_json::json!({
        "kind": "semalume.lint-result",
        "schema_version": "1.0.0",
        "language": language,
        "diagnostics": diagnostics,
    });
    println!(
        "{}",
        serde_json::to_string_pretty(&value).map_err(|error| error.to_string())?
    );
    Ok(())
}
