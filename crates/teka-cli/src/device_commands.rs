use crate::{
    build_check,
    device::{
        box_hostname, check_box_ids, check_hostnames, dns_hostname, lookup_credentials,
        parse_device, DeviceClient,
    },
    device_store::{self, Connection, Metadata},
    target::{BoxOptions, BoxTarget},
};
use anyhow::{bail, Context, Result};
use clap::Subcommand;
use serde_json::{json, Value};
use std::{
    collections::{BTreeMap, BTreeSet},
    io::IsTerminal,
    net::{IpAddr, SocketAddr},
    sync::mpsc,
    time::{Duration, Instant},
};
use teka::client::discovery::{discover, DiscoveredDevice};

#[derive(Debug, Subcommand)]
pub enum DeviceCommand {
    /// List known devices, or discover devices on the local network
    List {
        /// Match hostname, part number, or serial (case-insensitive substring)
        patterns: Vec<String>,
        /// Perform fresh network discovery instead of listing known devices
        #[arg(long)]
        discover: bool,
        /// Seconds to browse during discovery
        #[arg(long, default_value = "2", requires = "discover", value_parser = clap::value_parser!(u64).range(1..))]
        timeout: u64,
        #[arg(long)]
        json: bool,
    },
    /// Authenticate and select default deployment targets
    Select {
        /// Select a saved box ID, match by hostname, part number, or serial, or pass an HTTP(S) URL
        patterns: Vec<String>,
    },
    /// Forget known devices and their saved credentials
    Forget {
        /// Match known devices by hostname, part number, or serial
        patterns: Vec<String>,
    },
    /// Report device selection, credentials, and connectivity
    Status {
        /// Match known devices by hostname, part number, or serial
        #[arg(conflicts_with_all = ["boxes", "devices"])]
        patterns: Vec<String>,
        #[command(flatten)]
        target: BoxOptions,
        #[arg(long)]
        json: bool,
    },
}

