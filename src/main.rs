use std::{ffi::OsString, process::ExitCode};

use anyhow::Result;
use clap::{Parser, Subcommand};

mod client;
mod config;
mod docker;
mod runtime;
mod tui;

#[derive(Parser)]
#[command(version, about)]
struct Cli {
    #[command(subcommand)]
    command: Command,
}

#[derive(Subcommand)]
enum Command {
    /// Manage the Lupine server container.
    Server {
        #[command(subcommand)]
        action: ServerAction,
    },
    /// Manage the Docker runtime and Lupine client libraries.
    Client {
        #[command(subcommand)]
        action: ClientAction,
    },
    /// Edit server addresses and the image tag.
    Configure,
    /// Implement the Docker OCI runtime via runc.
    Runtime,
    /// Query remote GPUs using nvidia-smi.
    #[command(trailing_var_arg = true, disable_help_flag = true)]
    NvidiaSmi {
        #[arg(allow_hyphen_values = true)]
        args: Vec<OsString>,
    },
}

#[derive(Subcommand)]
pub enum ServerAction {
    /// Pull the Lupine server image and replace an outdated container.
    ///
    /// If a container exists and uses a different image, replace it on the
    /// lupine network and preserve its running or stopped state.
    Update,
    /// Start the Lupine server, creating its container if needed.
    ///
    /// Pull the server image if it is missing and attach a newly created
    /// container to the lupine network.
    Up,
    /// Stop the Lupine server and keep its container for the next start.
    Down,
}

#[derive(Subcommand)]
enum ClientAction {
    /// Install remotegpu-ctk and register the remotegpu Docker runtime.
    ///
    /// Install the executable at /usr/bin/remotegpu-ctk and update Docker's
    /// daemon.json. Reload Docker before using the runtime.
    Init,
    /// Update the Lupine client image, libraries, and network.
    ///
    /// Pull the client image, export its libraries and nvidia-smi to the
    /// lupine-lib volume, and create the lupine network if needed.
    Update,
}

fn run() -> Result<ExitCode> {
    // Forward runtime arguments verbatim, including runc's own help and version flags.
    let mut args = std::env::args_os().skip(1);
    if args.next().as_deref() == Some(std::ffi::OsStr::new("runtime")) {
        return runtime::run(args.collect());
    }

    match Cli::parse().command {
        Command::Server { action } => docker::server(action)?,
        Command::Client {
            action: ClientAction::Init,
        } => client::init()?,
        Command::Client {
            action: ClientAction::Update,
        } => client::update()?,
        Command::Configure => tui::configure()?,
        Command::NvidiaSmi { args } => return client::nvidia_smi(args),
        Command::Runtime => unreachable!("runtime is dispatched before CLI parsing"),
    }
    Ok(ExitCode::SUCCESS)
}

fn main() -> ExitCode {
    match run() {
        Ok(code) => code,
        Err(error) => {
            eprintln!("remotegpu-ctk: {error:#}");
            ExitCode::FAILURE
        }
    }
}
