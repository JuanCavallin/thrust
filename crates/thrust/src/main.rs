//! `thrust`: the board CLI. Everything lives in the library half (`thrust_board::cli`).

fn main() {
    // Lossy rather than a panic on a non-UTF-8 argument: it can only be a path or text.
    let argv: Vec<String> = std::env::args_os()
        .skip(1)
        .map(|a| a.to_string_lossy().into_owned())
        .collect();
    let code = thrust_board::cli::run(&argv);
    // The hardened git runner keeps an empty hooks dir in the temp dir; remove it before exit.
    thrust_git::cleanup();
    std::process::exit(code);
}