pub fn run(command: DeviceCommand) -> Result<()> {
    let color = std::io::stdout().is_terminal() && std::env::var_os("NO_COLOR").is_none();
    match command {
        DeviceCommand::List {
            patterns,
            discover: network,
            timeout,
            json,
        } => {
            if network {
                let devices = discover_devices(timeout, json, &patterns)?;
                let mut seen = BTreeSet::new();
                let devices: Vec<_> = devices
                    .into_iter()
                    .filter(|device| matches_discovered(device, &patterns))
                    .filter(|device| {
                        seen.insert(device_identity(&device.url, device.sn.as_deref()))
                    })
                    .collect();
                if let Err(error) =
                    check_hostnames(devices.iter().map(|device| device.url.as_str()))
                {
                    eprintln!("teka: {error}");
                }
                let devices = discovery_status(devices)?;
                if json {
                    println!("{}", serde_json::to_string(&devices)?);
                } else {
                    print_discovery(&devices, color);
                    build_check::note(if devices.is_empty() {
                        "Check that your device is on the same network."
                    } else {
                        "Select: teka box select <PATTERN>"
                    });
                }
            } else {
                let config = device_store::connections()?;
                let boxes: Vec<_> = config
                    .boxes
                    .iter()
                    .filter(|(id, record)| {
                        matches_patterns(Some(id), &record.url, &record.metadata, &patterns)
                    })
                    .collect();
                if json {
                    println!(
                        "{}",
                        json!(boxes.iter().map(|(hostname, record)| json!({
                        "hostname": hostname, "url": record.url, "selected": record.selected,
                        "pn": record.metadata.pn, "sn": record.metadata.sn
                    })).collect::<Vec<_>>())
                    );
                } else {
                    for (hostname, record) in boxes {
                        let marker = if record.selected { '*' } else { ' ' };
                        println!("{marker} {hostname}");
                    }
                }
            }
        }
        DeviceCommand::Select { patterns } => {
            let mut patterns = patterns
                .into_iter()
                .map(
                    |pattern| match pattern.trim_matches(['[', ']']).parse::<IpAddr>() {
                        Ok(IpAddr::V4(ip)) => parse_device(&ip.to_string()),
                        Ok(IpAddr::V6(ip)) => parse_device(&format!("[{ip}]")),
                        Err(_) => Ok(pattern),
                    },
                )
                .collect::<Result<Vec<_>>>()?;
            let config = device_store::connections()?;
            for pattern in patterns
                .iter_mut()
                .filter(|pattern| !pattern.contains("://"))
            {
                let id = pattern.to_ascii_lowercase();
                config.check_hostname(&id)?;
                if let Some(record) = config.boxes.get(&id) {
                    pattern.clone_from(&record.url);
                }
            }
            if patterns.is_empty() {
                require_terminal()?;
            }
            let known = known_devices(&config);
            let mut candidates = if patterns.is_empty() {
                BTreeMap::new()
            } else {
                known.clone()
            };
            for pattern in patterns.iter().filter(|pattern| pattern.contains("://")) {
                candidates.entry(parse_device(pattern)?).or_default();
            }
            let mut discovered = BTreeSet::new();
            if patterns.is_empty() || patterns.iter().any(|pattern| !pattern.contains("://")) {
                for device in discover_devices(2, false, &patterns)? {
                    discovered.insert(device.url.clone());
                    let metadata = candidates
                        .entry(device.url)
                        .or_insert_with_key(|url| known.get(url).cloned().unwrap_or_default());
                    metadata.pn = device.pn.or(metadata.pn.take());
                    metadata.sn = device.sn.or(metadata.sn.take());
                }
            }
            let mut selected = if patterns.is_empty() {
                choose_devices(&candidates, &config, "Select devices", true)?
            } else {
                resolve_patterns(&candidates, &config, &patterns)?
            };
            // Prefer current advertisements over saved aliases that may be stale.
            selected.sort_by_key(|url| !discovered.contains(url));
            let selected = unique_urls(&candidates, selected);
            let targets = selected
                .into_iter()
                .map(|url| BoxTarget::from_url(url, &config))
                .collect::<Result<Vec<_>>>()?;
            check_box_ids(targets.iter().filter_map(|target| {
                target
                    .id
                    .as_ref()
                    .map(|id| Ok((id.clone(), target.url.as_str())))
            }))?;
            for target in &targets {
                if let Some(id) = &target.id {
                    config.check_target(id, &target.url)?;
                }
            }
            let clients = targets
                .iter()
                .map(|target| DeviceClient::new(&target.url))
                .collect::<Result<Vec<_>>>()?;
            let shared = std::env::var("TEKA_PASSWORD")
                .ok()
                .filter(|password| !password.is_empty());
            let mut passwords = Passwords {
                from_env: shared.is_some(),
                prompted: shared.is_some() || targets.len() < 2,
                shared,
                confirmed: false,
            };
            let mut attempts = passwords
                .shared
                .as_deref()
                .filter(|_| passwords.from_env)
                .map(|password| authenticate_parallel(&clients, password))
                .unwrap_or_default()
                .into_iter();
            let mut authenticated = Vec::with_capacity(targets.len());
            for (target, client) in targets.iter().zip(&clients) {
                let url = &target.url;
                let label = target.label()?;
                let result = if passwords.from_env {
                    match attempts.next().unwrap() {
                        Err(error)
                            if password_rejected(&error) && std::io::stdin().is_terminal() =>
                        {
                            eprintln!("teka: password rejected for {label}");
                            passwords.shared = None;
                            authenticate(
                                client,
                                url,
                                &label,
                                &config,
                                &mut passwords,
                                targets.len(),
                            )
                        }
                        result => result,
                    }
                } else {
                    authenticate(client, url, &label, &config, &mut passwords, targets.len())
                };
                let password = result.with_context(|| format!("authenticate {label}"))?;
                let id = match &target.id {
                    Some(id) => id.clone(),
                    None => reported_box_id(client)
                        .with_context(|| format!("read box ID from {label}"))?,
                };
                config.check_target(&id, url)?;
                authenticated.push(Connection {
                    id,
                    url,
                    password,
                    metadata: &candidates[url],
                });
            }
            check_box_ids(
                authenticated
                    .iter()
                    .map(|connection| Ok((connection.id.clone(), connection.url))),
            )?;
            device_store::save_selection(&authenticated)?;
            for connection in authenticated {
                println!("Selected {}", connection.id);
            }
        }
        DeviceCommand::Forget { patterns } => {
            let config = device_store::connections()?;
            for pattern in patterns.iter().filter(|pattern| pattern.contains("://")) {
                parse_device(pattern)?;
            }
            let candidates = known_devices(&config);
            let selected = if patterns.is_empty() {
                choose_devices(&candidates, &config, "Forget devices", false)?
            } else {
                resolve_patterns(&candidates, &config, &patterns)?
            };
            for url in selected {
                let id = config.id_for_url(&url)?.context("missing saved box ID")?;
                device_store::forget_connection(&url)?;
                println!("Forgot {id}");
            }
        }
        DeviceCommand::Status {
            patterns,
            target,
            json,
        } => {
            let config = device_store::connections()?;
            let mut candidates = known_devices(&config);
            let (targets, source) = if patterns.is_empty() {
                target.required_with_source()?
            } else {
                for pattern in patterns.iter().filter(|pattern| pattern.contains("://")) {
                    candidates.entry(parse_device(pattern)?).or_default();
                }
                (
                    resolve_patterns(&candidates, &config, &patterns)?,
                    "arguments",
                )
            };
            for url in &targets {
                candidates.entry(url.clone()).or_default();
            }
            let targets = unique_urls(&candidates, targets);
            check_box_ids(
                targets
                    .iter()
                    .map(|url| Ok((target_label(&config, url)?, url.as_str()))),
            )?;
            let reports = targets
                .into_iter()
                .map(|device| {
                    let report = status(&device).with_context(|| format!("status for {device}"))?;
                    Ok((device, report))
                })
                .collect::<Result<BTreeMap<_, _>>>()?;
            if json {
                println!("{}", json!(status_json(&config, reports)?));
            } else {
                let (highlight, reset) = if color {
                    ("\x1b[1;36m", "\x1b[0m")
                } else {
                    ("", "")
                };
                println!("Device list: {source}\n");
                for (index, (device, report)) in reports.iter().enumerate() {
                    if index != 0 {
                        println!();
                    }
                    println!("ID: {highlight}{}{reset}", target_label(&config, device)?);
                    println!("URL: {device}");
                    for (label, key) in [("Credentials", "credentials"), ("DNS", "dns")] {
                        println!("{label}: {}", report[key].as_str().unwrap_or("none"));
                    }
                    println!("Reachable: {}", report["reachability"] == "reachable");
                    println!("Auth: {}", report["auth"].as_str().unwrap_or("unverified"));
                    print_addresses(report, color, "");
                    let resolution = report["dns"].as_str().unwrap();
                    if report["reachability"] == "reachable"
                        && matches!(resolution, "failed" | "timeout")
                    {
                        eprintln!("⚠ {device}: address lookup {resolution}; device is reachable.");
                    }
                }
            }
        }
    }
    Ok(())
}

