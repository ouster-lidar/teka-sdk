use crate::{device_store, plugins::usage};
use anyhow::{bail, Context, Result};
use serde_json::Value;
use std::{collections::BTreeMap, fs::File, ops::Deref, path::Path};
use teka::client::{DeviceClient as Client, UploadResponse};

pub use teka::client::{canonical_url, normalize_arch};

pub struct DeviceClient(Client);

impl Deref for DeviceClient {
    type Target = Client;

    fn deref(&self) -> &Self::Target {
        &self.0
    }
}

impl DeviceClient {
    pub fn new(host: &str) -> Result<Self> {
        Ok(Self(Client::new(host)?))
    }

    pub fn authenticate(&self) -> Result<Option<String>> {
        let status = self.get_json("api/v1/auth/status")?;
        if status["auth_disabled"] == true || status["authenticated"] == true {
            return Ok(None);
        }
        if status["needs_setup"] != true && status["enforcement"] != true {
            bail!("device auth status does not allow login or setup");
        }
        let endpoint = self.endpoint("")?;
        let (password, source) = lookup_credentials(&endpoint)?;
        let saved = password
            .filter(|_| status["needs_setup"] != true || source == "env")
            .context("device requires a session; set TEKA_PASSWORD or run teka box select")?;
        self.authenticate_password(&status, &saved.password)?;
        if saved.legacy {
            device_store::migrate_password(&endpoint, &saved.password)?;
        }
        Ok(Some(saved.password))
    }

    pub fn install(&self, path: &Path, profile: &str) -> Result<Value> {
        upload_started(path, "installing")?;
        Ok(print_response(self.0.install(path, profile)?))
    }

    pub fn sysupdate_apply(&self, path: &Path, reboot: bool) -> Result<Value> {
        upload_started(path, "applying system update")?;
        Ok(print_response(self.0.sysupdate_apply(path, reboot)?))
    }
}

pub(crate) fn authentication<T>(result: Result<T>) -> Result<T> {
    result.map_err(|error| {
        if error.is::<teka::client::PasswordRequired>() {
            error.context("device requires a session; set TEKA_PASSWORD or run teka box select")
        } else {
            error
        }
    })
}

fn upload_started(path: &Path, action: &str) -> Result<()> {
    let file = File::open(path).with_context(|| format!("open {}", path.display()))?;
    let size = file.metadata()?.len();
    eprintln!("teka: {action} {} ({size} bytes)", path.display());
    Ok(())
}

fn print_response(response: UploadResponse) -> Value {
    if !response.text.is_empty() {
        println!("{}", response.text);
    }
    response.value
}

pub fn credentials(device: &str) -> Result<(Option<String>, &'static str)> {
    let (saved, source) = lookup_credentials(device)?;
    Ok((saved.map(|saved| saved.password), source))
}

pub(crate) fn lookup_credentials(
    device: &str,
) -> Result<(Option<device_store::SavedPassword>, &'static str)> {
    if let Some(password) = std::env::var("TEKA_PASSWORD")
        .ok()
        .filter(|password| !password.is_empty())
    {
        return Ok((
            Some(device_store::SavedPassword {
                password,
                legacy: false,
            }),
            "env",
        ));
    }
    let password = device_store::connections()?
        .password(&canonical_url(device)?)
        .context("read device credentials (set TEKA_PASSWORD for automation)")?;
    let source = password.as_ref().map_or("none", |_| "keychain");
    Ok((password, source))
}

pub fn required_device(flag: Option<&str>) -> Result<String> {
    select_device(flag)?.ok_or_else(|| usage("need --box, TEKA_BOX or teka box select"))
}

pub fn parse_device(device: &str) -> Result<String> {
    let url = canonical_url(device).map_err(|error| usage(error.to_string()))?;
    box_hostname(&url).map_err(|error| usage(error.to_string()))?;
    Ok(url)
}

pub(crate) fn box_hostname(device: &str) -> Result<String> {
    let url = reqwest::Url::parse(device)?;
    Ok(dns_hostname(&url)?
        .or_else(|| url.host_str())
        .context("device URL has no hostname")?
        .to_owned())
}

pub(crate) fn dns_hostname(url: &reqwest::Url) -> Result<Option<&str>> {
    let Some(domain) = url.domain() else {
        return Ok(None);
    };
    domain
        .split('.')
        .next()
        .filter(|hostname| !hostname.is_empty())
        .map(Some)
        .context("device URL has no hostname")
}

pub(crate) fn check_hostnames<'a>(endpoints: impl IntoIterator<Item = &'a str>) -> Result<()> {
    let hosts = endpoints
        .into_iter()
        .map(|endpoint| Ok((box_hostname(endpoint)?, endpoint)));
    check_box_ids(hosts)
}

pub(crate) fn check_box_ids<'a>(
    targets: impl IntoIterator<Item = Result<(String, &'a str)>>,
) -> Result<()> {
    let mut hosts = BTreeMap::new();
    for target in targets {
        let (hostname, endpoint) = target?;
        if let Some(previous) = hosts.insert(hostname.clone(), endpoint) {
            if previous == endpoint {
                return Err(usage(format!("duplicate box target {endpoint}")));
            }
            return Err(usage(format!(
                "box hostname {hostname:?} matches both {previous} and {endpoint}; specify one endpoint"
            )));
        }
    }
    Ok(())
}

pub fn select_device(flag: Option<&str>) -> Result<Option<String>> {
    let devices = crate::target::resolve_boxes(
        &flag.map(str::to_owned).into_iter().collect::<Vec<_>>(),
        &[],
    )?;
    match devices.len() {
        0 => Ok(None),
        1 => Ok(devices.into_iter().next()),
        _ => Err(usage("multiple boxes selected; specify --box")),
    }
}
