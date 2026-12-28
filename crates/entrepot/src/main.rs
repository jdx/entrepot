//! Run commands on another machine as if they ran here.

use eyre::Result;
use std::io;
use usage_rs::{Args, Cli, Subcommands};

/// Run commands on another machine as if they ran here
#[derive(Debug, Cli)]
#[usage(bin = "entrepot", version = env!("CARGO_PKG_VERSION"), completion)]
struct Entrepot {
    #[usage(subcommand)]
    command: Commands,
}

#[derive(Debug, Subcommands)]
enum Commands {
    /// Generate shell completions
    Completion(usage_rs::completion::Completion),
    /// Generate a usage spec for the CLI
    #[usage(hide)]
    Usage(Usage),
}

#[derive(Debug, Args)]
struct Usage {}

fn main() -> Result<()> {
    match Entrepot::parse().command {
        Commands::Completion(completion) => {
            completion.run_split("entrepot", &mut io::stdout(), &mut io::stderr())?;
        }
        Commands::Usage(_) => {
            print!(
                "// @generated from usage-rs metadata\n{}",
                Entrepot::to_kdl()
            );
        }
    }
    Ok(())
}
