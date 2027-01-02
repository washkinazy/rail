#![forbid(unsafe_code)]

mod backend;
mod bluetooth;
mod config;
mod icons;
mod panel;
mod tray;
mod workspaces;

use std::{
    collections::hash_map::DefaultHasher,
    env,
    fs::{File, OpenOptions},
    hash::{Hash, Hasher},
    os::unix::fs::{MetadataExt, OpenOptionsExt},
    path::PathBuf,
    process::ExitCode,
};

use anyhow::{Context, Result, bail, ensure};
use backend::{Audio, Camera, Metrics, Network, Privacy};
use workspaces::Snapshot;

#[derive(Debug)]
enum Message {
    Workspaces(Option<Snapshot>),
    Audio(Option<Audio>),
    Metrics(Metrics),
    Privacy(Option<Privacy>),
    Camera(Option<Camera>),
    Network(Option<Network>),
    Bluetooth(Option<bluetooth::Bluetooth>),
    Tray(Option<tray::Tray>),
}

fn main() -> ExitCode {
    match run() {
        Ok(()) => ExitCode::SUCCESS,
        Err(error) => {
            eprintln!("rail: {error:#}");
            ExitCode::FAILURE
        }
    }
}

fn run() -> Result<()> {
    let args: Vec<_> = env::args_os().skip(1).collect();
    match args.as_slice() {
        [] => {}
        [arg] if arg == "daemon" => {}
        [arg] if arg == "--help" || arg == "-h" => {
            println!("Usage: rail [daemon | --check-config]\nRuns the Rail panel until stopped.");
            return Ok(());
        }
        [arg] if arg == "--version" || arg == "-V" => {
            println!("rail {}", env!("CARGO_PKG_VERSION"));
            return Ok(());
        }
        [arg] if arg == "--check-config" => {
            config::Config::load()?;
            println!("Rail configuration is valid.");
            return Ok(());
        }
        _ => bail!("usage: rail [daemon | --check-config]"),
    }
    let config = config::Config::load()?;
    let _instance = claim()?;
    panel::run(config)
}

fn claim() -> Result<File> {
    let runtime =
        PathBuf::from(env::var_os("XDG_RUNTIME_DIR").context("XDG_RUNTIME_DIR is unset")?);
    let metadata = runtime.metadata()?;
    ensure!(
        runtime.is_absolute() && metadata.is_dir() && metadata.mode() & 0o077 == 0,
        "Rail needs a private XDG_RUNTIME_DIR"
    );
    let display = env::var_os("WAYLAND_DISPLAY").unwrap_or_else(|| "wayland-0".into());
    let mut hash = DefaultHasher::new();
    runtime.join(display).hash(&mut hash);
    let lock = OpenOptions::new()
        .create(true)
        .write(true)
        .truncate(false)
        .mode(0o600)
        .open(runtime.join(format!("rail-{:016x}.lock", hash.finish())))?;
    lock.try_lock()
        .context("another Rail instance is using this display")?;
    Ok(lock)
}
