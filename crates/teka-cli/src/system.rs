use crate::{device::DeviceClient, target::BoxOptions};
use anyhow::{bail, ensure, Context, Result};
use clap::{Args, Subcommand};
use serde_json::Value;
use std::{
    path::{Path, PathBuf},
    time::{Duration, Instant},
};

#[derive(Debug, Subcommand)]
pub enum SystemCommand {
    /// Print device system status JSON
    Status(StatusOptions),
    /// Upload and apply a system update file
    Update(UpdateOptions),
}

#[derive(Clone, Debug, Args)]
pub struct StatusOptions {
    #[command(flatten)]
    pub target: BoxOptions,
}

#[derive(Clone, Debug, Args)]
pub struct UpdateOptions {
    #[command(flatten)]
    pub target: BoxOptions,
    /// System update image
    #[arg(value_name = "FILE", value_hint = clap::ValueHint::FilePath)]
    pub file: PathBuf,
    /// Apply without rebooting the device
    #[arg(long)]
    pub no_reboot: bool,
    /// Wait for a rebooting update to commit
    #[arg(long)]
    pub wait: bool,
}

fn env_u64(name: &str, default: u64) -> Result<u64> {
    match std::env::var(name) {
        Ok(value) => value.parse().with_context(|| format!("invalid {name}")),
        Err(_) => Ok(default),
    }
}

pub fn poll_interval() -> Duration {
    Duration::from_millis(env_u64("TEKA_UPDATE_POLL_MS", 1000).unwrap_or(1000))
}

pub fn update_deadline() -> Result<Instant> {
    let secs = env_u64("TEKA_UPDATE_WAIT_SEC", 900)?;
    Ok(Instant::now() + Duration::from_secs(secs))
}

pub fn apply(client: &DeviceClient, file: &Path, reboot: bool) -> Result<Value> {
    client.sysupdate_apply(file, reboot)
}

pub fn wait_for_commit(
    host: &str,
    password: Option<&str>,
    version: &str,
    deadline: Instant,
) -> Result<Value> {
    crate::device::authentication(teka::client::wait_for_commit(
        host,
        password,
        version,
        deadline,
        poll_interval(),
    ))
}

pub fn run_status(args: StatusOptions) -> Result<()> {
    let target = args.target.single_target()?;
    let label = target.label()?;
    let client = DeviceClient::new(&target.url)?;
    client
        .authenticate()
        .with_context(|| format!("authenticate {label}"))?;
    let status = client.teka_status()?;
    println!("{}", serde_json::to_string(&status)?);
    Ok(())
}

pub fn run_update(args: UpdateOptions) -> Result<()> {
    let target = args.target.single_target()?;
    let label = target.label()?;
    let manifest = teka::tpk::read_single(&args.file, teka::tpk::ComponentType::Os)?;
    let file = args
        .file
        .canonicalize()
        .with_context(|| format!("open {}", args.file.display()))?;
    let client = DeviceClient::new(&target.url)?;
    let password = client
        .authenticate()
        .with_context(|| format!("authenticate {label}"))?;
    let architecture = client.architecture()?;
    ensure!(
        manifest.arch.as_str() == architecture,
        "{} is for {}; device is {architecture}",
        args.file.display(),
        manifest.arch.as_str()
    );
    let reboot = !args.no_reboot;
    let response = apply(&client, &file, reboot)?;
    let version = match response["status"].as_str() {
        Some("STAGED") => response["version"]
            .as_str()
            .filter(|v| !v.is_empty())
            .context("device returned no staged OS version")?,
        Some("NOOP") => return Ok(()),
        _ => bail!("device returned an invalid system update status"),
    };
    if !reboot {
        return Ok(());
    }
    ensure!(
        response["reboot_scheduled"] == true,
        "system update {version} staged but reboot was not scheduled"
    );
    if args.wait {
        let final_status = wait_for_commit(
            &target.url,
            password.as_deref(),
            version,
            update_deadline()?,
        )?;
        println!("{}", serde_json::to_string(&final_status)?);
    }
    Ok(())
}
