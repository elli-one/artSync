//! `artsync-daemon`: runs jobs in the background.

use std::io;
use std::process::ExitCode;

use artsync_config::Paths;
use artsync_core::task::{Known, Phase};
use artsync_daemon::protocol::{Connection, Request, Response};
use artsync_daemon::scheduler::Scheduler;
use artsync_daemon::server::Service;
use artsync_daemon::{desktop, systemd, tray};
use clap::{Parser, Subcommand};

/// Background service of artsync: runs jobs by schedule and when their device is connected.
#[derive(Parser)]
#[command(version)]
struct Args {
    #[command(subcommand)]
    command: Command,
}

#[derive(Subcommand)]
enum Command {
    /// Work until a signal arrives (what systemd starts)
    Run {
        /// No symbol in the panel
        #[arg(long)]
        no_tray: bool,
    },
    /// Start the service now and with every login (systemd user service)
    Install,
    /// Stop the service and do not start it any more
    Uninstall,
    /// Show whether the service is running and what it is doing
    Status,
}

fn main() -> ExitCode {
    let Some(paths) = Paths::from_env() else {
        eprintln!("error: HOME is not set");
        return ExitCode::from(2);
    };
    let result = match Args::parse().command {
        Command::Run { no_tray } => run(paths, no_tray),
        Command::Install => systemd::install(&paths.config_dir).map(|f| {
            println!("Installed and started: {}", f.display());
            ExitCode::SUCCESS
        }),
        Command::Uninstall => systemd::uninstall(&paths.config_dir).map(|was_there| {
            println!(
                "{}",
                if was_there {
                    "Stopped and removed."
                } else {
                    "The service is not installed."
                }
            );
            ExitCode::SUCCESS
        }),
        Command::Status => status(&paths),
    };
    result.unwrap_or_else(|e| {
        eprintln!("error: {e}");
        ExitCode::FAILURE
    })
}

fn run(paths: Paths, no_tray: bool) -> io::Result<ExitCode> {
    use signal_hook::consts::{SIGHUP, SIGINT, SIGTERM};
    // First of all, so that no signal ends the service in the middle of something.
    let mut signals = signal_hook::iterator::Signals::new([SIGHUP, SIGINT, SIGTERM])?;
    let Some(service) = Service::new(paths)? else {
        // No reason for systemd to try again.
        println!("The service is already running.");
        return Ok(ExitCode::SUCCESS);
    };
    service.listen()?;
    println!("listening on {}", service.paths.socket().display());
    let scheduler = Scheduler::new(service.clone(), desktop::notifier(&service));
    std::thread::spawn(move || scheduler.run());
    if !no_tray {
        let s = service.clone();
        std::thread::spawn(move || tray::run(&s));
    }
    signals.forever().next();
    println!("stopping");
    // The second signal does not wait: the device may not respond.
    std::thread::spawn(move || {
        if signals.forever().next().is_some() {
            std::process::exit(130);
        }
    });
    service.shut_down();
    Ok(ExitCode::SUCCESS)
}

fn status(paths: &Paths) -> io::Result<ExitCode> {
    let Ok(mut c) = Connection::connect(paths) else {
        println!("The service is not running.");
        return Ok(ExitCode::from(3));
    };
    let hello = match c.hello(paths, false)? {
        Ok(h) => h,
        Err(why) => return Err(io::Error::other(why)),
    };
    println!(
        "The service is running (version {}, PID {}).",
        hello.version, hello.pid
    );
    let request = Request::Sync {
        // Never the current one, so that the answer comes immediately.
        revision: u64::MAX,
        known: std::collections::BTreeMap::<u64, Known>::new(),
    };
    if let Response::Sync { tasks, .. } = c.request(&request)? {
        for t in tasks.iter().filter(|t| t.phase() != Phase::Done) {
            println!("  {}: {:?}", t.job_id(), t.phase());
        }
    }
    Ok(ExitCode::SUCCESS)
}