fn reported_box_id(client: &DeviceClient) -> Result<String> {
    let status = client.teka_status()?;
    let hostname = &status["hostname"];
    let hostname = hostname["current"]
        .as_str()
        .or_else(|| hostname.as_str())
        .context("box status has no hostname")?;
    let url = reqwest::Url::parse(&format!("http://{hostname}/"))?;
    if !url
        .domain()
        .is_some_and(|domain| domain.eq_ignore_ascii_case(hostname))
    {
        bail!("box status has an invalid hostname");
    }
    let id = dns_hostname(&url)?.context("box status has no hostname")?;
    device_store::parse_box_id(id)
}

fn target_label(config: &device_store::Config, url: &str) -> Result<String> {
    match config.id_for_url(url)? {
        Some(id) => Ok(id.to_owned()),
        None => box_hostname(url),
    }
}

fn status_json(
    config: &device_store::Config,
    reports: BTreeMap<String, Value>,
) -> Result<BTreeMap<String, Value>> {
    let mut output = BTreeMap::new();
    for (url, mut report) in reports {
        let hostname = target_label(config, &url)?;
        report["url"] = json!(url);
        let reachability = report
            .as_object_mut()
            .unwrap()
            .remove("reachability")
            .context("status report has no reachability")?;
        report["reachable"] = json!(reachability == "reachable");
        if output.insert(hostname.clone(), report).is_some() {
            bail!("multiple device URLs share JSON key {hostname:?}; query them separately");
        }
    }
    Ok(output)
}

fn known_devices(config: &device_store::Config) -> BTreeMap<String, Metadata> {
    config
        .boxes
        .values()
        .map(|record| (record.url.clone(), record.metadata.clone()))
        .collect()
}

fn matches_patterns(id: Option<&str>, url: &str, metadata: &Metadata, patterns: &[String]) -> bool {
    patterns.is_empty()
        || patterns
            .iter()
            .any(|pattern| matches_pattern(id, url, metadata, pattern))
}

fn matches_pattern(id: Option<&str>, url: &str, metadata: &Metadata, pattern: &str) -> bool {
    if pattern.contains("://") {
        return crate::device::canonical_url(pattern).ok().as_deref() == Some(url);
    }
    let pattern = pattern.to_lowercase();
    let hostname = box_hostname(url).ok();
    let host = reqwest::Url::parse(url).ok();
    let values = [
        id,
        hostname.as_deref(),
        host.as_ref().and_then(reqwest::Url::host_str),
        metadata.pn.as_deref(),
        metadata.sn.as_deref(),
    ];
    values
        .iter()
        .flatten()
        .any(|value| value.to_lowercase().contains(&pattern))
}

