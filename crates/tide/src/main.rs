use clap::Parser;

#[derive(Parser)]
#[command(name = "tide", version, about)]
struct Cli {}

fn main() -> anyhow::Result<()> {
    Cli::parse();
    Ok(())
}
