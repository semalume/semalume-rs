use semalume::LoadedGrammar;

fn main() {
    let args: Vec<String> = std::env::args().collect();
    if args.len() != 4 {
        eprintln!("usage: dump_shape GRAMMAR ENTRY 'INPUT'");
        std::process::exit(64);
    }
    let grammar = LoadedGrammar::load(std::path::Path::new(&args[1])).expect("grammar");
    let shape = grammar
        .artifact
        .parse_shape(&args[2], &args[3])
        .expect("parse");
    println!("{}", serde_json::to_string_pretty(&shape).unwrap());
}