fn resolve_patterns(
    devices: &BTreeMap<String, Metadata>,
    config: &device_store::Config,
    patterns: &[String],
) -> Result<Vec<String>> {
    let mut selected = BTreeSet::new();
    for pattern in patterns {
        let mut matches = Vec::new();
        for (url, metadata) in devices {
            if matches_pattern(config.id_for_url(url)?, url, metadata, pattern) {
                matches.push(url.clone());
            }
        }
        if matches.is_empty() {
            bail!("no devices match pattern {pattern:?}");
        }
        selected.extend(matches);
    }
    Ok(selected.into_iter().collect())
}

fn device_identity(url: &str, serial: Option<&str>) -> String {
    match serial.map(str::trim).filter(|serial| !serial.is_empty()) {
        Some(serial) => format!("sn:{serial}"),
        None => format!("url:{url}"),
    }
}

fn unique_urls(devices: &BTreeMap<String, Metadata>, urls: Vec<String>) -> Vec<String> {
    let mut seen = BTreeSet::new();
    urls.into_iter()
        .filter(|url| seen.insert(device_identity(url, devices[url].sn.as_deref())))
        .collect()
}

fn matches_discovered(device: &DiscoveredDevice, patterns: &[String]) -> bool {
    matches_patterns(
        None,
        &device.url,
        &Metadata {
            pn: device.pn.clone(),
            sn: device.sn.clone(),
        },
        patterns,
    )
}

fn discovered_count(devices: &[DiscoveredDevice], patterns: &[String]) -> usize {
    devices
        .iter()
        .filter(|device| matches_discovered(device, patterns))
        .map(|device| device_identity(&device.url, device.sn.as_deref()))
        .collect::<BTreeSet<_>>()
        .len()
}

fn discover_devices(
    timeout: u64,
    quiet: bool,
    patterns: &[String],
) -> Result<Vec<DiscoveredDevice>> {
    let started = Instant::now();
    if !quiet {
        build_check::progress("Discovering Teka devices...");
    }
    let devices = discover(Duration::from_secs(timeout));
    if quiet {
        devices
    } else {
        build_check::finish(
            "Discovery",
            devices,
            |devices| {
                format!(
                    "{} found, {} matched",
                    discovered_count(devices, &[]),
                    discovered_count(devices, patterns)
                )
            },
            Some(started),
        )
    }
}

fn require_terminal() -> Result<()> {
    if !std::io::stdin().is_terminal() || !std::io::stderr().is_terminal() {
        bail!("device selection requires a terminal; supply PATTERN arguments or an explicit HTTP(S) URL");
    }
    Ok(())
}

fn choose_devices(
    devices: &BTreeMap<String, Metadata>,
    config: &device_store::Config,
    prompt: &str,
    selecting: bool,
) -> Result<Vec<String>> {
    require_terminal()?;
    if devices.is_empty() {
        bail!("no devices available; use teka box list --discover to check the network");
    }
    let mut urls = devices.keys().cloned().collect();
    if selecting {
        urls = unique_urls(devices, urls);
        check_box_ids(
            urls.iter()
                .map(|url| Ok((target_label(config, url)?, url.as_str()))),
        )?;
    }
    let mut choices = urls
        .iter()
        .map(|url| Ok((target_label(config, url)?, url)))
        .collect::<Result<Vec<_>>>()?;
    choices.sort();
    let mut selected_hosts = BTreeSet::new();
    let mut selected_ids = BTreeSet::new();
    if selecting {
        for (id, record) in config.selected() {
            selected_ids.insert(device_identity(&record.url, record.metadata.sn.as_deref()));
            selected_hosts.insert(id);
        }
    }
    let defaults: Vec<_> = choices
        .iter()
        .map(|(hostname, url)| {
            selected_hosts.contains(hostname.as_str())
                || selected_ids.contains(&device_identity(url, devices[*url].sn.as_deref()))
        })
        .collect();
    let indices = dialoguer::MultiSelect::new()
        .with_prompt(format!(
            "{prompt} (↑/↓ to move, Space to toggle, Enter to confirm, Esc to cancel)"
        ))
        .items(choices.iter().map(|(label, _)| label).collect::<Vec<_>>())
        .defaults(&defaults)
        .interact_opt()?
        .context("device selection cancelled")?;
    Ok(indices
        .into_iter()
        .map(|index| choices[index].1.clone())
        .collect())
}

