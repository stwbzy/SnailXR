//! `snailxr-hub-cli`: SnailXR Server without a window. See `snail_hub_core::cli`.

fn main() {
    let args: Vec<String> = std::env::args().skip(1).collect();
    let code = snail_hub_core::cli::main_with(args, &mut std::io::stdout(), &mut std::io::stderr());
    std::process::exit(code);
}
