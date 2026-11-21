//! Shared box selection for CLI commands and third-party tools.
use crate::{
    device::{box_hostname, dns_hostname, parse_device},
    device_store,
    plugins::usage,
};
use anyhow::Result;
use clap::Args;

/// A connection URL and its hostname-based box identity.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct BoxTarget {
    /// Absent for an IP endpoint without a saved box identity.
    pub id: Option<String>,
    pub url: String,
}

impl BoxTarget {
    /// Label a target with its box ID, falling back to the address for one-off IP connections.
    pub fn label(&self) -> Result<String> {
        match &self.id {
            Some(id) => Ok(id.clone()),
            None => box_hostname(&self.url),
        }
    }

    pub(crate) fn from_url(url: String, config: &device_store::Config) -> Result<Self> {
        let id = match config.id_for_url(&url)? {
            Some(id) => Some(id.to_owned()),
            None => dns_hostname(&reqwest::Url::parse(&url)?)?.map(str::to_owned),
        };
        Ok(Self { id, url })
    }
}

/// Flatten into commands that accept box overrides.
#[derive(Clone, Debug, Default, Args)]
pub struct BoxOptions {
    /// Box ID or explicit connection URL; may be repeated
    #[arg(long = "box", value_name = "ID_OR_URL")]
    pub boxes: Vec<String>,
    #[arg(long = "device", value_name = "URL", hide = true)]
    pub devices: Vec<String>,
}

impl BoxOptions {
    /// Resolve canonical URLs without discovery, authentication, or config writes.
    pub fn resolve(&self) -> Result<Vec<String>> {
        resolve_boxes(&self.boxes, &self.devices)
    }

    /// Resolve targets with their box IDs and connection URLs.
    pub fn resolve_targets(&self) -> Result<Vec<BoxTarget>> {
        resolve_targets(&self.boxes, &self.devices)
    }

    /// Resolve at least one box.
    pub fn required(&self) -> Result<Vec<String>> {
        self.required_with_source().map(|(boxes, _)| boxes)
    }

    /// Resolve at least one target with its identity.
    pub fn required_targets(&self) -> Result<Vec<BoxTarget>> {
        self.required_targets_with_source()
            .map(|(targets, _)| targets)
    }

    /// Resolve at least one box URL and identify the winning selection input.
    pub fn required_with_source(&self) -> Result<(Vec<String>, &'static str)> {
        let (targets, source) = self.required_targets_with_source()?;
        Ok((
            targets.into_iter().map(|target| target.url).collect(),
            source,
        ))
    }

    pub(crate) fn required_targets_with_source(&self) -> Result<(Vec<BoxTarget>, &'static str)> {
        let (targets, source) = resolve_targets_with_source(&self.boxes, &self.devices)?;
        if targets.is_empty() {
            return Err(usage("need --box, TEKA_BOX or teka box select"));
        }
        Ok((targets, source))
    }

    /// Resolve exactly one box, rejecting an ambiguous saved selection.
    pub fn single(&self) -> Result<String> {
        Ok(self.single_target()?.url)
    }

    /// Resolve exactly one target with its identity.
    pub fn single_target(&self) -> Result<BoxTarget> {
        let mut boxes = self.required_targets()?;
        if boxes.len() != 1 {
            return Err(usage("multiple boxes selected; specify --box"));
        }
        Ok(boxes.remove(0))
    }
}

/// Apply explicit boxes, legacy flags, environment, then saved selection, in order.
/// An empty selection is returned to callers that allow operating without a target.
pub fn resolve_boxes(boxes: &[String], devices: &[String]) -> Result<Vec<String>> {
    Ok(resolve_targets(boxes, devices)?
        .into_iter()
        .map(|target| target.url)
        .collect())
}

/// Resolve box IDs and connection URLs using the same precedence as [resolve_boxes].
pub fn resolve_targets(boxes: &[String], devices: &[String]) -> Result<Vec<BoxTarget>> {
    resolve_targets_with_source(boxes, devices).map(|(targets, _)| targets)
}

fn resolve_targets_with_source(
    boxes: &[String],
    devices: &[String],
) -> Result<(Vec<BoxTarget>, &'static str)> {
    let config = device_store::connections()?;
    let (explicit, source) = if boxes.is_empty() {
        (devices, "--device")
    } else {
        (boxes, "--box")
    };
    if !explicit.is_empty() {
        return Ok((
            explicit
                .iter()
                .map(|value| resolve_box(value, &config))
                .collect::<Result<_>>()?,
            source,
        ));
    }
    if let Some(value) = std::env::var_os("TEKA_BOX") {
        let value = value.into_string().map_err(|_| usage("invalid TEKA_BOX"))?;
        return Ok((vec![resolve_box(&value, &config)?], "TEKA_BOX"));
    }
    Ok((
        config
            .selected()
            .map(|(_, record)| BoxTarget::from_url(record.url.clone(), &config))
            .collect::<Result<_>>()?,
        "saved selection (teka box select)",
    ))
}

fn resolve_box(value: &str, config: &device_store::Config) -> Result<BoxTarget> {
    let ipv6 = value.parse::<std::net::Ipv6Addr>().ok();
    let direct = match ipv6 {
        Some(address) => parse_device(&format!("[{address}]"))?,
        None => parse_device(value)?,
    };
    if value.contains("://")
        || value.contains('/')
        || (value.contains(':')
            && ipv6.is_none()
            && !(value.starts_with('[') && value.ends_with(']')))
    {
        return BoxTarget::from_url(direct, config);
    }
    let requested = reqwest::Url::parse(&direct)?;
    let Some(hostname) = dns_hostname(&requested)? else {
        return BoxTarget::from_url(direct, config);
    };
    let is_short = requested
        .domain()
        .is_some_and(|domain| domain.trim_end_matches('.') == hostname);
    if is_short {
        config.check_hostname(hostname)?;
    }
    if let Some(record) = config.boxes.get(hostname) {
        if is_short || reqwest::Url::parse(&record.url)?.host_str() == requested.host_str() {
            return BoxTarget::from_url(record.url.clone(), config);
        }
    }
    BoxTarget::from_url(direct, config)
}