fn discovery_status(devices: Vec<DiscoveredDevice>) -> Result<Vec<Value>> {
    let deadline = Instant::now() + Duration::from_secs(1);
    let reports: Vec<_> = devices
        .into_iter()
        .map(|device| {
            let hostname = box_hostname(&device.url)?;
            let mut report = json!(device);
            report["hostname"] = json!(hostname);
            let lookup = address_report(deadline, device.addresses, |_| {});
            Ok((report, lookup))
        })
        .collect::<Result<_>>()?;
    Ok(reports
        .into_iter()
        .map(|(mut report, lookup)| {
            let fields = report.as_object_mut().unwrap();
            fields.append(lookup().as_object_mut().unwrap());
            report
        })
        .collect())
}

fn print_discovery(devices: &[Value], color: bool) {
    let (bold, cyan, reset) = if color {
        ("\x1b[1m", "\x1b[36m", "\x1b[0m")
    } else {
        ("", "", "")
    };
    for device in devices {
        let name = device["hostname"].as_str().unwrap().escape_debug();
        let url = device["url"].as_str().unwrap().escape_debug();
        println!("🖥︎ {bold}{name}{reset}\n  {cyan}{url}{reset}");
        for (label, key) in [
            ("Hardware", "hw"),
            ("Serial", "sn"),
            ("Part", "pn"),
            ("Version", "version"),
        ] {
            if let Some(value) = device[key].as_str().filter(|v| !v.is_empty()) {
                println!("  {label}: {}", value.escape_debug());
            }
        }
        print_addresses(device, color, "  ");
        println!();
    }
}

struct Passwords {
    shared: Option<String>,
    from_env: bool,
    prompted: bool,
    confirmed: bool,
}

fn prompt_password(prompt: &str) -> Result<String> {
    if !std::io::stdin().is_terminal() {
        bail!("password prompt requires TTY stdin; set TEKA_PASSWORD for automation");
    }
    Ok(rpassword::prompt_password(prompt)?)
}

fn confirm_password(label: &str, password: &str) -> Result<()> {
    if password != prompt_password(&format!("? Confirm password for {label}: "))? {
        bail!("passwords do not match for {label}");
    }
    Ok(())
}

fn password_rejected(error: &anyhow::Error) -> bool {
    error
        .downcast_ref::<reqwest::Error>()
        .and_then(reqwest::Error::status)
        .is_some_and(|status| matches!(status.as_u16(), 401 | 403))
}

fn authenticate_parallel(clients: &[DeviceClient], password: &str) -> Vec<Result<Option<String>>> {
    std::thread::scope(|scope| {
        let workers: Vec<_> = clients
            .iter()
            .map(|client| {
                scope.spawn(move || {
                    let status = client.get_json("api/v1/auth/status")?;
                    if status["auth_disabled"] == true {
                        return Ok(None);
                    }
                    client.authenticate_password(&status, password)?;
                    Ok(Some(password.to_owned()))
                })
            })
            .collect();
        workers
            .into_iter()
            .map(|worker| {
                worker.join().unwrap_or_else(|_| {
                    Err(anyhow::anyhow!("device authentication worker panicked"))
                })
            })
            .collect()
    })
}

fn authenticate(
    client: &DeviceClient,
    device: &str,
    label: &str,
    config: &device_store::Config,
    passwords: &mut Passwords,
    count: usize,
) -> Result<Option<String>> {
    let status = client.get_json("api/v1/auth/status")?;
    if status["auth_disabled"] == true {
        return Ok(None);
    }
    let setup = status["needs_setup"] == true;
    if !setup && status["enforcement"] != true {
        bail!("device auth status does not allow login or setup");
    }
    if !setup && !passwords.from_env {
        if let Some(saved) = config
            .password(device)
            .with_context(|| format!("read saved password for {label}"))?
        {
            match client.authenticate_password(&status, &saved.password) {
                Ok(()) => return Ok(saved.legacy.then_some(saved.password)),
                Err(error) if password_rejected(&error) => {
                    eprintln!("teka: saved password rejected for {label}");
                    return authenticate_prompt(client, &status, label).map(Some);
                }
                Err(error) => return Err(error),
            }
        }
    }
    if !passwords.prompted {
        let password = prompt_password(&format!(
            "? Password for all {count} selected devices (Enter for per-device passwords): "
        ))?;
        passwords.shared = (!password.is_empty()).then_some(password);
        passwords.prompted = true;
    }
    if let Some(password) = passwords.shared.as_deref() {
        if setup && !passwords.from_env && !passwords.confirmed {
            confirm_password(label, password)?;
            passwords.confirmed = true;
        }
        match client.authenticate_password(&status, password) {
            Ok(()) => return Ok(Some(password.to_owned())),
            Err(error) if !passwords.from_env && password_rejected(&error) => {
                eprintln!("teka: password rejected for {label}");
            }
            Err(error) => return Err(error),
        }
    }
    authenticate_prompt(client, &status, label).map(Some)
}

