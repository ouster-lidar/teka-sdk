#[path = "client_discovery.rs"]
pub mod discovery;

use anyhow::{bail, Context, Result};
use reqwest::{
    blocking::{Body, Client, Response},
    redirect::Policy,
    Url,
};
use serde_json::{json, Value};
use std::{
    fs::File,
    io::Read,
    net::SocketAddr,
    path::Path,
    thread,
    time::{Duration, Instant},
};

// Prefer HTTPS once boxes support it by default.
const DEFAULT_SCHEME: &str = "http";
const JSON_TIMEOUT: Duration = Duration::from_secs(30);

#[derive(Debug)]
pub struct PasswordRequired;

impl std::fmt::Display for PasswordRequired {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        formatter.write_str("device requires a password")
    }
}

impl std::error::Error for PasswordRequired {}

#[derive(Debug)]
pub struct UploadResponse {
    pub value: Value,
    pub text: String,
}

#[derive(Clone)]
pub struct DeviceClient {
    client: Client,
    base: Url,
}

impl DeviceClient {
    fn base_url(host: &str) -> Result<Url> {
        let has_scheme = host.contains("://")
            || host
                .get(..5)
                .is_some_and(|prefix| prefix.eq_ignore_ascii_case("http:"))
            || host
                .get(..6)
                .is_some_and(|prefix| prefix.eq_ignore_ascii_case("https:"));
        let address = if has_scheme {
            host.to_owned()
        } else {
            format!("{DEFAULT_SCHEME}://{host}")
        };
        let mut base = Url::parse(&address).context("host must be an HTTP(S) URL")?;
        if !matches!(base.scheme(), "http" | "https")
            || base.host_str().is_none()
            || !base.username().is_empty()
            || base.password().is_some()
            || base.query().is_some()
            || base.fragment().is_some()
            || address.split_once("://").is_none_or(|(_, rest)| {
                let authority = rest.split(['/', '\\']).next().unwrap_or_default();
                authority.is_empty() || authority.contains('@')
            })
        {
            bail!("host must be an HTTP(S) URL without credentials, query, or fragment");
        }
        let path = base.path().trim_end_matches('/').to_owned();
        base.set_path(&format!("{path}/"));
        Ok(base)
    }

    pub fn new(host: &str) -> Result<Self> {
        let base = Self::base_url(host)?;
        Ok(Self {
            client: Client::builder()
                .cookie_store(true)
                .redirect(Policy::none())
                .dns_resolver(std::sync::Arc::new(discovery::MdnsResolver))
                .connect_timeout(Duration::from_secs(15))
                .build()?,
            base,
        })
    }

    fn endpoint_url(&self, path: &str) -> Result<Url> {
        Ok(self.base.join(path)?)
    }

    pub fn endpoint(&self, path: &str) -> Result<String> {
        Ok(self.endpoint_url(path)?.into())
    }

    pub fn http(&self) -> &Client {
        &self.client
    }

    /// Report addresses as the box's hostname resolves, including separate mDNS replies.
    pub fn visit_addresses(&self, on_address: impl FnMut(SocketAddr)) -> Result<()> {
        let host = self.base.host_str().context("device URL has no hostname")?;
        tokio::runtime::Builder::new_current_thread()
            .enable_all()
            .build()?
            .block_on(discovery::resolve_addresses(
                host,
                Duration::from_millis(250),
                on_address,
            ))
            .map(drop)
    }

    /// Rejects unsuccessful responses, including the body in the error.
    fn response(response: Response) -> Result<Response> {
        if !response.status().is_success() {
            let status = response.status();
            let mut body = String::new();
            response.take(8192).read_to_string(&mut body).ok();
            bail!("device HTTP {status}: {body}");
        }
        Ok(response)
    }

    pub fn get_json(&self, path: &str) -> Result<Value> {
        self.get_json_with_timeout(path, JSON_TIMEOUT)
    }

    fn get_json_with_timeout(&self, path: &str, timeout: Duration) -> Result<Value> {
        Ok(Self::response(
            self.client
                .get(self.endpoint_url(path)?)
                .timeout(timeout)
                .send()?,
        )?
        .json()?)
    }

    pub fn authenticate(&self, password: Option<&str>) -> Result<()> {
        let status = self.get_json("api/v1/auth/status")?;
        if status["auth_disabled"] == true || status["authenticated"] == true {
            return Ok(());
        }
        if status["needs_setup"] != true && status["enforcement"] != true {
            bail!("device auth status does not allow login or setup");
        }
        let password = password.ok_or(PasswordRequired)?;
        self.authenticate_password(&status, password)
    }

    pub fn authenticate_password(&self, status: &Value, password: &str) -> Result<()> {
        let path = if status["needs_setup"] == true {
            "api/v1/auth/setup"
        } else if status["enforcement"] == true {
            "api/v1/auth/login"
        } else {
            bail!("device auth status does not allow login or setup");
        };
        let response = self
            .client
            .post(self.endpoint(path)?)
            .json(&json!({"password": password}))
            .timeout(Duration::from_secs(30))
            .send()?;
        // Auth responses are untrusted and may contain submitted credentials.
        let status = response.status();
        if !status.is_success() {
            response
                .error_for_status()
                .map_err(reqwest::Error::without_url)?;
            bail!("device authentication HTTP {status}");
        }
        Ok(())
    }

