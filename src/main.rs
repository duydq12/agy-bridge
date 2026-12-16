fn main() {
    let args: Vec<String> = std::env::args().skip(1).collect();
    std::process::exit(claude_agy::cli::main_with(args));
}
