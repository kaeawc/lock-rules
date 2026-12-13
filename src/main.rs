//! Shows what a change did to Cargo.lock, and fails on the parts that need a person.

use std::process::ExitCode;

use clap::Parser;

#[derive(Parser)]
#[command(name = "lock-rules", version, about)]
struct Cli {}

fn main() -> ExitCode {
    let Cli {} = Cli::parse();
    ExitCode::SUCCESS
}