    pub fn logout(&self) -> Result<()> {
        Self::response(
            self.client
                .post(self.endpoint("api/v1/auth/logout")?)
                .timeout(Duration::from_secs(30))
                .send()?,
        )?;
        Ok(())
    }

    pub fn architecture(&self) -> Result<String> {
        let status = self.teka_status()?;
        normalize_arch(
            status["architecture"]
                .as_str()
                .context("device returned no architecture")?,
        )
    }

    pub fn remove_app(&self, name: &str) -> Result<()> {
        let url = self.app_endpoint(name, "remove")?;
        Self::response(
            self.client
                .post(url)
                .timeout(Duration::from_secs(30))
                .send()?,
        )?;
        Ok(())
    }

    fn app_endpoint(&self, name: &str, action: &str) -> Result<Url> {
        let mut url = self.endpoint_url("api/v1/manager/app/")?;
        url.path_segments_mut()
            .map_err(|_| anyhow::anyhow!("invalid host URL"))?
            .pop_if_empty()
            .push(name)
            .push(action);
        Ok(url)
    }

    pub fn logs(&self, name: &str, seconds: u64) -> Result<String> {
        let mut url = self.app_endpoint(name, "logs")?;
        url.query_pairs_mut()
            .append_pair("since_unit_start", "true");
        let response = Self::response(
            self.client
                .get(url)
                .timeout(Duration::from_secs(seconds.max(1)))
                .send()?,
        )?;
        let mut bytes = Vec::new();
        // A live log stream normally ends by timeout; retain everything received so far.
        let _ = response.take(8 * 1024 * 1024).read_to_end(&mut bytes);
        Ok(String::from_utf8_lossy(&bytes).into_owned())
    }

    pub fn teka_status(&self) -> Result<Value> {
        self.get_json("api/v1/system/status")
    }

    pub fn sysupdate_apply(&self, path: &Path, reboot: bool) -> Result<UploadResponse> {
        let mut url = self.endpoint_url("api/v1/system/update")?;
        if !reboot {
            url.query_pairs_mut().append_pair("reboot", "false");
        }
        self.upload(url, path)
    }

    fn upload(&self, url: Url, path: &Path) -> Result<UploadResponse> {
        let file = File::open(path).with_context(|| format!("open {}", path.display()))?;
        let size = file.metadata()?.len();
        let upload_timeout = Duration::from_secs(size / (1024 * 1024) + 600);
        let response = Self::response(
            self.client
                .post(url)
                .header("Content-Type", "application/octet-stream")
                .body(Body::sized(file, size))
                .timeout(upload_timeout)
                .send()?,
        )?;
        let text = response.text()?;
        let value = serde_json::from_str(&text).unwrap_or_else(|_| Value::String(text.clone()));
        Ok(UploadResponse { value, text })
    }

    pub fn install(&self, path: &Path, profile: &str) -> Result<UploadResponse> {
        let mut url = self.endpoint_url("api/v1/manager/install")?;
        if !profile.is_empty() && profile != "default" {
            url.query_pairs_mut().append_pair("profile", profile);
        }
        self.upload(url, path)
    }
}

pub fn normalize_arch(arch: &str) -> Result<String> {
    match arch.to_ascii_lowercase().as_str() {
        "x86_64" | "amd64" => Ok("x86_64".into()),
        "aarch64" | "arm64" => Ok("aarch64".into()),
        _ => bail!("unsupported device architecture '{arch}'"),
    }
}

/// Normalize a connection URL without resolving its hostname.
pub fn canonical_url(host: &str) -> Result<String> {
    Ok(DeviceClient::base_url(host)?.into())
}

/// Wait for the staged OS version to commit, retrying while the device restarts.
pub fn wait_for_commit(
    host: &str,
    password: Option<&str>,
    version: &str,
    deadline: Instant,
    poll: Duration,
) -> Result<Value> {
    let fetch_status = || -> Result<_> {
        let client = DeviceClient::new(host)?;
        client.authenticate(password)?;
        let status = client.get_json("api/v1/system/update")?;
        Ok((client, status))
    };
    while Instant::now() < deadline {
        if let Ok((client, status)) = fetch_status() {
            if status["version"].as_str() == Some(version) {
                match status["status"].as_str() {
                    Some("COMMITTED") => return Ok(status),
                    Some("FAILED") => {
                        let health = deadline
                            .checked_duration_since(Instant::now())
                            .and_then(|remaining| {
                                client
                                    .get_json_with_timeout(
                                        "api/v1/system/health",
                                        remaining.min(JSON_TIMEOUT),
                                    )
                                    .ok()
                            })
                            .unwrap_or_default();
                        if let Some(units) = health["failed_units"].as_array() {
                            let units = units.iter().filter_map(Value::as_str).collect::<Vec<_>>();
                            if !units.is_empty() {
                                bail!(
                                    "system update {version} failed (failed units: {})",
                                    units.join(", ")
                                );
                            }
                        }
                        bail!("system update {version} failed");
                    }
                    Some("ROLLED_BACK") => bail!("system update {version} rolled back"),
                    _ => {}
                }
            }
        }
        thread::sleep(poll);
    }
    bail!("timed out waiting for system update {version} to commit")
}