fn authenticate_prompt(client: &DeviceClient, status: &Value, label: &str) -> Result<String> {
    let password = prompt_password(&format!("? Password for {label}: "))?;
    if status["needs_setup"] == true {
        confirm_password(label, &password)?;
    }
    client.authenticate_password(status, &password)?;
    Ok(password)
}

fn address_report(
    mut deadline: Instant,
    known: BTreeSet<SocketAddr>,
    resolve: impl FnOnce(&mut dyn FnMut(SocketAddr)) + Send + 'static,
) -> impl FnOnce() -> Value {
    enum Event {
        Address(SocketAddr, Option<String>),
        Empty,
    }

    let mut addresses: BTreeMap<_, _> = known.iter().map(|&address| (address, None)).collect();
    let (sender, receiver) = mpsc::channel();
    std::thread::spawn(move || {
        let reverse_lookup = |address| {
            let sender = sender.clone();
            std::thread::spawn(move || {
                let reverse =
                    dns_lookup::getnameinfo(&address, libc::NI_NAMEREQD | libc::NI_NUMERICSERV)
                        .ok()
                        .map(|(host, _)| host);
                let _ = sender.send((Instant::now(), Event::Address(address, reverse)));
            });
        };
        known.iter().copied().for_each(reverse_lookup);
        let mut reported = known;
        resolve(&mut |address| {
            let published = Instant::now();
            if published < deadline
                && reported.insert(address)
                && sender
                    .send((published, Event::Address(address, None)))
                    .is_ok()
            {
                reverse_lookup(address);
            }
        });
        if reported.is_empty() {
            let _ = sender.send((Instant::now(), Event::Empty));
        }
    });
    move || {
        let state = loop {
            match receiver.recv_timeout(deadline.saturating_duration_since(Instant::now())) {
                Ok((published, Event::Address(address, reverse))) if published < deadline => {
                    if addresses.is_empty() {
                        deadline = deadline.min(published + Duration::from_secs(1));
                    }
                    addresses.insert(address, reverse);
                }
                Ok((published, Event::Empty)) if published < deadline => break "failed",
                Ok(_) => {}
                Err(_) if !addresses.is_empty() => break "ok",
                Err(_) => break "timeout",
            }
        };
        let family = |ipv4| {
            addresses
                .iter()
                .filter(|(address, _)| address.is_ipv4() == ipv4)
                .map(|(address, reverse)| {
                    json!({"address": address_host(*address), "reverse": reverse})
                })
                .collect::<Vec<_>>()
        };
        json!({"dns": state, "ipv4": family(true), "ipv6": family(false)})
    }
}

fn address_host(address: SocketAddr) -> String {
    match address {
        SocketAddr::V6(address) if address.scope_id() != 0 => {
            format!("{}%{}", address.ip(), address.scope_id())
        }
        _ => address.ip().to_string(),
    }
}

fn print_addresses(report: &Value, color: bool, indent: &str) {
    let (cyan, green, reset) = if color {
        ("\x1b[36m", "\x1b[32m", "\x1b[0m")
    } else {
        ("", "", "")
    };
    for (label, key) in [("IPv4", "ipv4"), ("IPv6", "ipv6")] {
        for address in report[key].as_array().unwrap() {
            let ip = address["address"].as_str().unwrap_or_default();
            let reverse = address["reverse"]
                .as_str()
                .map(|name| format!(" ({green}{}{reset})", name.escape_debug()))
                .unwrap_or_default();
            println!("{indent}{label}: {cyan}{ip}{reset}{reverse}");
        }
    }
}

fn status(device: &str) -> Result<Value> {
    let mut report = json!({"credentials": "none",
        "reachability": "unknown", "auth": "unverified",
        "dns": "not_checked", "ipv4": [], "ipv6": []});
    let (password, credential_source) = lookup_credentials(device)?;
    report["credentials"] = json!(credential_source);
    let client = DeviceClient::new(device)?;
    let resolver = client.clone();
    let lookup = address_report(
        Instant::now() + Duration::from_secs(5),
        BTreeSet::new(),
        move |report| {
            let _ = resolver.visit_addresses(report);
        },
    );
    let response = client
        .http()
        .get(client.endpoint("api/v1/auth/status")?)
        .timeout(Duration::from_secs(15))
        .send();
    report["reachability"] = json!(if response.is_ok() {
        "reachable"
    } else {
        "unreachable"
    });
    if let Some(auth) = response
        .ok()
        .filter(|r| r.status().is_success())
        .and_then(|r| r.json::<Value>().ok())
    {
        if auth["auth_disabled"] == true {
            report["auth"] = json!("disabled");
        } else if let Some(saved) = password {
            // Status never changes an unconfigured device's password.
            if auth["needs_setup"] != true && auth["enforcement"] == true {
                if client.authenticate_password(&auth, &saved.password).is_ok() {
                    report["auth"] = json!("ok");
                    if client.logout().is_err() {
                        eprintln!("teka: could not log out status session for {device}");
                    }
                    if saved.legacy {
                        device_store::migrate_password(device, &saved.password)?;
                    }
                } else {
                    report["auth"] = json!("failed");
                }
            }
        }
    }
    report
        .as_object_mut()
        .unwrap()
        .append(lookup().as_object_mut().unwrap());
    Ok(report)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn discovery_reports_advertised_addresses() {
        let reports = discovery_status(vec![DiscoveredDevice {
            name: "Teka Box".into(),
            url: "http://teka-test-box.local/".into(),
            hw: None,
            sn: None,
            pn: None,
            version: None,
            addresses: ["192.0.2.7:0", "[fe80::1%7]:0"]
                .map(|address| address.parse().unwrap())
                .into(),
        }])
        .unwrap();
        assert_eq!(reports[0]["dns"], "ok");
        assert_eq!(reports[0]["ipv4"][0]["address"], "192.0.2.7");
        assert_eq!(reports[0]["ipv6"][0]["address"], "fe80::1%7");
        assert!(reports[0].get("addresses").is_none());
    }

    #[test]
    fn expired_reverse_lookup_keeps_advertised_addresses() {
        let addresses = ["192.0.2.7:0", "[fe80::1%7]:0"].map(|address| address.parse().unwrap());
        let report = address_report(Instant::now(), addresses.into(), |_| {})();
        assert_eq!(report["dns"], "ok");
        assert_eq!(report["ipv4"][0]["address"], "192.0.2.7");
        assert_eq!(report["ipv6"][0]["address"], "fe80::1%7");
    }

    #[test]
    fn status_json_uses_short_hostnames_and_preserves_urls() {
        let reports = BTreeMap::from([
            (
                "http://teka-one.local/".into(),
                json!({"auth": "ok", "reachability": "reachable"}),
            ),
            (
                "https://teka-two.example.com:8443/base/".into(),
                json!({"auth": "disabled", "reachability": "reachable"}),
            ),
            (
                "http://192.0.2.1/".into(),
                json!({"auth": "unverified", "reachability": "unreachable"}),
            ),
            (
                "http://[fd00::1]/".into(),
                json!({"auth": "ok", "reachability": "reachable"}),
            ),
        ]);
        let output = status_json(&device_store::Config::default(), reports).unwrap();
        assert_eq!(
            output["teka-one"],
            json!({"auth": "ok", "url": "http://teka-one.local/", "reachable": true})
        );
        assert_eq!(
            output["teka-two"]["url"],
            "https://teka-two.example.com:8443/base/"
        );
        assert_eq!(output["192.0.2.1"]["url"], "http://192.0.2.1/");
        assert_eq!(output["192.0.2.1"]["reachable"], false);
        assert!(output
            .values()
            .all(|report| report.get("reachability").is_none()));
        assert_eq!(output["[fd00::1]"]["url"], "http://[fd00::1]/");
    }

    #[test]
    fn status_json_rejects_duplicate_hostname_keys() {
        let reports = BTreeMap::from([
            (
                "http://teka-one.local/".into(),
                json!({"reachability": "reachable"}),
            ),
            (
                "http://teka-one.example.com/".into(),
                json!({"reachability": "reachable"}),
            ),
        ]);
        assert!(status_json(&device_store::Config::default(), reports)
            .unwrap_err()
            .to_string()
            .contains("multiple device URLs share JSON key"));
    }

    #[test]
    fn device_labels_omit_domains_and_ports() {
        for (url, expected) in [
            ("http://teka-123.local/", "teka-123"),
            ("https://teka-123.sfo.example:8443/base/", "teka-123"),
            ("http://teka-123:80/", "teka-123"),
            ("http://teka-123/", "teka-123"),
            ("http://192.0.2.1:8080/", "192.0.2.1"),
            ("http://[fd00::1]/", "[fd00::1]"),
        ] {
            assert_eq!(box_hostname(url).unwrap(), expected);
        }
    }

    #[test]
    fn serial_identity_deduplicates_aliases_after_matching() {
        let devices: Vec<_> = [
            ("http://gtw-onx.local/", Some("SERIAL-A")),
            ("http://gtw-onx.sfo.example/", Some("SERIAL-A")),
            ("http://[fd00::1]/", Some("SERIAL-A")),
            ("http://gtw-ona.local/", Some("SERIAL-B")),
            ("http://unknown.local/", None),
            ("http://empty.local/", Some(" ")),
        ]
        .into_iter()
        .map(|(url, sn)| DiscoveredDevice {
            name: url.into(),
            url: url.into(),
            hw: None,
            pn: None,
            sn: sn.map(str::to_owned),
            version: None,
            addresses: BTreeSet::new(),
        })
        .collect();
        assert_eq!(discovered_count(&devices, &[]), 4);
        assert_eq!(discovered_count(&devices, &["GTW-ON".into()]), 2);
        let mut candidates: BTreeMap<_, _> = devices
            .into_iter()
            .map(|device| {
                (
                    device.url,
                    Metadata {
                        pn: device.pn,
                        sn: device.sn,
                    },
                )
            })
            .collect();
        let matched = resolve_patterns(
            &candidates,
            &device_store::Config::default(),
            &["gtw-onx.local".into(), "gtw-onx.sfo".into()],
        )
        .unwrap();
        assert_eq!(matched.len(), 2);
        assert_eq!(unique_urls(&candidates, matched).len(), 1);
        assert_eq!(
            unique_urls(
                &candidates,
                vec!["http://unknown.local/".into(), "http://empty.local/".into()]
            )
            .len(),
            2
        );
        candidates.insert(
            "http://192.0.2.1:80/".into(),
            Metadata {
                pn: None,
                sn: Some("ONE".into()),
            },
        );
        candidates.insert(
            "http://192.0.2.1:81/".into(),
            Metadata {
                pn: None,
                sn: Some("TWO".into()),
            },
        );
        assert_eq!(
            unique_urls(
                &candidates,
                vec!["http://192.0.2.1:80/".into(), "http://192.0.2.1:81/".into()]
            )
            .len(),
            2
        );
    }

    #[test]
    fn patterns_match_hostname_part_or_serial_and_deduplicate() {
        let devices: BTreeMap<String, Metadata> = BTreeMap::from([
            (
                "http://box.local/".into(),
                Metadata {
                    pn: Some("OS1-64".into()),
                    sn: Some("AB1234CD".into()),
                },
            ),
            ("http://other.local/".into(), Metadata::default()),
        ]);
        for (pattern, count) in [
            ("BOX.LOCAL", 1),
            ("os1-64", 1),
            ("1234", 1),
            ("", 2),
            ("missing", 0),
            ("http", 0),
            ("HTTP://BOX.local:80", 1),
        ] {
            assert_eq!(
                devices
                    .iter()
                    .filter(|(url, metadata)| matches_pattern(None, url, metadata, pattern))
                    .count(),
                count,
                "{pattern:?}"
            );
        }
        assert_eq!(
            resolve_patterns(
                &devices,
                &device_store::Config::default(),
                &["box".into(), "1234".into(), "other".into()]
            )
            .unwrap()
            .len(),
            2
        );
        assert!(resolve_patterns(
            &devices,
            &device_store::Config::default(),
            &["box".into(), "missing".into()]
        )
        .is_err());
    }

    #[test]
    fn scoped_ipv6_address_keeps_its_interface() {
        assert_eq!(address_host("[fe80::1%3]:0".parse().unwrap()), "fe80::1%3");
    }

    #[test]
    fn device_resolution_accepts_ip_literals_and_system_names() {
        for (url, expected) in [
            ("http://127.0.0.1/", Some("127.0.0.1:0")),
            ("http://[::1]/", Some("[::1]:0")),
            ("http://localhost/", None),
        ] {
            let mut addresses = Vec::new();
            DeviceClient::new(url)
                .unwrap()
                .visit_addresses(|address| addresses.push(address))
                .unwrap();
            if let Some(expected) = expected {
                assert!(addresses.contains(&expected.parse().unwrap()));
            } else {
                assert!(addresses.iter().any(|address| address.ip().is_loopback()));
            }
        }
    }
}
